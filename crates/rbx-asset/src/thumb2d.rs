//! Rendered 2D catalog thumbnails.
//!
//! The image the catalog page shows is not stored with the asset: it is a
//! server-side render, delivered as a PNG of the item on a transparent
//! background. For meshes whose texture is a bare UV atlas, this render is
//! the only "picture of the item" that exists. Same Pending → Completed
//! polling as the 3D endpoints, but it answers anonymous callers.

use crate::error::{Error, Result};
use crate::Client;

const ASSET_2D: &str = "https://thumbnails.roblox.com/v1/assets";

/// Sizes the endpoint honours; anything else is rejected with a 400.
pub const THUMB2D_SIZES: &[&str] = &[
    "30x30", "42x42", "50x50", "60x62", "75x75", "110x110", "140x140", "150x150", "160x100",
    "160x600", "250x250", "256x144", "300x250", "304x166", "384x216", "396x216", "420x420",
    "480x270", "512x512", "576x324", "700x700", "728x90", "768x432", "1200x80",
];

impl Client {
    /// Download the rendered catalog thumbnail of an asset at `size`
    /// (e.g. `"420x420"`; see [`THUMB2D_SIZES`]).
    pub fn asset_thumb2d(&self, asset_id: u64, size: &str) -> Result<Vec<u8>> {
        let url =
            format!("{ASSET_2D}?assetIds={asset_id}&size={size}&format=Png&isCircular=false");
        // Renders are generated on demand; a cold target starts out Pending.
        for _ in 0..10 {
            let v = self.get_json(&url, asset_id)?;
            let entry = &v["data"][0];
            match entry["state"].as_str().unwrap_or("") {
                "Completed" => {
                    let img = entry["imageUrl"].as_str().ok_or_else(|| {
                        Error::Decode(format!("thumbnail for {asset_id} lacks imageUrl"))
                    })?;
                    return self.get(img, asset_id);
                }
                "Pending" | "InReview" => {
                    std::thread::sleep(std::time::Duration::from_secs(1))
                }
                other => {
                    return Err(Error::Decode(format!(
                        "thumbnail for {asset_id} is unavailable (state {other:?})"
                    )))
                }
            }
        }
        Err(Error::Http(format!(
            "thumbnail for {asset_id} still rendering; retry shortly"
        )))
    }
}
