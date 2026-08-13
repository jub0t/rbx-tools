//! Assembled-scene glTF export.
//!
//! Where `gltf.rs` writes one downloaded mesh, this writes a whole toolbox
//! model: every Part placed by its CFrame, primitive shapes generated from
//! Size, downloaded meshes stretched into their MeshParts, and decals mapped
//! onto the block faces they were painted on.
//!
//! Geometry is shared: one unit cube serves every block in the model, with
//! the part's size baked into its node matrix. Materials are deduplicated by
//! colour/transparency/texture, and a glTF mesh exists per (geometry,
//! material set) pair so sharing never crosses a material boundary.

use std::collections::{BTreeMap, HashMap};
use std::path::Path;

use rbx_asset::{DecalRef, Geom, Scene, ScenePart};
use rbx_mesh::Mesh;
use serde_json::{json, Value};

const SEG: usize = 24; // cylinder/sphere slices
const STACKS: usize = 12; // sphere stacks

pub struct Stats {
    pub placed: usize,
    /// Parts dropped because their mesh asset never downloaded.
    pub missing_meshes: usize,
}

/// Raw geometry for one glTF primitive, before packing.
struct PrimData {
    pos: Vec<[f32; 3]>,
    nrm: Vec<[f32; 3]>,
    uv: Vec<[f32; 2]>,
    idx: Vec<u32>,
    /// NormalId of the block face this primitive covers, when split for decals.
    face: Option<u32>,
}

/// A packed primitive: accessor indices into the shared buffer.
#[derive(Clone)]
struct PrimAcc {
    pos: usize,
    nrm: usize,
    uv: usize,
    idx: usize,
    face: Option<u32>,
}

#[derive(Clone, PartialEq, Eq, Hash)]
enum GeomKey {
    Block,
    /// Block split into six per-face primitives, for decalled parts.
    BlockFaces,
    Wedge,
    CornerWedge,
    Cylinder,
    Ball,
    /// Downloaded mesh; `centered` recentres it on its bounding box the way
    /// MeshPart does.
    File { id: u64, centered: bool },
}

#[derive(Clone, PartialEq, Eq, Hash)]
enum MatKey {
    /// (rgb, transparency in thousandths)
    Color([u8; 3], u16),
    /// (texture asset id, transparency in thousandths, UV repeat in
    /// thousandths — how many times the image tiles across the face)
    Tex(u64, u16, [u32; 2]),
}

struct Packer {
    bin: Vec<u8>,
    views: Vec<Value>,
    accessors: Vec<Value>,
}

impl Packer {
    fn new() -> Self {
        Packer { bin: Vec::new(), views: Vec::new(), accessors: Vec::new() }
    }

    fn view(&mut self, bytes: &[u8], target: u32) -> usize {
        let offset = self.bin.len();
        self.bin.extend_from_slice(bytes);
        self.views.push(json!({
            "buffer": 0, "byteOffset": offset, "byteLength": bytes.len(), "target": target
        }));
        self.views.len() - 1
    }

    fn push_prim(&mut self, p: &PrimData) -> PrimAcc {
        let mut min = [f32::INFINITY; 3];
        let mut max = [f32::NEG_INFINITY; 3];
        let mut bytes = Vec::with_capacity(p.pos.len() * 12);
        for v in &p.pos {
            for i in 0..3 {
                min[i] = min[i].min(v[i]);
                max[i] = max[i].max(v[i]);
                bytes.extend_from_slice(&v[i].to_le_bytes());
            }
        }
        let pos_view = self.view(&bytes, 34962);
        self.accessors.push(json!({
            "bufferView": pos_view, "componentType": 5126, "count": p.pos.len(),
            "type": "VEC3", "min": min.to_vec(), "max": max.to_vec()
        }));
        let pos = self.accessors.len() - 1;

        bytes = Vec::with_capacity(p.nrm.len() * 12);
        for v in &p.nrm {
            for c in v {
                bytes.extend_from_slice(&c.to_le_bytes());
            }
        }
        let view = self.view(&bytes, 34962);
        self.accessors.push(json!({
            "bufferView": view, "componentType": 5126, "count": p.nrm.len(), "type": "VEC3"
        }));
        let nrm = self.accessors.len() - 1;

        bytes = Vec::with_capacity(p.uv.len() * 8);
        for v in &p.uv {
            for c in v {
                bytes.extend_from_slice(&c.to_le_bytes());
            }
        }
        let view = self.view(&bytes, 34962);
        self.accessors.push(json!({
            "bufferView": view, "componentType": 5126, "count": p.uv.len(), "type": "VEC2"
        }));
        let uv = self.accessors.len() - 1;

        bytes = Vec::with_capacity(p.idx.len() * 4);
        for i in &p.idx {
            bytes.extend_from_slice(&i.to_le_bytes());
        }
        let view = self.view(&bytes, 34963);
        self.accessors.push(json!({
            "bufferView": view, "componentType": 5125, "count": p.idx.len(), "type": "SCALAR"
        }));
        let idx = self.accessors.len() - 1;

        PrimAcc { pos, nrm, uv, idx, face: p.face }
    }
}

