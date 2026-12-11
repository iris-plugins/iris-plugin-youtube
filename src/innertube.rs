//! YouTube InnerTube v1 client profiles (`ANDROID`, `IOS`, `WEB`), request
//! builders, and bounded recursive renderer parsers for Browse, Search, Player,
//! and Next endpoints.

use crate::{
    auth::{
        ANDROID_USER_AGENT, IOS_USER_AGENT, Preferences, StoredSession, WEB_ORIGIN, WEB_USER_AGENT,
    },
    playback::{
        AudioTrackCandidate, CaptionTrackMeta, PlayerData, VideoTrackCandidate,
        parse_chapters_from_description,
    },
    target::{is_valid_channel_id, is_valid_video_id, sanitize_lang, sanitize_text},
};
use iris_plugin_sdk::api::{
    SelectOption, SourceEntryKind,
    v2::{
        WireU64,
        enhance::{Chapter, HeatRange},
        source::{PlaylistEntry, SourceEntry, SourceFilter, SourcePage},
        stream::RemoteResource,
    },
};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

const INNERTUBE_BASE: &str = "https://www.youtube.com/youtubei/v1";
const MAX_PARSE_DEPTH: usize = 48;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InnerTubeClient {
    Android,
    Ios,
    Web,
}

impl InnerTubeClient {
    pub fn user_agent(self) -> &'static str {
        match self {
            Self::Android => ANDROID_USER_AGENT,
            Self::Ios => IOS_USER_AGENT,
            Self::Web => WEB_USER_AGENT,
        }
    }

    fn client_id(self) -> &'static str {
        match self {
            Self::Android => "3",
            Self::Ios => "5",
            Self::Web => "1",
        }
    }

    fn client_version(self) -> &'static str {
        match self {
            Self::Android => "20.10.38",
            Self::Ios => "20.10.4",
            Self::Web => "2.20250220.01.00",
        }
    }

    fn context_json(self, region: &str) -> Value {
        let gl = if region.len() == 2 && region.bytes().all(|b| b.is_ascii_alphabetic()) {
            region
        } else {
            "US"
        };
        match self {
            Self::Android => json!({
                "client": {
                    "clientName": "ANDROID",
                    "clientVersion": self.client_version(),
                    "androidSdkVersion": 34,
                    "osName": "Android",
                    "osVersion": "14",
                    "hl": "zh-CN",
                    "gl": gl,
                    "utcOffsetMinutes": 480
                }
            }),
            Self::Ios => json!({
                "client": {
                    "clientName": "IOS",
                    "clientVersion": self.client_version(),
                    "deviceMake": "Apple",
                    "deviceModel": "iPhone16,2",
                    "osName": "iPhone",
                    "osVersion": "18.3.2.22D82",
                    "hl": "zh-CN",
                    "gl": gl,
                    "utcOffsetMinutes": 480
                }
            }),
            Self::Web => json!({
                "client": {
                    "clientName": "WEB",
                    "clientVersion": self.client_version(),
                    "hl": "zh-CN",
                    "gl": gl,
                    "utcOffsetMinutes": 480
                }
            }),
        }
    }

    pub fn headers(
        self,
        session: &StoredSession,
        include_auth: bool,
        now_secs: u64,
    ) -> Vec<(String, String)> {
        let mut headers = vec![
            ("User-Agent".into(), self.user_agent().into()),
            ("Content-Type".into(), "application/json".into()),
            ("Accept".into(), "application/json".into()),
            ("Origin".into(), WEB_ORIGIN.into()),
            ("Referer".into(), format!("{WEB_ORIGIN}/")),
            ("X-YouTube-Client-Name".into(), self.client_id().into()),
            (
                "X-YouTube-Client-Version".into(),
                self.client_version().into(),
            ),
        ];
        if include_auth && session.is_authenticated() {
            if let Some(cookie) = session.cookie_header() {
                headers.push(("Cookie".into(), cookie));
            }
            if let Some(auth) = session.authorization_header(WEB_ORIGIN, now_secs) {
                headers.push(("Authorization".into(), auth));
                headers.push(("X-Origin".into(), WEB_ORIGIN.into()));
                headers.push(("X-Goog-AuthUser".into(), "0".into()));
            }
        }
        headers
    }

    pub fn media_headers(self) -> Vec<(String, String)> {
        vec![
            ("User-Agent".into(), self.user_agent().into()),
            ("Origin".into(), WEB_ORIGIN.into()),
            ("Referer".into(), format!("{WEB_ORIGIN}/")),
        ]
    }
}

pub struct InnerTubeRequest {
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    pub is_search: bool,
}

pub fn build_discovery_search_request(
    source_id: &str,
    session: &StoredSession,
    prefs: &Preferences,
    now_secs: u64,
) -> InnerTubeRequest {
    let zh_region = matches!(
        prefs.region.to_ascii_uppercase().as_str(),
        "CN" | "TW" | "HK" | "MO" | "SG"
    );
    let (query, params) = match source_id {
        "live" => ("live news music gaming", Some("EgJAAQ==")),
        "trending" => (
            if zh_region {
                "热门 4K 音乐 科技 纪录片 影视"
            } else {
                "trending 4K music tech documentary gaming"
            },
            Some("EgIQAQ=="),
        ),
        _ => (
            if zh_region {
                "精选 4K HDR 音乐 科技 自然 动画"
            } else {
                "4K HDR nature music tech open movie"
            },
            Some("EgIQAQ=="),
        ),
    };
    let mut payload = json!({
        "context": InnerTubeClient::Web.context_json(&prefs.region),
        "query": query,
    });
    if let Some(p) = params {
        payload["params"] = Value::String(p.into());
    }
    InnerTubeRequest {
        url: format!("{INNERTUBE_BASE}/search?prettyPrint=false"),
        headers: InnerTubeClient::Web.headers(session, session.is_authenticated(), now_secs),
        body: serde_json::to_vec(&payload).unwrap_or_default(),
        is_search: true,
    }
}

