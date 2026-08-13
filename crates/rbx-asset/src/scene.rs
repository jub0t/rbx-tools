//! Parse a `.rbxm` into placed geometry.
//!
//! Toolbox models are frequently built from plain Parts — bricks, wedges,
//! cylinders — whose geometry exists nowhere but the model file itself: there
//! is no mesh asset to download. This module walks the DOM and returns every
//! visible BasePart with its transform, so an exporter can reconstruct the
//! assembled model instead of (or in addition to) the loose meshes it
//! references.

use rbx_dom_weak::types::Variant;
use rbx_dom_weak::{Instance, WeakDom};

use crate::model::{as_text, extract_id};

/// Everything placeable recovered from one model file.
#[derive(Debug, Default)]
pub struct Scene {
    pub parts: Vec<ScenePart>,
    /// CSG parts skipped because their geometry is opaque editor data.
    pub unions: usize,
    /// Truss parts approximated as solid blocks.
    pub trusses: usize,
}

/// One visible part, in world space.
#[derive(Debug)]
pub struct ScenePart {
    pub name: String,
    /// Rotation matrix **rows**, exactly as a CFrame stores them.
    pub rot: [[f32; 3]; 3],
    pub pos: [f32; 3],
    pub size: [f32; 3],
    /// Linear-ish sRGB in 0..1.
    pub color: [f32; 3],
    /// 0 = opaque. Parts at >= 0.98 are dropped during parsing.
    pub transparency: f32,
    pub geom: Geom,
    pub decals: Vec<DecalRef>,
}

/// A Decal or Texture painted on one face of a part.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DecalRef {
    /// NormalId: 0 Right, 1 Top, 2 Back, 3 Left, 4 Bottom, 5 Front.
    pub face: u32,
    pub texture: u64,
    /// `Texture` instances tile every this many studs (U, V); a `Decal`
    /// stretches across the whole face instead.
    pub tiling: Option<[f32; 2]>,
}

/// What geometry a part carries.
#[derive(Debug, Clone, PartialEq)]
pub enum Geom {
    Block,
    Wedge,
    CornerWedge,
    /// Axis along local X, like Roblox's Part cylinder.
    Cylinder,
    Ball,
    /// A `SpecialMesh` with `MeshType = FileMesh`: vertices are used at
    /// `scale`, shifted by `offset` in part-local space. Part size is
    /// irrelevant to the render.
    FileMesh {
        mesh: u64,
        texture: Option<u64>,
        scale: [f32; 3],
        offset: [f32; 3],
    },
    /// A `MeshPart`: the mesh is recentred on the part and stretched to
    /// `Size`. `initial` is the authored size when the file records it;
    /// otherwise the exporter must derive it from the mesh bounds.
    MeshPart {
        mesh: u64,
        texture: Option<u64>,
        initial: Option<[f32; 3]>,
    },
}

/// Parse a binary or XML model into placed parts. `None` means the file did
/// not decode as a model at all.
pub fn parse_scene(data: &[u8]) -> Option<Scene> {
    let dom = if data.starts_with(b"<roblox!") {
        rbx_binary::from_reader(data).ok()?
    } else if data.starts_with(b"<roblox") {
        rbx_xml::from_reader_default(data).ok()?
    } else {
        return None;
    };

    let mut scene = Scene::default();
    let mut stack = dom.root().children().to_vec();
    while let Some(referent) = stack.pop() {
        let Some(inst) = dom.get_by_ref(referent) else { continue };
        stack.extend_from_slice(inst.children());
        visit(&dom, inst, &mut scene);
    }
    Some(scene)
}

