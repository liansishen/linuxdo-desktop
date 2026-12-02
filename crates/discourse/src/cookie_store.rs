//! 线程安全的 `wreq::cookie::CookieStore` 实现，支持与持久化会话双向同步。

use std::sync::{
    RwLock,
    atomic::{AtomicU64, Ordering},
};

use linuxdo_core::credentials::{
    StoredCookie, eco_slot_key_for_cookie, filter_essential_cookies, is_eco_cookie,
    is_essential_cookie_name,
};
use wreq::{
    Uri, Version,
    cookie::{CookieStore, Cookies},
    header::HeaderValue,
};

/// 共享 Cookie 存储器：承载登录态（`_t`）、过盾凭据（`cf_clearance`）与服务端轮换 Cookie。
#[derive(Debug, Default)]
pub struct SharedCookieStore {
    cookies: RwLock<Vec<StoredCookie>>,
    auth_version: AtomicU64,
    eco_version: AtomicU64,
}

impl SharedCookieStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn auth_version(&self) -> u64 {
        self.auth_version.load(Ordering::Relaxed)
    }

    pub fn eco_version(&self) -> u64 {
        self.eco_version.load(Ordering::Relaxed)
    }

    /// 整体替换内存中的 Cookie 集合（通常在跨站重置时调用）。
    pub fn replace_all(&self, new_cookies: Vec<StoredCookie>) {
        if let Ok(mut guard) = self.cookies.write() {
            *guard = new_cookies;
        }
    }

    /// 同源刷新或过盾后替换主站等 Cookie，同时保留既有生态子站 Cookie（防止误抹 LDC/CDK/Connect 授权）。
    pub fn replace_main_preserving_eco(&self, new_cookies: Vec<StoredCookie>) {
        if let Ok(mut guard) = self.cookies.write() {
            let mut merged: Vec<StoredCookie> = guard
                .iter()
                .filter(|c| is_eco_cookie(c))
                .cloned()
                .collect();
            for cookie in new_cookies {
                upsert_cookie_inner(&mut merged, cookie);
            }
            *guard = merged;
        }
    }

    /// 精准清除属于指定生态槽位的 Cookie，并递增生态版本号。
    pub fn remove_eco_cookies_for_slot(&self, slot_key: &str) {
        let changed = if let Ok(mut guard) = self.cookies.write() {
            let before = guard.len();
            guard.retain(|c| eco_slot_key_for_cookie(&c.name, &c.domain) != Some(slot_key));
            guard.len() != before
        } else {
            false
        };
        if changed {
            self.eco_version.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// 批量合并导入 Cookie，同名同域覆盖更新。
    pub fn upsert_many(&self, incoming: &[StoredCookie]) {
        let mut auth_changed = false;
        let mut eco_changed = false;
        if let Ok(mut guard) = self.cookies.write() {
            for cookie in incoming {
                if upsert_cookie_inner(&mut guard, cookie.clone()) {
                    if is_essential_cookie_name(&cookie.name) {
                        auth_changed = true;
                    }
                    if is_eco_cookie(cookie) {
                        eco_changed = true;
                    }
                }
            }
        }
        if auth_changed {
            self.auth_version.fetch_add(1, Ordering::Relaxed);
        }
        if eco_changed {
            self.eco_version.fetch_add(1, Ordering::Relaxed);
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

    /// 导出需要预注入进 WebView2 窗口的有效 Cookie（主站登录/过盾 + 生态子站）。
    pub fn export_for_webview(&self) -> Vec<StoredCookie> {
        self.export_all()
            .into_iter()
            .filter(|c| !c.name.trim().is_empty() && !c.value.is_empty())
            .collect()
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
    fn set_cookies(&self, cookie_headers: &mut dyn Iterator<Item = &HeaderValue>, uri: &Uri) {
        let Some(host) = uri.host() else {
            return;
        };
        let mut auth_changed = false;
        let mut eco_changed = false;
        {
            let Ok(mut guard) = self.cookies.write() else {
                return;
            };

            for header_val in cookie_headers {
                let Ok(raw) = header_val.to_str() else {
                    continue;
                };
                match parse_set_cookie_line(raw, host) {
                    ParsedSetCookie::Set(cookie) => {
                        let eco_hit = is_eco_cookie(&cookie);
                        if upsert_cookie_inner(&mut guard, cookie.clone()) {
                            if is_essential_cookie_name(&cookie.name) {
                                auth_changed = true;
                            }
                            if eco_hit {
                                eco_changed = true;
                            }
                        }
                    }
                    ParsedSetCookie::Remove { name, domain } => {
                        let before = guard.len();
                        guard.retain(|c| {
                            !(c.name == name && domains_overlap(&c.domain, &domain))
                        });
                        if guard.len() != before {
                            if is_essential_cookie_name(&name) {
                                auth_changed = true;
                            }
                            if eco_slot_key_for_cookie(&name, &domain).is_some() {
                                eco_changed = true;
                            }
                        }
                    }
                    ParsedSetCookie::Ignore => {}
                }
            }
        }
        if auth_changed {
            self.auth_version.fetch_add(1, Ordering::Relaxed);
        }
        if eco_changed {
            self.eco_version.fetch_add(1, Ordering::Relaxed);
        }
    }

    fn cookies(&self, uri: &Uri, version: Version) -> Cookies {
        let Some(host) = uri.host() else {
            return Cookies::Empty;
        };
        let req_path = uri.path();
        let is_https = uri
            .scheme_str()
            .is_some_and(|s| s.eq_ignore_ascii_case("https"));

        let Ok(guard) = self.cookies.read() else {
            return Cookies::Empty;
        };
        let matched: Vec<(&str, &str)> = guard
            .iter()
            .filter(|c| {
                !c.value.is_empty()
                    && (!c.secure || is_https)
                    && domain_matches(host, &c.domain)
                    && path_matches(req_path, &c.path)
            })
            .map(|c| (c.name.as_str(), c.value.as_str()))
            .collect();

        if matched.is_empty() {
            return Cookies::Empty;
        }
        if matches!(version, Version::HTTP_2 | Version::HTTP_3) {
            let list: Vec<HeaderValue> = matched
                .into_iter()
                .filter_map(|(k, v)| HeaderValue::from_str(&format!("{k}={v}")).ok())
                .collect();
            return if list.is_empty() {
                Cookies::Empty
            } else {
                Cookies::Uncompressed(list)
            };
        }
        let pairs: Vec<String> = matched
            .into_iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect();
        HeaderValue::from_str(&pairs.join("; "))
            .map(Cookies::Compressed)
            .unwrap_or(Cookies::Empty)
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

fn upsert_cookie_inner(target: &mut Vec<StoredCookie>, cookie: StoredCookie) -> bool {
    if let Some(existing) = target
        .iter_mut()
        .find(|c| c.name == cookie.name && domains_overlap(&c.domain, &cookie.domain))
    {
        if existing.value == cookie.value
            && existing.domain.eq_ignore_ascii_case(&cookie.domain)
            && existing.path == cookie.path
            && existing.secure == cookie.secure
            && existing.http_only == cookie.http_only
        {
            return false;
        }
        *existing = cookie;
        true
    } else {
        target.push(cookie);
        true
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
        let url: Uri = "https://linux.do/latest.json".parse().unwrap();

        let h1 = HeaderValue::from_static("_t=token_v1; Path=/; HttpOnly; Secure");
        let h2 =
            HeaderValue::from_static("cf_clearance=cf_ok; Domain=.linux.do; Path=/; Secure");
        store.set_cookies(&mut [h1, h2].iter(), &url);

        assert!(store.has_auth_token());
        assert!(store.has_cf_clearance());

        let Cookies::Compressed(sent) = store.cookies(&url, Version::HTTP_11) else {
            panic!("预期 HTTP/1.1 返回合并后的 Compressed Cookie");
        };
        let sent_str = sent.to_str().unwrap();
        assert!(sent_str.contains("_t=token_v1"));
        assert!(sent_str.contains("cf_clearance=cf_ok"));

        let Cookies::Uncompressed(h2_cookies) = store.cookies(&url, Version::HTTP_2) else {
            panic!("预期 HTTP/2 返回独立的 Uncompressed Cookies");
        };
        assert_eq!(h2_cookies.len(), 2);

        // 测试同域 Set-Cookie 轮换覆盖
        let h3 = HeaderValue::from_static("_t=token_v2; Path=/; HttpOnly; Secure");
        store.set_cookies(&mut [h3].iter(), &url);
        let Cookies::Compressed(updated) = store.cookies(&url, Version::HTTP_11) else {
            panic!("预期更新后 Cookie");
        };
        assert!(updated.to_str().unwrap().contains("_t=token_v2"));
        assert!(!updated.to_str().unwrap().contains("token_v1"));

        // 测试不同无关域名不发 Cookie
        let other: Uri = "https://example.com/".parse().unwrap();
        assert!(matches!(
            store.cookies(&other, Version::HTTP_11),
            Cookies::Empty
        ));
    }

    #[test]
    fn removes_cookie_when_max_age_zero() {
        let store = SharedCookieStore::new();
        let url: Uri = "https://linux.do/".parse().unwrap();
        let h1 = HeaderValue::from_static("_t=abc; Path=/; Secure");
        store.set_cookies(&mut [h1].iter(), &url);
        assert!(store.has_auth_token());

        let del = HeaderValue::from_static("_t=; Max-Age=0; Path=/");
        store.set_cookies(&mut [del].iter(), &url);
        assert!(!store.has_auth_token());
    }

    #[test]
    fn bumps_auth_and_eco_versions_only_on_actual_changes() {
        let store = SharedCookieStore::new();
        assert_eq!(store.auth_version(), 0);
        assert_eq!(store.eco_version(), 0);

        let url: Uri = "https://linux.do/latest.json".parse().unwrap();
        let h1 = HeaderValue::from_static("_t=t1; Path=/; HttpOnly; Secure");
        store.set_cookies(&mut [h1].iter(), &url);
        assert_eq!(store.auth_version(), 1);
        assert_eq!(store.eco_version(), 0);

        // 相同值重复写入不应该递增版本
        let h1_dup = HeaderValue::from_static("_t=t1; Path=/; HttpOnly; Secure");
        store.set_cookies(&mut [h1_dup].iter(), &url);
        assert_eq!(store.auth_version(), 1);

        // 服务端轮换新 _t 时递增 auth_version
        let h2 = HeaderValue::from_static("_t=t2; Path=/; HttpOnly; Secure");
        store.set_cookies(&mut [h2].iter(), &url);
        assert_eq!(store.auth_version(), 2);

        // 写入生态域 Cookie 时递增 eco_version
        let ldc_url: Uri = "https://credit.linux.do/api/v1/oauth/callback".parse().unwrap();
        let eco_h = HeaderValue::from_static("ldc_sess=abc; Path=/; HttpOnly; Secure");
        store.set_cookies(&mut [eco_h].iter(), &ldc_url);
        assert_eq!(store.auth_version(), 2);
        assert_eq!(store.eco_version(), 1);

        // 在父域 .linux.do 写入 linux_do_credit_session_id 后，replace_main_preserving_eco 不得丢失它
        let parent_eco = HeaderValue::from_static(
            "linux_do_credit_session_id=cred_keep; Domain=.linux.do; Path=/; HttpOnly; Secure",
        );
        store.set_cookies(&mut [parent_eco].iter(), &url);
        assert_eq!(store.eco_version(), 2);
        store.replace_main_preserving_eco(vec![StoredCookie {
            name: "_t".to_string(),
            value: "new_t".to_string(),
            domain: ".linux.do".to_string(),
            path: "/".to_string(),
            secure: true,
            http_only: true,
        }]);
        let all = store.export_all();
        assert!(all
            .iter()
            .any(|c| c.name == "linux_do_credit_session_id" && c.value == "cred_keep"));
        assert!(all.iter().any(|c| c.name == "_t" && c.value == "new_t"));
    }
}
