//! YouTube session credentials (`SAPISIDHASH` cookies / OAuth Bearer token),
//! Netscape `cookies.txt` & raw `Cookie` header parsing, user preferences,
//! and Piped / Invidious custom origin policy helpers.

use crate::target::{sanitize_text, sha1_hex};
use serde::{Deserialize, Serialize};
use std::net::IpAddr;
use url::Url;

pub const WEB_ORIGIN: &str = "https://www.youtube.com";
pub const WEB_USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/133.0.0.0 Safari/537.36";
pub const ANDROID_USER_AGENT: &str =
    "com.google.android.youtube/20.10.38 (Linux; U; Android 14) gzip";
pub const IOS_USER_AGENT: &str =
    "com.google.ios.youtube/20.10.4 (iPhone16,2; U; CPU iOS 18_3_2 like Mac OS X;)";

pub const DEFAULT_FALLBACK_INSTANCE: &str = "https://pipedapi.kavin.rocks";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BackendMode {
    #[default]
    Auto,
    InnerTube,
    Piped,
    Invidious,
}

impl BackendMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::InnerTube => "innertube",
            Self::Piped => "piped",
            Self::Invidious => "invidious",
        }
    }

    pub fn from_input(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "innertube" => Self::InnerTube,
            "piped" => Self::Piped,
            "invidious" => Self::Invidious,
            _ => Self::Auto,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Auto => "自动 — 直连失败时改用备用服务器",
            Self::InnerTube => "只直连 YouTube",
            Self::Piped => "优先用备用服务器（Piped）",
            Self::Invidious => "优先用备用服务器（Invidious）",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Preferences {
    #[serde(default = "default_height")]
    pub preferred_height: u32,
    #[serde(default = "default_codec")]
    pub preferred_codec: String,
    #[serde(default = "default_true")]
    pub sponsorblock_enabled: bool,
    #[serde(default = "default_true")]
    pub subtitles_enabled: bool,
    #[serde(default = "default_sub_lang")]
    pub preferred_sub_lang: String,
    #[serde(default)]
    pub backend_mode: BackendMode,
    #[serde(default = "default_instance")]
    pub custom_instance: String,
    #[serde(default = "default_region")]
    pub region: String,
}

fn default_true() -> bool {
    true
}
fn default_height() -> u32 {
    2160
}
fn default_codec() -> String {
    "vp9".into()
}
fn default_sub_lang() -> String {
    "zh-Hans".into()
}
fn default_instance() -> String {
    DEFAULT_FALLBACK_INSTANCE.into()
}
fn default_region() -> String {
    "US".into()
}

impl Default for Preferences {
    fn default() -> Self {
        Self {
            preferred_height: default_height(),
            preferred_codec: default_codec(),
            sponsorblock_enabled: true,
            subtitles_enabled: true,
            preferred_sub_lang: default_sub_lang(),
            backend_mode: BackendMode::Auto,
            custom_instance: default_instance(),
            region: default_region(),
        }
    }
}

impl Preferences {
    /// Returns `true` only when the user explicitly configured a non-default
    /// Piped / Invidious instance URL (preventing automatic fallback to dead
    /// public `pipedapi.kavin.rocks` behind Cloudflare Bot Fight Mode).
    pub fn has_custom_fallback_instance(&self) -> bool {
        let trimmed = self.custom_instance.trim().trim_end_matches('/');
        let default_base = DEFAULT_FALLBACK_INSTANCE.trim_end_matches('/');
        !trimmed.is_empty() && !trimmed.eq_ignore_ascii_case(default_base)
    }
}

pub fn height_label(height: u32) -> &'static str {
    match height {
        2160.. => "4K (2160P)",
        1440..=2159 => "2K (1440P)",
        1080..=1439 => "1080P FHD",
        720..=1079 => "720P HD",
        1..=719 => "480P SD",
        0 => "纯音频模式",
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredSession {
    #[serde(default)]
    pub sapisid: String,
    #[serde(default)]
    pub secure_1psid: String,
    #[serde(default)]
    pub secure_3psid: String,
    #[serde(default)]
    pub secure_1psidts: String,
    #[serde(default)]
    pub secure_3psidts: String,
    #[serde(default)]
    pub sid: String,
    #[serde(default)]
    pub hsid: String,
    #[serde(default)]
    pub ssid: String,
    #[serde(default)]
    pub apisid: String,
    #[serde(default)]
    pub login_info: String,
    #[serde(default)]
    pub access_token: String,
    #[serde(default)]
    pub account_name: Option<String>,
}

impl StoredSession {
    pub fn is_authenticated(&self) -> bool {
        !self.sapisid.trim().is_empty() || !self.access_token.trim().is_empty()
    }

    pub fn sanitize_header_val(val: &str) -> String {
        val.chars()
            .filter(|c| !c.is_control() && *c != ';' && *c != '\r' && *c != '\n')
            .collect()
    }

    pub fn cookie_header(&self) -> Option<String> {
        let mut parts = vec!["CONSENT=YES+cb".to_owned(), "PREF=hl=zh-CN".to_owned()];
        let mut has_auth = false;
        for (name, val) in [
            ("SAPISID", &self.sapisid),
            ("__Secure-3PAPISID", &self.sapisid),
            ("__Secure-1PAPISID", &self.sapisid),
            ("__Secure-1PSID", &self.secure_1psid),
            ("__Secure-3PSID", &self.secure_3psid),
            ("__Secure-1PSIDTS", &self.secure_1psidts),
            ("__Secure-3PSIDTS", &self.secure_3psidts),
            ("SID", &self.sid),
            ("HSID", &self.hsid),
            ("SSID", &self.ssid),
            ("APISID", &self.apisid),
            ("LOGIN_INFO", &self.login_info),
        ] {
            let clean = Self::sanitize_header_val(val.trim());
            if !clean.is_empty() {
                has_auth = true;
                parts.push(format!("{name}={clean}"));
            }
        }
        has_auth.then(|| parts.join("; "))
    }

    /// Computes YouTube's `SAPISIDHASH <unix_secs>_<sha1>` authorization token.
    pub fn authorization_header(&self, origin: &str, now_secs: u64) -> Option<String> {
        if !self.access_token.trim().is_empty() {
            return Some(format!(
                "Bearer {}",
                Self::sanitize_header_val(self.access_token.trim())
            ));
        }
        let sapisid = Self::sanitize_header_val(self.sapisid.trim());
        if sapisid.is_empty() || now_secs == 0 {
            return None;
        }
        let input = format!("{now_secs} {sapisid} {origin}");
        let digest = sha1_hex(input.as_bytes());
        Some(format!(
            "SAPISIDHASH {now_secs}_{digest} SAPISID1PHASH {now_secs}_{digest} SAPISID3PHASH {now_secs}_{digest}"
        ))
    }

    /// Parses a browser `Cookie:` header, Netscape `cookies.txt` export, or OAuth `Bearer` token.
    pub fn parse_credential_input(raw: &str, label: Option<&str>) -> Result<Self, &'static str> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err("请输入 YouTube Cookie（含 SAPISID）或 OAuth Bearer 令牌");
        }
        if trimmed.len() > 16 * 1024 {
            return Err("输入的凭据长度超出安全上限");
        }

        let account_name = label
            .map(|s| sanitize_text(s, 64))
            .filter(|s| !s.is_empty());

        if let Some(bearer) = trimmed
            .strip_prefix("Bearer ")
            .or_else(|| trimmed.strip_prefix("bearer "))
        {
            let token = Self::sanitize_header_val(bearer.trim());
            if token.len() < 8 || token.len() > 1536 {
                return Err("OAuth Bearer 令牌格式无效");
            }
            return Ok(Self {
                access_token: token,
                account_name,
                ..Self::default()
            });
        }

        if trimmed.starts_with("ya29.") && !trimmed.contains(';') && !trimmed.contains('\t') {
            let token = Self::sanitize_header_val(trimmed);
            if token.len() > 1536 {
                return Err("OAuth 访问令牌过长");
            }
            return Ok(Self {
                access_token: token,
                account_name,
                ..Self::default()
            });
        }

        let mut out = Self {
            account_name,
            ..Self::default()
        };

        // Support Netscape `cookies.txt` tab-separated lines.
        for line in trimmed.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let cols: Vec<&str> = line.split('\t').collect();
            if cols.len() >= 7 {
                let domain = cols[0].to_ascii_lowercase();
                if domain.contains("youtube.com") || domain.contains("google.com") {
                    out.assign_cookie_pair(cols[5].trim(), cols[6].trim());
                }
                continue;
            }
            let body = line
                .strip_prefix("Cookie:")
                .or_else(|| line.strip_prefix("cookie:"))
                .unwrap_or(line);
            for pair in body.split(';') {
                if let Some((k, v)) = pair.trim().split_once('=') {
                    out.assign_cookie_pair(k.trim(), v.trim());
                }
            }
        }

        if out.sapisid.is_empty() {
            return Err(
                "未找到 SAPISID（或 __Secure-3PAPISID）。请从已登录的 youtube.com 复制完整 Cookie 或导出 cookies.txt",
            );
        }
        // Keep serialized StoredSession well within Iris Vault's 2 KiB secret limit.
        if serde_json::to_string(&out).map_or(true, |s| s.len() > 1900) {
            out.login_info.clear();
            out.sid.clear();
            out.hsid.clear();
            out.ssid.clear();
            out.apisid.clear();
        }
        if serde_json::to_string(&out).map_or(true, |s| s.len() > 1950) {
            return Err("Cookie 字段总长超过系统安全凭据库 2 KiB 限制，请仅保留核心认证字段");
        }
        Ok(out)
    }

    fn assign_cookie_pair(&mut self, key: &str, val: &str) {
        let clean = Self::sanitize_header_val(val);
        if clean.is_empty() || clean.len() > 512 {
            return;
        }
        match key {
            "SAPISID" | "__Secure-3PAPISID" | "__Secure-1PAPISID" if self.sapisid.is_empty() => {
                self.sapisid = clean;
            }
            "__Secure-1PSID" => self.secure_1psid = clean,
            "__Secure-3PSID" => self.secure_3psid = clean,
            "__Secure-1PSIDTS" => self.secure_1psidts = clean,
            "__Secure-3PSIDTS" => self.secure_3psidts = clean,
            "SID" => self.sid = clean,
            "HSID" => self.hsid = clean,
            "SSID" => self.ssid = clean,
            "APISID" => self.apisid = clean,
            "LOGIN_INFO" => self.login_info = clean,
            _ => {}
        }
    }
}

