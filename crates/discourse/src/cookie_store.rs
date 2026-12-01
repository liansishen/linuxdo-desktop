//! 线程安全的 `reqwest::cookie::CookieStore` 实现，支持与持久化会话双向同步。

use std::sync::RwLock;

use linuxdo_core::credentials::{StoredCookie, filter_essential_cookies};
use reqwest::{cookie::CookieStore, header::HeaderValue};
use url::Url;

/// 共享 Cookie 存储器：承载登录态（`_t`）、过盾凭据（`cf_clearance`）与服务端轮换 Cookie。
#[derive(Debug, Default)]
pub struct SharedCookieStore {
    cookies: RwLock<Vec<StoredCookie>>,
}

impl SharedCookieStore {
    pub fn new() -> Self {
        Self::default()
    }

    /// 整体替换内存中的 Cookie 集合（通常在恢复本地凭据或 WebView2 完成后调用）。
    pub fn replace_all(&self, new_cookies: Vec<StoredCookie>) {
        if let Ok(mut guard) = self.cookies.write() {
            *guard = new_cookies;
        }
    }

    /// 批量合并导入 Cookie，同名同域覆盖更新。
    pub fn upsert_many(&self, incoming: &[StoredCookie]) {
        if let Ok(mut guard) = self.cookies.write() {
            for cookie in incoming {
                upsert_cookie_inner(&mut guard, cookie.clone());
            }
        }
    }

    /// 清空全部内存 Cookie。
    pub fn clear(&self) {
        if let Ok(mut guard) = self.cookies.write() {
            guard.clear();
        }
    }

    /// 导出全部当前内存 Cookie 快照。
    pub fn export_all(&self) -> Vec<StoredCookie> {
        self.cookies
            .read()
            .map(|g| g.clone())
            .unwrap_or_default()
    }

    /// 导出核心认证与过盾 Cookie（供写入 Windows 凭据管理器）。
    pub fn export_essential(&self) -> Vec<StoredCookie> {
        let all = self.export_all();
        filter_essential_cookies(&all)
    }

    /// 当前是否持有登录令牌 `_t`。
    pub fn has_auth_token(&self) -> bool {
        self.cookies
            .read()
            .map(|g| g.iter().any(|c| c.name == "_t" && !c.value.is_empty()))
            .unwrap_or(false)
    }

    /// 当前是否持有 Cloudflare 通行 Cookie `cf_clearance`。
    pub fn has_cf_clearance(&self) -> bool {
        self.cookies
            .read()
            .map(|g| {
                g.iter()
                    .any(|c| c.name == "cf_clearance" && !c.value.is_empty())
            })
            .unwrap_or(false)
    }
}

impl CookieStore for SharedCookieStore {
    fn set_cookies(&self, cookie_headers: &mut dyn Iterator<Item = &HeaderValue>, url: &Url) {
        let Some(host) = url.host_str() else {
            return;
        };
        let Ok(mut guard) = self.cookies.write() else {
            return;
        };

        for header_val in cookie_headers {
            let Ok(raw) = header_val.to_str() else {
                continue;
            };
            match parse_set_cookie_line(raw, host) {
                ParsedSetCookie::Set(cookie) => upsert_cookie_inner(&mut guard, cookie),
                ParsedSetCookie::Remove { name, domain } => {
                    guard.retain(|c| {
                        !(c.name == name && domains_overlap(&c.domain, &domain))
                    });
                }
                ParsedSetCookie::Ignore => {}
            }
        }
    }

    fn cookies(&self, url: &Url) -> Option<HeaderValue> {
        let host = url.host_str()?;
        let req_path = url.path();
        let is_https = url.scheme().eq_ignore_ascii_case("https");

        let guard = self.cookies.read().ok()?;
        let pairs: Vec<String> = guard
            .iter()
            .filter(|c| {
                !c.value.is_empty()
                    && (!c.secure || is_https)
                    && domain_matches(host, &c.domain)
                    && path_matches(req_path, &c.path)
            })
            .map(|c| format!("{}={}", c.name, c.value))
            .collect();

        if pairs.is_empty() {
            return None;
        }
        HeaderValue::from_str(&pairs.join("; ")).ok()
    }
}

enum ParsedSetCookie {
    Set(StoredCookie),
    Remove { name: String, domain: String },
    Ignore,
}

