//! 桌面偏好设置持久化（主题、字体预设、字号缩放、阅读轨、日志等级与托盘偏好）。

use std::{collections::BTreeMap, fs, net::IpAddr, path::Path};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use url::Url;

use crate::{
    paths::settings_file_path,
    shell::atomic_write_file_same_dir,
    site::ForumSite,
    storage_lease::WritePermit,
};

/// 界面字体预设选项。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum FontPreset {
    #[default]
    WenkaiScreen,
    YaHei,
    SystemDefault,
}

impl FontPreset {
    /// 返回面向用户展示的中文名称。
    pub fn display_name(self) -> &'static str {
        match self {
            Self::WenkaiScreen => "霞鹜文楷（屏幕阅读版）",
            Self::YaHei => "微软雅黑 UI",
            Self::SystemDefault => "系统默认字体",
        }
    }
}

/// 界面主题模式偏好。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThemeModePreference {
    System,
    Light,
    Dark,
}

impl ThemeModePreference {
    /// 返回面向用户展示的中文名称。
    pub fn display_name(self) -> &'static str {
        match self {
            Self::System => "跟随系统",
            Self::Light => "暖阳浅色",
            Self::Dark => "暖炭深色",
        }
    }
}

/// 界面主题皮肤。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ThemeSkin {
    #[default]
    Claude,
    Mojian,
    VsCode,
}

impl ThemeSkin {
    /// 返回面向用户展示的中文皮肤名。
    pub fn display_name(self) -> &'static str {
        match self {
            Self::Claude => "Claude 人文暖色",
            Self::Mojian => "墨笺古纸",
            Self::VsCode => "VS Code 桌面",
        }
    }
}

/// 墨笺皮肤强调色板。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum MojianAccent {
    #[default]
    Cinnabar,
    Indigo,
    Pine,
    Ochre,
}

impl MojianAccent {
    /// 返回中文强调色名。
    pub fn display_name(self) -> &'static str {
        match self {
            Self::Cinnabar => "朱砂红",
            Self::Indigo => "黛青蓝",
            Self::Pine => "松烟绿",
            Self::Ochre => "赭石棕",
        }
    }
}

/// 本地结构化运行日志输出等级偏好（支持运行期热切换，受 `RUST_LOG` 环境变量覆盖）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum LogLevelPreference {
    Error,
    Warn,
    #[default]
    Info,
    Debug,
}

impl LogLevelPreference {
    /// 按严格到详细的顺序列出全部可选日志等级。
    pub const ALL: [Self; 4] = [Self::Error, Self::Warn, Self::Info, Self::Debug];

    /// 返回面向用户提示与设置页的完整中文名称。
    pub fn display_name(self) -> &'static str {
        match self {
            Self::Error => "错误 (Error)",
            Self::Warn => "警告 (Warn)",
            Self::Info => "常规 (Info)",
            Self::Debug => "调试 (Debug)",
        }
    }

    /// 返回设置页分段按钮使用的简短标签。
    pub fn short_label(self) -> &'static str {
        match self {
            Self::Error => "错误",
            Self::Warn => "警告",
            Self::Info => "常规（默认）",
            Self::Debug => "调试",
        }
    }

    /// 返回该等级的适用场景说明。
    pub fn description(self) -> &'static str {
        match self {
            Self::Error => "仅记录严重错误，日志文件体积最小",
            Self::Warn => "记录警告与错误，适合关注异常重试与降级",
            Self::Info => "日常推荐：记录关键状态流转、警告与错误，过滤高频调试日志",
            Self::Debug => "排查问题时开启：额外记录应用与网络/过盾详细调试日志",
        }
    }
}

/// 加密 DNS（DoH）与 ECH 网关运行模式。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum DohRunMode {
    #[default]
    Off,
    DohOnly,
    DohEchGateway,
}

impl DohRunMode {
    pub const ALL: [Self; 3] = [Self::Off, Self::DohOnly, Self::DohEchGateway];

    pub fn display_name(self) -> &'static str {
        match self {
            Self::Off => "关闭（直连/系统 DNS）",
            Self::DohOnly => "仅 DoH 加密解析",
            Self::DohEchGateway => "DoH + ECH 加速网关",
        }
    }

    pub fn short_label(self) -> &'static str {
        match self {
            Self::Off => "关闭",
            Self::DohOnly => "仅 DoH",
            Self::DohEchGateway => "DoH + ECH 网关",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            Self::Off => "使用系统默认 DNS（或上方自定义代理）直接连接",
            Self::DohOnly => "主站接口注入加密 DNS 解析与优选 IP，保留原 TLS 指纹，不启用 ECH 与 WebView 代理",
            Self::DohEchGateway => "启动本进程 DoH + ECH 本地网关并接管主请求与 WebView2（仅应用内 SPKI 信任），加密 SNI 并自动优选节点",
        }
    }
}

/// DoH 解析与优选时的 IP 地址族偏好。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum IpFamilyPreference {
    #[default]
    Auto,
    PreferV6,
    PreferV4,
}

impl IpFamilyPreference {
    pub const ALL: [Self; 3] = [Self::Auto, Self::PreferV6, Self::PreferV4];

    pub fn display_name(self) -> &'static str {
        match self {
            Self::Auto => "自动（双栈推荐）",
            Self::PreferV6 => "IPv6 优先",
            Self::PreferV4 => "IPv4 优先",
        }
    }

    pub fn short_label(self) -> &'static str {
        match self {
            Self::Auto => "自动",
            Self::PreferV6 => "IPv6 优先",
            Self::PreferV4 => "IPv4 优先",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            Self::Auto => "本机有可用 IPv6 且未明显偏慢时优先使用 IPv6，减少运营商 NAT 共享 IPv4 触发风控概率",
            Self::PreferV6 => "始终优先选择 IPv6 地址与 IPv6 Cloudflare 边缘节点",
            Self::PreferV4 => "优先使用 IPv4 地址与 IPv4 Cloudflare 边缘节点",
        }
    }
}

/// 单个 DoH 服务器配置（支持 Bootstrap 备用直连 IP）。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DohServerConfig {
    pub name: String,
    pub url: String,
    pub bootstrap_ips: Vec<String>,
}

impl DohServerConfig {
    /// 清洗服务器名称、HTTPS URL 与合法 Bootstrap IP 列表。
    pub fn normalized(&self) -> Option<Self> {
        let name = self.name.trim().to_string();
        let raw_url = self.url.trim();
        let parsed = Url::parse(raw_url).ok()?;
        if parsed.scheme() != "https" || parsed.host_str().is_none_or(str::is_empty) {
            return None;
        }
        let mut ips = Vec::new();
        for item in &self.bootstrap_ips {
            let trimmed = item.trim();
            if trimmed.is_empty() {
                continue;
            }
            if let Ok(ip) = trimmed.parse::<IpAddr>() {
                let s = ip.to_string();
                if !ips.contains(&s) {
                    ips.push(s);
                }
            }
        }
        Some(Self {
            name: if name.is_empty() {
                parsed.host_str().unwrap_or("自定义 DoH").to_string()
            } else {
                name
            },
            url: parsed.to_string(),
            bootstrap_ips: ips,
        })
    }
}