#[allow(clippy::too_many_arguments)]
pub fn plan_browse_or_search(
    source_id: &str,
    folder_id: Option<&str>,
    cursor: Option<&str>,
    query: Option<&str>,
    filters: &BTreeMap<String, String>,
    session: &StoredSession,
    prefs: &Preferences,
    now_secs: u64,
) -> Result<InnerTubeRequest, String> {
    let requires_auth = matches!(source_id, "subscriptions" | "playlists" | "history");
    if requires_auth && !session.is_authenticated() {
        return Err("此栏目需要登录 YouTube 账号（点击「登录」导入 Cookie 或 OAuth 令牌）".into());
    }

    if let Some(cont) = cursor.and_then(|c| c.strip_prefix("it:")) {
        let (endpoint, token, is_search) = if let Some(search_tok) = cont.strip_prefix("search:") {
            ("search", search_tok, true)
        } else {
            ("browse", cont, false)
        };
        let payload = json!({
            "context": InnerTubeClient::Web.context_json(&prefs.region),
            "continuation": token,
        });
        return Ok(InnerTubeRequest {
            url: format!("{INNERTUBE_BASE}/{endpoint}?prettyPrint=false"),
            headers: InnerTubeClient::Web.headers(session, true, now_secs),
            body: serde_json::to_vec(&payload).unwrap_or_default(),
            is_search,
        });
    }

    let trimmed_query = query.map(str::trim).filter(|q| !q.is_empty());
    if let Some(q) = trimmed_query {
        let kind_filter = filters
            .get("type")
            .map(String::as_str)
            .unwrap_or(if source_id == "live" { "live" } else { "all" });
        // Standard YouTube protobuf search filter `sp` tokens:
        let sp = match kind_filter {
            "video" => Some("EgIQAQ%3D%3D"),
            "live" => Some("EgJAAQ%3D%3D"),
            "playlist" => Some("EgIQAw%3D%3D"),
            "channel" => Some("EgIQAg%3D%3D"),
            _ => None,
        };
        let mut payload = json!({
            "context": InnerTubeClient::Web.context_json(&prefs.region),
            "query": q,
        });
        if let Some(sp_raw) = sp {
            payload["params"] = Value::String(sp_raw.replace("%3D", "="));
        }
        return Ok(InnerTubeRequest {
            url: format!("{INNERTUBE_BASE}/search?prettyPrint=false"),
            headers: InnerTubeClient::Web.headers(session, session.is_authenticated(), now_secs),
            body: serde_json::to_vec(&payload).unwrap_or_default(),
            is_search: true,
        });
    }

    if let Some(folder) = folder_id {
        let (browse_id, params) = if let Some(pl) = folder.strip_prefix("playlist:") {
            let vl = if pl.starts_with("VL") {
                pl.to_owned()
            } else {
                format!("VL{pl}")
            };
            (vl, None)
        } else if let Some(ch) = folder.strip_prefix("channel:") {
            // `EgZ2aWRlb3PyBgQKAjoA` selects the Channel -> Videos tab.
            (ch.to_owned(), Some("EgZ2aWRlb3PyBgQKAjoA"))
        } else {
            (folder.to_owned(), None)
        };
        let mut payload = json!({
            "context": InnerTubeClient::Web.context_json(&prefs.region),
            "browseId": browse_id,
        });
        if let Some(p) = params {
            payload["params"] = Value::String(p.into());
        }
        return Ok(InnerTubeRequest {
            url: format!("{INNERTUBE_BASE}/browse?prettyPrint=false"),
            headers: InnerTubeClient::Web.headers(session, session.is_authenticated(), now_secs),
            body: serde_json::to_vec(&payload).unwrap_or_default(),
            is_search: false,
        });
    }

    // YouTube retired `FEtrending` globally (HTTP 400) and blanks `FEwhat_to_watch`
    // (`feedNudgeRenderer`) for unauthenticated visitors; serve a rich InnerTube
    // discovery search feed directly instead of failing over to third-party Piped.
    if source_id == "live"
        || source_id == "trending"
        || (source_id == "home" && !session.is_authenticated())
    {
        return Ok(build_discovery_search_request(
            source_id, session, prefs, now_secs,
        ));
    }

    let browse_id = match source_id {
        "home" => "FEwhat_to_watch",
        "subscriptions" => "FEsubscriptions",
        "playlists" => "FElibrary",
        "history" => "FEhistory",
        _ => "FEwhat_to_watch",
    };
    let payload = json!({
        "context": InnerTubeClient::Web.context_json(&prefs.region),
        "browseId": browse_id,
    });
    Ok(InnerTubeRequest {
        url: format!("{INNERTUBE_BASE}/browse?prettyPrint=false"),
        headers: InnerTubeClient::Web.headers(session, true, now_secs),
        body: serde_json::to_vec(&payload).unwrap_or_default(),
        is_search: false,
    })
}

