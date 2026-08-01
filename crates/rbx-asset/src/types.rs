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
                "this is layered clothing: the mesh is a deformable cage meant to wrap \
                 a body, so it will look odd standing alone",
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
        8 => ("Hat", Geometry),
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
        57 => ("TShirtAccessory", Layered),
        58 => ("ShirtAccessory", Layered),
        59 => ("PantsAccessory", Layered),
        60 => ("JacketAccessory", Layered),
        61 => ("SweaterAccessory", Layered),
        62 => ("ShortsAccessory", Layered),
        63 => ("LeftShoeAccessory", Layered),
        64 => ("RightShoeAccessory", Layered),
        65 => ("DressSkirtAccessory", Layered),
        66 => ("FontFamily", NonVisual),
        67 | 68 => ("EyebrowAccessory", Geometry),
        69 => ("EyelashAccessory", Geometry),
        70 => ("MoodAnimation", Animation),
        71 => ("DynamicHead", Geometry),
        73 => ("EmoteAnimation", Animation),
        // 78/79 verified against the live avatar API, which reports them on
        // real characters; earlier guesses had 78 as Video.
        78 => ("MoodAnimation", Animation),
        79 => ("DynamicHead", Geometry),
        _ => ("Unknown", Unknown),
    }
}

/// What a referenced asset is used for, recovered from the property that names it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Role {
    Mesh,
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
