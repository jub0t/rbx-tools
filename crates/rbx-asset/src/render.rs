//! Build a character nobody is wearing.
//!
//! The 3D thumbnail endpoints are all keyed to something that already exists:
//! a user, a saved outfit, a catalog asset. But the website's try-on feature
//! needs to render combinations that exist nowhere, and the endpoint behind
//! it — `POST avatar.roblox.com/v1/avatar/render` — takes the whole avatar
//! definition inline: asset list, body colors, scales, rig type. No user has
//! to wear the items, nothing is created on the account, and ownership is
//! never consulted. With `thumbnailType: "3d"` it answers with the same
//! OBJ + MTL + textures payload the other 3D thumbnails use.
//!
//! (The obvious alternative, creating a scratch outfit and rendering that,
//! does not work: outfit creation rejects assets the account does not own.)
//!
//! Writes need Roblox's CSRF handshake on top of the cookie: a POST without
//! a token is rejected with 403, and that rejection carries the token to
//! retry with in its `x-csrf-token` header.

use serde::Deserialize;
use serde_json::{json, Value};

use crate::error::{Error, Result};
use crate::thumb3d::Thumb3d;
use crate::{Client, UA};

const RENDER: &str = "https://avatar.roblox.com/v1/avatar/render";

/// A character described in JSON instead of worn by a user.
///
/// ```json
/// {
///   "name": "my look",
///   "avatarType": "R15",
///   "assets": [11884330, { "id": 14521029651, "order": 2 }],
///   "bodyColors": { "head": "#F3B700", "torso": "#F3B700" },
///   "scale": { "height": 1.0, "width": 0.9 }
/// }
/// ```
///
/// Only `assets` is required. Body parts (bundles' individual pieces, heads,
/// hair) are just assets like everything else; anything not specified falls
/// back to the default blocky body.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct BuildConfig {
    /// Label for output files. Optional.
    #[serde(default)]
    pub name: Option<String>,
    /// "R15" (default) or "R6".
    #[serde(default, alias = "avatar", alias = "playerAvatarType")]
    pub avatar_type: Option<String>,
    /// Catalog asset ids: clothing, accessories, body parts, faces.
    pub assets: Vec<AssetEntry>,
    #[serde(default)]
    pub body_colors: Option<BodyColors>,
    #[serde(default)]
    pub scale: Option<Scale>,
}

/// An asset either as a bare id or with layered-clothing metadata.
#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
pub enum AssetEntry {
    Id(u64),
    Detailed {
        id: u64,
        /// Layering order for layered clothing (1 = innermost).
        #[serde(default)]
        order: Option<u32>,
        /// Layered-clothing puffiness override, 0.0–1.0.
        #[serde(default)]
        puffiness: Option<f32>,
    },
}

impl AssetEntry {
    pub fn id(&self) -> u64 {
        match self {
            AssetEntry::Id(id) | AssetEntry::Detailed { id, .. } => *id,
        }
    }

    fn to_json(&self) -> Value {
        match self {
            AssetEntry::Id(id) => json!({ "id": id }),
            AssetEntry::Detailed { id, order: None, puffiness: None } => json!({ "id": id }),
            AssetEntry::Detailed { id, order, puffiness } => {
                let mut meta = json!({ "version": 1 });
                if let Some(o) = order {
                    meta["order"] = json!(o);
                }
                if let Some(p) = puffiness {
                    meta["puffiness"] = json!(p);
                }
                json!({ "id": id, "meta": meta })
            }
        }
    }
}

/// Skin colors as hex strings ("#A3A2A5" or "A3A2A5"). Unset parts default
/// to a neutral grey.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct BodyColors {
    #[serde(default)]
    pub head: Option<String>,
    #[serde(default)]
    pub torso: Option<String>,
    #[serde(default)]
    pub left_arm: Option<String>,
    #[serde(default)]
    pub right_arm: Option<String>,
    #[serde(default)]
    pub left_leg: Option<String>,
    #[serde(default)]
    pub right_leg: Option<String>,
}