/// Write the assembled scene as `.gltf` + `.bin`, referencing textures that
/// are already on disk next to it.
pub fn write(
    scene: &Scene,
    path: &Path,
    meshes: &BTreeMap<u64, &Mesh>,
    texture_files: &BTreeMap<u64, String>,
    scale: f32,
) -> std::io::Result<Stats> {
    let stem = path.file_stem().unwrap_or_default().to_string_lossy().to_string();
    let bin_name = format!("{stem}.bin");

    let mut packer = Packer::new();
    let mut geom_cache: HashMap<GeomKey, Vec<PrimAcc>> = HashMap::new();
    let mut mat_cache: HashMap<MatKey, usize> = HashMap::new();
    let mut materials: Vec<Value> = Vec::new();
    let mut image_cache: HashMap<u64, usize> = HashMap::new();
    let mut images: Vec<Value> = Vec::new();
    let mut mesh_cache: HashMap<(GeomKey, Vec<usize>), usize> = HashMap::new();
    let mut meshes_json: Vec<Value> = Vec::new();
    let mut nodes: Vec<Value> = Vec::new();
    let mut missing = 0usize;

    for part in &scene.parts {
        let key = match &part.geom {
            Geom::Block if part.decals.is_empty() => GeomKey::Block,
            Geom::Block => GeomKey::BlockFaces,
            Geom::Wedge => GeomKey::Wedge,
            Geom::CornerWedge => GeomKey::CornerWedge,
            Geom::Cylinder => GeomKey::Cylinder,
            Geom::Ball => GeomKey::Ball,
            Geom::FileMesh { mesh, .. } => GeomKey::File { id: *mesh, centered: false },
            Geom::MeshPart { mesh, .. } => GeomKey::File { id: *mesh, centered: true },
        };

        // Pack the geometry once per distinct key.
        if !geom_cache.contains_key(&key) {
            let prims = match &key {
                GeomKey::Block => vec![merge(block_faces())],
                GeomKey::BlockFaces => block_faces(),
                GeomKey::Wedge => vec![wedge()],
                GeomKey::CornerWedge => vec![corner_wedge()],
                GeomKey::Cylinder => vec![cylinder()],
                GeomKey::Ball => vec![ball()],
                GeomKey::File { id, centered } => match meshes.get(id) {
                    Some(m) => vec![from_mesh(m, *centered)],
                    None => {
                        missing += 1;
                        continue;
                    }
                },
            };
            let packed = prims.iter().map(|p| packer.push_prim(p)).collect();
            geom_cache.insert(key.clone(), packed);
        }
        let Some(prims) = geom_cache.get(&key).cloned() else {
            continue;
        };

        // One material per primitive: decalled faces get the decal texture,
        // everything else the part colour (or the mesh texture).
        let transp = (part.transparency.clamp(0.0, 1.0) * 1000.0) as u16;
        let base_tex = match &part.geom {
            Geom::FileMesh { texture, .. } | Geom::MeshPart { texture, .. } => {
                texture.filter(|t| texture_files.contains_key(t))
            }
            _ => None,
        };
        let base_key = match base_tex {
            Some(t) => MatKey::Tex(t, transp, [1000, 1000]),
            None => MatKey::Color(
                [
                    (part.color[0] * 255.0) as u8,
                    (part.color[1] * 255.0) as u8,
                    (part.color[2] * 255.0) as u8,
                ],
                transp,
            ),
        };

        let mut mat_ids = Vec::with_capacity(prims.len());
        for prim in &prims {
            let key = match prim.face.and_then(|f| decal_for_face(part, f)) {
                Some(d) if texture_files.contains_key(&d.texture) => {
                    MatKey::Tex(d.texture, transp, repeat(part, &d))
                }
                _ => base_key.clone(),
            };
            let mat = *mat_cache.entry(key.clone()).or_insert_with(|| {
                materials.push(material_json(
                    &key,
                    part.color,
                    texture_files,
                    &mut image_cache,
                    &mut images,
                ));
                materials.len() - 1
            });
            mat_ids.push(mat);
        }

        let mesh_idx = *mesh_cache.entry((key.clone(), mat_ids.clone())).or_insert_with(|| {
            let prim_json: Vec<Value> = prims
                .iter()
                .zip(&mat_ids)
                .map(|(p, m)| {
                    json!({
                        "attributes": { "POSITION": p.pos, "NORMAL": p.nrm, "TEXCOORD_0": p.uv },
                        "indices": p.idx,
                        "material": m
                    })
                })
                .collect();
            meshes_json.push(json!({ "primitives": prim_json }));
            meshes_json.len() - 1
        });

        nodes.push(json!({
            "name": part.name,
            "matrix": node_matrix(part, meshes, scale),
            "mesh": mesh_idx
        }));
    }

    if nodes.is_empty() {
        return Ok(Stats { placed: 0, missing_meshes: missing });
    }

    let node_ids: Vec<usize> = (0..nodes.len()).collect();
    let textures_json: Vec<Value> = (0..images.len())
        .map(|i| json!({ "source": i, "sampler": 0 }))
        .collect();

    let mut doc = json!({
        "asset": { "version": "2.0", "generator": "rbxfetch" },
        "scene": 0,
        "scenes": [ { "nodes": node_ids } ],
        "nodes": nodes,
        "meshes": meshes_json,
        "materials": materials,
        "buffers": [ { "uri": bin_name, "byteLength": packer.bin.len() } ],
        "bufferViews": packer.views,
        "accessors": packer.accessors,
    });
    if !images.is_empty() {
        doc["images"] = Value::Array(images);
        doc["textures"] = Value::Array(textures_json);
        doc["samplers"] = json!([{ "wrapS": 10497, "wrapT": 10497 }]);
    }
    let tiled = mat_cache
        .keys()
        .any(|k| matches!(k, MatKey::Tex(_, _, rep) if *rep != [1000, 1000]));
    if tiled {
        doc["extensionsUsed"] = json!(["KHR_texture_transform"]);
    }

    std::fs::write(path.with_file_name(&bin_name), &packer.bin)?;
    std::fs::write(path, serde_json::to_vec_pretty(&doc)?)?;
    Ok(Stats { placed: nodes.len(), missing_meshes: missing })
}