pub fn build_player_request(
    video_id: &str,
    playlist_id: Option<&str>,
    client: InnerTubeClient,
    session: &StoredSession,
    prefs: &Preferences,
    now_secs: u64,
) -> InnerTubeRequest {
    let mut payload = json!({
        "context": client.context_json(&prefs.region),
        "videoId": video_id,
        "contentCheckOk": true,
        "racyCheckOk": true,
    });
    if let Some(pl) = playlist_id.filter(|s| !s.is_empty()) {
        payload["playlistId"] = Value::String(pl.to_owned());
    }
    let include_auth = session.is_authenticated() && matches!(client, InnerTubeClient::Web);
    InnerTubeRequest {
        url: format!("{INNERTUBE_BASE}/player?prettyPrint=false"),
        headers: client.headers(session, include_auth, now_secs),
        body: serde_json::to_vec(&payload).unwrap_or_default(),
        is_search: false,
    }
}

pub fn build_next_request(
    video_id: &str,
    playlist_id: Option<&str>,
    session: &StoredSession,
    prefs: &Preferences,
    now_secs: u64,
) -> InnerTubeRequest {
    let mut payload = json!({
        "context": InnerTubeClient::Web.context_json(&prefs.region),
        "videoId": video_id,
    });
    if let Some(pl) = playlist_id.filter(|s| !s.is_empty()) {
        payload["playlistId"] = Value::String(pl.to_owned());
    }
    InnerTubeRequest {
        url: format!("{INNERTUBE_BASE}/next?prettyPrint=false"),
        headers: InnerTubeClient::Web.headers(session, session.is_authenticated(), now_secs),
        body: serde_json::to_vec(&payload).unwrap_or_default(),
        is_search: false,
    }
}

pub fn build_account_menu_request(
    session: &StoredSession,
    prefs: &Preferences,
    now_secs: u64,
) -> InnerTubeRequest {
    let payload = json!({
        "context": InnerTubeClient::Web.context_json(&prefs.region),
    });
    InnerTubeRequest {
        url: format!("{INNERTUBE_BASE}/account/account_menu?prettyPrint=false"),
        headers: InnerTubeClient::Web.headers(session, true, now_secs),
        body: serde_json::to_vec(&payload).unwrap_or_default(),
        is_search: false,
    }
}

pub fn parse_account_name(root: &Value) -> Option<String> {
    let mut found = None;
    walk_account_name(root, 0, &mut found);
    found
}

fn walk_account_name(node: &Value, depth: usize, out: &mut Option<String>) {
    if depth > MAX_PARSE_DEPTH || out.is_some() {
        return;
    }
    match node {
        Value::Object(map) => {
            if let Some(hdr) = map.get("activeAccountHeaderRenderer")
                && let Some(name) = extract_runs_text(hdr.get("accountName"))
            {
                let clean = sanitize_text(&name, 64);
                if !clean.is_empty() {
                    *out = Some(clean);
                    return;
                }
            }
            for val in map.values() {
                walk_account_name(val, depth + 1, out);
                if out.is_some() {
                    return;
                }
            }
        }
        Value::Array(arr) => {
            for val in arr {
                walk_account_name(val, depth + 1, out);
                if out.is_some() {
                    return;
                }
            }
        }
        _ => {}
    }
}

pub fn parse_browse_or_search_page(
    root: &Value,
    source_id: &str,
    folder_id: Option<&str>,
    is_search: bool,
    filters: &BTreeMap<String, String>,
    authenticated: bool,
) -> Result<SourcePage, String> {
    if let Some(err_msg) = root
        .pointer("/error/message")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        return Err(sanitize_text(err_msg, 240));
    }

    let mut entries = Vec::new();
    let mut seen_ids = BTreeSet::new();
    let mut continuation = None;

    if source_id == "playlists" && folder_id.is_none() && !is_search {
        for (pl_id, name, sub) in [
            ("playlist:VLWL", "稍后观看 (Watch Later)", "个人待看队列"),
            (
                "playlist:VLLL",
                "顶过的视频 (Liked Videos)",
                "已点赞收藏的视频",
            ),
        ] {
            seen_ids.insert(pl_id.to_owned());
            entries.push(SourceEntry {
                id: pl_id.to_owned(),
                name: name.to_owned(),
                kind: SourceEntryKind::Folder,
                size: None,
                modified_secs: None,
                duration: None,
                subtitle: Some(sub.to_owned()),
                variants: Vec::new(),
                thumbnail: None,
                badge: None,
                description: None,
                watched_ratio: None,
                actions: Vec::new(),
                playable_folder: false,
            });
        }
    }

    collect_entries(root, 0, &mut entries, &mut seen_ids, &mut continuation);

    let title = root
        .pointer("/header/c4TabbedHeaderRenderer/title")
        .and_then(Value::as_str)
        .map(|s| sanitize_text(s, 120))
        .or_else(|| {
            root.pointer("/metadata/playlistMetadataRenderer/title")
                .and_then(Value::as_str)
                .map(|s| sanitize_text(s, 120))
        })
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| default_source_title(source_id).to_owned());

    let next_page = continuation.map(|tok| {
        if is_search {
            format!("it:search:{tok}")
        } else {
            format!("it:{tok}")
        }
    });

    let page_filters = if is_search || matches!(source_id, "home" | "live") {
        let selected = filters.get("type").cloned().unwrap_or_else(|| {
            if source_id == "live" {
                "live".into()
            } else {
                "all".into()
            }
        });
        vec![SourceFilter {
            id: "type".into(),
            label: "检索类型".into(),
            options: vec![
                SelectOption {
                    value: "all".into(),
                    label: "全部".into(),
                },
                SelectOption {
                    value: "video".into(),
                    label: "视频".into(),
                },
                SelectOption {
                    value: "live".into(),
                    label: "直播".into(),
                },
                SelectOption {
                    value: "playlist".into(),
                    label: "片单".into(),
                },
                SelectOption {
                    value: "channel".into(),
                    label: "频道".into(),
                },
            ],
            selected: Some(selected),
            required: false,
        }]
    } else {
        Vec::new()
    };

    Ok(SourcePage {
        source_id: source_id.to_owned(),
        folder_id: folder_id.map(str::to_owned),
        parent_id: None,
        title,
        entries,
        next_page,
        authenticated,
        auth_hint: (!authenticated
            && matches!(source_id, "subscriptions" | "playlists" | "history"))
        .then(|| "请先登录 YouTube 账号以同步个人订阅与片单".into()),
        filters: page_filters,
        breadcrumbs: Vec::new(),
    })
}

