use std::net::SocketAddr;
use std::sync::Arc;

use hickory_resolver::TokioResolver;
use hickory_resolver::config::{
    CLOUDFLARE, GOOGLE, LookupIpStrategy, NameServerConfig, QUAD9, ResolverConfig,
};
use hickory_resolver::net::runtime::TokioRuntimeProvider;
use reqwest::dns::{Addrs, Name, Resolve, Resolving};

pub const DEFAULT_BROWSER_USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/120.0.0.0 Safari/537.36";
pub const APP_HTTP_USER_AGENT: &str = concat!("MovieBox-Tui/", env!("CARGO_PKG_VERSION"));

#[cfg(not(target_os = "android"))]
static GLOBAL_RESOLVER: std::sync::LazyLock<Option<Arc<TokioResolver>>> =
    std::sync::LazyLock::new(|| build_resolver().map(Arc::new));

static FALLBACK_RESOLVER: std::sync::LazyLock<Option<Arc<TokioResolver>>> =
    std::sync::LazyLock::new(|| build_fallback_resolver().map(Arc::new));

#[derive(Debug, Default, Clone)]
pub struct FallbackResolver;

impl FallbackResolver {
    pub fn new() -> Self {
        Self
    }
}

fn fallback_servers() -> Vec<std::net::IpAddr> {
    let mut servers = Vec::with_capacity(CLOUDFLARE.ips.len() + GOOGLE.ips.len() + QUAD9.ips.len());
    servers.extend_from_slice(CLOUDFLARE.ips);
    servers.extend_from_slice(GOOGLE.ips);
    servers.extend_from_slice(QUAD9.ips);
    servers
}

fn fallback_config() -> ResolverConfig {
    // Plain DNS (UDP, then TCP) on port 53 to each public server.
    ResolverConfig::from_name_servers(
        fallback_servers()
            .into_iter()
            .map(NameServerConfig::udp_and_tcp)
            .collect(),
    )
}

fn build_fallback_resolver() -> Option<TokioResolver> {
    let mut builder =
        TokioResolver::builder_with_config(fallback_config(), TokioRuntimeProvider::default());
    builder.options_mut().ip_strategy = LookupIpStrategy::Ipv4AndIpv6;
    builder
        .build()
        .map_err(|e| log::error!("public DNS fallback resolver failed: {e}"))
        .ok()
}

/// The system resolver, or the public DNS fallback when the system configuration cannot be read or used.
/// None only when neither can be built; lookups then fail with an error instead of panicking.
#[cfg(not(target_os = "android"))]
fn build_resolver() -> Option<TokioResolver> {
    match TokioResolver::builder_tokio() {
        Ok(mut builder) => {
            builder.options_mut().ip_strategy = LookupIpStrategy::Ipv4AndIpv6;
            match builder.build() {
                Ok(resolver) => return Some(resolver),
                Err(e) => log::warn!(
                    "system DNS resolver failed ({e}); falling back to public DNS (Cloudflare/Google/Quad9)"
                ),
            }
        }
        Err(e) => log::warn!(
            "system DNS resolver failed ({e}); falling back to public DNS (Cloudflare/Google/Quad9)"
        ),
    }
    build_fallback_resolver()
}

fn is_local_host(host: &str) -> bool {
    let lower = host.trim_end_matches('.').to_ascii_lowercase();
    lower == "localhost"
        || lower.ends_with(".localhost")
        || lower.parse::<std::net::IpAddr>().is_ok()
}

/// Detects ISP DNS sinkhole responses (e.g. `0.0.0.0`, `::`, `127.0.0.1`) for public hostnames.
fn is_sinkhole_response(host: &str, addrs: &[SocketAddr]) -> bool {
    if addrs.is_empty() {
        return true;
    }
    if is_local_host(host) {
        return false;
    }
    addrs
        .iter()
        .all(|addr| addr.ip().is_unspecified() || addr.ip().is_loopback())
}

#[cfg(target_os = "android")]
async fn resolve_primary(host: &str) -> Result<Vec<SocketAddr>, String> {
    // On Android, `lookup_host` goes through `netd` so device Private DNS, VPNs,
    // and local ISP/BDIX resolvers are honoured before any public DNS fallback.
    tokio::net::lookup_host((host, 0))
        .await
        .map(|iter| iter.collect())
        .map_err(|e| e.to_string())
}

