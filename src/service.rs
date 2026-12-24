use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::models::BrowseMetrics;
use crate::providers::Provider;
use crate::providers::bdix::circleftp::CircleFtpClient;
use crate::providers::bdix::dhakaflix::client::DhakaFlixClient;
use crate::providers::fourkhdhub::FourKHdHubClient;
use crate::providers::models::{CatalogItem, MediaDetails, ProviderError, ProviderKind, Release};
use crate::providers::moviebox::client::MovieBoxClient;

fn moviebox_dash(release: &Release) -> bool {
    release
        .direct_url()
        .and_then(|url| url.split(['?', '#']).next())
        .is_some_and(|path| path.to_ascii_lowercase().ends_with(".mpd"))
}

fn moviebox_cookie(release: &Release) -> bool {
    release.mirrors.first().is_some_and(|m| {
        m.headers
            .iter()
            .any(|(k, v)| k.eq_ignore_ascii_case("cookie") && !v.is_empty())
    })
}

fn same_moviebox_variant(listed: &Release, fresh: &Release) -> bool {
    let same_resource = match listed.resource_id.as_deref().filter(|v| !v.is_empty()) {
        Some(id) => fresh.resource_id.as_deref() == Some(id),
        None => listed
            .direct_url()
            .zip(fresh.direct_url())
            .is_some_and(|(a, b)| a.split(['?', '#']).next() == b.split(['?', '#']).next()),
    };
    same_resource
        && listed.quality == fresh.quality
        && listed.codec == fresh.codec
        && listed.language == fresh.language
        && moviebox_dash(listed) == moviebox_dash(fresh)
        && (!moviebox_cookie(listed) || moviebox_cookie(fresh))
}

#[derive(Clone)]
pub struct MovieBoxService {
    pub client: MovieBoxClient,
    pub fourk_client: Option<FourKHdHubClient>,
    pub circleftp_client: CircleFtpClient,
    pub dhakaflix_client: DhakaFlixClient,
    pub addon_client: crate::providers::addons::AddonClient,
    pub dramachi_client: crate::providers::dramachi::DramachiClient,
    pub toonplay_client: crate::providers::toonplay::ToonPlayClient,
    pub kotoplay_client: crate::providers::kotoplay::KotoPlayClient,
    pub http_client: reqwest::Client,
}

impl Default for MovieBoxService {
    fn default() -> Self {
        Self::new()
    }
}

impl MovieBoxService {
    pub fn new() -> Self {
        let http_client = crate::net::http_client_builder()
            .timeout(std::time::Duration::from_secs(15))
            .build()
            .unwrap_or_default();

        Self {
            client: MovieBoxClient::new(),
            fourk_client: FourKHdHubClient::new().ok(),
            circleftp_client: CircleFtpClient::new(),
            dhakaflix_client: DhakaFlixClient::new(),
            addon_client: crate::providers::addons::AddonClient::new(),
            dramachi_client: crate::providers::dramachi::DramachiClient::new(),
            toonplay_client: crate::providers::toonplay::ToonPlayClient::new(),
            kotoplay_client: crate::providers::kotoplay::KotoPlayClient::new(),
            http_client,
        }
    }

    pub fn capabilities(&self, provider: ProviderKind) -> crate::providers::ProviderCapabilities {
        match provider {
            ProviderKind::MovieBox => Provider::capabilities(&self.client),
            ProviderKind::FourKHdHub => self
                .fourk_client
                .as_ref()
                .map(Provider::capabilities)
                .unwrap_or_default(),
            ProviderKind::BdixCircleFtp => Provider::capabilities(&self.circleftp_client),
            ProviderKind::BdixDhakaFlix => Provider::capabilities(&self.dhakaflix_client),
            ProviderKind::Addons => Provider::capabilities(&self.addon_client),
            ProviderKind::Dramachi => Provider::capabilities(&self.dramachi_client),
            ProviderKind::ToonPlay => Provider::capabilities(&self.toonplay_client),
            ProviderKind::KotoPlay => Provider::capabilities(&self.kotoplay_client),
        }
    }

    pub async fn suggest(&self, query: &str) -> Result<Vec<String>, String> {
        let payload = self
            .client
            .suggest(query)
            .await
            .map_err(|e| e.to_string())?;
        Ok(crate::providers::moviebox::adapt::moviebox_suggest_json_to_strings(&payload))
    }

