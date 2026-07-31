//! glTF 2.0 export.
//!
//! Preferred over OBJ because it survives the whole material: normal, roughness
//! and metalness maps all land wired up in Blender instead of being discarded.
//!
//! Roblox and glTF agree on handedness (Y-up, right-handed) and on UV origin
//! (top-left), so unlike OBJ this needs no axis swap and no V flip.

use std::collections::BTreeMap;
use std::path::Path;

use rbx_asset::Role;
use rbx_mesh::Mesh;
use serde_json::{json, Value};

/// Write `.gltf` plus its `.bin` buffer, referencing already-written textures.
pub fn write(
    mesh: &Mesh,
    path: &Path,
    textures: &BTreeMap<Role, String>,
    scale: f32,
) -> std::io::Result<()> {
    let stem = path.file_stem().unwrap_or_default().to_string_lossy().to_string();
    let bin_name = format!("{stem}.bin");
    let faces = mesh.lod0();

    // Interleaving buys nothing here and complicates the accessor math, so pack
    // the buffer as four contiguous blocks: positions, normals, UVs, indices.
    let mut bin: Vec<u8> = Vec::new();

    let mut min = [f32::INFINITY; 3];
    let mut max = [f32::NEG_INFINITY; 3];
    for v in &mesh.vertices {
        for i in 0..3 {
            let c = v.position[i] * scale;
            min[i] = min[i].min(c);
            max[i] = max[i].max(c);
            bin.extend_from_slice(&c.to_le_bytes());
        }
    }
    let pos_len = bin.len();

    for v in &mesh.vertices {
        for i in 0..3 {
            bin.extend_from_slice(&v.normal[i].to_le_bytes());
        }
    }
    let nrm_len = bin.len() - pos_len;

    for v in &mesh.vertices {
        for i in 0..2 {
            bin.extend_from_slice(&v.uv[i].to_le_bytes());
        }
    }
    let uv_len = bin.len() - pos_len - nrm_len;

    let idx_offset = bin.len();
    for tri in faces {
        for &i in tri {
            bin.extend_from_slice(&i.to_le_bytes());
        }
    }
    let idx_len = bin.len() - idx_offset;

    if mesh.vertices.is_empty() || faces.is_empty() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "refusing to write an empty glTF",
        ));
    }

    let vcount = mesh.vertices.len();
    let buffer_views = json!([
        { "buffer": 0, "byteOffset": 0,          "byteLength": pos_len, "target": 34962 },
        { "buffer": 0, "byteOffset": pos_len,    "byteLength": nrm_len, "target": 34962 },
        { "buffer": 0, "byteOffset": pos_len + nrm_len, "byteLength": uv_len, "target": 34962 },
        { "buffer": 0, "byteOffset": idx_offset, "byteLength": idx_len, "target": 34963 },
    ]);

    let accessors = json!([
        { "bufferView": 0, "componentType": 5126, "count": vcount, "type": "VEC3",
          "min": min.to_vec(), "max": max.to_vec() },
        { "bufferView": 1, "componentType": 5126, "count": vcount, "type": "VEC3" },
        { "bufferView": 2, "componentType": 5126, "count": vcount, "type": "VEC2" },
        // 5125 = UNSIGNED_INT
        { "bufferView": 3, "componentType": 5125, "count": faces.len() * 3, "type": "SCALAR" },
    ]);

    // One image per distinct texture file, then map each PBR slot onto it.
    let mut images: Vec<Value> = Vec::new();
    let mut slot: BTreeMap<Role, usize> = BTreeMap::new();
    for (role, file) in textures {
        let idx = images.len();
        images.push(json!({ "uri": file }));
        slot.insert(*role, idx);
    }

    let base = slot
        .get(&Role::BaseColor)
        .or_else(|| slot.get(&Role::Texture));

    let mut pbr = json!({ "metallicFactor": 0.0, "roughnessFactor": 1.0 });
    if let Some(&i) = base {
        pbr["baseColorTexture"] = json!({ "index": i });
    }
    if let Some(&i) = slot.get(&Role::Metalness) {
        // glTF packs roughness and metalness in one texture; pointing the slot at
        // the metalness map is closer than dropping it, but Blender users may
        // need to rewire the channels by hand.
        pbr["metallicRoughnessTexture"] = json!({ "index": i });
        pbr["metallicFactor"] = json!(1.0);
    }

    let mut material = json!({ "name": format!("{stem}_mat"), "pbrMetallicRoughness": pbr,
                               "doubleSided": true });
    if let Some(&i) = slot.get(&Role::Normal) {
        material["normalTexture"] = json!({ "index": i });
    }

    let textures_json: Vec<Value> = (0..images.len())
        .map(|i| json!({ "source": i, "sampler": 0 }))
        .collect();

    let mut doc = json!({
        "asset": { "version": "2.0", "generator": "rbxfetch" },
        "scene": 0,
        "scenes": [ { "nodes": [0] } ],
        "nodes": [ { "mesh": 0, "name": stem } ],
        "meshes": [ {
            "name": stem,
            "primitives": [ {
                "attributes": { "POSITION": 0, "NORMAL": 1, "TEXCOORD_0": 2 },
                "indices": 3,
                "material": 0
            } ]
        } ],
        "materials": [ material ],
        "buffers": [ { "uri": bin_name, "byteLength": bin.len() } ],
        "bufferViews": buffer_views,
        "accessors": accessors,
    });

    if !images.is_empty() {
        doc["images"] = Value::Array(images);
        doc["textures"] = Value::Array(textures_json);
        // 10497 = REPEAT on both axes.
        doc["samplers"] = json!([{ "wrapS": 10497, "wrapT": 10497 }]);
    }

    std::fs::write(path.with_file_name(&bin_name), &bin)?;
    std::fs::write(path, serde_json::to_vec_pretty(&doc)?)
}