fn decal_for_face(part: &ScenePart, face: u32) -> Option<DecalRef> {
    part.decals.iter().find(|d| d.face == face).copied()
}

/// How many times a face's texture tiles, in thousandths. Decals stretch
/// (1x); Texture instances repeat every StudsPerTile studs.
fn repeat(part: &ScenePart, d: &DecalRef) -> [u32; 2] {
    let Some(spt) = d.tiling else { return [1000, 1000] };
    // Face extents in studs, (U, V) as the unit cube's UVs run.
    let s = part.size;
    let (u, v) = match d.face {
        0 | 3 => (s[2], s[1]), // ±X
        1 | 4 => (s[0], s[2]), // ±Y
        _ => (s[0], s[1]),     // ±Z
    };
    [
        ((u / spt[0] * 1000.0).round().max(1.0)) as u32,
        ((v / spt[1] * 1000.0).round().max(1.0)) as u32,
    ]
}

fn material_json(
    key: &MatKey,
    color: [f32; 3],
    texture_files: &BTreeMap<u64, String>,
    image_cache: &mut HashMap<u64, usize>,
    images: &mut Vec<Value>,
) -> Value {
    let (transp, mut pbr) = match key {
        MatKey::Color(rgb, t) => (
            *t,
            json!({
                "baseColorFactor": [
                    rgb[0] as f32 / 255.0, rgb[1] as f32 / 255.0, rgb[2] as f32 / 255.0,
                    1.0 - *t as f32 / 1000.0
                ],
                "metallicFactor": 0.0, "roughnessFactor": 1.0
            }),
        ),
        MatKey::Tex(id, t, rep) => {
            let img = *image_cache.entry(*id).or_insert_with(|| {
                images.push(json!({ "uri": texture_files[id] }));
                images.len() - 1
            });
            let _ = color;
            let mut tex = json!({ "index": img });
            if *rep != [1000, 1000] {
                tex["extensions"] = json!({
                    "KHR_texture_transform": {
                        "scale": [rep[0] as f32 / 1000.0, rep[1] as f32 / 1000.0]
                    }
                });
            }
            (
                *t,
                json!({
                    "baseColorTexture": tex,
                    "baseColorFactor": [1.0, 1.0, 1.0, 1.0 - *t as f32 / 1000.0],
                    "metallicFactor": 0.0, "roughnessFactor": 1.0
                }),
            )
        }
    };
    if let MatKey::Tex(..) = key {
        // Textures keep their own alpha even on opaque parts.
        pbr["baseColorFactor"][3] = json!(1.0f32.min(1.0 - transp as f32 / 1000.0));
    }
    let blend = transp > 10 || matches!(key, MatKey::Tex(..));
    let mut mat = json!({ "pbrMetallicRoughness": pbr, "doubleSided": true });
    if blend {
        mat["alphaMode"] = json!("BLEND");
    }
    mat
}

