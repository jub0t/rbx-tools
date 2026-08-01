//! Split a composited avatar OBJ into named parts and build a rigged glTF.
//!
//! The 3D thumbnail service returns one merged OBJ whose `g` groups are the
//! individual body parts and accessory handles, anonymously named `Player1`,
//! `Handle1`, and so on. An R15 body is always exactly 15 `Player` groups and
//! an R6 body exactly 6, so the parts can be identified geometrically: sides
//! by the sign of the centre X, arm versus leg by distance from the spine,
//! segments within a limb by height. Roblox characters face -Z, which puts
//! the anatomical left at negative X.
//!
//! The rig itself is a glTF skin: one joint per part in a humanoid hierarchy,
//! every vertex rigidly weighted to its part's joint, pivots at the anatomical
//! attachment point (shoulder at the top of the upper arm, neck at the bottom
//! of the head). Blender imports that as an armature with the mesh bound,
//! ready to pose.

use std::collections::BTreeMap;
use std::path::Path;

use serde_json::{json, Value};

pub struct Part {
    pub name: String,
    pub material: String,
    pub positions: Vec<[f32; 3]>,
    pub normals: Vec<[f32; 3]>,
    pub uvs: Vec<[f32; 2]>,
    pub faces: Vec<[u32; 3]>,
}

impl Part {
    fn bbox(&self) -> ([f32; 3], [f32; 3]) {
        let mut min = [f32::INFINITY; 3];
        let mut max = [f32::NEG_INFINITY; 3];
        for p in &self.positions {
            for i in 0..3 {
                min[i] = min[i].min(p[i]);
                max[i] = max[i].max(p[i]);
            }
        }
        (min, max)
    }

    fn center(&self) -> [f32; 3] {
        let (min, max) = self.bbox();
        [
            (min[0] + max[0]) / 2.0,
            (min[1] + max[1]) / 2.0,
            (min[2] + max[2]) / 2.0,
        ]
    }

    /// Where the part attaches to its parent, which is where a bone should
    /// pivot: limbs hang from their top, the head sits on the neck below it.
    fn pivot(&self) -> [f32; 3] {
        let (min, max) = self.bbox();
        let c = self.center();
        if self.name == "Head" {
            [c[0], min[1], c[2]]
        } else if self.name.contains("Arm")
            || self.name.contains("Leg")
            || self.name.contains("Hand")
            || self.name.contains("Foot")
        {
            [c[0], max[1], c[2]]
        } else {
            c
        }
    }
}

/// Parse the merged OBJ text into per-group parts with re-indexed geometry.
pub fn parse_obj(text: &str) -> Vec<Part> {
    let mut vs: Vec<[f32; 3]> = Vec::new();
    let mut vts: Vec<[f32; 2]> = Vec::new();
    let mut vns: Vec<[f32; 3]> = Vec::new();
    let mut parts: Vec<Part> = Vec::new();
    // (position, uv, normal) global indices -> local vertex index in the
    // current part.
    let mut remap: BTreeMap<(usize, usize, usize), u32> = BTreeMap::new();

    let floats = |rest: &str, n: usize| -> Vec<f32> {
        rest.split_whitespace()
            .take(n)
            .filter_map(|t| t.parse().ok())
            .collect()
    };

    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("v ") {
            let f = floats(rest, 3);
            if f.len() == 3 {
                vs.push([f[0], f[1], f[2]]);
            }
        } else if let Some(rest) = line.strip_prefix("vt ") {
            let f = floats(rest, 2);
            if f.len() == 2 {
                vts.push([f[0], f[1]]);
            }
        } else if let Some(rest) = line.strip_prefix("vn ") {
            let f = floats(rest, 3);
            if f.len() == 3 {
                vns.push([f[0], f[1], f[2]]);
            }
        } else if let Some(rest) = line.strip_prefix("g ") {
            parts.push(Part {
                name: rest.trim().to_string(),
                material: String::new(),
                positions: Vec::new(),
                normals: Vec::new(),
                uvs: Vec::new(),
                faces: Vec::new(),
            });
            remap.clear();
        } else if let Some(rest) = line.strip_prefix("usemtl ") {
            if let Some(p) = parts.last_mut() {
                if p.material.is_empty() {
                    p.material = rest.trim().to_string();
                }
            }
        } else if let Some(rest) = line.strip_prefix("f ") {
            let Some(part) = parts.last_mut() else { continue };
            let mut local: Vec<u32> = Vec::new();
            for token in rest.split_whitespace() {
                let mut it = token.split('/');
                let vi = it.next().and_then(|t| t.parse::<usize>().ok());
                let ti = it.next().and_then(|t| t.parse::<usize>().ok());
                let ni = it.next().and_then(|t| t.parse::<usize>().ok());
                let Some(vi) = vi.filter(|&i| i >= 1 && i <= vs.len()) else { continue };
                let key = (vi, ti.unwrap_or(0), ni.unwrap_or(0));
                let idx = *remap.entry(key).or_insert_with(|| {
                    part.positions.push(vs[vi - 1]);
                    part.uvs.push(
                        ti.and_then(|t| vts.get(t - 1).copied()).unwrap_or([0.0, 0.0]),
                    );
                    part.normals.push(
                        ni.and_then(|n| vns.get(n - 1).copied())
                            .unwrap_or([0.0, 0.0, 0.0]),
                    );
                    (part.positions.len() - 1) as u32
                });
                local.push(idx);
            }
            // Fan-triangulate; OBJ faces may be quads.
            for i in 2..local.len() {
                part.faces.push([local[0], local[i - 1], local[i]]);
            }
        }
    }

    parts.retain(|p| !p.faces.is_empty());
    for p in &mut parts {
        if p.normals.iter().all(|n| *n == [0.0, 0.0, 0.0]) {
            p.normals = rbx_mesh::compute_normals(&p.positions, &p.faces);
        }
    }
    parts
}

