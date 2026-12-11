//! Piped & Invidious REST API request builders and response parsers used as
//! automatic stream/browse fallback or user-selected primary instance backend.

use crate::{
    auth::{BackendMode, Preferences, WEB_USER_AGENT},
    playback::{
        AudioTrackCandidate, CaptionTrackMeta, PlayerData, VideoTrackCandidate,
        parse_chapters_from_description,
    },
    target::{is_valid_channel_id, is_valid_video_id, sanitize_lang, sanitize_text},
};
use iris_plugin_sdk::api::{
    SourceEntryKind,
    v2::{
        Id, WireU64,
        enhance::Chapter,
        source::{SourceEntry, SourcePage},
        stream::RemoteResource,
    },
};
use percent_encoding::{NON_ALPHANUMERIC, utf8_percent_encode};
use serde_json::Value;
use std::collections::BTreeSet;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FallbackFlavor {
    Piped,
    Invidious,
}

pub fn detect_flavor(base_url: &str, mode: BackendMode) -> FallbackFlavor {
    match mode {
        BackendMode::Invidious => FallbackFlavor::Invidious,
        BackendMode::Piped => FallbackFlavor::Piped,
        _ => {
            let low = base_url.to_ascii_lowercase();
            if low.contains("invidious") || low.contains("inv.") || low.contains("yewtu.be") {
                FallbackFlavor::Invidious
            } else {
                FallbackFlavor::Piped
            }
        }
    }
}

pub fn instance_headers() -> Vec<(String, String)> {
    vec![
        ("User-Agent".into(), WEB_USER_AGENT.into()),
        ("Accept".into(), "application/json".into()),
    ]
}

pub fn build_fallback_browse_url(
    base_url: &str,
    flavor: FallbackFlavor,
    source_id: &str,
    folder_id: Option<&str>,
    cursor: Option<&str>,
    query: Option<&str>,
    prefs: &Preferences,
) -> Result<String, String> {
    let region = if prefs.region.len() == 2 {
        prefs.region.as_str()
    } else {
        "US"
    };
    let q_trimmed = query.map(str::trim).filter(|s| !s.is_empty());

    match flavor {
        FallbackFlavor::Piped => {
            if let Some(next_tok) = cursor.and_then(|c| c.strip_prefix("piped:"))
                && let Some((q, np)) = next_tok.split_once("::")
            {
                let enc_q = utf8_percent_encode(q, NON_ALPHANUMERIC);
                let enc_np = utf8_percent_encode(np, NON_ALPHANUMERIC);
                return Ok(format!(
                    "{base_url}/nextpage/search?q={enc_q}&filter=all&nextpage={enc_np}"
                ));
            }
            if let Some(q) = q_trimmed {
                let enc_q = utf8_percent_encode(q, NON_ALPHANUMERIC);
                let filter = if source_id == "live" { "videos" } else { "all" };
                return Ok(format!("{base_url}/search?q={enc_q}&filter={filter}"));
            }
            if let Some(folder) = folder_id {
                if let Some(pl) = folder.strip_prefix("playlist:") {
                    let clean = pl.strip_prefix("VL").unwrap_or(pl);
                    return Ok(format!("{base_url}/playlists/{clean}"));
                }
                if let Some(ch) = folder.strip_prefix("channel:") {
                    return Ok(format!("{base_url}/channel/{ch}"));
                }
            }
            Ok(format!("{base_url}/trending?region={region}"))
        }
        FallbackFlavor::Invidious => {
            let page_num = cursor
                .and_then(|c| c.strip_prefix("inv:"))
                .and_then(|n| n.parse::<u32>().ok())
                .unwrap_or(1);
            if let Some(q) = q_trimmed {
                let enc_q = utf8_percent_encode(q, NON_ALPHANUMERIC);
                return Ok(format!(
                    "{base_url}/api/v1/search?q={enc_q}&page={page_num}&region={region}"
                ));
            }
            if let Some(folder) = folder_id {
                if let Some(pl) = folder.strip_prefix("playlist:") {
                    let clean = pl.strip_prefix("VL").unwrap_or(pl);
                    return Ok(format!("{base_url}/api/v1/playlists/{clean}"));
                }
                if let Some(ch) = folder.strip_prefix("channel:") {
                    return Ok(format!(
                        "{base_url}/api/v1/channels/{ch}/videos?page={page_num}"
                    ));
                }
            }
            Ok(format!("{base_url}/api/v1/trending?region={region}"))
        }
    }
}