/// Validates and normalizes a custom Piped / Invidious base URL (stripping trailing `/`),
/// returning `(normalized_base_url, origin_string, needs_private_origin_grant)`.
pub fn parse_instance_base_url(raw: &str) -> Result<(String, String, bool), &'static str> {
    let trimmed = raw.trim().trim_end_matches('/');
    if trimmed.is_empty() || trimmed.len() > 512 {
        return Err("实例地址不能为空且长度不能超过 512 字节");
    }
    let url = Url::parse(trimmed)
        .map_err(|_| "实例地址格式无效（示例：https://pipedapi.kavin.rocks）")?;
    if !matches!(url.scheme(), "http" | "https")
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err("实例地址仅支持不含账号密码与查询串的 http:// 或 https:// 基地址");
    }
    let host = url.host_str().ok_or("实例地址缺少主机名")?;
    let port = url.port_or_known_default().ok_or("实例地址端口无效")?;
    let is_private_or_custom = is_non_public_host(host)
        || url.scheme() == "http"
        || !matches!(port, 80 | 443 | 8080 | 8443);
    let formatted_host = if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]")
    } else {
        host.to_ascii_lowercase()
    };
    let origin = format!("{}://{}:{}", url.scheme(), formatted_host, port);
    let path = url.path().trim_end_matches('/');
    let base = format!(
        "{}://{}{}{}",
        url.scheme(),
        formatted_host,
        if (url.scheme() == "https" && port == 443) || (url.scheme() == "http" && port == 80) {
            String::new()
        } else {
            format!(":{port}")
        },
        path
    );
    Ok((base, origin, is_private_or_custom))
}

