//! Download a Roblox catalog item and write it out as OBJ or glTF.

mod gltf;
mod obj;

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::{Parser, ValueEnum};
use rbx_asset::{scan_model, Blob, Client, Error as AssetError, Role};

#[derive(Copy, Clone, PartialEq, Eq, ValueEnum)]
enum Format {
    /// glTF 2.0: keeps normal/roughness/metalness maps and needs no axis fixups.
    Gltf,
    /// Wavefront OBJ: wider support, diffuse texture only.
    Obj,
    /// Both.
    Both,
}

#[derive(Parser)]
#[command(name = "rbxfetch", version, about = "Fetch Roblox 3D assets for Blender")]
struct Args {
    /// Catalog item, asset, or bundle id.
    id: u64,

    /// Output directory.
    #[arg(long, default_value = "./rbx_assets")]
    out: PathBuf,

    /// File holding the .ROBLOSECURITY cookie. Preferred over --cookie, which
    /// leaks the value into your shell history.
    #[arg(long)]
    cookie_file: Option<PathBuf>,

    /// .ROBLOSECURITY value. Falls back to $ROBLOSECURITY.
    #[arg(long, env = "ROBLOSECURITY", hide_env_values = true)]
    cookie: Option<String>,

    /// Treat the id as a bundle.
    #[arg(long)]
    bundle: bool,

    #[arg(long, value_enum, default_value_t = Format::Gltf)]
    format: Format,

    /// Multiply positions. 0.28 converts studs to metres.
    #[arg(long, default_value_t = 1.0)]
    scale: f32,

    /// Keep Roblox's top-down V coordinate in OBJ output.
    #[arg(long)]
    no_flip_uv: bool,

    /// How many levels of model references to follow.
    #[arg(long, default_value_t = 4)]
    max_depth: u32,
}

fn main() -> ExitCode {
    let args = Args::parse();
    match run(&args) {
        Ok(0) => {
            eprintln!("[!] no meshes recovered");
            ExitCode::FAILURE
        }
        Ok(n) => {
            println!("\n[done] wrote {n} mesh(es) to {}", args.out.display());
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::FAILURE
        }
    }
}

fn load_cookie(args: &Args) -> std::io::Result<Option<String>> {
    if let Some(p) = &args.cookie_file {
        return Ok(Some(std::fs::read_to_string(p)?.trim().to_string()));
    }
    Ok(args.cookie.clone().map(|c| c.trim().to_string()))
}

