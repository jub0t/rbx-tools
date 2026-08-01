//! Parse animation assets into plain keyframe tracks.
//!
//! An animation uploaded from Studio's animation editor is a model file whose
//! root is a `KeyframeSequence`: `Keyframe` children stamped with a `Time`,
//! each holding a tree of `Pose` instances that mirrors the joint hierarchy.
//! A pose's CFrame is the joint's *offset from rest* at that instant (the
//! Motor6D `Transform`), not an absolute placement, and a pose with weight 0
//! is a structural placeholder carrying no data for its joint.
//!
//! Newer curve-based animations serialize channels as binary `FloatCurve`
//! blobs inside a `CurveAnimation`; those are recognised but not decoded.

use std::collections::BTreeMap;

use rbx_dom_weak::types::Variant;
use rbx_dom_weak::{ustr, WeakDom};

/// One sampled pose of one joint.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PoseKey {
    pub time: f32,
    /// Offset from the joint's rest position, in studs.
    pub position: [f32; 3],
    /// Offset from the joint's rest orientation, as a unit quaternion in
    /// `[x, y, z, w]` order (glTF's convention).
    pub rotation: [f32; 4],
}

/// Every key one body part receives across the whole sequence.
#[derive(Debug, Clone)]
pub struct Track {
    /// Body part name, e.g. `LowerTorso` (R15) or `Left Arm` (R6).
    pub part: String,
    /// The part this one hangs from in the pose tree, if any.
    pub parent: Option<String>,
    pub keys: Vec<PoseKey>,
}

/// A parsed `KeyframeSequence`.
#[derive(Debug, Clone)]
pub struct Animation {
    pub name: String,
    pub looped: bool,
    /// Time of the last keyframe, in seconds.
    pub duration: f32,
    pub tracks: Vec<Track>,
}

/// What an animation model file turned out to contain.
pub enum AnimAsset {
    Keyframes(Animation),
    /// A `CurveAnimation`: real data, but in the binary FloatCurve format
    /// this tool does not decode.
    Curve,
}

/// Parse a model file as an animation. `None` means the file holds no
/// animation at all (it is a regular model, or unreadable).
pub fn parse_animation(data: &[u8]) -> Option<AnimAsset> {
    let dom = if data.starts_with(b"<roblox!") {
        rbx_binary::from_reader(data).ok()?
    } else if data.starts_with(b"<roblox") {
        rbx_xml::from_reader_default(data).ok()?
    } else {
        return None;
    };

    let mut sequence = None;
    let mut curve = false;
    let mut stack = dom.root().children().to_vec();
    while let Some(referent) = stack.pop() {
        let Some(inst) = dom.get_by_ref(referent) else { continue };
        match inst.class.as_str() {
            "KeyframeSequence" => {
                sequence = Some(referent);
                break;
            }
            "CurveAnimation" => curve = true,
            _ => stack.extend_from_slice(inst.children()),
        }
    }

    match sequence {
        Some(seq) => parse_sequence(&dom, seq).map(AnimAsset::Keyframes),
        None if curve => Some(AnimAsset::Curve),
        None => None,
    }
}