fn visit(dom: &WeakDom, inst: &Instance, scene: &mut Scene) {
    let class = inst.class.as_str();
    let base = match class {
        "Part" | "Seat" | "VehicleSeat" | "SpawnLocation" => Some(part_shape(inst)),
        "WedgePart" => Some(Geom::Wedge),
        "CornerWedgePart" => Some(Geom::CornerWedge),
        "TrussPart" => {
            scene.trusses += 1;
            Some(Geom::Block)
        }
        "MeshPart" => content_prop(inst, &["MeshId", "MeshContent"]).map(|mesh| Geom::MeshPart {
            mesh,
            texture: content_prop(inst, &["TextureID", "TextureContent"]),
            initial: vec3_prop(inst, "InitialSize"),
        }),
        "UnionOperation" | "IntersectOperation" => {
            scene.unions += 1;
            None
        }
        _ => None,
    };
    let Some(mut geom) = base else { return };

    let transparency = f32_prop(inst, "Transparency").unwrap_or(0.0);
    if transparency >= 0.98 {
        return;
    }
    let Some((rot, pos)) = cframe_prop(inst, "CFrame") else { return };
    let mut size = vec3_prop(inst, "Size")
        .or_else(|| vec3_prop(inst, "size"))
        .unwrap_or([1.0, 1.0, 1.0]);

    // A child SpecialMesh/BlockMesh/CylinderMesh replaces the part's own
    // shape; Decal/Texture children paint its faces.
    let mut decals = Vec::new();
    for &child_ref in inst.children() {
        let Some(child) = dom.get_by_ref(child_ref) else { continue };
        match child.class.as_str() {
            "SpecialMesh" => {
                let scale = vec3_prop(child, "Scale").unwrap_or([1.0; 3]);
                let offset = vec3_prop(child, "Offset").unwrap_or([0.0; 3]);
                let kind = enum_prop(child, "MeshType").unwrap_or(6);
                if kind == 5 {
                    // FileMesh: only real if it names a mesh asset.
                    if let Some(mesh) = content_prop(child, &["MeshId", "MeshContent"]) {
                        geom = Geom::FileMesh {
                            mesh,
                            texture: content_prop(child, &["TextureId", "TextureContent"]),
                            scale,
                            offset,
                        };
                    }
                } else {
                    // Classic mesh types render at Size * Scale with a
                    // primitive silhouette. Approximate the exotic ones.
                    geom = match kind {
                        3 | 0 => Geom::Ball,     // Sphere, Head
                        4 => Geom::Cylinder,
                        2 => Geom::Wedge,
                        11 => Geom::CornerWedge,
                        _ => Geom::Block,        // Brick, Torso, prisms…
                    };
                    for i in 0..3 {
                        size[i] *= scale[i];
                    }
                }
            }
            "BlockMesh" | "CylinderMesh" => {
                let scale = vec3_prop(child, "Scale").unwrap_or([1.0; 3]);
                geom = if child.class.as_str() == "CylinderMesh" {
                    Geom::Cylinder
                } else {
                    Geom::Block
                };
                for i in 0..3 {
                    size[i] *= scale[i];
                }
            }
            "Decal" | "Texture" => {
                let face = enum_prop(child, "Face").unwrap_or(5);
                if let Some(tex) = content_prop(child, &["Texture", "TextureContent"]) {
                    let tiling = if child.class.as_str() == "Texture" {
                        Some([
                            f32_prop(child, "StudsPerTileU").unwrap_or(2.0).max(1e-4),
                            f32_prop(child, "StudsPerTileV").unwrap_or(2.0).max(1e-4),
                        ])
                    } else {
                        None
                    };
                    decals.push(DecalRef { face, texture: tex, tiling });
                }
            }
            _ => {}
        }
    }

    scene.parts.push(ScenePart {
        name: inst.name.to_string(),
        rot,
        pos,
        size,
        color: color_prop(inst),
        transparency,
        geom,
        decals,
    });
}

/// A Part's `Shape` enum: 0 Ball, 1 Block, 2 Cylinder, 3 Wedge, 4 CornerWedge.
fn part_shape(inst: &Instance) -> Geom {
    match enum_prop(inst, "Shape").unwrap_or(1) {
        0 => Geom::Ball,
        2 => Geom::Cylinder,
        3 => Geom::Wedge,
        4 => Geom::CornerWedge,
        _ => Geom::Block,
    }
}

fn prop<'a>(inst: &'a Instance, name: &str) -> Option<&'a Variant> {
    inst.properties
        .iter()
        .find(|(k, _)| k.as_str().eq_ignore_ascii_case(name))
        .map(|(_, v)| v)
}

fn vec3_prop(inst: &Instance, name: &str) -> Option<[f32; 3]> {
    match prop(inst, name)? {
        Variant::Vector3(v) => Some([v.x, v.y, v.z]),
        _ => None,
    }
}

fn f32_prop(inst: &Instance, name: &str) -> Option<f32> {
    match prop(inst, name)? {
        Variant::Float32(f) => Some(*f),
        Variant::Float64(f) => Some(*f as f32),
        _ => None,
    }
}

fn enum_prop(inst: &Instance, name: &str) -> Option<u32> {
    match prop(inst, name)? {
        Variant::Enum(e) => Some(e.to_u32()),
        _ => None,
    }
}

fn cframe_prop(inst: &Instance, name: &str) -> Option<([[f32; 3]; 3], [f32; 3])> {
    match prop(inst, name)? {
        Variant::CFrame(cf) => {
            let m = &cf.orientation;
            Some((
                [
                    [m.x.x, m.x.y, m.x.z],
                    [m.y.x, m.y.y, m.y.z],
                    [m.z.x, m.z.y, m.z.z],
                ],
                [cf.position.x, cf.position.y, cf.position.z],
            ))
        }
        _ => None,
    }
}

fn color_prop(inst: &Instance) -> [f32; 3] {
    match prop(inst, "Color3uint8").or_else(|| prop(inst, "Color")) {
        Some(Variant::Color3uint8(c)) => {
            [c.r as f32 / 255.0, c.g as f32 / 255.0, c.b as f32 / 255.0]
        }
        Some(Variant::Color3(c)) => [c.r, c.g, c.b],
        Some(Variant::BrickColor(bc)) => {
            let c = bc.to_color3uint8();
            [c.r as f32 / 255.0, c.g as f32 / 255.0, c.b as f32 / 255.0]
        }
        _ => [0.64, 0.64, 0.64],
    }
}

/// Read a Content-ish property and pull the asset id out of its URI.
fn content_prop(inst: &Instance, names: &[&str]) -> Option<u64> {
    for name in names {
        if let Some(v) = prop(inst, name) {
            if let Some(text) = as_text(v) {
                if let Some(id) = extract_id(&text) {
                    return Some(id);
                }
            }
        }
    }
    None
}