impl BodyColors {
    fn to_json(&self) -> Result<Value> {
        const DEFAULT: &str = "A3A2A5"; // mid grey, the classic default look
        let hex = |c: &Option<String>| -> Result<String> {
            let Some(c) = c else { return Ok(DEFAULT.into()) };
            let h = c.trim().trim_start_matches('#');
            if h.len() == 6 && h.bytes().all(|b| b.is_ascii_hexdigit()) {
                Ok(h.to_ascii_uppercase())
            } else {
                Err(Error::Decode(format!(
                    "body color {c:?} is not a hex color like \"#A3A2A5\""
                )))
            }
        };
        Ok(json!({
            "headColor": hex(&self.head)?,
            "torsoColor": hex(&self.torso)?,
            "leftArmColor": hex(&self.left_arm)?,
            "rightArmColor": hex(&self.right_arm)?,
            "leftLegColor": hex(&self.left_leg)?,
            "rightLegColor": hex(&self.right_leg)?,
        }))
    }
}

/// Avatar scaling sliders, same ranges the in-game editor allows.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Scale {
    #[serde(default)]
    pub height: Option<f32>,
    #[serde(default)]
    pub width: Option<f32>,
    #[serde(default)]
    pub head: Option<f32>,
    #[serde(default)]
    pub depth: Option<f32>,
    /// 0.0 = classic proportions, 1.0 = slender.
    #[serde(default)]
    pub proportion: Option<f32>,
    /// 0.0 = classic body type, 1.0 = Rthro.
    #[serde(default)]
    pub body_type: Option<f32>,
}

impl BuildConfig {
    /// The request body `v1/avatar/render` expects.
    pub fn payload(&self) -> Result<Value> {
        if self.assets.is_empty() {
            return Err(Error::Decode("config lists no assets".into()));
        }
        let avatar_type = match self.avatar_type.as_deref() {
            None => "R15",
            Some(t) if t.eq_ignore_ascii_case("r15") => "R15",
            Some(t) if t.eq_ignore_ascii_case("r6") => "R6",
            Some(t) => {
                return Err(Error::Decode(format!(
                    "avatarType {t:?} is neither \"R15\" nor \"R6\""
                )))
            }
        };
        let s = self.scale.clone().unwrap_or_default();
        Ok(json!({
            "thumbnailConfig": {
                // 1 is the headshot crop; 2 is the full body, which is the
                // only one whose 3d payload covers the whole character.
                "thumbnailId": 2,
                "thumbnailType": "3d",
                "size": "420x420",
            },
            "avatarDefinition": {
                "assets": self.assets.iter().map(AssetEntry::to_json).collect::<Vec<_>>(),
                "bodyColors": self.body_colors.clone().unwrap_or_default().to_json()?,
                "playerAvatarType": { "playerAvatarType": avatar_type },
                "scales": {
                    "height": s.height.unwrap_or(1.0),
                    "width": s.width.unwrap_or(1.0),
                    "head": s.head.unwrap_or(1.0),
                    "depth": s.depth.unwrap_or(1.0),
                    "proportion": s.proportion.unwrap_or(0.0),
                    "bodyType": s.body_type.unwrap_or(0.0),
                },
            },
        }))
    }
}

