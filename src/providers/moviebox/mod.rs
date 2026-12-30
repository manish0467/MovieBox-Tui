pub mod adapt;
pub mod client;
pub mod crypto;
mod link_profile;
pub mod session;
mod stream_validation;
pub mod title;

pub use title::clean_moviebox_title;

pub const STREAM_REFERER: &str = "https://sportslive.wine";
use crate::providers::models::{CatalogItem, MediaDetails, ProviderError, ProviderKind};
use crate::providers::{Provider, ProviderCapabilities};

impl From<ScraperError> for ProviderError {
    fn from(err: ScraperError) -> Self {
        match err {
            ScraperError::Reqwest(e) => ProviderError::Network(e.to_string()),
            ScraperError::ApiStatus(429) => ProviderError::RateLimited(None),
            ScraperError::ApiStatus(404) => ProviderError::NotFound,
            ScraperError::ApiStatus(s) => ProviderError::Unavailable(format!("HTTP status {s}")),
            ScraperError::HostsExhausted => {
                ProviderError::Unavailable("All hosts exhausted".to_string())
            }
            ScraperError::Json(e) => ProviderError::Parsing(e.to_string()),
            ScraperError::MissingToken => ProviderError::Unavailable("Missing token".to_string()),
        }
    }
}

impl Provider for client::MovieBoxClient {
    fn id(&self) -> ProviderKind {
        ProviderKind::MovieBox
    }

    fn capabilities(&self) -> ProviderCapabilities {
        ProviderCapabilities {
            supports_search: true,
            supports_pagination: true,
            supports_series: true,
            supports_subtitles: true,
            supports_homepage: true,
        }
    }

    async fn search(&self, query: &str, page: usize) -> Result<Vec<CatalogItem>, ProviderError> {
        let json = self
            .search(query, page)
            .await
            .map_err(ProviderError::from)?;
        Ok(adapt::moviebox_search_json_to_catalog(&json))
    }

    async fn details(&self, id: &str) -> Result<MediaDetails, ProviderError> {
        let json = self.get_details(id).await.map_err(ProviderError::from)?;
        adapt::moviebox_details_json_to_media_details(&json)
    }
}