/// Cloudflare 公共 ECH 入口策略内置覆写域名及目标查询名。
pub const BUILTIN_ECH_DOMAINS: [&str; 3] = ["linux.do", "ldstatic.com", "idcflare.com"];
pub const CLOUDFLARE_ECH_QUERY_NAME: &str = "cloudflare-ech.com";

/// 校验并规范化纯域名主机（拒绝空串、IP、通配符、端口或非法标签）。
pub fn normalize_valid_domain_host(raw: &str) -> Option<String> {
    let host = raw.trim().trim_end_matches('.').to_ascii_lowercase();
    if host.is_empty() || host.len() > 253 || !host.contains('.') {
        return None;
    }
    if host.parse::<IpAddr>().is_ok() {
        return None;
    }
    let labels: Vec<&str> = host.split('.').collect();
    if labels.last().is_some_and(|tld| tld.bytes().all(|b| b.is_ascii_digit())) {
        return None;
    }
    let valid_labels = labels.iter().all(|label| {
        !label.is_empty()
            && label.len() <= 63
            && label.as_bytes()[0].is_ascii_alphanumeric()
            && label.as_bytes()[label.len() - 1].is_ascii_alphanumeric()
            && label
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || c == b'-')
    });
    if valid_labels { Some(host) } else { None }
}

/// 按 DNS 标签边界判断 `host` 是否为 `domain` 本身或其子域。
pub fn domain_matches_with_subdomains(domain: &str, host: &str) -> bool {
    let host = host.trim().trim_end_matches('.');
    let domain = domain.trim().trim_end_matches('.');
    host.eq_ignore_ascii_case(domain)
        || (host.len() > domain.len()
            && host.as_bytes()[host.len() - domain.len() - 1] == b'.'
            && host.as_bytes()[host.len() - domain.len()..].eq_ignore_ascii_case(domain.as_bytes()))
}

const fn default_ech_policy_enabled() -> bool {
    true
}

/// Cloudflare 公共 ECH 入口策略（将覆盖域名的 HTTPS/ECH 查询转至 `cloudflare-ech.com`）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct EchDnsPolicyConfig {
    #[serde(default = "default_ech_policy_enabled")]
    pub enabled: bool,
    pub custom_domains: Vec<String>,
}

impl Default for EchDnsPolicyConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            custom_domains: Vec::new(),
        }
    }
}

impl EchDnsPolicyConfig {
    /// 清洗自定义域名列表，去除非法条目、重复项以及已被内置列表覆盖的子域。
    pub fn normalized(&self) -> Self {
        let mut custom = Vec::new();
        for raw in &self.custom_domains {
            let Some(host) = normalize_valid_domain_host(raw) else {
                continue;
            };
            if BUILTIN_ECH_DOMAINS
                .iter()
                .any(|builtin| domain_matches_with_subdomains(builtin, &host))
            {
                continue;
            }
            if !custom.contains(&host) {
                custom.push(host);
            }
        }
        Self {
            enabled: self.enabled,
            custom_domains: custom,
        }
    }

    /// 根据公共 ECH 入口策略计算指定域名对应的 HTTPS/ECH 记录查询名。
    pub fn query_name<'a>(&self, domain: &'a str) -> &'a str {
        if !self.enabled {
            return domain;
        }
        if BUILTIN_ECH_DOMAINS
            .iter()
            .any(|d| domain_matches_with_subdomains(d, domain))
            || self
                .custom_domains
                .iter()
                .any(|d| domain_matches_with_subdomains(d, domain))
        {
            CLOUDFLARE_ECH_QUERY_NAME
        } else {
            domain
        }
    }

    /// 判断域名是否命中公共 ECH 入口列表（忽略 `enabled` 状态，用于借用共享 ECH 配置判定）。
    pub fn covers_host(&self, host: &str) -> bool {
        BUILTIN_ECH_DOMAINS
            .iter()
            .any(|d| domain_matches_with_subdomains(d, host))
            || self
                .custom_domains
                .iter()
                .any(|d| domain_matches_with_subdomains(d, host))
    }
}

/// 返回内置的 7 个公共 DoH 服务器列表（含官方 Bootstrap IP 避免 DNS 死锁）。
pub fn builtin_doh_servers() -> Vec<DohServerConfig> {
    vec![
        DohServerConfig {
            name: "DNSPod".to_string(),
            url: "https://doh.pub/dns-query".to_string(),
            bootstrap_ips: vec!["1.12.12.12".to_string(), "120.53.53.53".to_string()],
        },
        DohServerConfig {
            name: "腾讯 DNS".to_string(),
            url: "https://dns.pub/dns-query".to_string(),
            bootstrap_ips: vec!["119.29.29.29".to_string(), "119.28.28.28".to_string()],
        },
        DohServerConfig {
            name: "阿里 DNS".to_string(),
            url: "https://dns.alidns.com/dns-query".to_string(),
            bootstrap_ips: vec![
                "223.5.5.5".to_string(),
                "223.6.6.6".to_string(),
                "2400:3200::1".to_string(),
                "2400:3200:baba::1".to_string(),
            ],
        },
        DohServerConfig {
            name: "Cloudflare".to_string(),
            url: "https://cloudflare-dns.com/dns-query".to_string(),
            bootstrap_ips: vec![
                "1.1.1.1".to_string(),
                "1.0.0.1".to_string(),
                "2606:4700:4700::1111".to_string(),
                "2606:4700:4700::1001".to_string(),
            ],
        },
        DohServerConfig {
            name: "Canadian Shield".to_string(),
            url: "https://private.canadianshield.cira.ca/dns-query".to_string(),
            bootstrap_ips: Vec::new(),
        },
        DohServerConfig {
            name: "Quad9".to_string(),
            url: "https://dns.quad9.net/dns-query".to_string(),
            bootstrap_ips: vec![
                "9.9.9.9".to_string(),
                "149.112.112.112".to_string(),
                "2620:fe::fe".to_string(),
                "2620:fe::9".to_string(),
            ],
        },
        DohServerConfig {
            name: "Google".to_string(),
            url: "https://dns.google/dns-query".to_string(),
            bootstrap_ips: vec![
                "8.8.8.8".to_string(),
                "8.8.4.4".to_string(),
                "2001:4860:4860::8888".to_string(),
                "2001:4860:4860::8844".to_string(),
            ],
        },
    ]
}

const DEFAULT_DOH_SERVER_URL: &str = "https://doh.pub/dns-query";
pub const MAX_CUSTOM_CF_NODES: usize = 8;

const fn default_cf_select_enabled() -> bool {
    true
}

/// 持久化加密 DNS（DoH）、ECH 网关与本地 Cloudflare 节点优选配置。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DohSettings {
    pub mode: DohRunMode,
    pub selected_server_url: String,
    pub ech_server_url: Option<String>,
    pub custom_servers: Vec<DohServerConfig>,
    pub ip_family: IpFamilyPreference,
    pub ech_dns_policy: EchDnsPolicyConfig,
    #[serde(default = "default_cf_select_enabled")]
    pub cf_select_enabled: bool,
    pub custom_nodes: Vec<String>,
}