fn parse_set_cookie_line(raw: &str, request_host: &str) -> ParsedSetCookie {
    let mut parts = raw.split(';');
    let Some(first) = parts.next() else {
        return ParsedSetCookie::Ignore;
    };
    let Some((name_raw, value_raw)) = first.split_once('=') else {
        return ParsedSetCookie::Ignore;
    };
    let name = name_raw.trim().to_string();
    let value = value_raw.trim().to_string();
    if name.is_empty() {
        return ParsedSetCookie::Ignore;
    }

    let mut domain = request_host.to_ascii_lowercase();
    let mut path = "/".to_string();
    let mut secure = false;
    let mut http_only = false;
    let mut expired = value.is_empty() || value.eq_ignore_ascii_case("deleted");

    for attr in parts {
        let attr = attr.trim();
        if attr.is_empty() {
            continue;
        }
        if attr.eq_ignore_ascii_case("secure") {
            secure = true;
            continue;
        }
        if attr.eq_ignore_ascii_case("httponly") {
            http_only = true;
            continue;
        }
        if let Some((k, v)) = attr.split_once('=') {
            let k_lower = k.trim().to_ascii_lowercase();
            let v = v.trim();
            match k_lower.as_str() {
                "domain" if !v.is_empty() => {
                    let clean = v.trim_start_matches('.').to_ascii_lowercase();
                    // 仅允许当前主机或其父域，拒绝跨站设置 Cookie
                    if domain_matches(request_host, &clean) {
                        domain = format!(".{clean}");
                    } else {
                        return ParsedSetCookie::Ignore;
                    }
                }
                "path" if !v.is_empty() => {
                    path = v.to_string();
                }
                "max-age" => {
                    if let Ok(secs) = v.parse::<i64>()
                        && secs <= 0
                    {
                        expired = true;
                    }
                }
                _ => {}
            }
        }
    }

    if expired {
        return ParsedSetCookie::Remove { name, domain };
    }

    ParsedSetCookie::Set(StoredCookie {
        name,
        value,
        domain,
        path,
        secure,
        http_only,
    })
}

fn upsert_cookie_inner(target: &mut Vec<StoredCookie>, cookie: StoredCookie) {
    if let Some(existing) = target
        .iter_mut()
        .find(|c| c.name == cookie.name && domains_overlap(&c.domain, &cookie.domain))
    {
        *existing = cookie;
    } else {
        target.push(cookie);
    }
}

fn domains_overlap(a: &str, b: &str) -> bool {
    a.trim_start_matches('.')
        .eq_ignore_ascii_case(b.trim_start_matches('.'))
}

fn domain_matches(host: &str, cookie_domain: &str) -> bool {
    let host = host.to_ascii_lowercase();
    let cd = cookie_domain.trim_start_matches('.').to_ascii_lowercase();
    if cd.is_empty() {
        return false;
    }
    host == cd || host.ends_with(&format!(".{cd}"))
}

fn path_matches(req_path: &str, cookie_path: &str) -> bool {
    if cookie_path.is_empty() || cookie_path == "/" {
        return true;
    }
    req_path.starts_with(cookie_path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stores_matches_and_rotates_cookies() {
        let store = SharedCookieStore::new();
        let url = Url::parse("https://linux.do/latest.json").unwrap();

        let h1 = HeaderValue::from_static("_t=token_v1; Path=/; HttpOnly; Secure");
        let h2 =
            HeaderValue::from_static("cf_clearance=cf_ok; Domain=.linux.do; Path=/; Secure");
        store.set_cookies(&mut [h1, h2].iter(), &url);

        assert!(store.has_auth_token());
        assert!(store.has_cf_clearance());

        let sent = store.cookies(&url).unwrap();
        let sent_str = sent.to_str().unwrap();
        assert!(sent_str.contains("_t=token_v1"));
        assert!(sent_str.contains("cf_clearance=cf_ok"));

        // 测试同域 Set-Cookie 轮换覆盖
        let h3 = HeaderValue::from_static("_t=token_v2; Path=/; HttpOnly; Secure");
        store.set_cookies(&mut [h3].iter(), &url);
        let updated = store.cookies(&url).unwrap();
        assert!(updated.to_str().unwrap().contains("_t=token_v2"));
        assert!(!updated.to_str().unwrap().contains("token_v1"));

        // 测试不同无关域名不发 Cookie
        let other = Url::parse("https://example.com/").unwrap();
        assert!(store.cookies(&other).is_none());
    }

    #[test]
    fn removes_cookie_when_max_age_zero() {
        let store = SharedCookieStore::new();
        let url = Url::parse("https://linux.do/").unwrap();
        let h1 = HeaderValue::from_static("_t=abc; Path=/; Secure");
        store.set_cookies(&mut [h1].iter(), &url);
        assert!(store.has_auth_token());

        let del = HeaderValue::from_static("_t=; Max-Age=0; Path=/");
        store.set_cookies(&mut [del].iter(), &url);
        assert!(!store.has_auth_token());
    }
}
