use serde_json::Value;

const COURSE_DRM_FLAGS: [&str; 3] = ["course_is_drmed", "is_drmed", "has_drm"];
const DRM_KEYWORDS: [&str; 3] = ["widevine", "playready", "fairplay"];

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum StreamKind {
    Hls = 1,
    Progressive = 2,
}

fn has_non_empty_str(obj: &Value, key: &str) -> bool {
    obj.get(key)
        .and_then(Value::as_str)
        .is_some_and(|s| !s.trim().is_empty())
}

fn has_non_empty_field(obj: &Value, key: &str) -> bool {
    match obj.get(key) {
        Some(Value::String(s)) => !s.trim().is_empty(),
        Some(Value::Array(items)) => !items.is_empty(),
        _ => false,
    }
}

fn contains_drm_keyword(value: &str) -> bool {
    let lower = value.to_ascii_lowercase();
    DRM_KEYWORDS.iter().any(|kw| lower.contains(kw))
}

fn has_course_drm_flag(obj: &Value) -> bool {
    COURSE_DRM_FLAGS.iter().any(|key| match obj.get(*key) {
        Some(Value::Bool(value)) => *value,
        Some(Value::Number(value)) => value.as_f64() == Some(1.0),
        Some(Value::String(value)) => {
            value.trim() == "1" || value.trim().eq_ignore_ascii_case("true")
        }
        _ => false,
    })
}

fn source_entry_indicates_drm(entry: &Value, asset: &Value) -> bool {
    let keyword_hit = ["type", "label", "file", "src", "drm_key_system"]
        .iter()
        .any(|key| {
            entry
                .get(*key)
                .and_then(Value::as_str)
                .is_some_and(contains_drm_keyword)
        });
    if keyword_hit || has_course_drm_flag(entry) || has_non_empty_str(entry, "media_license_token")
    {
        return true;
    }

    let is_dash = entry
        .get("type")
        .and_then(Value::as_str)
        .is_some_and(|t| t.to_ascii_lowercase().contains("application/dash+xml"));

    if !is_dash {
        return false;
    }

    has_non_empty_field(entry, "drm_key_system")
        || has_non_empty_field(asset, "drm_key_system")
        || ["file", "src"].iter().any(|key| {
            entry.get(*key).and_then(Value::as_str).is_some_and(|url| {
                let lower = url.to_ascii_lowercase();
                lower.contains("media_license_token") || lower.contains("drm_key_system")
            })
        })
}

fn iter_asset_sources(asset: &Value) -> impl Iterator<Item = &Value> {
    let stream_videos = asset
        .get("stream_urls")
        .and_then(|urls| urls.get("Video"))
        .and_then(Value::as_array)
        .into_iter()
        .flatten();
    let media_sources = asset
        .get("media_sources")
        .and_then(Value::as_array)
        .into_iter()
        .flatten();
    stream_videos.chain(media_sources)
}

fn classify_stream_kind(entry: &Value, url: &str) -> Option<StreamKind> {
    if let Some(mime) = entry
        .get("type")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let lower = mime.to_ascii_lowercase();
        if lower.contains("mpegurl") {
            return Some(StreamKind::Hls);
        }
        if lower.starts_with("video/") {
            return Some(StreamKind::Progressive);
        }
        return None;
    }

    let path = url
        .split(['?', '#'])
        .next()
        .unwrap_or(url)
        .to_ascii_lowercase();
    if path.ends_with(".m3u8") {
        Some(StreamKind::Hls)
    } else if path.ends_with(".mp4") || path.ends_with(".webm") || path.ends_with(".mov") {
        Some(StreamKind::Progressive)
    } else {
        None
    }
}

fn parse_resolution_height(label: &str) -> u32 {
    let token = label
        .split_whitespace()
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    if token == "4k" {
        return 2160;
    }
    let without_p = token.strip_suffix('p').unwrap_or(&token);
    let height_part = without_p.rsplit('x').next().unwrap_or(without_p);
    height_part.parse::<u32>().unwrap_or(0)
}

/// Detects course-level DRM metadata flags so Lectra routes playback to Engine A (live EME).
pub fn detect_course_drm(course_obj: &Value) -> bool {
    detect_lecture_drm(course_obj, false)
        || course_obj
            .get("course")
            .is_some_and(|course| detect_lecture_drm(course, false))
}

pub(super) fn course_explicitly_clear(item: &Value) -> bool {
    [Some(item), item.get("course")]
        .into_iter()
        .flatten()
        .any(|course| {
            COURSE_DRM_FLAGS.iter().any(|key| match course.get(*key) {
                Some(Value::Bool(value)) => !value,
                Some(Value::Number(value)) => value.as_f64() == Some(0.0),
                Some(Value::String(value)) => {
                    value.trim() == "0" || value.trim().eq_ignore_ascii_case("false")
                }
                _ => false,
            })
        })
}

/// Detects lecture-level DRM metadata from course flags, license tokens, and source descriptors.
pub fn detect_lecture_drm(lecture_obj: &Value, course_is_drm_flagged: bool) -> bool {
    course_is_drm_flagged
        || media_indicates_drm(lecture_obj)
        || lecture_obj.get("asset").is_some_and(media_indicates_drm)
}

fn media_indicates_drm(asset: &Value) -> bool {
    has_course_drm_flag(asset)
        || has_non_empty_str(asset, "media_license_token")
        || has_non_empty_field(asset, "drm_key_system")
        || iter_asset_sources(asset).any(|entry| source_entry_indicates_drm(entry, asset))
}

/// Extracts the highest-resolution progressive or HLS stream URL for non-DRM lectures.
///
/// Unconditionally returns `None` for DRM-protected lectures so protected stream URLs are
/// never cached or queued for offline download.
pub fn extract_non_drm_stream_url(lecture_obj: &Value, is_drm_protected: bool) -> Option<String> {
    if is_drm_protected || detect_lecture_drm(lecture_obj, false) {
        return None;
    }

    let asset = lecture_obj
        .get("asset")
        .filter(|v| v.is_object())
        .unwrap_or(lecture_obj);
    let mut best: Option<((bool, u32, StreamKind), &str)> = None;

    for entry in iter_asset_sources(asset) {
        let Some(url) = entry
            .get("file")
            .or_else(|| entry.get("src"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|u| u.starts_with("https://") || u.starts_with("http://"))
        else {
            continue;
        };

        let Some(kind) = classify_stream_kind(entry, url) else {
            continue;
        };

        let resolution = entry
            .get("label")
            .and_then(Value::as_str)
            .map(parse_resolution_height)
            .unwrap_or(0);
        let rank = (resolution > 0, resolution, kind);

        if best.is_none_or(|(best_rank, _)| rank > best_rank) {
            best = Some((rank, url));
        }
    }

    best.map(|(_, url)| url.to_string())
}