impl Default for DohSettings {
    fn default() -> Self {
        Self {
            mode: DohRunMode::Off,
            selected_server_url: DEFAULT_DOH_SERVER_URL.to_string(),
            ech_server_url: None,
            custom_servers: Vec::new(),
            ip_family: IpFamilyPreference::Auto,
            ech_dns_policy: EchDnsPolicyConfig::default(),
            cf_select_enabled: true,
            custom_nodes: Vec::new(),
        }
    }
}

impl DohSettings {
    /// 规范化单条用户自定义 Cloudflare 节点（支持纯 IPv4/IPv6、带 `[::]` 或 `:443` 或完整域名；拒绝非 443 端口）。
    pub fn sanitize_custom_node(raw: &str) -> Option<String> {
        let mut text = raw.trim();
        if text.is_empty() || text.contains('%') {
            return None;
        }
        if text.contains("://") {
            let uri = Url::parse(text).ok()?;
            if let Some(port) = uri.port()
                && port != 443
            {
                return None;
            }
            let host = uri.host_str()?.trim();
            if host.is_empty() {
                return None;
            }
            return Self::sanitize_custom_node(host);
        }
        if let Ok(ip) = text.parse::<IpAddr>() {
            return Some(ip.to_string());
        }
        if let Some(rest) = text.strip_prefix('[') {
            let end = rest.find(']')?;
            let inner = &rest[..end];
            let suffix = &rest[end + 1..];
            if !suffix.is_empty() && suffix != ":443" {
                return None;
            }
            let ip: IpAddr = inner.parse().ok()?;
            return Some(ip.to_string());
        }
        if let Some(stripped) = text.strip_suffix(":443") {
            text = stripped;
        }
        if let Ok(ip) = text.parse::<IpAddr>() {
            return Some(ip.to_string());
        }
        normalize_valid_domain_host(text)
    }

    /// 返回内置服务器 + 自定义服务器的完整有序列表。
    pub fn all_servers(&self) -> Vec<DohServerConfig> {
        let mut all = builtin_doh_servers();
        for srv in &self.custom_servers {
            if let Some(norm) = srv.normalized()
                && !all.iter().any(|existing| existing.url == norm.url)
            {
                all.push(norm);
            }
        }
        all
    }

    /// 按 URL 查找对应的内置或自定义服务器配置。
    pub fn find_server(&self, url: &str) -> Option<DohServerConfig> {
        let trimmed = url.trim();
        self.all_servers()
            .into_iter()
            .find(|srv| srv.url == trimmed)
    }

    /// 返回当前生效的 DoH 服务器配置（找不到已选项时回退到 DNSPod）。
    pub fn effective_server(&self) -> DohServerConfig {
        self.find_server(&self.selected_server_url)
            .unwrap_or_else(|| builtin_doh_servers().remove(0))
    }

    /// 返回规范化后的配置，保证已选 URL 有效且自定义列表无重复超限。
    pub fn normalized(&self) -> Self {
        let builtin = builtin_doh_servers();
        let mut custom_servers = Vec::new();
        for srv in &self.custom_servers {
            let Some(norm) = srv.normalized() else {
                continue;
            };
            if builtin.iter().any(|b| b.url == norm.url)
                || custom_servers.iter().any(|c: &DohServerConfig| c.url == norm.url)
            {
                continue;
            }
            custom_servers.push(norm);
        }

        let mut custom_nodes = Vec::new();
        for raw in &self.custom_nodes {
            if let Some(node) = Self::sanitize_custom_node(raw)
                && !custom_nodes.contains(&node)
            {
                custom_nodes.push(node);
                if custom_nodes.len() >= MAX_CUSTOM_CF_NODES {
                    break;
                }
            }
        }

        let mut out = Self {
            mode: self.mode,
            selected_server_url: self.selected_server_url.trim().to_string(),
            ech_server_url: self
                .ech_server_url
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string),
            custom_servers,
            ip_family: self.ip_family,
            ech_dns_policy: self.ech_dns_policy.normalized(),
            cf_select_enabled: self.cf_select_enabled,
            custom_nodes,
        };
        if out.find_server(&out.selected_server_url).is_none() {
            out.selected_server_url = DEFAULT_DOH_SERVER_URL.to_string();
        }
        if let Some(ref ech_url) = out.ech_server_url
            && out.find_server(ech_url).is_none()
        {
            out.ech_server_url = None;
        }
        out
    }
}

/// AI 助手接口协议类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum AiProviderKind {
    #[default]
    OpenAiCompatible,
    Anthropic,
    Gemini,
}

impl AiProviderKind {
    /// 返回协议中文名称。
    pub fn display_name(self) -> &'static str {
        match self {
            Self::OpenAiCompatible => "OpenAI 兼容",
            Self::Anthropic => "Anthropic Claude",
            Self::Gemini => "Google Gemini",
        }
    }

    /// 返回该协议默认 API Base URL。
    pub fn default_base_url(self) -> &'static str {
        match self {
            Self::OpenAiCompatible => "https://api.openai.com/v1",
            Self::Anthropic => "https://api.anthropic.com",
            Self::Gemini => "https://generativelanguage.googleapis.com",
        }
    }

    /// 返回该协议推荐默认模型标识。
    pub fn default_model(self) -> &'static str {
        match self {
            Self::OpenAiCompatible => "gpt-4o-mini",
            Self::Anthropic => "claude-3-7-sonnet-latest",
            Self::Gemini => "gemini-2.5-flash",
        }
    }
}

/// 多模型 AI 助手的非敏感模型配置（API Key 单独保存于 Windows 凭据管理器）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AiAssistantSettings {
    pub provider: AiProviderKind,
    pub base_url: String,
    pub model: String,
    pub system_prompt: String,
    pub temperature_x100: u16,
    pub max_tokens: u32,
}

impl Default for AiAssistantSettings {
    fn default() -> Self {
        Self {
            provider: AiProviderKind::OpenAiCompatible,
            base_url: AiProviderKind::OpenAiCompatible.default_base_url().to_string(),
            model: AiProviderKind::OpenAiCompatible.default_model().to_string(),
            system_prompt: "你是一个严谨友善的技术社区阅读与写作助手，请使用简洁准确的简体中文回答。".to_string(),
            temperature_x100: 70,
            max_tokens: 2048,
        }
    }
}

const fn default_media_cache_max_mb() -> u32 {
    300
}

const fn default_show_titlebar_score_pill() -> bool {
    true
}

/// 左侧快捷栏默认最多显示的固定板块数量。
pub const DEFAULT_RAIL_MAX_QUICK_CATEGORIES: u8 = 6;
/// 左侧快捷栏快捷板块显示上限最大值（设为 `0` 表示不限制）。
pub const MAX_RAIL_QUICK_CATEGORIES_CAP: u8 = 20;
/// 左侧快捷栏默认最多显示的快捷标签数量。
pub const DEFAULT_RAIL_MAX_QUICK_TAGS: u8 = 5;
/// 左侧快捷栏快捷标签显示上限最大值（设为 `0` 表示不限制）。
pub const MAX_RAIL_QUICK_TAGS_CAP: u8 = 12;

