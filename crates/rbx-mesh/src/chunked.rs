//! v6/v7 modular container.
//!
//! v6 replaced the fixed header with a chunk stream. Each chunk is an 8-byte
//! NUL-padded tag, a `u32` chunk version, a `u32` payload size, then payload.
//! Known tags are `COREMESH`, `LODS`, `SKINNING`, `FACS` and `HSRAVIS`; we read
//! the first two and skip the rest, which is what makes the walker forward
//! compatible with tags Roblox has not shipped yet.
//!
//! `COREMESH` version 2 (mesh v7) carries a Draco bitstream instead of raw
//! vertex and face buffers.

use crate::error::{Error, Result};
use crate::read::u32_at;
use crate::{Mesh, Version, Vertex};

const HEADER: usize = 16;

struct Chunk<'a> {
    tag: &'a [u8],
    version: u32,
    payload: &'a [u8],
}

fn chunks(body: &[u8]) -> impl Iterator<Item = Chunk<'_>> {
    let mut off = 0usize;
    std::iter::from_fn(move || {
        if off + HEADER > body.len() {
            return None;
        }
        let tag = body[off..off + 8]
            .split(|&b| b == 0)
            .next()
            .unwrap_or_default();
        let version = u32_at(body, off + 8).ok()?;
        let size = u32_at(body, off + 12).ok()? as usize;
        let start = off + HEADER;
        let end = start.checked_add(size)?;
        if end > body.len() {
            return None;
        }
        off = end;
        Some(Chunk {
            tag,
            version,
            payload: &body[start..end],
        })
    })
}

pub fn parse(body: &[u8], version: Version) -> Result<Mesh> {
    let mut geometry: Option<(Vec<Vertex>, Vec<[u32; 3]>)> = None;
    let mut lods_payload: Option<&[u8]> = None;

    for chunk in chunks(body) {
        match chunk.tag {
            b"COREMESH" => {
                if chunk.version < 2 {
                    return Err(Error::Malformed(format!(
                        "COREMESH chunk version {} stores geometry uncompressed, \
                         which is not implemented yet (only the Draco variant is)",
                        chunk.version
                    )));
                }
                geometry = Some(decode_coremesh_v2(chunk.payload)?);
            }
            b"LODS" => lods_payload = Some(chunk.payload),
            _ => {}
        }
    }

    let (vertices, faces) =
        geometry.ok_or_else(|| Error::Malformed("container has no COREMESH chunk".into()))?;

    let lod_offsets = lods_payload
        .and_then(|p| lod_offsets(p, faces.len()))
        .unwrap_or_default();

    Ok(Mesh {
        version,
        vertices,
        faces,
        lod_offsets,
    })
}

fn decode_coremesh_v2(payload: &[u8]) -> Result<(Vec<Vertex>, Vec<[u32; 3]>)> {
    let len = u32_at(payload, 0)? as usize;
    let blob = payload
        .get(4..4 + len)
        .ok_or(Error::Truncated {
            what: "draco bitstream",
            need: 4 + len,
            have: payload.len(),
        })?;
    if !blob.starts_with(b"DRACO") {
        return Err(Error::Malformed(
            "COREMESH v2 payload is not a Draco bitstream".into(),
        ));
    }

    #[cfg(feature = "draco")]
    {
        crate::draco::decode(blob)
    }
    #[cfg(not(feature = "draco"))]
    {
        let _ = blob;
        Err(Error::DracoUnavailable)
    }
}

/// Recover the LOD face offsets from a `LODS` payload.
///
/// The fields ahead of the offset array have moved between Roblox builds, so
/// rather than hardcode a layout that silently breaks on the next bump we accept
/// the single reading that is self-consistent: a count `k`, followed by `k`
/// non-decreasing offsets that start at 0 and end exactly at the face count.
/// A wrong guess cannot satisfy all four constraints at once.
fn lod_offsets(payload: &[u8], num_faces: usize) -> Option<Vec<u32>> {
    for start in 0..payload.len().saturating_sub(4) {
        let k = u32_at(payload, start).ok()? as usize;
        if !(2..=64).contains(&k) || start + 4 + k * 4 > payload.len() {
            continue;
        }
        let vals: Vec<u32> = (0..k)
            .map(|i| u32_at(payload, start + 4 + i * 4).unwrap_or(u32::MAX))
            .collect();

        let coherent = vals[0] == 0
            && *vals.last()? as usize == num_faces
            && vals.windows(2).all(|w| w[0] <= w[1]);
        if coherent {
            return Some(vals);
        }
    }
    None
}
