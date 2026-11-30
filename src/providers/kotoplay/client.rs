use std::time::Duration;

use futures::future::join_all;
use reqwest::Client;

use super::megaplay::{self, MEGAPLAY_BASE, MEGAPLAY_REFERER};
use super::models::{Anime, AnimeList, Chapter, Server, ServersResponse, SourcesResponse, Span};
use crate::providers::models::{
    CatalogItem, Episode, MediaDetails, MediaType, ProviderError, ProviderKind, ProviderMediaId,
    Release, Season, SourceMirror, SubtitleOption,
};

/// KotoPlay (`kotoplay.to`): an anime catalogue whose episodes play through MegaPlay (`megaplay.buzz`).
///
/// Search and details are KotoPlay's JSON (`/data/suggest`, `/data/anime`); an episode's servers come from
/// `/data/servers`, each a MegaPlay embed that resolves to an HLS link (see [`megaplay`]). The stream CDN wants
/// `Referer: https://megaplay.buzz/`, so every mirror carries it.
const SITE_BASE: &str = "https://kotoplay.to";
const SITE_REFERER: &str = "https://kotoplay.to/";
pub const USER_AGENT: &str = "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0 Safari/537.36";

/// A KotoPlay release's `resource_id`: this prefix and the MegaPlay embed link. The app keeps it, so playback can
/// resolve a fresh link (the HLS link is signed) and the subtitle call can list the server's tracks.
pub const RESOURCE_PREFIX: &str = "kotoplay:";

#[derive(Debug, Clone)]
pub struct KotoPlayClient {
    client: Client,
}

impl Default for KotoPlayClient {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Debug)]
pub enum KotoPlayError {
    Network(String),
    Parsing(String),
    NotFound,
}

impl std::fmt::Display for KotoPlayError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Network(message) => write!(f, "network error: {message}"),
            Self::Parsing(message) => write!(f, "parse error: {message}"),
            Self::NotFound => write!(f, "not found"),
        }
    }
}

impl From<KotoPlayError> for ProviderError {
    fn from(err: KotoPlayError) -> Self {
        match err {
            KotoPlayError::Network(message) => ProviderError::Network(message),
            KotoPlayError::Parsing(message) => ProviderError::Parsing(message),
            KotoPlayError::NotFound => ProviderError::NotFound,
        }
    }
}

impl From<reqwest::Error> for KotoPlayError {
    fn from(err: reqwest::Error) -> Self {
        Self::Network(err.to_string())
    }
}

/// One resolved MegaPlay server: the HLS link, its subtitles, and the opening and ending times it knows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MegaPlayStream {
    pub url: String,
    pub subtitles: Vec<SubtitleOption>,
    pub intro: Option<Span>,
    pub outro: Option<Span>,
}

impl KotoPlayClient {
    pub fn new() -> Self {
        let client = crate::net::http_client_builder()
            .user_agent(USER_AGENT)
            .timeout(Duration::from_secs(15))
            .connect_timeout(Duration::from_secs(8))
            .build()
            .unwrap_or_default();
        Self { client }
    }

    /// The headers every KotoPlay stream needs.
    pub fn stream_headers() -> Vec<(String, String)> {
        vec![
            ("Referer".to_string(), MEGAPLAY_REFERER.to_string()),
            ("User-Agent".to_string(), USER_AGENT.to_string()),
        ]
    }

    pub async fn search(&self, query: &str) -> Result<Vec<CatalogItem>, KotoPlayError> {
        let query = query.trim();
        if query.is_empty() {
            return Ok(Vec::new());
        }
        let list: AnimeList = self
            .client
            .get(format!("{SITE_BASE}/data/suggest"))
            .query(&[("q", query)])
            .header("Referer", SITE_REFERER)
            .send()
            .await?
            .error_for_status()?
            .json()
            .await
            .map_err(|err| KotoPlayError::Parsing(format!("suggest response: {err}")))?;
        Ok(list.anime.into_iter().filter_map(catalog_item).collect())
    }

    pub async fn details(&self, slug: &str) -> Result<MediaDetails, KotoPlayError> {
        let anime = self.fetch_anime(slug).await?;
        Ok(media_details(anime))
    }

