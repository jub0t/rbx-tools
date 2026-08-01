//! glTF export for animations.
//!
//! An animation asset carries no geometry, only joint offsets, so the export
//! is a node hierarchy (rebuilt from the pose tree) plus one glTF animation
//! with a translation and a rotation channel per joint. Blender imports that
//! as animated empties, ready to preview or retarget onto a rig such as the
//! one `--avatar`/`--thumb3d` writes.
//!
//! Pose CFrames are offsets from rest, and the rest pose itself (the
//! Motor6D C0/C1 of a particular character) is not part of the asset. The
//! nodes are therefore placed at the *stock* R15/R6 joint offsets, which
//! makes the file a faithful preview on a standard body and an approximation
//! on anything else. Easing styles are not exported; every keyframe
//! interpolates linearly.

use std::collections::BTreeMap;
use std::path::Path;

use rbx_asset::Animation;
use serde_json::{json, Value};

/// Stock joint offset from the parent joint, in studs. Covers the R15 part
/// names and R6's spaced spellings; anything else sits at its parent.
fn rest_offset(part: &str) -> [f32; 3] {
    match part {
        "LowerTorso" => [0.0, -0.35, 0.0],
        "UpperTorso" => [0.0, 0.75, 0.0],
        "Head" => [0.0, 1.05, 0.0],
        "LeftUpperArm" => [-1.25, 0.55, 0.0],
        "RightUpperArm" => [1.25, 0.55, 0.0],
        "LeftLowerArm" | "RightLowerArm" => [0.0, -0.55, 0.0],
        "LeftHand" | "RightHand" => [0.0, -0.6, 0.0],
        "LeftUpperLeg" => [-0.5, -0.55, 0.0],
        "RightUpperLeg" => [0.5, -0.55, 0.0],
        "LeftLowerLeg" | "RightLowerLeg" => [0.0, -0.75, 0.0],
        "LeftFoot" | "RightFoot" => [0.0, -0.75, 0.0],
        "Left Arm" => [-1.5, 0.5, 0.0],
        "Right Arm" => [1.5, 0.5, 0.0],
        "Left Leg" => [-0.5, -1.0, 0.0],
        "Right Leg" => [0.5, -1.0, 0.0],
        _ => [0.0, 0.0, 0.0],
    }
}