fn parse_sequence(dom: &WeakDom, seq_ref: rbx_dom_weak::types::Ref) -> Option<Animation> {
    let seq = dom.get_by_ref(seq_ref)?;
    let looped = matches!(seq.properties.get(&ustr("Loop")), Some(Variant::Bool(true)));

    // Track name -> (parent, keys). BTreeMap for deterministic output order.
    let mut tracks: BTreeMap<String, (Option<String>, Vec<PoseKey>)> = BTreeMap::new();
    let mut duration = 0.0f32;

    for &kf_ref in seq.children() {
        let Some(kf) = dom.get_by_ref(kf_ref) else { continue };
        if kf.class.as_str() != "Keyframe" {
            continue;
        }
        let time = match kf.properties.get(&ustr("Time")) {
            Some(Variant::Float32(t)) => *t,
            _ => continue,
        };
        duration = duration.max(time);

        // The pose tree mirrors the joint hierarchy; walk it carrying the
        // parent part name down.
        let mut pstack: Vec<(rbx_dom_weak::types::Ref, Option<String>)> =
            kf.children().iter().map(|&c| (c, None)).collect();
        while let Some((pose_ref, parent)) = pstack.pop() {
            let Some(pose) = dom.get_by_ref(pose_ref) else { continue };
            // NumberPose (facial animation) and markers are skipped, but a
            // skipped node must not break the chain for poses beneath it.
            if pose.class.as_str() != "Pose" {
                for &c in pose.children() {
                    pstack.push((c, parent.clone()));
                }
                continue;
            }

            let part = pose.name.clone();
            for &c in pose.children() {
                pstack.push((c, Some(part.clone())));
            }

            let entry = tracks.entry(part).or_insert_with(|| (parent.clone(), Vec::new()));
            if entry.0.is_none() {
                entry.0 = parent.clone();
            }

            // Weight 0 marks a pass-through pose: hierarchy only, no key.
            if let Some(Variant::Float32(w)) = pose.properties.get(&ustr("Weight")) {
                if *w == 0.0 {
                    continue;
                }
            }
            if let Some(Variant::CFrame(cf)) = pose.properties.get(&ustr("CFrame")) {
                entry.1.push(PoseKey {
                    time,
                    position: [cf.position.x, cf.position.y, cf.position.z],
                    rotation: quat_from_matrix(
                        [cf.orientation.x.x, cf.orientation.x.y, cf.orientation.x.z],
                        [cf.orientation.y.x, cf.orientation.y.y, cf.orientation.y.z],
                        [cf.orientation.z.x, cf.orientation.z.y, cf.orientation.z.z],
                    ),
                });
            }
        }
    }

    if tracks.is_empty() {
        return None;
    }

    let tracks = tracks
        .into_iter()
        .map(|(part, (parent, mut keys))| {
            keys.sort_by(|a, b| a.time.total_cmp(&b.time));
            keys.dedup_by(|a, b| a.time == b.time);
            Track { part, parent, keys }
        })
        .collect();

    Some(Animation { name: seq.name.clone(), looped, duration, tracks })
}

/// Convert a rotation matrix, given as its three rows, to a unit quaternion
/// in `[x, y, z, w]` order. Shepperd's method: branch on the largest diagonal
/// element so the divisor is never small.
fn quat_from_matrix(r0: [f32; 3], r1: [f32; 3], r2: [f32; 3]) -> [f32; 4] {
    let trace = r0[0] + r1[1] + r2[2];
    let q = if trace > 0.0 {
        let s = (trace + 1.0).sqrt() * 2.0;
        [(r2[1] - r1[2]) / s, (r0[2] - r2[0]) / s, (r1[0] - r0[1]) / s, s / 4.0]
    } else if r0[0] > r1[1] && r0[0] > r2[2] {
        let s = (1.0 + r0[0] - r1[1] - r2[2]).sqrt() * 2.0;
        [s / 4.0, (r0[1] + r1[0]) / s, (r0[2] + r2[0]) / s, (r2[1] - r1[2]) / s]
    } else if r1[1] > r2[2] {
        let s = (1.0 + r1[1] - r0[0] - r2[2]).sqrt() * 2.0;
        [(r0[1] + r1[0]) / s, s / 4.0, (r1[2] + r2[1]) / s, (r0[2] - r2[0]) / s]
    } else {
        let s = (1.0 + r2[2] - r0[0] - r1[1]).sqrt() * 2.0;
        [(r0[2] + r2[0]) / s, (r1[2] + r2[1]) / s, s / 4.0, (r1[0] - r0[1]) / s]
    };
    let len = (q[0] * q[0] + q[1] * q[1] + q[2] * q[2] + q[3] * q[3]).sqrt();
    [q[0] / len, q[1] / len, q[2] / len, q[3] / len]
}

#[cfg(test)]
mod tests {
    use super::*;
    use rbx_dom_weak::types::{CFrame, Matrix3, Vector3};
    use rbx_dom_weak::InstanceBuilder;

    fn approx(a: [f32; 4], b: [f32; 4]) -> bool {
        a.iter().zip(b).all(|(x, y)| (x - y).abs() < 1e-5)
    }

