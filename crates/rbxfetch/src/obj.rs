//! Wavefront OBJ export.
//!
//! OBJ carries only a diffuse map, so any PBR channels we recovered are dropped
//! here. Use glTF when the normal/roughness/metalness maps matter.

use std::io::Write;
use std::path::Path;

use rbx_mesh::Mesh;

/// Write `.obj` alongside its `.mtl`.
///
/// OBJ's V axis runs bottom-up while Roblox's runs top-down, so V is flipped by
/// default. OBJ also has no notion of an up axis, hence the import hint in the
/// header comment.
pub fn write(
    mesh: &Mesh,
    path: &Path,
    texture: Option<&str>,
    flip_v: bool,
    scale: f32,
) -> std::io::Result<()> {
    let stem = path.file_stem().unwrap_or_default().to_string_lossy().to_string();
    let mtl_path = path.with_extension("mtl");
    let mtl_name = mtl_path.file_name().unwrap_or_default().to_string_lossy();
    let material = format!("{stem}_mat");

    let mut f = std::io::BufWriter::new(std::fs::File::create(path)?);
    writeln!(f, "# rbxfetch - Roblox mesh v{}", mesh.version)?;
    writeln!(f, "# import with Y up, -Z forward")?;
    writeln!(f, "mtllib {mtl_name}")?;
    writeln!(f, "o {stem}")?;

    for v in &mesh.vertices {
        let p = v.position;
        writeln!(f, "v {:.6} {:.6} {:.6}", p[0] * scale, p[1] * scale, p[2] * scale)?;
    }
    for v in &mesh.vertices {
        let n = v.normal;
        writeln!(f, "vn {:.6} {:.6} {:.6}", n[0], n[1], n[2])?;
    }
    for v in &mesh.vertices {
        let uv = v.uv;
        let t = if flip_v { 1.0 - uv[1] } else { uv[1] };
        writeln!(f, "vt {:.6} {:.6}", uv[0], t)?;
    }

    writeln!(f, "usemtl {material}")?;
    for tri in mesh.lod0() {
        // OBJ indices are 1-based.
        let (a, b, c) = (tri[0] + 1, tri[1] + 1, tri[2] + 1);
        writeln!(f, "f {a}/{a}/{a} {b}/{b}/{b} {c}/{c}/{c}")?;
    }
    f.flush()?;

    let mut m = std::io::BufWriter::new(std::fs::File::create(&mtl_path)?);
    writeln!(m, "newmtl {material}")?;
    writeln!(m, "Kd 1.000 1.000 1.000")?;
    writeln!(m, "Ka 0.000 0.000 0.000")?;
    writeln!(m, "Ks 0.000 0.000 0.000")?;
    writeln!(m, "d 1.0")?;
    writeln!(m, "illum 2")?;
    if let Some(t) = texture {
        writeln!(m, "map_Kd {t}")?;
    }
    m.flush()
}
