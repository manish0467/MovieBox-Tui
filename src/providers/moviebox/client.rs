use crate::providers::moviebox::crypto::{
    DEFAULT_VIEWER_ADDRESS, build_signed_headers_for_profile, build_signed_headers_with_viewer,
};
use crate::providers::moviebox::link_profile::{LinkProfile, ProfileState};
use crate::providers::moviebox::session::{
    MovieBoxSession, clear_persisted_session, load_persisted_session, save_session,
};
use reqwest::Response;
use serde_json::Value;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, RwLock};

const HOST_POOL: &[&str] = &[
    "https://api6.aoneroom.com",
    "https://api5.aoneroom.com",
    "https://api4.aoneroom.com",
    "https://api4sg.aoneroom.com",
    "https://api3.aoneroom.com",
    "https://api6sg.aoneroom.com",
    "https://api.inmoviebox.com",
];

const RETRY_STATUS_CODES: &[u16] = &[406, 407, 429, 500, 502, 503, 504];

/// The H5 web frontend exposes the series play endpoint without the signed
/// mobile API handshake. It is the fallback for series, whose subject details
/// detector only carries an empty `resolutionList`, and for full-length files
/// when the mobile API withholds links or serves previews.
const H5_HOST: &str = "https://h5.aoneroom.com";
const H5_MOVIES_PATH: &str = "/movies/";
const H5_PLAY_PATH: &str = "/wefeed-h5-bff/web/subject/play";
const H5_BROWSER_VERSION: &str = "159";
const H5_BROWSER_UA: &str = "Mozilla/5.0 (Linux; Android 10; K) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/159.0.0.0 Mobile Safari/537.36";
const H5_PUBLISHED_HEADERS_URL: &str = "https://raw.githubusercontent.com/hxreborn/morphe-patches/moviebox-headers/moviebox-headers.json";
const H5_HEADERS_TTL: std::time::Duration = std::time::Duration::from_secs(10 * 60);
const H5_PLAYER_HEADERS: &[(&str, &str)] = &[
    ("x-fetc-url", "h5sec\u{a0}"),
    ("x-fetch-thief", "everyday\u{a0}"),
    ("x-fetch-thief1", "everyday1\u{a0}"),
    ("x-play-query", "seep=all"),
];

/// The TV backend issues full-length direct MP4s even when the mobile backend
/// withholds them or serves a 15-minute preview. Its visitor session uses the
/// same HMAC signing key as the mobile API.
const TV_HOST: &str = "https://tv.aoneroom.com";
const TV_VISITOR_LOGIN_PATH: &str = "/wefeed-tv-bff/user/visitor-login";
const TV_PLAY_INFO_PATH: &str = "/wefeed-tv-bff/subject/play-info/v2";
/// The original TV play-info endpoint (`/wefeed-tv-bff/subject/play-info`) signs
/// the true 1080p file on the reachable CDN when v2 reuses the 480p link for
/// its 1080p resource row.
const TV_PLAY_INFO_V1_PATH: &str = "/wefeed-tv-bff/subject/play-info";
const TV_PACKAGE: &str = "com.community.mbox.tv";
const TV_VERSION_CODE: u32 = 50040023;

#[derive(thiserror::Error, Debug)]
pub enum ScraperError {
    #[error("Reqwest error: {0}")]
    Reqwest(#[from] reqwest::Error),
    #[error("API error status: {0}")]
    ApiStatus(u16),
    #[error("All hosts exhausted")]
    HostsExhausted,
    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("Missing expected token")]
    MissingToken,
}

#[derive(Clone)]
pub struct MovieBoxClient {
    client: reqwest::Client,
    session: Arc<RwLock<Option<MovieBoxSession>>>,
    init_lock: Arc<tokio::sync::Mutex<()>>,
    tv_token: Arc<RwLock<Option<String>>>,
    tv_init_lock: Arc<tokio::sync::Mutex<()>>,
    profiles: Arc<RwLock<ProfileState>>,
    identity: Arc<RwLock<(String, String)>>,
    site_headers: Arc<RwLock<Option<(std::time::Instant, Vec<(String, String)>)>>>,
    active_base_idx: Arc<AtomicUsize>,
    user_agent: String,
    tv_client_info: String,
}

