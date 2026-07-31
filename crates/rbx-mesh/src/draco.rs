//! Draco bitstream decoding for mesh v7, behind the `draco` feature.
//!
//! The decoder hands back one flat buffer: indices first, then each vertex
//! attribute at its own byte offset. Two wrinkles shape this module.
//!
//! First, the binding discards Draco's `unique_id`, so the semantic meaning of
//! each attribute (Roblox assigns 0=position, 1=normal, 2=UV, 3=tangent,
//! 4=colour) is not available and has to be inferred from component count and
//! type, in declaration order.
//!
//! Second, the binding panics rather than returning `None` when the bitstream is
//! malformed. These bytes come straight off the network, so we contain the panic
//! instead of letting a bad asset abort the process.

use std::panic::{catch_unwind, AssertUnwindSafe};

use draco_decoder::{AttributeDataType, MeshDecodeResult};

use crate::error::{Error, Result};
use crate::Vertex;

pub fn decode(blob: &[u8]) -> Result<(Vec<Vertex>, Vec<[u32; 3]>)> {
    let decoded = catch_unwind(AssertUnwindSafe(|| {
        draco_decoder::decode_mesh_with_config_sync(blob)
    }))
    .map_err(|_| Error::DracoDecode("decoder panicked on malformed bitstream".into()))?
    .ok_or_else(|| Error::DracoDecode("decoder rejected the bitstream".into()))?;

    build(decoded)
}

fn build(decoded: MeshDecodeResult) -> Result<(Vec<Vertex>, Vec<[u32; 3]>)> {
    let cfg = &decoded.config;
    let buf = &decoded.data;
    let vertex_count = cfg.vertex_count() as usize;
    let index_count = cfg.index_count() as usize;

    let faces = read_indices(buf, index_count, vertex_count)?;

    // Attributes carry no semantic id, so classify by shape in declaration
    // order: Roblox emits position and normal as 3xf32, UV as 2xf32.
    let attrs = cfg.attributes();
    let mut vec3s = attrs
        .iter()
        .filter(|a| a.dim() == 3 && a.data_type() == AttributeDataType::Float32);
    let position_attr = vec3s.next();
    let normal_attr = vec3s.next();
    let uv_attr = attrs
        .iter()
        .find(|a| a.dim() == 2 && a.data_type() == AttributeDataType::Float32);

    let positions = position_attr
        .map(|a| read_f32(buf, a.offset() as usize, a.lenght() as usize, 3, vertex_count))
        .transpose()?
        .ok_or_else(|| Error::DracoDecode("bitstream has no position attribute".into()))?;
    let positions: Vec<[f32; 3]> = positions.chunks_exact(3).map(|c| [c[0], c[1], c[2]]).collect();

    let uvs: Vec<[f32; 2]> = match uv_attr {
        Some(a) => read_f32(buf, a.offset() as usize, a.lenght() as usize, 2, vertex_count)?
            .chunks_exact(2)
            .map(|c| [c[0], c[1]])
            .collect(),
        None => vec![[0.0, 0.0]; vertex_count],
    };

    // A missing normal channel renders matte black, so synthesise instead.
    let normals: Vec<[f32; 3]> = match normal_attr {
        Some(a) => read_f32(buf, a.offset() as usize, a.lenght() as usize, 3, vertex_count)?
            .chunks_exact(3)
            .map(|c| [c[0], c[1], c[2]])
            .collect(),
        None => crate::compute_normals(&positions, &faces),
    };

    let vertices = positions
        .iter()
        .enumerate()
        .map(|(i, &position)| Vertex {
            position,
            normal: normals.get(i).copied().unwrap_or([0.0, 1.0, 0.0]),
            uv: uvs.get(i).copied().unwrap_or([0.0, 0.0]),
            color: None,
        })
        .collect();

    Ok((vertices, faces))
}

/// Indices lead the buffer, packed as `u16` or `u32`.
///
/// The binding derives that width from the index *count*, which is not the same
/// question as whether an index fits — so rather than trust it blindly we accept
/// the width whose indices all address a real vertex.
fn read_indices(buf: &[u8], index_count: usize, vertex_count: usize) -> Result<Vec<[u32; 3]>> {
    if index_count % 3 != 0 {
        return Err(Error::DracoDecode(format!(
            "index count {index_count} is not a multiple of 3"
        )));
    }

    for width in [2usize, 4] {
        let span = index_count * width;
        if span > buf.len() {
            continue;
        }
        let idx: Vec<u32> = (0..index_count)
            .map(|i| {
                let p = i * width;
                if width == 2 {
                    u16::from_le_bytes([buf[p], buf[p + 1]]) as u32
                } else {
                    u32::from_le_bytes([buf[p], buf[p + 1], buf[p + 2], buf[p + 3]])
                }
            })
            .collect();

        if idx.iter().all(|&i| (i as usize) < vertex_count) {
            return Ok(idx.chunks_exact(3).map(|c| [c[0], c[1], c[2]]).collect());
        }
    }

    Err(Error::DracoDecode(
        "no index width yields in-range vertex references".into(),
    ))
}

fn read_f32(
    buf: &[u8],
    offset: usize,
    length: usize,
    dim: usize,
    vertex_count: usize,
) -> Result<Vec<f32>> {
    let end = offset
        .checked_add(length)
        .ok_or_else(|| Error::DracoDecode("attribute extent overflows".into()))?;
    if end > buf.len() {
        return Err(Error::DracoDecode(format!(
            "attribute runs to {end} but the buffer is {}",
            buf.len()
        )));
    }

    let want = vertex_count * dim;
    let available = length / 4;
    let n = want.min(available);

    let mut out = Vec::with_capacity(want);
    for i in 0..n {
        let p = offset + i * 4;
        out.push(f32::from_le_bytes([buf[p], buf[p + 1], buf[p + 2], buf[p + 3]]));
    }
    // Short attribute buffers are padded so per-vertex indexing stays aligned.
    out.resize(want, 0.0);
    Ok(out)
}
