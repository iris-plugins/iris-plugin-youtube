//! Standalone YouTube (`community.youtube`) Wasm sandbox plugin for Iris
//! (Protocol 2 / ABI 2). Built strictly against public `iris-plugin-sdk`
//! without touching any host crate or root workspace manifest.

pub mod auth;
pub mod enhance;
mod flows;
pub mod innertube;
pub mod piped;
pub mod playback;
pub mod target;
pub mod ui;

use auth::{BackendMode, Preferences, StoredSession, height_label, parse_instance_base_url};
use enhance::EnhanceCache;
use innertube::InnerTubeClient;
use iris_plugin_sdk::{
    api::v2::{
        ErrorCode, Generation, HostCommand, HostEvent, Id,
        enhance::{Chapter, HeatRange, SkipRange},
        task::{CredentialBucket, Task},
        task_result::StoreRead,
    },
    client::{Host, completed},
    error_message,
    serde_json::{self, Value},
};
use piped::FallbackFlavor;
use playback::CaptionTrackMeta;
use std::collections::{BTreeMap, BTreeSet};
use target::{YoutubeTarget, extract_video_id_from_uri, parse_target, sanitize_text};

pub(crate) enum HttpFlow {
    AccountProbe {
        account_epoch: u64,
    },
    InnerTubeBrowse {
        account_epoch: u64,
        request_id: Id,
        source_id: String,
        folder_id: Option<String>,
        cursor: Option<String>,
        query: Option<String>,
        filters: BTreeMap<String, String>,
        is_search: bool,
    },
    FallbackBrowse {
        request_id: Id,
        source_id: String,
        folder_id: Option<String>,
        cursor: Option<String>,
        query: Option<String>,
        flavor: FallbackFlavor,
        origin_grant: Option<Id>,
    },
    InnerTubePlayer {
        request_id: Id,
        source_id: Option<String>,
        entry_id: String,
        video_id: String,
        playlist_id: Option<String>,
        variant: Option<String>,
        client: InnerTubeClient,
    },
    FallbackPlayer {
        request_id: Id,
        source_id: Option<String>,
        entry_id: String,
        video_id: String,
        variant: Option<String>,
        origin_grant: Option<Id>,
        prior_error: Option<String>,
    },
    EnhancePlayer {
        media: Id,
        video_id: String,
        client: InnerTubeClient,
    },
    InnerTubeNext {
        media: Id,
        video_id: String,
    },
    SponsorBlock {
        media: Id,
        video_id: String,
    },
    SubtitleTrack {
        media: Id,
        sub: CaptionTrackMeta,
    },
}

pub(crate) struct ActiveHttp {
    pub op: Id,
    pub stream: Option<Id>,
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    pub request_id: Option<Id>,
    pub flow: HttpFlow,
}

impl ActiveHttp {
    pub(crate) fn cancel(mut self, host: &mut impl Host) {
        host.close(self.op);
        if let Some(s) = self.stream.take() {
            host.close(s);
        }
    }
}

pub(crate) struct PendingSubtitleArtifact {
    pub op: Id,
    pub writer: Option<Id>,
    pub media: Id,
    pub sub: CaptionTrackMeta,
    pub vtt_bytes: Vec<u8>,
}

#[derive(Default)]
pub(crate) struct WindowState {
    pub generation: Generation,
    pub http_jobs: BTreeMap<Id, ActiveHttp>,
    pub sub_jobs: BTreeMap<Id, PendingSubtitleArtifact>,
    pub pending_subtitles: Vec<(Id, CaptionTrackMeta)>,
    pub secret_write_ops: BTreeMap<Id, (u64, StoredSession)>,
    pub logout_ops: BTreeSet<Id>,
    pub origin_lookup_ops: BTreeMap<Id, (String, bool)>,
    pub pending_origin_consents: BTreeMap<Id, String>,
    pub next_consent_seq: u64,
    pub browse_seen: BTreeMap<String, BTreeSet<String>>,
    pub pinned_target: Option<YoutubeTarget>,
    pub last_resolved_video_id: Option<String>,
    pub active_media: Option<Id>,
    pub active_video_id: Option<String>,
    pub active_chapters: Vec<Chapter>,
    pub active_heatmap: Vec<HeatRange>,
    pub active_skip: Vec<SkipRange>,
}