/// 规范化快捷标签名称：去除空白及全部前导 `#`，过滤空串与超长文本。
pub fn normalize_quick_tag_name(raw: &str) -> Option<String> {
    let cleaned = raw.trim().trim_start_matches('#').trim();
    if cleaned.is_empty() || cleaned.chars().count() > 64 {
        return None;
    }
    Some(cleaned.to_string())
}

/// 左侧快捷栏单个功能入口的显隐与顺序配置项。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RailShortcutItemConfig {
    pub id: String,
    pub visible: bool,
}

impl Default for RailShortcutItemConfig {
    fn default() -> Self {
        Self {
            id: String::new(),
            visible: true,
        }
    }
}

/// 返回默认的左侧功能区快捷入口有序配置清单。
pub fn default_rail_feature_shortcuts() -> Vec<RailShortcutItemConfig> {
    vec![
        RailShortcutItemConfig {
            id: "new_topic".to_string(),
            visible: true,
        },
        RailShortcutItemConfig {
            id: "downloads".to_string(),
            visible: false,
        },
        RailShortcutItemConfig {
            id: "chat".to_string(),
            visible: false,
        },
        RailShortcutItemConfig {
            id: "bookmarks".to_string(),
            visible: true,
        },
        RailShortcutItemConfig {
            id: "read_later".to_string(),
            visible: false,
        },
    ]
}

/// 左侧 `NavigationRail` 自定义显示与排序偏好设置。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RailSettings {
    pub feature_shortcuts: Vec<RailShortcutItemConfig>,
    pub show_quick_categories: bool,
    pub max_quick_categories: u8,
    pub show_quick_tags: bool,
    pub max_quick_tags: u8,
    pub show_all_drawer_button: bool,
    pub site_pinned_quick_tags: BTreeMap<String, Vec<String>>,
}

impl Default for RailSettings {
    fn default() -> Self {
        Self {
            feature_shortcuts: default_rail_feature_shortcuts(),
            show_quick_categories: true,
            max_quick_categories: DEFAULT_RAIL_MAX_QUICK_CATEGORIES,
            show_quick_tags: true,
            max_quick_tags: DEFAULT_RAIL_MAX_QUICK_TAGS,
            show_all_drawer_button: true,
            site_pinned_quick_tags: BTreeMap::new(),
        }
    }
}

impl RailSettings {
    /// 清洗快捷入口顺序、显示上限及各站点快捷标签列表，同时保留未知 `id` 以兼容未来版本扩展。
    pub fn normalized(&self) -> Self {
        let mut feature_shortcuts = Vec::with_capacity(self.feature_shortcuts.len());
        for item in &self.feature_shortcuts {
            let trimmed_id = item.id.trim();
            if trimmed_id.is_empty()
                || feature_shortcuts
                    .iter()
                    .any(|existing: &RailShortcutItemConfig| existing.id == trimmed_id)
            {
                continue;
            }
            feature_shortcuts.push(RailShortcutItemConfig {
                id: trimmed_id.to_string(),
                visible: item.visible,
            });
        }

        let max_quick_categories = if self.max_quick_categories == 0 {
            0
        } else {
            self.max_quick_categories
                .min(MAX_RAIL_QUICK_CATEGORIES_CAP)
        };
        let max_quick_tags = if self.max_quick_tags == 0 {
            0
        } else {
            self.max_quick_tags.min(MAX_RAIL_QUICK_TAGS_CAP)
        };

        let mut site_pinned_quick_tags = BTreeMap::new();
        for (site_key, tags) in &self.site_pinned_quick_tags {
            let key = site_key.trim();
            if key.is_empty() {
                continue;
            }
            let mut deduped: Vec<String> = Vec::with_capacity(tags.len());
            for raw_tag in tags {
                let Some(norm_tag) = normalize_quick_tag_name(raw_tag) else {
                    continue;
                };
                if !deduped
                    .iter()
                    .any(|existing| existing.eq_ignore_ascii_case(&norm_tag))
                {
                    deduped.push(norm_tag);
                }
            }
            if !deduped.is_empty() {
                site_pinned_quick_tags.insert(key.to_string(), deduped);
            }
        }

        Self {
            feature_shortcuts,
            show_quick_categories: self.show_quick_categories,
            max_quick_categories,
            show_quick_tags: self.show_quick_tags,
            max_quick_tags,
            show_all_drawer_button: self.show_all_drawer_button,
            site_pinned_quick_tags,
        }
    }
}

