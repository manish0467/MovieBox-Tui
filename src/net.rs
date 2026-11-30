#[cfg(not(target_os = "android"))]
use std::net::SocketAddr;
#[cfg(not(target_os = "android"))]
use std::sync::Arc;

#[cfg(not(target_os = "android"))]
use hickory_resolver::TokioResolver;
#[cfg(not(target_os = "android"))]
use hickory_resolver::config::{
    CLOUDFLARE, GOOGLE, LookupIpStrategy, NameServerConfig, QUAD9, ResolverConfig,
};
#[cfg(not(target_os = "android"))]
use hickory_resolver::net::runtime::TokioRuntimeProvider;
#[cfg(not(target_os = "android"))]
use reqwest::dns::{Addrs, Name, Resolve, Resolving};

pub const DEFAULT_BROWSER_USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/120.0.0.0 Safari/537.36";
pub const APP_HTTP_USER_AGENT: &str = concat!("MovieBox-Tui/", env!("CARGO_PKG_VERSION"));

#[cfg(not(target_os = "android"))]
static GLOBAL_RESOLVER: std::sync::LazyLock<Option<Arc<TokioResolver>>> =
    std::sync::LazyLock::new(|| build_resolver().map(Arc::new));

#[cfg(not(target_os = "android"))]
#[derive(Debug, Default, Clone)]
pub struct FallbackResolver;

#[cfg(not(target_os = "android"))]
impl FallbackResolver {
    pub fn new() -> Self {
        Self
    }
}

#[cfg(not(target_os = "android"))]
fn fallback_servers() -> Vec<std::net::IpAddr> {
    let mut servers = Vec::with_capacity(CLOUDFLARE.ips.len() + GOOGLE.ips.len() + QUAD9.ips.len());
    servers.extend_from_slice(CLOUDFLARE.ips);
    servers.extend_from_slice(GOOGLE.ips);
    servers.extend_from_slice(QUAD9.ips);
    servers
}

#[cfg(not(target_os = "android"))]
fn fallback_config() -> ResolverConfig {
    // Plain DNS (UDP, then TCP) on port 53 to each public server.
    ResolverConfig::from_name_servers(
        fallback_servers()
            .into_iter()
            .map(NameServerConfig::udp_and_tcp)
            .collect(),
    )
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
    let mut builder =
        TokioResolver::builder_with_config(fallback_config(), TokioRuntimeProvider::default());
    builder.options_mut().ip_strategy = LookupIpStrategy::Ipv4AndIpv6;
    builder
        .build()
        .map_err(|e| log::error!("public DNS fallback resolver failed: {e}"))
        .ok()
}

#[cfg(not(target_os = "android"))]
impl Resolve for FallbackResolver {
    fn resolve(&self, name: Name) -> Resolving {
        let resolver = GLOBAL_RESOLVER.as_ref().map(Arc::clone);
        Box::pin(async move {
            let resolver = resolver.ok_or("no DNS resolver could be built")?;
            let lookup = resolver.lookup_ip(name.as_str()).await?;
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
    let builder = reqwest::Client::builder()
        .tcp_nodelay(true)
        .tcp_keepalive(Some(std::time::Duration::from_secs(45)))
        .pool_idle_timeout(Some(std::time::Duration::from_secs(90)))
        .pool_max_idle_per_host(8)
        .connect_timeout(std::time::Duration::from_secs(15));

    // On Android the system resolver is provided by `netd` and is the only
    // path that honours the device DNS configuration (and VPNs), so the
    // host resolver is kept. Everywhere else the bundled public DNS fallback
    // is used because `/etc/resolv.conf` is not always usable.
    #[cfg(not(target_os = "android"))]
    let builder = builder.dns_resolver(Arc::new(FallbackResolver::new()));

    builder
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
#[cfg(test)]
mod tests {
    use super::*;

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