/// Rename anonymous `PlayerN` groups to R15/R6 part names, identified purely
/// from geometry. Anything that does not classify cleanly keeps its name.
pub fn name_parts(parts: &mut [Part]) {
    let body: Vec<usize> = (0..parts.len())
        .filter(|&i| parts[i].name.starts_with("Player"))
        .collect();
    let (n_side, n_center) = match body.len() {
        15 => (6, 3),
        6 => (2, 2),
        _ => return,
    };
    let r15 = body.len() == 15;
    let centers: Vec<[f32; 3]> = body.iter().map(|&i| parts[i].center()).collect();

    let mut by_x: Vec<usize> = (0..body.len()).collect();
    by_x.sort_by(|&a, &b| centers[a][0].total_cmp(&centers[b][0]));
    let left = &by_x[..n_side];
    let center = &by_x[n_side..n_side + n_center];
    let right = &by_x[n_side + n_center..];

    let mut names: Vec<Option<&str>> = vec![None; body.len()];

    let mut spine: Vec<usize> = center.to_vec();
    spine.sort_by(|&a, &b| centers[b][1].total_cmp(&centers[a][1]));
    let spine_names: &[&str] = if r15 {
        &["Head", "UpperTorso", "LowerTorso"]
    } else {
        &["Head", "Torso"]
    };
    for (&i, &nm) in spine.iter().zip(spine_names) {
        names[i] = Some(nm);
    }

    let fixup = |nm: &'static str| if r15 { nm } else { r6_fixup(nm) };

    for (side, arm_names, leg_names) in [
        (left, R15_LEFT_ARM, R15_LEFT_LEG),
        (right, R15_RIGHT_ARM, R15_RIGHT_LEG),
    ] {
        // The arm chain hangs further from the spine than the leg chain.
        let mut s: Vec<usize> = side.to_vec();
        s.sort_by(|&a, &b| centers[b][0].abs().total_cmp(&centers[a][0].abs()));
        let (arm, leg) = s.split_at(s.len() / 2);
        for (chain, chain_names) in [(arm, arm_names), (leg, leg_names)] {
            let mut c: Vec<usize> = chain.to_vec();
            c.sort_by(|&a, &b| centers[b][1].total_cmp(&centers[a][1]));
            let picked: &[&str] = if r15 { chain_names } else { &chain_names[..1] };
            for (&i, &nm) in c.iter().zip(picked) {
                names[i] = Some(fixup(nm));
            }
        }
    }

    for (slot, &part_idx) in body.iter().enumerate() {
        if let Some(nm) = names[slot] {
            parts[part_idx].name = nm.to_string();
        }
    }
}

// R6 uses only the first entry of each chain ("LeftArm", not "LeftUpperArm").
const R15_LEFT_ARM: &[&str] = &["LeftUpperArm", "LeftLowerArm", "LeftHand"];
const R15_LEFT_LEG: &[&str] = &["LeftUpperLeg", "LeftLowerLeg", "LeftFoot"];
const R15_RIGHT_ARM: &[&str] = &["RightUpperArm", "RightLowerArm", "RightHand"];
const R15_RIGHT_LEG: &[&str] = &["RightUpperLeg", "RightLowerLeg", "RightFoot"];