/// 持久化桌面端偏好设置。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppSettings {
    pub dark_mode: bool,
    pub theme_mode: Option<ThemeModePreference>,
    pub pure_black_dark: bool,
    pub theme_skin: ThemeSkin,
    pub mojian_accent: MojianAccent,
    pub font_preset: FontPreset,
    pub custom_font_family: String,
    pub font_scale_percent: u16,
    pub body_font_scale_percent: u16,
    pub show_reading_rail: bool,
    #[serde(default = "default_show_titlebar_score_pill")]
    pub show_titlebar_score_pill: bool,
    pub minimize_to_tray: bool,
    pub remember_tabs: bool,
    pub compact_card_density: bool,
    pub card_title_font_size: u8,
    pub show_topic_avatar: bool,
    pub show_topic_author_name: bool,
    pub show_topic_created_time: bool,
    pub show_topic_tags: bool,
    pub show_topic_category: bool,
    pub show_topic_stats_replies: bool,
    pub show_topic_stats_likes: bool,
    pub show_topic_stats_views: bool,
    pub show_topic_excerpt: bool,
    pub auto_jump_last_read: bool,
    pub docked_composer: bool,
    pub composer_auto_save_draft: bool,
    pub display_pangu_spacing: bool,
    pub open_external_links_in_webview: bool,
    pub auto_fetch_topic_updates: bool,
    pub show_filtered_notice: bool,
    pub clipboard_link_detection: bool,
    pub clear_cache_on_exit: bool,
    #[serde(default = "default_media_cache_max_mb")]
    pub media_cache_max_mb: u32,
    pub anonymous_share_links: bool,
    pub auto_report_read_timings: bool,
    pub windows_toast_enabled: bool,
    pub windows_toast_for_notifications: bool,
    pub windows_toast_for_chat: bool,
    pub blocked_keywords: Vec<String>,
    pub blocked_usernames: Vec<String>,
    pub proxy_enabled: bool,
    pub proxy_url: String,
    pub doh: DohSettings,
    pub auto_cf_verify: bool,
    pub auto_load_on_startup: bool,
    pub ai_drawer_auto_hide_reading_rail: bool,
    pub ai_assistant: AiAssistantSettings,
    pub update_check_on_startup: bool,
    pub update_repo: String,
    pub update_mirror_prefix: String,
    pub network_max_concurrent: u32,
    pub network_max_per_window: u32,
    pub network_window_seconds: u32,
    pub log_level: LogLevelPreference,
    pub pinned_quick_category_ids: Option<Vec<u32>>,
    pub active_site: ForumSite,
    pub site_pinned_quick_category_ids: BTreeMap<String, Vec<u32>>,
    pub rail: RailSettings,
    pub shortcut_search: String,
    pub shortcut_refresh: String,
    pub shortcut_new_topic: String,
    pub shortcut_reply: String,
    pub shortcut_next_topic: String,
    pub shortcut_prev_topic: String,
    pub shortcut_close_tab: String,
    pub shortcut_open_settings: String,
    pub shortcut_toggle_rail: String,
    pub shortcut_pin_tab: String,
    pub shortcut_scroll_top: String,
    pub shortcut_scroll_bottom: String,
    pub shortcut_like_topic: String,
    pub shortcut_bookmark_topic: String,
    pub shortcut_toggle_theme: String,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            dark_mode: false,
            theme_mode: None,
            pure_black_dark: false,
            theme_skin: ThemeSkin::Claude,
            mojian_accent: MojianAccent::Cinnabar,
            font_preset: FontPreset::WenkaiScreen,
            custom_font_family: String::new(),
            font_scale_percent: 100,
            body_font_scale_percent: 100,
            show_reading_rail: true,
            show_titlebar_score_pill: true,
            minimize_to_tray: false,
            remember_tabs: true,
            compact_card_density: true,
            card_title_font_size: 15,
            show_topic_avatar: true,
            show_topic_author_name: true,
            show_topic_created_time: true,
            show_topic_tags: true,
            show_topic_category: true,
            show_topic_stats_replies: true,
            show_topic_stats_likes: true,
            show_topic_stats_views: true,
            show_topic_excerpt: false,
            auto_jump_last_read: true,
            docked_composer: true,
            composer_auto_save_draft: true,
            display_pangu_spacing: false,
            open_external_links_in_webview: false,
            auto_fetch_topic_updates: true,
            show_filtered_notice: true,
            clipboard_link_detection: true,
            clear_cache_on_exit: false,
            media_cache_max_mb: default_media_cache_max_mb(),
            anonymous_share_links: false,
            auto_report_read_timings: true,
            windows_toast_enabled: true,
            windows_toast_for_notifications: true,
            windows_toast_for_chat: true,
            blocked_keywords: Vec::new(),
            blocked_usernames: Vec::new(),
            proxy_enabled: false,
            proxy_url: String::new(),
            doh: DohSettings::default(),
            auto_cf_verify: true,
            auto_load_on_startup: false,
            ai_drawer_auto_hide_reading_rail: false,
            ai_assistant: AiAssistantSettings::default(),
            update_check_on_startup: true,
            update_repo: "liansishen/linuxdo-desktop".to_string(),
            update_mirror_prefix: String::new(),
            network_max_concurrent: 3,
            network_max_per_window: 6,
            network_window_seconds: 3,
            log_level: LogLevelPreference::Info,
            pinned_quick_category_ids: None,
            active_site: ForumSite::LinuxDo,
            site_pinned_quick_category_ids: BTreeMap::new(),
            rail: RailSettings::default(),
            shortcut_search: "Ctrl+F".to_string(),
            shortcut_refresh: "Ctrl+R".to_string(),
            shortcut_new_topic: "Ctrl+N".to_string(),
            shortcut_reply: "R".to_string(),
            shortcut_next_topic: "J".to_string(),
            shortcut_prev_topic: "K".to_string(),
            shortcut_close_tab: "Ctrl+W".to_string(),
            shortcut_open_settings: "Ctrl+,".to_string(),
            shortcut_toggle_rail: "Ctrl+B".to_string(),
            shortcut_pin_tab: "Ctrl+Shift+P".to_string(),
            shortcut_scroll_top: "G".to_string(),
            shortcut_scroll_bottom: "Shift+G".to_string(),
            shortcut_like_topic: "L".to_string(),
            shortcut_bookmark_topic: "B".to_string(),
            shortcut_toggle_theme: "Ctrl+Shift+T".to_string(),
        }
    }
}

/// 导出配置备份包版本号。
pub const SETTINGS_BACKUP_VERSION: u32 = 1;

/// 设置导入/导出 JSON 信封。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SettingsBackupEnvelope {
    pub version: u32,
    pub exported_at_utc: String,
    pub settings: AppSettings,
}

impl AppSettings {
    /// 返回生效的主题模式偏好；若旧版配置尚未写入 `theme_mode`，自动依据 `dark_mode` 迁移。
    pub fn effective_theme_mode(&self) -> ThemeModePreference {
        self.theme_mode.unwrap_or(if self.dark_mode {
            ThemeModePreference::Dark
        } else {
            ThemeModePreference::Light
        })
    }

    /// 规范化所有数值范围与列表空白项。
    pub fn normalized(&self) -> Self {
        let mut out = self.clone();
        out.font_scale_percent = out.font_scale_percent.clamp(80, 150);
        out.body_font_scale_percent = out.body_font_scale_percent.clamp(80, 150);
        out.card_title_font_size = out.card_title_font_size.clamp(13, 18);
        out.ai_assistant.temperature_x100 = out.ai_assistant.temperature_x100.clamp(0, 200);
        out.ai_assistant.max_tokens = out.ai_assistant.max_tokens.clamp(256, 16384);
        out.ai_assistant.base_url = out.ai_assistant.base_url.trim().trim_end_matches('/').to_string();
        if out.ai_assistant.base_url.is_empty() {
            out.ai_assistant.base_url = out.ai_assistant.provider.default_base_url().to_string();
        }
        out.ai_assistant.model = out.ai_assistant.model.trim().to_string();
        if out.ai_assistant.model.is_empty() {
            out.ai_assistant.model = out.ai_assistant.provider.default_model().to_string();
        }
        out.ai_assistant.system_prompt = out.ai_assistant.system_prompt.trim().to_string();
        if out.ai_assistant.system_prompt.is_empty() {
            out.ai_assistant.system_prompt = AiAssistantSettings::default().system_prompt;
        }
        out.update_repo = out.update_repo.trim().to_string();
        if out.update_repo.is_empty() {
            out.update_repo = "liansishen/linuxdo-desktop".to_string();
        }
        out.update_mirror_prefix = out.update_mirror_prefix.trim().to_string();
        out.network_max_concurrent = out.network_max_concurrent.clamp(1, 10);
        out.network_max_per_window = out.network_max_per_window.clamp(2, 30);
        out.network_window_seconds = out.network_window_seconds.clamp(1, 10);
        out.media_cache_max_mb = out.media_cache_max_mb.clamp(50, 2048);
        out.custom_font_family = out.custom_font_family.trim().to_string();
        out.proxy_url = out.proxy_url.trim().to_string();
        out.doh = out.doh.normalized();
        out.blocked_keywords = out
            .blocked_keywords
            .iter()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        out.blocked_usernames = out
            .blocked_usernames
            .iter()
            .map(|s| s.trim().trim_start_matches('@').to_string())
            .filter(|s| !s.is_empty())
            .collect();
        if let Some(ids) = out.pinned_quick_category_ids.as_mut() {
            let mut deduped = Vec::with_capacity(ids.len());
            for id in ids.iter().copied() {
                if id > 0 && !deduped.contains(&id) {
                    deduped.push(id);
                }
            }
            *ids = deduped;
        }
        for ids in out.site_pinned_quick_category_ids.values_mut() {
            let mut deduped = Vec::with_capacity(ids.len());
            for id in ids.iter().copied() {
                if id > 0 && !deduped.contains(&id) {
                    deduped.push(id);
                }
            }
            *ids = deduped;
        }
        out.rail = out.rail.normalized();

        let defaults = Self::default();
        let pairs: [(&mut String, String); 15] = [
            (&mut out.shortcut_search, defaults.shortcut_search),
            (&mut out.shortcut_refresh, defaults.shortcut_refresh),
            (&mut out.shortcut_new_topic, defaults.shortcut_new_topic),
            (&mut out.shortcut_reply, defaults.shortcut_reply),
            (&mut out.shortcut_next_topic, defaults.shortcut_next_topic),
            (&mut out.shortcut_prev_topic, defaults.shortcut_prev_topic),
            (&mut out.shortcut_close_tab, defaults.shortcut_close_tab),
            (&mut out.shortcut_open_settings, defaults.shortcut_open_settings),
            (&mut out.shortcut_toggle_rail, defaults.shortcut_toggle_rail),
            (&mut out.shortcut_pin_tab, defaults.shortcut_pin_tab),
            (&mut out.shortcut_scroll_top, defaults.shortcut_scroll_top),
            (&mut out.shortcut_scroll_bottom, defaults.shortcut_scroll_bottom),
            (&mut out.shortcut_like_topic, defaults.shortcut_like_topic),
            (&mut out.shortcut_bookmark_topic, defaults.shortcut_bookmark_topic),
            (&mut out.shortcut_toggle_theme, defaults.shortcut_toggle_theme),
        ];
        for (target, fallback) in pairs {
            if target.trim().is_empty() {
                *target = fallback;
            }
        }
        // 历史版本默认使用 Ctrl+K 打开命令面板；命令面板移除后自动迁移为 Ctrl+F。
        if out.shortcut_search.trim().eq_ignore_ascii_case("Ctrl+K") {
            out.shortcut_search = "Ctrl+F".to_string();
        }
        out
    }