impl WindowState {
    pub(crate) fn discard_scoped(&mut self) {
        self.http_jobs.clear();
        self.sub_jobs.clear();
        self.pending_subtitles.clear();
        self.secret_write_ops.clear();
        self.logout_ops.clear();
        self.origin_lookup_ops.clear();
        self.pending_origin_consents.clear();
        self.browse_seen.clear();
    }

    pub(crate) fn clear_media_state(&mut self) {
        self.active_media = None;
        self.active_video_id = None;
        self.active_chapters.clear();
        self.active_heatmap.clear();
        self.active_skip.clear();
        self.pending_subtitles.clear();
    }

    pub(crate) fn cancel_media_jobs(&mut self, host: &mut impl Host) {
        let stale_http: Vec<Id> = self
            .http_jobs
            .iter()
            .filter_map(|(id, job)| {
                matches!(
                    job.flow,
                    HttpFlow::EnhancePlayer { .. }
                        | HttpFlow::InnerTubeNext { .. }
                        | HttpFlow::SponsorBlock { .. }
                        | HttpFlow::SubtitleTrack { .. }
                )
                .then_some(*id)
            })
            .collect();
        for id in stale_http {
            if let Some(job) = self.http_jobs.remove(&id) {
                job.cancel(host);
            }
        }
        let stale_subs: Vec<Id> = self.sub_jobs.keys().copied().collect();
        for id in stale_subs {
            if let Some(job) = self.sub_jobs.remove(&id) {
                host.close(job.op);
                if let Some(w) = job.writer {
                    host.close(w);
                }
            }
        }
    }

    pub(crate) fn build_timeline_command(&self, sponsorblock_enabled: bool) -> Option<HostCommand> {
        let media = self.active_media?;
        let skip = if sponsorblock_enabled {
            self.active_skip.clone()
        } else {
            Vec::new()
        };
        if self.active_chapters.is_empty() && self.active_heatmap.is_empty() && skip.is_empty() {
            return None;
        }
        Some(HostCommand::SetTimelineMeta {
            media,
            generation: self.generation,
            chapters: self.active_chapters.clone(),
            heat: self.active_heatmap.clone(),
            skip,
        })
    }
}

#[derive(Default)]
pub struct YoutubePlugin {
    pub(crate) account_epoch: u64,
    pub(crate) session: StoredSession,
    pub(crate) prefs: Preferences,
    pub(crate) enhance_cache: EnhanceCache,
    pub(crate) origin_grants: BTreeMap<String, Id>,
    init_secret_op: Option<Id>,
    init_prefs_op: Option<Id>,
    init_origin_op: Option<(Id, String)>,
    windows: BTreeMap<Id, WindowState>,
}

