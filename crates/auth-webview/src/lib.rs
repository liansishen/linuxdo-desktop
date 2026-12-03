//! WebView2 独立弹窗认证与 Cloudflare 过盾模块。
//!
//! 弹窗在按需触发时创建独立 Win32 STA 线程与原生 WebView2 窗口，完成登录或过盾后
//! 提取全量 Cookie（含 `HttpOnly`）与浏览器一致的 User-Agent，随后立即关闭销毁
//! WebView2 进程以维持平时零浏览器内存与 GPU 占用。

pub mod browser_oauth;
#[cfg(target_os = "windows")]
mod windows_webview;

pub use browser_oauth::{BrowserOAuthPayload, BrowserOAuthSession};

use std::{
    path::Path,
    sync::{
        Arc,
        atomic::AtomicBool,
    },
};

use anyhow::Result;
use linuxdo_core::credentials::{StoredCookie, is_essential_cookie_name};
use serde::{Deserialize, Serialize};

/// 后台静默过盾超时错误前缀，供上层准确识别并转为手动验证提示。
pub const CF_SILENT_TIMEOUT_PREFIX: &str = "CF_SILENT_TIMEOUT:";
/// 后台静默过盾被外部取消错误前缀。
pub const CF_SILENT_CANCELLED_PREFIX: &str = "CF_SILENT_CANCELLED:";

/// 弹窗认证/浏览模式。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum AuthMode {
    /// 打开登录页完成账号登录并采集会话。
    Login,
    /// 打开目标地址完成 Cloudflare 人机或 JS 挑战并采集 `cf_clearance`（可见窗口）。
    CfChallenge { target_url: String },
    /// 后台隐藏离屏 WebView2 静默尝试过盾（仅非交互验证，超时自动销毁）。
    CfChallengeSilent {
        target_url: String,
        timeout_secs: u64,
    },
    /// 内置 WebView2 轻量网页浏览窗口（不自动关闭，用户关窗后返回）。
    WebBrowser { url: String, title: String },
    /// 离线/自包含 HTML 内容预览窗口（供 Mermaid / KaTeX / 音视频播放按需使用，关窗即释放）。
    HtmlViewer { html: String, title: String },
}

impl AuthMode {
    /// 是否属于过 CF 盾挑战模式（包含手动可见和后台静默）。
    pub fn is_cf_challenge(&self) -> bool {
        matches!(
            self,
            Self::CfChallenge { .. } | Self::CfChallengeSilent { .. }
        )
    }

    /// 是否为隐藏静默运行模式（不显示窗口、不抢占焦点）。
    pub fn is_silent_hidden(&self) -> bool {
        matches!(self, Self::CfChallengeSilent { .. })
    }
}

/// 判断错误是否源于静默过盾超时未通过。
pub fn is_cf_silent_timeout_err(err: &anyhow::Error) -> bool {
    err.to_string().contains(CF_SILENT_TIMEOUT_PREFIX)
}

/// 判断错误是否源于静默过盾被主动取消。
pub fn is_cf_silent_cancelled_err(err: &anyhow::Error) -> bool {
    err.to_string().contains(CF_SILENT_CANCELLED_PREFIX)
}

/// 认证窗口返回的结果快照。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuthResult {
    pub site_origin: String,
    pub user_agent: String,
    pub cookies: Vec<StoredCookie>,
    pub completed_automatically: bool,
    /// 本次过盾是否实际采集到与初始快照不同的全新 `cf_clearance`。
    #[serde(default)]
    pub cf_clearance_refreshed: bool,
    /// 与 WebView2 环境匹配的 `Accept-Language` 请求头（如 `ja-JP,ja;q=0.9,en;q=0.8`）。
    #[serde(default)]
    pub accept_language: Option<String>,
}

/// 返回站点默认的 Cloudflare 安全校验网页入口（`/challenge`）。
pub fn default_cf_challenge_url(site_origin: &str) -> String {
    format!("{}/challenge", site_origin.trim_end_matches('/'))
}

