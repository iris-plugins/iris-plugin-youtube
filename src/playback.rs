//! Split-track adaptive video + multi-track audio `DirectHttp` assembly,
//! resolution/codec ranking, live HLS fallback, and description chapter parser.

use crate::{
    auth::Preferences,
    target::{sanitize_identifier, sanitize_lang, sanitize_text},
};
use iris_plugin_sdk::api::{
    SourceEntryKind, StreamVariant,
    v2::{
        Id, WireU64,
        enhance::{Chapter, HeatRange},
        source::{PlaylistEntry, ResolvedMedia},
        stream::{Attachment, RemoteResource, StreamSource, StreamSpec},
    },
};

const PUBLIC_ALLOWED_PORTS: &[u16] = &[80, 443, 8080, 8443];

#[derive(Clone, Debug)]
pub struct VideoTrackCandidate {
    pub url: String,
    pub height: u32,
    pub fps: u32,
    pub codec: &'static str,
    pub bitrate: u64,
    pub muxed_audio: bool,
}

#[derive(Clone, Debug)]
pub struct AudioTrackCandidate {
    pub url: String,
    pub bitrate: u64,
    pub codec: &'static str,
    pub lang: Option<String>,
    pub display_name: Option<String>,
    pub is_default: bool,
}

#[derive(Clone, Debug)]
pub struct CaptionTrackMeta {
    pub id: String,
    pub label: String,
    pub lang: String,
    pub url: String,
    pub user_agent: &'static str,
    pub is_asr: bool,
}

#[derive(Clone, Debug)]
pub struct PlayerData {
    pub video_id: String,
    pub title: String,
    pub duration_secs: f64,
    pub is_live: bool,
    pub hls_manifest_url: Option<String>,
    pub video_streams: Vec<VideoTrackCandidate>,
    pub audio_tracks: Vec<AudioTrackCandidate>,
    pub subtitles: Vec<CaptionTrackMeta>,
    pub chapters: Vec<Chapter>,
    pub heatmap: Vec<HeatRange>,
    pub playlist: Vec<PlaylistEntry>,
    pub headers: Vec<(String, String)>,
    pub origin_grant: Option<Id>,
}

impl PlayerData {
    pub fn has_playable_stream(&self) -> bool {
        self.hls_manifest_url.is_some()
            || !self.video_streams.is_empty()
            || !self.audio_tracks.is_empty()
    }
}

