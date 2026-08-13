//! Server-composited 3D thumbnails.
//!
//! Roblox will render any user's avatar, or any catalog asset, into a finished
//! OBJ + MTL + textures bundle on its own servers. For layered clothing this is
//! the only way to see the garment draped on a body instead of as a floating
//! deformation cage, and for avatars it delivers the whole character in one
//! request instead of a dozen.
//!
//! The flow is two-step: the thumbnail endpoint returns a JSON pointer to a
//! payload on the CDN, and that payload names the obj, mtl, and texture files.
//! Modern payloads use full signed `fts.rbxcdn.com` URLs; older ones used bare
//! CDN hashes. The MTL refers to textures by the same strings the payload
//! uses, so a caller renaming the files must rewrite the MTL to match.
//!
//! The endpoint itself answers anonymous callers with a 403 ("invalid
//! authentication data"): that is an auth gate, not a restriction on the item.

use crate::error::{Error, Result};
use crate::Client;

const AVATAR_3D: &str = "https://thumbnails.roblox.com/v1/users/avatar-3d?userId=";
const ASSET_3D: &str = "https://thumbnails.roblox.com/v1/assets-thumbnail-3d?assetId=";
const OUTFIT_3D: &str = "https://thumbnails.roblox.com/v1/users/outfit-3d?outfitId=";
const OUTFIT: &str = "https://avatar.roblox.com/v1/outfits/";
const USERS: &str = "https://users.roblox.com/v1/users/";

/// A downloaded 3D thumbnail: geometry, material library, textures.
pub struct Thumb3d {
    /// Wavefront OBJ. Roblox omits the `mtllib` line, so it does not reference
    /// the MTL on its own.
    pub obj: Vec<u8>,
    pub mtl: Vec<u8>,
    /// `(source, bytes)` pairs, where `source` is the exact string (signed URL
    /// or bare hash) the MTL's `map_*` lines use to name the texture.
    pub textures: Vec<(String, Vec<u8>)>,
}

impl Client {
    /// Display name of a user id, for labelling output files.
    pub fn user_name(&self, user_id: u64) -> Result<String> {
        let v = self.get_json(&format!("{USERS}{user_id}"), user_id)?;
        Ok(v["name"].as_str().unwrap_or("user").to_string())
    }

    /// Download a user's current avatar as rendered by Roblox.
    pub fn avatar_3d(&self, user_id: u64) -> Result<Thumb3d> {
        self.thumb3d(&format!("{AVATAR_3D}{user_id}"), user_id)
    }

    /// Download the composited 3D thumbnail of a catalog asset.
    pub fn asset_3d(&self, asset_id: u64) -> Result<Thumb3d> {
        self.thumb3d(&format!("{ASSET_3D}{asset_id}"), asset_id)
    }

    /// Download a saved outfit as Roblox composites it.
    ///
    /// The same render an avatar gets, but for a costume nobody is wearing, so
    /// a wardrobe of looks can be pulled without touching the live avatar.
    pub fn outfit_3d(&self, outfit_id: u64) -> Result<Thumb3d> {
        self.thumb3d(&format!("{OUTFIT_3D}{outfit_id}"), outfit_id)
    }

    /// Name of a saved outfit, for labelling output files.
    pub fn outfit_name(&self, outfit_id: u64) -> Result<String> {
        let v = self.get_json(&format!("{OUTFIT}{outfit_id}/details"), outfit_id)?;
        Ok(v["name"].as_str().unwrap_or("outfit").to_string())
    }

    fn thumb3d(&self, url: &str, id: u64) -> Result<Thumb3d> {
        // Renders are generated on demand; a cold target starts out Pending.
        let mut payload_url = None;
        for _ in 0..10 {
            // A 403 here means "no session", never "restricted item": a
            // genuinely blocked render reports state Blocked instead.
            let v = self.get_json(url, id).map_err(|e| match e {
                Error::Forbidden(id) => Error::NeedsAuth(id),
                e => e,
            })?;
            match v["state"].as_str().unwrap_or("") {
                "Completed" => {
                    payload_url = v["imageUrl"].as_str().map(str::to_string);
                    break;
                }
                "Pending" | "InReview" => {
                    std::thread::sleep(std::time::Duration::from_secs(1))
                }
                other => {
                    return Err(Error::Decode(format!(
                        "3d thumbnail for {id} is unavailable (state {other:?})"
                    )))
                }
            }
        }
        let payload_url = payload_url.ok_or_else(|| {
            Error::Http(format!("3d thumbnail for {id} still rendering; retry shortly"))
        })?;
        self.payload_to_thumb(&payload_url, id)
    }

    /// Download the geometry a 3D-thumbnail payload URL points to. Shared
    /// with the avatar-render flow, which reaches the same payload format
    /// through a POST instead.
    pub(crate) fn payload_to_thumb(&self, payload_url: &str, id: u64) -> Result<Thumb3d> {
        let payload: serde_json::Value =
            serde_json::from_slice(&self.get(&payload_url, id)?)
                .map_err(|e| Error::Decode(e.to_string()))?;

        let obj = self.cdn(hash_of(&payload, "obj", id)?, id)?;
        let mtl = self.cdn(hash_of(&payload, "mtl", id)?, id)?;

        let mut textures = Vec::new();
        let listed = payload["textures"].as_array().map(|a| a.as_slice()).unwrap_or_default();
        for t in listed {
            if let Some(h) = t.as_str() {
                textures.push((h.to_string(), self.cdn(h, id)?));
            }
        }
        Ok(Thumb3d { obj, mtl, textures })
    }

    /// Fetch a payload entry: a full signed URL as-is, or a bare legacy hash.
    /// A hash's shard is derivable, but the derivation is folklore rather than
    /// contract, so treat it as a first guess and probe the rest on failure.
    fn cdn(&self, hash: &str, id: u64) -> Result<Vec<u8>> {
        if hash.starts_with("http") {
            return self.get(hash, id);
        }
        let mut last = Error::Http(format!("no CDN shard served {hash}"));
        let mut tried = [false; 8];
        for i in std::iter::once(cdn_shard(hash)).chain(0..8) {
            if std::mem::replace(&mut tried[i], true) {
                continue;
            }
            match self.get(&format!("https://t{i}.rbxcdn.com/{hash}"), id) {
                Ok(b) => return Ok(b),
                Err(e) => last = e,
            }
        }
        Err(last)
    }
}

/// Which `t{n}.rbxcdn.com` shard a hash lives on: XOR of the first 38 bytes
/// seeded with 31, mod 8.
fn cdn_shard(hash: &str) -> usize {
    let mut acc: u8 = 31;
    for &b in hash.as_bytes().iter().take(38) {
        acc ^= b;
    }
    (acc % 8) as usize
}

fn hash_of<'v>(payload: &'v serde_json::Value, key: &str, id: u64) -> Result<&'v str> {
    payload[key]
        .as_str()
        .ok_or_else(|| Error::Decode(format!("3d thumbnail payload for {id} lacks {key}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shard_guess_stays_in_range() {
        for h in ["", "abc", "30DAY-Avatar-1234567890abcdef-Png"] {
            assert!(cdn_shard(h) < 8);
        }
    }
}
