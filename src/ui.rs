//! Declarative SidebarPanel (settings + account only), StatusBadge, Login Modal, Direct Target Modal,
//! Backend Instance Modal, and dynamic `SourceDescriptor` builders.

use crate::auth::{BackendMode, Preferences, StoredSession, height_label};
use iris_plugin_sdk::api::{
    ButtonSpec, PluginModal, SelectOption, SidebarPanel, SidebarSection, StatusBadge, Widget,
    v2::{HostCommand, source::SourceDescriptor},
};

pub fn sync_window_ui(
    session: &StoredSession,
    prefs: &Preferences,
    active_video_id: Option<&str>,
    skip_count: usize,
    has_private_grant: bool,
) -> Vec<HostCommand> {
    let status_text = if active_video_id.is_some() && prefs.sponsorblock_enabled && skip_count > 0 {
        format!("YouTube · 跳过 {skip_count} 段")
    } else if prefs.preferred_height == 0 {
        "YouTube · 纯音频".into()
    } else {
        format!("YouTube · {}", height_label(prefs.preferred_height))
    };

    let badge = StatusBadge {
        id: "yt_status".into(),
        text: status_text,
        tooltip: Some("点击开关「跳过赞助片段」".into()),
        accent: active_video_id.is_some() && prefs.sponsorblock_enabled,
        action_id: Some("toggle_sponsorblock".into()),
        color: None,
    };

    let mut account_widgets = Vec::new();
    if session.is_authenticated() {
        let name = session
            .account_name
            .as_deref()
            .unwrap_or(if !session.access_token.is_empty() {
                "已登录（令牌）"
            } else {
                "已登录（Cookie）"
            });
        account_widgets.push(Widget::Stat {
            label: "账号".into(),
            value: name.to_owned(),
            accent: true,
            color: None,
        });
        account_widgets.push(Widget::ButtonGroup {
            buttons: vec![
                ButtonSpec {
                    label: "重新登录".into(),
                    action_id: "login".into(),
                    icon: None,
                    accent: false,
                    color: None,
                    disabled: false,
                    tooltip: None,
                },
                ButtonSpec {
                    label: "退出".into(),
                    action_id: "logout".into(),
                    icon: None,
                    accent: false,
                    color: None,
                    disabled: false,
                    tooltip: None,
                },
            ],
        });
    } else {
        account_widgets.push(Widget::Label {
            text: "登录后可看订阅、片单和历史。首页、趋势、直播不用登录。".into(),
            muted: true,
            mono: false,
            color: None,
            size: None,
            bold: false,
            visible_when: None,
        });
        account_widgets.push(Widget::Button {
            label: "登录…".into(),
            action_id: "login".into(),
            icon: None,
            accent: true,
            color: None,
            disabled: false,
            tooltip: None,
        });
    }
    account_widgets.push(Widget::Label {
        text: "凭据只存系统钥匙串，不写进文件或日志。".into(),
        muted: true,
        mono: false,
        color: None,
        size: None,
        bold: false,
        visible_when: None,
    });

    let playback_section = SidebarSection {
        heading: "播放".into(),
        widgets: vec![
            Widget::Select {
                id: "preferred_height".into(),
                label: Some("默认画质".into()),
                selected: prefs.preferred_height.to_string(),
                options: vec![
                    opt("2160", "4K"),
                    opt("1440", "2K"),
                    opt("1080", "1080P"),
                    opt("720", "720P"),
                    opt("480", "480P"),
                    opt("0", "只听声音"),
                ],
                action_id: Some("set_preferred_height".into()),
                visible_when: None,
            },
            Widget::Select {
                id: "preferred_codec".into(),
                label: Some("视频编码".into()),
                selected: prefs.preferred_codec.clone(),
                options: vec![
                    opt("vp9", "VP9（推荐，兼容最好）"),
                    opt("av1", "AV1（更省流量）"),
                    opt("avc", "H.264（老机器）"),
                ],
                action_id: Some("set_preferred_codec".into()),
                visible_when: None,
            },
            Widget::Label {
                text: "机器不支持所选编码时自动换。".into(),
                muted: true,
                mono: false,
                color: None,
                size: None,
                bold: false,
                visible_when: None,
            },
            Widget::Toggle {
                id: "sponsorblock_enabled".into(),
                label: "跳过赞助片段".into(),
                checked: prefs.sponsorblock_enabled,
                action_id: Some("set_sponsorblock_enabled".into()),
                visible_when: None,
            },
            Widget::Label {
                text: "用社区标注（SponsorBlock），片头片尾、赞助口播会标在进度条上。".into(),
                muted: true,
                mono: false,
                color: None,
                size: None,
                bold: false,
                visible_when: None,
            },
            Widget::Toggle {
                id: "subtitles_enabled".into(),
                label: "自动加载字幕".into(),
                checked: prefs.subtitles_enabled,
                action_id: Some("set_subtitles_enabled".into()),
                visible_when: None,
            },
            Widget::Select {
                id: "preferred_sub_lang".into(),
                label: Some("字幕语言".into()),
                selected: prefs.preferred_sub_lang.clone(),
                options: vec![
                    opt("zh-Hans", "简体中文"),
                    opt("zh-Hant", "繁體中文"),
                    opt("en", "English"),
                    opt("ja", "日本語"),
                    opt("all", "全部（最多 4 条）"),
                ],
                action_id: Some("set_preferred_sub_lang".into()),
                visible_when: None,
            },
        ],
        collapsible: false,
        collapsed: false,
    };

    let instance = prefs.custom_instance.trim();
    let mut advanced_widgets = vec![
        Widget::Select {
            id: "backend_mode".into(),
            label: Some("视频来源".into()),
            selected: prefs.backend_mode.as_str().into(),
            options: vec![
                opt(BackendMode::Auto.as_str(), BackendMode::Auto.label()),
                opt(
                    BackendMode::InnerTube.as_str(),
                    BackendMode::InnerTube.label(),
                ),
                opt(BackendMode::Piped.as_str(), BackendMode::Piped.label()),
                opt(
                    BackendMode::Invidious.as_str(),
                    BackendMode::Invidious.label(),
                ),
            ],
            action_id: Some("set_backend_mode".into()),
            visible_when: None,
        },
        Widget::Label {
            text: "直连走 YouTube InnerTube 接口；备用服务器是 Piped / Invidious 实例。".into(),
            muted: true,
            mono: false,
            color: None,
            size: None,
            bold: false,
            visible_when: None,
        },
        Widget::Stat {
            label: "备用服务器".into(),
            value: if instance.is_empty() {
                "未设置".into()
            } else {
                instance.to_owned()
            },
            accent: has_private_grant,
            color: None,
        },
    ];
    if has_private_grant {
        advanced_widgets.push(Widget::Label {
            text: "已允许连接这台局域网服务器。".into(),
            muted: true,
            mono: false,
            color: None,
            size: None,
            bold: false,
            visible_when: None,
        });
    }
    advanced_widgets.push(Widget::Button {
        label: "设置备用服务器和趋势地区…".into(),
        action_id: "configure_backend".into(),
        icon: None,
        accent: false,
        color: None,
        disabled: false,
        tooltip: None,
    });

    let panel = SidebarPanel {
        title: "YouTube".into(),
        sections: vec![
            SidebarSection {
                heading: "账号".into(),
                widgets: account_widgets,
                collapsible: false,
                collapsed: false,
            },
            playback_section,
            SidebarSection {
                heading: "高级".into(),
                widgets: advanced_widgets,
                collapsible: false,
                collapsed: false,
            },
        ],
        timer: None,
    };

    vec![
        HostCommand::SetSidebar {
            panel: Some(Box::new(panel)),
        },
        HostCommand::SetStatuses {
            badges: vec![badge],
        },
    ]
}