pub fn build_resolved_media(
    data: &PlayerData,
    source_id: Option<&str>,
    entry_id: Option<&str>,
    requested_variant: Option<&str>,
    prefs: &Preferences,
) -> Result<ResolvedMedia, String> {
    let title = sanitize_text(&data.title, 400);
    let clean_title = if title.is_empty() {
        data.video_id.clone()
    } else {
        title
    };
    let clean_source = source_id
        .filter(|s| !s.is_empty() && iris_plugin_sdk::api::is_valid_id(s))
        .map(str::to_owned);
    let clean_entry = entry_id.filter(|s| !s.is_empty()).map(str::to_owned);

    let url_ok = |u: &str| {
        (u.starts_with("https://") || u.starts_with("http://"))
            && (data.origin_grant.is_some() || url_port_allowed(u))
    };

    if data.is_live
        && let Some(hls) = data.hls_manifest_url.as_deref().filter(|u| url_ok(u))
    {
        return Ok(ResolvedMedia {
            stream: StreamSpec {
                source_id: clean_source,
                entry_id: clean_entry,
                title: Some(clean_title),
                kind: Some(SourceEntryKind::Live),
                is_live: true,
                source: StreamSource::DirectHttp {
                    primary: RemoteResource {
                        url: hls.to_owned(),
                        headers: data.headers.clone(),
                        origin_grant: data.origin_grant,
                    },
                    fallback_urls: Vec::new(),
                    identity: None,
                },
                variants: vec![StreamVariant {
                    id: "live_hls".into(),
                    label: "直播自适应 HLS".into(),
                }],
                active_variant: Some("live_hls".into()),
                audio_tracks: Vec::new(),
                subtitles: Vec::new(),
            },
            playlist: trim_playlist(&data.playlist),
            start_position_secs: None,
            chapters: Vec::new(),
            heat: Vec::new(),
            skip: Vec::new(),
        });
    }

    let mut sorted_audio: Vec<&AudioTrackCandidate> = data
        .audio_tracks
        .iter()
        .filter(|a| url_ok(&a.url))
        .collect();
    sorted_audio.sort_by(|a, b| {
        b.is_default
            .cmp(&a.is_default)
            .then_with(|| (b.codec == "opus").cmp(&(a.codec == "opus")))
            .then_with(|| b.bitrate.cmp(&a.bitrate))
    });

    // Audio-only mode (`variant == Some("audio")` or user preference `0`).
    let want_audio_only = requested_variant == Some("audio")
        || (requested_variant.is_none() && prefs.preferred_height == 0);
    if want_audio_only && let Some(best_audio) = sorted_audio.first() {
        let mut variants = build_video_variants(&data.video_streams, prefs, data.origin_grant)
            .into_iter()
            .map(|(v, _)| v)
            .collect::<Vec<_>>();
        variants.push(StreamVariant {
            id: "audio".into(),
            label: format!(
                "纯音频 · {}kbps {}",
                (best_audio.bitrate / 1000).max(48),
                best_audio.codec.to_uppercase()
            ),
        });
        return Ok(ResolvedMedia {
            stream: StreamSpec {
                source_id: clean_source,
                entry_id: clean_entry,
                title: Some(clean_title),
                kind: Some(SourceEntryKind::Audio),
                is_live: false,
                source: StreamSource::DirectHttp {
                    primary: RemoteResource {
                        url: best_audio.url.clone(),
                        headers: data.headers.clone(),
                        origin_grant: data.origin_grant,
                    },
                    fallback_urls: Vec::new(),
                    identity: None,
                },
                variants,
                active_variant: Some("audio".into()),
                audio_tracks: Vec::new(),
                subtitles: Vec::new(),
            },
            playlist: trim_playlist(&data.playlist),
            start_position_secs: None,
            chapters: Vec::new(),
            heat: Vec::new(),
            skip: Vec::new(),
        });
    }

    let candidates = build_video_variants(&data.video_streams, prefs, data.origin_grant);
    if candidates.is_empty() {
        if let Some(hls) = data.hls_manifest_url.as_deref().filter(|u| url_ok(u)) {
            return Ok(ResolvedMedia {
                stream: StreamSpec {
                    source_id: clean_source,
                    entry_id: clean_entry,
                    title: Some(clean_title),
                    kind: Some(SourceEntryKind::Video),
                    is_live: data.is_live,
                    source: StreamSource::DirectHttp {
                        primary: RemoteResource {
                            url: hls.to_owned(),
                            headers: data.headers.clone(),
                            origin_grant: data.origin_grant,
                        },
                        fallback_urls: Vec::new(),
                        identity: None,
                    },
                    variants: vec![StreamVariant {
                        id: "hls".into(),
                        label: "自适应 HLS".into(),
                    }],
                    active_variant: Some("hls".into()),
                    audio_tracks: Vec::new(),
                    subtitles: Vec::new(),
                },
                playlist: trim_playlist(&data.playlist),
                start_position_secs: None,
                chapters: Vec::new(),
                heat: Vec::new(),
                skip: Vec::new(),
            });
        }
        return Err("未能提取到可播放的视频流地址".into());
    }

    let max_h = if prefs.preferred_height == 0 {
        1080
    } else {
        prefs.preferred_height
    };
    let chosen_idx = requested_variant
        .and_then(|want| candidates.iter().position(|(v, _)| v.id == want))
        .or_else(|| {
            candidates
                .iter()
                .position(|(_, tr)| !tr.muxed_audio && tr.height <= max_h)
        })
        .or_else(|| candidates.iter().position(|(_, tr)| tr.height <= max_h))
        .unwrap_or(0);
    let (chosen_var, chosen_track) = &candidates[chosen_idx];

    let mut variants: Vec<StreamVariant> = candidates.iter().map(|(v, _)| v.clone()).collect();
    if let Some(best_audio) = sorted_audio.first()
        && variants.len() < 32
    {
        variants.push(StreamVariant {
            id: "audio".into(),
            label: format!(
                "纯音频 · {}kbps {}",
                (best_audio.bitrate / 1000).max(48),
                best_audio.codec.to_uppercase()
            ),
        });
    }

    let mut attachments = Vec::new();
    if !chosen_track.muxed_audio {
        for audio in sorted_audio {
            if attachments
                .iter()
                .any(|a: &Attachment| a.resource.url == audio.url)
            {
                continue;
            }
            let idx = attachments.len();
            let kbps = (audio.bitrate / 1000).max(48);
            let base_label = audio
                .display_name
                .as_deref()
                .filter(|s| !s.is_empty())
                .map(|name| format!("{name} · {kbps}kbps {}", audio.codec.to_uppercase()))
                .unwrap_or_else(|| format!("{kbps}kbps {}", audio.codec.to_uppercase()));
            let id = sanitize_identifier("aud", &format!("{idx}_{}", audio.codec));
            attachments.push(Attachment {
                id,
                label: sanitize_text(&base_label, 200),
                lang: audio.lang.as_deref().and_then(sanitize_lang),
                resource: RemoteResource {
                    url: audio.url.clone(),
                    headers: data.headers.clone(),
                    origin_grant: data.origin_grant,
                },
                default: idx == 0,
            });
            if attachments.len() >= 4 {
                break;
            }
        }
    }

    let resource_grant = if chosen_track.url.contains("googlevideo.com") {
        None
    } else {
        data.origin_grant
    };

    Ok(ResolvedMedia {
        stream: StreamSpec {
            source_id: clean_source,
            entry_id: clean_entry,
            title: Some(clean_title),
            kind: Some(SourceEntryKind::Video),
            is_live: false,
            source: StreamSource::DirectHttp {
                primary: RemoteResource {
                    url: chosen_track.url.clone(),
                    headers: data.headers.clone(),
                    origin_grant: resource_grant,
                },
                fallback_urls: Vec::new(),
                identity: None,
            },
            variants,
            active_variant: Some(chosen_var.id.clone()),
            audio_tracks: attachments,
            subtitles: Vec::new(),
        },
        playlist: trim_playlist(&data.playlist),
        start_position_secs: None,
        chapters: Vec::new(),
        heat: Vec::new(),
        skip: Vec::new(),
    })
}