#[cfg(not(target_os = "android"))]
async fn resolve_primary(host: &str) -> Result<Vec<SocketAddr>, String> {
    let resolver = GLOBAL_RESOLVER
        .as_ref()
        .map(Arc::clone)
        .ok_or_else(|| "no primary DNS resolver could be built".to_string())?;
    let lookup = resolver.lookup_ip(host).await.map_err(|e| e.to_string())?;
    Ok(lookup
        .into_iter()
        .map(|address| SocketAddr::new(address, 0))
        .collect())
}

impl Resolve for FallbackResolver {
    fn resolve(&self, name: Name) -> Resolving {
        let fallback = FALLBACK_RESOLVER.as_ref().map(Arc::clone);
        Box::pin(async move {
            let host = name.as_str();
            let primary_err = match resolve_primary(host).await {
                Ok(addrs) if !is_sinkhole_response(host, &addrs) => {
                    let iter: Addrs = Box::new(addrs.into_iter());
                    return Ok(iter);
                }
                Ok(_) => format!("primary DNS returned sinkhole address for {host}"),
                Err(err) => err,
            };

            log::debug!(
                "primary DNS lookup for {host} failed ({primary_err}); retrying with fallback public DNS"
            );
            let Some(fallback) = fallback else {
                return Err(Box::new(std::io::Error::other(primary_err))
                    as Box<dyn std::error::Error + Send + Sync>);
            };
            let lookup = fallback.lookup_ip(host).await.map_err(|fallback_err| {
                log::warn!("fallback DNS lookup for {host} also failed: {fallback_err}");
                Box::new(std::io::Error::other(primary_err))
                    as Box<dyn std::error::Error + Send + Sync>
            })?;
            let addrs: Addrs = Box::new(
                lookup
                    .into_iter()
                    .map(|address| SocketAddr::new(address, 0)),
            );
            Ok(addrs)
        })
    }
}

pub fn http_client_builder_base() -> reqwest::ClientBuilder {
    reqwest::Client::builder()
        .dns_resolver(Arc::new(FallbackResolver::new()))
        .tcp_nodelay(true)
        .tcp_keepalive(Some(std::time::Duration::from_secs(45)))
        .pool_idle_timeout(Some(std::time::Duration::from_secs(90)))
        .pool_max_idle_per_host(8)
        .connect_timeout(std::time::Duration::from_secs(15))
}

pub fn http_client_builder() -> reqwest::ClientBuilder {
    http_client_builder_base().timeout(std::time::Duration::from_secs(60))
}

/// Builds a client that sends the given headers with every request.
///
/// The CDNs behind the providers need them (the MovieBox app user agent, the
/// `Referer` of the signed manifest hosts), and callers outside this crate
/// should not have to depend on `reqwest` to pass them along.
pub fn client_with_headers(headers: &[(String, String)]) -> reqwest::Client {
    let mut map = reqwest::header::HeaderMap::new();
    for (name, value) in headers {
        match (
            name.parse::<reqwest::header::HeaderName>(),
            value.parse::<reqwest::header::HeaderValue>(),
        ) {
            (Ok(name), Ok(value)) => {
                map.insert(name, value);
            }
            _ => {
                log::warn!("skipping invalid header: {name}");
            }
        }
    }
    http_client_builder()
        .default_headers(map)
        .build()
        .unwrap_or_default()
}

