use crate::providers::moviebox::crypto::build_signed_headers;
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
/// detector only carries an empty `resolutionList`.
const H5_HOST: &str = "https://h5.aoneroom.com";
const H5_MOVIES_PATH: &str = "/movies/";
const H5_PLAY_PATH: &str = "/wefeed-h5-bff/web/subject/play";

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
    active_base_idx: Arc<AtomicUsize>,
    user_agent: String,
    client_info: String,
    spoofed_ip: String,
}

impl Default for MovieBoxClient {
    fn default() -> Self {
        Self::new()
    }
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
        let spoofed_ip = crate::providers::moviebox::crypto::random_spoofed_ip();

        Self {
            client,
            session: Arc::new(RwLock::new(None)),
            init_lock: Arc::new(tokio::sync::Mutex::new(())),
            active_base_idx: Arc::new(AtomicUsize::new(0)),
            user_agent,
            client_info,
            spoofed_ip,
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
            .request_hosts("POST", path, Some(body_str), None)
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

    /// Resolves a series episode through the H5 web play endpoint.
    ///
    /// The mobile `play-info` endpoint answers with the site trailer, and a
    /// series detector has no `resolutionList`, but the H5 endpoint still
    /// returns the real signed MP4s. It only does so when the request carries
    /// the detail page as `Referer`, so `detail_slug` must be the last segment
    /// of the subject's `detailUrl` (for example
    /// `breaking-bad-ej6Bp0MCAo7`).
    pub async fn get_h5_play(
        &self,
        subject_id: &str,
        season: usize,
        episode: usize,
        detail_slug: &str,
    ) -> Result<Value, ScraperError> {
        let url =
            format!("{H5_HOST}{H5_PLAY_PATH}?subjectId={subject_id}&se={season}&ep={episode}");
        let referer = format!("{H5_HOST}{H5_MOVIES_PATH}{detail_slug}");
        let response = self
            .client
            .get(&url)
            .header(reqwest::header::USER_AGENT, &self.user_agent)
            .header(reqwest::header::REFERER, referer)
            .header(reqwest::header::ACCEPT, "application/json")
            .header("X-Client-Info", r#"{"timezone":"UTC"}"#)
            .send()
            .await?;

        self.parse_response(response).await
    }

    async fn request(
        &self,
        method: &str,
        path_and_query: &str,
        body: Option<&str>,
    ) -> Result<Value, ScraperError> {
        let token = self.ensure_session().await?;

        match self
            .request_hosts(method, path_and_query, body, Some(&token))
            .await
        {
            Err(ScraperError::ApiStatus(401 | 403)) => {
                self.invalidate_if_matches(&token);
                let fresh_token = self.ensure_session().await?;
                self.request_hosts(method, path_and_query, body, Some(&fresh_token))
                    .await
            }
            result => result,
        }
    }

    async fn request_hosts(
        &self,
        method: &str,
        path_and_query: &str,
        body: Option<&str>,
        auth_token: Option<&str>,
    ) -> Result<Value, ScraperError> {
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

            let headers = build_signed_headers(
                method,
                &url,
                body,
                auth_token,
                &self.user_agent,
                &self.client_info,
                &self.spoofed_ip,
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
                    if matches!(status, 401 | 403) {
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
}