impl Default for MovieBoxClient {
    fn default() -> Self {
        Self::new()
    }
}

pub(super) fn h5_page(slug: &str) -> String {
    format!("{H5_HOST}{H5_MOVIES_PATH}{slug}")
}

fn tv_client_info() -> String {
    use rand::RngExt;
    let mut rng = rand::rng();
    let mut hex = |n: usize| {
        (0..n)
            .map(|_| format!("{:x}", rng.random_range(0..16)))
            .collect::<String>()
    };
    format!(
        r#"{{"device_id":"{}","os_version":"13","gaid":"{}-{}-{}-{}-{}","package_name":"{TV_PACKAGE}","version_code":{TV_VERSION_CODE}}}"#,
        hex(32),
        hex(8),
        hex(4),
        hex(4),
        hex(4),
        hex(12)
    )
}

fn default_site_headers() -> Vec<(String, String)> {
    H5_PLAYER_HEADERS
        .iter()
        .map(|(name, value)| ((*name).to_string(), (*value).to_string()))
        .collect()
}

/// Parses `x-*` headers from the published website-header config, ignoring
/// anything outside the strict name/value shape.
fn parse_site_headers(map: &serde_json::Map<String, Value>) -> Vec<(String, String)> {
    let mut headers = Vec::new();
    for (name, value) in map {
        let Some(value) = value.as_str() else {
            continue;
        };
        let valid_name = name.len() <= 41
            && name.starts_with("x-")
            && name[2..]
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
        let valid_value = value.chars().count() <= 200
            && value
                .chars()
                .all(|c| (c >= '\x20' && c <= '\x7e') || c == '\u{a0}');
        if valid_name && valid_value {
            headers.push((name.clone(), value.to_string()));
        }
        if headers.len() >= 10 {
            break;
        }
    }
    if headers.is_empty() {
        default_site_headers()
    } else {
        headers
    }
}

fn site_play_query(headers: &[(String, String)]) -> String {
    headers
        .iter()
        .find(|(name, _)| name == "x-play-query")
        .and_then(|(_, value)| {
            (value.len() <= 200
                && value
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"_.%=&-".contains(&b)))
            .then(|| format!("&{value}"))
        })
        .unwrap_or_default()
}

fn h5_answer_refused(json: &Value) -> bool {
    let reason = json.get("reason").and_then(Value::as_str).unwrap_or("");
    if reason == "UPGRADE_NOTICE" {
        return true;
    }
    let data = json.get("data").unwrap_or(json);
    if crate::providers::moviebox::adapt::is_upgrade_notice_payload(json) {
        return true;
    }
    data["streams"].as_array().is_some_and(|streams| {
        streams.iter().any(|stream| {
            stream["vipLocked"].as_bool().unwrap_or(false)
                && stream["url"].as_str().unwrap_or("").is_empty()
        })
    })
}

fn random_visitor_id() -> String {
    use rand::RngExt;
    let mut rng = rand::rng();
    let mut hex = |n: usize| {
        (0..n)
            .map(|_| format!("{:x}", rng.random_range(0..16)))
            .collect::<String>()
    };
    format!("{}-{}-{}-{}-{}", hex(8), hex(4), hex(4), hex(4), hex(12))
}

impl MovieBoxClient {
    pub fn new() -> Self {
        let client = crate::net::http_client_builder()
            .timeout(std::time::Duration::from_secs(12))
            .connect_timeout(std::time::Duration::from_secs(3))
            .tcp_keepalive(std::time::Duration::from_secs(30))
            .pool_idle_timeout(std::time::Duration::from_secs(90))
            .pool_max_idle_per_host(4)
            .build()
            .unwrap_or_else(|error| {
                // The builder only fails when the TLS backend cannot be
                // initialised; a default client still lets the session surface
                // the real network error instead of aborting the process.
                log::error!("moviebox http client builder failed: {error}");
                reqwest::Client::default()
            });

        let (user_agent, client_info) =
            crate::providers::moviebox::crypto::generate_client_info_and_ua();
        let tv_client_info = tv_client_info();

        Self {
            client,
            session: Arc::new(RwLock::new(None)),
            init_lock: Arc::new(tokio::sync::Mutex::new(())),
            tv_token: Arc::new(RwLock::new(None)),
            tv_init_lock: Arc::new(tokio::sync::Mutex::new(())),
            profiles: Arc::new(RwLock::new(ProfileState::default())),
            identity: Arc::new(RwLock::new((user_agent.clone(), client_info.clone()))),
            site_headers: Arc::new(RwLock::new(None)),
            active_base_idx: Arc::new(AtomicUsize::new(0)),
            user_agent,
            tv_client_info,
        }
    }

