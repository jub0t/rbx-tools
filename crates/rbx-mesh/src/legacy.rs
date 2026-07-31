//! Fixed-header formats: ASCII v1, and binary v2 through v5.

use crate::error::{Error, Result};
use crate::read::*;
use crate::{Mesh, Version, Vertex};

/// v1 is ASCII: a face count, then `[x,y,z][nx,ny,nz][u,v,w]` per vertex,
/// three consecutive vertices to a triangle.
pub fn parse_v1(body: &[u8], version: Version) -> Result<Mesh> {
    let text = std::str::from_utf8(body)
        .map_err(|_| Error::Malformed("v1 body is not valid ASCII".into()))?;

    // Meshes tagged exactly 1.00 were authored at twice their intended size;
    // 1.01 fixed the exporter. Roblox's own loader applies this same 0.5.
    let scale = if version.minor == 0 { 0.5 } else { 1.0 };

    // Skip the leading face-count line.
    let payload = text.split_once('\n').map(|(_, rest)| rest).unwrap_or(text);

    let mut vectors = Vec::new();
    for chunk in payload.split('[').skip(1) {
        let Some((inner, _)) = chunk.split_once(']') else { continue };
        let mut it = inner.split(',').map(|s| s.trim().parse::<f32>());
        let (Some(Ok(x)), Some(Ok(y)), Some(Ok(z))) = (it.next(), it.next(), it.next()) else {
            return Err(Error::Malformed(format!("bad v1 vector `{inner}`")));
        };
        vectors.push([x, y, z]);
    }

    let mut vertices = Vec::with_capacity(vectors.len() / 3);
    for triple in vectors.chunks_exact(3) {
        vertices.push(Vertex {
            position: [
                triple[0][0] * scale,
                triple[0][1] * scale,
                triple[0][2] * scale,
            ],
            normal: triple[1],
            uv: [triple[2][0], triple[2][1]],
            color: None,
        });
    }

    let faces = (0..vertices.len() / 3)
        .map(|i| {
            let b = i as u32 * 3;
            [b, b + 1, b + 2]
        })
        .collect();

    Ok(Mesh {
        version,
        vertices,
        faces,
        lod_offsets: Vec::new(),
    })
}

/// v2: `u16 header_size, u8 vertex_size, u8 face_size, u32 verts, u32 faces`.
pub fn parse_v2(body: &[u8], version: Version) -> Result<Mesh> {
    let header_size = u16_at(body, 0)? as usize;
    let vertex_size = u8_at(body, 2)? as usize;
    let face_size = u8_at(body, 3)? as usize;
    let num_verts = u32_at(body, 4)? as usize;
    let num_faces = u32_at(body, 8)? as usize;

    let mut off = header_size;
    let vertices = read_vertices(body, off, num_verts, vertex_size)?;
    off += num_verts * vertex_size;
    let faces = read_faces(body, off, num_faces, face_size)?;

    Ok(Mesh {
        version,
        vertices,
        faces,
        lod_offsets: Vec::new(),
    })
}

/// v3 widens the header to 16 bytes and appends an LOD offset table.
pub fn parse_v3(body: &[u8], version: Version) -> Result<Mesh> {
    let header_size = u16_at(body, 0)? as usize;
    let vertex_size = u8_at(body, 2)? as usize;
    let face_size = u8_at(body, 3)? as usize;
    let num_lods = u16_at(body, 6)? as usize;
    let num_verts = u32_at(body, 8)? as usize;
    let num_faces = u32_at(body, 12)? as usize;

    finish(body, version, header_size, vertex_size, face_size, num_verts, num_faces, num_lods)
}

/// v4/v5 fix the vertex at 40 bytes and move the LOD count to offset 12.
/// v5 appends facial-animation data after the LOD table, which we ignore.
pub fn parse_v4(body: &[u8], version: Version) -> Result<Mesh> {
    let header_size = u16_at(body, 0)? as usize;
    let num_verts = u32_at(body, 4)? as usize;
    let num_faces = u32_at(body, 8)? as usize;
    let num_lods = u16_at(body, 12)? as usize;

    finish(body, version, header_size, 40, 12, num_verts, num_faces, num_lods)
}

#[allow(clippy::too_many_arguments)]
fn finish(
    body: &[u8],
    version: Version,
    header_size: usize,
    vertex_size: usize,
    face_size: usize,
    num_verts: usize,
    num_faces: usize,
    num_lods: usize,
) -> Result<Mesh> {
    let mut off = header_size;
    let vertices = read_vertices(body, off, num_verts, vertex_size)?;
    off += num_verts * vertex_size;
    let faces = read_faces(body, off, num_faces, face_size)?;
    off += num_faces * face_size;

    let mut lod_offsets = Vec::new();
    if num_lods >= 2 {
        let mut vals = Vec::with_capacity(num_lods);
        for i in 0..num_lods {
            vals.push(u32_at(body, off + i * 4)?);
        }
        // Trust the table only if it is a coherent partition of the face buffer.
        // A bogus table is common in the wild and silently truncates geometry.
        let sane = vals.windows(2).all(|w| w[0] <= w[1])
            && vals.last().is_some_and(|&l| l as usize <= num_faces);
        if sane {
            lod_offsets = vals;
        }
    }

    Ok(Mesh {
        version,
        vertices,
        faces,
        lod_offsets,
    })
}

/// Position, normal and UV sit at the same offsets in every binary version.
/// Only the stride and the trailing channels differ: v2/v3 carry a 3-float UV
/// (the third component is unused) while v4+ pack a 2-float UV plus a tangent.
fn read_vertices(body: &[u8], off: usize, count: usize, stride: usize) -> Result<Vec<Vertex>> {
    if stride < 32 {
        return Err(Error::Malformed(format!(
            "vertex stride {stride} is too small to hold position, normal and uv"
        )));
    }
    let span = count
        .checked_mul(stride)
        .ok_or_else(|| Error::Malformed("vertex buffer size overflows".into()))?;
    if off.saturating_add(span) > body.len() {
        return Err(Error::Truncated {
            what: "vertex buffer",
            need: off + span,
            have: body.len(),
        });
    }

    // v2 packs RGBA at 36 when the stride is 40; v4+ put a tangent at 36 and
    // colour at 40, so only a 44-byte stride there carries real colour.
    let color_at = match stride {
        40 => Some(36),
        44 => Some(40),
        _ => None,
    };

    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let base = off + i * stride;
        let color = color_at.and_then(|c| {
            let p = base + c;
            (p + 4 <= body.len()).then(|| [body[p], body[p + 1], body[p + 2], body[p + 3]])
        });
        out.push(Vertex {
            position: vec3_at(body, base)?,
            normal: vec3_at(body, base + 12)?,
            uv: vec2_at(body, base + 24)?,
            color,
        });
    }
    Ok(out)
}

fn read_faces(body: &[u8], off: usize, count: usize, stride: usize) -> Result<Vec<[u32; 3]>> {
    if stride < 12 {
        return Err(Error::Malformed(format!("face stride {stride} is too small")));
    }
    let span = count
        .checked_mul(stride)
        .ok_or_else(|| Error::Malformed("face buffer size overflows".into()))?;
    if off.saturating_add(span) > body.len() {
        return Err(Error::Truncated {
            what: "face buffer",
            need: off + span,
            have: body.len(),
        });
    }

    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let base = off + i * stride;
        out.push([
            u32_at(body, base)?,
            u32_at(body, base + 4)?,
            u32_at(body, base + 8)?,
        ]);
    }
    Ok(out)
}