fn build_video_variants<'a>(
    streams: &'a [VideoTrackCandidate],
    prefs: &Preferences,
    origin_grant: Option<Id>,
) -> Vec<(StreamVariant, &'a VideoTrackCandidate)> {
    let mut valid: Vec<&VideoTrackCandidate> = streams
        .iter()
        .filter(|v| {
            (v.url.starts_with("https://") || v.url.starts_with("http://"))
                && (origin_grant.is_some() || url_port_allowed(&v.url))
        })
        .collect();

    valid.sort_by(|a, b| {
        // Prefer split adaptive tracks over low-res muxed fallbacks when heights are >= 720p.
        (!a.muxed_audio)
            .cmp(&(!b.muxed_audio))
            .then_with(|| b.height.cmp(&a.height))
            .then_with(|| (b.fps >= 50).cmp(&(a.fps >= 50)))
            .then_with(|| {
                codec_rank(b.codec, &prefs.preferred_codec)
                    .cmp(&codec_rank(a.codec, &prefs.preferred_codec))
            })
            .then_with(|| b.bitrate.cmp(&a.bitrate))
    });

    let mut out: Vec<(StreamVariant, &VideoTrackCandidate)> = Vec::new();
    for tr in valid {
        let fps_tag = if tr.fps >= 50 {
            format!("{}P{}", tr.height, tr.fps)
        } else {
            format!("{}P", tr.height)
        };
        let mode_tag = if tr.muxed_audio { "mux" } else { "dash" };
        let id = format!(
            "v.{}.{}.{}",
            fps_tag.to_ascii_lowercase(),
            tr.codec,
            mode_tag
        );
        if out.iter().any(|(v, _)| v.id == id) {
            continue;
        }
        let label = if tr.muxed_audio {
            format!("{fps_tag} · {} (合并轨)", tr.codec.to_uppercase())
        } else {
            format!("{fps_tag} · {}", tr.codec.to_uppercase())
        };
        out.push((StreamVariant { id, label }, tr));
        if out.len() >= 15 {
            break;
        }
    }
    out
}