    pub async fn search_typed(
        &self,
        provider: ProviderKind,
        query: &str,
        page: usize,
    ) -> Result<Vec<CatalogItem>, ProviderError> {
        match provider {
            ProviderKind::MovieBox => Provider::search(&self.client, query, page).await,
            ProviderKind::FourKHdHub => {
                let fourk = self.fourk_client.as_ref().ok_or_else(|| {
                    ProviderError::Unavailable("4KHDHub is unavailable".to_string())
                })?;
                Provider::search(fourk, query, page).await
            }
            ProviderKind::BdixCircleFtp => {
                Provider::search(&self.circleftp_client, query, page).await
            }
            ProviderKind::BdixDhakaFlix => {
                Provider::search(&self.dhakaflix_client, query, page).await
            }
            ProviderKind::Addons => Provider::search(&self.addon_client, query, page).await,
            ProviderKind::Dramachi => Provider::search(&self.dramachi_client, query, page).await,
            ProviderKind::ToonPlay => Provider::search(&self.toonplay_client, query, page).await,
            ProviderKind::KotoPlay => Provider::search(&self.kotoplay_client, query, page).await,
        }
    }

    pub async fn fetch_addon_catalog(
        &self,
        manifest_url: &str,
        r#type: &str,
        catalog_id: &str,
    ) -> Result<Vec<CatalogItem>, String> {
        self.fetch_addon_catalog_with_extra(manifest_url, r#type, catalog_id, None)
            .await
    }

    pub async fn fetch_addon_catalog_with_extra(
        &self,
        manifest_url: &str,
        r#type: &str,
        catalog_id: &str,
        extra: Option<&str>,
    ) -> Result<Vec<CatalogItem>, String> {
        let manifest_clone = manifest_url.to_string();
        let type_clone = r#type.to_string();
        let cat_id_clone = catalog_id.to_string();
        let extra_clone = extra.map(str::to_string);
        if let Ok(Some(cached)) = tokio::task::spawn_blocking(move || {
            crate::cache::get_addon_catalog_cache_with_extra_typed(
                &manifest_clone,
                &type_clone,
                &cat_id_clone,
                extra_clone.as_deref(),
            )
        })
        .await
        {
            return Ok(cached);
        }

        let base_url = crate::providers::addons::AddonClient::base_addon_url(manifest_url);
        let metas = self
            .addon_client
            .fetch_catalog(&base_url, r#type, catalog_id, extra)
            .await
            .map_err(|e| e.to_string())?;

        let items: Vec<CatalogItem> = metas
            .iter()
            .map(crate::providers::addons::adapter::meta_to_catalog_item)
            .collect();

        let manifest_clone = manifest_url.to_string();
        let type_clone = r#type.to_string();
        let cat_id_clone = catalog_id.to_string();
        let extra_clone = extra.map(str::to_string);
        let items_clone = items.clone();
        tokio::task::spawn_blocking(move || {
            crate::cache::set_addon_catalog_cache_with_extra_typed(
                &manifest_clone,
                &type_clone,
                &cat_id_clone,
                extra_clone.as_deref(),
                &items_clone,
            );
        });
        Ok(items)
    }

    pub async fn details_typed(
        &self,
        provider: ProviderKind,
        subject_id: &str,
    ) -> Result<MediaDetails, ProviderError> {
        match provider {
            ProviderKind::MovieBox => Provider::details(&self.client, subject_id).await,
            ProviderKind::FourKHdHub => {
                let fourk = self.fourk_client.as_ref().ok_or_else(|| {
                    ProviderError::Unavailable("4KHDHub is unavailable".to_string())
                })?;
                Provider::details(fourk, subject_id).await
            }
            ProviderKind::BdixCircleFtp => {
                Provider::details(&self.circleftp_client, subject_id).await
            }
            ProviderKind::BdixDhakaFlix => {
                Provider::details(&self.dhakaflix_client, subject_id).await
            }
            ProviderKind::Addons => Provider::details(&self.addon_client, subject_id).await,
            ProviderKind::Dramachi => Provider::details(&self.dramachi_client, subject_id).await,
            ProviderKind::ToonPlay => Provider::details(&self.toonplay_client, subject_id).await,
            ProviderKind::KotoPlay => Provider::details(&self.kotoplay_client, subject_id).await,
        }
    }

    pub async fn homepage(
        &self,
        tab_id: &str,
        page: usize,
    ) -> Result<
        (
            Vec<CatalogItem>,
            std::collections::HashMap<String, BrowseMetrics>,
        ),
        String,
    > {
        let payload = self
            .client
            .get_homepage(tab_id, page)
            .await
            .map_err(|e| e.to_string())?;
        Ok(crate::providers::moviebox::adapt::moviebox_homepage_json_to_catalog(&payload))
    }

    pub async fn fetch_collection_resolutions(&self, subject_id: &str) -> Result<Vec<u32>, String> {
        self.client
            .fetch_collection_resolutions(subject_id)
            .await
            .map_err(|e| e.to_string())
    }

    /// The playable sources of a title or episode.
    ///
    /// Every provider that can produce sources implements
    /// [`crate::providers::ReleaseProvider`]; the ones that cannot report an
    /// error instead of returning an empty list.
    pub async fn episode_streams(
        &self,
        provider: ProviderKind,
        subject_id: &str,
        season: usize,
        episode: usize,
    ) -> Result<Vec<crate::providers::models::Release>, String> {
        let result = match provider {
            ProviderKind::MovieBox => {
                crate::providers::ReleaseProvider::episode_streams(
                    &self.client,
                    subject_id,
                    season,
                    episode,
                )
                .await
            }
            ProviderKind::FourKHdHub => match self.fourk_client.as_ref() {
                Some(client) => {
                    crate::providers::ReleaseProvider::episode_streams(
                        client, subject_id, season, episode,
                    )
                    .await
                }
                None => Err(crate::providers::models::ProviderError::Unavailable(
                    "4KHDHub is unavailable".to_string(),
                )),
            },
            ProviderKind::BdixCircleFtp => {
                crate::providers::ReleaseProvider::episode_streams(
                    &self.circleftp_client,
                    subject_id,
                    season,
                    episode,
                )
                .await
            }
            ProviderKind::BdixDhakaFlix => {
                crate::providers::ReleaseProvider::episode_streams(
                    &self.dhakaflix_client,
                    subject_id,
                    season,
                    episode,
                )
                .await
            }
            ProviderKind::Dramachi => {
                crate::providers::ReleaseProvider::episode_streams(
                    &self.dramachi_client,
                    subject_id,
                    season,
                    episode,
                )
                .await
            }
            ProviderKind::ToonPlay => {
                crate::providers::ReleaseProvider::episode_streams(
                    &self.toonplay_client,
                    subject_id,
                    season,
                    episode,
                )
                .await
            }
            ProviderKind::KotoPlay => {
                crate::providers::ReleaseProvider::episode_streams(
                    &self.kotoplay_client,
                    subject_id,
                    season,
                    episode,
                )
                .await
            }
            ProviderKind::Addons => Err(crate::providers::models::ProviderError::Unavailable(
                "Addons do not expose episode streams".to_string(),
            )),
        };
        result.map_err(|error| error.to_string())
    }

    /// Resolves a release into a playable source.
    ///
    /// MovieBox links are signed and time limited, so they are refreshed
    /// before they are handed out. Every other provider uses the mirror of the
    /// release as it is.
    pub async fn resolve_playback(
        &self,
        provider: ProviderKind,
        subject_id: &str,
        release: &crate::providers::models::Release,
    ) -> Option<crate::providers::models::PlaybackSource> {
        if provider == ProviderKind::MovieBox {
            return self.refresh_moviebox_release(subject_id, release).await;
        }

        let mirror = release.mirrors.first()?;
        Some(crate::providers::models::PlaybackSource {
            provider: release.provider,
            url: mirror.resolver_url.clone(),
            headers: mirror.headers.clone(),
            subtitle: None,
            source_label: mirror.label.clone(),
            max_height: Some(release.resolution_u64()).filter(|height| *height > 0),
        })
    }

    /// A detector file and a signed manifest can share a resource ID. Refresh
    /// the selected kind so a file download never turns into a manifest.
    pub async fn refresh_moviebox_release(
        &self,
        subject_id: &str,
        release: &crate::providers::models::Release,
    ) -> Option<crate::providers::models::PlaybackSource> {
        if subject_id.trim().is_empty() || release.provider != ProviderKind::MovieBox {
            return None;
        }
        let season = release.season.unwrap_or(0);
        let episode = release.episode.unwrap_or(0);
        let releases = if moviebox_dash(release) || moviebox_cookie(release) {
            let payload = self
                .client
                .get_play_info(subject_id, season, episode)
                .await
                .ok()?;
            crate::providers::moviebox::adapt::moviebox_play_info_json_to_releases(
                &payload,
                season,
                episode,
                self.client.user_agent(),
            )
        } else {
            // Includes resource-position and H5 files, not just the detector.
            self.episode_streams(ProviderKind::MovieBox, subject_id, season, episode)
                .await
                .ok()?
        };
        let fresh = releases
            .iter()
            .find(|candidate| same_moviebox_variant(release, candidate))?;
        Self::playback_source_from_release(fresh)
    }

    /// Re-resolves a MovieBox release to a fresh signed URL.
    ///
    /// MovieBox links carry a `?sign=<token>&t=<expiry>` query, so a link that
    /// was listed a while ago can already be stale. Refreshing right before
    /// playback guarantees a working URL. Movies use the subject detector;
    /// series fall back to the H5 play endpoint. Returns `None` when the
    /// release cannot be refreshed, so callers keep the listed link.
    pub async fn refresh_moviebox_source(
        &self,
        subject_id: &str,
        resource_id: &str,
        season: usize,
        episode: usize,
    ) -> Option<crate::providers::models::PlaybackSource> {
        if subject_id.trim().is_empty() || resource_id.trim().is_empty() {
            return None;
        }
        let details = self.client.get_details(subject_id).await.ok()?;
        let detector_releases =
            crate::providers::moviebox::adapt::moviebox_detector_json_to_releases(
                &details,
                season,
                episode,
                self.client.user_agent(),
            );
        if let Some(release) = detector_releases
            .iter()
            .find(|release| release.resource_id.as_deref() == Some(resource_id))
        {
            return Self::playback_source_from_release(release);
        }

        let detail_slug = crate::providers::moviebox::adapt::moviebox_detail_slug(&details)?;
        let h5_payload = self
            .client
            .get_h5_play(subject_id, season, episode, &detail_slug)
            .await
            .ok()?;
        let h5_releases = crate::providers::moviebox::adapt::moviebox_h5_play_to_releases(
            &h5_payload,
            season,
            episode,
            self.client.user_agent(),
        );
        let release = h5_releases
            .iter()
            .find(|release| release.resource_id.as_deref() == Some(resource_id))?;
        Self::playback_source_from_release(release)
    }

    fn playback_source_from_release(
        release: &crate::providers::models::Release,
    ) -> Option<crate::providers::models::PlaybackSource> {
        let mirror = release.mirrors.first()?;
        Some(crate::providers::models::PlaybackSource {
            provider: crate::providers::models::ProviderKind::MovieBox,
            url: mirror.resolver_url.clone(),
            headers: mirror.headers.clone(),
            subtitle: None,
            source_label: mirror.label.clone(),
            max_height: Some(release.resolution_u64()).filter(|&h| h > 0),
        })
    }

    pub async fn get_ext_captions(
        &self,
        subject_id: &str,
        resource_id: &str,
        sibling_ids: &[String],
        season: usize,
        episode: usize,
    ) -> Result<Vec<crate::providers::models::SubtitleOption>, String> {
        // A KotoPlay release names its MegaPlay server: its tracks are that server's subtitles.
        if let Some(resolved) = self.kotoplay_client.resolve_resource(resource_id).await {
            return resolved
                .map(|stream| stream.subtitles)
                .map_err(|error| error.to_string());
        }
        if !subject_id.is_empty() && !resource_id.is_empty() {
            let sid = subject_id.to_string();
            let rid = resource_id.to_string();
            if let Ok(Some(cached)) = tokio::task::spawn_blocking(move || {
                crate::cache::get_captions_cache_typed(&sid, &rid)
            })
            .await
            {
                if !cached.is_empty() || sibling_ids.is_empty() {
                    return Ok(cached);
                }
            }
        }

        let mut all_captions = Vec::new();
        let mut seen_urls = std::collections::HashSet::new();

        let primary_fut = self.client.get_ext_captions(subject_id, resource_id);
        let mut sibling_futs = Vec::new();
        for sib in sibling_ids.iter().take(3) {
            if !sib.is_empty() && sib != subject_id {
                let client = &self.client;
                sibling_futs.push(async move {
                    tokio::time::timeout(std::time::Duration::from_secs(6), async move {
                        let page = if episode > 0 { (episode - 1) / 20 + 1 } else { 1 };
                        if let Ok((items, _)) =
                            client.fetch_resource_page(sib, season, episode, 0, page).await
                        {
                            let matched_item = find_matching_resource_item(&items, season, episode);
                            if let Some(item) = matched_item {
                                let item_rid = item
                                    .get("resourceId")
                                    .or_else(|| item.get("id"))
                                    .and_then(|v| {
                                        if let Some(n) = v.as_i64() {
                                            Some(n.to_string())
                                        } else if let Some(n) = v.as_u64() {
                                            Some(n.to_string())
                                        } else {
                                            v.as_str().map(|s| s.to_string())
                                        }
                                    });
                                if let Some(rid) = item_rid {
                                    if let Ok(res_payload) = client.get_ext_captions(sib, &rid).await
                                    {
                                        return crate::providers::moviebox::adapt::captions_json_to_options(
                                            &res_payload,
                                        );
                                    }
                                }
                            }
                        }
                        Vec::new()
                    })
                    .await
                    .unwrap_or_default()
                });
            }
        }

        let (primary_res, sibling_results) =
            tokio::join!(primary_fut, futures::future::join_all(sibling_futs));
        if let Ok(payload) = primary_res {
            Self::append_unique_captions(
                &mut all_captions,
                &mut seen_urls,
                crate::providers::moviebox::adapt::captions_json_to_options(&payload),
            );
        }
        for res in sibling_results {
            Self::append_unique_captions(&mut all_captions, &mut seen_urls, res);
        }
        let mut deduplicated: Vec<crate::providers::models::SubtitleOption> = Vec::new();
        let mut seen_languages = std::collections::HashSet::new();
        for sub in all_captions {
            let sanitized_lang = crate::util::sanitize_language_label(&sub.name);
            if seen_languages.insert(sanitized_lang) {
                deduplicated.push(sub);
            }
        }

        deduplicated.sort_by(|a, b| {
            let clean_a = crate::util::sanitize_language_label(&a.name);
            let clean_b = crate::util::sanitize_language_label(&b.name);
            if clean_a.eq_ignore_ascii_case("english") {
                std::cmp::Ordering::Less
            } else if clean_b.eq_ignore_ascii_case("english") {
                std::cmp::Ordering::Greater
            } else {
                clean_a.cmp(&clean_b)
            }
        });
        if !subject_id.is_empty() && !resource_id.is_empty() && !deduplicated.is_empty() {
            let sid = subject_id.to_string();
            let rid = resource_id.to_string();
            let to_cache = deduplicated.clone();
            tokio::task::spawn_blocking(move || {
                crate::cache::set_captions_cache_typed(&sid, &rid, &to_cache);
            });
        }

        Ok(deduplicated)
    }

    fn append_unique_captions(
        target: &mut Vec<crate::providers::models::SubtitleOption>,
        seen_urls: &mut std::collections::HashSet<String>,
        opts: Vec<crate::providers::models::SubtitleOption>,
    ) {
        for opt in opts {
            if seen_urls.insert(opt.url.clone()) {
                target.push(opt);
            }
        }
    }
    pub async fn fetch_poster_bytes(&self, url: &str) -> Option<Vec<u8>> {
        const MAX_POSTER_BYTES: usize = 5 * 1024 * 1024;
        let mut response = self
            .http_client
            .get(url)
            .header("User-Agent", crate::net::APP_HTTP_USER_AGENT)
            .send()
            .await
            .ok()?
            .error_for_status()
            .ok()?;
        let content_len = response.content_length();
        if content_len.is_some_and(|len| len > MAX_POSTER_BYTES as u64) {
            log::warn!(
                "poster at {} exceeds size limit ({} bytes), skipping",
                crate::logging::sanitize_url(url),
                content_len.unwrap_or(0)
            );
            return None;
        }
        let mut buf = Vec::with_capacity(
            content_len
                .map(|l| (l as usize).min(MAX_POSTER_BYTES))
                .unwrap_or(64 * 1024),
        );
        while let Ok(Some(chunk)) = response.chunk().await {
            if buf.len().saturating_add(chunk.len()) > MAX_POSTER_BYTES {
                return None;
            }
            buf.extend_from_slice(&chunk);
        }
        if buf.is_empty() { None } else { Some(buf) }
    }

    pub async fn fetch_and_decode_cached_poster(
        &self,
        namespace: &str,
        id: &str,
        url: &str,
    ) -> Option<Arc<image::DynamicImage>> {
        let ns = namespace.to_string();
        let id_owned = id.to_string();
        if let Ok(Some(bytes)) = tokio::task::spawn_blocking(move || {
            crate::cache::get_namespaced_image_cache(&ns, &id_owned)
        })
        .await
            && let Some(img) = decode_poster(bytes).await
        {
            return Some(img);
        }
        let bytes = Arc::<[u8]>::from(self.fetch_poster_bytes(url).await?);
        let ns = namespace.to_string();
        let id_owned = id.to_string();
        let bytes_for_cache = Arc::clone(&bytes);
        tokio::task::spawn_blocking(move || {
            crate::cache::set_namespaced_image_cache(&ns, &id_owned, &bytes_for_cache);
        });
        decode_poster_arc(bytes).await
    }

    pub async fn download_subtitle_file(
        &self,
        url: &str,
        headers: &[(String, String)],
        preferred_filename: Option<&str>,
    ) -> Result<PathBuf, String> {
        let mut request = self.http_client.get(url);
        let sub_host = crate::util::extract_host_authority(url);
        let referer_host = headers
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case("referer"))
            .and_then(|(_, val)| crate::util::extract_host_authority(val));
        let same_host = sub_host.is_some() && sub_host == referer_host;
        for (name, value) in headers {
            if crate::util::should_forward_header(same_host, name) {
                request = request.header(name.as_str(), value.as_str());
            }
        }

        let response = tokio::time::timeout(std::time::Duration::from_secs(8), request.send())
            .await
            .map_err(|_| "timed out".to_string())?
            .map_err(|e| {
                if e.is_timeout() {
                    "timed out".to_string()
                } else {
                    "connection failed".to_string()
                }
            })?;
        if !response.status().is_success() {
            return Err(format!("HTTP {}", response.status().as_u16()));
        }

        let bytes = response
            .bytes()
            .await
            .map_err(|_| "read error".to_string())?;

        let extension = subtitle_extension_from_url(url);
        let base_dir = resolve_subtitle_dir();
        let _ = tokio::fs::create_dir_all(&base_dir).await;

        let url_clean = url.split(['?', '#']).next().unwrap_or(url);
        let url_tag = &crate::cache::md5_hex(url_clean)[..8];
        let file_stem = if let Some(pref) = preferred_filename {
            let base = crate::download::safe_file_stem(pref);
            format!("{base}_{url_tag}")
        } else {
            format!(
                "{}_{}_{url_tag}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_nanos()
            )
        };
        let path = base_dir.join(format!("{file_stem}.{extension}"));
        tokio::fs::write(&path, bytes)
            .await
            .map_err(|e| format!("write error ({})", e.kind()))?;

        Ok(path)
    }
}

pub async fn decode_poster(bytes: Vec<u8>) -> Option<Arc<image::DynamicImage>> {
    tokio::task::spawn_blocking(move || {
        let img = image::load_from_memory(&bytes).ok()?;
        const MAX_DIM: u32 = 512;
        let downscaled = if img.width().max(img.height()) <= MAX_DIM {
            img
        } else {
            img.resize(MAX_DIM, MAX_DIM, image::imageops::FilterType::Triangle)
        };
        Some(Arc::new(downscaled))
    })
    .await
    .ok()?
}

async fn decode_poster_arc(bytes: Arc<[u8]>) -> Option<Arc<image::DynamicImage>> {
    tokio::task::spawn_blocking(move || {
        let img = image::load_from_memory(&bytes).ok()?;
        const MAX_DIM: u32 = 512;
        let downscaled = if img.width().max(img.height()) <= MAX_DIM {
            img
        } else {
            img.resize(MAX_DIM, MAX_DIM, image::imageops::FilterType::Triangle)
        };
        Some(Arc::new(downscaled))
    })
    .await
    .ok()?
}

pub fn metric_value(item: &serde_json::Value, keys: &[&str]) -> Option<f64> {
    let mut containers = vec![item];
    if let Some(metadata) = item.get("metadata") {
        containers.push(metadata);
    }
    if let Some(meta) = item.get("meta") {
        containers.push(meta);
    }

    containers.into_iter().find_map(|container| {
        keys.iter().find_map(|key| {
            let value = container.get(*key)?;
            value
                .as_f64()
                .or_else(|| value.as_i64().map(|number| number as f64))
                .or_else(|| value.as_str().and_then(|text| text.parse::<f64>().ok()))
        })
    })
}

pub fn extract_browse_metrics(item: &serde_json::Value) -> BrowseMetrics {
    BrowseMetrics {
        trending: metric_value(
            item,
            &["__browse_rank", "imdb_trending", "imdbTrending", "trending"],
        ),
        rating: metric_value(
            item,
            &["imdbRatingValue", "imdbRate", "imdb_rating", "imdbRating"],
        ),
        recent_rating: metric_value(
            item,
            &[
                "imdb_rating_30d",
                "imdbRating30Days",
                "imdbRatingLast30Days",
                "imdb_rating_recent",
                "imdbRatingValue",
                "imdbRate",
            ],
        ),
        popularity: metric_value(
            item,
            &[
                "__browse_rank",
                "imdb_popularity",
                "imdbPopularity",
                "popularity",
                "viewers",
            ],
        ),
    }
}

pub fn resolve_subtitle_dir() -> PathBuf {
    if crate::config::is_termux_environment() {
        if let Some(home) = dirs::home_dir() {
            let storage = home.join("storage/downloads/moviebox_subs");
            if home.join("storage/downloads").exists() {
                let _ = std::fs::create_dir_all(&storage);
                return storage;
            }
        }
    }
    crate::config::cache_dir().join("subs")
}

pub fn subtitle_extension_from_url(url: &str) -> &'static str {
    let clean = url.split(['?', '#']).next().unwrap_or(url);
    match clean.rsplit('.').next() {
        Some(ext) if ext.eq_ignore_ascii_case("srt") => "srt",
        Some(ext) if ext.eq_ignore_ascii_case("vtt") => "vtt",
        Some(ext) if ext.eq_ignore_ascii_case("ass") => "ass",
        Some(ext) if ext.eq_ignore_ascii_case("ssa") => "ssa",
        Some(ext) if ext.eq_ignore_ascii_case("sub") => "sub",
        _ => "srt",
    }
}

