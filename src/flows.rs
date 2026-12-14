//! Async HTTP completion pipelines, multi-client player fallback
//! (`ANDROID` -> `IOS` -> `WEB` -> custom Piped/Invidious), WebVTT subtitle
//! artifact staging, SponsorBlock + Next timeline assembly, and private
//! instance `OriginLookup` / `RequestOrigin` consent orchestration.

use crate::{
    ActiveHttp, HttpFlow, PendingSubtitleArtifact, WindowState, YoutubePlugin,
    auth::{BackendMode, parse_instance_base_url},
    enhance::{self, CachedEnhanceMeta},
    innertube::{self, InnerTubeClient},
    piped,
    playback::{self, CaptionTrackMeta, PlayerData},
    target::{YoutubeTarget, parse_target, sanitize_text},
    ui,
};
use iris_plugin_sdk::{
    api::{
        SourceEntryKind,
        v2::{
            ErrorCode, HostCommand, Id,
            enhance::{EnhancementResource, SubtitleFormat},
            source::{SourceEntry, SourcePage},
            stream::RemoteResource,
            task::{ArtifactFormat, CredentialBucket, Task},
            task_result::{
                ArtifactResult, ArtifactWriterResult, HttpResult, OriginResult, ReadResult,
                StoreWrite,
            },
        },
    },
    client::{Host, completed},
    error_message,
    serde_json::{self, Value},
};
use percent_encoding::{NON_ALPHANUMERIC, utf8_percent_encode};
use std::collections::BTreeMap;

const MAX_HTTP_BODY: usize = 6 * 1024 * 1024;
const HTTP_READ_CHUNK: u32 = 256 * 1024;