fn codec_rank(codec: &str, preferred: &str) -> u8 {
    if codec.eq_ignore_ascii_case(preferred) {
        3
    } else {
        match codec {
            "vp9" => 2,
            "avc" => 1,
            _ => 0,
        }
    }
}

fn url_port_allowed(url: &str) -> bool {
    let default = if url.starts_with("https://") || url.starts_with("HTTPS://") {
        443
    } else {
        80
    };
    let authority = url
        .split("://")
        .nth(1)
        .unwrap_or("")
        .split('/')
        .next()
        .unwrap_or("");
    let host_port = authority.rsplit('@').next().unwrap_or(authority);
    let port = if let Some(after_bracket) = host_port.strip_prefix('[') {
        after_bracket
            .split_once("]:")
            .and_then(|(_, p)| p.parse::<u16>().ok())
            .unwrap_or(default)
    } else {
        host_port
            .rsplit_once(':')
            .and_then(|(_, p)| p.parse::<u16>().ok())
            .unwrap_or(default)
    };
    PUBLIC_ALLOWED_PORTS.contains(&port)
}

pub fn trim_playlist(items: &[PlaylistEntry]) -> Vec<PlaylistEntry> {
    let mut out = Vec::new();
    let mut bytes = 0usize;
    for item in items.iter().take(48) {
        if !iris_plugin_sdk::api::is_valid_id(&item.source_id) || item.entry_id.is_empty() {
            continue;
        }
        let clean_title = sanitize_text(&item.title, 200);
        let entry = PlaylistEntry {
            source_id: item.source_id.clone(),
            entry_id: item.entry_id.clone(),
            title: if clean_title.is_empty() {
                item.entry_id.clone()
            } else {
                clean_title
            },
            kind: None,
            duration: None,
            subtitle: None,
        };
        let len = entry.source_id.len() + entry.entry_id.len() + entry.title.len() + 64;
        if bytes + len > 16 * 1024 {
            break;
        }
        bytes += len;
        out.push(entry);
    }
    out
}

/// Parses standard YouTube description chapter lines (e.g. `00:00 Intro`, `1:02:15 Summary`).
pub fn parse_chapters_from_description(description: &str, duration_secs: f64) -> Vec<Chapter> {
    let max_ms = if duration_secs > 0.0 {
        (duration_secs * 1000.0) as u64
    } else {
        7 * 86_400 * 1000
    };
    let mut chapters: Vec<Chapter> = Vec::new();
    for line in description.lines().take(400) {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Some((ts_ms, rest)) = extract_line_timestamp(trimmed) else {
            continue;
        };
        if ts_ms >= max_ms || ts_ms > 7 * 86_400 * 1000 {
            continue;
        }
        let clean = sanitize_text(
            rest.trim_matches(|c: char| matches!(c, '-' | '–' | '—' | ':' | '|' | ')' | ']' | ' ')),
            200,
        );
        if clean.is_empty() {
            continue;
        }
        if chapters.last().is_none_or(|prev| ts_ms > prev.start_ms.0) && chapters.len() < 1000 {
            chapters.push(Chapter {
                start_ms: WireU64(ts_ms),
                title: clean,
            });
        }
    }
    // Valid YouTube description chapters require at least 2 entries starting near 00:00.
    if chapters.len() >= 2 && chapters[0].start_ms.0 <= 10_000 {
        chapters
    } else {
        Vec::new()
    }
}

fn extract_line_timestamp(line: &str) -> Option<(u64, &str)> {
    let stripped = line.trim_start_matches(['(', '[', '•', '*', '-', ' ']);
    let token_end = stripped
        .find(|c: char| !c.is_ascii_digit() && c != ':')
        .unwrap_or(stripped.len());
    let token = &stripped[..token_end];
    if !token.contains(':') {
        return None;
    }
    let mut secs = 0u64;
    let mut parts = 0usize;
    for seg in token.split(':') {
        if seg.is_empty() || seg.len() > 3 {
            return None;
        }
        let v = seg.parse::<u64>().ok()?;
        if parts > 0 && v >= 60 {
            return None;
        }
        secs = secs.checked_mul(60)?.checked_add(v)?;
        parts += 1;
        if parts > 3 {
            return None;
        }
    }
    (parts >= 2).then_some((secs * 1000, &stripped[token_end..]))
}