    pub fn http_client(&self) -> &reqwest::Client {
        &self.client
    }

    pub fn user_agent(&self) -> &str {
        &self.user_agent
    }

    pub async fn init(&self) -> Result<(), ScraperError> {
        self.ensure_session().await.map(|_| ())
    }

    pub async fn ensure_session(&self) -> Result<String, ScraperError> {
        if let Some(session) = self
            .session
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
        {
            if session.is_valid() {
                return Ok(session.token.clone());
            }
        }

        let _guard = self.init_lock.lock().await;

        if let Some(session) = self
            .session
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
        {
            if session.is_valid() {
                return Ok(session.token.clone());
            }
        }

        {
            let mut current = self.session.write().unwrap_or_else(|e| e.into_inner());
            if let Some(persisted) = load_persisted_session().filter(MovieBoxSession::is_valid) {
                let token = persisted.token.clone();
                *current = Some(persisted);
                return Ok(token);
            }
        }
        let session = self.fetch_fresh_session().await?;
        let token = session.token.clone();

        let mut write_guard = self.session.write().unwrap_or_else(|e| e.into_inner());
        *write_guard = Some(session.clone());
        save_session(&session);

        Ok(token)
    }

    async fn fetch_fresh_session(&self) -> Result<MovieBoxSession, ScraperError> {
        let path = "/wefeed-mobile-bff/user-api/visitor-login";
        let body_str = "{}";
        let val = self
            .request_profiles("POST", path, Some(body_str), None)
            .await?;

        let token = val
            .get("token")
            .and_then(|t| t.as_str())
            .filter(|t| !t.trim().is_empty())
            .ok_or(ScraperError::MissingToken)?;

        let explicit_uid = val.get("uid").or_else(|| val.get("userId")).and_then(|v| {
            v.as_str()
                .map(|s| s.to_string())
                .or_else(|| v.as_i64().map(|n| n.to_string()))
        });

        Ok(MovieBoxSession::from_token_and_payload(
            token.to_string(),
            explicit_uid,
        ))
    }

    pub fn invalidate_session(&self) {
        let mut write_guard = self.session.write().unwrap_or_else(|e| e.into_inner());
        *write_guard = None;
        clear_persisted_session();
    }

    fn invalidate_if_matches(&self, token: &str) {
        let mut session = self.session.write().unwrap_or_else(|e| e.into_inner());
        if session.as_ref().is_some_and(|s| s.token == token) {
            *session = None;
            clear_persisted_session();
        }
    }

    fn absorb_x_user(&self, headers: &reqwest::header::HeaderMap, sent: Option<&str>) {
        let Some(x_user_val) = headers.get("x-user") else {
            return;
        };
        let Ok(x_user_str) = x_user_val.to_str() else {
            return;
        };
        let Ok(json): Result<Value, _> = serde_json::from_str(x_user_str) else {
            return;
        };
        let Some(token) = json.get("token").and_then(|t| t.as_str()) else {
            return;
        };
        if !token.is_empty() {
            let uid = json
                .get("uid")
                .or_else(|| json.get("userId"))
                .and_then(|v| {
                    v.as_str()
                        .map(|s| s.to_string())
                        .or_else(|| v.as_i64().map(|n| n.to_string()))
                });
            let session = MovieBoxSession::from_token_and_payload(token.to_string(), uid);
            let mut write_guard = self.session.write().unwrap_or_else(|e| e.into_inner());
            if write_guard.as_ref().map(|s| s.token.as_str()) != sent {
                return;
            }
            *write_guard = Some(session.clone());
            save_session(&session);
        }
    }