fn default_source_title(source_id: &str) -> &'static str {
    match source_id {
        "home" => "YouTube · 首页",
        "trending" => "YouTube · 趋势",
        "subscriptions" => "YouTube · 订阅",
        "playlists" => "YouTube · 片单",
        "history" => "YouTube · 历史",
        "live" => "YouTube · 直播",
        _ => "YouTube",
    }
}

fn collect_entries(
    node: &Value,
    depth: usize,
    entries: &mut Vec<SourceEntry>,
    seen: &mut BTreeSet<String>,
    continuation: &mut Option<String>,
) {
    if depth > MAX_PARSE_DEPTH || entries.len() >= 40 {
        return;
    }
    match node {
        Value::Object(map) => {
            for key in [
                "videoRenderer",
                "compactVideoRenderer",
                "gridVideoRenderer",
                "playlistVideoRenderer",
                "reelItemRenderer",
            ] {
                if let Some(v) = map.get(key) {
                    if let Some(entry) = parse_video_renderer(v)
                        && seen.insert(entry.id.clone())
                    {
                        entries.push(entry);
                    }
                    return;
                }
            }
            if let Some(lockup) = map.get("lockupViewModel") {
                if let Some(entry) = parse_lockup_view_model(lockup)
                    && seen.insert(entry.id.clone())
                {
                    entries.push(entry);
                }
                return;
            }
            for key in [
                "playlistRenderer",
                "gridPlaylistRenderer",
                "compactPlaylistRenderer",
            ] {
                if let Some(pl) = map.get(key) {
                    if let Some(entry) = parse_playlist_renderer(pl)
                        && seen.insert(entry.id.clone())
                    {
                        entries.push(entry);
                    }
                    return;
                }
            }
            if let Some(ch) = map.get("channelRenderer") {
                if let Some(entry) = parse_channel_renderer(ch)
                    && seen.insert(entry.id.clone())
                {
                    entries.push(entry);
                }
                return;
            }
            if continuation.is_none()
                && let Some(cont) = map.get("continuationItemRenderer")
                && let Some(tok) = cont
                    .pointer("/continuationEndpoint/continuationCommand/token")
                    .or_else(|| {
                        cont.pointer(
                            "/continuationEndpoint/commandExecutorCommand/commands/0/continuationCommand/token",
                        )
                    })
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty() && s.len() <= 3500)
            {
                *continuation = Some(tok.to_owned());
                return;
            }
            for val in map.values() {
                collect_entries(val, depth + 1, entries, seen, continuation);
                if entries.len() >= 40 {
                    return;
                }
            }
        }
        Value::Array(arr) => {
            for val in arr {
                collect_entries(val, depth + 1, entries, seen, continuation);
                if entries.len() >= 40 {
                    return;
                }
            }
        }
        _ => {}
    }
}

