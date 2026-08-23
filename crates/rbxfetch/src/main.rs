//! Download a Roblox catalog item and write it out as OBJ or glTF.

mod anim;
mod gltf;
mod obj;
mod rig;
mod scene_gltf;

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::{Parser, ValueEnum};
use rbx_asset::{
    parse_animation, scan_model, AnimAsset, Blob, Client, Error as AssetError, Role, Shape,
};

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
    #[arg(required_unless_present = "build")]
    id: Option<u64>,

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

    /// Treat the id as a user id: download their avatar as Roblox renders it,
    /// posed and fully dressed (OBJ + MTL + textures).
    #[arg(long, conflicts_with_all = ["bundle", "thumb3d", "outfit"])]
    avatar: bool,

    /// Download Roblox's server-composited 3D thumbnail of the asset instead
    /// of its raw meshes. Shows layered clothing worn on a body.
    #[arg(long, conflicts_with = "bundle")]
    thumb3d: bool,

    /// Treat the id as a saved outfit id and download that costume composited,
    /// without disturbing the live avatar. The body texture it returns is the
    /// sheet Roblox itself paints clothing onto.
    #[arg(long, conflicts_with_all = ["bundle", "thumb3d"])]
    outfit: bool,

    /// Build a character from a JSON config (asset ids, body colors, scales)
    /// and download it composited: a posable rig plus the body texture with
    /// clothing already baked in. Rendered server-side by the same service
    /// behind the catalog's try-on, so no user has to wear any of it, the
    /// account does not need to own anything, and nothing is created on it.
    /// Needs a cookie like the other 3D renders.
    #[arg(long, value_name = "CONFIG.json",
          conflicts_with_all = ["id", "bundle", "avatar", "thumb3d", "outfit"])]
    build: Option<PathBuf>,

    #[arg(long, value_enum, default_value_t = Format::Gltf)]
    format: Format,

    /// Multiply positions. 0.28 converts studs to metres.
    #[arg(long, default_value_t = 1.0)]
    scale: f32,

    /// Keep Roblox's top-down V coordinate in OBJ output.
    #[arg(long)]
    no_flip_uv: bool,

    /// Also export layered clothing's deformation cages as geometry. They are
    /// saved as raw `.mesh` either way; this only adds the glTF/OBJ conversion,
    /// which is of interest when refitting an item, not when rendering it.
    #[arg(long)]
    cages: bool,

    /// How many levels of model references to follow.
    #[arg(long, default_value_t = 4)]
    max_depth: u32,

    /// Skip the rendered catalog image (the transparent-background PNG the
    /// catalog page shows) that is otherwise saved alongside the asset.
    #[arg(long)]
    no_image: bool,

    /// Size of the rendered catalog image. The service only honours its fixed
    /// list (75x75, 150x150, 420x420, 700x700, ...).
    #[arg(long, default_value = "420x420")]
    image_size: String,
}

/// What a run produced. Flat assets (classic clothing, decals) succeed on
/// images alone, animations on exported keyframe tracks; everything else
/// needs geometry.
struct Written {
    meshes: usize,
    images: usize,
    anims: usize,
    flat: bool,
}