impl crate::providers::ReleaseProvider for client::MovieBoxClient {
    async fn episode_streams(
        &self,
        id: &str,
        season: usize,
        episode: usize,
    ) -> Result<Vec<crate::providers::models::Release>, ProviderError> {
        let resource_path = episode_resource_path(id, season, episode);
        let (details_res, mut play_info_res, resources_res) = tokio::join!(
            self.get_details(id),
            self.get_play_info(id, season, episode),
            self.get(&resource_path)
        );

        let mut evidence = stream_validation::Evidence::default();
        let mut releases = Vec::new();
        let mut seen_urls = std::collections::HashMap::new();
        let mut placeholders = 0usize;
        let mut play_info_error = None;

        if let Ok(resources) = &resources_res {
            evidence.listing(resources, season, episode);
        }
        let details = details_res.as_ref().ok();
        if let Some(details) = details {
            evidence.details(details, season, episode);
        }

        // Jio and other ISPs can be handed a 15-minute preview even when the
        // catalog lists the full runtime. Try other link profiles for play-info
        // before giving up on the mobile API.
        if play_info_res
            .as_ref()
            .is_ok_and(|json| play_info_is_preview(json, evidence.expected_duration()))
        {
            for profile in self.link_profile_order().into_iter().skip(1) {
                match self
                    .get_play_info_with_profile(id, season, episode, profile)
                    .await
                {
                    Ok(candidate)
                        if !play_info_is_preview(&candidate, evidence.expected_duration()) =>
                    {
                        self.record_link_profile(profile);
                        play_info_res = Ok(candidate);
                        break;
                    }
                    Ok(_) => self.record_link_refusal(profile),
                    Err(error) => {
                        log::debug!("moviebox play-info profile {profile:?} failed: {error}");
                        self.record_link_refusal(profile);
                    }
                }
            }
        }

        match play_info_res {
            Ok(json) => {
                evidence.streams(&json);
                placeholders += placeholder_stream_count(&json);
                for rel in adapt::moviebox_play_info_json_to_releases(
                    &json,
                    season,
                    episode,
                    self.user_agent(),
                ) {
                    add_source(&mut releases, &mut seen_urls, rel);
                }
            }
            Err(error) => {
                log::warn!("moviebox play-info failed: {error}");
                play_info_error = Some(error);
            }
        }

        let files = details
            .map(|details| {
                adapt::moviebox_detector_json_to_releases(
                    details,
                    season,
                    episode,
                    self.user_agent(),
                )
            })
            .unwrap_or_default();
        for rel in files {
            add_source(&mut releases, &mut seen_urls, rel);
        }
        let items = match resources_res {
            Ok(payload) => payload
                .get("list")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default(),
            Err(error) if !releases.iter().any(|r| evidence.usable(r)) => {
                log::warn!("moviebox resource listing failed: {error}");
                let page = episode.saturating_sub(1) / 20 + 1;
                self.fetch_resource_page(id, season, episode, 0, page)
                    .await
                    .map_err(ProviderError::from)?
                    .0
            }
            Err(error) => {
                log::warn!("moviebox resource listing failed: {error}");
                Vec::new()
            }
        };
        for item in items {
            let mut rel = adapt::moviebox_resource_item_to_release(&item);
            if (season != 0 || episode != 0)
                && (rel.season != Some(season) || rel.episode != Some(episode))
            {
                continue;
            }
            evidence.resource(&item);
            if rel.mirrors.is_empty() {
                // Both playback and resource APIs can return an upgrade clip.
                // Ask the resource failover API for the original file instead.
                let origin = item
                    .get("resourceLink")
                    .or_else(|| item.get("url"))
                    .and_then(Value::as_str)
                    .filter(|url| adapt::is_deprecation_notice_url(url));
                let (Some(resource_id), Some(origin)) = (rel.resource_id.as_deref(), origin) else {
                    continue;
                };
                placeholders += 1;
                let payload = match self.get_resource_position(id, resource_id, origin).await {
                    Ok(payload) => payload,
                    Err(error) => {
                        log::warn!("moviebox direct file recovery failed: {error}");
                        continue;
                    }
                };
                let Some(recovered) = adapt::moviebox_resource_position_json_to_release(
                    &payload,
                    &rel,
                    self.user_agent(),
                ) else {
                    continue;
                };
                evidence.listing(&payload, season, episode);
                rel = recovered;
            }
            add_source(&mut releases, &mut seen_urls, rel);
        }

        // When mobile play-info returns a `/preview/` clip, a 15-minute cap or
        // a placeholder notice, ask both alternate MovieBox backends: the TV
        // BFF (v1 and v2 play-info) and the website player. v1 signs the true
        // 1080p file on the reachable CDN when v2 repeats a 480p link, and the
        // website player serves full-length 1080p/4K when its host is not
        // throttled.
        // Probe the mobile candidates first so fake heights claimed by a
        // DASH `resolutions` string do not mask higher-quality backends.
        evidence.inspect(&releases).await;
        let best_mobile_height = releases
            .iter()
            .filter(|release| evidence.usable(release) && evidence.supports_quality(release))
            .map(|release| release.resolution_u64())
            .max()
            .unwrap_or_default();
        let needs_better_source = best_mobile_height < evidence.advertised_height();
        if best_mobile_height == 0 || needs_better_source {
            let slug = details
                .and_then(adapt::moviebox_detail_slug)
                .or_else(|| adapt::moviebox_subject_slug(id));
            let (tv_res, tv_v1_res, h5_res) = tokio::join!(
                self.get_tv_play_info(id, season, episode),
                self.get_tv_play_info_v1(id, season, episode),
                async {
                    match slug {
                        Some(slug) => self.get_h5_play(id, season, episode, &slug).await,
                        None => Err(ScraperError::MissingToken),
                    }
                }
            );
            for (label, result) in [
                ("moviebox TV play-info v2", tv_res),
                ("moviebox TV play-info v1", tv_v1_res),
            ] {
                match result {
                    Ok(payload) => {
                        evidence.tv_resources(&payload);
                        for rel in adapt::moviebox_tv_play_info_to_releases(
                            &payload,
                            season,
                            episode,
                            self.user_agent(),
                        ) {
                            add_source(&mut releases, &mut seen_urls, rel);
                        }
                    }
                    Err(error) => log::warn!("{label} failed: {error}"),
                }
            }
            match h5_res {
                Ok(payload) => {
                    evidence.streams(&payload);
                    for rel in adapt::moviebox_h5_play_to_releases(
                        &payload,
                        season,
                        episode,
                        self.user_agent(),
                    ) {
                        add_source(&mut releases, &mut seen_urls, rel);
                    }
                }
                Err(error) => log::warn!("moviebox website player failed: {error}"),
            }
        }

        // Present the same viewer address that unlocked the API on
        // CloudFront-fronted media hosts too.
        if let Some(viewer) = self.preferred_viewer_address() {
            for release in &mut releases {
                for mirror in &mut release.mirrors {
                    if !mirror
                        .headers
                        .iter()
                        .any(|(name, _)| name.eq_ignore_ascii_case("cloudfront-viewer-address"))
                    {
                        mirror
                            .headers
                            .push(("CloudFront-Viewer-Address".to_string(), viewer.clone()));
                    }
                }
            }
        }

        evidence.inspect(&releases).await;
        let listed = releases.len();
        releases.retain(|release| evidence.usable(release) && evidence.supports_quality(release));
        if listed > 0 && releases.is_empty() {
            return Err(ProviderError::Unavailable(
                "MovieBox only returned previews or shortened streams. Try another source.".into(),
            ));
        }

        if releases.is_empty() {
            log::warn!(
                "moviebox returned no playable files for {id} s{season}e{episode} ({placeholders} placeholder clips)"
            );
            return Err(empty_streams_error(placeholders, play_info_error));
        }

        releases.sort_by(|left, right| {
            evidence
                .reachable(right)
                .cmp(&evidence.reachable(left))
                .then_with(|| evidence.measured(right).cmp(&evidence.measured(left)))
                .then_with(|| right.resolution_u64().cmp(&left.resolution_u64()))
                .then_with(|| authenticated(right).cmp(&authenticated(left)))
                .then_with(|| right.size_bytes.cmp(&left.size_bytes))
        });

        Ok(releases)
    }
}

