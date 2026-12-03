//! Cloudflare 挑战识别器：与参考工程 `CfChallengeClassifier` 保持单一判定口径。

use std::collections::HashSet;
use std::sync::LazyLock;

static CHALLENGE_STATUS_CODES: LazyLock<HashSet<u16>> =
    LazyLock::new(|| HashSet::from([403, 429, 503]));

/// 判断响应是否属于 Cloudflare 挑战。
pub fn is_cf_challenge(
    status: u16,
    cf_mitigated: Option<&str>,
    content_type: Option<&str>,
    body: &str,
) -> bool {
    if cf_mitigated
        .map(|v| v.to_ascii_lowercase().contains("challenge"))
        .unwrap_or(false)
    {
        return true;
    }

    if !CHALLENGE_STATUS_CODES.contains(&status) {
        return false;
    }

    if let Some(ct) = content_type {
        let lower = ct.to_ascii_lowercase();
        if !lower.trim().is_empty() && !lower.contains("text/html") {
            return false;
        }
    }

    has_challenge_markers(body)
}

/// 判定响应正文是否包含 Cloudflare 挑战页特征（仅扫描安全前缀并大小写不敏感）。
pub fn has_challenge_markers(body: &str) -> bool {
    let limit = body.len().min(32 * 1024);
    let mut cut = limit;
    while cut > 0 && !body.is_char_boundary(cut) {
        cut -= 1;
    }
    let lower = body[..cut].to_ascii_lowercase();
    if lower.contains("cf_chl_opt") {
        return true;
    }
    if lower.contains("challenge-platform") && lower.contains("cloudflare") {
        return true;
    }
    if lower.contains("just a moment")
        && (lower.contains("cloudflare") || lower.contains("cf-challenge"))
    {
        return true;
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognizes_cf_mitigated_header_on_any_status() {
        assert!(is_cf_challenge(
            403,
            Some("challenge"),
            Some("text/plain"),
            "blocked"
        ));
        assert!(is_cf_challenge(200, Some("challenge"), None, ""));
    }

    #[test]
    fn rejects_discourse_json_403_and_allows_html_challenge() {
        assert!(!is_cf_challenge(
            403,
            None,
            Some("application/json; charset=utf-8"),
            r#"{"errors":["Just a moment cloudflare"]}"#,
        ));

        assert!(is_cf_challenge(
            403,
            None,
            Some("text/html; charset=utf-8"),
            "<html><title>Just a moment...</title><script>window.cf_chl_opt={};</script></html>",
        ));

        assert!(is_cf_challenge(
            503,
            None,
            None,
            "<html>Just a moment... cloudflare</html>",
        ));

        assert!(!is_cf_challenge(
            404,
            None,
            Some("text/html"),
            "<html>cf_chl_opt</html>",
        ));
    }
}