impl Client {
    /// Render a character built from a config, without anyone wearing it.
    ///
    /// Same Pending → Completed polling as the other 3D thumbnails, except
    /// each poll re-POSTs the definition (the render is keyed to it, not to
    /// any id).
    pub fn render_build(&self, cfg: &BuildConfig) -> Result<Thumb3d> {
        let body = cfg.payload()?;
        let mut payload_url = None;
        for _ in 0..10 {
            let v = self.post_json(RENDER, &body, 0)?;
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
                        "render is unavailable (state {other:?}); an asset id may be \
                         invalid or moderated"
                    )))
                }
            }
        }
        let payload_url = payload_url.ok_or_else(|| {
            Error::Http("render still pending after 10 polls; retry shortly".into())
        })?;
        self.payload_to_thumb(&payload_url, 0)
    }

    /// POST JSON with the CSRF dance: the first write on a session is
    /// rejected with 403 + `x-csrf-token`, and retried with that token. The
    /// minted token is cached on the client for subsequent writes.
    fn post_json(&self, url: &str, body: &Value, id: u64) -> Result<Value> {
        let mut token = self.csrf.lock().unwrap().clone();
        for attempt in 0..2 {
            let mut req = self
                .agent
                .post(url)
                .config()
                .http_status_as_error(false)
                .build()
                .header("User-Agent", UA);
            if let Some(c) = &self.cookie {
                req = req.header("Cookie", &format!(".ROBLOSECURITY={c}"));
            }
            if let Some(t) = &token {
                req = req.header("X-CSRF-TOKEN", t);
            }
            let mut resp = req.send_json(body).map_err(|e| Error::Http(e.to_string()))?;
            let status = resp.status().as_u16();

            if status == 403 && attempt == 0 {
                if let Some(t) = resp
                    .headers()
                    .get("x-csrf-token")
                    .and_then(|h| h.to_str().ok())
                {
                    token = Some(t.to_string());
                    *self.csrf.lock().unwrap() = token.clone();
                    continue;
                }
            }

            let text = resp.body_mut().read_to_string().unwrap_or_default();
            if (200..300).contains(&status) {
                if text.trim().is_empty() {
                    return Ok(Value::Null);
                }
                return serde_json::from_str(&text).map_err(|e| Error::Decode(e.to_string()));
            }
            if status == 401 || status == 403 {
                // A 403 that survives the token retry means "no session",
                // same as the GET thumbnail endpoints.
                return Err(Error::NeedsAuth(id));
            }
            // Roblox wraps failures in an errors array whose message is the
            // useful part.
            let msg = serde_json::from_str::<Value>(&text)
                .ok()
                .and_then(|v| v["errors"][0]["message"].as_str().map(String::from))
                .unwrap_or(text);
            return Err(Error::Http(format!("status {status}: {msg}")));
        }
        unreachable!("second attempt always returns");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bare_ids_and_detailed_assets_both_parse() {
        let cfg: BuildConfig = serde_json::from_str(
            r#"{ "assets": [123, { "id": 456, "order": 2, "puffiness": 0.5 }] }"#,
        )
        .unwrap();
        assert_eq!(cfg.assets.len(), 2);
        assert_eq!(cfg.assets[0].id(), 123);
        assert_eq!(cfg.assets[1].id(), 456);

        let p = cfg.payload().unwrap();
        let def = &p["avatarDefinition"];
        assert_eq!(def["assets"][0], json!({ "id": 123 }));
        assert_eq!(def["assets"][1]["meta"]["order"], json!(2));
        assert_eq!(def["playerAvatarType"]["playerAvatarType"], json!("R15"));
        assert_eq!(p["thumbnailConfig"]["thumbnailType"], json!("3d"));
    }

    #[test]
    fn colors_accept_hash_prefix_and_reject_junk() {
        let ok = BodyColors { head: Some("#f3b700".into()), ..Default::default() };
        assert_eq!(ok.to_json().unwrap()["headColor"], json!("F3B700"));

        let bad = BodyColors { head: Some("red".into()), ..Default::default() };
        assert!(bad.to_json().is_err());
    }

    #[test]
    fn empty_asset_list_is_refused() {
        let cfg: BuildConfig = serde_json::from_str(r#"{ "assets": [] }"#).unwrap();
        assert!(cfg.payload().is_err());
    }

    #[test]
    fn unknown_config_keys_are_typos_not_noise() {
        assert!(serde_json::from_str::<BuildConfig>(r#"{ "asets": [1] }"#).is_err());
    }
}