use client::{MovieBoxClient, ScraperError};
use serde_json::{Value, json};

fn authenticated(rel: &crate::providers::models::Release) -> bool {
    rel.mirrors.iter().any(|m| {
        m.headers
            .iter()
            .any(|(key, value)| key.eq_ignore_ascii_case("cookie") && !value.is_empty())
    })
}

#[derive(Hash, Eq, PartialEq)]
struct Variant {
    path: String,
    quality: Option<String>,
    codec: Option<String>,
    language: Option<String>,
    resource: Option<String>,
}

fn add_source(
    releases: &mut Vec<crate::providers::models::Release>,
    seen: &mut std::collections::HashMap<Variant, usize>,
    rel: crate::providers::models::Release,
) {
    let Some(url) = rel.direct_url() else { return };
    let path = url.split('?').next().unwrap_or(url);
    if path.is_empty() {
        return;
    }
    // A single MPD can advertise several selectable heights and codecs. Only
    // replace another copy of this variant when the new one carries cookies.
    let key = Variant {
        path: path.to_owned(),
        quality: rel.quality.clone(),
        codec: rel.codec.clone(),
        language: rel.language.clone(),
        resource: rel.resource_id.clone(),
    };
    if let Some(&index) = seen.get(&key) {
        if authenticated(&rel) && !authenticated(&releases[index]) {
            releases[index] = rel;
        }
    } else {
        seen.insert(key, releases.len());
        releases.push(rel);
    }
}

pub const PLACEHOLDER_ONLY_MESSAGE: &str =
    "MovieBox is serving a placeholder clip instead of this title";

/// True when play-info serves only a `/preview/` manifest or a clip well
/// shorter than the catalog runtime (e.g. 900s of a 2860s episode).
fn play_info_is_preview(payload: &Value, expected_seconds: u64) -> bool {
    let data = payload.get("data").unwrap_or(payload);
    let Some(streams) = data["streams"].as_array() else {
        return false;
    };
    let mut longest = 0u64;
    for stream in streams {
        if adapt::is_preview_url(stream["url"].as_str().unwrap_or("")) {
            return true;
        }
        longest = longest.max(
            stream["duration"]
                .as_u64()
                .or_else(|| stream["duration"].as_str().and_then(|s| s.parse().ok()))
                .unwrap_or(0),
        );
    }
    expected_seconds > 0
        && longest > 0
        && u128::from(longest) * 4 < u128::from(expected_seconds) * 3
}