/// 提取 `http`/`https` URL 的归一化 Origin（`scheme://host[:port]`）。
pub fn extract_url_origin(raw_url: &str) -> Option<String> {
    let parsed = url::Url::parse(raw_url.trim()).ok()?;
    let scheme = parsed.scheme().to_ascii_lowercase();
    if !matches!(scheme.as_str(), "http" | "https") {
        return None;
    }
    let host = parsed.host_str()?.trim().to_ascii_lowercase();
    if host.is_empty() {
        return None;
    }
    match parsed.port() {
        Some(port) => Some(format!("{scheme}://{host}:{port}")),
        None => Some(format!("{scheme}://{host}")),
    }
}

/// 判定候选 URL 是否与 `site_origin` 同源或属于其严格同根域子域（如 `connect.linux.do` 属于 `linux.do`）。
pub fn is_same_origin_or_subdomain(site_origin: &str, candidate_url: &str) -> bool {
    let Ok(base) = url::Url::parse(site_origin.trim()) else {
        return false;
    };
    let Ok(cand) = url::Url::parse(candidate_url.trim()) else {
        return false;
    };
    let base_scheme = base.scheme().to_ascii_lowercase();
    if !matches!(base_scheme.as_str(), "http" | "https")
        || !cand.scheme().eq_ignore_ascii_case(&base_scheme)
    {
        return false;
    }
    let Some(base_host) = base.host_str().map(str::to_ascii_lowercase) else {
        return false;
    };
    let Some(cand_host) = cand.host_str().map(str::to_ascii_lowercase) else {
        return false;
    };
    if base_host.is_empty() || cand_host.is_empty() || cand_host.starts_with('.') {
        return false;
    }
    if cand.port_or_known_default() != base.port_or_known_default() {
        return false;
    }
    cand_host == base_host || cand_host.ends_with(&format!(".{base_host}"))
}

/// 判断目标 URL 路径是否指向 `.json` 接口端点。
fn is_json_endpoint_url(url: &str) -> bool {
    let path = extract_url_path(url);
    path.trim_end_matches('/')
        .to_ascii_lowercase()
        .ends_with(".json")
}

/// 根据认证模式推导弹窗初始导航目标 URL。
///
/// 在过盾模式下，若调用方误传入 `.json` API 地址、空串或非同源地址，将自动归一化为
/// 站点 `/challenge` 网页入口，避免 WebView2 打开纯 JSON 接口文本。
pub fn target_url_for_mode(site_origin: &str, mode: &AuthMode) -> String {
    let origin = site_origin.trim_end_matches('/');
    match mode {
        AuthMode::Login => format!("{origin}/login"),
        AuthMode::CfChallenge { target_url } | AuthMode::CfChallengeSilent { target_url, .. } => {
            normalize_cf_challenge_url(origin, target_url)
        }
        AuthMode::WebBrowser { url, .. } => {
            let trimmed = url.trim();
            if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
                trimmed.to_string()
            } else if trimmed.starts_with('/') && !trimmed.starts_with("//") {
                format!("{origin}{trimmed}")
            } else {
                origin.to_string()
            }
        }
        AuthMode::HtmlViewer { .. } => "about:blank".to_string(),
    }
}

fn normalize_cf_challenge_url(origin: &str, target_url: &str) -> String {
    let trimmed = target_url.trim();
    if trimmed.is_empty() || is_json_endpoint_url(trimmed) {
        return default_cf_challenge_url(origin);
    }
    if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        if is_same_origin_or_subdomain(origin, trimmed) {
            trimmed.to_string()
        } else {
            default_cf_challenge_url(origin)
        }
    } else if trimmed.starts_with('/') && !trimmed.starts_with("//") {
        format!("{origin}{trimmed}")
    } else {
        default_cf_challenge_url(origin)
    }
}

/// 查找 Cookie 列表中指定名称的最新值（不区分大小写）。
pub fn find_cookie_value<'a>(cookies: &'a [StoredCookie], name: &str) -> Option<&'a str> {
    cookies
        .iter()
        .rev()
        .find(|c| c.name.eq_ignore_ascii_case(name) && !c.value.is_empty())
        .map(|c| c.value.as_str())
}

/// 判定是否为 Cloudflare 挑战、人机拦截或 429 限流错误占位页标题。
pub fn is_challenge_page_title(title: &str) -> bool {
    let lower = title.trim().to_ascii_lowercase();
    lower.contains("just a moment")
        || lower.contains("attention required")
        || lower.contains("checking your browser")
        || lower.contains("verify you are human")
        || lower.contains("security check")
        || lower.contains("access denied")
        || lower.contains("error 1015")
        || lower.contains("too many requests")
        || lower.contains("429")
        || title.contains("请稍候")
}

