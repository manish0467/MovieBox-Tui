use crate::providers::models::{
    AudioTrackOption, CatalogItem, Episode, MediaDetails, MediaType, ProviderError, ProviderKind,
    ProviderMediaId, Release, Season, SourceMirror, SubtitleOption,
};
use base64::Engine;
use serde_json::Value;
pub fn captions_json_to_options(payload: &serde_json::Value) -> Vec<SubtitleOption> {
    let Some(captions) = payload
        .get("extCaptions")
        .or_else(|| payload.get("data").and_then(|d| d.get("extCaptions")))
        .and_then(|c| c.as_array())
    else {
        return Vec::new();
    };
    let mut seen_urls = std::collections::HashSet::new();
    captions
        .iter()
        .filter_map(|cap| {
            let url = cap.get("url").and_then(|u| u.as_str())?;
            if url.is_empty() || url.contains("aa348f2541d13ffe") {
                return None;
            }
            let size = cap
                .get("size")
                .and_then(|s| {
                    if let Some(n) = s.as_u64() {
                        Some(n)
                    } else if let Some(n) = s.as_i64() {
                        Some(n as u64)
                    } else {
                        s.as_str().and_then(|str_val| str_val.parse::<u64>().ok())
                    }
                })
                .unwrap_or(0);
            if size > 0 && size <= 50 {
                return None;
            }
            let raw_name = cap
                .get("lanName")
                .and_then(|n| n.as_str())
                .filter(|s| !s.trim().is_empty())
                .or_else(|| cap.get("lan").and_then(|l| l.as_str()))
                .unwrap_or("Unknown");
            if raw_name.eq_ignore_ascii_case("in") && (size == 0 || size <= 100) {
                return None;
            }
            if !seen_urls.insert(url.to_string()) {
                return None;
            }
            Some(SubtitleOption {
                name: raw_name.to_string(),
                url: url.to_string(),
            })
        })
        .collect()
}

pub fn moviebox_subject_json_to_catalog_item(s: &serde_json::Value) -> Option<CatalogItem> {
    let id_str = s.get("subjectId").or_else(|| s.get("id")).and_then(|v| {
        if let Some(num) = v.as_i64() {
            Some(num.to_string())
        } else {
            v.as_str().map(|str_val| str_val.to_string())
        }
    })?;

    if id_str.is_empty() {
        return None;
    }

    let title = s
        .get("title")
        .or_else(|| s.get("name"))
        .and_then(|t| t.as_str())
        .unwrap_or("Unknown")
        .to_string();

    let stype = s
        .get("subjectType")
        .or_else(|| s.get("stype"))
        .and_then(|st| st.as_i64())
        .unwrap_or(1);

    let media_type = if stype == 2 {
        MediaType::Series
    } else {
        MediaType::Movie
    };

    let year = s
        .get("releaseDate")
        .or_else(|| s.get("year"))
        .or_else(|| s.get("releaseInfo"))
        .and_then(|y| y.as_str())
        .map(crate::providers::models::extract_4digit_year)
        .filter(|y| !y.is_empty());

    let poster_url = s
        .get("cover")
        .and_then(|c| c.get("url"))
        .or_else(|| s.get("coverUrl"))
        .or_else(|| s.get("poster"))
        .or_else(|| s.get("pic"))
        .and_then(|u| u.as_str())
        .map(|u| u.to_string());

    let season_count = s
        .get("season")
        .and_then(|sc| sc.as_u64())
        .map(|sc| sc as usize);

    Some(CatalogItem {
        id: ProviderMediaId {
            provider: ProviderKind::MovieBox,
            value: id_str,
        },
        title,
        media_type,
        year,
        poster_url,
        season_count,
    })
}

pub fn moviebox_search_json_to_catalog(payload: &serde_json::Value) -> Vec<CatalogItem> {
    let mut items = Vec::new();
    let subjects = payload
        .get("data")
        .and_then(|d| d.get("results"))
        .or_else(|| payload.get("results"))
        .and_then(|r| r.as_array())
        .and_then(|arr| arr.first())
        .and_then(|first| first.get("subjects"))
        .and_then(|s| s.as_array());

    let subjects_slice = match subjects {
        Some(s) => s.as_slice(),
        None => {
            if let Some(list) = payload
                .get("data")
                .and_then(|d| d.get("list"))
                .or_else(|| payload.get("list"))
                .and_then(|l| l.as_array())
            {
                list.as_slice()
            } else {
                &[]
            }
        }
    };

    for s in subjects_slice {
        if let Some(item) = moviebox_subject_json_to_catalog_item(s) {
            items.push(item);
        }
    }

    items
}

pub fn moviebox_homepage_json_to_catalog(
    payload: &serde_json::Value,
) -> (
    Vec<CatalogItem>,
    std::collections::HashMap<String, crate::models::BrowseMetrics>,
) {
    let mut items = Vec::new();
    let mut metrics_map = std::collections::HashMap::new();
    let mut seen_ids = std::collections::HashSet::new();

    let groups = payload
        .get("items")
        .and_then(|i| i.as_array())
        .or_else(|| payload.as_array());

    if let Some(groups_arr) = groups {
        for group in groups_arr {
            let mut group_subjects = Vec::new();
            if let Some(banner) = group
                .get("banner")
                .and_then(|b| b.get("banners"))
                .and_then(|b| b.as_array())
            {
                for b_item in banner {
                    if let Some(subject) = b_item.get("subject") {
                        group_subjects.push(subject);
                    }
                }
            }
            if let Some(custom_data) = group
                .get("customData")
                .and_then(|c| c.get("items"))
                .and_then(|i| i.as_array())
            {
                for c_item in custom_data {
                    if let Some(subject) = c_item.get("subject") {
                        group_subjects.push(subject);
                    }
                }
            }
            if let Some(subjects) = group.get("subjects").and_then(|s| s.as_array()) {
                for s in subjects {
                    group_subjects.push(s);
                }
            }

            for (index, subject_val) in group_subjects.into_iter().enumerate() {
                if let Some(catalog_item) = moviebox_subject_json_to_catalog_item(subject_val) {
                    let id = catalog_item.id.value.clone();
                    if seen_ids.insert(id.clone()) {
                        let mut metric = crate::service::extract_browse_metrics(subject_val);
                        if metric.trending.is_none() {
                            metric.trending = Some((1000 - index.min(999)) as f64);
                        }
                        metrics_map.insert(id, metric);
                        items.push(catalog_item);
                    }
                }
            }
        }
    }

    (items, metrics_map)
}

pub fn moviebox_suggest_json_to_strings(payload: &serde_json::Value) -> Vec<String> {
    let items = moviebox_search_json_to_catalog(payload);
    items.into_iter().map(|item| item.title).collect()
}

pub fn moviebox_details_json_to_media_details(
    payload: &serde_json::Value,
) -> Result<MediaDetails, ProviderError> {
    let subject = payload
        .get("data")
        .and_then(|d| d.get("subject"))
        .or_else(|| payload.get("subject"))
        .unwrap_or(payload);

    let id_str = subject
        .get("subjectId")
        .or_else(|| subject.get("id"))
        .and_then(|v| {
            if let Some(num) = v.as_i64() {
                Some(num.to_string())
            } else {
                v.as_str().map(|str_val| str_val.to_string())
            }
        })
        .ok_or(ProviderError::NotFound)?;

    let title = subject
        .get("title")
        .and_then(|t| t.as_str())
        .unwrap_or("Unknown")
        .to_string();

    let stype = subject
        .get("subjectType")
        .or_else(|| subject.get("stype"))
        .and_then(|st| st.as_i64())
        .unwrap_or(1);

    let media_type = if stype == 2 {
        MediaType::Series
    } else {
        MediaType::Movie
    };

    let year = subject
        .get("releaseDate")
        .or_else(|| subject.get("year"))
        .and_then(|y| y.as_str())
        .map(crate::providers::models::extract_4digit_year)
        .filter(|y| !y.is_empty());

    let description = subject
        .get("description")
        .or_else(|| subject.get("intro"))
        .and_then(|d| d.as_str())
        .map(|d| d.to_string());

    let tagline = subject
        .get("tagline")
        .and_then(|t| t.as_str())
        .map(|t| t.to_string());

    let imdb_rating = subject
        .get("imdbRatingValue")
        .or_else(|| subject.get("rating"))
        .and_then(|r| {
            if let Some(n) = r.as_f64() {
                Some(format!("{:.1}", n))
            } else {
                r.as_str().map(|s| s.to_string())
            }
        });

    let director = subject
        .get("director")
        .and_then(|d| d.as_str())
        .map(|d| d.to_string());

    let stars = subject
        .get("stars")
        .and_then(|s| s.as_str())
        .map(|s| s.to_string());

    let prints = subject
        .get("prints")
        .and_then(|p| p.as_str())
        .map(|p| p.to_string());

    let audios = subject
        .get("audios")
        .and_then(|a| a.as_str())
        .map(|a| a.to_string());

    let poster_url = subject
        .get("cover")
        .and_then(|c| c.get("url"))
        .or_else(|| subject.get("coverUrl"))
        .and_then(|u| u.as_str())
        .map(|u| u.to_string());

    let duration = subject.get("duration").and_then(|d| {
        if let Some(n) = d.as_u64() {
            if n > 0 {
                Some(format!("{}m", n / 60))
            } else {
                None
            }
        } else {
            d.as_str()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty() && s != "0m" && s != "0")
        }
    });

    let genres = subject
        .get("genre")
        .or_else(|| subject.get("genres"))
        .and_then(|g| g.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(|s| s.to_string()))
                .collect()
        })
        .unwrap_or_default();

    let mut seasons = Vec::new();
    if let Some(seasons_arr) = subject
        .get("seasons")
        .and_then(|s| s.get("seasons").or(Some(s)))
        .and_then(|s| s.as_array())
    {
        for s in seasons_arr {
            let se_num = s.get("se").and_then(|v| v.as_u64()).unwrap_or(1) as usize;
            let mut episodes = Vec::new();
            if let Some(eps) = s.get("episodeNumbers").and_then(|e| e.as_array()) {
                for ep in eps {
                    if let Some(ep_num) = ep.as_u64() {
                        episodes.push(Episode {
                            season: se_num,
                            number: ep_num as usize,
                            title: None,
                            overview: None,
                        });
                    }
                }
            } else if let Some(max_ep) = s.get("maxEp").and_then(|m| m.as_u64()) {
                for ep_num in 1..=max_ep as usize {
                    episodes.push(Episode {
                        season: se_num,
                        number: ep_num,
                        title: None,
                        overview: None,
                    });
                }
            }
            seasons.push(Season {
                number: se_num,
                episodes,
            });
        }
    }

    let mut dubs = Vec::new();
    if let Some(dubs_arr) = subject.get("dubs").and_then(|d| d.as_array()) {
        for d in dubs_arr {
            let subject_id = d
                .get("subjectId")
                .or_else(|| d.get("id"))
                .and_then(|v| {
                    if let Some(num) = v.as_i64() {
                        Some(num.to_string())
                    } else {
                        v.as_str().map(|str_val| str_val.to_string())
                    }
                })
                .unwrap_or_default();
            let language = d
                .get("lanName")
                .or_else(|| d.get("language"))
                .or_else(|| d.get("lang"))
                .and_then(|l| l.as_str())
                .unwrap_or("Unknown")
                .to_string();
            let label = d
                .get("title")
                .or_else(|| d.get("name"))
                .or_else(|| d.get("lanName"))
                .and_then(|l| l.as_str())
                .unwrap_or(&language)
                .to_string();
            dubs.push(AudioTrackOption {
                subject_id,
                language,
                label,
            });
        }
    }

    Ok(MediaDetails {
        id: ProviderMediaId {
            provider: ProviderKind::MovieBox,
            value: id_str,
        },
        title,
        media_type,
        year,
        description,
        tagline,
        imdb_rating,
        director,
        stars,
        prints,
        audios,
        poster_url,
        duration,
        genres,
        seasons,
        dubs,
    })
}

