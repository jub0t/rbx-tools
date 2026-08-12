//! Catalog taxonomy.
//!
//! A catalog id can point at wildly different things. Some carry geometry, some
//! are flat textures painted onto the stock avatar, some are neither. Knowing
//! which up front turns "no meshes recovered" into an accurate explanation.

/// What kind of data an asset type actually contains.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shape {
    /// Carries a mesh.
    Geometry,
    /// A texture applied to the stock avatar. No geometry exists to extract.
    Flat,
    /// A deformable cage that wraps a body rather than a standalone model.
    Layered,
    /// Several assets under one id.
    Bundle,
    /// Keyframe data posing a rig rather than geometry of its own.
    Animation,
    /// Audio, fonts, video.
    NonVisual,
    Unknown,
}

impl Shape {
    pub fn explain(self) -> Option<&'static str> {
        match self {
            Shape::Flat => Some(
                "this is a flat texture painted on the stock avatar, so expect images \
                 and no geometry",
            ),
            Shape::Layered => Some(
                "this is layered clothing: a garment mesh plus the deformation cages \
                 that wrap it onto a body, so it will look hollow standing alone; \
                 --thumb3d renders it worn instead",
            ),
            Shape::Bundle => Some("this is a bundle of several assets"),
            Shape::Animation => Some(
                "this is an animation: keyframe joint offsets, no geometry of its \
                 own; it exports as a glTF skeleton animation",
            ),
            Shape::NonVisual => Some("this asset type carries no 3D data"),
            _ => None,
        }
    }
}

/// Map a Roblox `assetTypeId` to a human name and what it contains.
pub fn classify(id: u32) -> (&'static str, Shape) {
    use Shape::*;
    match id {
        1 => ("Image", Flat),
        2 => ("T-Shirt", Flat),
        3 => ("Audio", NonVisual),
        4 => ("Mesh", Geometry),
        5 => ("Lua", NonVisual),
        8 => ("Hat", Geometry),
        10 => ("Model", Geometry),
        11 => ("Shirt", Flat),
        12 => ("Pants", Flat),
        13 => ("Decal", Flat),
        17 => ("Head", Geometry),
        18 => ("Face", Flat),
        19 => ("Gear", Geometry),
        24 => ("Animation", Animation),
        27 => ("Torso", Geometry),
        28 => ("RightArm", Geometry),
        29 => ("LeftArm", Geometry),
        30 => ("LeftLeg", Geometry),
        31 => ("RightLeg", Geometry),
        32 => ("Package", Bundle),
        38 => ("Plugin", NonVisual),
        39 => ("SolidModel", Geometry),
        40 => ("MeshPart", Geometry),
        // 48-56 are the avatar locomotion animation slots.
        48 => ("ClimbAnimation", Animation),
        49 => ("DeathAnimation", Animation),
        50 => ("FallAnimation", Animation),
        51 => ("IdleAnimation", Animation),
        52 => ("JumpAnimation", Animation),
        53 => ("RunAnimation", Animation),
        54 => ("SwimAnimation", Animation),
        55 => ("WalkAnimation", Animation),
        56 => ("PoseAnimation", Animation),
        41 => ("HairAccessory", Geometry),
        42 => ("FaceAccessory", Geometry),
        43 => ("NeckAccessory", Geometry),
        44 => ("ShoulderAccessory", Geometry),
        45 => ("FrontAccessory", Geometry),
        46 => ("BackAccessory", Geometry),
        47 => ("WaistAccessory", Geometry),
        57 => ("EarAccessory", Geometry),
        58 => ("EyeAccessory", Geometry),
        61 => ("EmoteAnimation", Animation),
        62 => ("Video", NonVisual),
        // 64-72 are the layered clothing family. These numbers are the ones
        // `Enum.AssetType` actually uses; the range is easy to get wrong
        // because the accessory blocks either side of it are contiguous while
        // this one is not (59, 60 and 63 are unassigned).
        64 => ("TShirtAccessory", Layered),
        65 => ("ShirtAccessory", Layered),
        66 => ("PantsAccessory", Layered),
        67 => ("JacketAccessory", Layered),
        68 => ("SweaterAccessory", Layered),
        69 => ("ShortsAccessory", Layered),
        70 => ("LeftShoeAccessory", Layered),
        71 => ("RightShoeAccessory", Layered),
        72 => ("DressSkirtAccessory", Layered),
        73 => ("FontFamily", NonVisual),
        74 => ("FontFace", NonVisual),
        75 => ("MeshHiddenSurfaceRemoval", Geometry),
        76 => ("EyebrowAccessory", Geometry),
        77 => ("EyelashAccessory", Geometry),
        // 78/79 were verified against the live avatar API, which reports them
        // on real characters; they are what pinned the rest of this range.
        78 => ("MoodAnimation", Animation),
        79 => ("DynamicHead", Geometry),
        80 => ("CodeSnippet", NonVisual),
        81 => ("AdsVideo", NonVisual),
        _ => ("Unknown", Unknown),
    }
}

#[cfg(test)]
mod classify_tests {
    use super::*;