    pub async fn get(&self, path_and_query: &str) -> Result<Value, ScraperError> {
        self.request("GET", path_and_query, None).await
    }

    pub async fn post(&self, path_and_query: &str, body: &Value) -> Result<Value, ScraperError> {
        let body_str = serde_json::to_string(body)?;
        self.request("POST", path_and_query, Some(&body_str)).await
    }

    /// Resolves a title through the H5 web player endpoint.
    ///
    /// The H5 page identifier can be a listed title slug or the public
    /// short code computed from the subject ID when no URL is listed.
    /// Player-like headers and `streamSignType=1` unlock full-length
    /// 1080p/4K files; a refused answer is retried with only the site's
    /// required headers.
    pub async fn get_h5_play(
        &self,
        subject_id: &str,
        season: usize,
        episode: usize,
        detail_slug: &str,
    ) -> Result<Value, ScraperError> {
        let referer = h5_page(detail_slug);
        let site_headers = self.site_headers().await;
        let play_query = site_play_query(&site_headers);
        let base_url = format!(
            "{H5_HOST}{H5_PLAY_PATH}?subjectId={subject_id}&se={season}&ep={episode}{play_query}"
        );
        let player_url = format!("{base_url}&detailPath={detail_slug}&streamSignType=1");

        let mut data = match self
            .get_h5_response(&player_url, &referer, true, &site_headers)
            .await
        {
            Ok(json) if !h5_answer_refused(&json) => json,
            Ok(_) | Err(ScraperError::ApiStatus(401 | 403)) => {
                let fallback = self
                    .get_h5_response(&base_url, &referer, false, &site_headers)
                    .await?;
                if h5_answer_refused(&fallback) {
                    return Err(ScraperError::ApiStatus(403));
                }
                fallback
            }
            Err(error) => return Err(error),
        };
        // Retain the page used by this lookup for the adapter, including
        // callers that refresh H5 files outside the main episode resolver.
        if let Some(object) = data.as_object_mut() {
            object.insert("detailPath".into(), Value::String(detail_slug.into()));
        }
        Ok(data)
    }

    /// Current website-player headers. The published set is refreshed at most
    /// once every 10 minutes; the built-in defaults match the 30/12/2026 site.
    async fn site_headers(&self) -> Vec<(String, String)> {
        {
            let cache = self.site_headers.read().unwrap_or_else(|e| e.into_inner());
            if let Some((fetched_at, headers)) = cache.as_ref()
                && fetched_at.elapsed() < H5_HEADERS_TTL
            {
                return headers.clone();
            }
        }
        let fetched = tokio::time::timeout(
            std::time::Duration::from_secs(3),
            self.client
                .get(H5_PUBLISHED_HEADERS_URL)
                .header(reqwest::header::ACCEPT, "*/*")
                .send(),
        )
        .await
        .ok()
        .and_then(Result::ok);
        let headers = match fetched {
            Some(response) if response.status().is_success() => {
                match response.json::<Value>().await {
                    Ok(Value::Object(map)) => parse_site_headers(&map),
                    _ => default_site_headers(),
                }
            }
            _ => default_site_headers(),
        };
        *self.site_headers.write().unwrap_or_else(|e| e.into_inner()) =
            Some((std::time::Instant::now(), headers.clone()));
        headers
    }