pub fn is_deprecation_notice_url(url: &str) -> bool {
    is_trailer_or_notice_url(url)
}

/// Detects the placeholder clip that upstream now returns in place of a
/// stream.
///
/// As of 2026-10 the `play-info` endpoint answers with the site trailer
/// (a ~23 second MP4) instead of the actual media, and the `resource`
/// endpoint points `resourceLink` at the very same file. Those URLs must
/// never be offered as playable mirrors.
///
/// The trailer lives on `macdn.aoneroom.com` under `/other/<date>/<hash>.mp4`
/// and is byte-identical for every title, so the host+path heuristic is
/// enough to recognise it. Real media is served from the `*.hakunaymatata.com`
/// CDN with a `?sign=<token>&t=<expiry>` query.
pub fn is_trailer_or_notice_url(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    lower.contains("1c7de0bd3393702d9191801f15f88f8d")
        || lower.contains("9a0461bc39da389663bf3dbb17091d3f")
        || lower.contains("b164fbfb4347792950bdfbfb563d39d9")
        || lower.contains("/notice.mp4")
        || (lower.contains("macdn.aoneroom.com") && lower.contains("/other/"))
}

/// Parses the `resourceDetectors` block of a subject-details payload into
/// releases.
///
/// The details endpoint keeps exposing the real media even while `play-info`
/// only returns the trailer. Every detector holds a `resolutionList` whose
/// entries carry a signed CDN link (`?sign=<token>&t=<expiry>`), the real
/// file size, duration and codec, so a release built from it is playable
/// where a `play-info` release is not.
///
/// The CDN expects the MovieBox app user agent and rejects a `Referer`
/// header, so every mirror carries the user agent only.
pub fn moviebox_detector_json_to_releases(
    payload: &serde_json::Value,
    season: usize,
    episode: usize,
    user_agent: &str,
) -> Vec<Release> {
    let data = payload.get("data").unwrap_or(payload);
    let Some(detectors) = data.get("resourceDetectors").and_then(|d| d.as_array()) else {
        return Vec::new();
    };
    let subject_title = data.get("title").and_then(|t| t.as_str()).unwrap_or("");

    let mut releases = Vec::new();

    for detector in detectors {
        let detector_codec = detector
            .get("codecName")
            .and_then(|c| c.as_str())
            .filter(|c| !c.trim().is_empty())
            .map(|s| s.to_string());
        let detector_source = detector
            .get("source")
            .and_then(|s| s.as_str())
            .unwrap_or("MovieBox")
            .to_string();
        let detector_uploader = detector
            .get("uploadBy")
            .and_then(|u| u.as_str())
            .unwrap_or("Direct")
            .to_string();

        let single_entry;
        let entries: &[serde_json::Value] = match detector
            .get("resolutionList")
            .and_then(|r| r.as_array())
            .filter(|list| !list.is_empty())
        {
            Some(list) => list.as_slice(),
            None => {
                // Some detectors carry a single file (`downloadUrl` + `firstSize`)
                // without a `resolutionList`.
                let Some(download_url) = detector
                    .get("downloadUrl")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                else {
                    continue;
                };
                let source_link = detector
                    .get("resourceLink")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                let mut synthetic = serde_json::json!({
                    "title": subject_title,
                    "resourceLink": download_url,
                    "se": 0,
                    "ep": 0,
                });
                for (from, to) in [
                    ("firstSize", "size"),
                    ("codecName", "codecName"),
                    ("resourceId", "resourceId"),
                    ("uploadBy", "uploadBy"),
                ] {
                    if let Some(value) = detector.get(from) {
                        synthetic[to] = value.clone();
                    }
                }
                if let Some(res) = resolution_from_source_link(source_link) {
                    synthetic["resolution"] = res.into();
                }
                single_entry = [synthetic];
                &single_entry
            }
        };

        for entry in entries {
            let entry_se = entry
                .get("se")
                .and_then(|v| v.as_u64())
                .map(|n| n as usize)
                .or_else(|| {
                    entry
                        .get("se")
                        .and_then(|v| v.as_str())
                        .and_then(|s| s.parse().ok())
                });
            let entry_ep = entry
                .get("ep")
                .and_then(|v| v.as_u64())
                .map(|n| n as usize)
                .or_else(|| {
                    entry
                        .get("ep")
                        .and_then(|v| v.as_str())
                        .and_then(|s| s.parse().ok())
                });

            // A request for a specific episode must not pick up the links of
            // another one. Movie subjects report `se = 0` / `ep = 0`.
            if season != 0 || episode != 0 {
                let matches = entry_se.map(|s| s == season).unwrap_or(true)
                    && entry_ep.map(|e| e == episode).unwrap_or(true);
                if !matches {
                    continue;
                }
            }

            let Some(link) = entry
                .get("resourceLink")
                .or_else(|| entry.get("url"))
                .and_then(|l| l.as_str())
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
                .filter(|s| !is_trailer_or_notice_url(s))
            else {
                continue;
            };

            let resolution = entry.get("resolution").and_then(|r| {
                if let Some(n) = r.as_u64() {
                    Some(format!("{n}p"))
                } else if let Some(n) = r.as_i64() {
                    Some(format!("{n}p"))
                } else {
                    r.as_str()
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty())
                }
            });

            let codec = entry
                .get("codecName")
                .and_then(|c| c.as_str())
                .filter(|c| !c.trim().is_empty())
                .map(|s| s.to_string())
                .or_else(|| detector_codec.clone());

            let size_bytes = entry.get("size").and_then(|s| {
                if let Some(n) = s.as_u64() {
                    Some(n)
                } else if let Some(n) = s.as_i64() {
                    Some(n as u64)
                } else if let Some(str_val) = s.as_str() {
                    str_val.parse::<u64>().ok()
                } else {
                    None
                }
            });

            let title = entry
                .get("title")
                .and_then(|t| t.as_str())
                .map(|t| t.trim())
                .filter(|t| !t.is_empty());
            let filename = match title {
                Some(t) => t.to_string(),
                None => {
                    let uploader = entry
                        .get("uploadBy")
                        .and_then(|u| u.as_str())
                        .unwrap_or(&detector_uploader);
                    match &resolution {
                        Some(res) => format!("{uploader} {res}"),
                        None => uploader.to_string(),
                    }
                }
            };

            let language = entry
                .get("language")
                .or_else(|| entry.get("lanName"))
                .and_then(|l| l.as_str())
                .map(|s| s.to_string());

            let resource_id = entry
                .get("resourceId")
                .or_else(|| entry.get("id"))
                .and_then(|v| {
                    if let Some(num) = v.as_i64() {
                        Some(num.to_string())
                    } else if let Some(num) = v.as_u64() {
                        Some(num.to_string())
                    } else {
                        v.as_str().map(|s| s.to_string())
                    }
                });

            let label = entry
                .get("uploadBy")
                .and_then(|u| u.as_str())
                .filter(|u| !u.trim().is_empty())
                .unwrap_or(&detector_uploader)
                .to_string();
            let label = if label.trim().is_empty() {
                detector_source.clone()
            } else {
                label
            };

            releases.push(Release {
                provider: ProviderKind::MovieBox,
                filename,
                quality: resolution,
                codec,
                language,
                size_bytes,
                season: entry_se,
                episode: entry_ep,
                mirrors: vec![SourceMirror {
                    label,
                    resolver_url: link.to_string(),
                    headers: vec![("User-Agent".to_string(), user_agent.to_string())],
                    direct_file: true,
                }],
                resource_id,
            });
        }
    }

    releases.sort_by(|left, right| {
        right
            .resolution_u64()
            .cmp(&left.resolution_u64())
            .then_with(|| right.size_bytes.cmp(&left.size_bytes))
    });

    releases
}

/// Reads the resolution from a source page link such as `.../Inception-480P-h265`.
fn resolution_from_source_link(link: &str) -> Option<u64> {
    let upper = link.to_ascii_uppercase();
    let bytes = upper.as_bytes();
    upper.match_indices('P').find_map(|(idx, _)| {
        let start = bytes[..idx]
            .iter()
            .rposition(|b| !b.is_ascii_digit())
            .map_or(0, |pos| pos + 1);
        let digits = &upper[start..idx];
        (3..=4)
            .contains(&digits.len())
            .then(|| digits.parse().ok())
            .flatten()
    })
}

/// Legacy fallback for H5 payloads without a page identifier.
pub const MOVIEBOX_H5_STREAM_REFERER: &str = "https://officialmoviebox.com/";

/// Extracts the H5 detail slug from a subject-details payload.
///
/// The details endpoint exposes `detailUrl` such as
/// `https://movie-box.co/detail/breaking-bad-ej6Bp0MCAo7`; the H5 play
/// endpoint wants that last segment in its `Referer`.
pub fn moviebox_detail_slug(payload: &serde_json::Value) -> Option<String> {
    let data = payload.get("data").unwrap_or(payload);
    ["detailUrl", "detailPath"]
        .iter()
        .find_map(|key| {
            let raw = data.get(*key)?.as_str()?.trim();
            if raw.is_empty() {
                return None;
            }
            let path = raw.split(['?', '#']).next().unwrap_or(raw);
            let slug = path.trim_end_matches('/').rsplit('/').next()?.trim();
            (!slug.is_empty()).then(|| slug.to_string())
        })
        .or_else(|| {
            let id = data.get("subjectId")?;
            match id {
                serde_json::Value::String(text) => moviebox_subject_slug(text),
                _ => moviebox_subject_slug(&id.as_u64()?.to_string()),
            }
        })
}