/// 提取 URL 路径部分（以 `/` 开头，不含 query/fragment）。
fn extract_url_path(url: &str) -> String {
    let without_scheme = url
        .split_once("://")
        .map(|(_, rest)| rest)
        .unwrap_or(url);
    let path_and_query = match without_scheme.find('/') {
        Some(idx) => &without_scheme[idx..],
        None => "/",
    };
    path_and_query
        .split(['?', '#'])
        .next()
        .unwrap_or("/")
        .to_string()
}

/// 判定登录模式是否已自动完成。
pub fn should_finish_login(
    initial_t: Option<&str>,
    current_cookies: &[StoredCookie],
    current_url: &str,
    current_title: &str,
    site_origin: &str,
    navigations_completed: u32,
) -> bool {
    let Some(curr_t) = find_cookie_value(current_cookies, "_t") else {
        return false;
    };
    if is_challenge_page_title(current_title) {
        return false;
    }
    if initial_t != Some(curr_t) {
        return true;
    }
    if navigations_completed == 0 {
        return false;
    }
    let origin = site_origin.trim_end_matches('/');
    if !current_url.starts_with(origin) {
        return false;
    }
    let path = extract_url_path(current_url).to_ascii_lowercase();
    !path.starts_with("/login") && !path.starts_with("/session") && !path.starts_with("/challenge")
}

/// 判定过盾模式是否已自动完成。
///
/// 必须确认为非挑战/非报错页、处于站点同源页面、且采集到了不同于初始值的全新 `cf_clearance`，
/// 防止未实际签发新通行证时凭借旧 Cookie 或 404/限流页 1 秒误判过盾成功。
pub fn should_finish_cf_challenge(
    initial_cf: Option<&str>,
    current_cookies: &[StoredCookie],
    current_url: &str,
    current_title: &str,
    site_origin: &str,
    navigations_completed: u32,
) -> bool {
    if is_challenge_page_title(current_title) {
        return false;
    }
    let Some(curr_cf) = find_cookie_value(current_cookies, "cf_clearance") else {
        return false;
    };
    let origin = site_origin.trim_end_matches('/');
    let same_scope = is_same_origin_or_subdomain(origin, current_url);
    if navigations_completed == 0 && !same_scope {
        return false;
    }
    initial_cf != Some(curr_cf) && same_scope
}

/// 判定用户手动关闭窗口时抓取到的 Cookie 是否足以构成有效会话。
pub fn has_usable_manual_cookies(cookies: &[StoredCookie]) -> bool {
    cookies
        .iter()
        .any(|c| !c.value.is_empty() && (is_essential_cookie_name(&c.name) || c.name == "_t"))
        || !cookies.is_empty()
}

/// 解析用户手动粘贴的 Cookie 请求头字符串（如 `_t=abc; cf_clearance=def`）作为兜底导入方案。
pub fn parse_manual_cookie_header(raw: &str, domain: &str) -> Vec<StoredCookie> {
    let cleaned_domain = domain.trim().trim_start_matches('.');
    let normalized_domain = if cleaned_domain.is_empty() {
        "linux.do".to_string()
    } else {
        format!(".{cleaned_domain}")
    };

    let header_body = raw
        .trim()
        .strip_prefix("Cookie:")
        .or_else(|| raw.trim().strip_prefix("cookie:"))
        .unwrap_or(raw.trim());

    let mut result = Vec::new();
    for pair in header_body.split(';') {
        let trimmed = pair.trim();
        let Some((name, value)) = trimmed.split_once('=') else {
            continue;
        };
        let name = name.trim();
        let value = value.trim();
        if name.is_empty() || value.is_empty() {
            continue;
        }
        result.push(StoredCookie {
            name: name.to_string(),
            value: value.to_string(),
            domain: normalized_domain.clone(),
            path: "/".to_string(),
            secure: true,
            http_only: true,
            expires_at_unix: None,
        });
    }
    result
}