// R6 reuses the first slot of each R15 chain table, under R6's own spellings.
fn r6_fixup(name: &'static str) -> &'static str {
    match name {
        "LeftUpperArm" => "LeftArm",
        "RightUpperArm" => "RightArm",
        "LeftUpperLeg" => "LeftLeg",
        "RightUpperLeg" => "RightLeg",
        other => other,
    }
}

/// Humanoid bone hierarchy: which part a part's joint hangs from.
fn parent_of(name: &str) -> Option<&'static str> {
    Some(match name {
        "UpperTorso" => "LowerTorso",
        "Head" => "UpperTorso",
        "LeftUpperArm" | "RightUpperArm" => "UpperTorso",
        "LeftLowerArm" => "LeftUpperArm",
        "RightLowerArm" => "RightUpperArm",
        "LeftHand" => "LeftLowerArm",
        "RightHand" => "RightLowerArm",
        "LeftUpperLeg" | "RightUpperLeg" => "LowerTorso",
        "LeftLowerLeg" => "LeftUpperLeg",
        "RightLowerLeg" => "RightUpperLeg",
        "LeftFoot" => "LeftLowerLeg",
        "RightFoot" => "RightLowerLeg",
        "LeftArm" | "RightArm" | "LeftLeg" | "RightLeg" => "Torso",
        _ => return None,
    })
}

/// One MTL material, as much of it as the export uses.
#[derive(Default, Clone)]
pub struct MtlInfo {
    pub kd: Option<[f32; 3]>,
    pub map: Option<String>,
}

/// Parse the (already texture-rewritten) MTL for diffuse colours and maps.
pub fn materials(mtl: &str) -> BTreeMap<String, MtlInfo> {
    let mut out: BTreeMap<String, MtlInfo> = BTreeMap::new();
    let mut current = String::new();
    for line in mtl.lines() {
        let line = line.trim();
        if let Some(rest) = line.strip_prefix("newmtl ") {
            current = rest.trim().to_string();
            out.entry(current.clone()).or_default();
        } else if let Some(rest) = line.strip_prefix("Kd ") {
            let f: Vec<f32> = rest
                .split_whitespace()
                .take(3)
                .filter_map(|t| t.parse().ok())
                .collect();
            if f.len() == 3 {
                if let Some(m) = out.get_mut(&current) {
                    m.kd = Some([f[0], f[1], f[2]]);
                }
            }
        } else if let Some(rest) = line.strip_prefix("map_Kd ") {
            if let Some(m) = out.get_mut(&current) {
                m.map = Some(rest.trim().to_string());
            }
        }
    }
    out
}

/// Write each part as its own OBJ under `dir`, world placement preserved.
pub fn write_parts(parts: &[Part], dir: &Path, mtl_name: &str) -> std::io::Result<usize> {
    std::fs::create_dir_all(dir)?;
    for (i, p) in parts.iter().enumerate() {
        let mut s = String::new();
        s.push_str(&format!("mtllib ../{mtl_name}\ng {}\nusemtl {}\n", p.name, p.material));
        for v in &p.positions {
            s.push_str(&format!("v {} {} {}\n", v[0], v[1], v[2]));
        }
        for t in &p.uvs {
            s.push_str(&format!("vt {} {}\n", t[0], t[1]));
        }
        for n in &p.normals {
            s.push_str(&format!("vn {} {} {}\n", n[0], n[1], n[2]));
        }
        for f in &p.faces {
            let (a, b, c) = (f[0] + 1, f[1] + 1, f[2] + 1);
            s.push_str(&format!("f {a}/{a}/{a} {b}/{b}/{b} {c}/{c}/{c}\n"));
        }
        std::fs::write(dir.join(format!("{:02}_{}.obj", i, p.name)), s)?;
    }
    Ok(parts.len())
}