/// Column-major 4x4 node matrix: translate * rotate * per-axis scale.
fn node_matrix(part: &ScenePart, meshes: &BTreeMap<u64, &Mesh>, g: f32) -> Vec<f32> {
    // Per-local-axis scale, and an extra translation in part-local space.
    let (s, local_off) = match &part.geom {
        Geom::FileMesh { scale, offset, .. } => (*scale, *offset),
        Geom::MeshPart { mesh, initial, .. } => {
            let authored = initial.or_else(|| {
                meshes.get(mesh).map(|m| {
                    let (min, max) = bounds(m);
                    [max[0] - min[0], max[1] - min[1], max[2] - min[2]]
                })
            });
            let s = match authored {
                Some(a) => [
                    safe_div(part.size[0], a[0]),
                    safe_div(part.size[1], a[1]),
                    safe_div(part.size[2], a[2]),
                ],
                None => [1.0, 1.0, 1.0],
            };
            (s, [0.0, 0.0, 0.0])
        }
        _ => (part.size, [0.0, 0.0, 0.0]),
    };

    // rot holds matrix rows; columns are the part's local axes in world space.
    let col = |j: usize| [part.rot[0][j], part.rot[1][j], part.rot[2][j]];
    let (c0, c1, c2) = (col(0), col(1), col(2));

    let mut t = part.pos;
    for i in 0..3 {
        t[i] += c0[i] * local_off[0] + c1[i] * local_off[1] + c2[i] * local_off[2];
    }

    let mut m = vec![0.0f32; 16];
    for i in 0..3 {
        m[i] = c0[i] * s[0] * g;
        m[4 + i] = c1[i] * s[1] * g;
        m[8 + i] = c2[i] * s[2] * g;
        m[12 + i] = t[i] * g;
    }
    m[15] = 1.0;
    m
}

fn safe_div(a: f32, b: f32) -> f32 {
    if b.abs() < 1e-6 { 1.0 } else { a / b }
}

fn bounds(m: &Mesh) -> ([f32; 3], [f32; 3]) {
    let mut min = [f32::INFINITY; 3];
    let mut max = [f32::NEG_INFINITY; 3];
    for v in &m.vertices {
        for i in 0..3 {
            min[i] = min[i].min(v.position[i]);
            max[i] = max[i].max(v.position[i]);
        }
    }
    (min, max)
}

fn from_mesh(m: &Mesh, centered: bool) -> PrimData {
    let shift = if centered {
        let (min, max) = bounds(m);
        [(min[0] + max[0]) / 2.0, (min[1] + max[1]) / 2.0, (min[2] + max[2]) / 2.0]
    } else {
        [0.0; 3]
    };
    PrimData {
        pos: m
            .vertices
            .iter()
            .map(|v| {
                [
                    v.position[0] - shift[0],
                    v.position[1] - shift[1],
                    v.position[2] - shift[2],
                ]
            })
            .collect(),
        nrm: m.vertices.iter().map(|v| v.normal).collect(),
        uv: m.vertices.iter().map(|v| v.uv).collect(),
        idx: m.lod0().iter().flatten().copied().collect(),
        face: None,
    }
}

/// Merge per-face primitives into one, dropping the face tags.
fn merge(prims: Vec<PrimData>) -> PrimData {
    let mut out = PrimData { pos: vec![], nrm: vec![], uv: vec![], idx: vec![], face: None };
    for p in prims {
        let base = out.pos.len() as u32;
        out.pos.extend(p.pos);
        out.nrm.extend(p.nrm);
        out.uv.extend(p.uv);
        out.idx.extend(p.idx.iter().map(|i| i + base));
    }
    out
}

