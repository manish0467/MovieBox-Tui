//! Runtime evidence is local to one episode lookup. No signed URLs are cached.
use super::adapt;
use crate::providers::models::{Release, SourceMirror};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::time::Duration;
use url::Url;

fn number(value: &Value) -> Option<u64> {
    value.as_u64().or_else(|| value.as_str()?.parse().ok())
}

fn seconds(row: &Value) -> Option<u64> {
    number(&row["durationSeconds"])
        .filter(|&n| n > 0)
        .or_else(|| number(&row["duration"]).filter(|&n| n > 0))
}

fn preview(link: &str) -> bool {
    adapt::is_preview_url(link)
}

#[derive(Default)]
pub(super) struct Evidence {
    expected: u64,
    expected_height: u64,
    durations: HashMap<String, u64>,
    previews: HashSet<String>,
    blocked_hosts: HashSet<String>,
    blocked: HashSet<String>,
    reachable: HashSet<String>,
    manifest_heights: HashMap<String, Vec<u64>>,
}

impl Evidence {
    fn record(&mut self, url: &str, row: &Value) {
        if preview(url) {
            self.previews.insert(url.to_owned());
        } else if let Some(n) = seconds(row) {
            self.expected = self.expected.max(n);
            self.durations.insert(url.to_owned(), n);
        }
    }

    pub(super) fn streams(&mut self, json: &Value) {
        let data = json.get("data").unwrap_or(json);
        for row in data["streams"].as_array().into_iter().flatten() {
            let raw = row["url"].as_str().unwrap_or_default();
            let manifest = row["signCookie"]
                .as_str()
                .and_then(adapt::resolve_dash_manifest_from_policy);
            let url = manifest.as_deref().unwrap_or(raw).trim();
            if preview(raw) {
                self.previews.insert(url.to_owned());
            } else if !url.is_empty() && !adapt::is_deprecation_notice_url(url) {
                self.record(url, row);
            }
        }
    }

    pub(super) fn tv_resources(&mut self, json: &Value) {
        let data = json.get("data").unwrap_or(json);
        for row in data["resources"].as_array().into_iter().flatten() {
            self.resource(row);
        }
    }

    pub(super) fn listing(&mut self, payload: &Value, season: usize, episode: usize) {
        let data = payload.get("data").unwrap_or(payload);
        for row in data["list"].as_array().into_iter().flatten() {
            if number(&row["se"]).unwrap_or(0) == season as u64
                && number(&row["ep"]).unwrap_or(0) == episode as u64
            {
                self.resource(row);
            }
        }
    }

    pub(super) fn resource(&mut self, row: &Value) {
        // Even a placeholder can carry the episode's catalog runtime and height.
        self.expected = self.expected.max(seconds(row).unwrap_or_default());
        self.expected_height = self.expected_height.max(
            number(&row["resolution"])
                .or_else(|| {
                    row["resolution"].as_str().and_then(|text| {
                        text.trim().trim_end_matches(['p', 'P']).parse::<u64>().ok()
                    })
                })
                .unwrap_or_default(),
        );
        if let Some(url) = row
            .get("resourceLink")
            .or_else(|| row.get("url"))
            .and_then(Value::as_str)
        {
            self.record(url.trim(), row);
        }
    }

    pub(super) fn details(&mut self, json: &Value, season: usize, episode: usize) {
        let data = json.get("data").unwrap_or(json);
        let movie = (season, episode) == (0, 0);
        if movie {
            self.expected = self.expected.max(seconds(data).unwrap_or_default());
        }
        for detector in data["resourceDetectors"].as_array().into_iter().flatten() {
            if movie && let Some(url) = detector["downloadUrl"].as_str() {
                self.record(url.trim(), detector);
            }
            for row in detector["resolutionList"].as_array().into_iter().flatten() {
                if number(&row["se"]).unwrap_or(0) == season as u64
                    && number(&row["ep"]).unwrap_or(0) == episode as u64
                {
                    self.resource(row);
                }
            }
        }
    }

    pub(super) fn expected_duration(&self) -> u64 {
        self.expected
    }

    /// Highest resolution advertised by the catalog resource listing.
    pub(super) fn advertised_height(&self) -> u64 {
        self.expected_height
    }