fn parse_video_renderer(v: &Value) -> Option<SourceEntry> {
    let video_id = v.get("videoId")?.as_str()?;
    if !is_valid_video_id(video_id) {
        return None;
    }
    let raw_title = extract_runs_text(v.get("title")).or_else(|| {
        v.pointer("/headline/simpleText")
            .and_then(Value::as_str)
            .map(str::to_owned)
    })?;
    let name = sanitize_text(&raw_title, 240);
    if name.is_empty() {
        return None;
    }

    let author = extract_runs_text(v.get("ownerText"))
        .or_else(|| extract_runs_text(v.get("longBylineText")))
        .or_else(|| extract_runs_text(v.get("shortBylineText")));
    let views = extract_runs_text(v.get("shortViewCountText"))
        .or_else(|| extract_runs_text(v.get("viewCountText")));
    let published = extract_runs_text(v.get("publishedTimeText"));

    let mut sub_parts = Vec::new();
    for part in [author, views, published].into_iter().flatten() {
        let clean = sanitize_text(&part, 80);
        if !clean.is_empty() {
            sub_parts.push(clean);
        }
    }

    let duration_secs = v
        .get("lengthSeconds")
        .and_then(|s| {
            s.as_str()
                .and_then(|x| x.parse::<f64>().ok())
                .or_else(|| s.as_f64())
        })
        .or_else(|| extract_runs_text(v.get("lengthText")).and_then(|t| parse_colon_duration(&t)));

    let is_live = v
        .get("badges")
        .and_then(Value::as_array)
        .is_some_and(|arr| {
            arr.iter().any(|b| {
                b.pointer("/metadataBadgeRenderer/style")
                    .and_then(Value::as_str)
                    .is_some_and(|s| s.contains("LIVE"))
            })
        })
        || (duration_secs.is_none()
            && v.get("thumbnailOverlays")
                .and_then(Value::as_array)
                .is_some_and(|arr| {
                    arr.iter().any(|o| {
                        o.pointer("/thumbnailOverlayTimeStatusRenderer/style")
                            .and_then(Value::as_str)
                            == Some("LIVE")
                    })
                }));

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
            duration_secs.filter(|d| d.is_finite() && *d > 0.0 && *d <= 604_800.0)
        },
        subtitle: (!sub_parts.is_empty()).then(|| sub_parts.join(" · ")),
        variants: Vec::new(),
        thumbnail: Some(RemoteResource {
            url: format!("https://i.ytimg.com/vi/{video_id}/mqdefault.jpg"),
            headers: Vec::new(),
            origin_grant: None,
        }),
        badge: None,
        description: None,
        watched_ratio: None,
        actions: Vec::new(),
        playable_folder: false,
    })
}

fn parse_lockup_view_model(lockup: &Value) -> Option<SourceEntry> {
    let content_id = lockup.get("contentId")?.as_str()?;
    let content_type = lockup
        .get("contentType")
        .and_then(Value::as_str)
        .unwrap_or("LOCKUP_CONTENT_TYPE_VIDEO");
    let raw_title = lockup
        .pointer("/metadata/lockupMetadataViewModel/title/content")
        .and_then(Value::as_str)?;
    let name = sanitize_text(raw_title, 240);
    if name.is_empty() {
        return None;
    }
    let subtitle = lockup
        .pointer(
            "/metadata/lockupMetadataViewModel/metadata/contentMetadataViewModel/metadataRows/0/metadataParts/0/text/content",
        )
        .and_then(Value::as_str)
        .map(|s| sanitize_text(s, 120))
        .filter(|s| !s.is_empty());

    if content_type.contains("PLAYLIST") {
        return Some(SourceEntry {
            id: format!("playlist:{content_id}"),
            name,
            kind: SourceEntryKind::Folder,
            size: None,
            modified_secs: None,
            duration: None,
            subtitle,
            variants: Vec::new(),
            thumbnail: None,
            badge: None,
            description: None,
            watched_ratio: None,
            actions: Vec::new(),
            playable_folder: false,
        });
    }
    if !is_valid_video_id(content_id) {
        return None;
    }
    Some(SourceEntry {
        id: format!("video:{content_id}"),
        name,
        kind: SourceEntryKind::Video,
        size: None,
        modified_secs: None,
        duration: None,
        subtitle,
        variants: Vec::new(),
        thumbnail: Some(RemoteResource {
            url: format!("https://i.ytimg.com/vi/{content_id}/mqdefault.jpg"),
            headers: Vec::new(),
            origin_grant: None,
        }),
        badge: None,
        description: None,
        watched_ratio: None,
        actions: Vec::new(),
        playable_folder: false,
    })
}

fn parse_playlist_renderer(pl: &Value) -> Option<SourceEntry> {
    let playlist_id = pl.get("playlistId")?.as_str()?;
    if playlist_id.is_empty()
        || playlist_id.len() > 128
        || !playlist_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
    {
        return None;
    }
    let raw_title = extract_runs_text(pl.get("title"))?;
    let name = sanitize_text(&raw_title, 240);
    if name.is_empty() {
        return None;
    }
    let count = extract_runs_text(pl.get("videoCountText")).or_else(|| {
        pl.get("videoCount")
            .and_then(Value::as_str)
            .map(|c| format!("{c} 个视频"))
    });
    let author = extract_runs_text(pl.get("shortBylineText"))
        .or_else(|| extract_runs_text(pl.get("longBylineText")));
    let sub: Vec<String> = [author, count]
        .into_iter()
        .flatten()
        .map(|s| sanitize_text(&s, 80))
        .filter(|s| !s.is_empty())
        .collect();
    Some(SourceEntry {
        id: format!("playlist:{playlist_id}"),
        name: format!("[片单] {name}"),
        kind: SourceEntryKind::Folder,
        size: None,
        modified_secs: None,
        duration: None,
        subtitle: (!sub.is_empty()).then(|| sub.join(" · ")),
        variants: Vec::new(),
        thumbnail: None,
        badge: None,
        description: None,
        watched_ratio: None,
        actions: Vec::new(),
        playable_folder: false,
    })
}

