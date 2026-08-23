//! Resolve Roblox catalog ids, download the assets behind them, and walk `.rbxm`
//! models for the meshes and textures they reference.
//!
//! # Authentication
//!
//! Assets uploaded in recent years return **401** to anonymous requests. That is
//! an authentication gate, not an ownership gate: any logged-in session can read
//! any public catalog item, and the request never consults your inventory. A
//! **403** is the genuinely restricted case, which no amount of authentication
//! opens.

#![forbid(unsafe_code)]

mod animation;
mod avatar;
mod error;
mod model;
mod render;
mod scene;
mod thumb2d;
mod thumb3d;
mod types;

pub use animation::{parse_animation, AnimAsset, Animation, PoseKey, Track};
pub use avatar::Worn;
pub use error::{Error, Result};
pub use model::{scan_model, AssetRef};
pub use scene::{parse_scene, DecalRef, Geom, Scene, ScenePart};
pub use render::{AssetEntry, BodyColors, BuildConfig, Scale};
pub use thumb2d::THUMB2D_SIZES;
pub use thumb3d::Thumb3d;
pub use types::{classify, Blob, Role, Shape};

use std::collections::BTreeMap;

const UA: &str = "rbxfetch (+https://github.com/jub0t/rbx-tools)";

const ASSET: &str = "https://assetdelivery.roblox.com/v1/asset/?id=";
const ASSET_META: &str = "https://assetdelivery.roblox.com/v1/assetId/";
const ECONOMY: &str = "https://economy.roblox.com/v2/assets/";
const BUNDLE: &str = "https://catalog.roblox.com/v1/bundles/";
const WHOAMI: &str = "https://users.roblox.com/v1/users/authenticated";

/// A resolved catalog item.
#[derive(Debug, Clone)]
pub struct Item {
    pub id: u64,
    pub name: String,
    pub type_name: &'static str,
    pub shape: Shape,
}

/// Who the current session belongs to.
#[derive(Debug, Clone)]
pub struct Identity {
    pub name: String,
    pub id: u64,
}

pub struct Client {
    agent: ureq::Agent,
    cookie: Option<String>,
    /// CSRF token minted by the first rejected write, reused for later ones.
    csrf: std::sync::Mutex<Option<String>>,
}

impl Client {
    pub fn new(cookie: Option<String>) -> Self {
        Client {
            agent: ureq::Agent::new_with_defaults(),
            cookie: cookie.filter(|c| !c.trim().is_empty()),
            csrf: std::sync::Mutex::new(None),
        }
    }

    pub fn is_authenticated(&self) -> bool {
        self.cookie.is_some()
    }

    fn get(&self, url: &str, asset_id: u64) -> Result<Vec<u8>> {
        let mut req = self.agent.get(url).header("User-Agent", UA);
        if let Some(c) = &self.cookie {
            req = req.header("Cookie", &format!(".ROBLOSECURITY={c}"));
        }

        let mut resp = match req.call() {
            Ok(r) => r,
            Err(ureq::Error::StatusCode(code)) => return Err(status_error(code, asset_id)),
            Err(e) => return Err(Error::Http(e.to_string())),
        };

        let code = resp.status().as_u16();
        if !(200..300).contains(&code) {
            return Err(status_error(code, asset_id));
        }

        resp.body_mut()
            .read_to_vec()
            .map_err(|e| Error::Http(e.to_string()))
    }

    fn get_json(&self, url: &str, asset_id: u64) -> Result<serde_json::Value> {
        let bytes = self.get(url, asset_id)?;
        serde_json::from_slice(&bytes).map_err(|e| Error::Decode(e.to_string()))
    }

    /// Validate the cookie and report who it belongs to.
    ///
    /// Worth calling before a long run: an expired cookie otherwise looks
    /// identical to a missing one, twenty failed requests later.
    pub fn whoami(&self) -> Result<Option<Identity>> {
        match self.get_json(WHOAMI, 0) {
            Ok(v) => Ok(Some(Identity {
                name: v["name"].as_str().unwrap_or("?").to_string(),
                id: v["id"].as_u64().unwrap_or(0),
            })),
            Err(Error::NeedsAuth(_)) => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// Resolve a catalog id to the asset(s) behind it, trying the asset endpoint
    /// first and falling back to bundles.
    pub fn resolve(&self, id: u64, force_bundle: bool) -> Result<Vec<Item>> {
        if !force_bundle {
            match self.get_json(&format!("{ECONOMY}{id}/details"), id) {
                Ok(v) => {
                    let type_id = v["AssetTypeId"].as_u64().unwrap_or(0) as u32;
                    let (type_name, shape) = classify(type_id);
                    return Ok(vec![Item {
                        id: v["AssetId"].as_u64().unwrap_or(id),
                        name: v["Name"].as_str().unwrap_or("asset").to_string(),
                        type_name,
                        shape,
                    }]);
                }
                Err(Error::NotFound(_)) => {}
                Err(e) => return Err(e),
            }
        }

        let v = self.get_json(&format!("{BUNDLE}{id}/details"), id)?;
        let items = v["items"]
            .as_array()
            .map(|a| a.as_slice())
            .unwrap_or_default()
            .iter()
            .filter(|it| it["type"].as_str() == Some("Asset"))
            .filter_map(|it| {
                Some(Item {
                    id: it["id"].as_u64()?,
                    name: it["name"].as_str().unwrap_or("part").to_string(),
                    type_name: "BundleItem",
                    shape: Shape::Geometry,
                })
            })
            .collect::<Vec<_>>();

        if items.is_empty() {
            return Err(Error::Decode(format!("bundle {id} lists no asset items")));
        }
        Ok(items)
    }

    /// Download an asset, falling back to the CDN-location endpoint.
    pub fn download(&self, asset_id: u64) -> Result<Vec<u8>> {
        match self.get(&format!("{ASSET}{asset_id}"), asset_id) {
            Ok(b) => return Ok(b),
            Err(Error::NotFound(_)) => {}
            Err(e) => return Err(e),
        }

        let meta = self.get_json(&format!("{ASSET_META}{asset_id}"), asset_id)?;
        let loc = meta["location"]
            .as_str()
            .ok_or_else(|| Error::Decode(format!("no CDN location for asset {asset_id}")))?;
        self.get(loc, asset_id)
    }
}

fn status_error(code: u16, asset_id: u64) -> Error {
    match code {
        401 => Error::NeedsAuth(asset_id),
        403 => Error::Forbidden(asset_id),
        404 => Error::NotFound(asset_id),
        other => Error::Http(format!("status {other}")),
    }
}

/// Group referenced assets by role, preferring the first of each kind seen.
pub fn by_role(refs: &[AssetRef]) -> BTreeMap<Role, u64> {
    let mut out = BTreeMap::new();
    for r in refs {
        out.entry(r.role).or_insert(r.id);
    }
    out
}