    #[test]
    fn identity_matrix_is_identity_quaternion() {
        assert!(approx(
            quat_from_matrix([1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]),
            [0.0, 0.0, 0.0, 1.0]
        ));
    }

    #[test]
    fn quarter_turn_about_y() {
        // R for +90 degrees about Y (rows): [0 0 1; 0 1 0; -1 0 0].
        let q = quat_from_matrix([0.0, 0.0, 1.0], [0.0, 1.0, 0.0], [-1.0, 0.0, 0.0]);
        let h = std::f32::consts::FRAC_1_SQRT_2;
        assert!(approx(q, [0.0, h, 0.0, h]), "{q:?}");
    }

    #[test]
    fn half_turn_hits_the_low_trace_branches() {
        // 180 degrees about X: trace = -1, so the fallback branches run.
        let q = quat_from_matrix([1.0, 0.0, 0.0], [0.0, -1.0, 0.0], [0.0, 0.0, -1.0]);
        assert!(approx(q, [1.0, 0.0, 0.0, 0.0]), "{q:?}");
    }

    /// Round-trip a synthetic KeyframeSequence through the real binary
    /// serializer and back out of `parse_animation`.
    #[test]
    fn parses_a_binary_keyframe_sequence() {
        let yaw90 = CFrame::new(
            Vector3::new(0.0, 0.5, 0.0),
            Matrix3::new(
                Vector3::new(0.0, 0.0, 1.0),
                Vector3::new(0.0, 1.0, 0.0),
                Vector3::new(-1.0, 0.0, 0.0),
            ),
        );
        let pose = |name: &str, cf: CFrame, children: Vec<InstanceBuilder>| {
            InstanceBuilder::new("Pose")
                .with_name(name)
                .with_property("CFrame", cf)
                .with_property("Weight", 1.0f32)
                .with_children(children)
        };
        let keyframe = |t: f32, cf: CFrame| {
            InstanceBuilder::new("Keyframe")
                .with_property("Time", t)
                .with_child(pose(
                    "HumanoidRootPart",
                    CFrame::new(Vector3::new(0.0, 0.0, 0.0), Matrix3::identity()),
                    vec![pose("LowerTorso", cf, vec![])],
                ))
        };
        let seq = InstanceBuilder::new("KeyframeSequence")
            .with_name("wave")
            .with_property("Loop", true)
            .with_children(vec![
                keyframe(0.0, CFrame::new(Vector3::new(0.0, 0.0, 0.0), Matrix3::identity())),
                keyframe(1.5, yaw90),
            ]);
        let dom = WeakDom::new(InstanceBuilder::new("DataModel").with_child(seq));

        let mut bytes = Vec::new();
        rbx_binary::to_writer(&mut bytes, &dom, &[dom.root().children()[0]]).unwrap();

        let Some(AnimAsset::Keyframes(anim)) = parse_animation(&bytes) else {
            panic!("expected a keyframe animation");
        };
        assert_eq!(anim.name, "wave");
        assert!(anim.looped);
        assert!((anim.duration - 1.5).abs() < 1e-6);
        assert_eq!(anim.tracks.len(), 2);

        let torso = anim.tracks.iter().find(|t| t.part == "LowerTorso").unwrap();
        assert_eq!(torso.parent.as_deref(), Some("HumanoidRootPart"));
        assert_eq!(torso.keys.len(), 2);
        assert_eq!(torso.keys[1].position, [0.0, 0.5, 0.0]);
        let h = std::f32::consts::FRAC_1_SQRT_2;
        assert!(approx(torso.keys[1].rotation, [0.0, h, 0.0, h]));

        let root = anim.tracks.iter().find(|t| t.part == "HumanoidRootPart").unwrap();
        assert_eq!(root.parent, None);
    }

    #[test]
    fn a_plain_model_is_not_an_animation() {
        let dom = WeakDom::new(
            InstanceBuilder::new("DataModel").with_child(InstanceBuilder::new("Part")),
        );
        let mut bytes = Vec::new();
        rbx_binary::to_writer(&mut bytes, &dom, &[dom.root().children()[0]]).unwrap();
        assert!(parse_animation(&bytes).is_none());
    }
}