fn parse_channel_renderer(ch: &Value) -> Option<SourceEntry> {
    let channel_id = ch.get("channelId")?.as_str()?;
    if !is_valid_channel_id(channel_id) {
        return None;
    }
    let raw_title = extract_runs_text(ch.get("title"))?;
    let name = sanitize_text(&raw_title, 200);
    if name.is_empty() {
        return None;
    }
    let subs = extract_runs_text(ch.get("subscriberCountText"))
        .or_else(|| extract_runs_text(ch.get("videoCountText")));
    Some(SourceEntry {
        id: format!("channel:{channel_id}"),
        name: format!("[频道] {name}"),
        kind: SourceEntryKind::Folder,
        size: None,
        modified_secs: None,
        duration: None,
        subtitle: subs
            .map(|s| sanitize_text(&s, 120))
            .filter(|s| !s.is_empty()),
        variants: Vec::new(),
        thumbnail: None,
        badge: None,
        description: None,
        watched_ratio: None,
        actions: Vec::new(),
        playable_folder: false,
    })
}

pub fn parse_player_response(
    root: &Value,
    video_id: &str,
    client: InnerTubeClient,
) -> Result<PlayerData, String> {
    let status = root
        .pointer("/playabilityStatus/status")
        .and_then(Value::as_str)
        .unwrap_or("ERROR");
    if status != "OK" && status != "LIVE_STREAM_OFFLINE" {
        let reason = root
            .pointer("/playabilityStatus/reason")
            .and_then(Value::as_str)
            .unwrap_or("视频不可播放或受地区/登录限制");
        return Err(format!("{status}: {}", sanitize_text(reason, 200)));
    }

    let details = root.get("videoDetails");
    let title = details
        .and_then(|d| d.get("title"))
        .and_then(Value::as_str)
        .map(|s| sanitize_text(s, 360))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| video_id.to_owned());
    let author = details
        .and_then(|d| d.get("author"))
        .and_then(Value::as_str)
        .map(|s| sanitize_text(s, 120))
        .unwrap_or_default();
    let duration_secs = details
        .and_then(|d| d.get("lengthSeconds"))
        .and_then(Value::as_str)
        .and_then(|s| s.parse::<f64>().ok())
        .unwrap_or(0.0);
    let is_live = details
        .and_then(|d| d.get("isLiveContent"))
        .and_then(Value::as_bool)
        .unwrap_or(false)
        && details
            .and_then(|d| d.get("isLive"))
            .and_then(Value::as_bool)
            .unwrap_or(true);
    let description = details
        .and_then(|d| d.get("shortDescription"))
        .and_then(Value::as_str)
        .unwrap_or("");

    let streaming = root
        .get("streamingData")
        .ok_or_else(|| "响应缺少 streamingData（可能触发客户端签名校验）".to_owned())?;

    let hls_manifest_url = streaming
        .get("hlsManifestUrl")
        .and_then(Value::as_str)
        .filter(|u| u.starts_with("https://") || u.starts_with("http://"))
        .map(str::to_owned);

    let mut video_streams = Vec::new();
    let mut audio_tracks = Vec::new();

    if let Some(adaptive) = streaming.get("adaptiveFormats").and_then(Value::as_array) {
        for fmt in adaptive {
            let Some(url) = fmt
                .get("url")
                .and_then(Value::as_str)
                .filter(|u| u.starts_with("https://") || u.starts_with("http://"))
            else {
                continue;
            };
            let mime = fmt.get("mimeType").and_then(Value::as_str).unwrap_or("");
            let bitrate = fmt
                .get("bitrate")
                .or_else(|| fmt.get("averageBitrate"))
                .and_then(Value::as_u64)
                .unwrap_or(128_000);
            if mime.starts_with("video/") {
                let height = fmt.get("height").and_then(Value::as_u64).unwrap_or(0) as u32;
                if height == 0 {
                    continue;
                }
                let fps = fmt.get("fps").and_then(Value::as_u64).unwrap_or(30) as u32;
                let codec = classify_video_codec(mime);
                video_streams.push(VideoTrackCandidate {
                    url: url.to_owned(),
                    height,
                    fps,
                    codec,
                    bitrate,
                    muxed_audio: false,
                });
            } else if mime.starts_with("audio/") {
                let codec = if mime.contains("opus") { "opus" } else { "aac" };
                let is_default = fmt
                    .pointer("/audioTrack/audioIsDefault")
                    .and_then(Value::as_bool)
                    .unwrap_or(true);
                let raw_label = fmt
                    .pointer("/audioTrack/displayName")
                    .and_then(Value::as_str)
                    .map(|s| sanitize_text(s, 64))
                    .filter(|s| !s.is_empty());
                let lang = fmt
                    .pointer("/audioTrack/id")
                    .and_then(Value::as_str)
                    .and_then(|id| id.split('.').next())
                    .and_then(sanitize_lang);
                audio_tracks.push(AudioTrackCandidate {
                    url: url.to_owned(),
                    bitrate,
                    codec,
                    lang,
                    display_name: raw_label,
                    is_default,
                });
            }
        }
    }

    if let Some(muxed) = streaming.get("formats").and_then(Value::as_array) {
        for fmt in muxed {
            let Some(url) = fmt
                .get("url")
                .and_then(Value::as_str)
                .filter(|u| u.starts_with("https://") || u.starts_with("http://"))
            else {
                continue;
            };
            let height = fmt.get("height").and_then(Value::as_u64).unwrap_or(360) as u32;
            let fps = fmt.get("fps").and_then(Value::as_u64).unwrap_or(30) as u32;
            let mime = fmt.get("mimeType").and_then(Value::as_str).unwrap_or("");
            let bitrate = fmt
                .get("bitrate")
                .and_then(Value::as_u64)
                .unwrap_or(500_000);
            video_streams.push(VideoTrackCandidate {
                url: url.to_owned(),
                height,
                fps,
                codec: classify_video_codec(mime),
                bitrate,
                muxed_audio: true,
            });
        }
    }

    let mut subtitles = Vec::new();
    if let Some(tracks) = root
        .pointer("/captions/playerCaptionsTracklistRenderer/captionTracks")
        .and_then(Value::as_array)
    {
        for (idx, tr) in tracks.iter().take(24).enumerate() {
            let Some(base_url) = tr
                .get("baseUrl")
                .and_then(Value::as_str)
                .filter(|u| u.starts_with("https://") || u.starts_with("http://"))
            else {
                continue;
            };
            let is_asr = tr.get("kind").and_then(Value::as_str) == Some("asr");
            let lang_raw = tr
                .get("languageCode")
                .and_then(Value::as_str)
                .unwrap_or("und");
            let lang = sanitize_lang(lang_raw).unwrap_or_else(|| "und".into());
            let name = extract_runs_text(tr.get("name"))
                .map(|s| sanitize_text(&s, 80))
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| lang.clone());
            // Keep signed YouTube timedtext URLs intact (`ANDROID`/`IOS` return `srv3`/`transcript` XML,
            // `WEB` returns XML or `json3`) so `sparams` signatures are never invalidated.
            let url = if base_url.contains("fmt=")
                || base_url.contains("sparams=")
                || base_url.contains("signature=")
                || base_url.contains("sig=")
            {
                base_url.to_owned()
            } else if base_url.contains('?') {
                format!("{base_url}&fmt=json3")
            } else {
                format!("{base_url}?fmt=json3")
            };
            subtitles.push(CaptionTrackMeta {
                id: format!("yt_cc_{idx}"),
                label: if is_asr && !name.contains("自动") && !name.contains("auto") {
                    format!("{name} (自动生成)")
                } else {
                    name
                },
                lang,
                url,
                user_agent: client.user_agent(),
                is_asr,
            });
        }
    }

    let chapters = parse_chapters_from_description(description, duration_secs);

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
        headers: client.media_headers(),
        origin_grant: None,
    })
}