/// The six faces of a unit cube, tagged with Roblox NormalIds:
/// 0 Right +X, 1 Top +Y, 2 Back +Z, 3 Left -X, 4 Bottom -Y, 5 Front -Z.
fn block_faces() -> Vec<PrimData> {
    let face = |n: [f32; 3], up: [f32; 3], right: [f32; 3], id: u32| {
        let corner = |su: f32, sv: f32| {
            // (su, sv) walk screen-right and screen-down from the top-left.
            [
                n[0] * 0.5 + up[0] * (0.5 - sv) + right[0] * (su - 0.5),
                n[1] * 0.5 + up[1] * (0.5 - sv) + right[1] * (su - 0.5),
                n[2] * 0.5 + up[2] * (0.5 - sv) + right[2] * (su - 0.5),
            ]
        };
        PrimData {
            pos: vec![corner(0.0, 0.0), corner(0.0, 1.0), corner(1.0, 1.0), corner(1.0, 0.0)],
            nrm: vec![n; 4],
            uv: vec![[0.0, 0.0], [0.0, 1.0], [1.0, 1.0], [1.0, 0.0]],
            idx: vec![0, 1, 2, 0, 2, 3],
            face: Some(id),
        }
    };
    vec![
        face([1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, -1.0], 0),
        face([0.0, 1.0, 0.0], [0.0, 0.0, -1.0], [1.0, 0.0, 0.0], 1),
        face([0.0, 0.0, 1.0], [0.0, 1.0, 0.0], [1.0, 0.0, 0.0], 2),
        face([-1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0], 3),
        face([0.0, -1.0, 0.0], [0.0, 0.0, 1.0], [1.0, 0.0, 0.0], 4),
        face([0.0, 0.0, -1.0], [0.0, 1.0, 0.0], [-1.0, 0.0, 0.0], 5),
    ]
}

/// Ramp descending toward the front (-Z), vertical face at the back.
fn wedge() -> PrimData {
    let a = [-0.5, -0.5, -0.5];
    let b = [0.5, -0.5, -0.5];
    let c = [0.5, -0.5, 0.5];
    let d = [-0.5, -0.5, 0.5];
    let e = [-0.5, 0.5, 0.5];
    let f = [0.5, 0.5, 0.5];
    let s = 0.5f32.sqrt();
    flat(vec![
        (vec![a, b, c, a, c, d], [0.0, -1.0, 0.0]), // bottom
        (vec![d, c, f, d, f, e], [0.0, 0.0, 1.0]),  // back
        (vec![b, a, e, b, e, f], [0.0, s, -s]),     // slope
        (vec![a, d, e], [-1.0, 0.0, 0.0]),          // left
        (vec![b, f, c], [1.0, 0.0, 0.0]),           // right
    ])
}

/// Apex over the back-right bottom corner; slopes face front and left.
fn corner_wedge() -> PrimData {
    let a = [-0.5, -0.5, -0.5];
    let b = [0.5, -0.5, -0.5];
    let c = [0.5, -0.5, 0.5];
    let d = [-0.5, -0.5, 0.5];
    let p = [0.5, 0.5, 0.5];
    let s = 0.5f32.sqrt();
    flat(vec![
        (vec![a, b, c, a, c, d], [0.0, -1.0, 0.0]), // bottom
        (vec![b, p, c], [1.0, 0.0, 0.0]),           // right
        (vec![d, c, p], [0.0, 0.0, 1.0]),           // back
        (vec![b, a, p], [0.0, s, -s]),              // front slope
        (vec![a, d, p], [-s, s, 0.0]),              // left slope
    ])
}

/// Turn (triangle list, shared normal) groups into one flat-shaded primitive.
fn flat(groups: Vec<(Vec<[f32; 3]>, [f32; 3])>) -> PrimData {
    let mut out = PrimData { pos: vec![], nrm: vec![], uv: vec![], idx: vec![], face: None };
    for (verts, n) in groups {
        for v in verts {
            out.idx.push(out.pos.len() as u32);
            // Cheap planar UVs from whichever axes the face spans.
            out.uv.push(if n[1].abs() > 0.5 {
                [v[0] + 0.5, v[2] + 0.5]
            } else if n[0].abs() > 0.5 {
                [v[2] + 0.5, 0.5 - v[1]]
            } else {
                [v[0] + 0.5, 0.5 - v[1]]
            });
            out.pos.push(v);
            out.nrm.push(n);
        }
    }
    out
}