fn placeholder_stream_count(payload: &Value) -> usize {
    payload
        .get("data")
        .unwrap_or(payload)
        .get("streams")
        .and_then(Value::as_array)
        .map_or(0, |streams| {
            streams
                .iter()
                .filter_map(|stream| stream.get("url").and_then(Value::as_str))
                .filter(|url| adapt::is_deprecation_notice_url(url))
                .count()
        })
}

fn empty_streams_error(
    placeholders: usize,
    play_info_error: Option<ScraperError>,
) -> ProviderError {
    if placeholders > 0 {
        ProviderError::Unavailable(PLACEHOLDER_ONLY_MESSAGE.to_string())
    } else if let Some(error) = play_info_error {
        ProviderError::from(error)
    } else {
        ProviderError::Unavailable(
            "MovieBox returned no playable source for this title upstream. \
             Try the 4KHDHub or Dramachi provider."
                .to_string(),
        )
    }
}

impl MovieBoxClient {
    pub async fn get_resource_position(
        &self,
        subject_id: &str,
        resource_id: &str,
        failed_url: &str,
    ) -> Result<Value, ScraperError> {
        self.get(&resource_position_path(subject_id, resource_id, failed_url))
            .await
    }

    pub async fn get_play_info(
        &self,
        subject_id: &str,
        season: usize,
        episode: usize,
    ) -> Result<Value, ScraperError> {
        let path = if season == 0 && episode == 0 {
            format!(
                "/wefeed-mobile-bff/subject-api/play-info/v2?subjectId={}",
                subject_id
            )
        } else {
            format!(
                "/wefeed-mobile-bff/subject-api/play-info/v2?subjectId={}&se={}&ep={}",
                subject_id, season, episode
            )
        };
        self.get(&path).await
    }
    pub async fn search(&self, query: &str, page: usize) -> Result<Value, ScraperError> {
        let payload = json!({
            "keyword": query,
            "page": page,
            "perPage": 15,
            "subjectType": 0
        });
        self.post("/wefeed-mobile-bff/subject-api/search/v2", &payload)
            .await
    }

    pub async fn suggest(&self, query: &str) -> Result<Value, ScraperError> {
        self.search(query, 1).await
    }

    pub async fn get_details(&self, subject_id: &str) -> Result<Value, ScraperError> {
        let path = format!(
            "/wefeed-mobile-bff/subject-api/get?subjectId={}",
            subject_id
        );
        let mut details = self.get(&path).await?;

        let stype = details
            .get("subjectType")
            .and_then(|s| s.as_i64())
            .or_else(|| details.get("stype").and_then(|s| s.as_i64()))
            .unwrap_or(1);

        if stype == 2 {
            let season_path = format!(
                "/wefeed-mobile-bff/subject-api/season-info?subjectId={}",
                subject_id
            );
            if let Ok(season_info) = self.get(&season_path).await {
                if let Value::Object(ref mut map) = details {
                    map.insert("seasons".to_string(), season_info);
                }
            }
        }

        Ok(details)
    }

    pub async fn get_homepage(&self, tab_id: &str, page: usize) -> Result<Value, ScraperError> {
        let path = format!(
            "/wefeed-mobile-bff/tab-operating?page={}&tabId={}&version=",
            page, tab_id
        );
        self.get(&path).await
    }

    pub async fn get_resources(
        &self,
        subject_id: &str,
        season: usize,
        episode: usize,
        page: usize,
        resolution: Option<&str>,
        per_page: usize,
    ) -> Result<Value, ScraperError> {
        let res_param = if let Some(r) = resolution {
            if r.is_empty() {
                String::new()
            } else {
                format!("&resolution={}", r)
            }
        } else {
            String::new()
        };

        let path = if season == 0 && episode == 0 {
            format!(
                "/wefeed-mobile-bff/subject-api/resource?subjectId={}&page={}&perPage={}{}",
                subject_id, page, per_page, res_param
            )
        } else {
            format!(
                "/wefeed-mobile-bff/subject-api/resource?subjectId={}&se={}&ep={}&page={}&perPage={}{}",
                subject_id, season, episode, page, per_page, res_param
            )
        };
        self.get(&path).await
    }

