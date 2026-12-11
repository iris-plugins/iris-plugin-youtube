use super::*;
use iris_plugin_sdk::api::v2::{Manifest, Role, stream::StreamSource, task::ArtifactFormat};
use serde_json::json;
use std::collections::VecDeque;

#[derive(Default)]
struct MockHost {
    next: u64,
    tasks: VecDeque<(Id, Task)>,
    blobs: BTreeMap<Id, Vec<u8>>,
    closed: Vec<Id>,
}

impl MockHost {
    fn pop(&mut self) -> (Id, Task) {
        self.tasks.pop_front().expect("expected submitted task")
    }
}

impl Host for MockHost {
    fn submit(&mut self, task: &Task) -> Result<Id, ErrorCode> {
        self.next += 1;
        let id = Id(self.next);
        self.tasks.push_back((id, task.clone()));
        Ok(id)
    }
    fn blob(&mut self, bytes: &[u8]) -> Result<Id, ErrorCode> {
        self.next += 1;
        let id = Id(self.next);
        self.blobs.insert(id, bytes.to_vec());
        Ok(id)
    }
    fn take_blob(&mut self, id: Id) -> Result<Vec<u8>, ErrorCode> {
        self.blobs.remove(&id).ok_or(ErrorCode::StaleHandle)
    }
    fn close(&mut self, id: Id) {
        self.closed.push(id);
    }
}

fn win(event: HostEvent<Value>) -> HostEvent<Value> {
    HostEvent::Window {
        window: Id(1),
        generation: Generation {
            media: Id(7),
            seek: Id(0),
            context: Id(1),
        },
        body: Box::new(event),
    }
}

fn done(op: Id, val: Value) -> HostEvent<Value> {
    HostEvent::Completed {
        operation_id: op,
        generation: Generation {
            media: Id(7),
            seek: Id(0),
            context: Id(1),
        },
        result: val,
    }
}

fn feed_http(
    plugin: &mut YoutubePlugin,
    host: &mut MockHost,
    op: Id,
    status: u16,
    body: &[u8],
) -> Vec<HostCommand> {
    plugin
        .event(
            win(done(
                op,
                json!({
                    "ok": {
                        "state": "response",
                        "stream_handle": "900",
                        "status": status,
                        "url": "https://www.youtube.com/ok",
                        "headers": [],
                        "written": null
                    }
                }),
            )),
            host,
            1_730_000_000_000,
        )
        .unwrap();
    let (read_op, task) = host.pop();
    assert!(matches!(task, Task::HttpRead { .. }));
    let blob_id = host.blob(body).unwrap();
    plugin
        .event(
            win(done(
                read_op,
                json!({"ok": {"eof": true, "text": null, "blob": blob_id.0.to_string()}}),
            )),
            host,
            1_730_000_000_000,
        )
        .unwrap()
}

#[test]
fn manifest_validates_against_iris_api_and_authorizes_all_ui_commands() {
    let raw = include_str!("../plugin.json");
    let mut raw_val: serde_json::Value = serde_json::from_str(raw).expect("valid JSON");
    assert_eq!(raw_val["api_version"], "0.0.1");
    raw_val.as_object_mut().unwrap().remove("api_version");
    let manifest: Manifest = serde_json::from_value(raw_val).expect("valid Manifest JSON");
    assert_eq!(manifest.id, "community.youtube");
    manifest.validate().expect("Manifest::validate must pass");

    let grants: BTreeSet<_> = manifest.permissions.iter().copied().collect();
    let mut plugin = YoutubePlugin::default();
    let mut host = MockHost::default();
    let cmds = plugin
        .event(
            win(HostEvent::WindowOpened { snapshot: None }),
            &mut host,
            1_730_000_000_000,
        )
        .unwrap();
    assert!(!cmds.is_empty());
    for cmd in &cmds {
        assert!(cmd.authorized(&grants), "unauthorized command: {cmd:?}");
        // Verify strict wire encoding within 64 KiB budget.
        let encoded =
            iris_plugin_sdk::json::encode(cmd, iris_plugin_sdk::api::v2::MESSAGE_LIMIT).unwrap();
        let _: HostCommand =
            iris_plugin_sdk::json::decode(&encoded, iris_plugin_sdk::api::v2::MESSAGE_LIMIT)
                .unwrap();
    }
}

