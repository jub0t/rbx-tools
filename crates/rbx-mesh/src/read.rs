//! Bounds-checked little-endian scalar reads.
//!
//! Every read returns `Result` rather than panicking: mesh headers are attacker
//! -influenced input (arbitrary asset ids off the network), so a bad length field
//! must surface as an error, never an index-out-of-bounds abort.

use crate::error::{Error, Result};

fn need(buf: &[u8], off: usize, n: usize, what: &'static str) -> Result<()> {
    match off.checked_add(n) {
        Some(end) if end <= buf.len() => Ok(()),
        _ => Err(Error::Truncated {
            what,
            need: off.saturating_add(n),
            have: buf.len(),
        }),
    }
}

pub fn u8_at(buf: &[u8], off: usize) -> Result<u8> {
    need(buf, off, 1, "u8")?;
    Ok(buf[off])
}

pub fn u16_at(buf: &[u8], off: usize) -> Result<u16> {
    need(buf, off, 2, "u16")?;
    Ok(u16::from_le_bytes([buf[off], buf[off + 1]]))
}

pub fn u32_at(buf: &[u8], off: usize) -> Result<u32> {
    need(buf, off, 4, "u32")?;
    Ok(u32::from_le_bytes([
        buf[off],
        buf[off + 1],
        buf[off + 2],
        buf[off + 3],
    ]))
}

pub fn f32_at(buf: &[u8], off: usize) -> Result<f32> {
    Ok(f32::from_bits(u32_at(buf, off)?))
}

pub fn vec3_at(buf: &[u8], off: usize) -> Result<[f32; 3]> {
    Ok([f32_at(buf, off)?, f32_at(buf, off + 4)?, f32_at(buf, off + 8)?])
}

pub fn vec2_at(buf: &[u8], off: usize) -> Result<[f32; 2]> {
    Ok([f32_at(buf, off)?, f32_at(buf, off + 4)?])
}
