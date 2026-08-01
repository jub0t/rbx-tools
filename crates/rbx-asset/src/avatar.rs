//! Who is wearing what.
//!
//! `avatar.roblox.com` reports a user's current character: every worn asset
//! (accessories, clothing, body part packages, head) with its authoritative
//! asset type id. Unlike the 3D thumbnail service, this endpoint answers
//! anonymous callers.

use crate::error::Result;
use crate::Client;

const AVATAR: &str = "https://avatar.roblox.com/v1/users/";

/// One entry of a user's current character.
#[derive(Debug, Clone)]
pub struct Worn {
    pub id: u64,
    pub name: String,
    /// Asset type id, resolvable via [`crate::classify`].
    pub asset_type: u32,
}

impl Client {
    /// Everything a user's character currently wears, body parts included.
    pub fn avatar_wearing(&self, user_id: u64) -> Result<Vec<Worn>> {
        let v = self.get_json(&format!("{AVATAR}{user_id}/avatar"), user_id)?;
        Ok(v["assets"]
            .as_array()
            .map(|a| a.as_slice())
            .unwrap_or_default()
            .iter()
            .filter_map(|a| {
                Some(Worn {
                    id: a["id"].as_u64()?,
                    name: a["name"].as_str().unwrap_or("item").to_string(),
                    asset_type: a["assetType"]["id"].as_u64().unwrap_or(0) as u32,
                })
            })
            .collect())
    }
}