    pub async fn fetch_resource_page(
        &self,
        subject_id: &str,
        season: usize,
        episode: usize,
        resolution: u32,
        page: usize,
    ) -> Result<(Vec<Value>, Value), ScraperError> {
        let path = resource_page_path(subject_id, season, episode, resolution, page);

        let res = self.get(&path).await?;

        let items = res
            .get("list")
            .and_then(|l| l.as_array())
            .cloned()
            .unwrap_or_default();

        let pager = res.get("pager").cloned().unwrap_or_else(|| json!({}));

        Ok((items, pager))
    }

    pub async fn fetch_collection_resolutions(
        &self,
        subject_id: &str,
    ) -> Result<Vec<u32>, ScraperError> {
        let path = format!(
            "/wefeed-mobile-bff/subject-api/resource?subjectId={}&page=1&perPage=20",
            subject_id
        );
        let res = self.get(&path).await?;

        let mut resolutions = Vec::new();
        if let Some(cols) = res.get("collectionResolutions").and_then(|c| c.as_array()) {
            for col in cols {
                if let Some(r) = col.get("resolution").and_then(|v| v.as_u64()) {
                    if r > 0 {
                        resolutions.push(r as u32);
                    }
                }
            }
        }

        if resolutions.is_empty() {
            if let Some(list) = res.get("list").and_then(|l| l.as_array()) {
                for item in list {
                    if let Some(r) = item.get("resolution").and_then(|v| v.as_u64()) {
                        let res_u32 = r as u32;
                        if res_u32 > 0 && !resolutions.contains(&res_u32) {
                            resolutions.push(res_u32);
                        }
                    }
                }
            }
        }

        resolutions.sort_by(|a, b| b.cmp(a));

        if resolutions.is_empty() {
            resolutions = vec![1080, 720, 480, 360];
        }
        Ok(resolutions)
    }

    pub async fn get_ext_captions(
        &self,
        subject_id: &str,
        resource_id: &str,
    ) -> Result<Value, ScraperError> {
        let path = format!(
            "/wefeed-mobile-bff/subject-api/get-ext-captions?subjectId={}&resourceId={}",
            subject_id, resource_id
        );
        self.get(&path).await
    }
}

fn resource_position_path(subject_id: &str, resource_id: &str, failed_url: &str) -> String {
    let query = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("subjectId", subject_id)
        .append_pair("resourceId", resource_id)
        .append_pair("failUrl", failed_url)
        .append_pair("failCode", "404")
        .append_pair("resourceNum", "0")
        .append_pair("isVip", "true")
        .finish();
    format!("/wefeed-mobile-bff/subject-api/resource-position/v2?{query}")
}

fn episode_resource_path(subject_id: &str, season: usize, episode: usize) -> String {
    // The legacy resource listing ignores se/ep and paginates the entire series.
    format!(
        "/wefeed-mobile-bff/subject-api/resource/v2?subjectId={subject_id}&page=1&perPage=20&all=0&startPosition=1&endPosition=1&pagerMode=2&resolution=0&se={season}&epFrom={episode}&epTo={episode}&isVip=true"
    )
}