#[test]
fn sha1_sapisidhash_and_url_target_parsing_match_specs() {
    assert_eq!(
        target::sha1_hex(b""),
        "da39a3ee5e6b4b0d3255bfef95601890afd80709"
    );
    assert_eq!(
        target::sha1_hex(b"abc"),
        "a9993e364706816aba3e25717850c26c9cd0d89d"
    );
    assert_eq!(
        target::sha1_hex(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
        "84983e441c3bd26ebaae4aa1f95129e5e54670f1"
    );

    assert_eq!(
        parse_target("https://www.youtube.com/watch?v=dQw4w9WgXcQ&list=PL12345&t=1m30s"),
        Some(YoutubeTarget::Video {
            video_id: "dQw4w9WgXcQ".into(),
            playlist_id: Some("PL12345".into()),
            start_secs: Some(90),
        })
    );
    assert_eq!(
        parse_target("https://youtu.be/jNQXAC9IVRw?t=12"),
        Some(YoutubeTarget::Video {
            video_id: "jNQXAC9IVRw".into(),
            playlist_id: None,
            start_secs: Some(12),
        })
    );
    assert_eq!(
        parse_target("https://www.youtube.com/shorts/aqz-KE-bpKQ"),
        Some(YoutubeTarget::Video {
            video_id: "aqz-KE-bpKQ".into(),
            playlist_id: None,
            start_secs: None,
        })
    );
    assert_eq!(
        parse_target("https://www.youtube.com/live/jfKfPfyJRdk?si=xyz"),
        Some(YoutubeTarget::Video {
            video_id: "jfKfPfyJRdk".into(),
            playlist_id: None,
            start_secs: None,
        })
    );
    assert_eq!(
        parse_target("https://www.youtube.com/playlist?list=PLFgquLnL59alCl_2TQvOiD5Vgm1hCaGSI"),
        Some(YoutubeTarget::Playlist {
            playlist_id: "PLFgquLnL59alCl_2TQvOiD5Vgm1hCaGSI".into()
        })
    );
    assert_eq!(
        parse_target("https://www.youtube.com/@mkbhd/videos"),
        Some(YoutubeTarget::Channel {
            channel_ref: "@mkbhd".into()
        })
    );
    assert_eq!(target::sanitize_lang("zh_TW"), Some("zh-TW".to_owned()));
    assert_eq!(target::sanitize_lang(".en"), Some("en".to_owned()));
}

#[test]
fn cookie_netscape_login_and_innertube_browse_search_work_end_to_end() {
    let mut plugin = YoutubePlugin::default();
    let mut host = MockHost::default();
    plugin
        .event(
            HostEvent::Init {
                protocol: 2,
                abi: 2,
                api_version: "0.0.1".into(),
                host_version: "0.0.2".into(),
                role: Role::Control,
                generation: Generation::default(),
                capabilities: Default::default(),
                features: Default::default(),
                snapshot: None,
            },
            &mut host,
            1_730_000_000_000,
        )
        .unwrap();
    let _ = host.pop(); // SecretRead
    let _ = host.pop(); // StateRead

    let netscape = "\
# Netscape HTTP Cookie File
.youtube.com\tTRUE\t/\tTRUE\t1800000000\tSAPISID\tmy_sapisid_token
.youtube.com\tTRUE\t/\tTRUE\t1800000000\t__Secure-1PSID\tmy_1psid
";
    let mut form = BTreeMap::new();
    form.insert("credential".into(), netscape.into());
    form.insert("account_label".into(), String::new());
    plugin
        .event(
            win(HostEvent::ModalSubmit {
                id: "yt_login".into(),
                values: form,
            }),
            &mut host,
            1_730_000_000_000,
        )
        .unwrap();
    let (sec_op, sec_task) = host.pop();
    assert!(matches!(sec_task, Task::SecretWrite { .. }));
    let login_cmds = plugin
        .event(
            win(done(
                sec_op,
                json!({"ok": {"stored": true, "revision": "1"}}),
            )),
            &mut host,
            1_730_000_000_000,
        )
        .unwrap();
    assert!(
        login_cmds
            .iter()
            .any(|c| matches!(c, HostCommand::SetSources { .. }))
    );

    // Account probe POST body blob must be closed immediately after HttpStart.
    let (probe_op, probe_task) = host.pop();
    if let Task::HttpStart {
        body_handle: Some(b),
        headers,
        ..
    } = probe_task
    {
        assert!(host.closed.contains(&b), "POST body blob must be closed");
        assert!(
            headers
                .iter()
                .any(|(k, v)| k == "Authorization" && v.starts_with("SAPISIDHASH "))
        );
    } else {
        panic!("expected AccountProbe POST task");
    }
    let probe_cmds = feed_http(
        &mut plugin,
        &mut host,
        probe_op,
        200,
        br#"{"actions":[{"openPopupAction":{"popup":{"multiPageMenuRenderer":{"header":{"activeAccountHeaderRenderer":{"accountName":{"runs":[{"text":"Alpen Studio"}]}}}}}}}]}"#,
    );
    assert!(probe_cmds.iter().any(|c| matches!(
        c,
        HostCommand::ShowToast { message } if message.contains("Alpen Studio")
    )));
    // Account update persists enriched name.
    let (_persist_op, _) = host.pop();

    // Browse `home` feed and extract videos, playlists, and continuation token.
    plugin
        .event(
            win(HostEvent::SourceBrowse {
                request_id: Id(50),
                source_id: "home".into(),
                folder_id: None,
                page: None,
                query: None,
                filters: BTreeMap::new(),
            }),
            &mut host,
            1_730_000_000_000,
        )
        .unwrap();
    let (browse_op, _) = host.pop();
    let browse_json = json!({
        "contents": {
            "twoColumnBrowseResultsRenderer": {
                "tabs": [{
                    "tabRenderer": {
                        "content": {
                            "richGridRenderer": {
                                "contents": [
                                    {
                                        "richItemRenderer": {
                                            "content": {
                                                "videoRenderer": {
                                                    "videoId": "dQw4w9WgXcQ",
                                                    "title": {"runs": [{"text": "Never Gonna Give You Up"}]},
                                                    "ownerText": {"runs": [{"text": "Rick Astley"}]},
                                                    "shortViewCountText": {"simpleText": "1.5B views"},
                                                    "lengthText": {"simpleText": "3:33"}
                                                }
                                            }
                                        }
                                    },
                                    {
                                        "continuationItemRenderer": {
                                            "continuationEndpoint": {
                                                "continuationCommand": {"token": "CONT_TOKEN_2"}
                                            }
                                        }
                                    }
                                ]
                            }
                        }
                    }
                }]
            }
        }
    });
    let page_cmds = feed_http(
        &mut plugin,
        &mut host,
        browse_op,
        200,
        &serde_json::to_vec(&browse_json).unwrap(),
    );
    let Some(HostCommand::ProvideSourcePage { request_id, page }) = page_cmds.first() else {
        panic!("expected ProvideSourcePage, got {page_cmds:?}");
    };
    assert_eq!(*request_id, Id(50));
    assert_eq!(page.entries.len(), 1);
    assert_eq!(page.entries[0].id, "video:dQw4w9WgXcQ");
    assert_eq!(page.entries[0].duration, Some(213.0));
    assert_eq!(page.next_page.as_deref(), Some("it:CONT_TOKEN_2"));
}

#[test]
fn split_track_4k_dash_subtitles_heatmap_chapters_and_sponsorblock_work() {
    let mut plugin = YoutubePlugin::default();
    let mut host = MockHost::default();

    // 1. Resolve URL via ANDROID -> 4K60 VP9 video + Opus default audio.
    plugin
        .event(
            win(HostEvent::ResolveUrl {
                request_id: Id(77),
                url: "https://www.youtube.com/watch?v=aqz-KE-bpKQ".into(),
            }),
            &mut host,
            1_730_000_000_000,
        )
        .unwrap();
    let (player_op, _) = host.pop();
    let player_json = json!({
        "playabilityStatus": {"status": "OK"},
        "videoDetails": {
            "videoId": "aqz-KE-bpKQ",
            "title": "Big Buck Bunny 4K",
            "author": "Blender Foundation",
            "lengthSeconds": "634",
            "isLiveContent": false,
            "shortDescription": "00:00 Opening\n02:15 Butterfly\n05:30 Finale"
        },
        "streamingData": {
            "adaptiveFormats": [
                {
                    "itag": 315,
                    "url": "https://rr1---sn-abc.googlevideo.com/videoplayback?itag=315",
                    "mimeType": "video/webm; codecs=\"vp9\"",
                    "height": 2160,
                    "fps": 60,
                    "bitrate": 18000000
                },
                {
                    "itag": 137,
                    "url": "https://rr1---sn-abc.googlevideo.com/videoplayback?itag=137",
                    "mimeType": "video/mp4; codecs=\"avc1.640028\"",
                    "height": 1080,
                    "fps": 30,
                    "bitrate": 4200000
                },
                {
                    "itag": 251,
                    "url": "https://rr1---sn-abc.googlevideo.com/videoplayback?itag=251",
                    "mimeType": "audio/webm; codecs=\"opus\"",
                    "bitrate": 160000,
                    "audioTrack": {"displayName": "English original", "id": "en.4", "audioIsDefault": true}
                }
            ]
        },
        "captions": {
            "playerCaptionsTracklistRenderer": {
                "captionTracks": [
                    {
                        "baseUrl": "https://www.youtube.com/api/timedtext?v=aqz-KE-bpKQ&lang=zh_CN",
                        "name": {"simpleText": "中文（简体）"},
                        "languageCode": "zh_CN"
                    }
                ]
            }
        }
    });
    let resolve_cmds = feed_http(
        &mut plugin,
        &mut host,
        player_op,
        200,
        &serde_json::to_vec(&player_json).unwrap(),
    );
    let Some(HostCommand::ResolveStream { request_id, media }) = resolve_cmds.first() else {
        panic!("expected ResolveStream, got {resolve_cmds:?}");
    };
    assert_eq!(*request_id, Id(77));
    assert_eq!(
        media.stream.active_variant.as_deref(),
        Some("v.2160p60.vp9.dash")
    );
    assert_eq!(media.stream.audio_tracks.len(), 1);
    assert_eq!(media.stream.audio_tracks[0].lang.as_deref(), Some("en"));
    let StreamSource::DirectHttp { primary, .. } = &media.stream.source else {
        panic!("expected DirectHttp");
    };
    assert!(primary.url.contains("itag=315"));

    // 2. MediaOpened triggers cached description chapters, json3 subtitle staging,
    // `/youtubei/v1/next` heatmap, and SponsorBlock non-overlapping skip ranges!
    let open_cmds = plugin
        .event(
            win(HostEvent::MediaOpened {
                generation: Generation {
                    media: Id(7),
                    seek: Id(0),
                    context: Id(1),
                },
                snapshot: iris_plugin_sdk::api::v2::source::PlaybackSnapshot {
                    media: Some(Id(7)),
                    uri: Some("https://www.youtube.com/watch?v=aqz-KE-bpKQ".into()),
                    title: Some("Big Buck Bunny 4K".into()),
                    ..Default::default()
                },
            }),
            &mut host,
            1_730_000_000_000,
        )
        .unwrap();
    assert!(open_cmds.iter().any(|c| matches!(
        c,
        HostCommand::SetTimelineMeta { chapters, .. } if chapters.len() == 3
    )));

    // Pop SubtitleTrack GET, InnerTubeNext POST, and SponsorBlock GET.
    let (sub_http_op, _) = host.pop();
    let (next_http_op, _) = host.pop();
    let (sb_http_op, _) = host.pop();

    // Feed json3 captions -> ArtifactBegin -> ArtifactWrite -> AttachSubtitle.
    let json3_body = br#"{"events":[{"tStartMs":1000,"dDurationMs":2500,"segs":[{"utf8":"Hello "},{"utf8":"Iris!"}]}]}"#;
    let _ = feed_http(&mut plugin, &mut host, sub_http_op, 200, json3_body);
    let (art_begin_op, art_task) = host.pop();
    assert!(matches!(
        art_task,
        Task::ArtifactBegin {
            format: ArtifactFormat::WebVtt
        }
    ));
    plugin
        .event(
            win(done(
                art_begin_op,
                json!({"ok": {"artifact_writer": "501"}}),
            )),
            &mut host,
            1_730_000_000_000,
        )
        .unwrap();
    let (art_write_op, write_task) = host.pop();
    assert!(matches!(
        write_task,
        Task::ArtifactWrite { finish: true, .. }
    ));
    let sub_attach_cmds = plugin
        .event(
            win(done(
                art_write_op,
                json!({"ok": {"artifact": "601", "bytes": "64", "format": "vtt"}}),
            )),
            &mut host,
            1_730_000_000_000,
        )
        .unwrap();
    assert!(sub_attach_cmds.iter().any(|c| matches!(
        c,
        HostCommand::AttachSubtitle { lang: Some(lang), .. } if lang == "zh-CN"
    )));

    // Feed Most Replayed heatmap via InnerTubeNext.
    let next_json = json!({
        "playerOverlays": {
            "playerOverlayRenderer": {
                "decoratedPlayerBarRenderer": {
                    "playerBar": {
                        "multiMarkersPlayerBarRenderer": {
                            "markersMap": [{
                                "value": {
                                    "heatmap": {
                                        "heatmapRenderer": {
                                            "heatMarkers": [
                                                {"heatMarkerRenderer": {"timeRangeStartMillis": 0, "markerDurationMillis": 5000, "heatMarkerIntensityScoreNormalized": 0.42}},
                                                {"heatMarkerRenderer": {"timeRangeStartMillis": 5000, "markerDurationMillis": 5000, "heatMarkerIntensityScoreNormalized": 0.95}}
                                            ]
                                        }
                                    }
                                }
                            }]
                        }
                    }
                }
            }
        }
    });
    let next_cmds = feed_http(
        &mut plugin,
        &mut host,
        next_http_op,
        200,
        &serde_json::to_vec(&next_json).unwrap(),
    );
    assert!(next_cmds.iter().any(|c| matches!(
        c,
        HostCommand::SetTimelineMeta { heat, .. } if heat.len() == 2 && heat[1].intensity == 95
    )));

    // Feed overlapping SponsorBlock segments -> verify strictly non-overlapping SkipRanges!
    let sb_json = br#"[
        {"segment": [10.0, 25.0], "category": "intro"},
        {"segment": [20.0, 35.5], "category": "sponsor"},
        {"segment": [100.0, 115.0], "category": "outro"}
    ]"#;
    let sb_cmds = feed_http(&mut plugin, &mut host, sb_http_op, 200, sb_json);
    let Some(HostCommand::SetTimelineMeta { skip, .. }) = sb_cmds
        .iter()
        .find(|c| matches!(c, HostCommand::SetTimelineMeta { .. }))
    else {
        panic!("expected SetTimelineMeta with SponsorBlock skip ranges");
    };
    assert_eq!(skip.len(), 3);
    assert_eq!((skip[0].start_ms.0, skip[0].end_ms.0), (10_000, 25_000));
    assert_eq!((skip[1].start_ms.0, skip[1].end_ms.0), (25_000, 35_500));
    assert_eq!((skip[2].start_ms.0, skip[2].end_ms.0), (100_000, 115_000));
}

