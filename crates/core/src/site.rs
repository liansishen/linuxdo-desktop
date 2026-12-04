//! 支持的社区站点枚举与域名路由工具（兼容 LINUX DO 与 IDC Flare 无重启切换）。

use serde::{Deserialize, Serialize};

/// 桌面端当前支持的 Discourse 社区站点。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ForumSite {
    #[default]
    LinuxDo,
    IdcFlare,
}

impl ForumSite {
    /// 全部受支持站点列表（按展示顺序排列）。
    pub const ALL: [ForumSite; 2] = [ForumSite::LinuxDo, ForumSite::IdcFlare];

    /// 返回内部稳定站点标识（用于存储键、配置映射与日志）。
    pub fn id(self) -> &'static str {
        match self {
            Self::LinuxDo => "linuxdo",
            Self::IdcFlare => "idcflare",
        }
    }

    /// 返回面向用户展示的站点名称。
    pub fn display_name(self) -> &'static str {
        match self {
            Self::LinuxDo => "LINUX DO",
            Self::IdcFlare => "IDC Flare",
        }
    }

    /// 返回站点紧凑双字母徽标。
    pub fn short_badge(self) -> &'static str {
        match self {
            Self::LinuxDo => "LD",
            Self::IdcFlare => "IF",
        }
    }

    /// 返回站点根 Origin（不带末尾斜杠）。
    pub fn base_url(self) -> &'static str {
        match self {
            Self::LinuxDo => "https://linux.do",
            Self::IdcFlare => "https://idcflare.com",
        }
    }

    /// 返回站点主域名。
    pub fn host(self) -> &'static str {
        match self {
            Self::LinuxDo => "linux.do",
            Self::IdcFlare => "idcflare.com",
        }
    }

    /// 返回过盾挑战探测路径（不同站点入口略有差异）。
    pub fn cf_verification_path(self) -> &'static str {
        match self {
            Self::LinuxDo => "/challenge",
            Self::IdcFlare => "/",
        }
    }

    /// 是否支持 Linux.do 生态扩展（LDC / CDK / LD 士多 / Connect）。
    pub fn supports_ld_ecosystem(self) -> bool {
        matches!(self, Self::LinuxDo)
    }

    /// 是否为默认主站 LINUX DO。
    pub fn is_linux_do(self) -> bool {
        matches!(self, Self::LinuxDo)
    }

    /// 返回当前站点允许在外部浏览器打开的历史通知页 URL（严格限定两站白名单并校验用户名）。
    pub fn web_notifications_history_url(&self, username: &str) -> Option<String> {
        let trimmed = username.trim();
        if trimmed.is_empty() || trimmed.contains("..") {
            return None;
        }
        if !trimmed
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '.' | '-'))
        {
            return None;
        }
        Some(format!("{}/u/{trimmed}/notifications", self.base_url()))
    }

    /// 根据主机名解析所属社区站点（兼容 `www.` 前缀与大小写）。
    pub fn from_host(host: &str) -> Option<Self> {
        let lower = host.trim().trim_end_matches('.').to_ascii_lowercase();
        match lower.as_str() {
            "linux.do" | "www.linux.do" => Some(Self::LinuxDo),
            "idcflare.com" | "www.idcflare.com" => Some(Self::IdcFlare),
            _ => None,
        }
    }

    /// 根据完整 HTTP/HTTPS URL 解析所属社区站点。
    pub fn from_url(raw: &str) -> Option<Self> {
        let trimmed = raw.trim();
        let (expected_port, after_scheme) = if let Some((prefix, rest)) = trimmed.split_once("://") {
            if prefix.eq_ignore_ascii_case("https") {
                ("443", rest)
            } else if prefix.eq_ignore_ascii_case("http") {
                ("80", rest)
            } else {
                return None;
            }
        } else {
            return None;
        };
        let authority = after_scheme.split(['/', '?', '#']).next()?;
        if authority.is_empty() || authority.contains('@') {
            return None;
        }
        let (host, port_opt) = match authority.split_once(':') {
            Some((h, p)) => (h, Some(p)),
            None => (authority, None),
        };
        if let Some(port) = port_opt
            && port != expected_port
        {
            return None;
        }
        Self::from_host(host)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_site_metadata_and_urls_accurately() {
        assert_eq!(ForumSite::default(), ForumSite::LinuxDo);
        assert_eq!(ForumSite::LinuxDo.base_url(), "https://linux.do");
        assert_eq!(ForumSite::IdcFlare.base_url(), "https://idcflare.com");
        assert!(ForumSite::LinuxDo.supports_ld_ecosystem());
        assert!(!ForumSite::IdcFlare.supports_ld_ecosystem());

        assert_eq!(
            ForumSite::from_host("WWW.IDCFLARE.COM"),
            Some(ForumSite::IdcFlare)
        );
        assert_eq!(
            ForumSite::from_url("https://idcflare.com/t/topic/123"),
            Some(ForumSite::IdcFlare)
        );
        assert_eq!(
            ForumSite::from_url("https://linux.do/t/456"),
            Some(ForumSite::LinuxDo)
        );
        assert_eq!(ForumSite::from_url("https://idcflare.com:8443/t/1"), None);
        assert_eq!(ForumSite::from_url("https://example.com/t/1"), None);
    }
}