pub async fn probe_url(url: &str, timeout: std::time::Duration) -> bool {
    static PROBE_CLIENT: std::sync::LazyLock<reqwest::Client> = std::sync::LazyLock::new(|| {
        http_client_builder_base()
            .build()
            .unwrap_or_else(|_| reqwest::Client::new())
    });
    match tokio::time::timeout(timeout, PROBE_CLIENT.head(url).send()).await {
        Ok(Ok(resp)) if resp.status().is_success() || resp.status().is_redirection() => {
            return true;
        }
        Ok(Ok(resp)) => {
            log::debug!(
                "probe HEAD non-success for {}: {}",
                crate::logging::sanitize_url(url),
                resp.status()
            );
        }
        Ok(Err(e)) => {
            log::debug!(
                "probe HEAD error for {}: {e}",
                crate::logging::sanitize_url(url)
            );
        }
        Err(_) => {
            log::debug!(
                "probe HEAD timed out for {}",
                crate::logging::sanitize_url(url)
            );
        }
    }
    match tokio::time::timeout(
        timeout,
        PROBE_CLIENT
            .get(url)
            .header(reqwest::header::RANGE, "bytes=0-0")
            .send(),
    )
    .await
    {
        Ok(Ok(resp)) => resp.status().is_success() || resp.status().is_redirection(),
        Ok(Err(e)) => {
            log::debug!(
                "probe GET error for {}: {e}",
                crate::logging::sanitize_url(url)
            );
            false
        }
        Err(_) => false,
    }
}

pub fn is_http_url(source: &str) -> bool {
    let trimmed = source.trim();
    trimmed.starts_with("http://") || trimmed.starts_with("https://")
}

pub fn open_external_url(url: &str) -> std::io::Result<()> {
    if crate::config::is_test_environment() {
        return Ok(());
    }
    // Launching a browser spawns a process; keep that off the caller's async
    // worker when a runtime exists (the terminal UI's event loop). Callers
    // without a runtime keep the synchronous behaviour.
    if let Ok(handle) = tokio::runtime::Handle::try_current() {
        let target = url.to_string();
        handle.spawn_blocking(move || {
            if let Err(error) = open::that(&target) {
                log::warn!(
                    "failed to open {}: {error}",
                    crate::logging::sanitize_url(&target)
                );
            }
        });
        return Ok(());
    }
    open::that(url)
}

/// Send a media GET/HEAD, retrying a short rate limit just once. Leave
/// longer waits and HTTP dates to the caller instead of retrying early.
pub(crate) async fn send_media_read(
    request: reqwest::RequestBuilder,
) -> reqwest::Result<reqwest::Response> {
    let retry = request.try_clone();
    let response = request.send().await?;
    if response.status() != reqwest::StatusCode::TOO_MANY_REQUESTS {
        return Ok(response);
    }
    let wait = media_retry_seconds(response.headers().get(reqwest::header::RETRY_AFTER));
    let (Some(seconds), Some(retry)) = (wait, retry) else {
        return Ok(response);
    };
    drop(response);
    tokio::time::sleep(std::time::Duration::from_secs(seconds)).await;
    retry.send().await
}