#[test]
fn player_auto_falls_back_from_android_to_ios_to_custom_piped_and_private_origin_consent() {
    let mut plugin = YoutubePlugin::default();
    let mut host = MockHost::default();

    // Verify unauthenticated `home` and retired `trending` use InnerTube discovery `/search`
    // directly instead of hitting `FEwhat_to_watch` / `FEtrending` or dead `pipedapi.kavin.rocks`.
    plugin
        .event(
            win(HostEvent::SourceBrowse {
                request_id: Id(80),
                source_id: "home".into(),
                folder_id: None,
                page: None,
                query: None,
                filters: BTreeMap::new(),
            }),
            &mut host,
            1_730_000_000_000,
        )
        .unwrap();
    let (_, home_task) = host.pop();
    assert!(matches!(
        home_task,
        Task::HttpStart { ref url, .. } if url.contains("/youtubei/v1/search")
    ));

    plugin
        .event(
            win(HostEvent::SourceBrowse {
                request_id: Id(81),
                source_id: "trending".into(),
                folder_id: None,
                page: None,
                query: None,
                filters: BTreeMap::new(),
            }),
            &mut host,
            1_730_000_000_000,
        )
        .unwrap();
    let (_, trending_task) = host.pop();
    assert!(matches!(
        trending_task,
        Task::HttpStart { ref url, .. } if url.contains("/youtubei/v1/search")
    ));

    // Default `Auto` mode without custom instance surfaces InnerTube errors directly
    // without calling `pipedapi.kavin.rocks` (which returns Cloudflare 403).
    plugin
        .event(
            win(HostEvent::SourceResolve {
                request_id: Id(85),
                source_id: "home".into(),
                folder_id: None,
                entry_id: "video:dQw4w9WgXcQ".into(),
                variant: None,
            }),
            &mut host,
            1_730_000_000_000,
        )
        .unwrap();
    let (op_a, _) = host.pop();
    let blocked =
        br#"{"playabilityStatus":{"status":"LOGIN_REQUIRED","reason":"Sign in to confirm"}}"#;
    assert!(feed_http(&mut plugin, &mut host, op_a, 200, blocked).is_empty());
    let (op_i, _) = host.pop();
    let no_piped_err = feed_http(&mut plugin, &mut host, op_i, 403, b"{}");
    assert!(matches!(
        no_piped_err.first(),
        Some(HostCommand::SourceError {
            request_id: Id(85),
            ..
        })
    ));

    // When a custom public Piped instance IS configured, `Auto` mode falls back to it!
    plugin.prefs.custom_instance = "https://piped.myinstance.example".into();
    plugin
        .event(
            win(HostEvent::SourceResolve {
                request_id: Id(88),
                source_id: "home".into(),
                folder_id: None,
                entry_id: "video:dQw4w9WgXcQ".into(),
                variant: None,
            }),
            &mut host,
            1_730_000_000_000,
        )
        .unwrap();

    // 1. ANDROID returns LOGIN_REQUIRED -> automatically advances to IOS!
    let (vr_op, _) = host.pop();
    let cmds1 = feed_http(&mut plugin, &mut host, vr_op, 200, blocked);
    assert!(cmds1.is_empty());

    // 2. IOS also fails -> automatically advances to configured Piped fallback instance!
    let (ios_op, _) = host.pop();
    let cmds2 = feed_http(&mut plugin, &mut host, ios_op, 403, b"{}");
    assert!(cmds2.is_empty());

    // 3. Piped returns playable 1080p stream -> ResolveStream succeeds!
    let (piped_op, piped_task) = host.pop();
    let Task::HttpStart { url, .. } = piped_task else {
        panic!("expected Piped GET");
    };
    assert_eq!(url, "https://piped.myinstance.example/streams/dQw4w9WgXcQ");
    let piped_body = json!({
        "title": "Fallback Resolved Video",
        "uploader": "Fallback Channel",
        "duration": 212,
        "videoStreams": [
            {"url": "https://pipedproxy.example.com/video.webm", "height": 1080, "fps": 60, "codec": "vp9", "videoOnly": true, "bitrate": 3500000}
        ],
        "audioStreams": [
            {"url": "https://pipedproxy.example.com/audio.webm", "codec": "opus", "bitrate": 160000}
        ]
    });
    let cmds3 = feed_http(
        &mut plugin,
        &mut host,
        piped_op,
        200,
        &serde_json::to_vec(&piped_body).unwrap(),
    );
    assert!(matches!(
        cmds3.first(),
        Some(HostCommand::ResolveStream {
            request_id: Id(88),
            ..
        })
    ));

    // 4. Configuring a LAN self-hosted Invidious instance triggers OriginLookup -> RequestOrigin!
    let mut modal_vals = BTreeMap::new();
    modal_vals.insert("mode".into(), "invidious".into());
    modal_vals.insert("instance".into(), "http://192.168.1.88:3000".into());
    modal_vals.insert("region".into(), "JP".into());
    plugin
        .event(
            win(HostEvent::ModalSubmit {
                id: "yt_backend".into(),
                values: modal_vals,
            }),
            &mut host,
            1_730_000_000_000,
        )
        .unwrap();
    let (_prefs_write, _) = host.pop();
    let (lookup_op, lookup_task) = host.pop();
    assert!(matches!(lookup_task, Task::OriginLookup { .. }));
    let consent_cmds = plugin
        .event(
            win(done(
                lookup_op,
                json!({"error": {"code": -2, "message": "not granted yet"}}),
            )),
            &mut host,
            1_730_000_000_000,
        )
        .unwrap();
    let Some(HostCommand::RequestOrigin {
        request_id: consent_req,
        origin,
    }) = consent_cmds.first()
    else {
        panic!("expected RequestOrigin, got {consent_cmds:?}");
    };
    assert_eq!(origin, "http://192.168.1.88:3000");

    let granted_cmds = plugin
        .event(
            win(HostEvent::OriginGranted {
                request_id: *consent_req,
                origin: origin.clone(),
                grant: Some(Id(999)),
                insecure_auth: false,
            }),
            &mut host,
            1_730_000_000_000,
        )
        .unwrap();
    assert!(
        granted_cmds
            .iter()
            .any(|c| matches!(c, HostCommand::RefreshSource { .. }))
    );
    assert_eq!(
        plugin.origin_grants.get("http://192.168.1.88:3000"),
        Some(&Id(999))
    );
}