/// Cylinder along local X, matching Roblox's Part cylinder.
fn cylinder() -> PrimData {
    let mut out = PrimData { pos: vec![], nrm: vec![], uv: vec![], idx: vec![], face: None };
    let ring = |theta: f32| (theta.cos() * 0.5, theta.sin() * 0.5);

    // Side: two smooth-normal rings.
    for i in 0..=SEG {
        let theta = i as f32 / SEG as f32 * std::f32::consts::TAU;
        let (y, z) = ring(theta);
        for x in [0.5f32, -0.5] {
            out.pos.push([x, y, z]);
            out.nrm.push([0.0, y * 2.0, z * 2.0]);
            out.uv.push([i as f32 / SEG as f32, 0.5 - x]);
        }
    }
    for i in 0..SEG as u32 {
        let (a, b, c, d) = (i * 2, i * 2 + 1, i * 2 + 3, i * 2 + 2);
        out.idx.extend([a, b, c, a, c, d]);
    }

    // Caps: a fan around each centre.
    for (x, n) in [(0.5f32, [1.0f32, 0.0, 0.0]), (-0.5, [-1.0, 0.0, 0.0])] {
        let center = out.pos.len() as u32;
        out.pos.push([x, 0.0, 0.0]);
        out.nrm.push(n);
        out.uv.push([0.5, 0.5]);
        for i in 0..=SEG {
            let theta = i as f32 / SEG as f32 * std::f32::consts::TAU;
            let (y, z) = ring(theta);
            out.pos.push([x, y, z]);
            out.nrm.push(n);
            out.uv.push([y + 0.5, z + 0.5]);
        }
        for i in 0..SEG as u32 {
            if x > 0.0 {
                out.idx.extend([center, center + 1 + i, center + 2 + i]);
            } else {
                out.idx.extend([center, center + 2 + i, center + 1 + i]);
            }
        }
    }
    out
}

fn ball() -> PrimData {
    let mut out = PrimData { pos: vec![], nrm: vec![], uv: vec![], idx: vec![], face: None };
    for i in 0..=STACKS {
        let phi = i as f32 / STACKS as f32 * std::f32::consts::PI;
        for j in 0..=SEG {
            let theta = j as f32 / SEG as f32 * std::f32::consts::TAU;
            let n = [phi.sin() * theta.cos(), phi.cos(), phi.sin() * theta.sin()];
            out.pos.push([n[0] * 0.5, n[1] * 0.5, n[2] * 0.5]);
            out.nrm.push(n);
            out.uv.push([j as f32 / SEG as f32, i as f32 / STACKS as f32]);
        }
    }
    let w = (SEG + 1) as u32;
    for i in 0..STACKS as u32 {
        for j in 0..SEG as u32 {
            let tl = i * w + j;
            let bl = (i + 1) * w + j;
            out.idx.extend([tl, bl + 1, bl, tl, tl + 1, bl + 1]);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Winding must agree with the stored vertex normals, or Blender shows
    /// inside-out shapes: each triangle's edge cross product has to point the
    /// same way as its first vertex's normal.
    fn assert_outward(p: &PrimData, name: &str) {
        for tri in p.idx.chunks(3) {
            let [a, b, c] = [
                p.pos[tri[0] as usize],
                p.pos[tri[1] as usize],
                p.pos[tri[2] as usize],
            ];
            let e1 = [b[0] - a[0], b[1] - a[1], b[2] - a[2]];
            let e2 = [c[0] - b[0], c[1] - b[1], c[2] - b[2]];
            let n = [
                e1[1] * e2[2] - e1[2] * e2[1],
                e1[2] * e2[0] - e1[0] * e2[2],
                e1[0] * e2[1] - e1[1] * e2[0],
            ];
            let vn = p.nrm[tri[0] as usize];
            let dot = n[0] * vn[0] + n[1] * vn[1] + n[2] * vn[2];
            // Degenerate pole triangles on the sphere legitimately hit zero.
            assert!(
                dot > -1e-4,
                "{name}: triangle {tri:?} winds against its normal (dot {dot})"
            );
        }
    }

    #[test]
    fn primitives_wind_outward() {
        for f in block_faces() {
            assert_outward(&f, "block");
        }
        assert_outward(&wedge(), "wedge");
        assert_outward(&corner_wedge(), "corner_wedge");
        assert_outward(&cylinder(), "cylinder");
        assert_outward(&ball(), "ball");
    }

    #[test]
    fn block_covers_all_six_faces() {
        let faces: Vec<u32> = block_faces().iter().filter_map(|f| f.face).collect();
        assert_eq!(faces, vec![0, 1, 2, 3, 4, 5]);
    }
}