/// Extracts engagement-panel chapters, Most Replayed heatmap markers, and active
/// playlist entries from `/youtubei/v1/next` response JSON.
pub fn parse_next_enhancements(
    root: &Value,
    source_id: &str,
) -> (Vec<Chapter>, Vec<HeatRange>, Vec<PlaylistEntry>) {
    let mut chapters = Vec::new();
    let mut heat = Vec::new();
    let mut playlist = Vec::new();
    walk_next_tree(root, 0, source_id, &mut chapters, &mut heat, &mut playlist);

    chapters.sort_by_key(|c| c.start_ms.0);
    let mut dedup_chapters: Vec<Chapter> = Vec::new();
    for ch in chapters {
        if dedup_chapters
            .last()
            .is_none_or(|prev| ch.start_ms.0 > prev.start_ms.0)
            && dedup_chapters.len() < 1000
        {
            dedup_chapters.push(ch);
        }
    }

    heat.sort_by_key(|h| h.start_ms.0);
    let mut clean_heat: Vec<HeatRange> = Vec::new();
    let mut prev_end = 0u64;
    for mut h in heat {
        if h.start_ms.0 < prev_end {
            h.start_ms = WireU64(prev_end);
        }
        if h.start_ms.0 < h.end_ms.0 && h.end_ms.0 <= 7 * 86_400 * 1000 && clean_heat.len() < 256 {
            prev_end = h.end_ms.0;
            clean_heat.push(h);
        }
    }

    (dedup_chapters, clean_heat, playlist)
}