impl YoutubePlugin {
    pub fn event(
        &mut self,
        event: HostEvent<Value>,
        host: &mut impl Host,
        now_ms: u64,
    ) -> Result<Vec<HostCommand>, ErrorCode> {
        let now_secs = now_ms / 1000;
        match event {
            HostEvent::Init { .. } => {
                self.init_secret_op = host
                    .submit(&Task::SecretRead {
                        bucket: CredentialBucket::Plugin,
                        key: "yt.session".into(),
                    })
                    .ok();
                self.init_prefs_op = host
                    .submit(&Task::StateRead {
                        key: "yt.prefs".into(),
                    })
                    .ok();
                Ok(Vec::new())
            }
            HostEvent::Completed {
                operation_id,
                result,
                ..
            } => {
                if self.init_secret_op == Some(operation_id) {
                    self.init_secret_op = None;
                    if let Ok(read) = completed::<StoreRead>(result)
                        && let Some(raw) = read.store_value
                        && let Ok(saved) = serde_json::from_str::<StoredSession>(&raw)
                    {
                        self.session = saved;
                    }
                    let mut cmds = vec![ui::sync_sources(self.session.is_authenticated())];
                    for state in self.windows.values() {
                        cmds.extend(self.sync_ui(state));
                    }
                    return Ok(cmds);
                }
                if self.init_prefs_op == Some(operation_id) {
                    self.init_prefs_op = None;
                    if let Ok(read) = completed::<StoreRead>(result)
                        && let Some(raw) = read.store_value
                        && let Ok(saved) = serde_json::from_str::<Preferences>(&raw)
                    {
                        self.prefs = saved;
                        if let Ok((_base, origin, true)) =
                            parse_instance_base_url(&self.prefs.custom_instance)
                            && let Ok(op) = host.submit(&Task::OriginLookup {
                                origin: origin.clone(),
                            })
                        {
                            self.init_origin_op = Some((op, origin));
                        }
                    }
                    let mut cmds = Vec::new();
                    for state in self.windows.values() {
                        cmds.extend(self.sync_ui(state));
                    }
                    return Ok(cmds);
                }
                if let Some((op_id, origin)) = self.init_origin_op.take() {
                    if op_id == operation_id {
                        if let Ok(found) =
                            completed::<iris_plugin_sdk::api::v2::task_result::OriginResult>(result)
                        {
                            self.origin_grants.insert(origin, found.origin_grant);
                        }
                        let mut cmds = Vec::new();
                        for state in self.windows.values() {
                            cmds.extend(self.sync_ui(state));
                        }
                        return Ok(cmds);
                    }
                    self.init_origin_op = Some((op_id, origin));
                }
                Ok(Vec::new())
            }
            HostEvent::Window {
                window,
                generation,
                body,
            } => {
                if self.windows.len() >= 4 && !self.windows.contains_key(&window) {
                    return Err(ErrorCode::QuotaExceeded);
                }
                let mut state = self.windows.remove(&window).unwrap_or_default();
                if state.generation != generation {
                    state.discard_scoped();
                    if state.generation.media != generation.media {
                        state.clear_media_state();
                    }
                    state.generation = generation;
                }
                let res = self.window_event(&mut state, *body, host, now_secs);
                self.windows.insert(window, state);
                res
            }
            HostEvent::WindowClosed { window } => {
                self.windows.remove(&window);
                Ok(Vec::new())
            }
            HostEvent::Shutdown => {
                self.windows.clear();
                self.enhance_cache.clear();
                Ok(Vec::new())
            }
            _ => Ok(Vec::new()),
        }
    }