/// 将用户配置的代理 URL 规范化为 WebView2/Chromium `--proxy-server` 参数。
///
/// Chromium 命令行代理参数识别 `http://`、`https://`、`socks4://`、`socks5://`（将 `socks5h`
/// 归一为 `socks5`，`socks4a` 归一为 `socks4`；WebView2 对 `socks5://` 默认由代理解析域名）。
/// 会自动剥离 URL 中的认证信息，避免在进程命令行中明文暴露口令。
pub fn normalize_webview_proxy_arg(proxy_url: &str) -> Option<String> {
    let trimmed = proxy_url.trim();
    if trimmed.is_empty() || trimmed.chars().any(|c| c.is_whitespace() || c == '"' || c == '\'') {
        return None;
    }
    let parsed = url::Url::parse(trimmed).ok()?;
    let scheme = match parsed.scheme().to_ascii_lowercase().as_str() {
        "http" => "http",
        "https" => "https",
        "socks5" | "socks5h" => "socks5",
        "socks4" | "socks4a" => "socks4",
        _ => return None,
    };
    let host = parsed.host_str()?.trim();
    if host.is_empty() || host.chars().any(|c| c.is_whitespace() || c == '"' || c == ';') {
        return None;
    }
    let port = parsed.port_or_known_default().or(match scheme {
        "socks5" | "socks4" => Some(1080),
        _ => None,
    })?;
    Some(format!("--proxy-server={scheme}://{host}:{port}"))
}

/// 打开独立原生 WebView2 弹窗完成登录或过盾。
///
/// 本函数会在当前线程运行 Win32 消息循环直到认证成功或用户关闭窗口，
/// 调用方应通过 `std::thread::spawn` 在独立线程中执行，避免阻塞 GPUI 主渲染线程。
pub fn run_webview_auth(
    site_origin: &str,
    mode: AuthMode,
    user_data_dir: &Path,
) -> Result<AuthResult> {
    run_webview_auth_cancellable_with_proxy(
        site_origin,
        mode,
        user_data_dir,
        None,
        Arc::new(AtomicBool::new(false)),
    )
}

/// 支持外部通过原子标志随时取消的 WebView2 会话执行入口（主要用于后台静默过盾）。
pub fn run_webview_auth_cancellable(
    site_origin: &str,
    mode: AuthMode,
    user_data_dir: &Path,
    cancel: Arc<AtomicBool>,
) -> Result<AuthResult> {
    run_webview_auth_cancellable_with_proxy(site_origin, mode, user_data_dir, None, cancel)
}

/// 支持透传自定义代理地址与外部取消信号的 WebView2 会话执行入口。
pub fn run_webview_auth_cancellable_with_proxy(
    site_origin: &str,
    mode: AuthMode,
    user_data_dir: &Path,
    proxy_url: Option<&str>,
    cancel: Arc<AtomicBool>,
) -> Result<AuthResult> {
    run_webview_auth_with_cookies(site_origin, mode, user_data_dir, proxy_url, &[], cancel)
}