pub fn build_login_modal(current_name: Option<&str>) -> PluginModal {
    PluginModal {
        id: "yt_login".into(),
        title: "登录 YouTube 账号".into(),
        subtitle: Some(
            "凭据加密存储于 macOS 钥匙串 / Windows 凭据管理器，绝不写入明文文件；支持浏览器 Cookie、Netscape cookies.txt 或 OAuth Bearer 令牌".into(),
        ),
        widgets: vec![
            Widget::Input {
                id: "credential".into(),
                label: Some("YouTube Cookie（需含 SAPISID 或 __Secure-3PAPISID）或 Bearer 令牌".into()),
                value: String::new(),
                placeholder: "SAPISID=xxx; __Secure-1PSID=yyy; SID=zzz 或 Bearer ya29...".into(),
                secret: true,
                action_id: None,visible_when: None,
            },
            Widget::Input {
                id: "account_label".into(),
                label: Some("备注名称（可选，未填则自动向 YouTube 查询频道昵称）".into()),
                value: current_name.unwrap_or("").to_owned(),
                placeholder: "例如：主账号".into(),
                secret: false,
                action_id: None,visible_when: None,
            },
        ],
        submit_label: Some("保存并验证".into()),
        cancel_label: Some("取消".into()),
        timer: None,
        width: None,
        max_height: None,
        hide_footer: false,secondary_actions: Vec::new(), status: None,
    }
}