#[test]
fn xml_transcript_entities_convert_to_clean_webvtt() {
    let xml = br#"<?xml version="1.0" encoding="utf-8" ?><transcript><text start="0.5" dur="2.25">Hello &amp; welcome &#39;Iris&#39;!</text><text start="3.0" dur="1.5">Line &lt;2&gt;</text></transcript>"#;
    let vtt = enhance::subtitle_payload_to_webvtt(xml).expect("valid WebVTT");
    assert!(vtt.starts_with("WEBVTT\n\n"));
    assert!(vtt.contains("00:00:00.500 --> 00:00:02.750\nHello & welcome 'Iris'!"));
    assert!(vtt.contains("00:00:03.000 --> 00:00:04.500\nLine <2>"));

    let srv3 = br#"<?xml version="1.0" encoding="utf-8" ?><timedtext format="3"><body><p t="1360" d="1680"><s>Never </s><s>gonna </s><s>give you up</s></p></body></timedtext>"#;
    let srv3_vtt = enhance::subtitle_payload_to_webvtt(srv3).expect("valid srv3 WebVTT");
    assert!(srv3_vtt.contains("00:00:01.360 --> 00:00:03.040\nNever gonna give you up"));

    let next_entity = json!({
        "frameworkUpdates": {
            "entityBatchUpdate": {
                "mutations": [
                    {
                        "payload": {
                            "macroMarkersListEntity": {
                                "markersList": {
                                    "markerType": "MARKER_TYPE_HEATMAP",
                                    "markers": [
                                        { "durationMillis": "2120", "intensityScoreNormalized": 0.35 },
                                        { "startMillis": "2120", "durationMillis": "2120", "intensityScoreNormalized": 0.91 }
                                    ]
                                }
                            }
                        }
                    },
                    {
                        "payload": {
                            "macroMarkersListEntity": {
                                "markersList": {
                                    "markerType": "MARKER_TYPE_CHAPTERS",
                                    "markers": [
                                        { "title": { "simpleText": "Intro" } },
                                        { "startMillis": "45000", "title": { "runs": [{ "text": "Chorus" }] } }
                                    ]
                                }
                            }
                        }
                    }
                ]
            }
        }
    });
    let (ch, heat, _) = innertube::parse_next_enhancements(&next_entity, "home");
    assert_eq!(ch.len(), 2);
    assert_eq!(ch[0].start_ms.0, 0);
    assert_eq!(ch[0].title, "Intro");
    assert_eq!(ch[1].start_ms.0, 45_000);
    assert_eq!(ch[1].title, "Chorus");
    assert_eq!(heat.len(), 2);
    assert_eq!(heat[0].start_ms.0, 0);
    assert_eq!(heat[0].end_ms.0, 2120);
    assert_eq!(heat[1].intensity, 91);
}