    /// 如果代理已启用且配置了地址，返回规范化的代理 URL。
    pub fn active_proxy_url(&self) -> Option<&str> {
        if !self.proxy_enabled {
            return None;
        }
        let url = self.proxy_url.trim();
        if url.is_empty() { None } else { Some(url) }
    }

    /// 读取指定站点的左侧置顶快捷板块 ID 列表（兼容 LINUX DO 历史字段）。
    pub fn pinned_quick_categories_for_site(&self, site: ForumSite) -> Option<Vec<u32>> {
        if site.is_linux_do() {
            self.pinned_quick_category_ids.clone()
        } else {
            self.site_pinned_quick_category_ids.get(site.id()).cloned()
        }
    }

    /// 更新指定站点的左侧置顶快捷板块 ID 列表（传 `None` 时恢复该站点默认快捷列表）。
    pub fn set_pinned_quick_categories_for_site(
        &mut self,
        site: ForumSite,
        ids: Option<Vec<u32>>,
    ) {
        if site.is_linux_do() {
            self.pinned_quick_category_ids = ids;
        } else {
            match ids {
                Some(list) => {
                    self.site_pinned_quick_category_ids
                        .insert(site.id().to_string(), list);
                }
                None => {
                    self.site_pinned_quick_category_ids.remove(site.id());
                }
            }
        }
    }

    /// 读取指定站点的左侧置顶快捷标签有序列表。
    pub fn pinned_quick_tags_for_site(&self, site: ForumSite) -> Vec<String> {
        self.rail
            .site_pinned_quick_tags
            .get(site.id())
            .cloned()
            .unwrap_or_default()
    }

    /// 更新指定站点的左侧置顶快捷标签列表（自动清洗前导 `#` 与去重保序）。
    pub fn set_pinned_quick_tags_for_site(&mut self, site: ForumSite, tags: Vec<String>) {
        let mut deduped: Vec<String> = Vec::with_capacity(tags.len());
        for raw in tags {
            let Some(norm) = normalize_quick_tag_name(&raw) else {
                continue;
            };
            if !deduped
                .iter()
                .any(|existing| existing.eq_ignore_ascii_case(&norm))
            {
                deduped.push(norm);
            }
        }
        if deduped.is_empty() {
            self.rail.site_pinned_quick_tags.remove(site.id());
        } else {
            self.rail
                .site_pinned_quick_tags
                .insert(site.id().to_string(), deduped);
        }
    }
}

/// 将当前设置序列化为带版本信封的格式化 JSON。
pub fn export_settings_backup_json(settings: &AppSettings) -> Result<String> {
    let envelope = SettingsBackupEnvelope {
        version: SETTINGS_BACKUP_VERSION,
        exported_at_utc: chrono::Utc::now().to_rfc3339(),
        settings: settings.normalized(),
    };
    Ok(serde_json::to_string_pretty(&envelope)?)
}

/// 从备份 JSON 导入设置（同时兼容带 `SettingsBackupEnvelope` 信封格式和裸 `AppSettings` JSON）。
pub fn import_settings_backup_json(raw: &str) -> Result<AppSettings> {
    let trimmed = raw.trim();
    if let Ok(envelope) = serde_json::from_str::<SettingsBackupEnvelope>(trimmed) {
        return Ok(envelope.settings.normalized());
    }
    let direct: AppSettings = serde_json::from_str(trimmed)?;
    Ok(direct.normalized())
}

#[cfg(test)]
mod extended_settings_tests {
    use super::{
        AppSettings, CLOUDFLARE_ECH_QUERY_NAME, DohRunMode, DohServerConfig, DohSettings,
        EchDnsPolicyConfig, IpFamilyPreference, LogLevelPreference, ThemeModePreference,
        export_settings_backup_json, import_settings_backup_json,
    };

    #[test]
    fn missing_fields_fall_back_to_sensible_defaults() {
        let minimal = r#"{"dark_mode":true,"font_scale_percent":220,"card_title_font_size":99}"#;
        let parsed: AppSettings = serde_json::from_str(minimal).expect("反序列化最小 JSON");
        let norm = parsed.normalized();
        assert!(norm.dark_mode);
        assert_eq!(norm.effective_theme_mode(), ThemeModePreference::Dark);
        assert_eq!(norm.font_scale_percent, 150);
        assert_eq!(norm.body_font_scale_percent, 100);
        assert_eq!(norm.card_title_font_size, 18);
        assert!(norm.auto_jump_last_read);
        assert!(norm.docked_composer);
        assert!(norm.composer_auto_save_draft);
        assert_eq!(norm.network_max_concurrent, 3);
        assert_eq!(norm.network_max_per_window, 6);
        assert_eq!(norm.network_window_seconds, 3);
        assert_eq!(norm.log_level, LogLevelPreference::Info);
        assert_eq!(norm.doh.mode, DohRunMode::Off);
        assert_eq!(norm.doh.selected_server_url, "https://doh.pub/dns-query");
        assert_eq!(norm.doh.ip_family, IpFamilyPreference::Auto);
        assert!(norm.doh.ech_dns_policy.enabled);
        assert!(norm.doh.cf_select_enabled);
        assert!(norm.windows_toast_enabled);
        assert!(!norm.auto_load_on_startup);
        assert!(!norm.ai_drawer_auto_hide_reading_rail);
        assert!(norm.auto_fetch_topic_updates);
        assert!(norm.clipboard_link_detection);
        assert!(!norm.display_pangu_spacing);
        assert_eq!(norm.shortcut_search, "Ctrl+F");
        assert_eq!(norm.shortcut_toggle_rail, "Ctrl+B");
        assert_eq!(norm.shortcut_scroll_bottom, "Shift+G");
    }