    fn window_event(
        &mut self,
        state: &mut WindowState,
        event: HostEvent<Value>,
        host: &mut impl Host,
        now_secs: u64,
    ) -> Result<Vec<HostCommand>, ErrorCode> {
        match event {
            HostEvent::WindowOpened { snapshot } => {
                let mut cmds = vec![ui::sync_sources(self.session.is_authenticated())];
                if let Some(snap) = snapshot
                    && let (Some(media), Some(uri)) = (snap.media, snap.uri.as_deref())
                    && let Some(vid) = extract_video_id_from_uri(uri)
                {
                    cmds.extend(
                        self.trigger_media_enhancements(state, media, &vid, host, now_secs),
                    );
                }
                cmds.extend(self.sync_ui(state));
                Ok(cmds)
            }
            HostEvent::MediaOpened { snapshot, .. } => {
                state.cancel_media_jobs(host);
                state.clear_media_state();
                let mut cmds = Vec::new();
                let resolved_vid = snapshot
                    .uri
                    .as_deref()
                    .and_then(extract_video_id_from_uri)
                    .or_else(|| {
                        snapshot
                            .uri
                            .is_none()
                            .then(|| state.last_resolved_video_id.take())
                            .flatten()
                    });
                state.last_resolved_video_id = None;
                if let (Some(media), Some(vid)) = (snapshot.media, resolved_vid) {
                    cmds.extend(
                        self.trigger_media_enhancements(state, media, &vid, host, now_secs),
                    );
                }
                cmds.extend(self.sync_ui(state));
                Ok(cmds)
            }
            HostEvent::SourceBrowse {
                request_id,
                source_id,
                folder_id,
                page,
                query,
                filters,
            } => Ok(self.begin_browse(
                state, request_id, source_id, folder_id, page, query, filters, host, now_secs,
            )),
            HostEvent::SourceResolve {
                request_id,
                source_id,
                entry_id,
                variant,
                ..
            } => match parse_target(&entry_id) {
                Some(YoutubeTarget::Video {
                    video_id,
                    playlist_id,
                    ..
                }) => Ok(self.begin_resolve_video(
                    state,
                    request_id,
                    Some(source_id),
                    entry_id,
                    video_id,
                    playlist_id,
                    variant,
                    host,
                    now_secs,
                )),
                Some(YoutubeTarget::Playlist { .. } | YoutubeTarget::Channel { .. }) => {
                    Ok(vec![HostCommand::SourceError {
                        request_id,
                        message: "该条目为片单或频道文件夹，请在目录中双击展开浏览".into(),
                        focus_field: None,
                        kind: Default::default(),
                    }])
                }
                None => Ok(vec![HostCommand::SourceError {
                    request_id,
                    message: "无法识别的 YouTube 媒体条目 ID".into(),
                    focus_field: None,
                    kind: Default::default(),
                }]),
            },
            HostEvent::ResolveUrl { request_id, url } => match parse_target(&url) {
                Some(YoutubeTarget::Video {
                    video_id,
                    playlist_id,
                    ..
                }) => Ok(self.begin_resolve_video(
                    state,
                    request_id,
                    None,
                    url,
                    video_id,
                    playlist_id,
                    None,
                    host,
                    now_secs,
                )),
                Some(YoutubeTarget::Playlist { playlist_id }) => {
                    state.pinned_target = Some(YoutubeTarget::Playlist {
                        playlist_id: playlist_id.clone(),
                    });
                    Ok(vec![
                        HostCommand::RefreshSource {
                            source_id: "home".into(),
                        },
                        HostCommand::SourceError {
                            request_id,
                            message: format!(
                                "已将片单 {playlist_id} 置顶至「YouTube · 首页」，请在侧栏展开选集"
                            ),
                            focus_field: None,
                            kind: Default::default(),
                        },
                    ])
                }
                _ => Ok(vec![HostCommand::SourceError {
                    request_id,
                    message: "该 YouTube 链接不包含可直播的视频 ID".into(),
                    focus_field: None,
                    kind: Default::default(),
                }]),
            },
            HostEvent::RequestCancelled { request_id } => {
                let cancelled: Vec<Id> = state
                    .http_jobs
                    .iter()
                    .filter_map(|(op, j)| (j.request_id == Some(request_id)).then_some(*op))
                    .collect();
                for op in cancelled {
                    if let Some(job) = state.http_jobs.remove(&op) {
                        job.cancel(host);
                    }
                }
                Ok(Vec::new())
            }
            HostEvent::Command { id, .. } => self.handle_action(state, &id, None, host, now_secs),
            HostEvent::Action { id, value, .. } => {
                self.handle_action(state, &id, value, host, now_secs)
            }
            HostEvent::ModalSubmit { id, values, .. } => {
                self.handle_modal_submit(state, &id, &values, host)
            }
            HostEvent::OriginGranted {
                request_id,
                origin,
                grant,
                ..
            } => {
                let tracked = state.pending_origin_consents.remove(&request_id);
                let key = tracked.unwrap_or(origin);
                if let Some(grant_id) = grant {
                    let normalized = parse_instance_base_url(&key)
                        .map(|(_, o, _)| o)
                        .unwrap_or(key);
                    self.origin_grants.insert(normalized, grant_id);
                    let mut cmds = self.sync_ui(state);
                    cmds.extend(ui::refresh_all_sources());
                    cmds.push(ui::toast("自建实例 Origin 授权已确认生效"));
                    Ok(cmds)
                } else {
                    Ok(vec![ui::toast("已取消自建实例 Origin 授权")])
                }
            }
            HostEvent::Completed {
                operation_id,
                result,
                ..
            } => self.handle_window_completed(state, operation_id, result, host, now_secs),
            _ => Ok(Vec::new()),
        }
    }