#[test]
fn host_events_with_v012_rich_playback_snapshot_and_future_fields_decode_cleanly() {
    let raw_events = [
        r#"{"event":"window","window":"1","generation":{"media":"1","seek":"0","context":"0"},"body":{"event":"window_opened","snapshot":{"media":"1","uri":null,"title":null,"kind":"video","position":0.0,"duration":120.0,"paused":false,"volume":100.0,"muted":false,"speed":1.0,"favorite":false,"chapter":null,"is_live":false,"buffering":false,"tracks":[{"id":1,"kind":"audio","title":"English","lang":"en","codec":"opus","selected":true,"external":false,"future_track_flag":1}],"video_width":3840,"video_height":2160,"hwdec":"videotoolbox","subs_visible":true,"sub_delay":0.0,"fullscreen":false,"ab_start":null,"ab_end":null,"future_snapshot_field":true}},"future_envelope_field":1}"#,
        r#"{"event":"window","window":"1","generation":{"media":"1","seek":"0","context":"0"},"body":{"event":"command","id":"toggle_sponsorblock","snapshot":{"media":"1","uri":"https://www.youtube.com/watch?v=aqz-KE-bpKQ","title":"Demo","kind":"video","position":12.5,"duration":120.0,"paused":false,"volume":80.0,"muted":false,"speed":1.25,"favorite":true,"chapter":0,"is_live":false,"buffering":false,"tracks":[],"video_width":1920,"video_height":1080,"hwdec":null,"subs_visible":false,"sub_delay":0.0,"fullscreen":true,"ab_start":5.0,"ab_end":30.0}}}"#,
    ];
    let mut plugin = YoutubePlugin::default();
    let mut host = MockHost::default();
    for raw in raw_events {
        let ev: HostEvent<Value> =
            iris_plugin_sdk::json::decode(raw.as_bytes(), iris_plugin_sdk::api::v2::MESSAGE_LIMIT)
                .expect("v0.0.12 host event with rich PlaybackSnapshot must decode cleanly");
        plugin
            .event(ev, &mut host, 1_730_000_000_000)
            .expect("plugin must handle v0.0.12 host event without error");
    }
}
