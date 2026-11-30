//! MegaPlay (`megaplay.buzz`), the player KotoPlay embeds: the embed page names a player id, `getSourcesNew`
//! answers the subtitle tracks and the HLS link, the link sealed with AES-256-CBC under a fixed key.

use aes::cipher::{BlockDecryptMut, KeyIvInit, block_padding::Pkcs7};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;

use super::models::{DecryptedSource, SourcesResponse};

pub const MEGAPLAY_BASE: &str = "https://megaplay.buzz";
/// The Referer the stream CDN wants: without it the playlist answers 403.
pub const MEGAPLAY_REFERER: &str = "https://megaplay.buzz/";

/// The player's key and IV, zero-padded to AES-256's 32 bytes and CBC's 16.
const KEY: &[u8] = b"i?LMTAx0Q6,:}50U";
const IV: &[u8] = b"W0;27ToaUpl_P%'c";

type Aes256CbcDec = cbc::Decryptor<aes::Aes256>;

/// The player id of an embed page: `data-id` of `<div id="megaplay-player" ...>`, attributes in any order.
pub(crate) fn player_id(html: &str) -> Option<String> {
    let start = html.find("id=\"megaplay-player\"")?;
    let tag_start = html[..start].rfind('<')?;
    let tag_end = start + html[start..].find('>')?;
    let tag = &html[tag_start..tag_end];
    let value = tag.split("data-id=\"").nth(1)?.split('"').next()?.trim();
    (!value.is_empty() && value.chars().all(|c| c.is_ascii_digit())).then(|| value.to_string())
}

/// Opens `enc`: base64url (padding optional), AES-256-CBC with PKCS#7, a JSON `{"file": ...}`.
pub(crate) fn decrypt(enc: &str) -> Result<String, String> {
    let trimmed = enc.trim().trim_end_matches('=');
    let mut data = URL_SAFE_NO_PAD
        .decode(trimmed)
        .map_err(|err| format!("enc is not base64url: {err}"))?;
    let mut key = [0u8; 32];
    key[..KEY.len()].copy_from_slice(KEY);
    let mut iv = [0u8; 16];
    iv[..IV.len()].copy_from_slice(IV);
    let plain = Aes256CbcDec::new(&key.into(), &iv.into())
        .decrypt_padded_mut::<Pkcs7>(&mut data)
        .map_err(|_| "enc did not decrypt".to_string())?;
    let source: DecryptedSource = serde_json::from_slice(plain)
        .map_err(|err| format!("decrypted source is not JSON: {err}"))?;
    if source.file.trim().is_empty() {
        return Err("decrypted source has no file".to_string());
    }
    Ok(source.file.trim().to_string())
}

/// The HLS link of a `getSourcesNew` answer: `enc` when present, else an unencrypted `sources` (a list of
/// `{file}`, one `{file}`, or a plain string).
pub(crate) fn stream_url(response: &SourcesResponse) -> Result<String, String> {
    if let Some(enc) = response.enc.as_deref().filter(|e| !e.trim().is_empty()) {
        return decrypt(enc);
    }
    let file = match response.sources.as_ref() {
        Some(serde_json::Value::String(url)) => Some(url.clone()),
        Some(serde_json::Value::Array(list)) => list.iter().find_map(|entry| {
            entry
                .get("file")
                .and_then(|f| f.as_str())
                .map(str::to_string)
        }),
        Some(serde_json::Value::Object(map)) => {
            map.get("file").and_then(|f| f.as_str()).map(str::to_string)
        }
        _ => None,
    };
    file.map(|f| f.trim().to_string())
        .filter(|f| f.starts_with("http"))
        .ok_or_else(|| "no stream in the sources answer".to_string())
}