/// Write a skinned glTF: every part a primitive rigidly bound to its own
/// joint, joints in a humanoid hierarchy. Imports into Blender as an armature.
pub fn write_rig(
    parts: &[Part],
    path: &Path,
    mats: &BTreeMap<String, MtlInfo>,
) -> std::io::Result<()> {
    let stem = path.file_stem().unwrap_or_default().to_string_lossy().to_string();
    let bin_name = format!("{stem}.bin");

    // ---- skeleton ----------------------------------------------------------
    // Node 0 is the skinned mesh, node 1 the root joint, node 2+i part joints.
    let root_pivot = {
        let mut min_y = f32::INFINITY;
        let mut cx = 0.0;
        let mut cz = 0.0;
        for p in parts {
            let (min, _) = p.bbox();
            min_y = min_y.min(min[1]);
            let c = p.center();
            cx += c[0] / parts.len() as f32;
            cz += c[2] / parts.len() as f32;
        }
        [cx, min_y, cz]
    };

    let joint_index: BTreeMap<&str, usize> =
        parts.iter().enumerate().map(|(i, p)| (p.name.as_str(), i)).collect();
    let is_body_part =
        |p: &Part| parent_of(&p.name).is_some() || p.name == "LowerTorso" || p.name == "Torso";

    let pivots: Vec<[f32; 3]> = parts.iter().map(|p| p.pivot()).collect();
    // Accessories hang off whichever named body joint is nearest.
    let parent_joint: Vec<Option<usize>> = parts
        .iter()
        .enumerate()
        .map(|(i, p)| {
            if let Some(target) = parent_of(&p.name) {
                return joint_index.get(target).copied().filter(|&j| j != i);
            }
            parts
                .iter()
                .enumerate()
                .filter(|(j, q)| *j != i && is_body_part(q))
                .min_by(|(a, _), (b, _)| {
                    dist2(pivots[i], pivots[*a]).total_cmp(&dist2(pivots[i], pivots[*b]))
                })
                .map(|(j, _)| j)
        })
        .collect();

    // ---- buffer ------------------------------------------------------------
    let mut bin: Vec<u8> = Vec::new();
    let mut buffer_views: Vec<Value> = Vec::new();
    let mut accessors: Vec<Value> = Vec::new();

    let mut push_view = |bin: &mut Vec<u8>, bytes: &[u8], target: Option<u32>| -> usize {
        let offset = bin.len();
        bin.extend_from_slice(bytes);
        let mut v = json!({ "buffer": 0, "byteOffset": offset, "byteLength": bytes.len() });
        if let Some(t) = target {
            v["target"] = json!(t);
        }
        buffer_views.push(v);
        buffer_views.len() - 1
    };

    // Inverse bind matrices: translate(-global pivot), column-major.
    let mut ibm: Vec<u8> = Vec::new();
    for pivot in std::iter::once(&root_pivot).chain(pivots.iter()) {
        let m: [f32; 16] = [
            1.0, 0.0, 0.0, 0.0,
            0.0, 1.0, 0.0, 0.0,
            0.0, 0.0, 1.0, 0.0,
            -pivot[0], -pivot[1], -pivot[2], 1.0,
        ];
        for f in m {
            ibm.extend_from_slice(&f.to_le_bytes());
        }
    }
    let ibm_view = push_view(&mut bin, &ibm, None);
    accessors.push(json!({
        "bufferView": ibm_view, "componentType": 5126,
        "count": parts.len() + 1, "type": "MAT4"
    }));
    let ibm_accessor = accessors.len() - 1;

    let mut primitives: Vec<Value> = Vec::new();
    let mut material_slot: BTreeMap<String, usize> = BTreeMap::new();
    let mut materials_json: Vec<Value> = Vec::new();
    let mut images: Vec<Value> = Vec::new();
    let mut textures_json: Vec<Value> = Vec::new();

    for (pi, part) in parts.iter().enumerate() {
        let n = part.positions.len();

        let (mut min, mut max) = ([f32::INFINITY; 3], [f32::NEG_INFINITY; 3]);
        let mut pos = Vec::with_capacity(n * 12);
        for v in &part.positions {
            for i in 0..3 {
                min[i] = min[i].min(v[i]);
                max[i] = max[i].max(v[i]);
                pos.extend_from_slice(&v[i].to_le_bytes());
            }
        }
        let pos_view = push_view(&mut bin, &pos, Some(34962));
        accessors.push(json!({
            "bufferView": pos_view, "componentType": 5126, "count": n, "type": "VEC3",
            "min": min.to_vec(), "max": max.to_vec()
        }));
        let a_pos = accessors.len() - 1;

        let mut nrm = Vec::with_capacity(n * 12);
        for v in &part.normals {
            for c in v {
                nrm.extend_from_slice(&c.to_le_bytes());
            }
        }
        let nrm_view = push_view(&mut bin, &nrm, Some(34962));
        accessors.push(json!({
            "bufferView": nrm_view, "componentType": 5126, "count": n, "type": "VEC3"
        }));
        let a_nrm = accessors.len() - 1;

        let mut uv = Vec::with_capacity(n * 8);
        for t in &part.uvs {
            // OBJ V runs bottom-up, glTF top-down.
            uv.extend_from_slice(&t[0].to_le_bytes());
            uv.extend_from_slice(&(1.0 - t[1]).to_le_bytes());
        }
        let uv_view = push_view(&mut bin, &uv, Some(34962));
        accessors.push(json!({
            "bufferView": uv_view, "componentType": 5126, "count": n, "type": "VEC2"
        }));
        let a_uv = accessors.len() - 1;

        // Rigid skinning: every vertex fully on this part's joint (index pi+1;
        // 0 is the root).
        let joint = (pi + 1) as u8;
        let mut joints = Vec::with_capacity(n * 4);
        let mut weights = Vec::with_capacity(n * 16);
        for _ in 0..n {
            joints.extend_from_slice(&[joint, 0, 0, 0]);
            for w in [1.0f32, 0.0, 0.0, 0.0] {
                weights.extend_from_slice(&w.to_le_bytes());
            }
        }
        let j_view = push_view(&mut bin, &joints, Some(34962));
        accessors.push(json!({
            "bufferView": j_view, "componentType": 5121, "count": n, "type": "VEC4"
        }));
        let a_joints = accessors.len() - 1;
        let w_view = push_view(&mut bin, &weights, Some(34962));
        accessors.push(json!({
            "bufferView": w_view, "componentType": 5126, "count": n, "type": "VEC4"
        }));
        let a_weights = accessors.len() - 1;

        let mut idx = Vec::with_capacity(part.faces.len() * 12);
        for f in &part.faces {
            for &i in f {
                idx.extend_from_slice(&i.to_le_bytes());
            }
        }
        let idx_view = push_view(&mut bin, &idx, Some(34963));
        accessors.push(json!({
            "bufferView": idx_view, "componentType": 5125,
            "count": part.faces.len() * 3, "type": "SCALAR"
        }));
        let a_idx = accessors.len() - 1;

        let mat_idx = *material_slot.entry(part.material.clone()).or_insert_with(|| {
            let info = mats.get(&part.material).cloned().unwrap_or_default();
            let mut pbr = json!({ "metallicFactor": 0.0, "roughnessFactor": 1.0 });
            if let Some(file) = info.map {
                let img = images.len();
                images.push(json!({ "uri": file }));
                textures_json.push(json!({ "source": img, "sampler": 0 }));
                pbr["baseColorTexture"] = json!({ "index": textures_json.len() - 1 });
            } else if let Some(kd) = info.kd {
                pbr["baseColorFactor"] = json!([kd[0], kd[1], kd[2], 1.0]);
            }
            materials_json.push(json!({
                "name": part.material, "pbrMetallicRoughness": pbr, "doubleSided": true
            }));
            materials_json.len() - 1
        });

        primitives.push(json!({
            "attributes": {
                "POSITION": a_pos, "NORMAL": a_nrm, "TEXCOORD_0": a_uv,
                "JOINTS_0": a_joints, "WEIGHTS_0": a_weights
            },
            "indices": a_idx,
            "material": mat_idx
        }));
    }

    // ---- nodes -------------------------------------------------------------
    // Local translations are relative to the parent joint's pivot.
    let mut nodes: Vec<Value> = Vec::new();
    nodes.push(json!({ "name": stem, "mesh": 0, "skin": 0 }));
    let mut root_children: Vec<usize> = Vec::new();
    let mut children: Vec<Vec<usize>> = vec![Vec::new(); parts.len()];
    for (i, parent) in parent_joint.iter().enumerate() {
        match parent {
            Some(p) => children[*p].push(2 + i),
            None => root_children.push(2 + i),
        }
    }
    nodes.push(json!({
        "name": "Root",
        "translation": root_pivot.to_vec(),
        "children": root_children,
    }));
    for (i, part) in parts.iter().enumerate() {
        let parent_pivot = match parent_joint[i] {
            Some(p) => pivots[p],
            None => root_pivot,
        };
        let t = [
            pivots[i][0] - parent_pivot[0],
            pivots[i][1] - parent_pivot[1],
            pivots[i][2] - parent_pivot[2],
        ];
        let mut node = json!({ "name": part.name, "translation": t.to_vec() });
        if !children[i].is_empty() {
            node["children"] = json!(children[i]);
        }
        nodes.push(node);
    }

    let joints: Vec<usize> = (1..parts.len() + 2).collect();
    let mut doc = json!({
        "asset": { "version": "2.0", "generator": "rbxfetch" },
        "scene": 0,
        "scenes": [ { "nodes": [0, 1] } ],
        "nodes": nodes,
        "meshes": [ { "name": stem, "primitives": primitives } ],
        "skins": [ {
            "name": format!("{stem}_skeleton"),
            "inverseBindMatrices": ibm_accessor,
            "skeleton": 1,
            "joints": joints
        } ],
        "materials": materials_json,
        "buffers": [ { "uri": bin_name, "byteLength": bin.len() } ],
        "bufferViews": buffer_views,
        "accessors": accessors,
    });
    if !images.is_empty() {
        doc["images"] = Value::Array(images);
        doc["textures"] = Value::Array(textures_json);
        doc["samplers"] = json!([{ "wrapS": 10497, "wrapT": 10497 }]);
    }

    std::fs::write(path.with_file_name(&bin_name), &bin)?;
    std::fs::write(path, serde_json::to_vec_pretty(&doc)?)
}