/// Public short detail paths encode the decimal subject ID in base 62,
/// least significant digit first (see Morphe WebsiteFiles.computeDetailUrl).
pub(super) fn moviebox_subject_slug(id: &str) -> Option<String> {
    const DIGITS: &[u8; 62] = b"0123456789abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ";
    if !id.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let mut value = id.parse::<i64>().ok()?;
    let mut slug = String::with_capacity(11);
    while value > 0 {
        slug.push(char::from(DIGITS[(value % 62) as usize]));
        value /= 62;
    }
    (!slug.is_empty()).then_some(slug)
}

/// Detects the upgrade-notice answer the H5 player returns when the title is
/// withheld. The URL may appear plain or JSON-escaped (`aoneroom.com\/other\/`).
pub fn is_upgrade_notice_payload(payload: &Value) -> bool {
    let data = payload.get("data").unwrap_or(payload);
    let text = data.to_string();
    text.contains("aoneroom.com/other/")
        || text.contains("aoneroom.com\\/other\\/")
        || text.contains("aoneroom.com\\\\/other\\\\/")
}

/// Detects a short preview URL by a `/preview/` path segment, ignoring the
/// query string and hostname (e.g. `?next=/preview/` is not a preview).
pub fn is_preview_url(link: &str) -> bool {
    url::Url::parse(link).ok().is_some_and(|parsed| {
        parsed
            .path_segments()
            .is_some_and(|mut parts| parts.any(|part| part.eq_ignore_ascii_case("preview")))
    })
}

/// Parses the MovieBox TV BFF `play-info/v2` response into releases.
///
/// The TV backend returns full-length direct MP4s under `data.resources[]`
/// when the mobile API withholds links or serves a 15-minute `/preview/` clip.
/// Its CDN answers `429` when sent a `Referer`, so mirrors carry the app user
/// agent only. Several advertised heights can share one MP4; deduplicating by
/// path keeps the lowest truthful height for that file.
pub fn moviebox_tv_play_info_to_releases(
    payload: &serde_json::Value,
    season: usize,
    episode: usize,
    user_agent: &str,
) -> Vec<Release> {
    let data = payload.get("data").unwrap_or(payload);
    let Some(resources) = data.get("resources").and_then(|r| r.as_array()) else {
        return Vec::new();
    };
    let title = data
        .get("title")
        .and_then(|value| value.as_str())
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or("MovieBox TV");

    let mut by_height = std::collections::BTreeMap::new();
    for row in resources {
        let Some(url) = row
            .get("url")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|url| !url.is_empty())
            .filter(|url| !is_preview_url(url) && !is_trailer_or_notice_url(url))
        else {
            continue;
        };
        if (season != 0 || episode != 0)
            && row
                .get("se")
                .and_then(Value::as_u64)
                .is_some_and(|se| se != season as u64)
        {
            continue;
        }
        if (season != 0 || episode != 0)
            && row
                .get("ep")
                .and_then(Value::as_u64)
                .is_some_and(|ep| ep != episode as u64)
        {
            continue;
        }
        let height = row
            .get("resolution")
            .and_then(Value::as_str)
            .and_then(|text| {
                let digits = text.trim().trim_end_matches(['p', 'P']);
                (digits.len() == 3 || digits.len() == 4)
                    .then(|| digits.parse::<u64>().ok())
                    .flatten()
            });
        let Some(height) = height else { continue };
        let duration = row
            .get("duration")
            .and_then(Value::as_u64)
            .unwrap_or_default();
        let entry = by_height.entry(height).or_insert((duration, row, url));
        if duration > entry.0 {
            *entry = (duration, row, url);
        }
    }

    let mut by_path: std::collections::BTreeMap<String, (u64, Release)> =
        std::collections::BTreeMap::new();
    for (height, (duration, row, url)) in by_height {
        let path = url.split(['?', '#']).next().unwrap_or(url).to_owned();
        if by_path
            .get(&path)
            .is_some_and(|(longest, _)| duration <= *longest)
        {
            continue;
        }
        let resource_id = row.get("resourceId").and_then(|value| {
            if let Some(number) = value.as_i64() {
                Some(number.to_string())
            } else if let Some(number) = value.as_u64() {
                Some(number.to_string())
            } else {
                value.as_str().map(str::to_owned)
            }
        });
        let codec = row
            .get("codec")
            .or_else(|| row.get("codecName"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_owned);
        let quality = format!("{height}p");
        let filename = if season > 0 || episode > 0 {
            format!("{title} S{season:02}E{episode:02} {quality} ({duration}s)")
        } else {
            format!("{title} {quality} ({duration}s)")
        };
        let release = Release {
            provider: ProviderKind::MovieBox,
            filename,
            quality: Some(quality),
            codec,
            language: None,
            size_bytes: None,
            season: Some(season),
            episode: Some(episode),
            mirrors: vec![SourceMirror {
                label: "MovieBox TV".to_string(),
                resolver_url: url.to_owned(),
                headers: vec![("User-Agent".to_string(), user_agent.to_string())],
                direct_file: true,
            }],
            resource_id,
        };
        by_path.insert(path, (duration, release));
    }
    let mut releases: Vec<Release> = by_path.into_values().map(|(_, release)| release).collect();
    releases.sort_by(|left, right| {
        right
            .resolution_u64()
            .cmp(&left.resolution_u64())
            .then_with(|| right.filename.cmp(&left.filename))
    });
    releases
}