pub fn build_target_modal() -> PluginModal {
    PluginModal {
        id: "yt_open_target".into(),
        title: "打开 YouTube 视频、片单或频道".into(),
        subtitle: Some(
            "支持 11 位视频 ID、youtube.com / youtu.be / shorts / live 链接、PL 片单号或 @handle / UC 频道号；提交后放在「YouTube · 首页」最上面。也可以直接粘贴到搜索框，或按 Ctrl+U / ⌘U 粘贴链接播放".into(),
        ),
        widgets: vec![Widget::Input {
            id: "target".into(),
            label: Some("目标链接或编号".into()),
            value: String::new(),
            placeholder: "https://www.youtube.com/watch?v=dQw4w9WgXcQ 或 PL... 或 @mkbhd".into(),
            secret: false,
            action_id: None,visible_when: None,
        }],
        submit_label: Some("放到首页".into()),
        cancel_label: Some("取消".into()),
        timer: None,
        width: None,
        max_height: None,
        hide_footer: false,secondary_actions: Vec::new(), status: None,
    }
}

pub fn build_backend_modal(prefs: &Preferences) -> PluginModal {
    PluginModal {
        id: "yt_backend".into(),
        title: "YouTube 视频来源与备用服务器".into(),
        subtitle: Some(
            "备用服务器可以是公共的，也可以是家里自建的 Piped / Invidious 实例。填局域网地址时，Iris 会先问你是否允许连接。".into(),
        ),
        widgets: vec![
            Widget::Select {
                id: "mode".into(),
                label: Some("视频来源".into()),
                selected: prefs.backend_mode.as_str().into(),
                options: vec![
                    opt(BackendMode::Auto.as_str(), BackendMode::Auto.label()),
                    opt(BackendMode::InnerTube.as_str(), BackendMode::InnerTube.label()),
                    opt(BackendMode::Piped.as_str(), BackendMode::Piped.label()),
                    opt(BackendMode::Invidious.as_str(), BackendMode::Invidious.label()),
                ],
                action_id: None,visible_when: None,
            },
            Widget::Input {
                id: "instance".into(),
                label: Some("备用服务器地址（Piped / Invidious API）".into()),
                value: prefs.custom_instance.clone(),
                placeholder: "https://pipedapi.kavin.rocks 或 http://192.168.1.50:3000".into(),
                secret: false,
                action_id: None,visible_when: None,
            },
            Widget::Input {
                id: "region".into(),
                label: Some("趋势地区（两位国家/地区代码，如 US、JP）".into()),
                value: prefs.region.clone(),
                placeholder: "US / JP / HK / TW / GB".into(),
                secret: false,
                action_id: None,visible_when: None,
            },
        ],
        submit_label: Some("保存配置".into()),
        cancel_label: Some("取消".into()),
        timer: None,
        width: None,
        max_height: None,
        hide_footer: false,secondary_actions: Vec::new(), status: None,
    }
}

pub fn sync_sources(authenticated: bool) -> HostCommand {
    let src = |id: &str, name: &str, subtitle: &str, icon: &str, search: bool, auth: bool| {
        SourceDescriptor {
            id: id.into(),
            name: name.into(),
            subtitle: Some(subtitle.into()),
            icon: Some(icon.into()),
            badge: Some("YouTube".into()),
            supports_search: search,
            requires_auth: auth && !authenticated,
            auth_command_id: auth.then(|| "login".into()),
            configurable: false,
            removable: false,
        }
    };
    HostCommand::SetSources {
        sources: vec![
            src(
                "home",
                "YouTube · 首页",
                "首页推荐，搜索视频、直播、片单和频道",
                "video",
                true,
                false,
            ),
            src(
                "trending",
                "YouTube · 趋势",
                "所在地区时下流行的视频",
                "video",
                true,
                false,
            ),
            src(
                "live",
                "YouTube · 直播",
                "正在直播的频道",
                "globe",
                true,
                false,
            ),
            src(
                "subscriptions",
                "YouTube · 订阅",
                "已订阅频道的最新视频（需登录）",
                "video",
                false,
                true,
            ),
            src(
                "playlists",
                "YouTube · 片单",
                "稍后观看、赞过的视频和你的片单（需登录）",
                "folder",
                true,
                true,
            ),
            src(
                "history",
                "YouTube · 历史",
                "账号的观看记录（需登录）",
                "video",
                false,
                true,
            ),
        ],
    }
}

pub fn refresh_all_sources() -> Vec<HostCommand> {
    [
        "home",
        "trending",
        "live",
        "subscriptions",
        "playlists",
        "history",
    ]
    .into_iter()
    .map(|sid| HostCommand::RefreshSource {
        source_id: sid.into(),
    })
    .collect()
}

pub fn toast(msg: impl Into<String>) -> HostCommand {
    HostCommand::ShowToast {
        message: msg.into(),
    }
}

fn opt(value: &str, label: &str) -> SelectOption {
    SelectOption {
        value: value.into(),
        label: label.into(),
    }
}