    /// The layered clothing block is the easy one to shift, because the
    /// accessory ranges either side of it are contiguous and this one is not.
    /// 67 is a real live id: "Black Suit (Open) 1.0", asset 12739938322.
    #[test]
    fn layered_clothing_ids_match_the_live_catalog() {
        assert_eq!(classify(67), ("JacketAccessory", Shape::Layered));
        assert_eq!(classify(64), ("TShirtAccessory", Shape::Layered));
        assert_eq!(classify(72), ("DressSkirtAccessory", Shape::Layered));
        // The neighbours that anchor the range.
        assert_eq!(classify(58), ("EyeAccessory", Shape::Geometry));
        assert_eq!(classify(76), ("EyebrowAccessory", Shape::Geometry));
        assert_eq!(classify(78), ("MoodAnimation", Shape::Animation));
        assert_eq!(classify(79), ("DynamicHead", Shape::Geometry));
        // Unassigned gaps inside the range must not be guessed at.
        assert_eq!(classify(63).1, Shape::Unknown);
    }
}

/// What a referenced asset is used for, recovered from the property that names it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Role {
    Mesh,
    /// A layered-clothing deformation cage: `WrapLayer.CageMeshId` (the garment
    /// cage) or `WrapLayer.ReferenceMeshId` (the body it was fitted to). Both
    /// are low-poly control hulls used to wrap the garment onto a character,
    /// not geometry anyone wants to look at.
    Cage,
    Texture,
    BaseColor,
    Normal,
    Roughness,
    Metalness,
    /// A classic-clothing template: the UV sheet painted onto the stock avatar
    /// body. `ShirtTemplate`, `PantsTemplate`, or a T-shirt's `Graphic`.
    Clothing,
    /// A `KeyframeSequence` asset named by an `Animation.AnimationId`.
    Animation,
    Unknown,
}

impl Role {
    /// Classify by the property name that referenced the asset. This is what
    /// yields correctly-named PBR maps instead of a pile of anonymous images.
    ///
    /// Both spellings must be handled. Roblox migrated these properties to the
    /// `Content` type, renaming `MeshId` to `MeshContent` and `TextureId` to
    /// `TextureContent`; a DOM reports the modern canonical name while older
    /// files and raw byte scans still surface the legacy one.
    pub fn from_property(name: &str) -> Option<Role> {
        let lower = name.to_ascii_lowercase();
        // Compare against the name with any `content`/`id` suffix removed so a
        // future rename of the same channel keeps landing in the right slot.
        let stem = lower
            .strip_suffix("content")
            .or_else(|| lower.strip_suffix("id"))
            .unwrap_or(&lower);

        Some(match stem {
            "mesh" | "basemesh" => Role::Mesh,
            // `TemporaryCageMesh` is the in-progress spelling Studio writes
            // while an item is still being fitted; it names the same thing.
            "cagemesh" | "temporarycagemesh" | "referencemesh" => Role::Cage,
            "texture" | "texturepack" => Role::Texture,
            "colormap" => Role::BaseColor,
            "normalmap" => Role::Normal,
            "roughnessmap" => Role::Roughness,
            "metalnessmap" => Role::Metalness,
            "shirttemplate" | "pantstemplate" | "graphic" => Role::Clothing,
            "animation" => Role::Animation,
            _ => return None,
        })
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Role::Mesh => "mesh",
            Role::Cage => "cage",
            Role::Texture => "texture",
            Role::BaseColor => "basecolor",
            Role::Normal => "normal",
            Role::Roughness => "roughness",
            Role::Metalness => "metalness",
            Role::Clothing => "template",
            Role::Animation => "animation",
            Role::Unknown => "asset",
        }
    }
}

/// Sniff a downloaded blob by magic bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Blob {
    Mesh,
    BinaryModel,
    XmlModel,
    Png,
    Jpeg,
    WebP,
    Dds,
    Other,
}

impl Blob {
    pub fn sniff(data: &[u8]) -> Blob {
        if data.starts_with(b"version ") {
            Blob::Mesh
        } else if data.starts_with(b"<roblox!") {
            Blob::BinaryModel
        } else if data.starts_with(b"<roblox") {
            Blob::XmlModel
        } else if data.starts_with(b"\x89PNG") {
            Blob::Png
        } else if data.starts_with(&[0xff, 0xd8, 0xff]) {
            Blob::Jpeg
        } else if data.starts_with(b"RIFF") && data.get(8..12) == Some(b"WEBP") {
            Blob::WebP
        } else if data.starts_with(b"DDS") {
            Blob::Dds
        } else {
            Blob::Other
        }
    }

    pub fn extension(self) -> &'static str {
        match self {
            Blob::Mesh => "mesh",
            Blob::BinaryModel | Blob::XmlModel => "rbxm",
            Blob::Png => "png",
            Blob::Jpeg => "jpg",
            Blob::WebP => "webp",
            Blob::Dds => "dds",
            Blob::Other => "bin",
        }
    }

    pub fn is_image(self) -> bool {
        matches!(self, Blob::Png | Blob::Jpeg | Blob::WebP | Blob::Dds)
    }
}