/// Parses the H5 web play response into releases.
///
/// The H5 endpoint is the only source of real series links: the mobile
/// `play-info` endpoint returns the site trailer, and the series detector has
/// an empty `resolutionList`. Its `streams[]` entries carry the same signed
/// `*.hakunaymatata.com` MP4s, with a per-resolution URL, size, codec and an
/// `id` that doubles as the resource id.
pub fn moviebox_h5_play_to_releases(
    payload: &serde_json::Value,
    season: usize,
    episode: usize,
    user_agent: &str,
) -> Vec<Release> {
    let data = payload.get("data").unwrap_or(payload);
    if is_upgrade_notice_payload(payload) {
        return Vec::new();
    }
    let Some(streams) = data.get("streams").and_then(|s| s.as_array()) else {
        return Vec::new();
    };

    let referer = data
        .get("detailPath")
        .and_then(serde_json::Value::as_str)
        .filter(|s| {
            !s.is_empty()
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        })
        .map(super::client::h5_page)
        .unwrap_or_else(|| MOVIEBOX_H5_STREAM_REFERER.to_owned());

    let title = data
        .get("title")
        .and_then(|t| t.as_str())
        .map(str::trim)
        .filter(|t| !t.is_empty());

    let mut releases = Vec::new();
    for stream in streams {
        let Some(link) = stream
            .get("url")
            .and_then(|u| u.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .filter(|s| !is_trailer_or_notice_url(s) && !is_preview_url(s))
        else {
            continue;
        };

        let resolution = stream
            .get("resolutions")
            .or_else(|| stream.get("resolution"))
            .and_then(|value| {
                let raw = if let Some(text) = value.as_str() {
                    text.to_string()
                } else if let Some(number) = value.as_u64() {
                    number.to_string()
                } else {
                    value.as_i64()?.to_string()
                };
                let first = raw
                    .split(',')
                    .map(str::trim)
                    .find(|part| !part.is_empty())?;
                Some(if first.ends_with('p') || first.ends_with('P') {
                    first.to_string()
                } else {
                    format!("{first}p")
                })
            });

        let size_bytes = stream.get("size").and_then(|size| {
            if let Some(number) = size.as_u64() {
                Some(number)
            } else if let Some(number) = size.as_i64() {
                Some(number as u64)
            } else {
                size.as_str().and_then(|text| text.parse::<u64>().ok())
            }
        });

        let codec = stream
            .get("codecName")
            .or_else(|| stream.get("codec"))
            .and_then(|value| value.as_str())
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(|value| value.to_string());

        let language = stream
            .get("language")
            .or_else(|| stream.get("lanName"))
            .and_then(|value| value.as_str())
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(|value| value.to_string());

        let resource_id = stream
            .get("id")
            .or_else(|| stream.get("resourceId"))
            .and_then(|value| {
                if let Some(number) = value.as_i64() {
                    Some(number.to_string())
                } else if let Some(number) = value.as_u64() {
                    Some(number.to_string())
                } else {
                    value.as_str().map(|value| value.to_string())
                }
            });

        let quality_label = resolution.as_deref().unwrap_or("stream");
        let filename = if season > 0 || episode > 0 {
            format!(
                "{} S{season:02}E{episode:02} {quality_label}",
                title.unwrap_or("MovieBox")
            )
        } else {
            format!("{} {quality_label}", title.unwrap_or("MovieBox"))
        };

        releases.push(Release {
            provider: ProviderKind::MovieBox,
            filename,
            quality: resolution,
            codec,
            language,
            size_bytes,
            season: Some(season),
            episode: Some(episode),
            mirrors: vec![SourceMirror {
                label: "MovieBox H5".to_string(),
                resolver_url: link.to_string(),
                headers: vec![
                    ("Referer".to_string(), referer.clone()),
                    ("User-Agent".to_string(), user_agent.to_string()),
                ],
                direct_file: true,
            }],
            resource_id,
        });
    }

    releases.sort_by(|left, right| {
        right
            .resolution_u64()
            .cmp(&left.resolution_u64())
            .then_with(|| right.size_bytes.cmp(&left.size_bytes))
    });

    releases
}

pub fn moviebox_resource_item_to_release(item: &serde_json::Value) -> Release {
    if let Some(r) = item
        .get("_addon_release")
        .and_then(|val| serde_json::from_value::<Release>(val.clone()).ok())
    {
        return r;
    }

    let filename = item
        .get("fileName")
        .or_else(|| item.get("title"))
        .and_then(|v| v.as_str())
        .unwrap_or("Unknown Release")
        .to_string();

    let resolution = item.get("resolution").and_then(|r| {
        if let Some(n) = r.as_u64() {
            Some(format!("{n}p"))
        } else if let Some(n) = r.as_i64() {
            Some(format!("{n}p"))
        } else {
            r.as_str().map(|s| s.to_string())
        }
    });

    let codec = item
        .get("codecName")
        .or_else(|| item.get("codec"))
        .and_then(|c| c.as_str())
        .map(|s| s.to_string());

    let language = item
        .get("language")
        .or_else(|| item.get("lanName"))
        .and_then(|l| l.as_str())
        .map(|s| s.to_string());

    let size_bytes = item.get("size").and_then(|s| {
        if let Some(n) = s.as_u64() {
            Some(n)
        } else if let Some(n) = s.as_i64() {
            Some(n as u64)
        } else if let Some(str_val) = s.as_str() {
            str_val.parse::<u64>().ok()
        } else {
            None
        }
    });

    let season = item.get("se").and_then(|v| {
        if let Some(n) = v.as_u64() {
            Some(n as usize)
        } else if let Some(n) = v.as_i64() {
            Some(n as usize)
        } else {
            v.as_str().and_then(|s| s.parse().ok())
        }
    });

    let episode = item.get("ep").and_then(|v| {
        if let Some(n) = v.as_u64() {
            Some(n as usize)
        } else if let Some(n) = v.as_i64() {
            Some(n as usize)
        } else {
            v.as_str().and_then(|s| s.parse().ok())
        }
    });
    let resource_id = item
        .get("resourceId")
        .or_else(|| item.get("id"))
        .and_then(|v| {
            if let Some(num) = v.as_i64() {
                Some(num.to_string())
            } else if let Some(num) = v.as_u64() {
                Some(num.to_string())
            } else {
                v.as_str().map(|s| s.to_string())
            }
        });

    let mut mirrors = Vec::new();
    let resource_link = item
        .get("resourceLink")
        .or_else(|| item.get("url"))
        .and_then(|l| l.as_str())
        .filter(|s| !s.is_empty())
        .filter(|s| !is_deprecation_notice_url(s));
    if let Some(link) = resource_link {
        let label = item
            .get("uploadBy")
            .or_else(|| item.get("source"))
            .and_then(|u| u.as_str())
            .unwrap_or("Direct")
            .to_string();

        mirrors.push(SourceMirror {
            label,
            resolver_url: link.to_string(),
            headers: vec![],
            direct_file: false,
        });
    }

    Release {
        provider: ProviderKind::MovieBox,
        filename,
        quality: resolution,
        codec,
        language,
        size_bytes,
        season,
        episode,
        mirrors,
        resource_id,
    }
}

pub fn moviebox_resource_position_json_to_release(
    payload: &serde_json::Value,
    original: &Release,
    user_agent: &str,
) -> Option<Release> {
    let resource_id = original.resource_id.as_deref()?;
    let data = payload.get("data").unwrap_or(payload);
    let items = data.get("list")?.as_array()?;
    for item in items {
        let candidate = moviebox_resource_item_to_release(item);
        if candidate.resource_id.as_deref() != Some(resource_id)
            || candidate.season != original.season
            || candidate.episode != original.episode
        {
            continue;
        }
        let Some(url) = candidate.direct_url() else {
            continue;
        };
        let Ok(parsed) = url::Url::parse(url) else {
            continue;
        };
        if !matches!(parsed.scheme(), "http" | "https") {
            continue;
        }
        let mut release = original.clone();
        release.mirrors = candidate.mirrors;
        // The original size belongs to the placeholder clip, not the recovered file.
        if candidate.size_bytes.is_some() {
            release.size_bytes = candidate.size_bytes;
        }
        for mirror in &mut release.mirrors {
            mirror.direct_file = true;
            // Direct MP4s reject the DASH referer with HTTP 429.
            mirror.headers = vec![("User-Agent".to_string(), user_agent.to_string())];
        }
        return Some(release);
    }
    None
}

fn to_dash_mpd(url_str: &str) -> Option<String> {
    let base = url_str.trim_end_matches('*').trim_end_matches('/');
    if !base.is_empty()
        && (base.starts_with("http://") || base.starts_with("https://"))
        && base.contains("/dash/")
    {
        Some(format!("{base}/index.mpd"))
    } else {
        None
    }
}

fn decode_b64_padded(mut s: String) -> Option<Vec<u8>> {
    let padding = (4 - s.len() % 4) % 4;
    if padding > 0 {
        s.push_str(&"=".repeat(padding));
    }
    base64::engine::general_purpose::STANDARD
        .decode(s.as_bytes())
        .ok()
}

pub fn resolve_dash_manifest_from_policy(sign_cookie: &str) -> Option<String> {
    for part in sign_cookie.split(';') {
        let trimmed = part.trim();
        if let Some(idx) = trimmed.find("urlprefix=") {
            let prefix_part = &trimmed[idx + "urlprefix=".len()..];
            let b64_token = prefix_part.split(':').next().unwrap_or(prefix_part).trim();
            let normalized: String = b64_token
                .chars()
                .map(|c| match c {
                    '-' => '+',
                    '_' => '/',
                    other => other,
                })
                .collect();
            if let Some(decoded_bytes) = decode_b64_padded(normalized) {
                if let Ok(url_str) = String::from_utf8(decoded_bytes) {
                    if let Some(mpd) = to_dash_mpd(&url_str) {
                        return Some(mpd);
                    }
                }
            }
        }
        if let Some(policy_raw) = trimmed.strip_prefix("CloudFront-Policy=") {
            let policy_clean = policy_raw.trim();
            let normalized: String = policy_clean
                .chars()
                .map(|c| match c {
                    '-' => '+',
                    '_' => '=',
                    '~' => '/',
                    other => other,
                })
                .collect();

            let Some(decoded_bytes) = decode_b64_padded(normalized) else {
                continue;
            };

            let Ok(json) = serde_json::from_slice::<serde_json::Value>(&decoded_bytes) else {
                continue;
            };

            let Some(resource) = json
                .get("Statement")
                .and_then(|s| s.as_array())
                .and_then(|arr| arr.first())
                .and_then(|st| st.get("Resource"))
                .and_then(|r| r.as_str())
            else {
                continue;
            };

            if let Some(mpd) = to_dash_mpd(resource) {
                return Some(mpd);
            }
        }
    }
    None
}

pub fn moviebox_play_info_json_to_releases(
    payload: &serde_json::Value,
    season: usize,
    episode: usize,
    user_agent: &str,
) -> Vec<Release> {
    let data = payload.get("data").unwrap_or(payload);
    let raw_title_prefix = data
        .get("title")
        .and_then(|t| t.as_str())
        .unwrap_or("MovieBox Stream");
    let title_prefix = crate::providers::moviebox::title::clean_moviebox_title(raw_title_prefix);
    let Some(streams) = data.get("streams").and_then(|s| s.as_array()) else {
        return Vec::new();
    };

    let mut releases = Vec::new();

    for stream in streams {
        let stream_id = stream.get("id").and_then(|v| {
            if let Some(n) = v.as_i64() {
                Some(n.to_string())
            } else if let Some(n) = v.as_u64() {
                Some(n.to_string())
            } else {
                v.as_str().map(|s| s.to_string())
            }
        });
        let format_type = stream
            .get("format")
            .and_then(|f| f.as_str())
            .unwrap_or("MP4");
        let codec = stream
            .get("codecName")
            .or_else(|| stream.get("codec"))
            .and_then(|c| c.as_str())
            .map(|s| s.to_string());
        let size_bytes = stream.get("size").and_then(|s| {
            if let Some(n) = s.as_u64() {
                Some(n)
            } else if let Some(n) = s.as_i64() {
                Some(n as u64)
            } else if let Some(str_val) = s.as_str() {
                str_val.parse::<u64>().ok()
            } else {
                None
            }
        });

        let resolutions_str = stream
            .get("resolutions")
            .or_else(|| data.get("displayResolutions"))
            .and_then(|r| r.as_str())
            .unwrap_or("1080,720,480");

        let sign_cookie = stream
            .get("signCookie")
            .and_then(|c| c.as_str())
            .unwrap_or("");

        let stream_url = stream.get("url").and_then(|u| u.as_str()).unwrap_or("");

        let manifest_url = resolve_dash_manifest_from_policy(sign_cookie).or_else(|| {
            if is_deprecation_notice_url(stream_url) {
                None
            } else if stream_url.starts_with("http") {
                Some(stream_url.to_string())
            } else {
                None
            }
        });
        let Some(playable_url) = manifest_url else {
            continue;
        };

        let mut headers = vec![
            ("Referer".to_string(), super::STREAM_REFERER.to_string()),
            ("User-Agent".to_string(), user_agent.to_string()),
        ];
        if !sign_cookie.is_empty() {
            let clean_cookie = sign_cookie
                .trim_end_matches(';')
                .split(';')
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join("; ");
            headers.push(("Cookie".to_string(), clean_cookie));
        }
        let mut parsed_resolutions = resolutions_str
            .split(',')
            .filter_map(|s| s.trim().parse::<u32>().ok())
            .collect::<Vec<_>>();
        parsed_resolutions.sort_unstable_by(|a, b| b.cmp(a));
        parsed_resolutions.dedup();

        let res_list = if parsed_resolutions.is_empty() {
            vec![1080]
        } else {
            parsed_resolutions
        };

        let codec_disp = codec.as_deref().unwrap_or(format_type);

        let highest_res = res_list.first().copied().unwrap_or(1080) as f64;

        for res in res_list {
            let res_label = format!("{res}p");
            let filename = if season > 0 && episode > 0 {
                format!("{title_prefix} S{season:02}E{episode:02} {res_label} {codec_disp}")
            } else {
                format!("{title_prefix} {res_label} {codec_disp}")
            };

            let mirror = SourceMirror {
                label: format!("{res_label} {codec_disp}"),
                resolver_url: playable_url.clone(),
                headers: headers.clone(),
                direct_file: true,
            };

            let scaled_size = size_bytes.map(|total| {
                if (res as f64) >= highest_res || highest_res <= 0.0 {
                    total
                } else {
                    let scale = (res as f64 / highest_res).powf(1.6);
                    (total as f64 * scale.clamp(0.15, 1.0)) as u64
                }
            });

            releases.push(Release {
                provider: ProviderKind::MovieBox,
                filename,
                quality: Some(res_label),
                codec: codec.clone(),
                language: stream
                    .get("language")
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_owned),
                size_bytes: scaled_size,
                season: if season > 0 { Some(season) } else { None },
                episode: if episode > 0 { Some(episode) } else { None },
                mirrors: vec![mirror],
                resource_id: stream_id.clone(),
            });
        }
    }

    releases
}