    #[test]
    fn backup_export_and_import_round_trip() {
        let original = AppSettings {
            dark_mode: true,
            theme_mode: Some(ThemeModePreference::System),
            pure_black_dark: true,
            custom_font_family: "  JetBrains Mono ".to_string(),
            body_font_scale_percent: 60,
            card_title_font_size: 8,
            blocked_keywords: vec![" 广告 ".to_string(), "".to_string()],
            blocked_usernames: vec!["@spammer".to_string()],
            proxy_enabled: true,
            proxy_url: " socks5://127.0.0.1:1080 ".to_string(),
            log_level: LogLevelPreference::Debug,
            ..Default::default()
        };
        let exported = export_settings_backup_json(&original).expect("导出配置");
        let imported = import_settings_backup_json(&exported).expect("导入配置");
        assert_eq!(imported.effective_theme_mode(), ThemeModePreference::System);
        assert!(imported.pure_black_dark);
        assert_eq!(imported.card_title_font_size, 13);
        assert_eq!(imported.custom_font_family, "JetBrains Mono");
        assert_eq!(imported.body_font_scale_percent, 80);
        assert_eq!(imported.blocked_keywords, vec!["广告"]);
        assert_eq!(imported.log_level, LogLevelPreference::Debug);

        let warn_parsed = serde_json::from_str::<AppSettings>(r#"{"log_level":"warn"}"#)
            .expect("反序列化 snake_case 日志等级")
            .normalized();
        assert_eq!(warn_parsed.log_level, LogLevelPreference::Warn);

        let legacy_migrated = serde_json::from_str::<AppSettings>(
            r#"{"smooth_scroll_enabled":true,"smooth_scroll_damping_percent":99,"shortcut_search":"Ctrl+K"}"#,
        )
        .expect("兼容旧版平滑滚动与 Ctrl+K 配置 JSON")
        .normalized();
        assert_eq!(legacy_migrated.shortcut_search, "Ctrl+F");
        assert!(!legacy_migrated.ai_drawer_auto_hide_reading_rail);
        assert_eq!(legacy_migrated.media_cache_max_mb, 300);

        let too_small_cache = AppSettings {
            media_cache_max_mb: 10,
            ..Default::default()
        }
        .normalized();
        assert_eq!(too_small_cache.media_cache_max_mb, 50);
        let too_large_cache = AppSettings {
            media_cache_max_mb: 9999,
            ..Default::default()
        }
        .normalized();
        assert_eq!(too_large_cache.media_cache_max_mb, 2048);

        assert_eq!(imported.blocked_usernames, vec!["spammer"]);
        assert_eq!(imported.active_proxy_url(), Some("socks5://127.0.0.1:1080"));
    }

    #[test]
    fn doh_settings_normalization_and_ech_policy_match_correctly() {
        let policy = EchDnsPolicyConfig {
            enabled: true,
            custom_domains: vec![
                " Example.COM. ".into(),
                "bad/path.com".into(),
                "127.0.0.1".into(),
                "cdn.linux.do".into(),
                "EXAMPLE.com".into(),
            ],
        }
        .normalized();
        assert_eq!(policy.custom_domains, vec!["example.com"]);
        assert_eq!(policy.query_name("CDN.EXAMPLE.COM."), CLOUDFLARE_ECH_QUERY_NAME);
        assert_eq!(policy.query_name("cdn.idcflare.com"), CLOUDFLARE_ECH_QUERY_NAME);
        assert_eq!(policy.query_name("notexample.com"), "notexample.com");
        assert_eq!(
            policy.query_name("example.com.evil.net"),
            "example.com.evil.net"
        );

        let mut disabled_policy = policy.clone();
        disabled_policy.enabled = false;
        assert_eq!(disabled_policy.query_name("linux.do"), "linux.do");
        assert_eq!(disabled_policy.query_name("cdn.example.com"), "cdn.example.com");

        let dirty = DohSettings {
            mode: DohRunMode::DohEchGateway,
            selected_server_url: "https://missing.example/dns-query".to_string(),
            ech_server_url: Some("https://missing.example/ech".to_string()),
            custom_servers: vec![
                DohServerConfig {
                    name: "无效 HTTP".to_string(),
                    url: "http://1.1.1.1/dns-query".to_string(),
                    bootstrap_ips: vec!["1.1.1.1".to_string()],
                },
                DohServerConfig {
                    name: "  自建 DoH ".to_string(),
                    url: "https://dns.myhost.example/dns-query".to_string(),
                    bootstrap_ips: vec!["bad-ip".to_string(), "1.1.1.1".to_string(), "1.1.1.1".to_string()],
                },
            ],
            ip_family: IpFamilyPreference::PreferV6,
            ech_dns_policy: policy,
            cf_select_enabled: true,
            custom_nodes: vec![
                "[2606:4700:0000:0000:0000:0000:6815:0001]:443".to_string(),
                "104.21.1.2:443".to_string(),
                "bad.example:8443".to_string(),
                "cf.090227.xyz".to_string(),
                "CF.090227.XYZ.".to_string(),
                "1.1.1.1".to_string(),
                "1.0.0.1".to_string(),
                "8.8.8.8".to_string(),
                "8.8.4.4".to_string(),
                "9.9.9.9".to_string(),
                "149.112.112.112".to_string(),
            ],
        }
        .normalized();

        assert_eq!(dirty.mode, DohRunMode::DohEchGateway);
        assert_eq!(dirty.selected_server_url, "https://doh.pub/dns-query");
        assert_eq!(dirty.ech_server_url, None);
        assert_eq!(dirty.custom_servers.len(), 1);
        assert_eq!(dirty.custom_servers[0].bootstrap_ips, vec!["1.1.1.1"]);
        assert_eq!(dirty.custom_nodes.len(), 8);
        assert_eq!(dirty.custom_nodes[0], "2606:4700::6815:1");
        assert_eq!(dirty.custom_nodes[1], "104.21.1.2");
        assert_eq!(dirty.custom_nodes[2], "cf.090227.xyz");
    }
}

/// 从指定路径读取设置；文件不存在时返回默认值。
pub fn load_settings_from(path: &Path) -> Result<AppSettings> {
    if !path.exists() {
        return Ok(AppSettings::default());
    }
    let raw = fs::read_to_string(path)
        .with_context(|| format!("读取配置文件失败: {}", path.display()))?;
    let parsed: AppSettings = serde_json::from_str(&raw)
        .with_context(|| format!("解析配置文件失败: {}", path.display()))?;
    Ok(parsed.normalized())
}

/// 将设置原子写入指定路径（供不持共享用户存储租约的隔离单元测试使用）。
pub fn save_settings_to(path: &Path, settings: &AppSettings) -> Result<()> {
    let normalized = settings.normalized();
    let json = serde_json::to_string_pretty(&normalized).context("序列化桌面偏好设置失败")?;
    atomic_write_file_same_dir(path, json.as_bytes())
}

/// 在已持有效共享写许可与用户级短事务锁的前提下，原子写入指定配置路径。
pub fn save_settings_to_with_permit(
    path: &Path,
    settings: &AppSettings,
    permit: &WritePermit<'_>,
) -> Result<()> {
    permit.with_tx_lock(|| save_settings_to(path, settings))
}

/// 从默认路径读取偏好设置。
pub fn load_settings() -> Result<AppSettings> {
    load_settings_from(&settings_file_path())
}

/// 在已持有效写许可与短事务锁前提下，将设置原子保存到租约所属稳定根目录。
pub fn save_settings_with_permit(
    settings: &AppSettings,
    permit: &WritePermit<'_>,
) -> Result<()> {
    let path = permit.root().join("settings.json");
    save_settings_to_with_permit(&path, settings, permit)
}

/// 兼容旧接口：保存偏好设置到默认路径（Batch 2 迁至 `save_settings_with_permit`）。
pub fn save_settings(settings: &AppSettings) -> Result<()> {
    save_settings_to(&settings_file_path(), settings)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_roundtrip_preserves_values_and_clamps_scale() {
        let dir = std::env::temp_dir().join(format!("linuxdo_settings_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let path = dir.join("settings.json");

        assert_eq!(load_settings_from(&path).unwrap(), AppSettings::default());

        let custom = AppSettings {
            dark_mode: true,
            font_preset: FontPreset::YaHei,
            font_scale_percent: 115,
            show_reading_rail: false,
            minimize_to_tray: true,
            remember_tabs: false,
            ..Default::default()
        };
        save_settings_to(&path, &custom).unwrap();
        let reloaded = load_settings_from(&path).unwrap();
        assert_eq!(reloaded, custom);

        let dirty = AppSettings {
            ai_assistant: AiAssistantSettings {
                provider: AiProviderKind::Anthropic,
                base_url: " https://api.anthropic.com/ ".to_string(),
                model: "   ".to_string(),
                system_prompt: String::new(),
                temperature_x100: 250,
                max_tokens: 100,
            },
            theme_skin: ThemeSkin::Mojian,
            mojian_accent: MojianAccent::Indigo,
            update_repo: "  ".to_string(),
            update_mirror_prefix: " https://ghfast.top ".to_string(),
            ..Default::default()
        }
        .normalized();
        assert_eq!(dirty.ai_assistant.base_url, "https://api.anthropic.com");
        assert_eq!(dirty.ai_assistant.model, "claude-3-7-sonnet-latest");
        assert_eq!(dirty.ai_assistant.temperature_x100, 200);
        assert_eq!(dirty.ai_assistant.max_tokens, 256);
        assert_eq!(dirty.theme_skin, ThemeSkin::Mojian);
        assert_eq!(dirty.mojian_accent, MojianAccent::Indigo);
        assert_eq!(dirty.update_repo, "liansishen/linuxdo-desktop");
        assert_eq!(dirty.update_mirror_prefix, "https://ghfast.top");

        // 校验缺失新字段的历史 JSON 反序列化兼容默认开启顶栏积分胶囊与默认左侧栏设置
        let legacy_json = r#"{"dark_mode":false,"font_scale_percent":100}"#;
        let legacy_parsed: AppSettings = serde_json::from_str(legacy_json).unwrap();
        assert!(legacy_parsed.show_titlebar_score_pill);
        assert!(legacy_parsed.rail.show_quick_categories);
        assert!(legacy_parsed.rail.show_quick_tags);
        assert!(legacy_parsed.rail.show_all_drawer_button);
        assert_eq!(
            legacy_parsed.rail.max_quick_categories,
            DEFAULT_RAIL_MAX_QUICK_CATEGORIES
        );
        assert_eq!(
            legacy_parsed.rail.max_quick_tags,
            DEFAULT_RAIL_MAX_QUICK_TAGS
        );
        let default_ids: Vec<(&str, bool)> = legacy_parsed
            .rail
            .feature_shortcuts
            .iter()
            .map(|i| (i.id.as_str(), i.visible))
            .collect();
        assert_eq!(
            default_ids,
            vec![
                ("new_topic", true),
                ("downloads", false),
                ("chat", false),
                ("bookmarks", true),
                ("read_later", false),
            ]
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn rail_settings_normalization_preserves_unknown_ids_caps_limits_and_dedups_tags() {
        let mut s = AppSettings::default();
        s.rail.feature_shortcuts = vec![
            RailShortcutItemConfig {
                id: "   ".to_string(),
                visible: true,
            },
            RailShortcutItemConfig {
                id: " bookmarks ".to_string(),
                visible: false,
            },
            RailShortcutItemConfig {
                id: "micro_apps".to_string(),
                visible: true,
            },
            RailShortcutItemConfig {
                id: "bookmarks".to_string(),
                visible: true,
            },
        ];
        s.rail.max_quick_categories = 99;
        s.rail.max_quick_tags = 99;
        s.set_pinned_quick_tags_for_site(
            ForumSite::LinuxDo,
            vec![
                "##Rust".to_string(),
                " ".to_string(),
                "rust".to_string(),
                "#AI工具 ".to_string(),
            ],
        );
        s.set_pinned_quick_tags_for_site(ForumSite::IdcFlare, vec!["#IDC".to_string()]);

        let norm = s.normalized();
        assert_eq!(
            norm.rail.feature_shortcuts,
            vec![
                RailShortcutItemConfig {
                    id: "bookmarks".to_string(),
                    visible: false,
                },
                RailShortcutItemConfig {
                    id: "micro_apps".to_string(),
                    visible: true,
                },
            ]
        );
        assert_eq!(norm.rail.max_quick_categories, MAX_RAIL_QUICK_CATEGORIES_CAP);
        assert_eq!(norm.rail.max_quick_tags, MAX_RAIL_QUICK_TAGS_CAP);
        assert_eq!(
            norm.pinned_quick_tags_for_site(ForumSite::LinuxDo),
            vec!["Rust".to_string(), "AI工具".to_string()]
        );
        assert_eq!(
            norm.pinned_quick_tags_for_site(ForumSite::IdcFlare),
            vec!["IDC".to_string()]
        );

        // 0 代表不限制展示个数，必须被保留
        let mut unlimited = AppSettings::default();
        unlimited.rail.max_quick_categories = 0;
        unlimited.rail.max_quick_tags = 0;
        let unlimited_norm = unlimited.normalized();
        assert_eq!(unlimited_norm.rail.max_quick_categories, 0);
        assert_eq!(unlimited_norm.rail.max_quick_tags, 0);

        // 验证导入/导出往返保留 rail 配置
        let exported = export_settings_backup_json(&norm).unwrap();
        let imported = import_settings_backup_json(&exported).unwrap();
        assert_eq!(imported.rail, norm.rail);
    }
}