pub fn resource_page_path(
    subject_id: &str,
    season: usize,
    episode: usize,
    resolution: u32,
    page: usize,
) -> String {
    let res_param = if resolution == 0 {
        String::new()
    } else {
        format!("&resolution={}", resolution)
    };

    if season == 0 && episode == 0 {
        format!(
            "/wefeed-mobile-bff/subject-api/resource?subjectId={}&page={}&perPage=20{}",
            subject_id, page, res_param
        )
    } else {
        format!(
            "/wefeed-mobile-bff/subject-api/resource?subjectId={}&se={}&ep={}&page={}&perPage=20{}",
            subject_id, season, episode, page, res_param
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn duplicate_sources_keep_the_authenticated_mirror_in_either_order() {
        let file: crate::providers::models::Release = serde_json::from_value(json!({
            "provider": "moviebox", "filename": "film",
            "mirrors": [{"label":"1080p","resolver_url":"https://cdn.example/film?old","direct_file":true}]
        })).unwrap();
        let mut signed = file.clone();
        signed.mirrors[0].resolver_url = "https://cdn.example/film?new".into();
        signed.mirrors[0]
            .headers
            .push(("Cookie".into(), "session=test".into()));
        for pair in [[file.clone(), signed.clone()], [signed.clone(), file]] {
            let mut seen = std::collections::HashMap::new();
            let mut list = Vec::new();
            for rel in pair {
                add_source(&mut list, &mut seen, rel);
            }
            assert_eq!(list, vec![signed.clone()]);
        }
    }

    #[test]
    fn one_manifest_keeps_all_variants_but_not_duplicate_signatures() {
        let mut seen = std::collections::HashMap::new();
        let mut list = vec![];
        for (quality, codec, language) in [
            ("720p", "h264", "en"),
            ("1080p", "h264", "en"),
            ("720p", "h265", "en"),
            ("720p", "h264", "es"),
        ] {
            for sig in ["first", "second"] {
                let release = serde_json::from_value(json!({
                    "provider":"moviebox", "filename":"film", "resource_id":"42",
                    "quality": quality, "codec": codec, "language": language,
                    "mirrors":[{"label":"DASH","resolver_url":format!("https://cdn.example/index.mpd?sig={sig}")}]
                })).unwrap();
                add_source(&mut list, &mut seen, release);
            }
        }
        assert_eq!(list.len(), 4);
    }

    #[test]
    fn test_episode_resource_path_targets_exact_episode() {
        for (season, episode) in [(0, 0), (5, 1), (2, 25)] {
            let path = episode_resource_path("123", season, episode);
            let url = url::Url::parse(&format!("https://example.com{path}")).unwrap();
            let params: std::collections::HashMap<_, _> = url.query_pairs().collect();
            assert_eq!(url.path(), "/wefeed-mobile-bff/subject-api/resource/v2");
            assert_eq!(params["subjectId"], "123");
            assert_eq!(params["se"], season.to_string());
            assert_eq!(params["epFrom"], episode.to_string());
            assert_eq!(params["epTo"], episode.to_string());
            assert_eq!(params["page"], "1");
        }
    }

    #[test]
    fn test_resource_position_path_encodes_failed_url() {
        let origin = "https://cdn.example.com/notice.mp4?sign=a+b&t=123";
        let path = resource_position_path("123", "456", origin);
        let url = url::Url::parse(&format!("https://example.com{path}")).unwrap();
        let params: std::collections::HashMap<_, _> = url.query_pairs().collect();
        assert_eq!(
            url.path(),
            "/wefeed-mobile-bff/subject-api/resource-position/v2"
        );
        assert_eq!(params["subjectId"], "123");
        assert_eq!(params["resourceId"], "456");
        assert_eq!(params["failUrl"], origin);
        assert_eq!(params["failCode"], "404");
        assert_eq!(params["resourceNum"], "0");
        assert_eq!(params["isVip"], "true");
        assert_eq!(params.len(), 6);
    }

    #[test]
    fn test_resource_page_path_movie() {
        let path = resource_page_path("12345", 0, 0, 0, 1);
        assert_eq!(
            path,
            "/wefeed-mobile-bff/subject-api/resource?subjectId=12345&page=1&perPage=20"
        );
    }

    #[test]
    fn test_resource_page_path_series_with_se_and_ep() {
        let path = resource_page_path("67890", 2, 5, 0, 1);
        assert_eq!(
            path,
            "/wefeed-mobile-bff/subject-api/resource?subjectId=67890&se=2&ep=5&page=1&perPage=20"
        );
    }

    #[test]
    fn test_resource_page_path_with_resolution() {
        let path = resource_page_path("67890", 1, 10, 1080, 2);
        assert_eq!(
            path,
            "/wefeed-mobile-bff/subject-api/resource?subjectId=67890&se=1&ep=10&page=2&perPage=20&resolution=1080"
        );
    }

    #[test]
    fn test_play_info_preview_detection() {
        let preview = json!({"data":{"streams":[{"url":"https://cdn.test/preview/x/index.mpd","duration":900}]}});
        assert!(play_info_is_preview(&preview, 2860));
        assert!(play_info_is_preview(&preview, 0));
        let short =
            json!({"data":{"streams":[{"url":"https://cdn.test/x/index.mpd","duration":900}]}});
        assert!(play_info_is_preview(&short, 2860));
        assert!(!play_info_is_preview(&short, 0));
        assert!(!play_info_is_preview(
            &json!({"data":{"streams":[{"url":"https://cdn.test/x/index.mpd","duration":2860}]}}),
            2860
        ));
    }
}