pub fn moviebox_resource_json_to_releases(payload: &serde_json::Value) -> Vec<Release> {
    let items = if let Some(list) = payload.get("list").and_then(|l| l.as_array()) {
        list.as_slice()
    } else if let Some(arr) = payload.as_array() {
        arr.as_slice()
    } else {
        &[]
    };
    items
        .iter()
        .map(moviebox_resource_item_to_release)
        .filter(|r| !r.mirrors.is_empty())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn test_resource_position_reports_recovered_file_size() {
        let original = moviebox_resource_item_to_release(&json!({
            "resourceId": "42",
            "resourceLink": "https://macdn.aoneroom.com/other/2026/10/10/upgrade.mp4",
            "resolution": 720,
            "size": "824720",
            "se": 0,
            "ep": 0
        }));
        let payload = json!({"data": {"list": [{
            "resourceId": "42",
            "resourceLink": "https://cdn.example.com/resource/movie.mp4?sign=abc&t=123",
            "size": "1473204930",
            "se": 0,
            "ep": 0
        }]}});
        let recovered =
            moviebox_resource_position_json_to_release(&payload, &original, "TestAgent")
                .expect("recover original file");
        assert_eq!(recovered.size_bytes, Some(1473204930));
    }

    #[test]
    fn test_resource_position_recovers_file_and_preserves_release_metadata() {
        let original = moviebox_resource_item_to_release(&json!({
            "resourceId": 6154402015721538488_i64,
            "title": "Example Movie",
            "resourceLink": "https://macdn.aoneroom.com/other/2026/10/10/upgrade.mp4",
            "resolution": 1080,
            "codecName": "hevc",
            "size": "1010288591",
            "se": 0,
            "ep": 0
        }));
        assert!(original.mirrors.is_empty());
        let payload = json!({"data": {"list": [{
            "resourceId": "6154402015721538488",
            "resourceLink": "https://cdn.example.com/resource/movie.mp4?sign=abc&t=123",
            "se": 0,
            "ep": 0
        }]}});
        let recovered =
            moviebox_resource_position_json_to_release(&payload, &original, "TestAgent")
                .expect("recover original file");
        assert_eq!(recovered.filename, original.filename);
        assert_eq!(recovered.quality.as_deref(), Some("1080p"));
        assert_eq!(recovered.codec, original.codec);
        assert_eq!(recovered.size_bytes, Some(1010288591));
        assert_eq!(recovered.resource_id, original.resource_id);
        assert_eq!(
            recovered.direct_url(),
            Some("https://cdn.example.com/resource/movie.mp4?sign=abc&t=123")
        );
        assert!(recovered.mirrors[0].direct_file);
        assert_eq!(
            recovered.mirrors[0].headers,
            vec![("User-Agent".to_string(), "TestAgent".to_string())]
        );
    }

    #[test]
    fn test_resource_position_rejects_notices_wrong_resources_and_wrong_episodes() {
        let original = moviebox_resource_item_to_release(&json!({
            "resourceId": "episode2",
            "se": "1",
            "ep": "2"
        }));
        for item in [
            json!({"resourceId": "episode1", "se": 1, "ep": 2,
                "resourceLink": "https://cdn.example.com/another.mp4"}),
            json!({"resourceId": "episode2", "se": 1, "ep": 1,
                "resourceLink": "https://cdn.example.com/wrong-episode.mp4"}),
            json!({"resourceId": "episode2", "se": 2, "ep": 2,
                "resourceLink": "https://cdn.example.com/wrong-season.mp4"}),
            json!({"resourceId": "episode2", "se": 1, "ep": 2,
                "resourceLink": "https://macdn.aoneroom.com/other/2026/10/10/upgrade.mp4"}),
            json!({"resourceId": "episode2", "se": 1, "ep": 2,
                "resourceLink": "file:///tmp/movie.mp4"}),
            json!({"resourceId": "episode2", "se": 1, "ep": 2,
                "resourceLink": ""}),
        ] {
            assert!(
                moviebox_resource_position_json_to_release(
                    &json!({"list": [item]}),
                    &original,
                    "TestAgent"
                )
                .is_none()
            );
        }
        for payload in [json!({}), json!({"list": []}), json!({"data": null})] {
            assert!(
                moviebox_resource_position_json_to_release(&payload, &original, "TestAgent")
                    .is_none()
            );
        }

        let payload = json!({"list": [
            {"resourceId": "episode1", "se": 1, "ep": 1,
                "resourceLink": "https://cdn.example.com/episode1.mp4"},
            {"resourceId": "episode2", "se": 1, "ep": 2,
                "resourceLink": "https://cdn.example.com/episode2.mp4"}
        ]});
        let recovered =
            moviebox_resource_position_json_to_release(&payload, &original, "TestAgent")
                .expect("recover matching episode only");
        assert_eq!(recovered.season, Some(1));
        assert_eq!(recovered.episode, Some(2));
        assert_eq!(
            recovered.direct_url(),
            Some("https://cdn.example.com/episode2.mp4")
        );
    }

    #[test]
    fn test_moviebox_search_json_to_catalog() {
        let payload = json!({
            "data": {
                "results": [{
                    "subjects": [
                        {
                            "subjectId": "12345",
                            "title": "Inception",
                            "subjectType": 1,
                            "releaseDate": "2010-07-16",
                            "cover": { "url": "https://example.com/cover.jpg" },
                            "season": 0
                        },
                        {
                            "subjectId": "67890",
                            "title": "Breaking Bad",
                            "subjectType": 2,
                            "releaseDate": "2008",
                            "cover": { "url": "https://example.com/bb.jpg" },
                            "season": 5
                        }
                    ]
                }]
            }
        });

        let catalog = moviebox_search_json_to_catalog(&payload);
        assert_eq!(catalog.len(), 2);
        assert_eq!(catalog[0].id.value, "12345");
        assert_eq!(catalog[0].title, "Inception");
        assert_eq!(catalog[0].media_type, MediaType::Movie);
        assert_eq!(catalog[0].year.as_deref(), Some("2010"));

        assert_eq!(catalog[1].id.value, "67890");
        assert_eq!(catalog[1].title, "Breaking Bad");
        assert_eq!(catalog[1].media_type, MediaType::Series);
        assert_eq!(catalog[1].season_count, Some(5));
    }

    #[test]
    fn test_moviebox_details_json_to_media_details() {
        let payload = json!({
            "data": {
                "subject": {
                    "subjectId": "999",
                    "title": "Interstellar",
                    "subjectType": 1,
                    "releaseDate": "2014",
                    "description": "Space exploration film",
                    "imdbRatingValue": "8.7",
                    "director": "Christopher Nolan",
                    "stars": "Matthew McConaughey, Anne Hathaway",
                    "duration": 10140,
                    "genre": ["Sci-Fi", "Adventure"],
                    "cover": { "url": "https://example.com/interstellar.jpg" }
                }
            }
        });

        let details = moviebox_details_json_to_media_details(&payload).unwrap();
        assert_eq!(details.id.value, "999");
        assert_eq!(details.title, "Interstellar");
        assert_eq!(details.media_type, MediaType::Movie);
        assert_eq!(details.director.as_deref(), Some("Christopher Nolan"));
        assert_eq!(details.imdb_rating.as_deref(), Some("8.7"));
        assert_eq!(details.duration.as_deref(), Some("169m"));
        assert_eq!(details.genres, vec!["Sci-Fi", "Adventure"]);
    }

    #[test]
    fn test_moviebox_details_with_dubs_and_resource_conversion() {
        let payload = json!({
            "data": {
                "subject": {
                    "subjectId": "500",
                    "title": "Money Heist",
                    "subjectType": 2,
                    "dubs": [
                        { "subjectId": "500", "lanName": "Original", "title": "Spanish (Original)" },
                        { "subjectId": "501", "lanName": "English", "title": "English Dub" }
                    ],
                    "seasons": {
                        "seasons": [
                            { "se": 1, "maxEp": 13 }
                        ]
                    }
                }
            }
        });

        let details = moviebox_details_json_to_media_details(&payload).unwrap();
        assert!(details.is_series());
        assert!(details.has_languages());
        assert_eq!(details.dubs.len(), 2);
        assert_eq!(details.dubs[0].subject_id, "500");
        assert_eq!(details.dubs[0].language, "Original");
        assert_eq!(details.dubs[1].subject_id, "501");
        assert_eq!(details.dubs[1].language, "English");

        let resource_payload = json!({
            "list": [
                {
                    "fileName": "Money.Heist.S01E01.1080p.NF.WEB-DL.x265",
                    "resolution": 1080,
                    "codecName": "hevc",
                    "size": "850000000",
                    "se": 1,
                    "ep": 1,
                    "resourceLink": "https://stream.example.com/mh0101.mp4",
                    "uploadBy": "NF"
                }
            ]
        });

        let releases = moviebox_resource_json_to_releases(&resource_payload);
        assert_eq!(releases.len(), 1);
        assert_eq!(
            releases[0].filename,
            "Money.Heist.S01E01.1080p.NF.WEB-DL.x265"
        );
        assert_eq!(releases[0].resolution_u64(), 1080);
        assert_eq!(releases[0].codec.as_deref(), Some("hevc"));
        assert_eq!(releases[0].season, Some(1));
        assert_eq!(releases[0].episode, Some(1));
        assert_eq!(
            releases[0].direct_url(),
            Some("https://stream.example.com/mh0101.mp4")
        );
        assert_eq!(releases[0].source_label(), "NF");
    }

    #[test]
    fn test_resolve_dash_manifest_from_policy() {
        let policy_json = r#"{"Statement":[{"Resource":"https://sacdn.hakunaymatata.com/dash/4179386086617137184_0_0_1080_h265_518/*","Condition":{"DateLessThan":{"AWS:EpochTime":1788879894}}}]}"#;
        let b64 = base64::engine::general_purpose::STANDARD.encode(policy_json.as_bytes());
        let cookie = format!(
            "CloudFront-Policy={b64};CloudFront-Signature=abc;CloudFront-Key-Pair-Id=KMHN1LQ1HEUPL;"
        );

        let resolved = resolve_dash_manifest_from_policy(&cookie);
        assert_eq!(
            resolved.as_deref(),
            Some(
                "https://sacdn.hakunaymatata.com/dash/4179386086617137184_0_0_1080_h265_518/index.mpd"
            )
        );
    }

    #[test]
    fn test_moviebox_play_info_json_to_releases_with_signed_cookie() {
        let policy_json = r#"{"Statement":[{"Resource":"https://sacdn.example.com/dash/12345_0_0_1080_h265_518/*"}]}"#;
        let b64 = base64::engine::general_purpose::STANDARD.encode(policy_json.as_bytes());
        let cookie = format!(
            "CloudFront-Policy={b64};CloudFront-Signature=xyz;CloudFront-Key-Pair-Id=K123;"
        );

        let payload = json!({
            "code": 0,
            "message": "ok",
            "data": {
                "title": "Sample Movie",
                "displayResolutions": "480,720,1080",
                "streams": [
                    {
                        "id": "9999",
                        "format": "MP4",
                        "codecName": "hevc",
                        "duration": 7200,
                        "size": "1500000000",
                        "resolutions": "1080,720,480",
                        "url": "https://macdn.example.com/notice.mp4",
                        "signCookie": cookie
                    }
                ]
            }
        });

        let releases = moviebox_play_info_json_to_releases(&payload, 0, 0, "TestAgent/1.0");
        assert_eq!(releases.len(), 3);
        assert_eq!(releases[0].quality.as_deref(), Some("1080p"));
        assert_eq!(releases[0].resolution_u64(), 1080);
        assert_eq!(releases[1].quality.as_deref(), Some("720p"));
        assert_eq!(releases[1].resolution_u64(), 720);
        assert_eq!(releases[2].quality.as_deref(), Some("480p"));
        assert_eq!(releases[2].resolution_u64(), 480);
        assert_eq!(releases[0].codec.as_deref(), Some("hevc"));
        assert_eq!(
            releases[0].direct_url(),
            Some("https://sacdn.example.com/dash/12345_0_0_1080_h265_518/index.mpd")
        );
        let mirror = &releases[0].mirrors[0];
        assert!(
            mirror
                .headers
                .iter()
                .any(|(k, v)| k == "Referer" && v == crate::providers::moviebox::STREAM_REFERER)
        );
        assert!(
            mirror
                .headers
                .iter()
                .any(|(k, v)| k == "Cookie" && v.contains("CloudFront-Policy="))
        );
    }

    #[test]
    fn test_moviebox_play_info_empty_or_invalid_streams() {
        let empty_payload = json!({
            "code": 0,
            "data": {
                "title": "Empty",
                "streams": []
            }
        });
        let releases = moviebox_play_info_json_to_releases(&empty_payload, 0, 0, "TestAgent/1.0");
        assert!(releases.is_empty());

        let invalid_cookie = "CloudFront-Policy=invalid_base64;";
        assert_eq!(resolve_dash_manifest_from_policy(invalid_cookie), None);
    }

    #[test]
    fn test_resolve_dash_manifest_from_policy_base64_variants() {
        for (slug, transform) in [
            ("item1", "standard"),
            ("test_dash", "dash"),
            ("test_underscore", "underscore"),
            ("test_tilde", "tilde"),
            ("test_pad", "unpadded"),
        ] {
            let policy_json = format!(
                r#"{{"Statement":[{{"Resource":"https://sacdn.hakunaymatata.com/dash/{slug}/*"}}]}}"#
            );
            let b64 = base64::engine::general_purpose::STANDARD.encode(policy_json.as_bytes());
            let cf_b64 = match transform {
                "dash" => b64.replace('+', "-"),
                "underscore" => b64.replace('=', "_"),
                "tilde" => b64.replace('/', "~"),
                "unpadded" => b64.trim_end_matches('=').to_string(),
                _ => b64,
            };
            let cookie = format!("CloudFront-Policy={cf_b64};CloudFront-Signature=abc;");
            let resolved = resolve_dash_manifest_from_policy(&cookie);
            assert_eq!(
                resolved.as_deref(),
                Some(format!("https://sacdn.hakunaymatata.com/dash/{slug}/index.mpd").as_str())
            );
        }
    }

    #[test]
    fn test_resolve_dash_manifest_from_malformed_policy() {
        assert_eq!(
            resolve_dash_manifest_from_policy("CloudFront-Policy=invalid!!not_b64"),
            None
        );
        assert_eq!(
            resolve_dash_manifest_from_policy("CloudFront-Policy=e30="),
            None
        );
        assert_eq!(
            resolve_dash_manifest_from_policy("SomeOtherCookie=123"),
            None
        );
    }

    #[test]
    fn test_resolve_dash_manifest_from_edge_cache_cookies() {
        for (cookie, expected) in [
            (
                "Edge-Cache-Cookie=urlprefix=aHR0cHM6Ly9zYmNkbjMuaGFrdW5heW1hdGF0YS5jb20vZGFzaC8zMjY0NzcyNTg4MzMzMTU3NDI0XzBfMF8xMDgwX2gyNjVfNTYwLw:sign=f1a522f7bf4c548c981ad6efa88925ad:t=1789908742",
                "https://sbcdn3.hakunaymatata.com/dash/3264772588333157424_0_0_1080_h265_560/index.mpd",
            ),
            (
                "Edge-Cache-Cookie=urlprefix=aHR0cHM6Ly9zYmNkbjMuaGFrdW5heW1hdGF0YS5jb20vZGFzaC9pdGVtMQ:sign=abc:t=123",
                "https://sbcdn3.hakunaymatata.com/dash/item1/index.mpd",
            ),
        ] {
            assert_eq!(
                resolve_dash_manifest_from_policy(cookie).as_deref(),
                Some(expected)
            );
        }
        let hls_cookie = "Edge-Cache-Cookie=urlprefix=aHR0cHM6Ly9zYmNkbjMuaGFrdW5heW1hdGF0YS5jb20vaGxzLzUyODM0MjAzNzkzODAzMzU1NzYtMS0xLTcyMC05NDYv:sign=9d668fe770e7d41d067f80422544d47e:t=1791308037";
        assert_eq!(resolve_dash_manifest_from_policy(hls_cookie), None);
    }

    #[test]
    fn test_moviebox_play_info_with_edge_cache_cookie_produces_release() {
        let payload = json!({
            "code": 0,
            "data": {
                "title": "Ek Deewane Ki Deewaniyat",
                "displayResolutions": "1080,720,480",
                "streams": [
                    {
                        "id": "1849447804066746512",
                        "format": "MP4",
                        "codecName": "hevc",
                        "resolutions": "1080,720,480",
                        "size": "1682353414",
                        "duration": 8372,
                        "url": "https://macdn.aoneroom.com/other/2026/09/04/b164fbfb4347792950bdfbfb563d39d9.mp4",
                        "signCookie": "Edge-Cache-Cookie=urlprefix=aHR0cHM6Ly9zYmNkbjMuaGFrdW5heW1hdGF0YS5jb20vZGFzaC8zMjY0NzcyNTg4MzMzMTU3NDI0XzBfMF8xMDgwX2gyNjVfNTYwLw:sign=f1a522f7bf4c548c981ad6efa88925ad:t=1789908742"
                    }
                ]
            }
        });

        let releases = moviebox_play_info_json_to_releases(&payload, 0, 0, "TestAgent/1.0");
        assert_eq!(releases.len(), 3);
        assert_eq!(
            releases[0].direct_url(),
            Some(
                "https://sbcdn3.hakunaymatata.com/dash/3264772588333157424_0_0_1080_h265_560/index.mpd"
            )
        );
        assert_eq!(releases[0].quality.as_deref(), Some("1080p"));
        assert_eq!(releases[1].quality.as_deref(), Some("720p"));
        assert_eq!(releases[2].quality.as_deref(), Some("480p"));
        assert_eq!(releases[0].codec.as_deref(), Some("hevc"));
    }
    #[test]
    fn test_notice_fallback_rejected_when_signed_policy_missing() {
        let payload = json!({
            "code": 0,
            "data": {
                "title": "Deprecation Notice Title",
                "streams": [
                    {
                        "id": "1",
                        "format": "MP4",
                        "codecName": "h264",
                        "resolutions": "480",
                        "url": "https://macdn.aoneroom.com/other/2026/09/01/9a0461bc39da389663bf3dbb17091d3f.mp4",
                        "signCookie": ""
                    }
                ]
            }
        });

        let releases = moviebox_play_info_json_to_releases(&payload, 0, 0, "TestAgent/1.0");
        assert!(
            releases.is_empty(),
            "Deprecation notice MP4 must be rejected"
        );
    }

    /// Payload captured from the live subject-details endpoint on 2026-10-19,
    /// trimmed to the fields the parser reads.
    fn detector_payload() -> serde_json::Value {
        json!({
            "code": 0,
            "data": {
                "subjectId": "1511967966181605720",
                "title": "Dune [Hindi]",
                "resourceDetectors": [
                    {
                        "codecName": "hevc",
                        "downloadUrl": "https://bcdn.hakunaymatata.com/resource/h265/b4fec5835e6e60b1d14e1378b1c3f013.mp4?sign=e41fa223eba40b077ad70899221b0381&t=1792429748",
                        "extCaptions": [],
                        "firstSize": "537628837",
                        "postId": "6727829091426730920",
                        "resourceId": "4625404299126915080",
                        "resourceLink": "https://vegamovies.pet/c33e94a39f150abc655679cd891c1491/Dune-480P-h265",
                        "source": "vegamovies.pet",
                        "subjectId": "1511967966181605720",
                        "totalEpisode": 1,
                        "totalSize": "2361181950",
                        "type": 0,
                        "uploadBy": "adilessa",
                        "uploadTime": "1723618507",
                        "resolutionList": [
                            {
                                "codecName": "hevc",
                                "duration": 9325,
                                "ep": 0,
                                "episode": 0,
                                "extCaptions": [],
                                "linkType": 2,
                                "postId": "6727829091426730920",
                                "requireMemberType": 0,
                                "resolution": 480,
                                "resourceId": "4625404299126915080",
                                "resourceLink": "https://bcdn.hakunaymatata.com/resource/h265/b4fec5835e6e60b1d14e1378b1c3f013.mp4?sign=e41fa223eba40b077ad70899221b0381&t=1792429748",
                                "se": 0,
                                "size": "537628837",
                                "sourceUrl": "https://vegamovies.pet/c33e94a39f150abc655679cd891c1491/Dune-480P-h265",
                                "title": "Dune",
                                "uploadBy": "adilessa"
                            },
                            {
                                "codecName": "h264",
                                "duration": 9324,
                                "ep": 0,
                                "episode": 0,
                                "extCaptions": [],
                                "linkType": 2,
                                "postId": "4858807051218236672",
                                "requireMemberType": 0,
                                "resolution": 1080,
                                "resourceId": "5764199508657799296",
                                "resourceLink": "https://bcdn.hakunaymatata.com/tran-audio/20250626/e9a9f9ff00c119587b658c6af20e406e.mp4?sign=928efb4952ee839d536ce79a16997aa2&t=1792432803",
                                "se": 0,
                                "size": "1823553113",
                                "sourceUrl": "https://vegamovies.pet/edf379f034d86420619072e30309f560/Dune-1080P-tran-audio-channel",
                                "title": "Dune [Hindi]-1080P",
                                "uploadBy": "adilessa"
                            }
                        ]
                    }
                ]
            }
        })
    }

    #[test]
    fn test_detector_json_to_releases_parses_signed_cdn_links() {
        let releases =
            moviebox_detector_json_to_releases(&detector_payload(), 0, 0, "TestAgent/1.0");

        assert_eq!(releases.len(), 2);
        // Highest resolution first.
        assert_eq!(releases[0].quality.as_deref(), Some("1080p"));
        assert_eq!(releases[1].quality.as_deref(), Some("480p"));

        assert_eq!(releases[0].codec.as_deref(), Some("h264"));
        assert_eq!(releases[0].size_bytes, Some(1_823_553_113));
        assert_eq!(releases[1].size_bytes, Some(537_628_837));
        assert_eq!(releases[0].filename, "Dune [Hindi]-1080P");
        assert_eq!(
            releases[0].resource_id.as_deref(),
            Some("5764199508657799296")
        );

        let mirror = &releases[0].mirrors[0];
        assert!(mirror.direct_file);
        assert_eq!(mirror.label, "adilessa");
        assert!(
            mirror
                .resolver_url
                .starts_with("https://bcdn.hakunaymatata.com/"),
            "unexpected mirror: {}",
            mirror.resolver_url
        );
        assert!(mirror.resolver_url.contains("sign="));
        assert_eq!(
            mirror.headers,
            vec![("User-Agent".to_string(), "TestAgent/1.0".to_string())],
            "the CDN expects the app user agent and rejects a Referer"
        );
    }

    #[test]
    fn test_detector_json_to_releases_skips_the_placeholder_trailer() {
        let mut payload = detector_payload();
        payload["data"]["resourceDetectors"][0]["resolutionList"] = json!([
            {
                "codecName": "hevc",
                "duration": 23,
                "ep": 0,
                "resolution": 480,
                "size": "824720",
                "resourceId": "4625404299126915080",
                "resourceLink": "https://macdn.aoneroom.com/other/2026/10/10/80da52722ee7de7a4303290af6783424.mp4",
                "se": 0,
                "title": "Dune",
                "uploadBy": "adilessa"
            }
        ]);

        let releases = moviebox_detector_json_to_releases(&payload, 0, 0, "TestAgent/1.0");
        assert!(
            releases.is_empty(),
            "the site trailer must never become a playable release"
        );
    }

    #[test]
    fn test_detector_json_to_releases_filters_the_requested_episode() {
        let mut payload = detector_payload();
        payload["data"]["resourceDetectors"][0]["resolutionList"] = json!([
            {
                "codecName": "h264",
                "duration": 3000,
                "ep": 1,
                "resolution": 1080,
                "size": "900000000",
                "resourceId": "111",
                "resourceLink": "https://bcdn.hakunaymatata.com/ep1.mp4?sign=a&t=1",
                "se": 1,
                "title": "Episode 1",
                "uploadBy": "uploader"
            },
            {
                "codecName": "h264",
                "duration": 3000,
                "ep": 2,
                "resolution": 1080,
                "size": "800000000",
                "resourceId": "222",
                "resourceLink": "https://bcdn.hakunaymatata.com/ep2.mp4?sign=b&t=1",
                "se": 1,
                "title": "Episode 2",
                "uploadBy": "uploader"
            }
        ]);

        let releases = moviebox_detector_json_to_releases(&payload, 1, 2, "TestAgent/1.0");
        assert_eq!(releases.len(), 1);
        assert_eq!(releases[0].filename, "Episode 2");
        assert_eq!(releases[0].episode, Some(2));
        assert_eq!(releases[0].season, Some(1));
    }

    #[test]
    fn test_detector_json_to_releases_ignores_detectors_without_links() {
        let payload = json!({
            "code": 0,
            "data": {
                "resourceDetectors": [
                    {
                        "codecName": "",
                        "downloadUrl": "",
                        "postId": "3639848841740012888",
                        "resolutionList": [],
                        "resourceId": "5369231098650281824",
                        "resourceLink": "https://kickasstorrents.to//059108/season-1/episode-1/Dune-360P",
                        "source": "kickasstorrents.to etc.",
                        "totalEpisode": 3
                    }
                ]
            }
        });

        let releases = moviebox_detector_json_to_releases(&payload, 1, 1, "TestAgent/1.0");
        assert!(
            releases.is_empty(),
            "an unresolved detector must not produce a release"
        );
    }

    fn h5_play_payload() -> serde_json::Value {
        json!({
            "code": 0,
            "data": {
                "streams": [
                    {
                        "format": "MP4",
                        "id": "11480017012147040",
                        "url": "https://bcdnxw.hakunaymatata.com/bt/687e5257e080afb37677406be88edfe0.mp4?sign=33f5bd6262bbe1d57d112d8e5729ad03&t=1794113440",
                        "resolutions": "360",
                        "size": "242759653",
                        "duration": 3940,
                        "codecName": "h264"
                    },
                    {
                        "format": "MP4",
                        "id": "988887579988738896",
                        "url": "https://bcdnxw.hakunaymatata.com/resource/d9ed1125b20539a39912e70576e6501f.mp4?sign=cd5482893198553ab32db5f56401ad2d&t=1794113440",
                        "resolutions": "1080",
                        "size": "600010570",
                        "duration": 3940,
                        "codecName": "h264"
                    }
                ],
                "freeNum": 6,
                "hasResource": true
            }
        })
    }

    #[test]
    fn test_h5_play_json_to_releases_parses_signed_series_streams() {
        let releases = moviebox_h5_play_to_releases(&h5_play_payload(), 1, 1, "TestAgent/1.0");

        assert_eq!(releases.len(), 2);
        assert_eq!(releases[0].quality.as_deref(), Some("1080p"));
        assert_eq!(releases[0].season, Some(1));
        assert_eq!(releases[0].episode, Some(1));
        assert_eq!(releases[0].size_bytes, Some(600_010_570));
        assert_eq!(releases[0].codec.as_deref(), Some("h264"));
        assert_eq!(releases[0].filename, "MovieBox S01E01 1080p");
        assert_eq!(
            releases[0].resource_id.as_deref(),
            Some("988887579988738896")
        );

        let mirror = &releases[0].mirrors[0];
        assert!(mirror.direct_file);
        assert_eq!(mirror.label, "MovieBox H5");
        assert!(
            mirror
                .resolver_url
                .starts_with("https://bcdnxw.hakunaymatata.com/"),
            "unexpected mirror: {}",
            mirror.resolver_url
        );
        assert_eq!(
            mirror.headers,
            vec![
                (
                    "Referer".to_string(),
                    MOVIEBOX_H5_STREAM_REFERER.to_string()
                ),
                ("User-Agent".to_string(), "TestAgent/1.0".to_string())
            ]
        );
    }

    #[test]
    fn h5_files_keep_their_lookup_page_and_user_agent() {
        let mut payload = h5_play_payload();
        payload["data"]["detailPath"] = json!("series-abc123");
        let files = moviebox_h5_play_to_releases(&payload, 3, 3, "Test UA");
        assert_eq!(files.len(), 2);
        for file in files {
            assert_eq!(
                file.mirrors[0].headers,
                vec![
                    (
                        "Referer".into(),
                        "https://h5.aoneroom.com/movies/series-abc123".into()
                    ),
                    ("User-Agent".into(), "Test UA".into()),
                ]
            );
        }
    }

    #[test]
    fn test_h5_play_json_to_releases_skips_the_placeholder_trailer() {
        let mut payload = h5_play_payload();
        payload["data"]["streams"] = json!([
            {
                "format": "MP4",
                "id": "1",
                "url": "https://macdn.aoneroom.com/other/2026/10/10/80da52722ee7de7a4303290af6783424.mp4",
                "resolutions": "1080",
                "size": "824720",
                "codecName": "hevc"
            }
        ]);

        let releases = moviebox_h5_play_to_releases(&payload, 1, 1, "TestAgent/1.0");
        assert!(
            releases.is_empty(),
            "the site trailer must never become a playable release"
        );
    }

    #[test]
    fn detail_slug_falls_back_to_public_subject_code() {
        for (id, expected) in [
            (json!("267563007482495928"), "kAJr3NmrLj"),
            (json!(2083555713015579720_i64), "Icj9nKQHUt2"),
            (json!("62"), "01"),
        ] {
            let payload = json!({"data":{"subjectId":id, "detailUrl":"  "}});
            assert_eq!(moviebox_detail_slug(&payload).as_deref(), Some(expected));
        }
        let listed = json!({"subjectId":"62","detailPath":"/detail/listed?x=1"});
        assert_eq!(moviebox_detail_slug(&listed).as_deref(), Some("listed"));
    }

    #[test]
    fn invalid_subject_ids_do_not_produce_detail_paths() {
        for id in ["", "0", "-3", "+3", "12/path", "9223372036854775808"] {
            assert_eq!(moviebox_subject_slug(id), None);
        }
    }

    #[test]
    fn test_moviebox_detail_slug_from_detail_url() {
        let payload = json!({
            "code": 0,
            "data": {
                "detailUrl": "https://movie-box.co/detail/breaking-bad-ej6Bp0MCAo7"
            }
        });
        assert_eq!(
            moviebox_detail_slug(&payload).as_deref(),
            Some("breaking-bad-ej6Bp0MCAo7")
        );

        let path_payload = json!({
            "data": {
                "detailPath": "/detail/dune-prophecy-hindi-CDStpDGrEJ7"
            }
        });
        assert_eq!(
            moviebox_detail_slug(&path_payload).as_deref(),
            Some("dune-prophecy-hindi-CDStpDGrEJ7")
        );
    }

    #[test]
    fn test_is_trailer_or_notice_url_recognises_the_placeholder_clip() {
        assert!(is_trailer_or_notice_url(
            "https://macdn.aoneroom.com/other/2026/10/10/80da52722ee7de7a4303290af6783424.mp4"
        ));
        assert!(is_trailer_or_notice_url(
            "https://macdn.aoneroom.com/other/2026/09/01/9a0461bc39da389663bf3dbb17091d3f.mp4"
        ));
        assert!(!is_trailer_or_notice_url(
            "https://bcdn.hakunaymatata.com/resource/h265/b4fec5835e6e60b1d14e1378b1c3f013.mp4?sign=e41fa223&t=1792429748"
        ));
        // The legacy name keeps working for callers that still use it.
        assert_eq!(
            is_deprecation_notice_url(
                "https://macdn.aoneroom.com/other/2026/10/10/80da52722ee7de7a4303290af6783424.mp4"
            ),
            is_trailer_or_notice_url(
                "https://macdn.aoneroom.com/other/2026/10/10/80da52722ee7de7a4303290af6783424.mp4"
            )
        );
    }
    #[test]
    fn test_hls_signed_policy_rejected_as_dash_manifest() {
        let payload = json!({
            "code": 0,
            "data": {
                "title": "Shark: The Storm",
                "displayResolutions": "720",
                "streams": [
                    {
                        "id": "1886864337231398728",
                        "format": "MP4",
                        "codecName": "h264",
                        "resolutions": "720",
                        "size": "198337682",
                        "duration": 1595,
                        "url": "https://macdn.aoneroom.com/other/2026/09/04/b164fbfb4347792950bdfbfb563d39d9.mp4",
                        "signCookie": "Edge-Cache-Cookie=urlprefix=aHR0cHM6Ly9zYmNkbjMuaGFrdW5heW1hdGF0YS5jb20vaGxzLzQwNDIzMTc5OTc2NzAyNDg1Ni0xLTEtNzIwLTk3NC8:sign=abc:t=1791308126"
                    }
                ]
            }
        });
        let releases = moviebox_play_info_json_to_releases(&payload, 1, 1, "TestAgent/1.0");
        assert!(releases.is_empty());
    }

    #[test]
    fn test_legitimate_direct_stream_url_fallback_preserved() {
        let payload = json!({
            "code": 0,
            "data": {
                "title": "Legitimate Movie",
                "streams": [
                    {
                        "id": "1",
                        "format": "MP4",
                        "codecName": "h264",
                        "resolutions": "1080",
                        "url": "https://cdn.example.com/legitimate_movie.mp4",
                        "signCookie": ""
                    }
                ]
            }
        });

        let releases = moviebox_play_info_json_to_releases(&payload, 0, 0, "TestAgent/1.0");
        assert_eq!(releases.len(), 1);
        assert_eq!(
            releases[0].direct_url(),
            Some("https://cdn.example.com/legitimate_movie.mp4")
        );
    }

    #[test]
    fn test_captions_json_to_options_wrapper_and_language_fallback() {
        let wrapped_payload = json!({
            "code": 0,
            "data": {
                "extCaptions": [
                    {
                        "id": "1",
                        "lan": "en",
                        "lanName": "English",
                        "size": "1000",
                        "url": "https://example.com/en.srt"
                    },
                    {
                        "id": "2",
                        "lan": "es",
                        "lanName": "",
                        "size": "1200",
                        "url": "https://example.com/es.srt"
                    },
                    {
                        "id": "3",
                        "lan": "",
                        "lanName": "",
                        "url": ""
                    },
                    {
                        "id": "4",
                        "lan": "en",
                        "lanName": "IN",
                        "size": "34",
                        "url": "https://pacdn.aoneroom.com/other/2024/09/18/aa348f2541d13ffe1a8ea6f9e14f3ed5.srt"
                    }
                ]
            }
        });

        let options = captions_json_to_options(&wrapped_payload);
        assert_eq!(options.len(), 2);
        assert_eq!(options[0].name, "English");
        assert_eq!(options[0].url, "https://example.com/en.srt");
        assert_eq!(options[1].name, "es");
        assert_eq!(options[1].url, "https://example.com/es.srt");

        let unwrapped_payload = json!({
            "extCaptions": [
                {
                    "id": "10",
                    "lan": "fr",
                    "lanName": "French",
                    "size": "500",
                    "url": "https://example.com/fr.srt"
                },
                {
                    "id": "11",
                    "lan": "fr",
                    "lanName": "French Duplicate",
                    "size": "500",
                    "url": "https://example.com/fr.srt"
                }
            ]
        });
        let unwrapped_options = captions_json_to_options(&unwrapped_payload);
        assert_eq!(unwrapped_options.len(), 1);
        assert_eq!(unwrapped_options[0].name, "French");
    }

    #[test]
    fn test_moviebox_play_info_preserves_numeric_and_string_resource_id() {
        let payload = json!({
            "code": 0,
            "data": {
                "title": "Movie Title",
                "streams": [
                    {
                        "id": 167282974499786072_i64,
                        "format": "MP4",
                        "codecName": "hevc",
                        "resolutions": "1080",
                        "url": "https://cdn.example.com/stream1.mp4",
                        "signCookie": ""
                    },
                    {
                        "id": "9026715103487476952",
                        "format": "MP4",
                        "codecName": "h264",
                        "resolutions": "720",
                        "url": "https://cdn.example.com/stream2.mp4",
                        "signCookie": ""
                    }
                ]
            }
        });

        let releases = moviebox_play_info_json_to_releases(&payload, 0, 0, "TestAgent/1.0");
        assert_eq!(releases.len(), 2);
        assert_eq!(
            releases[0].resource_id.as_deref(),
            Some("167282974499786072")
        );
        assert_eq!(
            releases[1].resource_id.as_deref(),
            Some("9026715103487476952")
        );
    }

    #[test]
    fn test_moviebox_resource_item_preserves_resource_id() {
        let item_numeric = json!({
            "resourceId": 6065869889208832296_i64,
            "title": "Test Release",
            "url": "https://example.com/file.mkv"
        });
        let release_numeric = moviebox_resource_item_to_release(&item_numeric);
        assert_eq!(
            release_numeric.resource_id.as_deref(),
            Some("6065869889208832296")
        );

        let item_str = json!({
            "id": "1234567890",
            "title": "Test Release 2",
            "url": "https://example.com/file2.mkv"
        });
        let release_str = moviebox_resource_item_to_release(&item_str);
        assert_eq!(release_str.resource_id.as_deref(), Some("1234567890"));
    }
    #[test]
    fn test_moviebox_resource_item_filters_deprecation_notice_url() {
        let notice_item = json!({
            "resourceId": 4087841675127701904_i64,
            "title": "Steins;Gate S01E07",
            "url": "https://macdn.aoneroom.com/other/2026/09/04/b164fbfb4347792950bdfbfb563d39d9.mp4"
        });
        let release = moviebox_resource_item_to_release(&notice_item);
        assert!(release.mirrors.is_empty());

        let payload = json!({
            "list": [
                notice_item,
                {
                    "resourceId": 123,
                    "title": "Valid Stream",
                    "url": "https://example.com/stream.mp4"
                }
            ]
        });
        let releases = moviebox_resource_json_to_releases(&payload);
        assert_eq!(releases.len(), 1);
        assert_eq!(releases[0].filename, "Valid Stream");
    }

    #[test]
    fn tv_play_info_keeps_longest_unique_files_and_drops_previews() {
        let payload = json!({"data": {"title": "From [Hindi]", "streams": [], "resources": [
            {"url":"https://bcdnt.hakunaymatata.com/a/preview/clip.mp4?sign=1","duration":900,
             "resolution":"1080p","codec":"h264","se":3,"ep":3,"resourceId":"1"},
            {"url":"https://bcdnt.hakunaymatata.com/a/360.mp4?sign=2","duration":2860,
             "resolution":"360p","codec":"h264","se":3,"ep":3,"resourceId":"2"},
            {"url":"https://bcdnt.hakunaymatata.com/a/480.mp4?sign=3","duration":900,
             "resolution":"480p","codec":"h264","se":3,"ep":3,"resourceId":"3"},
            {"url":"https://bcdnt.hakunaymatata.com/a/480.mp4?sign=4","duration":2860,
             "resolution":"1080p","codec":"h264","se":3,"ep":3,"resourceId":"4"},
            {"url":"https://bcdnt.hakunaymatata.com/a/other-ep.mp4?sign=5","duration":2800,
             "resolution":"720p","codec":"h264","se":3,"ep":4,"resourceId":"5"}
        ]}});
        let releases = moviebox_tv_play_info_to_releases(&payload, 3, 3, "TestAgent");
        assert_eq!(releases.len(), 2);
        assert_eq!(releases[0].quality.as_deref(), Some("1080p"));
        assert_eq!(releases[0].resource_id.as_deref(), Some("4"));
        assert_eq!(releases[0].filename, "From [Hindi] S03E03 1080p (2860s)");
        assert_eq!(releases[1].quality.as_deref(), Some("360p"));
        assert_eq!(releases[1].resource_id.as_deref(), Some("2"));
        for release in &releases {
            assert_eq!(release.mirrors[0].label, "MovieBox TV");
            assert_eq!(
                release.mirrors[0].headers,
                vec![("User-Agent".into(), "TestAgent".into())]
            );
        }
    }

    #[test]
    fn tv_play_info_v1_keeps_true_1080p_file_next_to_v2_480p_duplicate() {
        let v2 = json!({"data": {"resources": [
            {"url":"https://bcdnt.hakunaymatata.com/a/480.mp4?sign=1","duration":2860,
             "resolution":"480p","se":3,"ep":3,"resourceId":"480"},
            {"url":"https://bcdnt.hakunaymatata.com/a/480.mp4?sign=1","duration":2860,
             "resolution":"1080p","se":3,"ep":3,"resourceId":"1080"}
        ]}});
        let v1 = json!({"data": {"streams": [
            {"url":"https://sbcdn7.hakunaymatata.com/dash/x/index_web.mpd","duration":2859,
             "resolutions":"1080,720,480","format":"DASH","signCookie":"Edge-Cache-Cookie=x"}
        ], "resources": [
            {"url":"https://bcdnt.hakunaymatata.com/a/1080.mp4?sign=2","duration":2860,
             "resolution":"1080p","se":3,"ep":3,"resourceId":"1080"}
        ]}});
        let mut releases = moviebox_tv_play_info_to_releases(&v2, 3, 3, "TestAgent");
        for rel in moviebox_tv_play_info_to_releases(&v1, 3, 3, "TestAgent") {
            releases.push(rel);
        }
        let qualities: Vec<_> = releases.iter().map(|r| r.quality.as_deref()).collect();
        assert_eq!(qualities, vec![Some("480p"), Some("1080p")]);
        assert!(releases[1].mirrors[0].resolver_url.contains("/a/1080.mp4"));
    }

    #[test]
    fn h5_payload_rejects_upgrade_notice_and_preview_links() {
        let notice = json!({"data":{"streams":[
            {"url":"https://macdn.aoneroom.com/other/2026/10/10/80da.mp4","resolutions":"1080"}
        ]}});
        assert!(moviebox_h5_play_to_releases(&notice, 3, 3, "TestAgent").is_empty());

        let escaped = json!({"data":{"streams":[],"reason":"r","raw":"aoneroom.com\\/other\\/"}});
        assert!(moviebox_h5_play_to_releases(&escaped, 3, 3, "TestAgent").is_empty());

        let preview = json!({"data":{"streams":[
            {"url":"https://cdn.test/preview/clip.mp4?res=/preview/","resolutions":"1080"}
        ]}});
        assert!(moviebox_h5_play_to_releases(&preview, 3, 3, "TestAgent").is_empty());
        assert!(is_preview_url("https://cdn.test/a/PREVIEW/b.mpd?x=1"));
        assert!(!is_preview_url(
            "https://cdn.test/previews/b.mpd?next=/preview/a"
        ));
    }
}