    async fn get_h5_response(
        &self,
        url: &str,
        referer: &str,
        player_headers: bool,
        site_headers: &[(String, String)],
    ) -> Result<Value, ScraperError> {
        let mut request = self
            .client
            .get(url)
            .header(
                reqwest::header::USER_AGENT,
                if player_headers {
                    H5_BROWSER_UA
                } else {
                    &self.user_agent
                },
            )
            .header(reqwest::header::REFERER, referer)
            .header(reqwest::header::ACCEPT, "application/json")
            .header("X-Client-Info", r#"{"timezone":"UTC"}"#);
        for (name, value) in site_headers {
            request = request.header(name.as_str(), value.as_str());
        }
        if player_headers {
            request = request
                .header("Origin", H5_HOST)
                .header("Accept-Language", "en")
                .header(
                    "sec-ch-ua",
                    format!("\"Chromium\";v=\"{H5_BROWSER_VERSION}\", \"Not/A)Brand\";v=\"8\""),
                )
                .header("sec-ch-ua-mobile", "?1")
                .header("sec-ch-ua-platform", "\"Android\"")
                .header("sec-fetch-dest", "empty")
                .header("sec-fetch-mode", "cors")
                .header("sec-fetch-site", "same-origin")
                .header("x-no-high-risk-restrict", "0")
                .header("x-request-lang", "en")
                .header("x-source", "")
                .header("x-u-aid", random_visitor_id())
                .header("x-vip-restrict", "0");
        }
        let response = request.send().await?;
        self.parse_response(response).await
    }

    /// Resolves an episode through the MovieBox TV backend, which issues
    /// full-length direct MP4s even when the mobile API returns previews.
    pub async fn get_tv_play_info(
        &self,
        subject_id: &str,
        season: usize,
        episode: usize,
    ) -> Result<Value, ScraperError> {
        self.tv_play_info(TV_PLAY_INFO_PATH, subject_id, season, episode)
            .await
    }

    /// Resolves the full-length 1080p direct MP4s from the TV backend's v1
    /// play-info endpoint, whose signed URLs point at the real high-resolution
    /// file even when v2 repeats a lower-resolution link.
    pub async fn get_tv_play_info_v1(
        &self,
        subject_id: &str,
        season: usize,
        episode: usize,
    ) -> Result<Value, ScraperError> {
        self.tv_play_info(TV_PLAY_INFO_V1_PATH, subject_id, season, episode)
            .await
    }

    async fn tv_play_info(
        &self,
        path: &str,
        subject_id: &str,
        season: usize,
        episode: usize,
    ) -> Result<Value, ScraperError> {
        let query = if season == 0 && episode == 0 {
            format!("?subjectId={subject_id}")
        } else {
            format!("?subjectId={subject_id}&se={season}&ep={episode}")
        };
        let url = format!("{TV_HOST}{path}{query}");
        let token = self.tv_visitor_token().await?;
        match self.send_tv_signed("GET", &url, None, Some(&token)).await {
            Err(ScraperError::ApiStatus(401 | 403)) => {
                *self.tv_token.write().unwrap_or_else(|e| e.into_inner()) = None;
                let fresh = self.tv_visitor_token().await?;
                self.send_tv_signed("GET", &url, None, Some(&fresh)).await
            }
            result => result,
        }
    }

    async fn tv_visitor_token(&self) -> Result<String, ScraperError> {
        if let Some(token) = self
            .tv_token
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
        {
            return Ok(token);
        }
        let _guard = self.tv_init_lock.lock().await;
        if let Some(token) = self
            .tv_token
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
        {
            return Ok(token);
        }
        let url = format!("{TV_HOST}{TV_VISITOR_LOGIN_PATH}");
        let json = self.send_tv_signed("POST", &url, Some("{}"), None).await?;
        // `parse_response` already unwraps the `data` envelope.
        let token = json
            .get("token")
            .or_else(|| json.get("data").and_then(|data| data.get("token")))
            .and_then(Value::as_str)
            .filter(|token| !token.trim().is_empty())
            .ok_or(ScraperError::MissingToken)?
            .to_owned();
        *self.tv_token.write().unwrap_or_else(|e| e.into_inner()) = Some(token.clone());
        Ok(token)
    }

    async fn send_tv_signed(
        &self,
        method: &str,
        url: &str,
        body: Option<&str>,
        auth_token: Option<&str>,
    ) -> Result<Value, ScraperError> {
        let mut attempts: Vec<Option<String>> = vec![Some(DEFAULT_VIEWER_ADDRESS.to_string())];
        attempts.extend(
            LinkProfile::ALL
                .into_iter()
                .map(|profile| profile.viewer_address()),
        );
        for (index, viewer_address) in attempts.iter().enumerate() {
            let headers = build_signed_headers_with_viewer(
                method,
                url,
                body,
                auth_token,
                &self.user_agent,
                &self.tv_client_info,
                "unknown",
                viewer_address.as_deref(),
            );
            let mut builder = match method {
                "POST" => self.client.post(url),
                _ => self.client.get(url),
            };
            builder = builder.headers(headers);
            if let Some(body) = body {
                builder = builder.body(body.to_string());
            }
            let response = builder.send().await?;
            if matches!(
                response.status(),
                reqwest::StatusCode::FORBIDDEN | reqwest::StatusCode::NOT_ACCEPTABLE
            ) && index + 1 < attempts.len()
            {
                continue;
            }
            return self.parse_response(response).await;
        }
        Err(ScraperError::ApiStatus(403))
    }

    async fn request(
        &self,
        method: &str,
        path_and_query: &str,
        body: Option<&str>,
    ) -> Result<Value, ScraperError> {
        let token = self.ensure_session().await?;
        let result = self
            .request_profiles(method, path_and_query, body, Some(&token))
            .await;
        match result {
            Err(ScraperError::ApiStatus(401 | 403 | 406)) => {
                // A blocked guest (406 "find no content") or a refused session:
                // log in again with a fresh device identity and retry.
                self.invalidate_if_matches(&token);
                *self.identity.write().unwrap_or_else(|e| e.into_inner()) =
                    crate::providers::moviebox::crypto::generate_client_info_and_ua();
                let fresh = self.ensure_session().await?;
                self.request_profiles(method, path_and_query, body, Some(&fresh))
                    .await
            }
            result => result,
        }
    }

    /// Tries the preferred link profile first, then other profiles as needed.
    /// The profile that answered becomes preferred; refused profiles cool down.
    async fn request_profiles(
        &self,
        method: &str,
        path_and_query: &str,
        body: Option<&str>,
        token: Option<&str>,
    ) -> Result<Value, ScraperError> {
        let order = self
            .profiles
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .attempt_order();
        let mut last_error = ScraperError::ApiStatus(403);
        for profile in order {
            match self
                .request_hosts_with_profile(method, path_and_query, body, token, profile)
                .await
            {
                Err(error @ ScraperError::ApiStatus(403 | 406)) => {
                    self.profiles
                        .write()
                        .unwrap_or_else(|e| e.into_inner())
                        .record_refusal(profile);
                    last_error = error;
                }
                Ok(value) => {
                    self.profiles
                        .write()
                        .unwrap_or_else(|e| e.into_inner())
                        .record_links(profile);
                    return Ok(value);
                }
                Err(error) => return Err(error),
            }
        }
        Err(last_error)
    }

    /// Resolves play-info with a specific link profile, for probing full-length
    /// streams when the preferred profile still answers with a preview.
    pub(super) async fn get_play_info_with_profile(
        &self,
        subject_id: &str,
        season: usize,
        episode: usize,
        profile: LinkProfile,
    ) -> Result<Value, ScraperError> {
        let query = if season == 0 && episode == 0 {
            format!("?subjectId={subject_id}")
        } else {
            format!("?subjectId={subject_id}&se={season}&ep={episode}")
        };
        let token = self.ensure_session().await?;
        self.request_hosts_with_profile(
            "GET",
            &format!("/wefeed-mobile-bff/subject-api/play-info/v2{query}"),
            None,
            Some(&token),
            profile,
        )
        .await
    }

    pub(super) fn link_profile_order(&self) -> Vec<LinkProfile> {
        self.profiles
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .attempt_order()
    }

    pub(super) fn record_link_profile(&self, profile: LinkProfile) {
        self.profiles
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .record_links(profile);
    }

    /// Viewer address of the profile that currently answers, for media
    /// requests to CloudFront-fronted MovieBox CDNs.
    pub(super) fn preferred_viewer_address(&self) -> Option<String> {
        self.profiles
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .attempt_order()
            .first()
            .and_then(|profile| profile.viewer_address())
    }

    pub(super) fn record_link_refusal(&self, profile: LinkProfile) {
        self.profiles
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .record_refusal(profile);
    }

    async fn request_hosts_with_profile(
        &self,
        method: &str,
        path_and_query: &str,
        body: Option<&str>,
        auth_token: Option<&str>,
        profile: LinkProfile,
    ) -> Result<Value, ScraperError> {
        let (user_agent, client_info) = self
            .identity
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let viewer_address = profile.viewer_address();
        let start_idx = self.active_base_idx.load(Ordering::Relaxed);
        let mut backoff_ms: u64 = 50;

        for i in 0..HOST_POOL.len() {
            if i > 0 {
                tokio::time::sleep(std::time::Duration::from_millis(backoff_ms)).await;
                backoff_ms = 50;
            }
            let idx = (start_idx + i) % HOST_POOL.len();
            let base = HOST_POOL[idx];
            let url = format!("{}{}", base, path_and_query);

            let headers = build_signed_headers_for_profile(
                method,
                &url,
                body,
                auth_token,
                &user_agent,
                &client_info,
                viewer_address.as_deref(),
            );

            let mut builder = match method {
                "POST" => self.client.post(&url),
                _ => self.client.get(&url),
            };

            builder = builder.headers(headers);
            if let Some(b) = body {
                builder = builder.body(b.to_string());
            }

            match builder.send().await {
                Ok(resp) => {
                    let status = resp.status().as_u16();
                    if matches!(status, 401 | 403 | 406) {
                        return Err(ScraperError::ApiStatus(status));
                    }
                    if resp.status().is_success() {
                        self.absorb_x_user(resp.headers(), auth_token);
                    }

                    if RETRY_STATUS_CODES.contains(&status) {
                        log::warn!(
                            "moviebox host {idx} returned retryable status {status}: {}",
                            crate::logging::sanitize_url(&url)
                        );
                        self.active_base_idx
                            .store((idx + 1) % HOST_POOL.len(), Ordering::Relaxed);
                        if status == 429 {
                            backoff_ms = resp
                                .headers()
                                .get(reqwest::header::RETRY_AFTER)
                                .and_then(|v| v.to_str().ok())
                                .and_then(|v| v.parse::<u64>().ok())
                                .map(|secs| secs.saturating_mul(1000).min(3000))
                                .unwrap_or(400);
                        }
                        continue;
                    }

                    self.active_base_idx.store(idx, Ordering::Relaxed);

                    match self.parse_response(resp).await {
                        Ok(val) => return Ok(val),
                        Err(error) => {
                            log::warn!(
                                "moviebox host {idx} parse failed: {error} [{}]",
                                crate::logging::sanitize_url(&url)
                            );
                            continue;
                        }
                    }
                }
                Err(error) => {
                    log::warn!(
                        "moviebox host {idx} request failed: {error} [{}]",
                        crate::logging::sanitize_url(&url)
                    );
                    self.active_base_idx
                        .store((idx + 1) % HOST_POOL.len(), Ordering::Relaxed);
                    continue;
                }
            }
        }

        log::error!("moviebox: all hosts exhausted for [redacted]");
        Err(ScraperError::HostsExhausted)
    }

    async fn parse_response(&self, resp: Response) -> Result<Value, ScraperError> {
        let status = resp.status();
        if !status.is_success() {
            return Err(ScraperError::ApiStatus(status.as_u16()));
        }

        let raw_text = match resp.text().await {
            Ok(t) => t,
            Err(e) => return Err(ScraperError::Reqwest(e)),
        };

        let body_val: Value =
            match tokio::task::spawn_blocking(move || serde_json::from_str(&raw_text)).await {
                Ok(Ok(v)) => v,
                Ok(Err(e)) => return Err(ScraperError::Json(e)),
                Err(_) => {
                    return Err(ScraperError::HostsExhausted);
                }
            };

        if let Some(data) = body_val.get("data") {
            Ok(data.clone())
        } else {
            Ok(body_val)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn late_forbidden_does_not_evict_a_new_session() {
        let client = MovieBoxClient::new();
        *client.session.write().unwrap() = Some(MovieBoxSession::new("new".into(), None, None));
        client.invalidate_if_matches("old");
        assert_eq!(
            client.session.read().unwrap().as_ref().unwrap().token,
            "new"
        );
        assert!(!RETRY_STATUS_CODES.contains(&403));
    }

    #[tokio::test]
    async fn test_client_in_memory_session_reuse() {
        let client = MovieBoxClient::new();
        let session = MovieBoxSession::new(
            "token_123".to_string(),
            Some("u1".to_string()),
            Some(u64::MAX),
        );
        {
            let mut write_guard = client.session.write().unwrap();
            *write_guard = Some(session.clone());
        }

        let token1 = client.ensure_session().await.expect("ensure session 1");
        assert_eq!(token1, "token_123");

        let token2 = client.ensure_session().await.expect("ensure session 2");
        assert_eq!(token2, "token_123");
    }

    #[tokio::test]
    async fn test_client_invalidation_clears_session() {
        let client = MovieBoxClient::new();
        let session = MovieBoxSession::new("token_abc".to_string(), None, Some(u64::MAX));
        {
            let mut write_guard = client.session.write().unwrap();
            *write_guard = Some(session);
        }

        assert!(client.session.read().unwrap().is_some());
        client.invalidate_session();
        assert!(client.session.read().unwrap().is_none());
    }

    #[tokio::test]
    async fn test_client_concurrent_session_reuse() {
        let client = MovieBoxClient::new();
        let session = MovieBoxSession::new("concurrent_token".to_string(), None, Some(u64::MAX));
        {
            let mut write_guard = client.session.write().unwrap();
            *write_guard = Some(session);
        }

        let mut handles = Vec::new();
        for _ in 0..10 {
            let c = client.clone();
            handles.push(tokio::spawn(async move { c.ensure_session().await }));
        }

        for h in handles {
            let res = h.await.expect("task join").expect("token result");
            assert_eq!(res, "concurrent_token");
        }
    }

    #[test]
    fn test_profile_headers_withhold_carrier_and_address() {
        let (ua, info) = crate::providers::moviebox::crypto::generate_client_info_and_ua();
        let headers = build_signed_headers_for_profile(
            "GET",
            "https://api6.aoneroom.com/wefeed-mobile-bff/subject-api/play-info/v2?subjectId=1",
            None,
            Some("token"),
            &ua,
            &info,
            Some("145.112.0.42:443"),
        );
        assert_eq!(
            headers.get("x-forwarded-for").and_then(|v| v.to_str().ok()),
            Some("unknown")
        );
        assert_eq!(
            headers
                .get("cloudfront-viewer-address")
                .and_then(|v| v.to_str().ok()),
            Some("145.112.0.42:443")
        );
        let sent: serde_json::Value = serde_json::from_str(
            headers
                .get("x-client-info")
                .and_then(|v| v.to_str().ok())
                .expect("client info"),
        )
        .expect("valid client info");
        assert_eq!(sent["sp_code"], "");
        assert!(sent["X-Client-Build"].is_string());
    }

    #[test]
    fn parses_published_site_headers_and_play_query() {
        let mut map = serde_json::Map::new();
        map.insert(
            "x-fetch-thief1".into(),
            Value::String("everyday1\u{a0}".into()),
        );
        map.insert("x-play-query".into(), Value::String("seep=all".into()));
        map.insert("User-Agent".into(), Value::String("ignored".into()));
        let headers = parse_site_headers(&map);
        assert_eq!(headers.len(), 2);
        assert_eq!(site_play_query(&headers), "&seep=all");
        assert_eq!(site_play_query(&default_site_headers()), "&seep=all");
        assert!(parse_site_headers(&serde_json::Map::new()).len() >= 3);
    }

    #[test]
    fn test_h5_refusal_detection() {
        assert!(h5_answer_refused(
            &serde_json::json!({"reason":"UPGRADE_NOTICE"})
        ));
        assert!(h5_answer_refused(&serde_json::json!({"data":{"streams":[
            {"url":"","vipLocked":true}
        ]}})));
        assert!(h5_answer_refused(
            &serde_json::json!({"data":{"raw":"aoneroom.com\\/other\\/"}})
        ));
        assert!(!h5_answer_refused(&serde_json::json!({"data":{"streams":[
            {"url":"https://cdn.test/full.mp4","resolutions":"1080"}
        ]}})));
    }
}