    pub(super) fn usable(&self, release: &Release) -> bool {
        let Some(url) = release.direct_url() else {
            return false;
        };
        !self.previews.contains(url)
            && !preview(url)
            && !self.blocked.contains(url)
            && Url::parse(url)
                .ok()
                .and_then(|parsed| parsed.host_str().map(str::to_owned))
                .is_none_or(|host| !self.blocked_hosts.contains(&host))
            && self
                .durations
                .get(url)
                .is_none_or(|&n| u128::from(n) * 4 >= u128::from(self.expected) * 3)
    }

    /// A DASH release is only trustworthy at a height actually present in its
    /// probed manifest. Unprobed releases are kept.
    pub(super) fn supports_quality(&self, release: &Release) -> bool {
        let Some(url) = release.direct_url() else {
            return false;
        };
        let Some(heights) = self.manifest_heights.get(url) else {
            return true;
        };
        let height = release.resolution_u64();
        heights.is_empty() || height == 0 || heights.contains(&height)
    }

    pub(super) fn reachable(&self, release: &Release) -> bool {
        release
            .direct_url()
            .is_some_and(|url| self.reachable.contains(url) || self.durations.contains_key(url))
    }

    pub(super) fn measured(&self, release: &Release) -> bool {
        release
            .direct_url()
            .is_some_and(|u| self.durations.contains_key(u))
    }

    pub(super) async fn inspect(&mut self, releases: &[Release]) {
        let Ok(client) = crate::net::http_client_builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(3))
            .build()
        else {
            return;
        };
        let client = &client;

        // Multiple advertised heights often share one MPD. Bound both work and latency.
        let mut seen = HashSet::new();
        let manifests: Vec<_> = releases
            .iter()
            .filter(|r| self.usable(r))
            .filter_map(|r| r.mirrors.first())
            .filter(|m| {
                allowed_manifest(&m.resolver_url)
                    && !self.manifest_heights.contains_key(&m.resolver_url)
                    && seen.insert(&m.resolver_url)
            })
            .take(4)
            .collect();
        let checks = manifests
            .into_iter()
            .map(|m| async move { (m, read_manifest(client, m).await) });
        for (mirror, (duration, heights)) in futures::future::join_all(checks).await {
            if !heights.is_empty() {
                self.manifest_heights
                    .insert(mirror.resolver_url.clone(), heights);
            }
            if let Some(n) = duration {
                self.durations.insert(mirror.resolver_url.clone(), n);
                self.expected = self.expected.max(n);
            }
        }

        // A CDN can rate-limit one host (nginx 429) while another MovieBox host
        // still serves the episode. One tiny ranged read per host lets us drop
        // throttled mirrors before the player or downloader ever hits them.
        let mut hosts = HashSet::new();
        let direct: Vec<_> = releases
            .iter()
            .filter(|r| self.usable(r))
            .filter_map(|r| r.mirrors.first())
            .filter(|m| allowed_media(&m.resolver_url))
            .filter(|m| {
                !self.reachable.contains(&m.resolver_url)
                    && !self.blocked.contains(&m.resolver_url)
                    && Url::parse(&m.resolver_url)
                        .ok()
                        .and_then(|url| url.host_str().map(str::to_owned))
                        .is_some_and(|host| hosts.insert(host))
            })
            .take(4)
            .collect();
        let probes = direct
            .into_iter()
            .map(|m| async move { (m, probe_mp4(client, m).await) });
        for (mirror, ok) in futures::future::join_all(probes).await {
            if ok {
                self.reachable.insert(mirror.resolver_url.clone());
            } else if let Some(host) = media_host(&mirror.resolver_url) {
                self.blocked.insert(mirror.resolver_url.clone());
                self.blocked_hosts.insert(host);
            }
        }
    }
}

fn media_host(url: &str) -> Option<String> {
    Url::parse(url).ok()?.host_str().map(str::to_owned)
}

/// One-byte range probe: 206/200 means the CDN is serving this host, 429/403
/// means it is throttling or blocking us and every mirror on the host is dead.
async fn probe_mp4(client: &reqwest::Client, mirror: &SourceMirror) -> bool {
    let mut request = client
        .get(&mirror.resolver_url)
        .header("Range", "bytes=0-0");
    for (name, value) in &mirror.headers {
        request = request.header(name.as_str(), value);
    }
    let Ok(response) = request.send().await else {
        return true; // network hiccup should not discard an otherwise valid source
    };
    response.status().is_success()
        || response.status() == reqwest::StatusCode::RANGE_NOT_SATISFIABLE
}

fn allowed_manifest(url: &str) -> bool {
    allowed_media(url)
        && url
            .to_ascii_lowercase()
            .split(['?', '#'])
            .next()
            .is_some_and(|p| p.ends_with(".mpd"))
}