pub fn ensure_moviebox_subdir(path: &Path) -> PathBuf {
    let is_already_mb = path
        .file_name()
        .map(|name| {
            let s = name.to_string_lossy();
            s.eq_ignore_ascii_case("MovieBox-TUI") || s.eq_ignore_ascii_case("MovieBox")
        })
        .unwrap_or(false);

    if is_already_mb {
        path.to_path_buf()
    } else {
        path.join("MovieBox-TUI")
    }
}

pub fn resolve_download_dir(custom_dir: Option<&Path>) -> PathBuf {
    if let Some(custom) = custom_dir {
        if std::fs::create_dir_all(custom).is_ok() {
            let probe = custom.join(format!(".mb_probe_{}", std::process::id()));
            if std::fs::write(&probe, b"ok").is_ok() {
                let _ = std::fs::remove_file(&probe);
                return ensure_moviebox_subdir(custom);
            }
        }
    }

    let base_dir = dirs::download_dir()
        .or_else(|| dirs::home_dir().map(|h| h.join("Downloads")))
        .unwrap_or_else(|| PathBuf::from("."));

    if crate::config::is_termux_environment() {
        if let Some(home) = dirs::home_dir() {
            let android_storage = home.join("storage/downloads");
            if android_storage.exists() {
                return ensure_moviebox_subdir(&android_storage);
            }
        }
    }

    ensure_moviebox_subdir(&base_dir)
}