    fn handle_action(
        &mut self,
        state: &mut WindowState,
        id: &str,
        value: Option<String>,
        host: &mut impl Host,
        now_secs: u64,
    ) -> Result<Vec<HostCommand>, ErrorCode> {
        let mut cmds = Vec::new();
        match id {
            "login" => {
                cmds.push(HostCommand::OpenModal {
                    modal: Box::new(ui::build_login_modal(self.session.account_name.as_deref())),
                });
            }
            "logout" => {
                self.account_epoch = self.account_epoch.wrapping_add(1);
                self.session = StoredSession::default();
                if let Ok(op) = host.submit(&Task::SecretWrite {
                    bucket: CredentialBucket::Plugin,
                    key: "yt.session".into(),
                    value: None,
                }) {
                    state.logout_ops.insert(op);
                }
                cmds.push(ui::sync_sources(false));
                cmds.extend(ui::refresh_all_sources());
                cmds.extend(self.sync_ui(state));
                cmds.push(ui::toast("已退出 YouTube 账号并清除本地凭据"));
            }
            "open_target" => {
                cmds.push(HostCommand::OpenModal {
                    modal: Box::new(ui::build_target_modal()),
                });
            }
            "configure_backend" => {
                cmds.push(HostCommand::OpenModal {
                    modal: Box::new(ui::build_backend_modal(&self.prefs)),
                });
            }
            "set_preferred_height" => {
                if let Some(h) = value.and_then(|s| s.parse::<u32>().ok()) {
                    self.prefs.preferred_height = h;
                    self.persist_prefs(host);
                    cmds.extend(self.sync_ui(state));
                    cmds.push(ui::toast(format!(
                        "YouTube 默认最高画质已设为 {}",
                        height_label(h)
                    )));
                }
            }
            "set_preferred_codec" => {
                if let Some(c) = value.filter(|s| matches!(s.as_str(), "vp9" | "av1" | "avc")) {
                    self.prefs.preferred_codec = c.clone();
                    self.persist_prefs(host);
                    cmds.extend(self.sync_ui(state));
                    cmds.push(ui::toast(format!(
                        "YouTube 首选编码已设为 {}",
                        c.to_uppercase()
                    )));
                }
            }
            "toggle_sponsorblock" | "set_sponsorblock_enabled" => {
                self.prefs.sponsorblock_enabled = match value.as_deref() {
                    Some("true") => true,
                    Some("false") => false,
                    _ => !self.prefs.sponsorblock_enabled,
                };
                self.persist_prefs(host);
                if let (Some(media), Some(vid)) =
                    (state.active_media, state.active_video_id.clone())
                {
                    if self.prefs.sponsorblock_enabled && state.active_skip.is_empty() {
                        self.fetch_sponsorblock(state, media, &vid, host);
                    } else if let Some(tl) =
                        state.build_timeline_command(self.prefs.sponsorblock_enabled)
                    {
                        cmds.push(tl);
                    } else {
                        cmds.push(HostCommand::SetTimelineMeta {
                            media,
                            generation: state.generation,
                            chapters: state.active_chapters.clone(),
                            heat: state.active_heatmap.clone(),
                            skip: Vec::new(),
                        });
                    }
                }
                cmds.extend(self.sync_ui(state));
                cmds.push(ui::toast(if self.prefs.sponsorblock_enabled {
                    "SponsorBlock 广告跳过标注已开启"
                } else {
                    "SponsorBlock 广告跳过标注已关闭"
                }));
            }
            "set_subtitles_enabled" => {
                self.prefs.subtitles_enabled = match value.as_deref() {
                    Some("true") => true,
                    Some("false") => false,
                    _ => !self.prefs.subtitles_enabled,
                };
                self.persist_prefs(host);
                cmds.extend(self.sync_ui(state));
            }
            "set_preferred_sub_lang" => {
                if let Some(lang) = value
                    .filter(|l| matches!(l.as_str(), "zh-Hans" | "zh-Hant" | "en" | "ja" | "all"))
                {
                    self.prefs.preferred_sub_lang = lang;
                    self.persist_prefs(host);
                    cmds.extend(self.sync_ui(state));
                }
            }
            "set_backend_mode" => {
                if let Some(raw) = value {
                    self.prefs.backend_mode = BackendMode::from_input(&raw);
                    self.persist_prefs(host);
                    cmds.extend(self.sync_ui(state));
                    cmds.extend(ui::refresh_all_sources());
                    cmds.push(ui::toast(format!(
                        "视频来源已改为：{}",
                        self.prefs.backend_mode.label()
                    )));
                }
            }
            "reload_enhancements" => {
                if let (Some(media), Some(vid)) =
                    (state.active_media, state.active_video_id.clone())
                {
                    state.cancel_media_jobs(host);
                    cmds.extend(
                        self.trigger_media_enhancements(state, media, &vid, host, now_secs),
                    );
                    cmds.push(ui::toast("正在重新同步字幕、章节、高能条与 SponsorBlock…"));
                } else {
                    cmds.push(ui::toast("当前未在播放 YouTube 视频"));
                }
            }
            _ => {}
        }
        Ok(cmds)
    }

