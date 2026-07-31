//! Parse Roblox `FileMesh` binaries into plain geometry.
//!
//! Covers every shipped version: the ASCII v1 format, the fixed-header binary
//! v2–v5 formats, and the chunked v6/v7 container whose geometry is a Draco
//! bitstream.
//!
//! ```no_run
//! let bytes = std::fs::read("hat.mesh")?;
//! let mesh = rbx_mesh::parse(&bytes)?;
//! println!("{} verts, {} tris", mesh.vertices.len(), mesh.lod0().len());
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```
//!
//! # Levels of detail
//!
//! From v3 onward a single file concatenates every LOD into one face buffer.
//! [`Mesh::faces`] is that whole buffer; rendering it draws the low-detail
//! copies stacked inside the model. Use [`Mesh::lod0`] for the full-detail mesh,
//! which is almost always what you want.

#![forbid(unsafe_code)]

mod chunked;
mod error;
mod legacy;
mod read;

#[cfg(feature = "draco")]
mod draco;

pub use error::{Error, Result};

/// Version from the file's `version <major>.<minor>` line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Version {
    pub major: u8,
    pub minor: u8,
}

impl std::fmt::Display for Version {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}.{:02}", self.major, self.minor)
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Vertex {
    pub position: [f32; 3],
    pub normal: [f32; 3],
    pub uv: [f32; 2],
    /// Per-vertex RGBA, present only when the file carries a colour channel.
    pub color: Option<[u8; 4]>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Mesh {
    pub version: Version,
    pub vertices: Vec<Vertex>,
    /// **Every** LOD concatenated. See [`Mesh::lod0`].
    pub faces: Vec<[u32; 3]>,
    /// Face-buffer boundaries between LODs; empty when the file declares none.
    ///
    /// `[0, 1820, 2672]` means LOD 0 is `faces[0..1820]` and LOD 1 is
    /// `faces[1820..2672]`.
    pub lod_offsets: Vec<u32>,
}

impl Mesh {
    /// Full-detail faces. Falls back to the whole buffer when no LOD table exists.
    pub fn lod0(&self) -> &[[u32; 3]] {
        match self.lod_offsets.get(1) {
            Some(&end) if end as usize <= self.faces.len() => {
                let start = self.lod_offsets[0] as usize;
                &self.faces[start..end as usize]
            }
            _ => &self.faces,
        }
    }

    /// Number of LODs the file declares (1 when it declares none).
    pub fn lod_count(&self) -> usize {
        self.lod_offsets.len().saturating_sub(1).max(1)
    }

    /// True when the file supplied real normals rather than computed ones.
    pub fn has_shading_normals(&self) -> bool {
        !self.vertices.is_empty()
            && self
                .vertices
                .iter()
                .any(|v| v.normal != [0.0, 0.0, 0.0])
    }
}

/// Parse a mesh from raw bytes, detecting the version automatically.
pub fn parse(data: &[u8]) -> Result<Mesh> {
    const MAGIC: &[u8] = b"version ";
    if !data.starts_with(MAGIC) {
        return Err(Error::BadMagic);
    }
    let nl = data
        .iter()
        .position(|&b| b == b'\n')
        .ok_or(Error::BadMagic)?;

    let text = std::str::from_utf8(&data[MAGIC.len()..nl])
        .map_err(|_| Error::UnsupportedVersion("<non-utf8>".into()))?
        .trim();
    let version = parse_version(text)?;
    let body = &data[nl + 1..];

    // v6 dropped fixed headers for modular chunks. Detect by container, not by
    // version number: the tag is authoritative and survives version bumps.
    if body.starts_with(b"COREMESH") {
        return chunked::parse(body, version);
    }

    match version.major {
        1 => legacy::parse_v1(body, version),
        2 => legacy::parse_v2(body, version),
        3 => legacy::parse_v3(body, version),
        4 | 5 => legacy::parse_v4(body, version),
        _ => Err(Error::UnsupportedVersion(text.to_string())),
    }
}

fn parse_version(text: &str) -> Result<Version> {
    let bad = || Error::UnsupportedVersion(text.to_string());
    let (maj, min) = text.split_once('.').ok_or_else(bad)?;
    Ok(Version {
        major: maj.trim().parse().map_err(|_| bad())?,
        minor: min.trim().parse().map_err(|_| bad())?,
    })
}

/// Area-weighted smooth normals, for formats that omit the normal channel.
pub fn compute_normals(positions: &[[f32; 3]], faces: &[[u32; 3]]) -> Vec<[f32; 3]> {
    let mut acc = vec![[0.0f64; 3]; positions.len()];
    for &[a, b, c] in faces {
        let (ai, bi, ci) = (a as usize, b as usize, c as usize);
        let Some(&pa) = positions.get(ai) else { continue };
        let Some(&pb) = positions.get(bi) else { continue };
        let Some(&pc) = positions.get(ci) else { continue };

        let u = [
            (pb[0] - pa[0]) as f64,
            (pb[1] - pa[1]) as f64,
            (pb[2] - pa[2]) as f64,
        ];
        let v = [
            (pc[0] - pa[0]) as f64,
            (pc[1] - pa[1]) as f64,
            (pc[2] - pa[2]) as f64,
        ];
        // Un-normalised cross product weights each face by twice its area.
        let n = [
            u[1] * v[2] - u[2] * v[1],
            u[2] * v[0] - u[0] * v[2],
            u[0] * v[1] - u[1] * v[0],
        ];
        for i in [ai, bi, ci] {
            acc[i][0] += n[0];
            acc[i][1] += n[1];
            acc[i][2] += n[2];
        }
    }

    acc.into_iter()
        .map(|n| {
            let len = (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).sqrt();
            if len > 1e-12 {
                [(n[0] / len) as f32, (n[1] / len) as f32, (n[2] / len) as f32]
            } else {
                [0.0, 1.0, 0.0]
            }
        })
        .collect()
}