fn media_retry_seconds(value: Option<&reqwest::header::HeaderValue>) -> Option<u64> {
    let seconds = match value {
        None => 2,
        Some(v) => v.to_str().ok()?.trim().parse::<u64>().ok()?,
    };
    (seconds <= 5).then_some(seconds.max(2))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rate_limit_never_shortens_a_server_wait() {
        use reqwest::header::HeaderValue;
        assert_eq!(media_retry_seconds(None), Some(2));
        assert_eq!(
            media_retry_seconds(Some(&HeaderValue::from_static("4"))),
            Some(4)
        );
        for value in ["60", "Wed, 21 Oct 2037 07:28:00 GMT", "bad"] {
            assert_eq!(
                media_retry_seconds(Some(&HeaderValue::from_static(value))),
                None
            );
        }
    }

    async fn check_media_retry(second: u16) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            for status in [429, second] {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut buf = Vec::new();
                while !buf.ends_with(b"\r\n\r\n") {
                    assert_ne!(stream.read_buf(&mut buf).await.unwrap(), 0);
                }
                let req = String::from_utf8(buf).unwrap().to_ascii_lowercase();
                assert!(req.contains("range: bytes=100-100"));
                assert!(req.contains("referer: https://example.test/title"));
                let reply = if status == 206 {
                    "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 100-100/201\r\nContent-Length: 1\r\nConnection: close\r\n\r\nX"
                } else {
                    "HTTP/1.1 429 Too Many Requests\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                };
                stream.write_all(reply.as_bytes()).await.unwrap();
            }
        });
        let req = reqwest::Client::new()
            .get(format!("http://{addr}/video"))
            .header("Range", "bytes=100-100")
            .header("Referer", "https://example.test/title");
        let response = send_media_read(req).await.unwrap();
        assert_eq!(response.status(), second);
        if second == 206 {
            assert_eq!(response.bytes().await.unwrap().as_ref(), b"X");
        }
        server.await.unwrap();
    }

    #[tokio::test]
    async fn media_retry_preserves_range_and_headers() {
        check_media_retry(206).await;
    }

    #[tokio::test]
    async fn media_retry_stops_after_second_429() {
        check_media_retry(429).await;
    }

    #[test]
    fn fallback_config_contains_public_resolvers() {
        let config = fallback_config();
        let servers = config.name_servers();
        assert_eq!(servers.len(), 12);
        assert!(
            servers.iter().any(
                |server| server.ip == std::net::IpAddr::V4(std::net::Ipv4Addr::new(1, 1, 1, 1))
            )
        );
        // Each server is asked over UDP and, for a truncated answer, TCP.
        assert!(servers.iter().all(|server| server.connections.len() == 2));
    }

    #[test]
    fn fallback_servers_deduplicate_nothing_and_cover_all_providers() {
        let servers = fallback_servers();
        assert_eq!(
            servers.len(),
            CLOUDFLARE.ips.len() + GOOGLE.ips.len() + QUAD9.ips.len()
        );
    }

    #[tokio::test]
    async fn built_resolver_prefers_ipv4_and_ipv6_lookup() {
        let resolver = build_resolver().expect("a resolver");
        assert_eq!(
            resolver.options().ip_strategy,
            LookupIpStrategy::Ipv4AndIpv6
        );
    }

    #[tokio::test]
    async fn fallback_resolver_builds_with_ipv4_and_ipv6() {
        let resolver = build_fallback_resolver().expect("fallback resolver");
        assert_eq!(
            resolver.options().ip_strategy,
            LookupIpStrategy::Ipv4AndIpv6
        );
    }

    #[test]
    fn sinkhole_detection_flags_blocked_public_hosts_only() {
        let zero: SocketAddr = "0.0.0.0:0".parse().unwrap();
        let loopback: SocketAddr = "127.0.0.1:0".parse().unwrap();
        let public: SocketAddr = "104.21.1.1:0".parse().unwrap();

        assert!(is_sinkhole_response("4khdhub.one", &[]));
        assert!(is_sinkhole_response("4khdhub.one", &[zero]));
        assert!(is_sinkhole_response("4khdhub.one", &[loopback]));
        assert!(!is_sinkhole_response("4khdhub.one", &[public]));
        assert!(!is_sinkhole_response("4khdhub.one", &[zero, public]));
        assert!(!is_sinkhole_response("localhost", &[loopback]));
        assert!(!is_sinkhole_response("127.0.0.1", &[loopback]));
    }

    #[tokio::test]
    async fn probe_url_falls_back_from_head_to_ranged_get() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            for _ in 0..2 {
                if let Ok((mut stream, _)) = listener.accept().await {
                    let mut buf = [0u8; 1024];
                    let n = stream.read(&mut buf).await.unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]);
                    if req.starts_with("HEAD ") {
                        let _ = stream
                            .write_all(
                                b"HTTP/1.1 405 Method Not Allowed\r\nContent-Length: 0\r\n\r\n",
                            )
                            .await;
                    } else if req.starts_with("GET ")
                        && req.to_ascii_lowercase().contains("range: bytes=0-0")
                    {
                        let _ = stream
                            .write_all(
                                b"HTTP/1.1 206 Partial Content\r\nContent-Length: 1\r\n\r\nX",
                            )
                            .await;
                    } else {
                        let _ = stream
                            .write_all(b"HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\n\r\n")
                            .await;
                    }
                }
            }
        });
        let url = format!("http://{addr}/video.mkv");
        // The probe budget has to survive a loaded CI runner, where the
        // in-process listener can be scheduled late.
        assert!(probe_url(&url, std::time::Duration::from_secs(10)).await);
    }
    #[test]
    fn test_is_http_url() {
        assert!(is_http_url("http://example.com"));
        assert!(is_http_url("https://example.com/playlist.m3u8"));
        assert!(is_http_url("   https://example.com   "));
        assert!(!is_http_url("/local/path/file.m3u"));
        assert!(!is_http_url("stremio://addon.example.com"));
        assert!(!is_http_url(""));
    }
}