fn walk_next_tree(
    node: &Value,
    depth: usize,
    source_id: &str,
    chapters: &mut Vec<Chapter>,
    heat: &mut Vec<HeatRange>,
    playlist: &mut Vec<PlaylistEntry>,
) {
    if depth > MAX_PARSE_DEPTH {
        return;
    }
    match node {
        Value::Object(map) => {
            if let Some(entity) = map.get("macroMarkersListEntity")
                && let Some(markers) = entity
                    .pointer("/markersList/markers")
                    .and_then(Value::as_array)
            {
                let marker_type = entity
                    .pointer("/markersList/markerType")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                for (idx, m) in markers.iter().take(1000).enumerate() {
                    if marker_type.contains("HEATMAP")
                        || m.get("intensityScoreNormalized").is_some()
                    {
                        let start_ms = parse_u64_val(
                            m.get("startMillis")
                                .or_else(|| m.get("timeRangeStartMillis")),
                        )
                        .or_else(|| (idx == 0).then_some(0));
                        let dur_ms = parse_u64_val(
                            m.get("durationMillis")
                                .or_else(|| m.get("markerDurationMillis")),
                        );
                        let score = m
                            .get("intensityScoreNormalized")
                            .or_else(|| m.get("heatMarkerIntensityScoreNormalized"))
                            .and_then(Value::as_f64)
                            .unwrap_or(0.0)
                            .clamp(0.0, 1.0);
                        if let (Some(s), Some(d)) = (start_ms, dur_ms)
                            && d > 0
                        {
                            heat.push(HeatRange {
                                start_ms: WireU64(s),
                                end_ms: WireU64(s.saturating_add(d)),
                                intensity: (score * 100.0).round() as u8,
                            });
                        }
                    } else if (marker_type.contains("CHAPTER")
                        || marker_type.contains("TIMESTAMP")
                        || m.get("title").is_some()
                        || m.get("header").is_some())
                        && let Some(title) = extract_runs_text(m.get("title"))
                            .or_else(|| extract_runs_text(m.get("header")))
                    {
                        let clean = sanitize_text(&title, 200);
                        let start_ms =
                            parse_u64_val(m.get("startMillis")).or_else(|| (idx == 0).then_some(0));
                        if !clean.is_empty()
                            && let Some(ms) = start_ms
                            && ms <= 7 * 86_400 * 1000
                        {
                            chapters.push(Chapter {
                                start_ms: WireU64(ms),
                                title: clean,
                            });
                        }
                    }
                }
            }
            if let Some(m) = map.get("macroMarkersListItemRenderer")
                && let Some(title) = extract_runs_text(m.get("title"))
            {
                let clean = sanitize_text(&title, 200);
                let start_ms = m
                    .pointer("/onTap/watchEndpoint/startTimeSeconds")
                    .and_then(|v| {
                        v.as_f64()
                            .map(|s| (s * 1000.0) as u64)
                            .or_else(|| v.as_u64().map(|s| s * 1000))
                    })
                    .or_else(|| {
                        extract_runs_text(m.get("timeDescription"))
                            .and_then(|t| parse_colon_duration(&t))
                            .map(|s| (s * 1000.0) as u64)
                    });
                if !clean.is_empty()
                    && let Some(ms) = start_ms
                    && ms <= 7 * 86_400 * 1000
                {
                    chapters.push(Chapter {
                        start_ms: WireU64(ms),
                        title: clean,
                    });
                }
            }
            if let Some(hm) = map.get("heatMarkerRenderer") {
                let dur_ms = parse_u64_val(hm.get("markerDurationMillis"));
                let start_ms = parse_u64_val(hm.get("timeRangeStartMillis"))
                    .or_else(|| (dur_ms.is_some() && heat.is_empty()).then_some(0));
                let score = hm
                    .get("heatMarkerIntensityScoreNormalized")
                    .and_then(Value::as_f64)
                    .unwrap_or(0.0)
                    .clamp(0.0, 1.0);
                if let (Some(s), Some(d)) = (start_ms, dur_ms)
                    && d > 0
                {
                    heat.push(HeatRange {
                        start_ms: WireU64(s),
                        end_ms: WireU64(s.saturating_add(d)),
                        intensity: (score * 100.0).round() as u8,
                    });
                }
            }
            if let Some(pv) = map.get("playlistPanelVideoRenderer")
                && playlist.len() < 48
                && let Some(vid) = pv.get("videoId").and_then(Value::as_str)
                && is_valid_video_id(vid)
            {
                let title = extract_runs_text(pv.get("title"))
                    .map(|s| sanitize_text(&s, 180))
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| vid.to_owned());
                playlist.push(PlaylistEntry {
                    source_id: if source_id.is_empty() {
                        "home".into()
                    } else {
                        source_id.to_owned()
                    },
                    entry_id: format!("video:{vid}"),
                    title,
                    kind: None,
                    duration: None,
                    subtitle: None,
                });
            }
            for val in map.values() {
                walk_next_tree(val, depth + 1, source_id, chapters, heat, playlist);
            }
        }
        Value::Array(arr) => {
            for val in arr {
                walk_next_tree(val, depth + 1, source_id, chapters, heat, playlist);
            }
        }
        _ => {}
    }
}

fn classify_video_codec(mime: &str) -> &'static str {
    let low = mime.to_ascii_lowercase();
    if low.contains("av01") {
        "av1"
    } else if low.contains("vp9") || low.contains("vp09") {
        "vp9"
    } else {
        "avc"
    }
}

fn parse_u64_val(v: Option<&Value>) -> Option<u64> {
    v.and_then(|x| {
        x.as_u64()
            .or_else(|| x.as_str().and_then(|s| s.parse::<u64>().ok()))
    })
}

pub fn extract_runs_text(v: Option<&Value>) -> Option<String> {
    let node = v?;
    if let Some(s) = node.as_str() {
        return Some(s.to_owned());
    }
    if let Some(simple) = node.get("simpleText").and_then(Value::as_str) {
        return Some(simple.to_owned());
    }
    if let Some(runs) = node.get("runs").and_then(Value::as_array) {
        let mut out = String::new();
        for run in runs {
            if let Some(t) = run.get("text").and_then(Value::as_str) {
                out.push_str(t);
            }
        }
        return (!out.is_empty()).then_some(out);
    }
    None
}

pub fn parse_colon_duration(raw: &str) -> Option<f64> {
    let mut secs = 0u64;
    let mut count = 0usize;
    for part in raw.trim().split(':') {
        let val = part.trim().parse::<u64>().ok()?;
        secs = secs.checked_mul(60)?.checked_add(val)?;
        count += 1;
        if count > 4 {
            return None;
        }
    }
    (count >= 2).then_some(secs as f64)
}