pub fn build_fallback_player_url(base_url: &str, flavor: FallbackFlavor, video_id: &str) -> String {
    match flavor {
        FallbackFlavor::Piped => format!("{base_url}/streams/{video_id}"),
        FallbackFlavor::Invidious => format!("{base_url}/api/v1/videos/{video_id}"),
    }
}

pub fn parse_fallback_browse(
    root: &Value,
    flavor: FallbackFlavor,
    source_id: &str,
    folder_id: Option<&str>,
    query: Option<&str>,
    cursor: Option<&str>,
    origin_grant: Option<Id>,
) -> Result<SourcePage, String> {
    if let Some(err) = root.get("error").and_then(Value::as_str) {
        return Err(sanitize_text(err, 240));
    }

    let items = root
        .as_array()
        .or_else(|| root.get("items").and_then(Value::as_array))
        .or_else(|| root.get("relatedStreams").and_then(Value::as_array))
        .or_else(|| root.get("videos").and_then(Value::as_array))
        .ok_or_else(|| "实例响应缺少视频列表数组".to_owned())?;

    let mut entries = Vec::new();
    let mut seen = BTreeSet::new();

    for item in items.iter().take(40) {
        let Some(entry) = parse_fallback_item(item, origin_grant) else {
            continue;
        };
        if seen.insert(entry.id.clone()) {
            entries.push(entry);
        }
    }

    let next_page = match flavor {
        FallbackFlavor::Piped => root
            .get("nextpage")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty() && s.len() <= 2048)
            .and_then(|np| {
                let q = query.map(str::trim).filter(|s| !s.is_empty())?;
                Some(format!("piped:{q}::{np}"))
            }),
        FallbackFlavor::Invidious => {
            if query.is_some_and(|q| !q.trim().is_empty()) && entries.len() >= 15 {
                let cur = cursor
                    .and_then(|c| c.strip_prefix("inv:"))
                    .and_then(|n| n.parse::<u32>().ok())
                    .unwrap_or(1);
                Some(format!("inv:{}", cur.saturating_add(1)))
            } else {
                None
            }
        }
    };

    let title = root
        .get("name")
        .or_else(|| root.get("title"))
        .and_then(Value::as_str)
        .map(|s| sanitize_text(s, 120))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| format!("YouTube · {source_id}"));

    Ok(SourcePage {
        source_id: source_id.to_owned(),
        folder_id: folder_id.map(str::to_owned),
        parent_id: None,
        title,
        entries,
        next_page,
        authenticated: true,
        auth_hint: None,
        filters: Vec::new(),
        breadcrumbs: Vec::new(),
    })
}