/// 支持预注入主站/生态 Cookie、自定义代理与取消信号的 WebView2 会话执行入口。
pub fn run_webview_auth_with_cookies(
    site_origin: &str,
    mode: AuthMode,
    user_data_dir: &Path,
    proxy_url: Option<&str>,
    initial_cookies: &[StoredCookie],
    cancel: Arc<AtomicBool>,
) -> Result<AuthResult> {
    #[cfg(target_os = "windows")]
    {
        windows_webview::run_webview_auth_win32(
            site_origin,
            mode,
            user_data_dir,
            proxy_url,
            initial_cookies,
            cancel,
        )
    }

    #[cfg(not(target_os = "windows"))]
    {
        let _ = (
            site_origin,
            mode,
            user_data_dir,
            proxy_url,
            initial_cookies,
            cancel,
        );
        anyhow::bail!("WebView2 认证弹窗仅支持 Windows 平台")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cookie(name: &str, value: &str) -> StoredCookie {
        StoredCookie {
            name: name.to_string(),
            value: value.to_string(),
            domain: ".linux.do".to_string(),
            path: "/".to_string(),
            secure: true,
            http_only: true,
            expires_at_unix: None,
        }
    }

    #[test]
    fn parses_manual_cookie_header_properly() {
        let parsed = parse_manual_cookie_header(
            "Cookie: _t=token123; cf_clearance=cf_val=with_eq; empty=; bad",
            "linux.do",
        );
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].name, "_t");
        assert_eq!(parsed[0].value, "token123");
        assert_eq!(parsed[0].domain, ".linux.do");
        assert_eq!(parsed[1].name, "cf_clearance");
        assert_eq!(parsed[1].value, "cf_val=with_eq");
    }

    #[test]
    fn detects_login_and_cf_completion_states() {
        let with_t = vec![cookie("_t", "new_tok")];
        assert!(should_finish_login(
            None,
            &with_t,
            "https://linux.do/login",
            "登录 - LINUX DO",
            "https://linux.do",
            0,
        ));
        assert!(!should_finish_login(
            Some("old_tok"),
            &[cookie("_t", "old_tok")],
            "https://linux.do/login",
            "登录 - LINUX DO",
            "https://linux.do",
            1,
        ));
        assert!(should_finish_login(
            Some("old_tok"),
            &[cookie("_t", "old_tok")],
            "https://linux.do/latest",
            "LINUX DO",
            "https://linux.do",
            1,
        ));

        let with_cf = vec![cookie("cf_clearance", "cf_123")];
        assert!(!should_finish_cf_challenge(
            None,
            &with_cf,
            "https://linux.do/",
            "Just a moment...",
            "https://linux.do",
            1,
        ));
        assert!(!should_finish_cf_challenge(
            None,
            &with_cf,
            "https://linux.do/challenge",
            "Too Many Requests",
            "https://linux.do",
            1,
        ));
        assert!(!should_finish_cf_challenge(
            None,
            &with_cf,
            "https://linux.do/challenge",
            "Error 1015 - Rate limited",
            "https://linux.do",
            1,
        ));
        // 未刷新出新 cf_clearance 时（即便完成导航且不是挑战标题）绝不误判为成功
        assert!(!should_finish_cf_challenge(
            Some("old_cf"),
            &[cookie("cf_clearance", "old_cf")],
            "https://linux.do/challenge",
            "Page not found",
            "https://linux.do",
            1,
        ));
        assert!(should_finish_cf_challenge(
            Some("old_cf"),
            &[cookie("cf_clearance", "new_cf")],
            "https://linux.do/",
            "LINUX DO - 新的理想型社区",
            "https://linux.do",
            1,
        ));
    }

    #[test]
    fn builds_mode_target_urls() {
        assert_eq!(
            target_url_for_mode("https://linux.do/", &AuthMode::Login),
            "https://linux.do/login"
        );
        assert_eq!(
            target_url_for_mode(
                "https://linux.do",
                &AuthMode::CfChallenge {
                    target_url: "/latest.json".to_string()
                }
            ),
            "https://linux.do/challenge"
        );
        assert_eq!(
            target_url_for_mode(
                "https://linux.do",
                &AuthMode::CfChallenge {
                    target_url: "https://linux.do/t/3282217.json?track_visit=true".to_string()
                }
            ),
            "https://linux.do/challenge"
        );
        assert_eq!(
            target_url_for_mode(
                "https://linux.do",
                &AuthMode::CfChallenge {
                    target_url: String::new()
                }
            ),
            "https://linux.do/challenge"
        );
        assert_eq!(
            target_url_for_mode(
                "https://linux.do",
                &AuthMode::CfChallenge {
                    target_url: "/challenge".to_string()
                }
            ),
            "https://linux.do/challenge"
        );
        assert_eq!(
            target_url_for_mode(
                "https://linux.do",
                &AuthMode::CfChallenge {
                    target_url: "https://linux.do/".to_string()
                }
            ),
            "https://linux.do/"
        );
        assert_eq!(
            target_url_for_mode(
                "https://linux.do",
                &AuthMode::CfChallengeSilent {
                    target_url: "/latest.json".to_string(),
                    timeout_secs: 12,
                }
            ),
            "https://linux.do/challenge"
        );
        assert_eq!(
            target_url_for_mode(
                "https://linux.do",
                &AuthMode::WebBrowser {
                    url: "https://github.com/rust-lang/rust".to_string(),
                    title: "Rust".to_string(),
                }
            ),
            "https://github.com/rust-lang/rust"
        );
        assert_eq!(
            target_url_for_mode(
                "https://linux.do",
                &AuthMode::HtmlViewer {
                    html: "<h1>Hi</h1>".to_string(),
                    title: "Preview".to_string(),
                }
            ),
            "about:blank"
        );
        assert!(is_cf_silent_timeout_err(&anyhow::anyhow!(
            "{CF_SILENT_TIMEOUT_PREFIX} 12s"
        )));
        assert!(is_cf_silent_cancelled_err(&anyhow::anyhow!(
            "{CF_SILENT_CANCELLED_PREFIX} user"
        )));
    }

    #[test]
    fn allows_subdomain_cf_challenge_and_rejects_spoofed_domains() {
        assert_eq!(
            extract_url_origin("https://Connect.Linux.Do/oauth2/authorize?a=1").as_deref(),
            Some("https://connect.linux.do")
        );
        assert!(is_same_origin_or_subdomain(
            "https://linux.do",
            "https://connect.linux.do/"
        ));
        assert!(!is_same_origin_or_subdomain(
            "https://linux.do",
            "https://evil-linux.do/"
        ));
        assert!(!is_same_origin_or_subdomain(
            "https://linux.do",
            "https://idcflare.com/"
        ));

        assert_eq!(
            target_url_for_mode(
                "https://linux.do",
                &AuthMode::CfChallenge {
                    target_url: "https://connect.linux.do/".to_string(),
                }
            ),
            "https://connect.linux.do/"
        );
        assert_eq!(
            target_url_for_mode(
                "https://linux.do",
                &AuthMode::CfChallenge {
                    target_url: "https://connect.linux.do/api.json".to_string(),
                }
            ),
            "https://linux.do/challenge"
        );
        assert_eq!(
            target_url_for_mode(
                "https://linux.do",
                &AuthMode::CfChallenge {
                    target_url: "https://evil-linux.do/".to_string(),
                }
            ),
            "https://linux.do/challenge"
        );
        assert_eq!(
            target_url_for_mode(
                "https://linux.do",
                &AuthMode::CfChallenge {
                    target_url: "https://example.com/".to_string(),
                }
            ),
            "https://linux.do/challenge"
        );

        let sub_cf = vec![StoredCookie {
            name: "cf_clearance".to_string(),
            value: "sub_new_cf".to_string(),
            domain: ".connect.linux.do".to_string(),
            path: "/".to_string(),
            secure: true,
            http_only: true,
            expires_at_unix: None,
        }];
        assert!(should_finish_cf_challenge(
            Some("old_cf"),
            &sub_cf,
            "https://connect.linux.do/",
            "LINUX DO Connect",
            "https://linux.do",
            1,
        ));
        assert!(!should_finish_cf_challenge(
            Some("sub_new_cf"),
            &sub_cf,
            "https://connect.linux.do/",
            "LINUX DO Connect",
            "https://linux.do",
            1,
        ));
        assert!(!should_finish_cf_challenge(
            Some("old_cf"),
            &sub_cf,
            "https://evil-linux.do/",
            "Other",
            "https://linux.do",
            1,
        ));
    }

    #[test]
    fn normalizes_proxy_args_for_webview2() {
        assert_eq!(
            normalize_webview_proxy_arg("socks5h://127.0.0.1:1080").as_deref(),
            Some("--proxy-server=socks5://127.0.0.1:1080")
        );
        assert_eq!(
            normalize_webview_proxy_arg("  socks5://127.0.0.1 ").as_deref(),
            Some("--proxy-server=socks5://127.0.0.1:1080")
        );
        assert_eq!(
            normalize_webview_proxy_arg("http://user:secret@127.0.0.1:7890/").as_deref(),
            Some("--proxy-server=http://127.0.0.1:7890")
        );
        assert_eq!(
            normalize_webview_proxy_arg("socks5h://[::1]:1080").as_deref(),
            Some("--proxy-server=socks5://[::1]:1080")
        );
        assert_eq!(normalize_webview_proxy_arg(""), None);
        assert_eq!(normalize_webview_proxy_arg("ftp://127.0.0.1:21"), None);
        assert_eq!(
            normalize_webview_proxy_arg("http://127.0.0.1:7890 --bad"),
            None
        );
    }
}