    fn handle_modal_submit(
        &mut self,
        state: &mut WindowState,
        modal_id: &str,
        values: &BTreeMap<String, String>,
        host: &mut impl Host,
    ) -> Result<Vec<HostCommand>, ErrorCode> {
        match modal_id {
            "yt_login" => {
                let raw = values.get("credential").map(String::as_str).unwrap_or("");
                let label = values
                    .get("account_label")
                    .map(String::as_str)
                    .filter(|s| !s.trim().is_empty());
                let parsed = match StoredSession::parse_credential_input(raw, label) {
                    Ok(s) => s,
                    Err(msg) => return Ok(vec![ui::toast(msg)]),
                };
                let encoded = serde_json::to_string(&parsed).map_err(|_| ErrorCode::Internal)?;
                self.account_epoch = self.account_epoch.wrapping_add(1);
                match host.submit(&Task::SecretWrite {
                    bucket: CredentialBucket::Plugin,
                    key: "yt.session".into(),
                    value: Some(encoded),
                }) {
                    Ok(op) => {
                        state
                            .secret_write_ops
                            .insert(op, (self.account_epoch, parsed));
                        Ok(Vec::new())
                    }
                    Err(e) => Ok(vec![ui::toast(format!(
                        "写入安全凭据库失败：{}",
                        error_message(e)
                    ))]),
                }
            }
            "yt_open_target" => {
                let raw = values.get("target").map(String::as_str).unwrap_or("");
                Ok(self.pin_quick_target(state, raw))
            }
            "yt_backend" => {
                let mode_str = values.get("mode").map(String::as_str).unwrap_or("auto");
                let inst_raw = values
                    .get("instance")
                    .map(String::as_str)
                    .unwrap_or(auth::DEFAULT_FALLBACK_INSTANCE);
                let region_raw = values.get("region").map(String::as_str).unwrap_or("US");

                let (base_url, origin, needs_grant) = match parse_instance_base_url(inst_raw) {
                    Ok(v) => v,
                    Err(msg) => return Ok(vec![ui::toast(msg)]),
                };
                let region = sanitize_text(region_raw, 8).to_ascii_uppercase();
                self.prefs.backend_mode = BackendMode::from_input(mode_str);
                self.prefs.custom_instance = base_url;
                if region.len() == 2 && region.bytes().all(|b| b.is_ascii_alphabetic()) {
                    self.prefs.region = region;
                }
                self.persist_prefs(host);

                let mut cmds = vec![HostCommand::CloseModal {
                    id: Some("yt_backend".into()),
                }];
                if needs_grant && !self.origin_grants.contains_key(&origin) {
                    if let Ok(op) = host.submit(&Task::OriginLookup {
                        origin: origin.clone(),
                    }) {
                        state.origin_lookup_ops.insert(op, (origin, true));
                    } else {
                        state.next_consent_seq = state.next_consent_seq.saturating_add(1);
                        let req_id = Id(state.next_consent_seq);
                        state.pending_origin_consents.insert(req_id, origin.clone());
                        cmds.push(HostCommand::RequestOrigin {
                            request_id: req_id,
                            origin,
                        });
                    }
                } else {
                    cmds.extend(ui::refresh_all_sources());
                    cmds.push(ui::toast("YouTube 解析后端与实例配置已保存"));
                }
                cmds.extend(self.sync_ui(state));
                Ok(cmds)
            }
            _ => Ok(Vec::new()),
        }
    }