fn parse_fallback_item(item: &Value, origin_grant: Option<Id>) -> Option<SourceEntry> {
    let item_type = item.get("type").and_then(Value::as_str).unwrap_or("stream");
    if item_type == "playlist" {
        let pl_id = item.get("playlistId").and_then(Value::as_str).or_else(|| {
            item.get("url")
                .and_then(Value::as_str)
                .and_then(|u| u.split("list=").nth(1))
                .and_then(|s| s.split('&').next())
        })?;
        let name = sanitize_text(
            item.get("name")
                .or_else(|| item.get("title"))
                .and_then(Value::as_str)?,
            220,
        );
        if name.is_empty() {
            return None;
        }
        return Some(SourceEntry {
            id: format!("playlist:{pl_id}"),
            name: format!("[片单] {name}"),
            kind: SourceEntryKind::Folder,
            size: None,
            modified_secs: None,
            duration: None,
            subtitle: item
                .get("uploaderName")
                .or_else(|| item.get("author"))
                .and_then(Value::as_str)
                .map(|s| sanitize_text(s, 100))
                .filter(|s| !s.is_empty()),
            variants: Vec::new(),
            thumbnail: None,
            badge: None,
            description: None,
            watched_ratio: None,
            actions: Vec::new(),
            playable_folder: false,
        });
    }
    if item_type == "channel" {
        let ch_id = item.get("authorId").and_then(Value::as_str).or_else(|| {
            item.get("url")
                .and_then(Value::as_str)
                .and_then(|u| u.strip_prefix("/channel/"))
        })?;
        if !is_valid_channel_id(ch_id) {
            return None;
        }
        let name = sanitize_text(
            item.get("name")
                .or_else(|| item.get("author"))
                .and_then(Value::as_str)?,
            200,
        );
        if name.is_empty() {
            return None;
        }
        return Some(SourceEntry {
            id: format!("channel:{ch_id}"),
            name: format!("[频道] {name}"),
            kind: SourceEntryKind::Folder,
            size: None,
            modified_secs: None,
            duration: None,
            subtitle: None,
            variants: Vec::new(),
            thumbnail: None,
            badge: None,
            description: None,
            watched_ratio: None,
            actions: Vec::new(),
            playable_folder: false,
        });
    }

    let video_id = item.get("videoId").and_then(Value::as_str).or_else(|| {
        item.get("url")
            .and_then(Value::as_str)
            .and_then(|u| u.split("v=").nth(1))
            .and_then(|s| s.split('&').next())
    })?;
    if !is_valid_video_id(video_id) {
        return None;
    }
    let name = sanitize_text(item.get("title")?.as_str()?, 240);
    if name.is_empty() {
        return None;
    }
    let author = item
        .get("uploaderName")
        .or_else(|| item.get("author"))
        .and_then(Value::as_str)
        .map(|s| sanitize_text(s, 100))
        .filter(|s| !s.is_empty());
    let dur = item
        .get("duration")
        .or_else(|| item.get("lengthSeconds"))
        .and_then(Value::as_f64);
    let is_live = item
        .get("isLive")
        .or_else(|| item.get("liveNow"))
        .and_then(Value::as_bool)
        .unwrap_or(false)
        || dur.is_some_and(|d| d < 0.0);

    let thumb_url = item
        .get("thumbnail")
        .and_then(Value::as_str)
        .filter(|u| u.starts_with("https://") || u.starts_with("http://"))
        .map(str::to_owned)
        .unwrap_or_else(|| format!("https://i.ytimg.com/vi/{video_id}/mqdefault.jpg"));
    let thumb_grant = if thumb_url.contains("ytimg.com") {
        None
    } else {
        origin_grant
    };

    Some(SourceEntry {
        id: format!("video:{video_id}"),
        name,
        kind: if is_live {
            SourceEntryKind::Live
        } else {
            SourceEntryKind::Video
        },
        size: None,
        modified_secs: None,
        duration: if is_live {
            None
        } else {
            dur.filter(|d| d.is_finite() && *d > 0.0 && *d <= 604_800.0)
        },
        subtitle: author,
        variants: Vec::new(),
        thumbnail: Some(RemoteResource {
            url: thumb_url,
            headers: Vec::new(),
            origin_grant: thumb_grant,
        }),
        badge: None,
        description: None,
        watched_ratio: None,
        actions: Vec::new(),
        playable_folder: false,
    })
}