fn dist2(a: [f32; 3], b: [f32; 3]) -> f32 {
    (a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cube_at(name: &str, cx: f32, cy: f32) -> Part {
        let mut p = Part {
            name: name.into(),
            material: "m".into(),
            positions: Vec::new(),
            normals: Vec::new(),
            uvs: Vec::new(),
            faces: vec![[0, 1, 2]],
        };
        for (dx, dy) in [(-0.5, -0.5), (0.5, -0.5), (0.0, 0.5)] {
            p.positions.push([cx + dx, cy + dy, 0.0]);
            p.normals.push([0.0, 0.0, 1.0]);
            p.uvs.push([0.0, 0.0]);
        }
        p
    }

    #[test]
    fn r15_names_resolve_from_geometry() {
        // A schematic R15: spine down the middle, arm chains far out, leg
        // chains close in, all at descending heights.
        let mut parts = vec![
            cube_at("Player1", 0.0, 6.0),  // Head
            cube_at("Player2", 0.0, 4.5),  // UpperTorso
            cube_at("Player3", 0.0, 3.0),  // LowerTorso
            cube_at("Player4", -2.0, 4.8), // LeftUpperArm
            cube_at("Player5", -2.1, 3.6), // LeftLowerArm
            cube_at("Player6", -2.2, 2.4), // LeftHand
            cube_at("Player7", -0.7, 2.0), // LeftUpperLeg
            cube_at("Player8", -0.7, 1.0), // LeftLowerLeg
            cube_at("Player9", -0.7, 0.2), // LeftFoot
            cube_at("Player10", 2.0, 4.8),
            cube_at("Player11", 2.1, 3.6),
            cube_at("Player12", 2.2, 2.4),
            cube_at("Player13", 0.7, 2.0),
            cube_at("Player14", 0.7, 1.0),
            cube_at("Player15", 0.7, 0.2),
            cube_at("Handle1", 0.0, 7.0), // hat: not a Player group, untouched
        ];
        name_parts(&mut parts);
        let names: Vec<&str> = parts.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(
            names,
            [
                "Head", "UpperTorso", "LowerTorso",
                "LeftUpperArm", "LeftLowerArm", "LeftHand",
                "LeftUpperLeg", "LeftLowerLeg", "LeftFoot",
                "RightUpperArm", "RightLowerArm", "RightHand",
                "RightUpperLeg", "RightLowerLeg", "RightFoot",
                "Handle1",
            ]
        );
    }

    #[test]
    fn obj_groups_become_parts() {
        let obj = "g A\nv 0 0 0\nv 1 0 0\nv 0 1 0\nvt 0 0\nvn 0 0 1\n\
                   f 1/1/1 2/1/1 3/1/1\ng B\nv 0 0 1\nv 1 0 1\nv 0 1 1\n\
                   f 4/1/1 5/1/1 6/1/1\n";
        let parts = parse_obj(obj);
        assert_eq!(parts.len(), 2);
        assert_eq!(parts[0].name, "A");
        assert_eq!(parts[0].positions.len(), 3);
        assert_eq!(parts[1].faces, vec![[0, 1, 2]]);
    }
}