/// Write `.gltf` plus its `.bin` buffer.
pub fn write(anim: &Animation, path: &Path, scale: f32) -> std::io::Result<()> {
    let stem = path.file_stem().unwrap_or_default().to_string_lossy().to_string();
    let bin_name = format!("{stem}.bin");

    // Every part that appears anywhere — as a track or only as a parent —
    // becomes a node, so the chain never has holes.
    let mut node_index: BTreeMap<&str, usize> = BTreeMap::new();
    for t in &anim.tracks {
        for name in std::iter::once(t.part.as_str()).chain(t.parent.as_deref()) {
            let next = node_index.len();
            node_index.entry(name).or_insert(next);
        }
    }
    let mut parent: Vec<Option<usize>> = vec![None; node_index.len()];
    for t in &anim.tracks {
        if let Some(p) = &t.parent {
            parent[node_index[t.part.as_str()]] = Some(node_index[p.as_str()]);
        }
    }

    let mut names: Vec<&str> = vec![""; node_index.len()];
    for (name, &i) in &node_index {
        names[i] = name;
    }

    let mut children: Vec<Vec<usize>> = vec![Vec::new(); names.len()];
    let mut roots: Vec<usize> = Vec::new();
    for (i, p) in parent.iter().enumerate() {
        match p {
            Some(p) => children[*p].push(i),
            None => roots.push(i),
        }
    }

    let nodes: Vec<Value> = names
        .iter()
        .enumerate()
        .map(|(i, name)| {
            let r = rest_offset(name);
            let mut node = json!({
                "name": name,
                "translation": [r[0] * scale, r[1] * scale, r[2] * scale],
            });
            if !children[i].is_empty() {
                node["children"] = json!(children[i]);
            }
            node
        })
        .collect();

    // ---- buffer ------------------------------------------------------------
    let mut bin: Vec<u8> = Vec::new();
    let mut buffer_views: Vec<Value> = Vec::new();
    let mut accessors: Vec<Value> = Vec::new();
    let mut samplers: Vec<Value> = Vec::new();
    let mut channels: Vec<Value> = Vec::new();

    for track in &anim.tracks {
        if track.keys.is_empty() {
            continue;
        }
        let node = node_index[track.part.as_str()];
        let rest = rest_offset(&track.part);

        let mut push = |bin: &mut Vec<u8>, floats: &[f32], ty: &str, extra: Option<(f32, f32)>| {
            let offset = bin.len();
            for f in floats {
                bin.extend_from_slice(&f.to_le_bytes());
            }
            buffer_views.push(json!({
                "buffer": 0, "byteOffset": offset, "byteLength": floats.len() * 4
            }));
            let width = match ty {
                "SCALAR" => 1,
                "VEC3" => 3,
                _ => 4,
            };
            let mut a = json!({
                "bufferView": buffer_views.len() - 1, "componentType": 5126,
                "count": floats.len() / width, "type": ty
            });
            if let Some((lo, hi)) = extra {
                a["min"] = json!([lo]);
                a["max"] = json!([hi]);
            }
            accessors.push(a);
            accessors.len() - 1
        };

        let times: Vec<f32> = track.keys.iter().map(|k| k.time).collect();
        // The animation-input accessor is required to carry min/max.
        let a_time = push(&mut bin, &times, "SCALAR", Some((times[0], *times.last().unwrap())));

        let mut trans = Vec::with_capacity(track.keys.len() * 3);
        for k in &track.keys {
            for (r, p) in rest.iter().zip(k.position) {
                trans.push((r + p) * scale);
            }
        }
        let a_trans = push(&mut bin, &trans, "VEC3", None);

        let mut rots = Vec::with_capacity(track.keys.len() * 4);
        for k in &track.keys {
            rots.extend_from_slice(&k.rotation);
        }
        let a_rot = push(&mut bin, &rots, "VEC4", None);

        for (accessor, path) in [(a_trans, "translation"), (a_rot, "rotation")] {
            samplers.push(json!({
                "input": a_time, "output": accessor, "interpolation": "LINEAR"
            }));
            channels.push(json!({
                "sampler": samplers.len() - 1,
                "target": { "node": node, "path": path }
            }));
        }
    }

    let doc = json!({
        "asset": { "version": "2.0", "generator": "rbxfetch" },
        "scene": 0,
        "scenes": [ { "nodes": roots } ],
        "nodes": nodes,
        "animations": [ {
            "name": anim.name,
            "samplers": samplers,
            "channels": channels
        } ],
        "buffers": [ { "uri": bin_name, "byteLength": bin.len() } ],
        "bufferViews": buffer_views,
        "accessors": accessors,
    });

    std::fs::write(path.with_file_name(&bin_name), &bin)?;
    std::fs::write(path, serde_json::to_vec_pretty(&doc)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rbx_asset::{PoseKey, Track};

    #[test]
    fn hierarchy_and_channels_survive_the_round_trip() {
        let key = |time| PoseKey {
            time,
            position: [0.0, 0.0, 0.0],
            rotation: [0.0, 0.0, 0.0, 1.0],
        };
        let anim = Animation {
            name: "wave".into(),
            looped: false,
            duration: 1.0,
            tracks: vec![
                Track {
                    part: "LowerTorso".into(),
                    parent: Some("HumanoidRootPart".into()),
                    keys: vec![key(0.0), key(1.0)],
                },
                // A parent that only ever appears as a parent still needs a node.
                Track { part: "HumanoidRootPart".into(), parent: None, keys: vec![] },
            ],
        };

        let dir = std::env::temp_dir().join("rbxfetch_anim_test");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("wave_anim.gltf");
        write(&anim, &path, 1.0).unwrap();

        let doc: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        let nodes = doc["nodes"].as_array().unwrap();
        assert_eq!(nodes.len(), 2);
        // The root owns the torso as a child.
        let root = nodes
            .iter()
            .position(|n| n["name"] == "HumanoidRootPart")
            .unwrap();
        let torso = nodes.iter().position(|n| n["name"] == "LowerTorso").unwrap();
        assert_eq!(nodes[root]["children"], json!([torso]));
        // One translation and one rotation channel for the single keyed track.
        assert_eq!(doc["animations"][0]["channels"].as_array().unwrap().len(), 2);
        assert_eq!(doc["scenes"][0]["nodes"], json!([root]));
    }
}