pub fn parse_fallback_player(
    root: &Value,
    video_id: &str,
    origin_grant: Option<Id>,
) -> Result<PlayerData, String> {
    if let Some(err) = root
        .get("error")
        .or_else(|| root.get("message"))
        .and_then(Value::as_str)
        .filter(|_| root.get("videoStreams").is_none() && root.get("adaptiveFormats").is_none())
    {
        return Err(sanitize_text(err, 240));
    }

    let title = root
        .get("title")
        .and_then(Value::as_str)
        .map(|s| sanitize_text(s, 360))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| video_id.to_owned());
    let author = root
        .get("uploader")
        .or_else(|| root.get("author"))
        .and_then(Value::as_str)
        .map(|s| sanitize_text(s, 120))
        .unwrap_or_default();
    let duration_secs = root
        .get("duration")
        .or_else(|| root.get("lengthSeconds"))
        .and_then(Value::as_f64)
        .unwrap_or(0.0)
        .max(0.0);
    let is_live = root
        .get("livestream")
        .or_else(|| root.get("liveNow"))
        .and_then(Value::as_bool)
        .unwrap_or(false);

    let hls_manifest_url = root
        .get("hls")
        .or_else(|| root.get("hlsUrl"))
        .and_then(Value::as_str)
        .filter(|u| u.starts_with("https://") || u.starts_with("http://"))
        .map(str::to_owned);

    let mut video_streams = Vec::new();
    let mut audio_tracks = Vec::new();

    // Piped `videoStreams` + `audioStreams`
    if let Some(vs) = root.get("videoStreams").and_then(Value::as_array) {
        for v in vs {
            let Some(url) = v
                .get("url")
                .and_then(Value::as_str)
                .filter(|u| u.starts_with("https://") || u.starts_with("http://"))
            else {
                continue;
            };
            let height = v
                .get("height")
                .and_then(Value::as_u64)
                .or_else(|| {
                    v.get("quality").and_then(Value::as_str).and_then(|q| {
                        q.trim_end_matches(|c: char| !c.is_ascii_digit())
                            .parse()
                            .ok()
                    })
                })
                .unwrap_or(0) as u32;
            if height == 0 {
                continue;
            }
            let fps = v.get("fps").and_then(Value::as_u64).unwrap_or(30) as u32;
            let video_only = v.get("videoOnly").and_then(Value::as_bool).unwrap_or(true);
            let fmt_str = v
                .get("codec")
                .or_else(|| v.get("format"))
                .or_else(|| v.get("mimeType"))
                .and_then(Value::as_str)
                .unwrap_or("");
            let bitrate = v
                .get("bitrate")
                .and_then(Value::as_u64)
                .unwrap_or(1_000_000);
            video_streams.push(VideoTrackCandidate {
                url: url.to_owned(),
                height,
                fps,
                codec: classify_codec(fmt_str),
                bitrate,
                muxed_audio: !video_only,
            });
        }
    }
    if let Some(aus) = root.get("audioStreams").and_then(Value::as_array) {
        for a in aus {
            let Some(url) = a
                .get("url")
                .and_then(Value::as_str)
                .filter(|u| u.starts_with("https://") || u.starts_with("http://"))
            else {
                continue;
            };
            let mime = a
                .get("codec")
                .or_else(|| a.get("mimeType"))
                .and_then(Value::as_str)
                .unwrap_or("");
            let bitrate = a.get("bitrate").and_then(Value::as_u64).unwrap_or(128_000);
            let lang = a
                .get("audioTrackLocale")
                .or_else(|| a.get("audioTrackId"))
                .and_then(Value::as_str)
                .and_then(sanitize_lang);
            let display_name = a
                .get("audioTrackName")
                .and_then(Value::as_str)
                .map(|s| sanitize_text(s, 64))
                .filter(|s| !s.is_empty());
            audio_tracks.push(AudioTrackCandidate {
                url: url.to_owned(),
                bitrate,
                codec: if mime.to_ascii_lowercase().contains("opus") {
                    "opus"
                } else {
                    "aac"
                },
                lang,
                display_name,
                is_default: audio_tracks.is_empty(),
            });
        }
    }

    // Invidious `adaptiveFormats` + `formatStreams`
    if let Some(af) = root.get("adaptiveFormats").and_then(Value::as_array) {
        for f in af {
            let Some(url) = f
                .get("url")
                .and_then(Value::as_str)
                .filter(|u| u.starts_with("https://") || u.starts_with("http://"))
            else {
                continue;
            };
            let typ = f.get("type").and_then(Value::as_str).unwrap_or("");
            let bitrate = f
                .get("bitrate")
                .and_then(|b| {
                    b.as_u64()
                        .or_else(|| b.as_str().and_then(|s| s.parse().ok()))
                })
                .unwrap_or(128_000);
            if typ.starts_with("video/") {
                let height = f
                    .get("resolution")
                    .and_then(Value::as_str)
                    .and_then(|r| r.trim_end_matches('p').parse::<u32>().ok())
                    .unwrap_or(720);
                let fps = f.get("fps").and_then(Value::as_u64).unwrap_or(30) as u32;
                video_streams.push(VideoTrackCandidate {
                    url: url.to_owned(),
                    height,
                    fps,
                    codec: classify_codec(typ),
                    bitrate,
                    muxed_audio: false,
                });
            } else if typ.starts_with("audio/") {
                audio_tracks.push(AudioTrackCandidate {
                    url: url.to_owned(),
                    bitrate,
                    codec: if typ.contains("opus") { "opus" } else { "aac" },
                    lang: None,
                    display_name: None,
                    is_default: audio_tracks.is_empty(),
                });
            }
        }
    }
    if let Some(fs) = root.get("formatStreams").and_then(Value::as_array) {
        for f in fs {
            let Some(url) = f
                .get("url")
                .and_then(Value::as_str)
                .filter(|u| u.starts_with("https://") || u.starts_with("http://"))
            else {
                continue;
            };
            let height = f
                .get("resolution")
                .and_then(Value::as_str)
                .and_then(|r| r.trim_end_matches('p').parse::<u32>().ok())
                .unwrap_or(360);
            video_streams.push(VideoTrackCandidate {
                url: url.to_owned(),
                height,
                fps: 30,
                codec: "avc",
                bitrate: 500_000,
                muxed_audio: true,
            });
        }
    }

    let mut subtitles = Vec::new();
    for key in ["subtitles", "captions"] {
        if let Some(subs) = root.get(key).and_then(Value::as_array) {
            for (idx, sub) in subs.iter().take(24).enumerate() {
                let Some(url) = sub
                    .get("url")
                    .and_then(Value::as_str)
                    .filter(|u| u.starts_with("https://") || u.starts_with("http://"))
                else {
                    continue;
                };
                let lang = sub
                    .get("code")
                    .or_else(|| sub.get("language_code"))
                    .and_then(Value::as_str)
                    .and_then(sanitize_lang)
                    .unwrap_or_else(|| "und".into());
                let is_asr = sub
                    .get("autoGenerated")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let label = sub
                    .get("label")
                    .or_else(|| sub.get("name"))
                    .and_then(Value::as_str)
                    .map(|s| sanitize_text(s, 80))
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| lang.clone());
                subtitles.push(CaptionTrackMeta {
                    id: format!("yt_fb_cc_{idx}"),
                    label,
                    lang,
                    url: url.to_owned(),
                    user_agent: WEB_USER_AGENT,
                    is_asr,
                });
            }
        }
    }

    let mut chapters = Vec::new();
    if let Some(chs) = root.get("chapters").and_then(Value::as_array) {
        for ch in chs {
            let start = ch
                .get("start")
                .and_then(Value::as_f64)
                .map(|s| (s.max(0.0) * 1000.0) as u64);
            let ch_title = ch
                .get("title")
                .and_then(Value::as_str)
                .map(|s| sanitize_text(s, 200))
                .filter(|s| !s.is_empty());
            if let (Some(ms), Some(t)) = (start, ch_title)
                && chapters
                    .last()
                    .is_none_or(|prev: &Chapter| ms > prev.start_ms.0)
                && ms <= 7 * 86_400 * 1000
                && chapters.len() < 1000
            {
                chapters.push(Chapter {
                    start_ms: WireU64(ms),
                    title: t,
                });
            }
        }
    }
    if chapters.is_empty()
        && let Some(desc) = root.get("description").and_then(Value::as_str)
    {
        chapters = parse_chapters_from_description(desc, duration_secs);
    }

    Ok(PlayerData {
        video_id: video_id.to_owned(),
        title: if author.is_empty() {
            title
        } else {
            format!("{title} — {author}")
        },
        duration_secs,
        is_live,
        hls_manifest_url,
        video_streams,
        audio_tracks,
        subtitles,
        chapters,
        heatmap: Vec::new(),
        playlist: Vec::new(),
        headers: vec![("User-Agent".into(), WEB_USER_AGENT.into())],
        origin_grant,
    })
}

fn classify_codec(raw: &str) -> &'static str {
    let low = raw.to_ascii_lowercase();
    if low.contains("av01") || low.contains("av1") {
        "av1"
    } else if low.contains("vp9") || low.contains("vp09") || low.contains("webm") {
        "vp9"
    } else {
        "avc"
    }
}
