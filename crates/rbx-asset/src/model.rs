//! Walk a `.rbxm`/`.rbxmx` model for the assets it references.
//!
//! Binary models go through `rbx_binary`, which yields a real DOM. That matters:
//! reading `MeshId` off an instance is a typed property lookup, not a guess at
//! which id happened to sit near a chunk name, and the LZ4/zstd chunk handling
//! comes for free.

use crate::types::Role;
use rbx_dom_weak::types::Variant;

/// An asset referenced by a model, tagged with what it is used for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AssetRef {
    pub id: u64,
    pub role: Role,
}

/// Extract every asset reference from a model file.
pub fn scan_model(data: &[u8]) -> Vec<AssetRef> {
    let mut found: Vec<AssetRef> = Vec::new();

    if data.starts_with(b"<roblox!") {
        if let Ok(dom) = rbx_binary::from_reader(data) {
            let mut stack = dom.root().children().to_vec();
            while let Some(referent) = stack.pop() {
                let Some(inst) = dom.get_by_ref(referent) else { continue };
                stack.extend_from_slice(inst.children());

                for (name, value) in inst.properties.iter() {
                    let Some(text) = as_text(value) else { continue };
                    let Some(id) = extract_id(&text) else { continue };
                    let role = Role::from_property(name.as_ref()).unwrap_or(Role::Unknown);
                    push(&mut found, id, role);
                }
            }
            return dedupe(found);
        }
    }

    // XML models, and binary models the DOM refused: fall back to a text scan.
    // Property names live in `name="..."` attributes, so roles are still
    // recoverable, just less reliably.
    let text = String::from_utf8_lossy(data);
    for (idx, _) in text.match_indices("name=\"") {
        let rest = &text[idx + 6..];
        let Some(qend) = rest.find('"') else { continue };
        let prop = &rest[..qend];
        let window = &rest[qend..rest.len().min(qend + 512)];
        if let (Some(role), Some(id)) = (Role::from_property(prop), extract_id(window)) {
            push(&mut found, id, role);
        }
    }
    for id in scan_all_ids(&text) {
        push(&mut found, id, Role::Unknown);
    }

    dedupe(found)
}

fn push(found: &mut Vec<AssetRef>, id: u64, role: Role) {
    // A known role always beats a previously-guessed Unknown.
    if let Some(existing) = found.iter_mut().find(|r| r.id == id) {
        if existing.role == Role::Unknown && role != Role::Unknown {
            existing.role = role;
        }
        return;
    }
    found.push(AssetRef { id, role });
}

fn dedupe(mut found: Vec<AssetRef>) -> Vec<AssetRef> {
    found.sort_by_key(|r| (r.role, r.id));
    found.dedup_by_key(|r| r.id);
    found
}

pub(crate) fn as_text(value: &Variant) -> Option<String> {
    match value {
        Variant::String(s) => Some(s.clone()),
        // Content is how asset URIs are typed; its Debug form always contains
        // the URI, and its concrete shape has changed across rbx_types releases.
        Variant::Content(c) => Some(format!("{c:?}")),
        Variant::ContentId(c) => Some(format!("{c:?}")),
        _ => None,
    }
}

/// Pull an asset id out of any of the URI spellings Roblox has used.
pub(crate) fn extract_id(text: &str) -> Option<u64> {
    const MARKERS: [&str; 3] = ["rbxassetid://", "roblox.com/asset/?id=", "?id="];
    for marker in MARKERS {
        if let Some(pos) = text.find(marker) {
            let digits: String = text[pos + marker.len()..]
                .chars()
                .take_while(|c| c.is_ascii_digit())
                .collect();
            if digits.len() >= 4 {
                return digits.parse().ok();
            }
        }
    }
    None
}

fn scan_all_ids(text: &str) -> Vec<u64> {
    let mut out = Vec::new();
    let mut rest = text;
    while let Some(pos) = rest.find("rbxassetid://") {
        rest = &rest[pos..];
        if let Some(id) = extract_id(rest) {
            out.push(id);
        }
        rest = &rest[13..];
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_every_uri_spelling() {
        assert_eq!(extract_id("rbxassetid://1234567890"), Some(1234567890));
        assert_eq!(
            extract_id("http://www.roblox.com/asset/?id=987654321"),
            Some(987654321)
        );
        assert_eq!(extract_id("no id here"), None);
        // Too short to be a real asset id.
        assert_eq!(extract_id("rbxassetid://12"), None);
    }

    #[test]
    fn a_known_role_replaces_a_guess() {
        let mut v = Vec::new();
        push(&mut v, 42, Role::Unknown);
        push(&mut v, 42, Role::Mesh);
        assert_eq!(v, vec![AssetRef { id: 42, role: Role::Mesh }]);
    }

    #[test]
    fn property_names_map_to_pbr_roles() {
        assert_eq!(Role::from_property("MeshId"), Some(Role::Mesh));
        assert_eq!(Role::from_property("NormalMap"), Some(Role::Normal));
        assert_eq!(Role::from_property("roughnessmap"), Some(Role::Roughness));
        assert_eq!(Role::from_property("Whatever"), None);
    }

    /// Classic clothing carries no geometry; the template image named by these
    /// properties IS the asset. Missing them leaves the download unlabelled.
    #[test]
    fn classic_clothing_templates_are_recognised() {
        assert_eq!(Role::from_property("ShirtTemplate"), Some(Role::Clothing));
        assert_eq!(Role::from_property("PantsTemplate"), Some(Role::Clothing));
        // T-shirts name their decal `Graphic`.
        assert_eq!(Role::from_property("Graphic"), Some(Role::Clothing));
        // The eventual Content-migration spelling should land in the same slot.
        assert_eq!(Role::from_property("ShirtTemplateContent"), Some(Role::Clothing));
    }

    /// A layered garment's cages are `.mesh` files that parse and export just
    /// like the garment, so nothing downstream can tell them apart once the
    /// referencing property name is lost.
    #[test]
    fn wraplayer_cages_are_separated_from_the_garment_mesh() {
        assert_eq!(Role::from_property("CageMeshId"), Some(Role::Cage));
        assert_eq!(Role::from_property("CageMeshContent"), Some(Role::Cage));
        assert_eq!(Role::from_property("ReferenceMeshContent"), Some(Role::Cage));
        assert_eq!(Role::from_property("TemporaryCageMeshId"), Some(Role::Cage));
        // The garment itself must stay a plain mesh.
        assert_eq!(Role::from_property("MeshContent"), Some(Role::Mesh));
    }

    /// A DOM reports Roblox's modern `Content`-typed names. Missing these is
    /// silent: the asset still downloads, it just loses its PBR slot and the
    /// exporter cannot wire it into a material.
    #[test]
    fn modern_content_property_names_are_recognised() {
        assert_eq!(Role::from_property("MeshContent"), Some(Role::Mesh));
        assert_eq!(Role::from_property("TextureContent"), Some(Role::Texture));
        assert_eq!(Role::from_property("TextureID"), Some(Role::Texture));
        assert_eq!(Role::from_property("ColorMapContent"), Some(Role::BaseColor));
    }
}