fn run(args: &Args) -> Result<usize, Box<dyn std::error::Error>> {
    let client = Client::new(load_cookie(args)?);

    if client.is_authenticated() {
        match client.whoami()? {
            Some(id) => println!("[*] authenticated as {} ({})", id.name, id.id),
            None => eprintln!(
                "[!] cookie rejected: expired or malformed. Log out and back in on \
                 roblox.com, then copy a fresh .ROBLOSECURITY."
            ),
        }
    } else {
        println!("[*] anonymous: assets uploaded in recent years will return 401");
    }

    let out = args.out.join(args.id.to_string());
    std::fs::create_dir_all(&out)?;

    let items = client.resolve(args.id, args.bundle)?;
    for it in &items {
        println!("[*] {} [{}]", it.name, it.type_name);
        if let Some(note) = it.shape.explain() {
            println!("    note: {note}");
        }
    }

    let mut queue: Vec<(u64, Role, String, u32)> = items
        .iter()
        .map(|it| (it.id, Role::Unknown, slug(&it.name), 0))
        .collect();
    let mut seen: HashSet<u64> = HashSet::new();
    let mut meshes: Vec<(String, u64, rbx_mesh::Mesh)> = Vec::new();
    let mut textures: BTreeMap<Role, String> = BTreeMap::new();
    let (mut needs_auth, mut forbidden) = (0usize, 0usize);

    while let Some((id, role, label, depth)) = queue.pop() {
        if depth > args.max_depth || !seen.insert(id) {
            continue;
        }

        let data = match client.download(id) {
            Ok(d) => d,
            Err(AssetError::NeedsAuth(_)) => {
                eprintln!("  ! {id}: needs a logged-in session");
                needs_auth += 1;
                continue;
            }
            Err(AssetError::Forbidden(_)) => {
                eprintln!("  ! {id}: restricted; authentication will not help");
                forbidden += 1;
                continue;
            }
            Err(e) => {
                eprintln!("  ! {id}: {e}");
                continue;
            }
        };

        match Blob::sniff(&data) {
            kind @ (Blob::BinaryModel | Blob::XmlModel) => {
                std::fs::write(out.join(format!("{label}_{id}.{}", kind.extension())), &data)?;
                let refs = scan_model(&data);
                println!("  model {id} -> {} reference(s)", refs.len());
                for r in refs {
                    queue.push((r.id, r.role, label.clone(), depth + 1));
                }
            }
            Blob::Mesh => {
                std::fs::write(out.join(format!("{label}_{id}.mesh")), &data)?;
                match rbx_mesh::parse(&data) {
                    Ok(m) => {
                        println!(
                            "  mesh {id} v{}: {} verts / {} tris",
                            m.version,
                            m.vertices.len(),
                            m.lod0().len()
                        );
                        meshes.push((label.clone(), id, m));
                    }
                    Err(e) => eprintln!("  ! mesh {id}: {e}"),
                }
            }
            kind if kind.is_image() => {
                let name = format!("{label}_{}_{id}.{}", role.as_str(), kind.extension());
                std::fs::write(out.join(&name), &data)?;
                println!("  image {id} -> {name}");
                textures.entry(role).or_insert(name);
            }
            kind => {
                std::fs::write(out.join(format!("{label}_{id}.{}", kind.extension())), &data)?;
            }
        }
    }

    if meshes.is_empty() {
        explain_failure(needs_auth, forbidden, client.is_authenticated());
        return Ok(0);
    }

    let diffuse = textures
        .get(&Role::Texture)
        .or_else(|| textures.get(&Role::BaseColor))
        .cloned();

    for (label, id, mesh) in &meshes {
        let stem = format!("{label}_{id}");
        if matches!(args.format, Format::Obj | Format::Both) {
            let p = out.join(format!("{stem}.obj"));
            obj::write(mesh, &p, diffuse.as_deref(), !args.no_flip_uv, args.scale)?;
            println!("[+] {}", name_of(&p));
        }
        if matches!(args.format, Format::Gltf | Format::Both) {
            let p = out.join(format!("{stem}.gltf"));
            gltf::write(mesh, &p, &textures, args.scale)?;
            println!("[+] {}", name_of(&p));
        }
    }

    if matches!(args.format, Format::Obj | Format::Both) {
        println!("[i] import the .obj with Y up, -Z forward");
    }
    Ok(meshes.len())
}

fn explain_failure(needs_auth: usize, forbidden: usize, authenticated: bool) {
    if needs_auth > 0 && !authenticated {
        eprintln!(
            "[!] {needs_auth} asset(s) returned 401. Pass --cookie-file; any account \
             works, you do not need to own the item."
        );
    } else if needs_auth > 0 {
        eprintln!("[!] still 401 with a cookie, so the cookie is stale. Grab a fresh one.");
    } else if forbidden > 0 {
        eprintln!("[!] {forbidden} asset(s) are private or distribution-restricted.");
    }
}

fn name_of(p: &Path) -> String {
    p.file_name().unwrap_or_default().to_string_lossy().to_string()
}

/// Filesystem-safe label derived from an item name.
fn slug(s: &str) -> String {
    let mut out = String::new();
    let mut last_us = false;
    for c in s.chars() {
        if c.is_ascii_alphanumeric() || c == '.' || c == '-' {
            out.push(c);
            last_us = false;
        } else if !last_us {
            out.push('_');
            last_us = true;
        }
    }
    let trimmed = out.trim_matches('_');
    let capped: String = trimmed.chars().take(60).collect();
    if capped.is_empty() {
        "asset".into()
    } else {
        capped
    }
}