    fn pin_quick_target(&self, state: &mut WindowState, raw: &str) -> Vec<HostCommand> {
        let Some(target) = parse_target(raw) else {
            return vec![ui::toast(
                "未识别有效的 YouTube 视频 ID、链接、PL 片单号或 @ 频道号",
            )];
        };
        let hint = match &target {
            YoutubeTarget::Video { video_id, .. } => {
                format!(
                    "已将视频 {video_id} 置顶至「YouTube · 首页」（也可按 Ctrl+U 粘贴 https://youtu.be/{video_id} 直接播放）"
                )
            }
            YoutubeTarget::Playlist { playlist_id } => {
                format!("已将片单 {playlist_id} 置顶至「YouTube · 首页」")
            }
            YoutubeTarget::Channel { channel_ref } => {
                format!("已将频道 {channel_ref} 置顶至「YouTube · 首页」")
            }
        };
        state.pinned_target = Some(target);
        vec![
            HostCommand::CloseModal {
                id: Some("yt_open_target".into()),
            },
            HostCommand::RefreshSource {
                source_id: "home".into(),
            },
            ui::toast(hint),
        ]
    }

    fn persist_prefs(&self, host: &mut impl Host) {
        if let Ok(raw) = serde_json::to_string(&self.prefs) {
            let _ = host.submit(&Task::StateWrite {
                key: "yt.prefs".into(),
                value: Some(raw),
            });
        }
    }

    pub(crate) fn sync_ui(&self, state: &WindowState) -> Vec<HostCommand> {
        let has_private_grant = parse_instance_base_url(&self.prefs.custom_instance)
            .ok()
            .is_some_and(|(_, origin, needs)| needs && self.origin_grants.contains_key(&origin));
        ui::sync_window_ui(
            &self.session,
            &self.prefs,
            state.active_video_id.as_deref(),
            state.active_skip.len(),
            has_private_grant,
        )
    }
}

iris_plugin_sdk::export_typed_plugin!(YoutubePlugin, |plugin, event| {
    let now_ms = iris_plugin_sdk::guest::clock(false).map_or(0, |id| id.0);
    plugin.event(event, &mut iris_plugin_sdk::client::WasmHost, now_ms)
});

#[cfg(test)]
mod tests;
