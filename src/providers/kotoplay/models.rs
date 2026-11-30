//! The JSON KotoPlay (`kotoplay.to/data/*`) and MegaPlay (`megaplay.buzz/stream/getSourcesNew`) answer with.
//! Every field tolerates a missing key or `null`, so one odd entry never fails a whole list.

use serde::{Deserialize, Deserializer};

/// `GET /data/suggest?q=` and `GET /data/anime?slug=` both answer `{"anime": [...]}`.
#[derive(Debug, Deserialize)]
pub(crate) struct AnimeList {
    #[serde(default, deserialize_with = "null_as_default")]
    pub anime: Vec<Anime>,
}

#[derive(Debug, Default, Deserialize)]
pub(crate) struct Anime {
    #[serde(default, deserialize_with = "null_as_default")]
    pub slug: String,
    #[serde(default, deserialize_with = "null_as_default")]
    pub title: String,
    #[serde(default)]
    pub poster: Option<String>,
    /// "TV", "Movie", "OVA", "ONA", "Special".
    #[serde(rename = "type", default, deserialize_with = "null_as_default")]
    pub kind: String,
    #[serde(default)]
    pub year: Option<i64>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub short_description: Option<String>,
    #[serde(default)]
    pub duration: Option<String>,
    #[serde(default, deserialize_with = "null_as_default")]
    pub genres: Vec<Named>,
    /// Only in `/data/anime`: the episodes.
    #[serde(default, deserialize_with = "null_as_default")]
    pub chapters: Vec<Chapter>,
}

#[derive(Debug, Default, Deserialize)]
pub(crate) struct Named {
    #[serde(default, deserialize_with = "null_as_default")]
    pub name: String,
}

#[derive(Debug, Default, Deserialize)]
pub(crate) struct Chapter {
    #[serde(default)]
    pub id: i64,
    /// A string in the API ("1", sometimes "12.5" for a recap).
    #[serde(default, deserialize_with = "null_as_default")]
    pub chapter_number: String,
    #[serde(default, deserialize_with = "null_as_default")]
    pub title: String,
}

/// `GET /data/servers?chapter=`.
#[derive(Debug, Deserialize)]
pub(crate) struct ServersResponse {
    #[serde(default)]
    pub ok: bool,
    #[serde(default)]
    pub servers: Servers,
}

#[derive(Debug, Default, Deserialize)]
pub(crate) struct Servers {
    #[serde(default, deserialize_with = "null_as_default")]
    pub sub: Vec<Server>,
    #[serde(default, deserialize_with = "null_as_default")]
    pub dub: Vec<Server>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub(crate) struct Server {
    #[serde(default, deserialize_with = "null_as_default")]
    pub name: String,
    #[serde(default, deserialize_with = "null_as_default")]
    pub link: String,
}

/// `GET megaplay.buzz/stream/getSourcesNew?id=`: the stream is in `enc` (AES-256-CBC) or, unencrypted, `sources`.
#[derive(Debug, Default, Deserialize)]
pub(crate) struct SourcesResponse {
    #[serde(default, deserialize_with = "null_as_default")]
    pub tracks: Vec<Track>,
    #[serde(default)]
    pub enc: Option<String>,
    #[serde(default)]
    pub sources: Option<serde_json::Value>,
    #[serde(default)]
    pub intro: Option<Span>,
    #[serde(default)]
    pub outro: Option<Span>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub(crate) struct Track {
    #[serde(default, deserialize_with = "null_as_default")]
    pub file: String,
    #[serde(default, deserialize_with = "null_as_default")]
    pub label: String,
    #[serde(default, deserialize_with = "null_as_default")]
    pub kind: String,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
pub struct Span {
    #[serde(default)]
    pub start: u64,
    #[serde(default)]
    pub end: u64,
}

/// The decrypted `enc`: `{"file": ".../master.m3u8"}`.
#[derive(Debug, Deserialize)]
pub(crate) struct DecryptedSource {
    #[serde(default, deserialize_with = "null_as_default")]
    pub file: String,
}

fn null_as_default<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: Default + Deserialize<'de>,
{
    Ok(Option::<T>::deserialize(deserializer)?.unwrap_or_default())
}