fn is_non_public_host(host: &str) -> bool {
    let clean = host.trim_matches(['[', ']']).to_ascii_lowercase();
    if clean == "localhost" || clean.ends_with(".local") || clean.ends_with(".lan") {
        return true;
    }
    if let Ok(ip) = clean.parse::<IpAddr>() {
        return match ip {
            IpAddr::V4(v4) => {
                v4.is_private() || v4.is_loopback() || v4.is_link_local() || v4.is_unspecified()
            }
            IpAddr::V6(v6) => {
                v6.is_loopback()
                    || v6.is_unspecified()
                    || (v6.segments()[0] & 0xfe00) == 0xfc00
                    || (v6.segments()[0] & 0xffc0) == 0xfe80
            }
        };
    }
    false
}

#[cfg(test)]
mod tests {
    use super::StoredSession;

    #[test]
    fn psidts_cookies_round_trip_into_cookie_header() {
        let session = StoredSession::parse_credential_input(
            "SAPISID=sapisid_val; __Secure-3PSID=psid_val; __Secure-1PSIDTS=psidts1_val; __Secure-3PSIDTS=psidts3_val",
            None,
        )
        .expect("valid cookie header");
        assert_eq!(session.secure_1psidts, "psidts1_val");
        assert_eq!(session.secure_3psidts, "psidts3_val");

        let header = session.cookie_header().expect("authenticated session");
        assert!(header.contains("__Secure-1PSIDTS=psidts1_val"));
        assert!(header.contains("__Secure-3PSIDTS=psidts3_val"));
    }
}