    /// Every server of the episode (sub, then dub) that resolves, one release each, the same link only once.
    /// A film (or episode 0) plays its first chapter.
    pub async fn episode_streams(
        &self,
        slug: &str,
        _season: usize,
        episode: usize,
    ) -> Result<Vec<Release>, KotoPlayError> {
        let anime = self.fetch_anime(slug).await?;
        let chapter = pick_chapter(&anime, episode).ok_or(KotoPlayError::NotFound)?;
        let servers = self.fetch_servers(chapter.id).await?;
        let wanted: Vec<(&'static str, Server)> = servers
            .sub
            .into_iter()
            .map(|s| ("SUB", s))
            .chain(servers.dub.into_iter().map(|s| ("DUB", s)))
            .filter(|(_, s)| s.link.starts_with(MEGAPLAY_BASE))
            .collect();
        let resolved = join_all(wanted.iter().map(|(_, server)| self.resolve(&server.link))).await;

        let number = chapter_episode(chapter).unwrap_or(episode);
        let mut seen = std::collections::HashSet::new();
        let mut releases = Vec::new();
        for ((audio, server), result) in wanted.iter().zip(resolved) {
            match result {
                Ok(stream) => {
                    if !seen.insert(stream.url.clone()) {
                        continue;
                    }
                    releases.push(release_for(&anime, number, audio, server, stream));
                }
                Err(error) => log::warn!("kotoplay: server {} failed: {error}", server.link),
            }
        }
        if releases.is_empty() {
            return Err(KotoPlayError::Parsing(
                "no server of this episode resolved".to_string(),
            ));
        }
        Ok(releases)
    }

    /// Resolves a MegaPlay embed link: its player id, then `getSourcesNew`, then the sealed link.
    pub async fn resolve(&self, link: &str) -> Result<MegaPlayStream, KotoPlayError> {
        let html = self
            .client
            .get(link)
            .header("Referer", SITE_REFERER)
            .send()
            .await?
            .error_for_status()?
            .text()
            .await?;
        let id = megaplay::player_id(&html).ok_or_else(|| {
            KotoPlayError::Parsing("no MegaPlay player id in the embed".to_string())
        })?;
        let sources: SourcesResponse = self
            .client
            .get(format!("{MEGAPLAY_BASE}/stream/getSourcesNew"))
            .query(&[("id", id.as_str())])
            .header("Referer", link)
            .header("X-Requested-With", "XMLHttpRequest")
            .send()
            .await?
            .error_for_status()?
            .json()
            .await
            .map_err(|err| KotoPlayError::Parsing(format!("sources response: {err}")))?;
        let url = megaplay::stream_url(&sources).map_err(KotoPlayError::Parsing)?;
        Ok(MegaPlayStream {
            url,
            subtitles: subtitles(&sources),
            intro: sources.intro.filter(|s| s.end > s.start),
            outro: sources.outro.filter(|s| s.end > s.start),
        })
    }

    /// A fresh stream for a release's `resource_id` (see [`RESOURCE_PREFIX`]); None for any other id.
    pub async fn resolve_resource(
        &self,
        resource_id: &str,
    ) -> Option<Result<MegaPlayStream, KotoPlayError>> {
        let link = embed_link(resource_id)?;
        Some(self.resolve(link).await)
    }

    async fn fetch_anime(&self, slug: &str) -> Result<Anime, KotoPlayError> {
        let slug = slug.trim();
        if slug.is_empty() {
            return Err(KotoPlayError::NotFound);
        }
        let list: AnimeList = self
            .client
            .get(format!("{SITE_BASE}/data/anime"))
            .query(&[("slug", slug)])
            .header("Referer", SITE_REFERER)
            .send()
            .await?
            .error_for_status()?
            .json()
            .await
            .map_err(|err| KotoPlayError::Parsing(format!("anime response: {err}")))?;
        list.anime
            .into_iter()
            .find(|a| a.slug == slug)
            .ok_or(KotoPlayError::NotFound)
    }

    async fn fetch_servers(
        &self,
        chapter_id: i64,
    ) -> Result<super::models::Servers, KotoPlayError> {
        let response: ServersResponse = self
            .client
            .get(format!("{SITE_BASE}/data/servers"))
            .query(&[("chapter", chapter_id.to_string())])
            .header("Referer", SITE_REFERER)
            .send()
            .await?
            .error_for_status()?
            .json()
            .await
            .map_err(|err| KotoPlayError::Parsing(format!("servers response: {err}")))?;
        if !response.ok {
            return Err(KotoPlayError::NotFound);
        }
        Ok(response.servers)
    }
}

/// The MegaPlay embed link inside a KotoPlay `resource_id`, or None for any other id.
pub fn embed_link(resource_id: &str) -> Option<&str> {
    resource_id
        .strip_prefix(RESOURCE_PREFIX)
        .map(str::trim)
        .filter(|link| link.starts_with(MEGAPLAY_BASE))
}

pub(crate) fn media_type(kind: &str) -> MediaType {
    if kind.trim().eq_ignore_ascii_case("movie") {
        MediaType::Movie
    } else {
        MediaType::Series
    }
}

pub(crate) fn catalog_item(anime: Anime) -> Option<CatalogItem> {
    if anime.slug.trim().is_empty() || anime.title.trim().is_empty() {
        return None;
    }
    Some(CatalogItem {
        id: ProviderMediaId {
            provider: ProviderKind::KotoPlay,
            value: anime.slug,
        },
        title: decode_entities(&anime.title),
        media_type: media_type(&anime.kind),
        year: anime.year.filter(|y| *y > 0).map(|y| y.to_string()),
        poster_url: anime.poster.filter(|p| p.starts_with("http")),
        season_count: None,
    })
}

/// A whole-number episode of a chapter ("1", "12"); a recap such as "12.5" has none and is left out.
pub(crate) fn chapter_episode(chapter: &Chapter) -> Option<usize> {
    chapter
        .chapter_number
        .trim()
        .parse::<usize>()
        .ok()
        .filter(|n| *n > 0)
}

pub(crate) fn media_details(anime: Anime) -> MediaDetails {
    let kind = media_type(&anime.kind);
    let episodes: Vec<Episode> = anime
        .chapters
        .iter()
        .filter_map(|chapter| {
            let number = chapter_episode(chapter)?;
            let title = decode_entities(chapter.title.trim());
            Some(Episode {
                season: 1,
                number,
                title: Some(if title.is_empty() {
                    format!("Episode {number}")
                } else {
                    title
                }),
                overview: None,
            })
        })
        .collect();
    let seasons = if kind == MediaType::Series && !episodes.is_empty() {
        vec![Season {
            number: 1,
            episodes,
        }]
    } else {
        Vec::new()
    };
    let description = anime
        .description
        .or(anime.short_description)
        .map(|d| decode_entities(d.trim()))
        .filter(|d| !d.is_empty());
    MediaDetails {
        id: ProviderMediaId {
            provider: ProviderKind::KotoPlay,
            value: anime.slug,
        },
        title: decode_entities(&anime.title),
        media_type: kind,
        year: anime.year.filter(|y| *y > 0).map(|y| y.to_string()),
        description,
        tagline: None,
        imdb_rating: None,
        director: None,
        stars: None,
        prints: None,
        audios: None,
        poster_url: anime.poster.filter(|p| p.starts_with("http")),
        duration: anime
            .duration
            .filter(|d| !d.trim().is_empty())
            .map(|d| format!("{d}m")),
        genres: anime
            .genres
            .into_iter()
            .map(|g| g.name)
            .filter(|g| !g.trim().is_empty())
            .collect(),
        seasons,
        dubs: Vec::new(),
    }
}

/// The chapter of [episode]; a film, or episode 0, is its first chapter.
pub(crate) fn pick_chapter(anime: &Anime, episode: usize) -> Option<&Chapter> {
    if episode == 0 || media_type(&anime.kind) == MediaType::Movie {
        return anime.chapters.first();
    }
    anime
        .chapters
        .iter()
        .find(|c| chapter_episode(c) == Some(episode))
}

fn release_for(
    anime: &Anime,
    episode: usize,
    audio: &str,
    server: &Server,
    stream: MegaPlayStream,
) -> Release {
    let label = format!("[{audio}] {}", server.name.trim());
    let series = media_type(&anime.kind) == MediaType::Series;
    Release {
        provider: ProviderKind::KotoPlay,
        filename: if series {
            format!("{} - E{episode:02} {label}", decode_entities(&anime.title))
        } else {
            format!("{} {label}", decode_entities(&anime.title))
        },
        quality: None,
        codec: None,
        language: Some(
            if audio == "DUB" {
                "English"
            } else {
                "Japanese"
            }
            .to_string(),
        ),
        size_bytes: None,
        season: series.then_some(1),
        episode: series.then_some(episode),
        mirrors: vec![SourceMirror {
            label,
            resolver_url: stream.url,
            headers: KotoPlayClient::stream_headers(),
            direct_file: true,
        }],
        resource_id: Some(format!("{RESOURCE_PREFIX}{}", server.link.trim())),
    }
}

pub(crate) fn subtitles(sources: &SourcesResponse) -> Vec<SubtitleOption> {
    sources
        .tracks
        .iter()
        .filter(|t| {
            t.kind.eq_ignore_ascii_case("captions") || t.kind.eq_ignore_ascii_case("subtitles")
        })
        .filter(|t| t.file.starts_with("http"))
        .map(|t| SubtitleOption {
            name: if t.label.trim().is_empty() {
                "Subtitles".to_string()
            } else {
                t.label.trim().to_string()
            },
            url: t.file.trim().to_string(),
        })
        .collect()
}

/// Decodes the HTML entities KotoPlay leaves in titles (`I&#39;m Luffy!`, `&amp;`).
pub(crate) fn decode_entities(text: &str) -> String {
    if !text.contains('&') {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find('&') {
        out.push_str(&rest[..start]);
        let tail = &rest[start..];
        let decoded = tail.find(';').filter(|end| *end <= 10).and_then(|end| {
            let entity = &tail[1..end];
            let ch = match entity {
                "amp" => Some('&'),
                "lt" => Some('<'),
                "gt" => Some('>'),
                "quot" => Some('"'),
                "apos" => Some('\''),
                "nbsp" => Some(' '),
                _ => entity
                    .strip_prefix("#x")
                    .or_else(|| entity.strip_prefix("#X"))
                    .and_then(|hex| u32::from_str_radix(hex, 16).ok())
                    .or_else(|| {
                        entity
                            .strip_prefix('#')
                            .and_then(|dec| dec.parse::<u32>().ok())
                    })
                    .and_then(char::from_u32),
            }?;
            Some((ch, end))
        });
        match decoded {
            Some((ch, end)) => {
                out.push(ch);
                rest = &tail[end + 1..];
            }
            None => {
                out.push('&');
                rest = &tail[1..];
            }
        }
    }
    out.push_str(rest);
    out
}