pub fn find_matching_resource_item(
    items: &[serde_json::Value],
    season: usize,
    episode: usize,
) -> Option<&serde_json::Value> {
    items.iter().find(|item| {
        let parse_num = |k: &str| -> Option<usize> {
            item.get(k).and_then(|v| {
                v.as_u64()
                    .map(|n| n as usize)
                    .or_else(|| v.as_i64().map(|n| n as usize))
                    .or_else(|| v.as_str().and_then(|s| s.parse().ok()))
            })
        };
        let se = parse_num("se");
        let ep_num = parse_num("ep");
        (season == 0 && episode == 0) || (se == Some(season) && ep_num == Some(episode))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refresh_matches_the_selected_variant_without_reusing_the_signature() {
        let listed: Release = serde_json::from_value(serde_json::json!({
            "provider":"moviebox","filename":"film","quality":"720p",
            "mirrors":[{"label":"DASH","resolver_url":"https://cdn.example/item.mpd?old",
                "headers":[["Cookie","old"]]}]
        }))
        .unwrap();
        let mut fresh = listed.clone();
        fresh.mirrors[0].resolver_url = "https://cdn.example/item.mpd?new".into();
        fresh.mirrors[0].headers[0].1 = "new".into();
        assert!(same_moviebox_variant(&listed, &fresh));
        fresh.quality = Some("480p".into());
        assert!(!same_moviebox_variant(&listed, &fresh));
        fresh.quality.clone_from(&listed.quality);
        fresh.mirrors[0].headers.clear();
        assert!(!same_moviebox_variant(&listed, &fresh));
        let mut with_id = listed.clone();
        with_id.resource_id = Some("1".into());
        fresh = with_id.clone();
        fresh.mirrors[0].resolver_url = "https://cdn.example/item.mp4".into();
        assert!(!same_moviebox_variant(&with_id, &fresh));
    }

    #[tokio::test]
    async fn test_decode_poster_caps_dimensions() {
        let mut buffer = std::io::Cursor::new(Vec::new());
        let img = image::DynamicImage::new_rgb8(800, 600);
        img.write_to(&mut buffer, image::ImageFormat::Png).unwrap();
        let bytes = buffer.into_inner();

        let decoded = decode_poster(bytes).await.unwrap();
        assert!(decoded.width() <= 512);
        assert!(decoded.height() <= 512);
        assert_eq!(decoded.width(), 512);
        assert_eq!(decoded.height(), 384);
    }

    #[test]
    fn test_find_matching_resource_item_integer_and_string_values() {
        let items = vec![
            serde_json::json!({
                "id": "1001",
                "se": 1,
                "ep": 1
            }),
            serde_json::json!({
                "id": "1002",
                "se": "2",
                "ep": "5"
            }),
        ];

        let matched = find_matching_resource_item(&items, 2, 5);
        assert!(matched.is_some());
        assert_eq!(matched.unwrap().get("id").unwrap().as_str(), Some("1002"));
    }

    #[test]
    fn test_find_matching_resource_item_series_does_not_fall_back_to_episode_one() {
        let items = vec![
            serde_json::json!({
                "id": "1001",
                "se": 1,
                "ep": 1
            }),
            serde_json::json!({
                "id": "1002",
                "se": 1,
                "ep": 2
            }),
        ];

        let matched = find_matching_resource_item(&items, 2, 3);
        assert!(matched.is_none());
    }

    #[test]
    fn test_find_matching_resource_item_movie_matches_first() {
        let items = vec![
            serde_json::json!({
                "id": "movie_res_1"
            }),
            serde_json::json!({
                "id": "movie_res_2"
            }),
        ];

        let matched = find_matching_resource_item(&items, 0, 0);
        assert!(matched.is_some());
        assert_eq!(
            matched.unwrap().get("id").unwrap().as_str(),
            Some("movie_res_1")
        );
    }

    #[test]
    fn test_subtitle_extension_from_url_strips_signed_query_and_fragment() {
        assert_eq!(
            subtitle_extension_from_url(
                "https://cacdn.hakunaymatata.com/subtitle/5cc122.vtt?Policy=eyJ&Signature=abc&Key-Pair-Id=KMH"
            ),
            "vtt"
        );
        assert_eq!(
            subtitle_extension_from_url("https://cdn.example.com/subs/track.ASS?token=123#cue1"),
            "ass"
        );
        assert_eq!(
            subtitle_extension_from_url("https://cdn.example.com/subs/track.ssa"),
            "ssa"
        );
        assert_eq!(
            subtitle_extension_from_url("https://cdn.example.com/subs/track.sub?exp=999"),
            "sub"
        );
        assert_eq!(
            subtitle_extension_from_url("https://cdn.example.com/subs/unknown?format=text"),
            "srt"
        );
    }
}