fn main() -> ExitCode {
    let args = Args::parse();
    match run(&args) {
        Ok(w) if w.meshes > 0 || w.anims > 0 => {
            let mut wrote = Vec::new();
            if w.meshes > 0 {
                wrote.push(format!("{} mesh(es)", w.meshes));
            }
            if w.anims > 0 {
                wrote.push(format!("{} animation(s)", w.anims));
            }
            println!("\n[done] wrote {} to {}", wrote.join(" and "), args.out.display());
            ExitCode::SUCCESS
        }
        Ok(w) if w.flat && w.images > 0 => {
            println!(
                "\n[done] wrote {} image(s) to {} (flat asset, no geometry to extract)",
                w.images,
                args.out.display()
            );
            ExitCode::SUCCESS
        }
        Ok(_) => {
            eprintln!("[!] nothing recovered");
            ExitCode::FAILURE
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

fn run(args: &Args) -> Result<Written, Box<dyn std::error::Error>> {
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

    if let Some(cfg_path) = &args.build {
        return run_build(&client, cfg_path, args);
    }

    let id = args.id.expect("clap requires an id unless --build is given");

    if args.avatar || args.thumb3d || args.outfit {
        return run_thumb3d(&client, args, id);
    }

    let items = client.resolve(id, args.bundle)?;
    for it in &items {
        println!("[*] {} [{}]", it.name, it.type_name);
        if let Some(note) = it.shape.explain() {
            println!("    note: {note}");
        }
    }
    let flat = !items.is_empty() && items.iter().all(|it| matches!(it.shape, Shape::Flat));
    // Store models (and Places) carry their geometry as placed Parts inside
    // the .rbxm itself, so those get the assembled-scene treatment.
    let want_scene = items.iter().any(|it| matches!(it.type_name, "Model" | "Place"));
    let seeds = items.iter().map(|it| (it.id, slug(&it.name))).collect();

    let out = args.out.join(id.to_string());
    let mut w = fetch_tree(&client, seeds, &out, args, flat, want_scene)?;

    // The mesh's own texture is often a bare UV atlas that looks nothing like
    // the item; the catalog page's rendered thumbnail (transparent-background
    // PNG) is the picture of it, so grab that too.
    if !args.no_image {
        for it in &items {
            match client.asset_thumb2d(it.id, &args.image_size) {
                Ok(png) => {
                    let name = format!("{}_image_{}.png", slug(&it.name), it.id);
                    std::fs::write(out.join(&name), &png)?;
                    println!("  image (rendered) {} -> {name}", it.id);
                    w.images += 1;
                }
                Err(e) => eprintln!("  ! rendered image for {}: {e}", it.id),
            }
        }
    }
    Ok(w)
}

/// Walk an asset tree (models → meshes and textures) into `out` and export
/// whatever geometry it yields.
fn fetch_tree(
    client: &Client,
    seeds: Vec<(u64, String)>,
    out: &Path,
    args: &Args,
    flat: bool,
    want_scene: bool,
) -> Result<Written, Box<dyn std::error::Error>> {
    std::fs::create_dir_all(out)?;

    let mut queue: Vec<(u64, Role, String, u32)> = seeds
        .into_iter()
        .map(|(id, label)| (id, Role::Unknown, label, 0))
        .collect();
    let root_label = queue
        .first()
        .map(|(_, _, l, _)| l.clone())
        .unwrap_or_else(|| "scene".into());

    let mut seen: HashSet<u64> = HashSet::new();
    let mut meshes: Vec<(String, rbx_mesh::Mesh)> = Vec::new();
    let mut textures: BTreeMap<Role, String> = BTreeMap::new();
    let mut scene: Option<rbx_asset::Scene> = None;
    let mut mesh_by_id: BTreeMap<u64, usize> = BTreeMap::new();
    let mut texture_by_id: BTreeMap<u64, String> = BTreeMap::new();
    let mut images = 0usize;
    let mut anims = 0usize;
    let mut cages = 0usize;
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
                // A model file can be an animation in disguise: an uploaded
                // KeyframeSequence. Content decides, not the catalog type id.
                match parse_animation(&data) {
                    Some(AnimAsset::Keyframes(a)) => {
                        println!(
                            "  animation {id} \"{}\": {} joint track(s), {:.2}s{}",
                            a.name,
                            a.tracks.len(),
                            a.duration,
                            if a.looped { ", looped" } else { "" }
                        );
                        let p = out.join(format!("{label}_{id}_anim.gltf"));
                        anim::write(&a, &p, args.scale)?;
                        println!("[+] {} (skeleton animation; retarget or preview in Blender)",
                                 name_of(&p));
                        anims += 1;
                    }
                    Some(AnimAsset::Curve) => {
                        eprintln!(
                            "  ! {id}: curve-based animation (FloatCurve), which this tool \
                             cannot decode yet; raw .rbxm saved"
                        );
                    }
                    None => {
                        // The root model of a store item is itself a scene:
                        // its Parts are the geometry, placed by CFrame.
                        if want_scene && depth == 0 && scene.is_none() {
                            match rbx_asset::parse_scene(&data) {
                                Some(s) if !s.parts.is_empty() => {
                                    println!("  scene: {} placed part(s)", s.parts.len());
                                    scene = Some(s);
                                }
                                _ => {}
                            }
                        }
                        let refs = scan_model(&data);
                        println!("  model {id} -> {} reference(s)", refs.len());
                        for r in refs {
                            queue.push((r.id, r.role, label.clone(), depth + 1));
                        }
                    }
                }
            }
            Blob::Mesh => {
                // A layered garment ships its deformation cages alongside the
                // mesh you actually want. They are the same file format and
                // roughly the same size, so only the property that referenced
                // them tells the two apart.
                let is_cage = role == Role::Cage;
                let stem = if is_cage {
                    format!("{label}_cage_{id}")
                } else {
                    format!("{label}_{id}")
                };
                std::fs::write(out.join(format!("{stem}.mesh")), &data)?;
                match rbx_mesh::parse(&data) {
                    Ok(m) => {
                        println!(
                            "  {} {id} v{}: {} verts / {} tris",
                            if is_cage { "cage" } else { "mesh" },
                            m.version,
                            m.vertices.len(),
                            m.lod0().len()
                        );
                        if is_cage {
                            cages += 1;
                        }
                        if !is_cage || args.cages {
                            if !is_cage {
                                mesh_by_id.insert(id, meshes.len());
                            }
                            meshes.push((stem, m));
                        }
                    }
                    Err(e) => eprintln!("  ! mesh {id}: {e}"),
                }
            }
            kind if kind.is_image() => {
                let name = format!("{label}_{}_{id}.{}", role.as_str(), kind.extension());
                std::fs::write(out.join(&name), &data)?;
                println!("  image {id} -> {name}");
                texture_by_id.insert(id, name.clone());
                textures.entry(role).or_insert(name);
                images += 1;
            }
            kind => {
                std::fs::write(out.join(format!("{label}_{id}.{}", kind.extension())), &data)?;
            }
        }
    }

    // Assembled scene first: for store models this IS the asset, and it works
    // even when there was no mesh to download because the model is plain Parts.
    let mut scene_placed = 0usize;
    if let Some(sc) = &scene {
        let by_id: BTreeMap<u64, &rbx_mesh::Mesh> = mesh_by_id
            .iter()
            .filter_map(|(&id, &i)| meshes.get(i).map(|(_, m)| (id, m)))
            .collect();
        let p = out.join(format!("{root_label}_scene.gltf"));
        match scene_gltf::write(sc, &p, &by_id, &texture_by_id, args.scale) {
            Ok(st) => {
                scene_placed = st.placed;
                if st.placed > 0 {
                    println!("[+] {} ({} placed part(s), assembled)", name_of(&p), st.placed);
                }
                if st.missing_meshes > 0 {
                    eprintln!(
                        "[!] {} part(s) skipped: their mesh assets did not download",
                        st.missing_meshes
                    );
                }
            }
            Err(e) => eprintln!("[!] scene export failed: {e}"),
        }
        if sc.unions > 0 {
            println!(
                "[i] {} union part(s) skipped: CSG geometry is not stored in the \
                 model file",
                sc.unions
            );
        }
        if sc.trusses > 0 {
            println!("[i] {} truss part(s) approximated as solid blocks", sc.trusses);
        }
        if scene_placed > 0 && matches!(args.format, Format::Obj) {
            println!("[i] the assembled scene is glTF-only; loose meshes follow your --format");
        }
    }

    if meshes.is_empty() {
        if scene_placed > 0 {
            return Ok(Written { meshes: 1, images, anims, flat });
        }
        if cages > 0 && !args.cages {
            eprintln!(
                "[!] only deformation cages were recovered ({cages} of them), and the \
                 garment mesh itself was not. Pass --cages to export them anyway, or \
                 --thumb3d to get the item rendered on a body."
            );
        } else if anims == 0 && !(flat && images > 0) {
            explain_failure(needs_auth, forbidden, client.is_authenticated());
        }
        return Ok(Written { meshes: 0, images, anims, flat });
    }

    let diffuse = textures
        .get(&Role::Texture)
        .or_else(|| textures.get(&Role::BaseColor))
        .cloned();

    for (stem, mesh) in &meshes {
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

    if cages > 0 {
        if args.cages {
            println!("[i] {cages} cage mesh(es) exported alongside the garment");
        } else {
            println!(
                "[i] {cages} deformation cage(s) saved as raw .mesh but not exported; \
                 pass --cages if you want them"
            );
        }
        println!("[i] this is layered clothing: the garment is modelled flat around a \
                  reference body, so it will look hollow until it is wrapped onto one. \
                  --thumb3d renders it worn instead.");
    }
    if matches!(args.format, Format::Obj | Format::Both) {
        println!("[i] import the .obj with Y up, -Z forward");
    }
    Ok(Written {
        meshes: meshes.len() + usize::from(scene_placed > 0),
        images,
        anims,
        flat,
    })
}

/// Download a server-composited 3D thumbnail: a user's whole avatar
/// (`--avatar`), a saved outfit (`--outfit`), or a single asset rendered in
/// place (`--thumb3d`).
fn run_thumb3d(client: &Client, args: &Args, id: u64) -> Result<Written, Box<dyn std::error::Error>> {
    let (label, fetched) = if args.avatar {
        let name = client.user_name(id).unwrap_or_else(|_| "user".into());
        println!("[*] avatar of {name} ({id})");
        (slug(&name), client.avatar_3d(id))
    } else if args.outfit {
        let name = client.outfit_name(id).unwrap_or_else(|_| "outfit".into());
        println!("[*] outfit \"{name}\" ({id})");
        (slug(&name), client.outfit_3d(id))
    } else {
        let name = client
            .resolve(id, false)
            .ok()
            .and_then(|items| items.first().map(|it| it.name.clone()))
            .unwrap_or_else(|| "asset".into());
        println!("[*] 3d thumbnail of {name}");
        (slug(&name), client.asset_3d(id))
    };

    let thumb = match fetched {
        Ok(t) => t,
        Err(e @ AssetError::NeedsAuth(_)) if !client.is_authenticated() => {
            eprintln!(
                "[!] the 3D thumbnail service refuses anonymous callers; pass \
                 --cookie-file (any account works)"
            );
            return Err(e.into());
        }
        Err(e) => return Err(e.into()),
    };

    let out = args.out.join(id.to_string());
    let mut written =
        export_thumb(&thumb, &label, &id.to_string(), &out, args, args.avatar || args.outfit)?;

    // For avatars, also pull every worn item as its own full-quality asset.
    if args.avatar {
        match client.avatar_wearing(id) {
            Ok(worn) if !worn.is_empty() => {
                println!("\n[*] fetching {} worn item(s) into items/", worn.len());
                for w in &worn {
                    let (type_name, shape) = rbx_asset::classify(w.asset_type);
                    println!("[*] {} [{}]", w.name, type_name);
                    if matches!(shape, Shape::NonVisual) {
                        println!("    skipped: no 3D data");
                        continue;
                    }
                    let dir = out.join("items").join(format!("{}_{}", w.id, slug(&w.name)));
                    let seeds = vec![(w.id, slug(&w.name))];
                    match fetch_tree(client, seeds, &dir, args, matches!(shape, Shape::Flat), false) {
                        Ok(w2) => {
                            written.meshes += w2.meshes;
                            written.images += w2.images;
                            written.anims += w2.anims;
                        }
                        Err(e) => eprintln!("    ! {}: {e}", w.id),
                    }
                }
            }
            Ok(_) => {}
            Err(e) => eprintln!("[!] could not list worn items: {e}"),
        }
    }

    Ok(written)
}

/// Write a fetched 3D composite to disk: OBJ + rewritten MTL + textures,
/// split part OBJs, and a skinned rig glTF. `composited_body` marks renders
/// whose first texture is the whole-body clothing sheet.
fn export_thumb(
    thumb: &rbx_asset::Thumb3d,
    label: &str,
    tag: &str,
    out: &Path,
    args: &Args,
    composited_body: bool,
) -> Result<Written, Box<dyn std::error::Error>> {
    std::fs::create_dir_all(out)?;

    // Textures arrive named by CDN hash and the MTL refers to them the same
    // way, so renaming the files means rewriting the MTL to match.
    let mut mtl = String::from_utf8_lossy(&thumb.mtl).to_string();
    let mut images = 0usize;
    for (i, (hash, bytes)) in thumb.textures.iter().enumerate() {
        let name = format!("{label}_tex{i}.{}", Blob::sniff(bytes).extension());
        std::fs::write(out.join(&name), bytes)?;
        mtl = mtl.replace(hash.as_str(), &name);
        images += 1;
    }

    let mtl_name = format!("{label}_{tag}.mtl");
    std::fs::write(out.join(&mtl_name), mtl.as_bytes())?;

    let mut obj = String::from_utf8_lossy(&thumb.obj).to_string();
    if !obj.contains("mtllib") {
        obj = format!("mtllib {mtl_name}\n{obj}");
    }
    if (args.scale - 1.0).abs() > f32::EPSILON {
        obj = scale_obj(&obj, args.scale);
    }
    let obj_name = format!("{label}_{tag}.obj");
    std::fs::write(out.join(&obj_name), obj.as_bytes())?;

    println!("[+] {obj_name} (+ {mtl_name} + {images} texture(s))");

    // The first texture of a whole-body composite is the body sheet: every
    // piece of clothing already re-cut into Roblox's own layout. Rig addons
    // unwrap to that layout, so it drops straight in as the body material.
    if composited_body && images > 0 {
        println!("[i] {label}_tex0.* is the composited body texture (clothing baked in)");
    }

    // The merged OBJ's groups are the individual parts: split them out, name
    // them, and build a posable rig from them.
    let mut parts = rig::parse_obj(&obj);
    if !parts.is_empty() {
        rig::name_parts(&mut parts);
        let mats = rig::materials(&mtl);
        let n = rig::write_parts(&parts, &out.join("parts"), &mtl_name)?;
        println!("[+] parts/ ({n} separate part obj(s))");

        let rig_name = format!("{label}_{tag}_rig.gltf");
        rig::write_rig(&parts, &out.join(&rig_name), &mats)?;
        println!("[+] {rig_name} (skeleton + skinned parts; imports as an armature)");
    }
    println!("[i] import the .obj files with Y up, -Z forward");

    Ok(Written { meshes: 1, images, anims: 0, flat: false })
}

/// Build a character nobody is wearing: send a JSON config through the
/// avatar-render service and download the composite, like `--outfit` but
/// with the definition inlined instead of saved anywhere.
fn run_build(
    client: &Client,
    cfg_path: &Path,
    args: &Args,
) -> Result<Written, Box<dyn std::error::Error>> {
    let text = std::fs::read_to_string(cfg_path)
        .map_err(|e| format!("cannot read {}: {e}", cfg_path.display()))?;
    let cfg: rbx_asset::BuildConfig = serde_json::from_str(&text)
        .map_err(|e| format!("{} is not a valid build config: {e}", cfg_path.display()))?;

    if !client.is_authenticated() {
        return Err("--build needs a logged-in session; pass --cookie-file (any \
                    account works: nothing is created on it and it does not need \
                    to own the assets)"
            .into());
    }

    let name = cfg.name.clone().unwrap_or_else(|| "build".into());
    let ids: Vec<String> = cfg.assets.iter().map(|a| a.id().to_string()).collect();
    println!(
        "[*] building \"{name}\" from {} asset(s): {}",
        ids.len(),
        ids.join(", ")
    );

    let thumb = client.render_build(&cfg)?;
    let label = slug(&name);
    export_thumb(&thumb, &label, "build", &args.out.join(&label), args, true)
}

/// Multiply the positions in OBJ text by `k`. Only the first three numbers of
/// a `v` line are coordinates; anything after (vertex colours) is kept as-is.
fn scale_obj(text: &str, k: f32) -> String {
    let mut out = String::with_capacity(text.len());
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("v ") {
            out.push('v');
            for (i, tok) in rest.split_whitespace().enumerate() {
                out.push(' ');
                match tok.parse::<f32>() {
                    Ok(x) if i < 3 => out.push_str(&format!("{}", x * k)),
                    _ => out.push_str(tok),
                }
            }
        } else {
            out.push_str(line);
        }
        out.push('\n');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scale_touches_only_the_three_coordinates() {
        let scaled = scale_obj("v 1 2 3 0.5 0.5 0.5\nvn 1 0 0\nf 1 2 3\n", 2.0);
        assert_eq!(scaled, "v 2 4 6 0.5 0.5 0.5\nvn 1 0 0\nf 1 2 3\n");
    }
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