fn allowed_media(url: &str) -> bool {
    Url::parse(url).is_ok_and(|u| {
        u.scheme() == "https"
            && u.port().is_none()
            && u.host_str()
                .is_some_and(|h| h.ends_with(".hakunaymatata.com"))
            && {
                let path = u.path().to_ascii_lowercase();
                path.ends_with(".mpd") || path.ends_with(".mp4")
            }
    })
}

async fn read_manifest(client: &reqwest::Client, mirror: &SourceMirror) -> (Option<u64>, Vec<u64>) {
    let mut request = client.get(&mirror.resolver_url);
    for (name, value) in &mirror.headers {
        request = request.header(name.as_str(), value);
    }
    let Ok(mut response) = request.send().await else {
        return (None, Vec::new());
    };
    if !response.status().is_success() {
        return (None, Vec::new());
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.ok().flatten() {
        if bytes.len() + chunk.len() > 1024 * 1024 {
            return (None, Vec::new());
        }
        bytes.extend_from_slice(&chunk);
    }
    let Ok(xml) = std::str::from_utf8(&bytes) else {
        return (None, Vec::new());
    };
    (presentation_seconds(xml), representation_heights(xml))
}

fn representation_heights(xml: &str) -> Vec<u64> {
    let Ok(doc) = roxmltree::Document::parse_with_options(
        xml,
        roxmltree::ParsingOptions {
            nodes_limit: 25000,
            ..Default::default()
        },
    ) else {
        return Vec::new();
    };
    let mut heights = Vec::new();
    for node in doc
        .descendants()
        .filter(|n| n.has_tag_name("Representation"))
    {
        if let Some(height) = node
            .attribute("height")
            .and_then(|value| value.parse::<u64>().ok())
            && !heights.contains(&height)
        {
            heights.push(height);
        }
    }
    heights
}

// Static DASH uses ISO 8601 durations. Unsupported or missing values are unknown.
fn presentation_seconds(xml: &str) -> Option<u64> {
    let doc = roxmltree::Document::parse_with_options(
        xml,
        roxmltree::ParsingOptions {
            nodes_limit: 25000,
            ..Default::default()
        },
    )
    .ok()?;
    let root = doc.root_element();
    if root.tag_name().name() != "MPD" || root.attribute("type") == Some("dynamic") {
        return None;
    }
    let mut rest = root
        .attribute("mediaPresentationDuration")?
        .strip_prefix('P')?;
    let mut total = 0u64;
    if let Some((days, tail)) = rest.split_once('D') {
        total = days.parse::<u64>().ok()?.checked_mul(86400)?;
        rest = tail;
    }
    if !rest.is_empty() {
        rest = rest.strip_prefix('T')?;
        if rest.is_empty() {
            return None;
        }
        for (unit, factor) in [('H', 3600), ('M', 60), ('S', 1)] {
            if let Some((value, tail)) = rest.split_once(unit) {
                let integer = if unit == 'S'
                    && let Some((whole, fraction)) = value.split_once('.')
                {
                    if fraction.is_empty() || !fraction.bytes().all(|b| b.is_ascii_digit()) {
                        return None;
                    }
                    whole
                } else {
                    value
                };
                total = total.checked_add(integer.parse::<u64>().ok()?.checked_mul(factor)?)?;
                rest = tail;
            }
        }
    }
    (rest.is_empty() && total > 0).then_some(total)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn release(url: &str) -> Release {
        adapt::moviebox_resource_item_to_release(&json!({"resourceLink":url,"se":3,"ep":3}))
    }

    #[test]
    fn rejects_all_advertised_heights_of_one_preview() {
        let json = json!({"streams":[{"url":"https://cdn.test/preview/index.mpd","duration":900,"resolutions":"1080,720,480"}]});
        let mut evidence = Evidence::default();
        evidence.streams(&json);
        let releases = adapt::moviebox_play_info_json_to_releases(&json, 3, 3, "test");
        assert_eq!(releases.len(), 3);
        assert!(releases.iter().all(|r| !evidence.usable(r)));
        assert!(evidence.usable(&release("https://cdn.test/full?sign=/preview/")));
    }

    #[test]
    fn compares_only_the_requested_episode_and_accepts_real_short_episodes() {
        let mut evidence = Evidence::default();
        evidence.listing(
            &json!({"list":[{"se":3,"ep":4,"duration":7200},{"se":"3","ep":"3","duration":"900"}]}),
            3,
            3,
        );
        let r = release("https://cdn.test/video.mp4");
        evidence.streams(&json!({"streams":[{"url":r.direct_url(),"duration":900}]}));
        assert!(evidence.measured(&r) && evidence.usable(&r));
        evidence.details(&json!({"duration":9000,"resourceDetectors":[{"resolutionList":[{"se":3,"ep":3,"duration":1200}]}]}),3,3);
        assert!(evidence.usable(&r)); // exactly 75%
        evidence.listing(&json!({"list":[{"se":3,"ep":3,"duration":3600}]}), 3, 3);
        assert!(!evidence.usable(&r));
    }

    #[test]
    fn rejects_short_unmarked_website_file_and_preserves_full_headers() {
        let json = json!({"data":{"streams":[
            {"url":"https://cdn.test/clip.mp4","duration":901,"resolution":1080},
            {"url":"https://cdn.test/full.mp4","duration":3300,"resolution":720},
            {"url":"https://cdn.test/unknown.mp4","resolution":480}
        ]}});
        let mut evidence = Evidence::default();
        evidence.streams(&json);
        let files = adapt::moviebox_h5_play_to_releases(&json, 3, 3, "test");
        assert!(!evidence.usable(&files[0]));
        assert!(evidence.usable(&files[1]) && evidence.measured(&files[1]));
        assert!(
            files[1].mirrors[0]
                .headers
                .contains(&("User-Agent".into(), "test".into()))
        );
        assert!(evidence.usable(&files[2]) && !evidence.measured(&files[2]));
    }

    #[test]
    fn reads_static_mpd_and_handles_missing_or_invalid_durations() {
        for (iso, expected) in [
            ("PT15M", Some(900)),
            ("PT900S", Some(900)),
            ("P1DT1H2M3.45S", Some(90123)),
            ("PT0S", None),
            ("PTxM", None),
            ("PT18446744073709551615H", None),
        ] {
            assert_eq!(
                presentation_seconds(&format!(
                    r#"<MPD xmlns="urn:mpeg:dash:schema:mpd:2011" mediaPresentationDuration="{iso}"/>"#
                )),
                expected
            );
        }
        assert_eq!(presentation_seconds("<MPD/>"), None);
        assert_eq!(presentation_seconds("<MPD"), None);
        assert_eq!(
            presentation_seconds(r#"<MPD type="dynamic" mediaPresentationDuration="PT900S"/>"#),
            None
        );
    }

    #[test]
    fn probe_only_contacts_moviebox_https_manifests() {
        assert!(allowed_manifest("https://a.hakunaymatata.com/a.mpd?sign=x"));
        for link in [
            "https://127.0.0.1/a.mpd",
            "https://a.hakunaymatata.com.other.test/a.mpd",
            "http://a.hakunaymatata.com/a.mpd",
            "https://a.hakunaymatata.com/a.mp4",
        ] {
            assert!(!allowed_manifest(link));
        }
    }

    #[test]
    fn reads_actual_dash_representation_heights() {
        let xml = r#"<MPD><Period><AdaptationSet><Representation height="480"/>
        <Representation height="480"/><Representation height="720"/>
        </AdaptationSet></Period></MPD>"#;
        assert_eq!(representation_heights(xml), vec![480, 720]);
        assert!(representation_heights("<MPD/>").is_empty());
    }

    #[test]
    fn blocked_host_drops_every_mirror_on_it() {
        let fast = release("https://bcdnxw.hakunaymatata.com/full.mp4?sign=1");
        let other = release("https://bcdnt.hakunaymatata.com/full.mp4?sign=2");
        let mut evidence = Evidence::default();
        evidence
            .blocked_hosts
            .insert("bcdnxw.hakunaymatata.com".into());
        assert!(!evidence.usable(&fast));
        assert!(evidence.usable(&other));
    }

    #[test]
    fn probe_only_allows_moviebox_https_media() {
        assert!(allowed_media(
            "https://bcdnxw.hakunaymatata.com/a.mp4?sign=x"
        ));
        assert!(allowed_media(
            "https://bcdnt.hakunaymatata.com/a.mpd?sign=x"
        ));
        for link in [
            "http://bcdnxw.hakunaymatata.com/a.mp4",
            "https://bcdnxw.hakunaymatata.com.evil.test/a.mp4",
            "https://example.com/a.mp4",
            "https://bcdnxw.hakunaymatata.com/a.m3u8",
        ] {
            assert!(!allowed_media(link));
        }
    }
}