impl YoutubePlugin {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn start_http(
        &self,
        state: &mut WindowState,
        method: &str,
        url: String,
        headers: Vec<(String, String)>,
        body: Option<&[u8]>,
        follow_redirects: bool,
        origin_grant: Option<Id>,
        request_id: Option<Id>,
        flow: HttpFlow,
        host: &mut impl Host,
    ) -> Result<(), ErrorCode> {
        let body_handle = match body {
            Some(bytes) if !bytes.is_empty() => Some(host.blob(bytes)?),
            _ => None,
        };
        let submit_res = host.submit(&Task::HttpStart {
            method: method.into(),
            url,
            headers,
            body_handle,
            stream_body: false,
            follow_redirects,
            timeout_ms: Some(20_000),
            origin_grant,
        });
        if let Some(blob) = body_handle {
            host.close(blob);
        }
        let op = submit_res?;
        state.http_jobs.insert(
            op,
            ActiveHttp {
                op,
                stream: None,
                status: 0,
                headers: Vec::new(),
                body: Vec::new(),
                request_id,
                flow,
            },
        );
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn begin_browse(
        &self,
        state: &mut WindowState,
        request_id: Id,
        source_id: String,
        folder_id: Option<String>,
        cursor: Option<String>,
        query: Option<String>,
        filters: BTreeMap<String, String>,
        host: &mut impl Host,
        now_secs: u64,
    ) -> Vec<HostCommand> {
        let use_fallback_primary = matches!(
            self.prefs.backend_mode,
            BackendMode::Piped | BackendMode::Invidious
        ) && !matches!(source_id.as_str(), "subscriptions" | "history")
            && !cursor.as_deref().is_some_and(|c| c.starts_with("it:"));

        let cursor_forces_fallback = cursor
            .as_deref()
            .is_some_and(|c| c.starts_with("piped:") || c.starts_with("inv:"));

        if use_fallback_primary || cursor_forces_fallback {
            return self.start_fallback_browse(
                state, request_id, source_id, folder_id, cursor, query, host,
            );
        }

        let req = match innertube::plan_browse_or_search(
            &source_id,
            folder_id.as_deref(),
            cursor.as_deref(),
            query.as_deref(),
            &filters,
            &self.session,
            &self.prefs,
            now_secs,
        ) {
            Ok(r) => r,
            Err(message) => {
                return vec![HostCommand::SourceError {
                    request_id,
                    message,
                    focus_field: None,
                    kind: Default::default(),
                }];
            }
        };

        let is_search = req.is_search;

        if let Err(e) = self.start_http(
            state,
            "POST",
            req.url,
            req.headers,
            Some(&req.body),
            true,
            None,
            Some(request_id),
            HttpFlow::InnerTubeBrowse {
                account_epoch: self.account_epoch,
                request_id,
                source_id,
                folder_id,
                cursor,
                query,
                filters,
                is_search,
            },
            host,
        ) {
            return vec![HostCommand::SourceError {
                request_id,
                message: format!("无法提交 YouTube 目录请求：{}", error_message(e)),
                focus_field: None,
                kind: Default::default(),
            }];
        }
        Vec::new()
    }

    #[allow(clippy::too_many_arguments)]
    fn start_fallback_browse(
        &self,
        state: &mut WindowState,
        request_id: Id,
        source_id: String,
        folder_id: Option<String>,
        cursor: Option<String>,
        query: Option<String>,
        host: &mut impl Host,
    ) -> Vec<HostCommand> {
        let (base_url, origin, needs_grant) =
            match parse_instance_base_url(&self.prefs.custom_instance) {
                Ok(v) => v,
                Err(msg) => {
                    return vec![HostCommand::SourceError {
                        request_id,
                        message: msg.into(),
                        focus_field: None,
                        kind: Default::default(),
                    }];
                }
            };
        let grant = self.origin_grants.get(&origin).copied();
        if needs_grant && grant.is_none() {
            return vec![HostCommand::SourceError {
                request_id,
                message: format!(
                    "自建实例 {base_url} 尚未获得私网/自定义端口 Origin 授权，请在 YouTube 侧栏点击「配置实例…」完成授权"
                ),
                focus_field: None,
                kind: Default::default(),
            }];
        }
        let flavor = piped::detect_flavor(&base_url, self.prefs.backend_mode);
        let url = match piped::build_fallback_browse_url(
            &base_url,
            flavor,
            &source_id,
            folder_id.as_deref(),
            cursor.as_deref(),
            query.as_deref(),
            &self.prefs,
        ) {
            Ok(u) => u,
            Err(message) => {
                return vec![HostCommand::SourceError {
                    request_id,
                    message,
                    focus_field: None,
                    kind: Default::default(),
                }];
            }
        };
        if let Err(e) = self.start_http(
            state,
            "GET",
            url,
            piped::instance_headers(),
            None,
            true,
            grant,
            Some(request_id),
            HttpFlow::FallbackBrowse {
                request_id,
                source_id,
                folder_id,
                cursor,
                query,
                flavor,
                origin_grant: grant,
            },
            host,
        ) {
            return vec![HostCommand::SourceError {
                request_id,
                message: format!("无法访问备用实例：{}", error_message(e)),
                focus_field: None,
                kind: Default::default(),
            }];
        }
        Vec::new()
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn begin_resolve_video(
        &self,
        state: &mut WindowState,
        request_id: Id,
        source_id: Option<String>,
        entry_id: String,
        video_id: String,
        playlist_id: Option<String>,
        variant: Option<String>,
        host: &mut impl Host,
        now_secs: u64,
    ) -> Vec<HostCommand> {
        if matches!(
            self.prefs.backend_mode,
            BackendMode::Piped | BackendMode::Invidious
        ) {
            return self.start_fallback_player(
                state, request_id, source_id, entry_id, video_id, variant, None, host,
            );
        }

        self.start_innertube_player(
            state,
            request_id,
            source_id,
            entry_id,
            video_id,
            playlist_id,
            variant,
            InnerTubeClient::Android,
            host,
            now_secs,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn start_innertube_player(
        &self,
        state: &mut WindowState,
        request_id: Id,
        source_id: Option<String>,
        entry_id: String,
        video_id: String,
        playlist_id: Option<String>,
        variant: Option<String>,
        client: InnerTubeClient,
        host: &mut impl Host,
        now_secs: u64,
    ) -> Vec<HostCommand> {
        let req = innertube::build_player_request(
            &video_id,
            playlist_id.as_deref(),
            client,
            &self.session,
            &self.prefs,
            now_secs,
        );
        if let Err(e) = self.start_http(
            state,
            "POST",
            req.url,
            req.headers,
            Some(&req.body),
            true,
            None,
            Some(request_id),
            HttpFlow::InnerTubePlayer {
                request_id,
                source_id,
                entry_id,
                video_id,
                playlist_id,
                variant,
                client,
            },
            host,
        ) {
            return vec![HostCommand::SourceError {
                request_id,
                message: format!("无法发起 YouTube 播放解析：{}", error_message(e)),
                focus_field: None,
                kind: Default::default(),
            }];
        }
        Vec::new()
    }

    #[allow(clippy::too_many_arguments)]
    fn start_fallback_player(
        &self,
        state: &mut WindowState,
        request_id: Id,
        source_id: Option<String>,
        entry_id: String,
        video_id: String,
        variant: Option<String>,
        prior_error: Option<String>,
        host: &mut impl Host,
    ) -> Vec<HostCommand> {
        let Ok((base_url, origin, needs_grant)) =
            parse_instance_base_url(&self.prefs.custom_instance)
        else {
            return vec![HostCommand::SourceError {
                request_id,
                message: prior_error.unwrap_or_else(|| "备用实例地址配置无效".into()),
                focus_field: None,
                kind: Default::default(),
            }];
        };
        let grant = self.origin_grants.get(&origin).copied();
        if needs_grant && grant.is_none() {
            return vec![HostCommand::SourceError {
                request_id,
                message: prior_error
                    .unwrap_or_else(|| format!("自建实例 {base_url} 尚未获得私网 Origin 授权")),
                focus_field: None,
                kind: Default::default(),
            }];
        }
        let flavor = piped::detect_flavor(&base_url, self.prefs.backend_mode);
        let url = piped::build_fallback_player_url(&base_url, flavor, &video_id);
        if let Err(e) = self.start_http(
            state,
            "GET",
            url,
            piped::instance_headers(),
            None,
            true,
            grant,
            Some(request_id),
            HttpFlow::FallbackPlayer {
                request_id,
                source_id,
                entry_id,
                video_id,
                variant,
                origin_grant: grant,
                prior_error: prior_error.clone(),
            },
            host,
        ) {
            return vec![HostCommand::SourceError {
                request_id,
                message: prior_error
                    .unwrap_or_else(|| format!("备用实例请求失败：{}", error_message(e))),
                focus_field: None,
                kind: Default::default(),
            }];
        }
        Vec::new()
    }

    pub(crate) fn trigger_media_enhancements(
        &mut self,
        state: &mut WindowState,
        media: Id,
        video_id: &str,
        host: &mut impl Host,
        now_secs: u64,
    ) -> Vec<HostCommand> {
        let mut cmds = Vec::new();
        state.active_media = Some(media);
        state.active_video_id = Some(video_id.to_owned());
        state.active_chapters.clear();
        state.active_heatmap.clear();
        state.active_skip.clear();
        state.pending_subtitles.clear();

        if let Some(cached) = self.enhance_cache.get(video_id).cloned() {
            state.active_chapters = cached.chapters;
            state.active_heatmap = cached.heatmap;
            if self.prefs.subtitles_enabled {
                for sub in enhance::select_caption_tracks(
                    &cached.subtitles,
                    &self.prefs.preferred_sub_lang,
                ) {
                    state.pending_subtitles.push((media, sub));
                }
                self.pump_next_subtitle(state, host);
            }
            if let Some(meta_cmd) = state.build_timeline_command(self.prefs.sponsorblock_enabled) {
                cmds.push(meta_cmd);
            }
        } else {
            // URL opened directly without warm cache: fetch captions via InnerTube Player (`Android` -> `Ios`).
            let p_req = innertube::build_player_request(
                video_id,
                None,
                InnerTubeClient::Android,
                &self.session,
                &self.prefs,
                now_secs,
            );
            let _ = self.start_http(
                state,
                "POST",
                p_req.url,
                p_req.headers,
                Some(&p_req.body),
                true,
                None,
                None,
                HttpFlow::EnhancePlayer {
                    media,
                    video_id: video_id.to_owned(),
                    client: InnerTubeClient::Android,
                },
                host,
            );
        }

        // Fetch `/youtubei/v1/next` for official MacroMarkers chapters & Most Replayed heatmap.
        let next_req =
            innertube::build_next_request(video_id, None, &self.session, &self.prefs, now_secs);
        let _ = self.start_http(
            state,
            "POST",
            next_req.url,
            next_req.headers,
            Some(&next_req.body),
            true,
            None,
            None,
            HttpFlow::InnerTubeNext {
                media,
                video_id: video_id.to_owned(),
            },
            host,
        );

        if self.prefs.sponsorblock_enabled {
            self.fetch_sponsorblock(state, media, video_id, host);
        }
        cmds
    }

    pub(crate) fn fetch_sponsorblock(
        &self,
        state: &mut WindowState,
        media: Id,
        video_id: &str,
        host: &mut impl Host,
    ) {
        let cats = utf8_percent_encode(
            r#"["sponsor","selfpromo","intro","outro","interaction","music_offtopic"]"#,
            NON_ALPHANUMERIC,
        );
        let url = format!(
            "https://sponsor.ajay.app/api/skipSegments?videoID={video_id}&categories={cats}"
        );
        let _ = self.start_http(
            state,
            "GET",
            url,
            vec![
                ("User-Agent".into(), "IrisPlayer-YouTubePlugin/0.1".into()),
                ("Accept".into(), "application/json".into()),
            ],
            None,
            true,
            None,
            None,
            HttpFlow::SponsorBlock {
                media,
                video_id: video_id.to_owned(),
            },
            host,
        );
    }

    pub(crate) fn handle_window_completed(
        &mut self,
        state: &mut WindowState,
        op: Id,
        result: Value,
        host: &mut impl Host,
        now_secs: u64,
    ) -> Result<Vec<HostCommand>, ErrorCode> {
        if let Some((saved_epoch, pending_session)) = state.secret_write_ops.remove(&op) {
            if saved_epoch != self.account_epoch {
                return Ok(Vec::new());
            }
            return match completed::<StoreWrite>(result) {
                Ok(_) => {
                    self.session = pending_session;
                    let mut cmds = vec![
                        HostCommand::CloseModal {
                            id: Some("yt_login".into()),
                        },
                        ui::sync_sources(self.session.is_authenticated()),
                    ];
                    cmds.extend(ui::refresh_all_sources());
                    cmds.extend(self.sync_ui(state));
                    if self.session.account_name.is_none() {
                        let req = innertube::build_account_menu_request(
                            &self.session,
                            &self.prefs,
                            now_secs,
                        );
                        let _ = self.start_http(
                            state,
                            "POST",
                            req.url,
                            req.headers,
                            Some(&req.body),
                            true,
                            None,
                            None,
                            HttpFlow::AccountProbe {
                                account_epoch: self.account_epoch,
                            },
                            host,
                        );
                    }
                    cmds.push(ui::toast("YouTube 登录凭据已安全保存至系统凭据库"));
                    Ok(cmds)
                }
                Err(e) => Ok(vec![ui::toast(format!(
                    "保存 YouTube 凭据失败：{}",
                    error_message(e)
                ))]),
            };
        }

        if state.logout_ops.remove(&op) {
            return Ok(Vec::new());
        }

        if let Some((origin, ask_consent_on_miss)) = state.origin_lookup_ops.remove(&op) {
            if let Ok(found) = completed::<OriginResult>(result) {
                self.origin_grants.insert(origin, found.origin_grant);
                let mut cmds = self.sync_ui(state);
                if ask_consent_on_miss {
                    cmds.extend(ui::refresh_all_sources());
                    cmds.push(ui::toast("已恢复自建实例私网 Origin 授权"));
                }
                return Ok(cmds);
            } else if ask_consent_on_miss {
                state.next_consent_seq = state.next_consent_seq.saturating_add(1);
                let req_id = Id(state.next_consent_seq);
                state.pending_origin_consents.insert(req_id, origin.clone());
                return Ok(vec![HostCommand::RequestOrigin {
                    request_id: req_id,
                    origin,
                }]);
            }
            return Ok(Vec::new());
        }

        if let Some(sub_job) = state.sub_jobs.remove(&op) {
            return Ok(self.handle_sub_artifact_completed(state, sub_job, result, host));
        }

        let Some(mut job) = state.http_jobs.remove(&op) else {
            return Ok(Vec::new());
        };

        if job.stream.is_none() {
            match completed::<HttpResult>(result) {
                Ok(HttpResult::Response {
                    stream_handle,
                    status,
                    headers,
                    ..
                }) => {
                    job.status = status;
                    job.headers = headers;
                    job.stream = Some(stream_handle);
                    match host.submit(&Task::HttpRead {
                        handle: stream_handle,
                        len: HTTP_READ_CHUNK,
                    }) {
                        Ok(read_op) => {
                            job.op = read_op;
                            state.http_jobs.insert(read_op, job);
                            return Ok(Vec::new());
                        }
                        Err(e) => {
                            host.close(stream_handle);
                            return Ok(self.fail_http_flow(
                                state,
                                job.flow,
                                format!("读取响应流失败：{}", error_message(e)),
                                host,
                                now_secs,
                            ));
                        }
                    }
                }
                Ok(HttpResult::Upload { stream_handle, .. }) => {
                    host.close(stream_handle);
                    return Ok(Vec::new());
                }
                Err(e) => {
                    let detail = format!("网络请求失败：{}", error_message(e));
                    return Ok(self.fail_http_flow(state, job.flow, detail, host, now_secs));
                }
            }
        }

        let stream_handle = job.stream.expect("active stream handle");
        match completed::<ReadResult>(result) {
            Ok(read) => {
                let chunk = host.take_blob(read.blob).unwrap_or_default();
                if job.body.len() + chunk.len() > MAX_HTTP_BODY {
                    host.close(stream_handle);
                    return Ok(self.fail_http_flow(
                        state,
                        job.flow,
                        "响应体超过 6 MiB 安全上限".into(),
                        host,
                        now_secs,
                    ));
                }
                job.body.extend_from_slice(&chunk);
                if !read.eof {
                    match host.submit(&Task::HttpRead {
                        handle: stream_handle,
                        len: HTTP_READ_CHUNK,
                    }) {
                        Ok(next_op) => {
                            job.op = next_op;
                            state.http_jobs.insert(next_op, job);
                            return Ok(Vec::new());
                        }
                        Err(e) => {
                            host.close(stream_handle);
                            return Ok(self.fail_http_flow(
                                state,
                                job.flow,
                                format!("分段读取中断：{}", error_message(e)),
                                host,
                                now_secs,
                            ));
                        }
                    }
                }
                host.close(stream_handle);
                job.stream = None;
                Ok(self.finish_http_flow(state, job, host, now_secs))
            }
            Err(e) => {
                host.close(stream_handle);
                Ok(self.fail_http_flow(
                    state,
                    job.flow,
                    format!("读取响应失败：{}", error_message(e)),
                    host,
                    now_secs,
                ))
            }
        }
    }

    fn finish_http_flow(
        &mut self,
        state: &mut WindowState,
        job: ActiveHttp,
        host: &mut impl Host,
        now_secs: u64,
    ) -> Vec<HostCommand> {
        let status = job.status;
        let body = job.body;
        match job.flow {
            HttpFlow::AccountProbe { account_epoch } => {
                if account_epoch != self.account_epoch || status != 200 {
                    return Vec::new();
                }
                if let Ok(json) = serde_json::from_slice::<Value>(&body)
                    && let Some(name) = innertube::parse_account_name(&json)
                {
                    self.session.account_name = Some(name.clone());
                    if let Ok(encoded) = serde_json::to_string(&self.session) {
                        let _ = host.submit(&Task::SecretWrite {
                            bucket: CredentialBucket::Plugin,
                            key: "yt.session".into(),
                            value: Some(encoded),
                        });
                    }
                    let mut cmds = self.sync_ui(state);
                    cmds.push(ui::toast(format!("已连接 YouTube 账号：{name}")));
                    return cmds;
                }
                Vec::new()
            }
            HttpFlow::InnerTubeBrowse {
                account_epoch,
                request_id,
                source_id,
                folder_id,
                cursor,
                query,
                filters,
                is_search,
            } => {
                if account_epoch != self.account_epoch {
                    return vec![HostCommand::SourceError {
                        request_id,
                        message: "账号状态已变更，请刷新目录".into(),
                        focus_field: None,
                        kind: Default::default(),
                    }];
                }
                let parsed = if (200..300).contains(&status) {
                    serde_json::from_slice::<Value>(&body)
                        .map_err(|_| "解析 YouTube 目录 JSON 失败".to_owned())
                        .and_then(|json| {
                            innertube::parse_browse_or_search_page(
                                &json,
                                &source_id,
                                folder_id.as_deref(),
                                is_search,
                                &filters,
                                self.session.is_authenticated(),
                            )
                        })
                } else {
                    Err(format!("YouTube 目录接口返回 HTTP {status}"))
                };

                match parsed {
                    Ok(page)
                        if page.entries.is_empty()
                            && source_id == "home"
                            && !is_search
                            && folder_id.is_none()
                            && cursor.is_none() =>
                    {
                        let disc_req = innertube::build_discovery_search_request(
                            "home",
                            &self.session,
                            &self.prefs,
                            now_secs,
                        );
                        if self
                            .start_http(
                                state,
                                "POST",
                                disc_req.url,
                                disc_req.headers,
                                Some(&disc_req.body),
                                true,
                                None,
                                Some(request_id),
                                HttpFlow::InnerTubeBrowse {
                                    account_epoch: self.account_epoch,
                                    request_id,
                                    source_id,
                                    folder_id: None,
                                    cursor: None,
                                    query: None,
                                    filters,
                                    is_search: true,
                                },
                                host,
                            )
                            .is_ok()
                        {
                            return Vec::new();
                        }
                        vec![HostCommand::ProvideSourcePage {
                            request_id,
                            page: Box::new(page),
                        }]
                    }
                    Ok(mut page)
                        if !page.entries.is_empty()
                            || self.prefs.backend_mode == BackendMode::InnerTube
                            || !self.prefs.has_custom_fallback_instance()
                            || matches!(
                                source_id.as_str(),
                                "subscriptions" | "playlists" | "history"
                            ) =>
                    {
                        finalize_source_page(
                            &mut page,
                            &source_id,
                            folder_id.as_deref(),
                            cursor.as_deref(),
                            query.as_deref(),
                            state.pinned_target.as_ref(),
                            &mut state.browse_seen,
                        );
                        vec![HostCommand::ProvideSourcePage {
                            request_id,
                            page: Box::new(page),
                        }]
                    }
                    Ok(_) | Err(_)
                        if self.prefs.backend_mode == BackendMode::Auto
                            && self.prefs.has_custom_fallback_instance() =>
                    {
                        self.start_fallback_browse(
                            state, request_id, source_id, folder_id, None, query, host,
                        )
                    }
                    Err(message) => vec![HostCommand::SourceError {
                        request_id,
                        message,
                        focus_field: None,
                        kind: Default::default(),
                    }],
                    Ok(mut page) => {
                        finalize_source_page(
                            &mut page,
                            &source_id,
                            folder_id.as_deref(),
                            cursor.as_deref(),
                            query.as_deref(),
                            state.pinned_target.as_ref(),
                            &mut state.browse_seen,
                        );
                        vec![HostCommand::ProvideSourcePage {
                            request_id,
                            page: Box::new(page),
                        }]
                    }
                }
            }
            HttpFlow::FallbackBrowse {
                request_id,
                source_id,
                folder_id,
                cursor,
                query,
                flavor,
                origin_grant,
            } => {
                if !(200..300).contains(&status) {
                    return vec![HostCommand::SourceError {
                        request_id,
                        message: format!("备用实例返回 HTTP {status}"),
                        focus_field: None,
                        kind: Default::default(),
                    }];
                }
                match serde_json::from_slice::<Value>(&body)
                    .map_err(|_| "备用实例返回的目录 JSON 格式无效".to_owned())
                    .and_then(|json| {
                        piped::parse_fallback_browse(
                            &json,
                            flavor,
                            &source_id,
                            folder_id.as_deref(),
                            query.as_deref(),
                            cursor.as_deref(),
                            origin_grant,
                        )
                    }) {
                    Ok(mut page) => {
                        finalize_source_page(
                            &mut page,
                            &source_id,
                            folder_id.as_deref(),
                            cursor.as_deref(),
                            query.as_deref(),
                            state.pinned_target.as_ref(),
                            &mut state.browse_seen,
                        );
                        vec![HostCommand::ProvideSourcePage {
                            request_id,
                            page: Box::new(page),
                        }]
                    }
                    Err(message) => vec![HostCommand::SourceError {
                        request_id,
                        message,
                        focus_field: None,
                        kind: Default::default(),
                    }],
                }
            }
            HttpFlow::InnerTubePlayer {
                request_id,
                source_id,
                entry_id,
                video_id,
                playlist_id,
                variant,
                client,
            } => {
                let outcome = if (200..300).contains(&status) {
                    serde_json::from_slice::<Value>(&body)
                        .map_err(|_| "解析 YouTube player JSON 失败".to_owned())
                        .and_then(|json| innertube::parse_player_response(&json, &video_id, client))
                } else {
                    Err(format!("YouTube player 接口返回 HTTP {status}"))
                };

                match outcome {
                    Ok(data) if data.has_playable_stream() => self.complete_resolved_player(
                        state,
                        request_id,
                        source_id.as_deref(),
                        &entry_id,
                        variant.as_deref(),
                        data,
                    ),
                    Ok(_) | Err(_) => {
                        let err_msg = outcome
                            .err()
                            .unwrap_or_else(|| "未能提取无签名直连流".into());
                        self.advance_player_fallback(
                            state,
                            request_id,
                            source_id,
                            entry_id,
                            video_id,
                            playlist_id,
                            variant,
                            client,
                            err_msg,
                            host,
                            now_secs,
                        )
                    }
                }
            }
            HttpFlow::FallbackPlayer {
                request_id,
                source_id,
                entry_id,
                video_id,
                variant,
                origin_grant,
                prior_error,
            } => {
                if !(200..300).contains(&status) {
                    let message = match prior_error {
                        Some(prior) => format!("{prior}（备用实例返回 HTTP {status}）"),
                        None => format!("备用实例流解析返回 HTTP {status}"),
                    };
                    return vec![HostCommand::SourceError {
                        request_id,
                        message,
                        focus_field: None,
                        kind: Default::default(),
                    }];
                }
                match serde_json::from_slice::<Value>(&body)
                    .map_err(|_| "备用实例流 JSON 解析失败".to_owned())
                    .and_then(|json| piped::parse_fallback_player(&json, &video_id, origin_grant))
                {
                    Ok(data) => self.complete_resolved_player(
                        state,
                        request_id,
                        source_id.as_deref(),
                        &entry_id,
                        variant.as_deref(),
                        data,
                    ),
                    Err(message) => vec![HostCommand::SourceError {
                        request_id,
                        message,
                        focus_field: None,
                        kind: Default::default(),
                    }],
                }
            }
            HttpFlow::EnhancePlayer {
                media,
                video_id,
                client,
            } => {
                if state.active_media != Some(media) {
                    return Vec::new();
                }
                let parsed = (200..300)
                    .contains(&status)
                    .then(|| serde_json::from_slice::<Value>(&body).ok())
                    .flatten()
                    .and_then(|json| {
                        innertube::parse_player_response(&json, &video_id, client).ok()
                    });
                let Some(data) = parsed else {
                    if client == InnerTubeClient::Android {
                        let p_req = innertube::build_player_request(
                            &video_id,
                            None,
                            InnerTubeClient::Ios,
                            &self.session,
                            &self.prefs,
                            now_secs,
                        );
                        let _ = self.start_http(
                            state,
                            "POST",
                            p_req.url,
                            p_req.headers,
                            Some(&p_req.body),
                            true,
                            None,
                            None,
                            HttpFlow::EnhancePlayer {
                                media,
                                video_id,
                                client: InnerTubeClient::Ios,
                            },
                            host,
                        );
                    }
                    return Vec::new();
                };
                if state.active_chapters.is_empty() && !data.chapters.is_empty() {
                    state.active_chapters = data.chapters.clone();
                }
                self.cache_player_meta(&data, &video_id, None);
                if self.prefs.subtitles_enabled {
                    for sub in enhance::select_caption_tracks(
                        &data.subtitles,
                        &self.prefs.preferred_sub_lang,
                    ) {
                        state.pending_subtitles.push((media, sub));
                    }
                    self.pump_next_subtitle(state, host);
                }
                state
                    .build_timeline_command(self.prefs.sponsorblock_enabled)
                    .into_iter()
                    .collect()
            }
            HttpFlow::InnerTubeNext { media, video_id } => {
                if state.active_media != Some(media) || !(200..300).contains(&status) {
                    return Vec::new();
                }
                let Ok(json) = serde_json::from_slice::<Value>(&body) else {
                    return Vec::new();
                };
                let (chapters, heat, _playlist) = innertube::parse_next_enhancements(&json, "home");
                if !chapters.is_empty() {
                    state.active_chapters = chapters.clone();
                }
                if !heat.is_empty() {
                    state.active_heatmap = heat.clone();
                }
                if let Some(existing) = self.enhance_cache.get(&video_id).cloned() {
                    self.enhance_cache.insert(
                        video_id,
                        CachedEnhanceMeta {
                            chapters: if state.active_chapters.is_empty() {
                                existing.chapters
                            } else {
                                state.active_chapters.clone()
                            },
                            heatmap: state.active_heatmap.clone(),
                            ..existing
                        },
                    );
                }
                state
                    .build_timeline_command(self.prefs.sponsorblock_enabled)
                    .into_iter()
                    .collect()
            }
            HttpFlow::SponsorBlock { media, video_id } => {
                if state.active_media != Some(media)
                    || state.active_video_id.as_deref() != Some(video_id.as_str())
                {
                    return Vec::new();
                }
                if status == 200 {
                    state.active_skip = enhance::parse_sponsorblock_segments(&body);
                } else {
                    state.active_skip.clear();
                }
                let mut cmds = Vec::new();
                if let Some(tl) = state.build_timeline_command(self.prefs.sponsorblock_enabled) {
                    cmds.push(tl);
                }
                cmds.extend(self.sync_ui(state));
                cmds
            }
            HttpFlow::SubtitleTrack { media, sub } => {
                if state.active_media != Some(media) {
                    return Vec::new();
                }
                if (200..300).contains(&status) {
                    self.stage_subtitle_vtt(state, media, sub, &body, host);
                } else {
                    self.pump_next_subtitle(state, host);
                }
                Vec::new()
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn advance_player_fallback(
        &self,
        state: &mut WindowState,
        request_id: Id,
        source_id: Option<String>,
        entry_id: String,
        video_id: String,
        playlist_id: Option<String>,
        variant: Option<String>,
        failed_client: InnerTubeClient,
        err_msg: String,
        host: &mut impl Host,
        now_secs: u64,
    ) -> Vec<HostCommand> {
        let next_client = match failed_client {
            InnerTubeClient::Android => Some(InnerTubeClient::Ios),
            InnerTubeClient::Ios if self.session.is_authenticated() => Some(InnerTubeClient::Web),
            _ => None,
        };
        if let Some(next) = next_client {
            return self.start_innertube_player(
                state,
                request_id,
                source_id,
                entry_id,
                video_id,
                playlist_id,
                variant,
                next,
                host,
                now_secs,
            );
        }
        if self.prefs.backend_mode == BackendMode::Auto && self.prefs.has_custom_fallback_instance()
        {
            return self.start_fallback_player(
                state,
                request_id,
                source_id,
                entry_id,
                video_id,
                variant,
                Some(err_msg),
                host,
            );
        }
        vec![HostCommand::SourceError {
            request_id,
            message: err_msg,
            focus_field: None,
            kind: Default::default(),
        }]
    }

    fn complete_resolved_player(
        &mut self,
        state: &mut WindowState,
        request_id: Id,
        source_id: Option<&str>,
        entry_id: &str,
        variant: Option<&str>,
        data: PlayerData,
    ) -> Vec<HostCommand> {
        match playback::build_resolved_media(&data, source_id, Some(entry_id), variant, &self.prefs)
        {
            Ok(media) => {
                state.last_resolved_video_id = Some(data.video_id.clone());
                self.cache_player_meta(&data, entry_id, source_id);
                vec![HostCommand::ResolveStream {
                    request_id,
                    media: Box::new(media),
                }]
            }
            Err(message) => vec![HostCommand::SourceError {
                request_id,
                message,
                focus_field: None,
                kind: Default::default(),
            }],
        }
    }

    fn cache_player_meta(&mut self, data: &PlayerData, entry_id: &str, source_id: Option<&str>) {
        let meta = CachedEnhanceMeta {
            video_id: data.video_id.clone(),
            subtitles: data.subtitles.clone(),
            chapters: data.chapters.clone(),
            heatmap: data.heatmap.clone(),
        };
        self.enhance_cache
            .insert(data.video_id.clone(), meta.clone());
        if !entry_id.is_empty() {
            self.enhance_cache.insert(entry_id.to_owned(), meta.clone());
            if let Some(sid) = source_id.filter(|s| !s.is_empty()) {
                self.enhance_cache
                    .insert(format!("{sid}/{}", entry_id.trim_start_matches('/')), meta);
            }
        }
    }

    fn fail_http_flow(
        &self,
        state: &mut WindowState,
        flow: HttpFlow,
        message: String,
        host: &mut impl Host,
        now_secs: u64,
    ) -> Vec<HostCommand> {
        match flow {
            HttpFlow::InnerTubeBrowse {
                request_id,
                source_id,
                folder_id,
                query,
                ..
            } => {
                if self.prefs.backend_mode == BackendMode::Auto
                    && self.prefs.has_custom_fallback_instance()
                    && !matches!(
                        source_id.as_str(),
                        "subscriptions" | "playlists" | "history"
                    )
                {
                    return self.start_fallback_browse(
                        state, request_id, source_id, folder_id, None, query, host,
                    );
                }
                vec![HostCommand::SourceError {
                    request_id,
                    message,
                    focus_field: None,
                    kind: Default::default(),
                }]
            }
            HttpFlow::InnerTubePlayer {
                request_id,
                source_id,
                entry_id,
                video_id,
                playlist_id,
                variant,
                client,
            } => self.advance_player_fallback(
                state,
                request_id,
                source_id,
                entry_id,
                video_id,
                playlist_id,
                variant,
                client,
                message,
                host,
                now_secs,
            ),
            HttpFlow::FallbackBrowse { request_id, .. }
            | HttpFlow::FallbackPlayer { request_id, .. } => {
                vec![HostCommand::SourceError {
                    request_id,
                    message,
                    focus_field: None,
                    kind: Default::default(),
                }]
            }
            HttpFlow::SubtitleTrack { .. } => {
                self.pump_next_subtitle(state, host);
                Vec::new()
            }
            HttpFlow::AccountProbe { .. }
            | HttpFlow::EnhancePlayer { .. }
            | HttpFlow::InnerTubeNext { .. }
            | HttpFlow::SponsorBlock { .. } => Vec::new(),
        }
    }

    pub(crate) fn stage_subtitle_vtt(
        &self,
        state: &mut WindowState,
        media: Id,
        sub: CaptionTrackMeta,
        body: &[u8],
        host: &mut impl Host,
    ) {
        if state.active_media != Some(media) {
            return;
        }
        if let Some(vtt) = enhance::subtitle_payload_to_webvtt(body)
            && state.sub_jobs.len() < 4
            && let Ok(op) = host.submit(&Task::ArtifactBegin {
                format: ArtifactFormat::WebVtt,
            })
        {
            state.sub_jobs.insert(
                op,
                PendingSubtitleArtifact {
                    op,
                    writer: None,
                    media,
                    sub,
                    vtt_bytes: vtt.into_bytes(),
                },
            );
        }
        self.pump_next_subtitle(state, host);
    }

    pub(crate) fn pump_next_subtitle(&self, state: &mut WindowState, host: &mut impl Host) {
        if state
            .http_jobs
            .values()
            .any(|j| matches!(j.flow, HttpFlow::SubtitleTrack { .. }))
        {
            return;
        }
        while !state.pending_subtitles.is_empty() {
            let (media, sub) = state.pending_subtitles.remove(0);
            if state.active_media != Some(media) {
                continue;
            }
            let url = sub.url.clone();
            let ua = sub.user_agent;
            if self
                .start_http(
                    state,
                    "GET",
                    url,
                    vec![
                        ("User-Agent".into(), ua.into()),
                        ("Accept".into(), "*/*".into()),
                    ],
                    None,
                    true,
                    None,
                    None,
                    HttpFlow::SubtitleTrack { media, sub },
                    host,
                )
                .is_ok()
            {
                break;
            }
        }
    }

    fn handle_sub_artifact_completed(
        &self,
        state: &mut WindowState,
        mut sub_job: PendingSubtitleArtifact,
        result: Value,
        host: &mut impl Host,
    ) -> Vec<HostCommand> {
        if sub_job.writer.is_none() {
            let Ok(opened) = completed::<ArtifactWriterResult>(result) else {
                return Vec::new();
            };
            let Ok(blob) = host.blob(&sub_job.vtt_bytes) else {
                host.close(opened.artifact_writer);
                return Vec::new();
            };
            let write_res = host.submit(&Task::ArtifactWrite {
                handle: opened.artifact_writer,
                blob,
                finish: true,
            });
            host.close(blob);
            if let Ok(next_op) = write_res {
                sub_job.op = next_op;
                sub_job.writer = Some(opened.artifact_writer);
                sub_job.vtt_bytes.clear();
                state.sub_jobs.insert(next_op, sub_job);
            } else {
                host.close(opened.artifact_writer);
            }
            return Vec::new();
        }
        let Ok(done) = completed::<ArtifactResult>(result) else {
            return Vec::new();
        };
        if state.active_media == Some(sub_job.media) {
            return vec![HostCommand::AttachSubtitle {
                media: sub_job.media,
                generation: state.generation,
                id: sub_job.sub.id,
                label: sanitize_text(&format!("YouTube · {}", sub_job.sub.label), 200),
                lang: Some(sub_job.sub.lang),
                format: SubtitleFormat::WebVtt,
                resource: EnhancementResource::Artifact {
                    handle: done.artifact,
                },
            }];
        }
        host.close(done.artifact);
        Vec::new()
    }
}

/// Prepends direct/pinned targets on page 1, deduplicates entries across
/// continuation pages (`requests.rs` forbids duplicate IDs in one `View`),
/// and enforces a safe 40-item page cap well under the 64 KiB wire limit.
#[allow(clippy::too_many_arguments)]
fn finalize_source_page(
    page: &mut SourcePage,
    source_id: &str,
    folder_id: Option<&str>,
    cursor: Option<&str>,
    query: Option<&str>,
    pinned: Option<&YoutubeTarget>,
    browse_seen: &mut BTreeMap<String, std::collections::BTreeSet<String>>,
) {
    let view_key = format!(
        "{source_id}|{}|{}",
        folder_id.unwrap_or(""),
        query.map(str::trim).unwrap_or("")
    );
    if cursor.is_none() {
        browse_seen.remove(&view_key);
        while browse_seen.len() >= 16 {
            if let Some(first) = browse_seen.keys().next().cloned() {
                browse_seen.remove(&first);
            }
        }
    }
    if folder_id.is_none() && cursor.is_none() {
        let mut prepend = Vec::new();
        if let Some(q) = query.and_then(parse_target) {
            prepend.push(target_to_entry(&q, "直达检索"));
        } else if source_id == "home"
            && query.is_none_or(|q| q.trim().is_empty())
            && let Some(pin) = pinned
        {
            prepend.push(target_to_entry(pin, "置顶直达"));
        }
        for entry in prepend.into_iter().rev() {
            if !page.entries.iter().any(|e| e.id == entry.id) {
                page.entries.insert(0, entry);
            }
        }
    }
    let seen = browse_seen.entry(view_key).or_default();
    page.entries.retain(|e| seen.insert(e.id.clone()));
    if page.entries.len() > 40 {
        page.entries.truncate(40);
    }
    if page.next_page.as_deref() == cursor {
        page.next_page = None;
    }
}

fn target_to_entry(target: &YoutubeTarget, tag: &str) -> SourceEntry {
    match target {
        YoutubeTarget::Video {
            video_id,
            playlist_id,
            ..
        } => {
            let id = match playlist_id {
                Some(pl) => format!("video:{video_id}:list:{pl}"),
                None => format!("video:{video_id}"),
            };
            SourceEntry {
                id,
                name: format!("[{tag}] YouTube 视频 · {video_id}"),
                kind: SourceEntryKind::Video,
                size: None,
                modified_secs: None,
                duration: None,
                subtitle: Some(format!("https://youtu.be/{video_id}")),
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
            }
        }
        YoutubeTarget::Playlist { playlist_id } => SourceEntry {
            id: format!("playlist:{playlist_id}"),
            name: format!("[{tag}] YouTube 片单 · {playlist_id}"),
            kind: SourceEntryKind::Folder,
            size: None,
            modified_secs: None,
            duration: None,
            subtitle: Some("点击展开播放列表内全部视频".into()),
            variants: Vec::new(),
            thumbnail: None,
            badge: None,
            description: None,
            watched_ratio: None,
            actions: Vec::new(),
            playable_folder: false,
        },
        YoutubeTarget::Channel { channel_ref } => SourceEntry {
            id: format!("channel:{channel_ref}"),
            name: format!("[{tag}] YouTube 频道 · {channel_ref}"),
            kind: SourceEntryKind::Folder,
            size: None,
            modified_secs: None,
            duration: None,
            subtitle: Some("点击浏览频道投稿视频".into()),
            variants: Vec::new(),
            thumbnail: None,
            badge: None,
            description: None,
            watched_ratio: None,
            actions: Vec::new(),
            playable_folder: false,
        },
    }
}
