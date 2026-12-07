//! 真实 Discourse REST API 数据模型与容错反序列化实现。

use std::collections::{BTreeMap, HashMap};

use serde::{Deserialize, Serialize};

/// 允许服务端显式返回 `null` 时按类型默认值（如 `false`、`0`、空字符串或空列表）反序列化。
fn deserialize_null_default<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    T: Default + Deserialize<'de>,
    D: serde::Deserializer<'de>,
{
    Ok(Option::<T>::deserialize(deserializer)?.unwrap_or_default())
}

fn deserialize_null_post_type<'de, D>(deserializer: D) -> Result<u32, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Ok(Option::<u32>::deserialize(deserializer)?.unwrap_or_else(default_post_type))
}

fn deserialize_optional_u32<'de, D>(deserializer: D) -> Result<Option<u32>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let val: Option<serde_json::Value> = Option::deserialize(deserializer)?;
    let Some(v) = val else {
        return Ok(None);
    };
    match v {
        serde_json::Value::Number(n) => Ok(n.as_u64().and_then(|x| u32::try_from(x).ok())),
        serde_json::Value::String(s) => Ok(s.trim().parse::<u32>().ok()),
        _ => Ok(None),
    }
}

fn deserialize_null_duration_minutes<'de, D>(deserializer: D) -> Result<u32, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let val: Option<serde_json::Value> = Option::deserialize(deserializer)?;
    let Some(v) = val else {
        return Ok(0);
    };
    match v {
        serde_json::Value::Number(n) => {
            if let Some(u) = n.as_u64() {
                Ok(u32::try_from(u).unwrap_or(u32::MAX))
            } else if let Some(f) = n.as_f64().filter(|f| f.is_finite() && *f >= 0.0) {
                Ok(f.round() as u32)
            } else {
                Ok(0)
            }
        }
        serde_json::Value::String(s) => Ok(s.trim().parse::<u32>().unwrap_or(0)),
        _ => Ok(0),
    }
}

fn deserialize_u32_or_bool<'de, D>(deserializer: D) -> Result<u32, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let val: Option<serde_json::Value> = Option::deserialize(deserializer)?;
    let Some(v) = val else {
        return Ok(0);
    };
    match v {
        serde_json::Value::Bool(b) => Ok(u32::from(b)),
        serde_json::Value::Number(n) => Ok(n
            .as_u64()
            .and_then(|x| u32::try_from(x).ok())
            .unwrap_or(0)),
        serde_json::Value::String(s) => Ok(s.trim().parse::<u32>().unwrap_or(0)),
        _ => Ok(0),
    }
}

fn default_true() -> bool {
    true
}

fn deserialize_optional_u64<'de, D>(deserializer: D) -> Result<Option<u64>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let val: Option<serde_json::Value> = Option::deserialize(deserializer)?;
    let Some(v) = val else {
        return Ok(None);
    };
    match v {
        serde_json::Value::Number(n) => Ok(n.as_u64()),
        serde_json::Value::String(s) => Ok(s.trim().parse::<u64>().ok()),
        _ => Ok(None),
    }
}

fn deserialize_null_cat_color<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Ok(Option::<String>::deserialize(deserializer)?.unwrap_or_else(default_cat_color))
}

fn deserialize_null_required_tag_min<'de, D>(deserializer: D) -> Result<u32, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Ok(Option::<u32>::deserialize(deserializer)?
        .unwrap_or_else(default_required_tag_group_min_count)
        .max(1))
}

fn deserialize_null_polls_votes<'de, D>(
    deserializer: D,
) -> Result<HashMap<String, Vec<String>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let raw: Option<HashMap<String, Option<Vec<Option<String>>>>> =
        Option::deserialize(deserializer)?;
    let mut out = HashMap::new();
    if let Some(map) = raw {
        for (k, v_opt) in map {
            if let Some(vec) = v_opt {
                let cleaned: Vec<String> = vec.into_iter().flatten().collect();
                if !cleaned.is_empty() {
                    out.insert(k, cleaned);
                }
            }
        }
    }
    Ok(out)
}

/// 话题频道过滤器类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TopicFeedFilter {
    Latest,
    Top,
    New,
    Unread,
    Following,
}

impl TopicFeedFilter {
    /// 返回对应 Discourse API 路径段。
    pub fn as_path_segment(self) -> &'static str {
        match self {
            Self::Latest => "latest",
            Self::Top => "top",
            Self::New => "new",
            Self::Unread => "unread",
            Self::Following => "follow",
        }
    }

    /// 返回面向界面展示的中文频道名称。
    pub fn display_name(self) -> &'static str {
        match self {
            Self::Latest => "最新",
            Self::Top => "热门",
            Self::New => "新帖",
            Self::Unread => "未读",
            Self::Following => "关注动态",
        }
    }
}

/// Top 榜单统计周期。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum TopPeriod {
    Daily,
    Weekly,
    Monthly,
    Quarterly,
    Yearly,
    All,
}

impl TopPeriod {
    pub const ALL: [TopPeriod; 6] = [
        Self::Daily,
        Self::Weekly,
        Self::Monthly,
        Self::Quarterly,
        Self::Yearly,
        Self::All,
    ];

    /// 返回传给 `/top.json?period=...` 的参数值。
    pub fn as_api_param(self) -> &'static str {
        match self {
            Self::Daily => "daily",
            Self::Weekly => "weekly",
            Self::Monthly => "monthly",
            Self::Quarterly => "quarterly",
            Self::Yearly => "yearly",
            Self::All => "all",
        }
    }

    /// 返回面向界面的中文周期标签。
    pub fn display_name(self) -> &'static str {
        match self {
            Self::Daily => "今日",
            Self::Weekly => "本周",
            Self::Monthly => "本月",
            Self::Quarterly => "本季",
            Self::Yearly => "今年",
            Self::All => "全部",
        }
    }
}

fn deserialize_optional_tag_id<'de, D>(deserializer: D) -> Result<Option<u64>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let val = Option::<serde_json::Value>::deserialize(deserializer)?;
    Ok(val.and_then(|v| v.as_u64()))
}

/// 兼容新旧 Discourse 标签格式的联合反序列化结构。
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(untagged)]
pub enum RawTag {
    Name(String),
    Object {
        #[serde(default, deserialize_with = "deserialize_optional_tag_id")]
        id: Option<u64>,
        #[serde(default)]
        slug: Option<String>,
        #[serde(default)]
        name: String,
    },
}

/// 站点热门标签及分类标签白名单条目的结构化身份（保留稳定数字 ID、规范 slug 与展示名称）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SiteTopTag {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slug: Option<String>,
    pub name: String,
}

impl SiteTopTag {
    pub fn from_name(name: impl Into<String>) -> Self {
        Self {
            id: None,
            slug: None,
            name: name.into(),
        }
    }

    pub fn display_name(&self) -> &str {
        let trimmed = self.name.trim();
        if !trimmed.is_empty() {
            trimmed
        } else {
            self.canonical_slug().unwrap_or("")
        }
    }

    pub fn canonical_slug(&self) -> Option<&str> {
        self.slug
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
    }

    pub fn storage_key(&self) -> &str {
        self.canonical_slug().unwrap_or_else(|| self.display_name())
    }

    pub fn matches_tag(&self, other: &Self) -> bool {
        if let (Some(a), Some(b)) = (self.id, other.id) {
            return a == b;
        }
        if let (Some(sa), Some(sb)) = (self.canonical_slug(), other.canonical_slug())
            && sa.eq_ignore_ascii_case(sb)
        {
            return true;
        }
        let da = self.display_name();
        let db = other.display_name();
        (!da.is_empty()
            && ((!db.is_empty() && da.eq_ignore_ascii_case(db))
                || other
                    .canonical_slug()
                    .is_some_and(|sb| da.eq_ignore_ascii_case(sb))))
            || (!db.is_empty()
                && self
                    .canonical_slug()
                    .is_some_and(|sa| sa.eq_ignore_ascii_case(db)))
    }
}

impl RawTag {
    pub fn into_name(self) -> String {
        match self {
            Self::Name(s) => s,
            Self::Object { name, slug, .. } => {
                if !name.trim().is_empty() {
                    name
                } else {
                    slug.unwrap_or_default()
                }
            }
        }
    }

    pub fn into_top_tag(self) -> Option<SiteTopTag> {
        match self {
            Self::Name(s) => {
                let clean = s.trim().to_string();
                (!clean.is_empty()).then(|| SiteTopTag::from_name(clean))
            }
            Self::Object { id, slug, name } => {
                let clean_slug = slug
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty());
                let clean_name = name.trim().to_string();
                let final_name = if !clean_name.is_empty() {
                    clean_name
                } else if let Some(ref s) = clean_slug {
                    s.clone()
                } else {
                    return None;
                };
                Some(SiteTopTag {
                    id,
                    slug: clean_slug,
                    name: final_name,
                })
            }
        }
    }
}

/// 当前登录用户概要信息。
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct CurrentUser {
    pub id: u64,
    pub username: String,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub avatar_template: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub trust_level: u8,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub unread_notifications: u32,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub unread_high_priority_notifications: u32,
    #[serde(default)]
    pub gamification_score: Option<i64>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub admin: bool,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub pending_posts_count: u32,
}

/// 必选标签组要求（来自 `/site.json` 分类定义或 `/tags/filter/search.json` 上下文）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RequiredTagGroup {
    pub name: String,
    #[serde(default = "default_required_tag_group_min_count")]
    pub min_count: u32,
}

fn default_required_tag_group_min_count() -> u32 {
    1
}

/// 标签筛选候选条目（来自 `/tags/filter/search.json`）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TagSearchItem {
    #[serde(default)]
    pub id: Option<u64>,
    pub name: String,
    pub text: String,
    #[serde(default)]
    pub count: u32,
}

/// 编辑器已选标签（对搜索到的已有标签保留稳定数字 ID，兼容仅返回名称的旧协议及待创建新标签）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ComposerTagSelection {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<u64>,
    pub name: String,
}

impl ComposerTagSelection {
    /// 构造仅含名称的标签选择（用于待新建标签、纯名称旧协议或云端草稿恢复）。
    pub fn from_name(name: impl Into<String>) -> Self {
        Self {
            id: None,
            name: name.into(),
        }
    }

    /// 从标签搜索结果条目构造已选标签，完整保留服务端数字 ID（若有）。
    pub fn from_search_item(item: &TagSearchItem) -> Self {
        let name = if item.name.trim().is_empty() {
            item.text.trim().to_string()
        } else {
            item.name.trim().to_string()
        };
        Self { id: item.id, name }
    }
}

/// 标签筛选接口返回结果（包含候选列表、被禁用标签名称、顶层禁止标志与必选标签组上下文）。
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct TagSearchResult {
    #[serde(default)]
    pub results: Vec<TagSearchItem>,
    #[serde(default)]
    pub disabled_names: Vec<String>,
    #[serde(default)]
    pub forbidden: bool,
    #[serde(default)]
    pub forbidden_message: Option<String>,
    #[serde(default)]
    pub required_tag_group: Option<RequiredTagGroup>,
}

/// Discourse `max_tag_length` 未从站点配置读取到时的上游保守默认上限（20 字符）。
pub const DISCOURSE_DEFAULT_MAX_TAG_LENGTH: u32 = 20;

/// 规范化待新建标签的结果：携带与展示/判重/提交一致的可确认名称，以及规则是否已由站点明确下发。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NormalizedNewTagCandidate {
    pub name: String,
    pub rules_known: bool,
}

/// 新建标签规范化校验的拒绝原因。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NewTagRejectReason {
    Empty,
    ControlChars,
    UnsupportedChars,
    ReservedName,
    TooLong { limit: usize },
}

impl NewTagRejectReason {
    pub fn user_message(&self) -> String {
        match self {
            Self::Empty => "请输入有效的标签名称".to_string(),
            Self::ControlChars => "标签名称不能包含控制字符".to_string(),
            Self::UnsupportedChars => {
                "标签名称包含表情或不支持的符号，无法保证与服务端一致".to_string()
            }
            Self::ReservedName => "该名称为系统保留标签名，不能用作新建标签".to_string(),
            Self::TooLong { limit } => {
                format!("标签名称长度超过站点限制（最多 {limit} 个字符）")
            }
        }
    }
}

fn is_discourse_reserved_tag_name(lower_name: &str) -> bool {
    matches!(
        lower_name,
        "none" | "constructor" | "__proto__" | "prototype"
    )
}

fn is_discourse_filtered_tag_char(c: char) -> bool {
    matches!(
        c,
        '/' | '?'
            | '#'
            | '['
            | ']'
            | '@'
            | '!'
            | '$'
            | '&'
            | '\''
            | '('
            | ')'
            | '*'
            | '+'
            | ','
            | ';'
            | '='
            | '%'
            | '\\'
            | '^'
            | '|'
            | '{'
            | '}'
            | '"'
            | '<'
            | '>'
            | '`'
    )
}

/// 参照 Discourse 上游 `DiscourseTagging.clean_tag`、Web `tag-utils.js` 与 `Tag` 模型保留词规则校验并规范化新标签输入。
///
/// 对明确支持的字符集按服务端顺序规范化后返回 `Ok`；对控制符、非支持表情/符号、保留标签名和超长输入返回确定性拒绝原因，
/// 确保客户端展示、判重与提交名称完全一致。
pub fn validate_discourse_new_tag(
    raw: &str,
    max_tag_length: Option<u32>,
    force_lowercase_tags: Option<bool>,
) -> Result<NormalizedNewTagCandidate, NewTagRejectReason> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(NewTagRejectReason::Empty);
    }
    if trimmed.chars().any(|c| c.is_control()) {
        return Err(NewTagRejectReason::ControlChars);
    }
    let lowered = if force_lowercase_tags.unwrap_or(true) {
        trimmed.to_lowercase()
    } else {
        trimmed.to_string()
    };
    let mut cleaned = String::with_capacity(lowered.len());
    let mut last_dash = false;
    for ch in lowered.chars() {
        if ch.is_whitespace() {
            if !cleaned.is_empty() && !last_dash {
                cleaned.push('-');
                last_dash = true;
            }
        } else if is_discourse_filtered_tag_char(ch) {
            continue;
        } else if ch == '-' {
            if !cleaned.is_empty() && !last_dash {
                cleaned.push('-');
                last_dash = true;
            }
        } else if ch.is_alphanumeric() || matches!(ch, '_' | '.') {
            cleaned.push(ch);
            last_dash = false;
        } else {
            return Err(NewTagRejectReason::UnsupportedChars);
        }
    }
    let final_name = cleaned
        .trim_matches(|c: char| c == '-' || c == '.')
        .to_string();
    if final_name.is_empty() {
        return Err(NewTagRejectReason::Empty);
    }
    if is_discourse_reserved_tag_name(&final_name.to_ascii_lowercase()) {
        return Err(NewTagRejectReason::ReservedName);
    }
    let (limit, rules_known) = match max_tag_length {
        Some(cap) => (cap.max(1) as usize, true),
        None => (DISCOURSE_DEFAULT_MAX_TAG_LENGTH as usize, false),
    };
    if final_name.chars().count() > limit {
        return Err(NewTagRejectReason::TooLong { limit });
    }
    Ok(NormalizedNewTagCandidate {
        name: final_name,
        rules_known,
    })
}

/// 参照 Discourse 上游 `DiscourseTagging.clean_tag` 与 Web `tag-utils.js` 对新标签输入进行规范化与长度校验。
///
/// 当输入无效、包含不支持字符、命中保留名称或超出站点上限（未知配置时保守按默认 20 字）时返回 `None`。
pub fn normalize_discourse_new_tag(
    raw: &str,
    max_tag_length: Option<u32>,
    force_lowercase_tags: Option<bool>,
) -> Option<NormalizedNewTagCandidate> {
    validate_discourse_new_tag(raw, max_tag_length, force_lowercase_tags).ok()
}

/// 站点分类信息（来自 `/site.json`）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SiteCategory {
    pub id: u32,
    pub name: String,
    pub slug: String,
    #[serde(default = "default_cat_color")]
    pub color: String,
    #[serde(default)]
    pub text_color: String,
    #[serde(default)]
    pub topic_count: usize,
    #[serde(default)]
    pub parent_category_id: Option<u32>,
    #[serde(default)]
    pub position: i32,
    #[serde(default)]
    pub description_text: Option<String>,
    #[serde(default)]
    pub has_children: bool,
    #[serde(default)]
    pub read_restricted: bool,
    #[serde(default)]
    pub uploaded_logo_url: Option<String>,
    #[serde(default)]
    pub icon: Option<String>,
    #[serde(default)]
    pub topic_template: Option<String>,
    #[serde(default)]
    pub minimum_required_tags: u32,
    #[serde(default)]
    pub required_tag_groups: Vec<RequiredTagGroup>,
    #[serde(default)]
    pub allowed_tags: Vec<String>,
    #[serde(default)]
    pub allowed_tag_items: Vec<SiteTopTag>,
    #[serde(default)]
    pub allowed_tag_groups: Vec<String>,
    #[serde(default = "default_true")]
    pub allow_global_tags: bool,
    /// 服务端是否在分类元数据中同时显式下发了 `allowed_tags` 与 `allowed_tag_groups`（公共 `/site.json` 省略这两个字段时为 `false`）。
    #[serde(default)]
    pub tag_restrictions_known: bool,
    #[serde(default)]
    pub permission: Option<u32>,
    #[serde(default)]
    pub min_post_length: Option<u32>,
    #[serde(default)]
    pub min_first_post_length: Option<u32>,
    #[serde(default)]
    pub create_as_post_voting_default: bool,
    #[serde(default)]
    pub only_post_voting_in_this_category: bool,
    #[serde(default)]
    pub custom_fields: serde_json::Value,
}

impl Default for SiteCategory {
    fn default() -> Self {
        Self {
            id: 0,
            name: String::new(),
            slug: String::new(),
            color: default_cat_color(),
            text_color: String::new(),
            topic_count: 0,
            parent_category_id: None,
            position: 0,
            description_text: None,
            has_children: false,
            read_restricted: false,
            uploaded_logo_url: None,
            icon: None,
            topic_template: None,
            minimum_required_tags: 0,
            required_tag_groups: Vec::new(),
            allowed_tags: Vec::new(),
            allowed_tag_items: Vec::new(),
            allowed_tag_groups: Vec::new(),
            allow_global_tags: true,
            tag_restrictions_known: false,
            permission: None,
            min_post_length: None,
            min_first_post_length: None,
            create_as_post_voting_default: false,
            only_post_voting_in_this_category: false,
            custom_fields: serde_json::Value::Null,
        }
    }
}

impl SiteCategory {
    /// 判断当前用户在发帖时是否可选中此板块；若全站分类均未下发 `permission`，兼容放行。
    pub fn can_create_topic(&self, any_category_has_permission: bool) -> bool {
        if any_category_has_permission {
            self.permission.is_some_and(|p| p <= 1)
        } else {
            true
        }
    }

    /// 当前分类是否明确允许全局标签（用于控制在线新建标签与降级时的全站热门标签候选）：
    /// 仅当服务端明确下发 `allow_global_tags == true`，或明确下发了完整白名单字段且白名单全为空时返回 `true`。
    pub fn allows_global_or_new_tags(&self) -> bool {
        self.allow_global_tags
            || (self.tag_restrictions_known
                && self.allowed_tags.is_empty()
                && self.allowed_tag_items.is_empty()
                && self.allowed_tag_groups.is_empty())
    }
}

fn default_cat_color() -> String {
    "8C827A".to_string()
}

/// 站点基础元数据。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SiteInfo {
    pub categories: Vec<SiteCategory>,
    pub top_tags: Vec<SiteTopTag>,
    pub can_tag_topics: bool,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub can_create_tag: bool,
}

/// 真实话题列表条目（来自 `/latest.json` 等接口）。
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct TopicListItem {
    pub id: u64,
    pub title: String,
    pub slug: String,
    pub category_id: u32,
    pub posts_count: u32,
    pub reply_count: u32,
    pub views: u32,
    pub like_count: u32,
    pub excerpt: Option<String>,
    pub created_at: String,
    pub last_posted_at: String,
    #[serde(default)]
    pub bumped_at: Option<String>,
    pub author_username: String,
    /// 后端明确标记为首楼发帖人（`Original Poster` / `原始发帖人`）时的可信题主用户名；关注流或缺少首楼创建者标记时为 `None`。
    #[serde(default)]
    pub op_username: Option<String>,
    #[serde(default)]
    pub author_name: Option<String>,
    pub author_avatar_url: Option<String>,
    pub last_poster_username: Option<String>,
    pub pinned: bool,
    pub closed: bool,
    pub archived: bool,
    pub unseen: bool,
    pub unread_posts: u32,
    pub new_posts: u32,
    #[serde(default)]
    pub last_read_post_number: Option<u32>,
    #[serde(default)]
    pub highest_post_number: u32,
    #[serde(default)]
    pub notification_level: Option<u8>,
    pub has_accepted_answer: bool,
    pub tags: Vec<String>,
    /// 关注动态等回复流条目点击后直达的楼层号。
    #[serde(default)]
    pub jump_post_number: Option<u32>,
}

/// 话题列表分页响应结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TopicListPage {
    pub topics: Vec<TopicListItem>,
    pub has_more: bool,
    pub next_page: u32,
}

/// 关注动态分页响应结果（基于 `created_before` 游标）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FollowingFeedPage {
    pub topics: Vec<TopicListItem>,
    pub has_more: bool,
    pub next_before: Option<String>,
}

/// 编辑器 `@` 提及自动补全用户候选项。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MentionUserCandidate {
    pub username: String,
    pub name: Option<String>,
    pub avatar_url: Option<String>,
}

/// 编辑器 `@` 提及自动补全群组候选项。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MentionGroupCandidate {
    pub name: String,
    pub full_name: Option<String>,
}

/// 编辑器 `#` 分类/标签自动补全候选项。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HashtagCandidate {
    pub slug: String,
    pub text: String,
    pub ref_name: String,
    pub kind: String,
    pub color: Option<String>,
}

/// 帖子表情回应统计项（来自 `discourse-reactions` 插件）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PostReaction {
    pub id: String,
    pub count: u32,
}

/// 帖子 Boost（微反应气泡，来自 `discourse-boosts` 插件）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PostBoost {
    pub id: i64,
    #[serde(default)]
    pub user_id: i64,
    #[serde(default)]
    pub username: String,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub avatar_url: Option<String>,
    #[serde(default)]
    pub avatar_template: Option<String>,
    #[serde(default)]
    pub cooked: String,
    #[serde(default)]
    pub raw: String,
    #[serde(default)]
    pub created_at: String,
    #[serde(default)]
    pub can_delete: bool,
}

fn default_max_tags_per_topic() -> u32 {
    5
}

/// 站点字数与附件上传限制（解析自页面预加载 `siteSettings` 与 `site`）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SitePostLimits {
    pub min_post_length: u32,
    pub min_first_post_length: u32,
    pub min_personal_message_post_length: u32,
    pub min_topic_title_length: u32,
    pub max_topic_title_length: u32,
    pub min_personal_message_title_length: u32,
    pub max_post_length: u32,
    #[serde(default = "default_max_tags_per_topic")]
    pub max_tags_per_topic: u32,
    #[serde(default)]
    pub max_tag_search_results: Option<u32>,
    #[serde(default)]
    pub max_tag_length: Option<u32>,
    #[serde(default)]
    pub force_lowercase_tags: Option<bool>,
    pub max_attachment_size_kb: u32,
    pub max_image_size_kb: u32,
    #[serde(default)]
    pub authorized_extensions: Vec<String>,
    #[serde(default)]
    pub enable_direct_s3_uploads: bool,
    #[serde(default)]
    pub default_composer_category: Option<u32>,
    #[serde(default)]
    pub tagging_enabled: Option<bool>,
    #[serde(default = "default_true")]
    pub allow_uncategorized_topics: bool,
    #[serde(default)]
    pub uncategorized_category_id: Option<u32>,
    #[serde(default)]
    pub topic_featured_link_enabled: bool,
    #[serde(default)]
    pub topic_featured_link_allowed_category_ids: Vec<u32>,
}

impl Default for SitePostLimits {
    fn default() -> Self {
        Self {
            min_post_length: 8,
            min_first_post_length: 20,
            min_personal_message_post_length: 10,
            min_topic_title_length: 15,
            max_topic_title_length: 255,
            min_personal_message_title_length: 2,
            max_post_length: 32000,
            max_tags_per_topic: default_max_tags_per_topic(),
            max_tag_search_results: None,
            max_tag_length: None,
            force_lowercase_tags: None,
            max_attachment_size_kb: 4096,
            max_image_size_kb: 4096,
            authorized_extensions: Vec::new(),
            enable_direct_s3_uploads: false,
            default_composer_category: None,
            tagging_enabled: None,
            allow_uncategorized_topics: true,
            uncategorized_category_id: None,
            topic_featured_link_enabled: false,
            topic_featured_link_allowed_category_ids: Vec::new(),
        }
    }
}

/// 编辑器正文长度校验场景分类。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ComposerLengthKind {
    NewTopic,
    Reply,
    EditPost { is_first_post: bool },
    PrivateMessage { non_human_user: bool },
}

/// 预加载首页文档解析出的登录身份状态（精确区分已登录 UID、明确访客登出与解析失败未知态）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PreloadedLoginState {
    Authenticated { user_id: u64 },
    ExplicitlyLoggedOut,
    #[default]
    Unknown,
}

/// 从首页 HTML `data-preloaded` 提取的站点设置与推送通道配置（手写脱敏 `Debug` 不输出 `csrf_token` 明文）。
#[derive(Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct PreloadedSiteConfig {
    pub limits: SitePostLimits,
    pub long_polling_base_url: Option<String>,
    pub shared_session_key: Option<String>,
    pub user_premium_min_post_length: Option<u32>,
    #[serde(default)]
    pub current_user_gamification_score: Option<i64>,
    #[serde(default)]
    pub cdn_url: Option<String>,
    #[serde(default)]
    pub s3_cdn_url: Option<String>,
    #[serde(default)]
    pub s3_base_url: Option<String>,
    #[serde(default)]
    pub csrf_token: Option<String>,
    /// 本次预加载是否源自包含 `<meta id="data-discourse-setup">` 的权威整页文档（仅权威页允许清空 CDN 配置）。
    #[serde(default)]
    pub has_setup_meta: bool,
}

impl std::fmt::Debug for PreloadedSiteConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PreloadedSiteConfig")
            .field("limits", &self.limits)
            .field("long_polling_base_url", &self.long_polling_base_url)
            .field(
                "shared_session_key",
                &self.shared_session_key.as_ref().map(|_| "<redacted>"),
            )
            .field("user_premium_min_post_length", &self.user_premium_min_post_length)
            .field(
                "current_user_gamification_score",
                &self.current_user_gamification_score,
            )
            .field("cdn_url", &self.cdn_url)
            .field("s3_cdn_url", &self.s3_cdn_url)
            .field("s3_base_url", &self.s3_base_url)
            .field("csrf_token", &self.csrf_token.as_ref().map(|_| "<redacted>"))
            .field("has_setup_meta", &self.has_setup_meta)
            .finish()
    }
}

/// 首页 HTML `data-preloaded` 中单个话题的全局追踪状态（对应 `topicTrackingStates`）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PreloadedTopicTrackingState {
    pub topic_id: u64,
    pub last_read_post_number: Option<u32>,
    pub highest_post_number: u32,
    pub category_id: Option<u32>,
    pub notification_level: u8,
    pub created_in_new_period: bool,
}

/// 首页 HTML `data-preloaded` 解析出的完整首屏快照（配置 + 登录态 + 用户 + 板块 + 首页话题 + 追踪状态）。
#[derive(Debug, Clone)]
pub struct PreloadedHomeSnapshot {
    pub config: PreloadedSiteConfig,
    pub login_state: PreloadedLoginState,
    pub current_user: Option<CurrentUser>,
    pub site_info: Option<SiteInfo>,
    pub topic_list: Option<TopicListPage>,
    pub topic_tracking_states: Vec<PreloadedTopicTrackingState>,
}

/// 编辑器图片与附件上传成功结果（`/uploads.json` 或 S3 直传合并响应）。
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct UploadResult {
    pub id: Option<i64>,
    pub url: String,
    pub short_url: Option<String>,
    pub original_filename: String,
    pub width: Option<u32>,
    pub height: Option<u32>,
    #[serde(default)]
    pub thumbnail_width: Option<u32>,
    #[serde(default)]
    pub thumbnail_height: Option<u32>,
    pub filesize: Option<u64>,
    pub human_filesize: Option<String>,
}

impl UploadResult {
    /// 生成与 Discourse / CFluxDo 一致的 Markdown 插入文本。
    pub fn to_markdown(&self) -> String {
        let target = self
            .short_url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(self.url.trim());
        let safe_name = sanitize_markdown_alt(&self.original_filename);
        if is_video_filename(&self.original_filename) {
            return format!("![{safe_name}|video]({target})");
        }
        if is_audio_filename(&self.original_filename) {
            return format!("![{safe_name}|audio]({target})");
        }

        let (eff_w, eff_h) = match (self.thumbnail_width, self.thumbnail_height) {
            (Some(w), Some(h)) if w > 0 && h > 0 => (Some(w), Some(h)),
            _ => match (self.width, self.height) {
                (Some(w), Some(h)) if w > 0 && h > 0 => (Some(w), Some(h)),
                _ => (None, None),
            },
        };
        let is_image =
            (eff_w.is_some() && eff_h.is_some()) || is_image_filename(&self.original_filename);

        if is_image {
            match (eff_w, eff_h) {
                (Some(w), Some(h)) => format!("![{safe_name}|{w}x{h}]({target})"),
                _ => format!("![{safe_name}]({target})"),
            }
        } else if let Some(human) = self
            .human_filesize
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            format!("[{safe_name}|attachment]({target}) ({human})")
        } else {
            format!("[{safe_name}|attachment]({target})")
        }
    }
}

fn sanitize_markdown_alt(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return "image".to_string();
    }
    trimmed
        .replace('[', "\\[")
        .replace(']', "\\]")
        .replace('|', " ")
}

fn is_image_filename(filename: &str) -> bool {
    let Some((_, ext)) = filename.trim().rsplit_once('.') else {
        return false;
    };
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "jpg"
            | "jpeg"
            | "png"
            | "gif"
            | "webp"
            | "bmp"
            | "ico"
            | "avif"
            | "svg"
            | "heic"
            | "heif"
            | "tif"
            | "tiff"
    )
}

fn is_video_filename(filename: &str) -> bool {
    let Some((_, ext)) = filename.trim().rsplit_once('.') else {
        return false;
    };
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "mov" | "mp4" | "webm" | "m4v" | "3gp" | "ogv" | "avi" | "mpeg" | "mkv"
    )
}

fn is_audio_filename(filename: &str) -> bool {
    let Some((_, ext)) = filename.trim().rsplit_once('.') else {
        return false;
    };
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "mp3" | "ogg" | "oga" | "opus" | "wav" | "m4a" | "m4b" | "m4p" | "m4r" | "aac" | "flac"
    )
}

/// 被回复人摘要信息（对应 Discourse `reply_to_user`）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReplyToUser {
    pub username: String,
    pub name: Option<String>,
    pub avatar_url: Option<String>,
}

/// 举报楼层可选理由定义（对应 Discourse `/post_action_types.json`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FlagReasonOption {
    pub id: u32,
    pub key: &'static str,
    pub label: &'static str,
    pub description: &'static str,
    pub require_message: bool,
}

/// 默认内置举报类型（免额外请求即可展示，与 Discourse 标准一致）。
pub const DEFAULT_FLAG_REASONS: [FlagReasonOption; 4] = [
    FlagReasonOption {
        id: 3,
        key: "off_topic",
        label: "偏离主题",
        description: "此回复偏离当前话题讨论方向，适合拆分或移动至其他板块。",
        require_message: false,
    },
    FlagReasonOption {
        id: 4,
        key: "inappropriate",
        label: "不当或冒犯内容",
        description: "包含攻击、歧视、违法或不适宜展示给社区成员的内容。",
        require_message: false,
    },
    FlagReasonOption {
        id: 8,
        key: "spam",
        label: "垃圾广告信息",
        description: "纯广告推广、刷屏引流或恶意重复内容。",
        require_message: false,
    },
    FlagReasonOption {
        id: 7,
        key: "notify_moderators",
        label: "其他问题（通知版主）",
        description: "以上原因未涵盖的问题，请向版主补充具体说明。",
        require_message: true,
    },
];

/// 切换表情回应后的权威返回结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReactionToggleResult {
    pub reactions: Vec<PostReaction>,
    pub current_user_reaction: Option<String>,
}

/// 帖子投票选项模型（来自 `discourse-poll` 插件）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PostPollOption {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub id: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub html: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub votes: u32,
}

/// 帖子投票模型（来自 `discourse-poll` 插件）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PostPoll {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub id: u64,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub name: String,
    #[serde(rename = "type", default, deserialize_with = "deserialize_null_default")]
    pub poll_type: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub status: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub results: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub options: Vec<PostPollOption>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub voters: u32,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub min: Option<u32>,
    #[serde(default)]
    pub max: Option<u32>,
    #[serde(default)]
    pub chart_type: Option<String>,
}

/// 待审核帖子或待审新话题条目（兼容 `enqueued` 响应 `pending_post`、`topic.json` `pending_posts` 与 `/posts/{username}/pending.json`）。
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct PendingPost {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub id: u64,
    #[serde(default, deserialize_with = "deserialize_optional_u64")]
    pub topic_id: Option<u64>,
    #[serde(default)]
    pub topic_url: Option<String>,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(
        default,
        alias = "raw_text",
        deserialize_with = "deserialize_null_default"
    )]
    pub raw: String,
    #[serde(default)]
    pub created_at: Option<String>,
    #[serde(default, deserialize_with = "deserialize_optional_u32")]
    pub category_id: Option<u32>,
    #[serde(default)]
    pub username: Option<String>,
}

impl PendingPost {
    /// 是否为尚待创建的新话题（而非对已有话题的回复）。
    pub fn is_new_topic(&self) -> bool {
        self.topic_id.is_none()
    }
}

/// 话题定时任务信息（来自话题详情顶层 `topic_timer`）。
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct TopicTimerInfo {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub status_type: String,
    #[serde(default, deserialize_with = "deserialize_null_duration_minutes")]
    pub duration_minutes: u32,
    #[serde(default)]
    pub execute_at: Option<String>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub based_on_last_post: bool,
    #[serde(default, deserialize_with = "deserialize_optional_u32")]
    pub category_id: Option<u32>,
}

/// 真实帖子楼层模型。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TopicPost {
    pub id: u64,
    pub post_number: u32,
    pub post_type: u32,
    #[serde(default)]
    pub user_id: Option<u64>,
    pub username: String,
    pub name: Option<String>,
    pub avatar_url: Option<String>,
    pub cooked: String,
    pub created_at: String,
    pub updated_at: String,
    pub like_count: u32,
    #[serde(default)]
    pub liked: bool,
    #[serde(default)]
    pub bookmarked: bool,
    #[serde(default)]
    pub bookmark_id: Option<u64>,
    #[serde(default)]
    pub reactions: Vec<PostReaction>,
    #[serde(default)]
    pub current_user_reaction: Option<String>,
    #[serde(default)]
    pub can_edit: bool,
    #[serde(default)]
    pub can_delete: bool,
    #[serde(default)]
    pub can_recover: bool,
    #[serde(default)]
    pub can_wiki: bool,
    #[serde(default)]
    pub can_view_edit_history: bool,
    #[serde(default)]
    pub wiki: bool,
    #[serde(default)]
    pub user_deleted: bool,
    #[serde(default)]
    pub edit_reason: Option<String>,
    #[serde(default)]
    pub raw: Option<String>,
    pub reply_count: u32,
    pub reply_to_post_number: Option<u32>,
    #[serde(default)]
    pub reply_to_user: Option<ReplyToUser>,
    pub moderator: bool,
    pub admin: bool,
    pub accepted_answer: bool,
    pub read: bool,
    #[serde(default)]
    pub ios_device_name: Option<String>,
    #[serde(default)]
    pub boosts: Vec<PostBoost>,
    #[serde(default)]
    pub boosts_loaded: bool,
    #[serde(default)]
    pub can_boost: bool,
    #[serde(default)]
    pub can_boost_loaded: bool,
    #[serde(default)]
    pub deleted_at: Option<String>,
    #[serde(default)]
    pub hidden: bool,
    #[serde(default)]
    pub polls: Vec<PostPoll>,
    #[serde(default)]
    pub polls_votes: HashMap<String, Vec<String>>,
    #[serde(default = "default_post_version")]
    pub version: u32,
}

impl Default for TopicPost {
    fn default() -> Self {
        Self {
            id: 0,
            post_number: 0,
            post_type: 1,
            user_id: None,
            username: String::new(),
            name: None,
            avatar_url: None,
            cooked: String::new(),
            created_at: String::new(),
            updated_at: String::new(),
            like_count: 0,
            liked: false,
            bookmarked: false,
            bookmark_id: None,
            reactions: Vec::new(),
            current_user_reaction: None,
            can_edit: false,
            can_delete: false,
            can_recover: false,
            can_wiki: false,
            can_view_edit_history: false,
            wiki: false,
            user_deleted: false,
            edit_reason: None,
            raw: None,
            reply_count: 0,
            reply_to_post_number: None,
            reply_to_user: None,
            moderator: false,
            admin: false,
            accepted_answer: false,
            read: false,
            ios_device_name: None,
            boosts: Vec::new(),
            boosts_loaded: false,
            can_boost: false,
            can_boost_loaded: false,
            deleted_at: None,
            hidden: false,
            polls: Vec::new(),
            polls_votes: HashMap::new(),
            version: 1,
        }
    }
}

fn default_post_version() -> u32 {
    1
}

/// 话题参与者概要信息（来自 `details.participants`）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TopicParticipant {
    pub id: i64,
    pub username: String,
    pub name: Option<String>,
    pub avatar_url: Option<String>,
    pub post_count: u32,
}

/// 真实话题详情载荷（含楼层流 `stream_post_ids` 与已加载楼层）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TopicDetailData {
    pub id: u64,
    pub title: String,
    pub slug: String,
    pub category_id: u32,
    pub posts_count: u32,
    #[serde(default)]
    pub last_read_post_number: Option<u32>,
    #[serde(default)]
    pub highest_post_number: u32,
    pub views: u32,
    pub like_count: u32,
    #[serde(default)]
    pub participant_count: u32,
    #[serde(default)]
    pub participants: Vec<TopicParticipant>,
    #[serde(default)]
    pub created_by_user_id: Option<u64>,
    #[serde(default)]
    pub created_by_username: Option<String>,
    #[serde(default)]
    pub created_by_name: Option<String>,
    #[serde(default = "default_notification_level")]
    pub notification_level: u8,
    #[serde(default)]
    pub bookmarked: bool,
    #[serde(default)]
    pub bookmark_id: Option<u64>,
    #[serde(default)]
    pub draft_sequence: u32,
    pub created_at: String,
    pub last_posted_at: String,
    pub closed: bool,
    pub archived: bool,
    pub has_accepted_answer: bool,
    pub tags: Vec<String>,
    #[serde(default)]
    pub tag_items: Vec<SiteTopTag>,
    pub stream_post_ids: Vec<u64>,
    pub posts: Vec<TopicPost>,
    /// 是否为 Discourse 大主题（服务端可省略完整 `stream` 数组，仅返回 `isMegaTopic` 与 `lastId`）。
    #[serde(default)]
    pub is_mega_topic: bool,
    /// 权威楼层流末尾 Post ID（大主题取自 `post_stream.lastId`，常规主题在省略 `lastId` 时回落为 `stream_post_ids.last()`）。
    #[serde(default)]
    pub stream_last_id: Option<u64>,
    #[serde(default = "default_true")]
    pub can_create_post: bool,
    #[serde(default)]
    pub can_edit: bool,
    #[serde(default = "default_topic_archetype")]
    pub archetype: String,
    #[serde(default)]
    pub pm_with_non_human_user: bool,
    #[serde(default)]
    pub slow_mode_seconds: u32,
    #[serde(default)]
    pub slow_mode_enabled_until: Option<String>,
    #[serde(default)]
    pub topic_timer: Option<TopicTimerInfo>,
    #[serde(default)]
    pub reply_cost: Option<u32>,
    #[serde(default)]
    pub is_warning: bool,
    #[serde(default)]
    pub queued_posts_count: u32,
    #[serde(default)]
    pub pending_posts: Vec<PendingPost>,
}

fn default_topic_archetype() -> String {
    "regular".to_string()
}

impl Default for TopicDetailData {
    fn default() -> Self {
        Self {
            id: 0,
            title: String::new(),
            slug: String::new(),
            category_id: 0,
            posts_count: 0,
            last_read_post_number: None,
            highest_post_number: 0,
            views: 0,
            like_count: 0,
            participant_count: 0,
            participants: Vec::new(),
            created_by_user_id: None,
            created_by_username: None,
            created_by_name: None,
            notification_level: 0,
            bookmarked: false,
            bookmark_id: None,
            draft_sequence: 0,
            created_at: String::new(),
            last_posted_at: String::new(),
            closed: false,
            archived: false,
            has_accepted_answer: false,
            tags: Vec::new(),
            tag_items: Vec::new(),
            stream_post_ids: Vec::new(),
            posts: Vec::new(),
            is_mega_topic: false,
            stream_last_id: None,
            can_create_post: true,
            can_edit: false,
            archetype: default_topic_archetype(),
            pm_with_non_human_user: false,
            slow_mode_seconds: 0,
            slow_mode_enabled_until: None,
            topic_timer: None,
            reply_cost: None,
            is_warning: false,
            queued_posts_count: 0,
            pending_posts: Vec::new(),
        }
    }
}

impl TopicDetailData {
    /// 返回保留服务端身份的标签列表；当仅填充兼容 `tags` 字符串字段时回退为纯名称条目。
    pub fn resolved_tag_items(&self) -> Vec<SiteTopTag> {
        if !self.tag_items.is_empty() {
            self.tag_items.clone()
        } else {
            self.tags
                .iter()
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
                .map(SiteTopTag::from_name)
                .collect()
        }
    }

    /// 是否为站内私信主题（`archetype == "private_message"`）。
    pub fn is_private_message(&self) -> bool {
        self.archetype == "private_message"
    }
}

/// 无副作用只读对账用的单楼层轻量快照（来自 `/posts/{post_id}.json` 或话题流附带楼层）。
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ReadonlyPostSnapshot {
    pub id: u64,
    pub topic_id: Option<u64>,
    pub post_number: u32,
    pub user_id: Option<u64>,
    pub username: String,
    pub reply_to_post_number: Option<u32>,
    pub raw: Option<String>,
    pub created_at: String,
}

/// 无 `track_visit` 副作用的只读话题楼层流对账快照（来自 `/t/{id}.json?track_visit=false`）。
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ReadonlyTopicStreamSnapshot {
    pub topic_id: u64,
    pub stream_post_ids: Vec<u64>,
    pub highest_post_number: u32,
    pub posts: Vec<ReadonlyPostSnapshot>,
    /// 是否为 Discourse 大主题（允许省略完整 `stream` 数组）。
    #[serde(default)]
    pub is_mega_topic: bool,
    /// 权威楼层流末尾 Post ID（大主题取自 `post_stream.lastId`，常规主题回落为 `stream_post_ids.last()`）。
    #[serde(default)]
    pub stream_last_id: Option<u64>,
    #[serde(default)]
    pub pending_posts: Vec<PendingPost>,
}

fn default_notification_level() -> u8 {
    1
}

/// 全站搜索命中的帖子条目。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchPostHit {
    pub post_id: u64,
    pub topic_id: u64,
    pub post_number: u32,
    pub username: String,
    pub name: Option<String>,
    pub avatar_url: Option<String>,
    pub blurb: String,
    pub created_at: String,
    pub topic_title: String,
    pub category_id: Option<u32>,
}

/// 全站搜索命中的用户条目。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchUserHit {
    pub id: i64,
    pub username: String,
    pub name: Option<String>,
    pub avatar_url: Option<String>,
}

/// 全站搜索结果集。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GlobalSearchResult {
    pub posts: Vec<SearchPostHit>,
    pub users: Vec<SearchUserHit>,
    pub has_more_posts: bool,
}

/// 单条论坛通知模型。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NotificationItem {
    pub id: u64,
    pub notification_type: u32,
    pub read: bool,
    pub created_at: String,
    pub topic_id: Option<u64>,
    pub post_number: Option<u32>,
    pub slug: Option<String>,
    pub topic_title: Option<String>,
    pub acting_username: Option<String>,
    pub avatar_url: Option<String>,
    pub excerpt: Option<String>,
}

/// 通知列表响应结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NotificationListData {
    pub notifications: Vec<NotificationItem>,
    pub total_rows: usize,
    pub total_rows_explicit: bool,
}

/// 用户详细档案卡片（来自 `/u/{username}.json`）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UserProfile {
    pub id: i64,
    pub username: String,
    pub name: Option<String>,
    pub avatar_url: Option<String>,
    pub bio_excerpt: Option<String>,
    pub title: Option<String>,
    pub trust_level: u8,
    pub badge_count: u32,
    pub created_at: Option<String>,
    pub last_seen_at: Option<String>,
    #[serde(default)]
    pub gamification_score: Option<i64>,
}

/// 用户统计摘要（来自 `/u/{username}/summary.json`）。
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct UserSummaryStats {
    pub topics_entered: u32,
    pub posts_read_count: u32,
    pub days_visited: u32,
    pub likes_given: u32,
    pub likes_received: u32,
    pub topic_count: u32,
    pub post_count: u32,
    pub time_read_secs: u64,
    pub bookmark_count: u32,
}

/// 个人书签列表条目（来自 `/u/{username}/bookmarks.json`）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BookmarkEntry {
    pub id: u64,
    pub bookmarkable_id: u64,
    pub bookmarkable_type: String,
    pub topic_id: Option<u64>,
    pub post_number: Option<u32>,
    pub title: String,
    pub name: Option<String>,
    pub created_at: String,
    #[serde(default)]
    pub reminder_at: Option<String>,
    #[serde(default)]
    pub excerpt: Option<String>,
}

/// Discourse Chat 频道概要模型（公共频道或私聊/群聊）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatChannelItem {
    pub id: u64,
    pub title: String,
    pub description: Option<String>,
    pub is_direct_message: bool,
    pub is_group_dm: bool,
    pub dm_usernames: Vec<String>,
    pub dm_avatar_url: Option<String>,
    pub category_color: Option<String>,
    pub unread_count: u32,
    pub mention_count: u32,
    pub last_message_preview: Option<String>,
    pub last_message_at: Option<String>,
    pub last_read_message_id: Option<u64>,
    pub message_bus_last_id: Option<i64>,
    #[serde(default)]
    pub threading_enabled: bool,
    #[serde(default)]
    pub members_count: u32,
    #[serde(default)]
    pub following: bool,
}

/// 当前用户的聊天频道列表快照（`/chat/api/me/channels`）。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MyChatChannels {
    pub public_channels: Vec<ChatChannelItem>,
    pub direct_message_channels: Vec<ChatChannelItem>,
}

impl MyChatChannels {
    /// 计算所有公共频道与私聊频道的总未读数。
    pub fn total_unread(&self) -> u32 {
        self.public_channels
            .iter()
            .chain(self.direct_message_channels.iter())
            .map(|c| c.unread_count)
            .sum()
    }
}

/// Chat 消息表情回应聚合。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatReactionItem {
    pub emoji: String,
    pub count: u32,
    pub reacted: bool,
}

/// Chat 消息附件/图片元数据。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatMessageUpload {
    pub id: u64,
    pub url: String,
    pub original_filename: String,
    pub width: Option<u32>,
    pub height: Option<u32>,
}

/// 单条 Chat 消息模型。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatMessageItem {
    pub id: u64,
    pub channel_id: u64,
    pub user_id: Option<i64>,
    pub username: String,
    pub name: Option<String>,
    pub avatar_url: Option<String>,
    pub message: String,
    pub cooked: String,
    pub created_at: String,
    pub deleted: bool,
    pub edited: bool,
    pub in_reply_to_id: Option<u64>,
    pub in_reply_to_user: Option<String>,
    pub in_reply_to_excerpt: Option<String>,
    pub reactions: Vec<ChatReactionItem>,
    #[serde(default)]
    pub thread_id: Option<u64>,
    #[serde(default)]
    pub thread_reply_count: u32,
    #[serde(default)]
    pub uploads: Vec<ChatMessageUpload>,
}

/// 单次 Chat 消息游标分页响应。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatMessagesPage {
    pub messages: Vec<ChatMessageItem>,
    pub can_load_more_past: bool,
}

/// MessageBus 实时消息条目。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct MessageBusEvent {
    pub channel: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub message_id: i64,
    #[serde(default)]
    pub data: serde_json::Value,
    /// 发起本次长轮询时的来源站点 origin 不可变快照（用于拦截跨站延迟消息）。
    #[serde(default)]
    pub site_origin: String,
    /// 发起本次长轮询时的账户用户 ID 不可变快照（用于拦截同站切号或跨站同 UID 消息）。
    #[serde(default)]
    pub user_id: Option<u64>,
    /// 发起本次长轮询时的会话/切站世代快照（用于核验事件是否仍属于当前会话）。
    #[serde(default)]
    pub session_epoch: u64,
}

/// MessageBus 个人通知频道首次从 `-1` 确立基线游标时的内部合成事件频道名。
pub const MESSAGE_BUS_CURSOR_ESTABLISHED_CHANNEL: &str =
    "/__linuxdo_desktop/cursor_established";

/// MessageBus 个人通知频道首次从 `-1` 确立基线游标时的内部合成事件载荷。
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct MessageBusCursorEstablishedPayload {
    #[serde(default)]
    pub site_origin: String,
    #[serde(default)]
    pub user_id: Option<u64>,
    #[serde(default)]
    pub session_epoch: u64,
    #[serde(default)]
    pub credential_epoch: u64,
    #[serde(default)]
    pub transport_gen: u64,
    #[serde(default)]
    pub via_inherited_poll_confirm: bool,
    /// 本次从 `< 0` 推进到 `>= 0` 的个人频道及其已确立基线游标映射。
    #[serde(default)]
    pub cursors: BTreeMap<String, i64>,
}

/// 解析 `/__linuxdo_desktop/cursor_established` 内部合成事件载荷。
pub fn parse_message_bus_cursor_established_payload(
    data: &serde_json::Value,
) -> Result<MessageBusCursorEstablishedPayload, serde_json::Error> {
    serde_json::from_value(data.clone())
}

/// MessageBus `/notification-alert/{uid}` 精准通知推送载荷。
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct NotificationAlertPayload {
    pub notification_type: Option<u32>,
    pub topic_id: Option<u64>,
    pub post_number: Option<u32>,
    #[serde(default, deserialize_with = "deserialize_optional_u64")]
    pub post_id: Option<u64>,
    pub topic_title: Option<String>,
    pub excerpt: Option<String>,
    pub username: Option<String>,
    pub post_url: Option<String>,
    pub notification_id: Option<u64>,
}

/// 发帖、回帖与私信接口的可选高级参数。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CreatePostOptions {
    pub typing_duration_msecs: Option<u64>,
    pub composer_open_duration_msecs: Option<u64>,
    pub featured_link: Option<String>,
    pub create_as_post_voting: bool,
    pub whisper: bool,
}

/// 发帖或回帖接口响应解析结果。
#[derive(Debug, Clone, Default)]
pub struct CreatePostOutcome {
    pub post: Option<TopicPost>,
    pub topic_id: Option<u64>,
    pub enqueued: bool,
    pub pending_count: u32,
    pub draft_sequence: Option<u32>,
    pub pending_post: Option<PendingPost>,
}

/// 单条云端草稿读取结果（来自 `GET /drafts/{draft_key}.json`）。
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct CloudDraftSingle {
    pub draft_key: String,
    pub data_json: String,
    pub draft_sequence: u32,
    #[serde(default)]
    pub reply: Option<String>,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub category_id: Option<u32>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub reply_to_post_number: Option<u32>,
    #[serde(default)]
    pub action: Option<String>,
    #[serde(default)]
    pub recipients: Vec<String>,
    #[serde(default)]
    pub archetype_id: Option<String>,
    #[serde(default)]
    pub composer_time: Option<u64>,
    #[serde(default)]
    pub typing_time: Option<u64>,
}

/// 云端草稿列表条目（来自 `GET /drafts.json`）。
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct CloudDraftRecord {
    pub draft_key: String,
    pub data_json: String,
    pub draft_sequence: u32,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub excerpt: Option<String>,
    #[serde(default)]
    pub updated_at: Option<String>,
    #[serde(default)]
    pub username: Option<String>,
    #[serde(default)]
    pub avatar_url: Option<String>,
    #[serde(default)]
    pub topic_id: Option<u64>,
    #[serde(default)]
    pub archetype: Option<String>,
    #[serde(default)]
    pub reply: Option<String>,
    #[serde(default)]
    pub draft_title: Option<String>,
    #[serde(default)]
    pub category_id: Option<u32>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub reply_to_post_number: Option<u32>,
    #[serde(default)]
    pub action: Option<String>,
    #[serde(default)]
    pub recipients: Vec<String>,
    #[serde(default)]
    pub archetype_id: Option<String>,
}

/// 可提及群组配额信息（来自 `GET /composer/mentions` 的 `groups` 映射）。
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct MentionCheckGroupInfo {
    #[serde(default, deserialize_with = "deserialize_u32_or_bool")]
    pub user_count: u32,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub max_mentions: u32,
}

/// `@` 提及有效性校验结果（来自 `GET /composer/mentions`）。
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ComposerMentionCheckResult {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub valid: Vec<String>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub groups: HashMap<String, MentionCheckGroupInfo>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub cannot_see: Vec<String>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub groups_with_too_many_members: Vec<String>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub invalid_groups: Vec<String>,
}

/// 将站内相对资源 URL（如分类图标、头像、上传图片）转换为绝对 URL。
pub fn resolve_site_url(raw: &str, base_url: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let base = base_url.trim_end_matches('/');
    if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        Some(trimmed.to_string())
    } else if trimmed.starts_with("//") {
        Some(format!("https:{trimmed}"))
    } else if trimmed.starts_with('/') {
        Some(format!("{base}{trimmed}"))
    } else {
        Some(format!("{base}/{trimmed}"))
    }
}

/// Discourse 标准头像像素档位，匹配服务端预设裁切尺寸以避开 `302` 重定向。
pub const STANDARD_AVATAR_SIZES: [u32; 6] = [24, 48, 72, 96, 144, 288];

/// 按 Discourse 标准头像档位向上归一所需像素（超限封顶 288）。
pub fn select_standard_avatar_size(desired: u32) -> u32 {
    for &std_size in &STANDARD_AVATAR_SIZES {
        if std_size >= desired {
            return std_size;
        }
    }
    288
}

/// 将 Discourse 的 `avatar_template` 转换为带标准尺寸的绝对头像 URL。
pub fn resolve_avatar_url(template: &str, base_url: &str, size: u32) -> Option<String> {
    let trimmed = template.trim();
    if trimmed.is_empty() {
        return None;
    }
    let normalized = select_standard_avatar_size(size);
    let sized = trimmed.replace("{size}", &normalized.to_string());
    resolve_site_url(&sized, base_url)
}

#[derive(Debug, Deserialize)]
struct CurrentSessionEnvelope {
    #[serde(default)]
    current_user: Option<CurrentUser>,
}

#[derive(Debug, Deserialize)]
struct RawUploadedLogo {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    url: String,
}

#[derive(Debug, Deserialize)]
struct RawRequiredTagGroup {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    name: String,
    #[serde(
        default = "default_required_tag_group_min_count",
        deserialize_with = "deserialize_null_required_tag_min"
    )]
    min_count: u32,
}

#[derive(Debug, Deserialize)]
struct RawSiteCategory {
    id: u32,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    name: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    slug: String,
    #[serde(default = "default_cat_color", deserialize_with = "deserialize_null_cat_color")]
    color: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    text_color: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    topic_count: usize,
    #[serde(default)]
    parent_category_id: Option<u32>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    position: i32,
    #[serde(default)]
    description_text: Option<String>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    has_children: bool,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    read_restricted: bool,
    #[serde(default)]
    uploaded_logo: Option<RawUploadedLogo>,
    #[serde(default)]
    icon: Option<String>,
    #[serde(default)]
    topic_template: Option<String>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    minimum_required_tags: u32,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    required_tag_groups: Vec<RawRequiredTagGroup>,
    #[serde(default)]
    allowed_tags: Option<Vec<RawTag>>,
    #[serde(default)]
    allowed_tag_groups: Option<Vec<String>>,
    #[serde(default)]
    allow_global_tags: Option<bool>,
    #[serde(default)]
    permission: Option<u32>,
    #[serde(default)]
    min_post_length: Option<serde_json::Value>,
    #[serde(default)]
    min_first_post_length: Option<serde_json::Value>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    create_as_post_voting_default: bool,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    only_post_voting_in_this_category: bool,
    #[serde(default)]
    custom_fields: serde_json::Value,
}

#[derive(Debug, Deserialize)]
struct SiteJsonEnvelope {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    categories: Vec<RawSiteCategory>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    top_tags: Vec<RawTag>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    can_tag_topics: bool,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    can_create_tag: bool,
}

#[derive(Debug, Deserialize)]
struct RawTopicUser {
    id: i64,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    username: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    avatar_template: String,
}

#[derive(Debug, Deserialize)]
struct RawTopicPoster {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    description: String,
    #[serde(default)]
    user_id: Option<i64>,
}

#[derive(Debug, Deserialize)]
struct RawTopicItem {
    id: u64,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    title: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    slug: String,
    #[serde(default)]
    category_id: Option<u32>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    posts_count: u32,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    reply_count: u32,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    views: u32,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    like_count: u32,
    #[serde(default)]
    excerpt: Option<String>,
    #[serde(default)]
    created_at: Option<String>,
    #[serde(default)]
    last_posted_at: Option<String>,
    #[serde(default)]
    bumped_at: Option<String>,
    #[serde(default)]
    last_poster_username: Option<String>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pinned: bool,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    closed: bool,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    archived: bool,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    unseen: bool,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    unread_posts: u32,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    new_posts: u32,
    #[serde(default)]
    last_read_post_number: Option<u32>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    highest_post_number: u32,
    #[serde(default)]
    notification_level: Option<u8>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    has_accepted_answer: bool,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    tags: Vec<RawTag>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    posters: Vec<RawTopicPoster>,
}

#[derive(Debug, Deserialize)]
struct RawTopicListBody {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    topics: Vec<RawTopicItem>,
    #[serde(default)]
    more_topics_url: Option<String>,
}

#[derive(Debug, Deserialize)]
struct RawTopicListResponse {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    users: Vec<RawTopicUser>,
    #[serde(default)]
    topic_list: Option<RawTopicListBody>,
}

#[derive(Debug, Deserialize)]
struct RawActionSummaryItem {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    id: u32,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    count: u32,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    acted: bool,
    #[allow(dead_code)]
    #[serde(default, deserialize_with = "deserialize_null_default")]
    can_act: bool,
}

#[derive(Debug, Deserialize)]
struct RawPostReaction {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    id: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    count: u32,
}

#[derive(Debug, Default, Deserialize)]
struct RawBoostUser {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    id: i64,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    username: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    avatar_template: String,
}

#[derive(Debug, Deserialize)]
struct RawPostBoost {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    id: i64,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    user_id: i64,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    username: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    avatar_template: Option<String>,
    #[serde(default)]
    user: Option<RawBoostUser>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    cooked: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    raw: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    created_at: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    can_delete: bool,
}

#[derive(Debug, Deserialize)]
struct RawReplyToUser {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    username: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    avatar_template: String,
}

#[derive(Debug, Deserialize)]
struct RawPostItem {
    id: u64,
    #[serde(default, deserialize_with = "deserialize_optional_u64")]
    user_id: Option<u64>,
    #[serde(default)]
    name: Option<String>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    username: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    avatar_template: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    cooked: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    post_number: u32,
    #[serde(default = "default_post_type", deserialize_with = "deserialize_null_post_type")]
    post_type: u32,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    created_at: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    updated_at: String,
    #[serde(default)]
    like_count: Option<u32>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    actions_summary: Vec<RawActionSummaryItem>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    reply_count: u32,
    #[serde(default)]
    reply_to_post_number: Option<u32>,
    #[serde(default)]
    reply_to_user: Option<RawReplyToUser>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    moderator: bool,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    admin: bool,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    accepted_answer: bool,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    read: bool,
    #[serde(default)]
    ios_device_name: Option<String>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    can_edit: bool,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    can_delete: bool,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    can_recover: bool,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    can_wiki: bool,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    can_view_edit_history: bool,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    wiki: bool,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    user_deleted: bool,
    #[serde(default)]
    edit_reason: Option<String>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    bookmarked: bool,
    #[serde(default)]
    bookmark_id: Option<u64>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    reactions: Vec<RawPostReaction>,
    #[serde(default)]
    current_user_reaction: Option<RawPostReaction>,
    #[serde(default)]
    raw: Option<String>,
    #[serde(default)]
    boosts: Option<Vec<RawPostBoost>>,
    #[serde(default)]
    can_boost: Option<bool>,
    #[serde(default)]
    deleted_at: Option<String>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    hidden: bool,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    polls: Vec<PostPoll>,
    #[serde(default, deserialize_with = "deserialize_null_polls_votes")]
    polls_votes: HashMap<String, Vec<String>>,
    #[serde(default)]
    version: Option<u32>,
}

fn default_post_type() -> u32 {
    1
}

#[derive(Debug, Deserialize)]
struct RawPostStream {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    stream: Vec<u64>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    posts: Vec<RawPostItem>,
    #[serde(
        default,
        rename = "isMegaTopic",
        alias = "is_mega_topic",
        deserialize_with = "deserialize_null_default"
    )]
    is_mega_topic: bool,
    #[serde(
        default,
        rename = "lastId",
        alias = "last_id",
        deserialize_with = "deserialize_optional_u64"
    )]
    last_id: Option<u64>,
}

#[derive(Debug, Deserialize)]
struct RawTopicParticipant {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    id: i64,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    username: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    avatar_template: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    post_count: u32,
}

#[derive(Debug, Deserialize)]
struct RawTopicCreatedBy {
    #[serde(default, deserialize_with = "deserialize_optional_u64")]
    id: Option<u64>,
    #[serde(default)]
    username: Option<String>,
    #[serde(default)]
    name: Option<String>,
}

#[derive(Debug, Deserialize)]
struct RawTopicDetails {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    participants: Vec<RawTopicParticipant>,
    #[serde(default)]
    notification_level: Option<u8>,
    #[serde(default)]
    created_by: Option<RawTopicCreatedBy>,
    #[serde(default)]
    can_create_post: Option<bool>,
    #[serde(default)]
    can_edit: Option<bool>,
}

#[derive(Debug, Deserialize)]
struct RawTopicTimer {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    status_type: String,
    #[serde(default, deserialize_with = "deserialize_null_duration_minutes")]
    duration_minutes: u32,
    #[serde(default)]
    execute_at: Option<String>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    based_on_last_post: bool,
    #[serde(default, deserialize_with = "deserialize_optional_u32")]
    category_id: Option<u32>,
}

#[derive(Debug, Deserialize)]
struct RawTopicBookmark {
    #[serde(default)]
    id: Option<u64>,
    #[serde(default)]
    bookmarkable_id: Option<u64>,
    #[serde(default)]
    bookmarkable_type: Option<String>,
}

#[derive(Debug, Deserialize)]
struct RawTopicDetailEnvelope {
    id: u64,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    title: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    slug: String,
    #[serde(default)]
    category_id: Option<u32>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    posts_count: u32,
    #[serde(default)]
    last_read_post_number: Option<u32>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    highest_post_number: u32,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    views: u32,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    like_count: u32,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    participant_count: u32,
    #[serde(default)]
    details: Option<RawTopicDetails>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    bookmarked: bool,
    #[serde(default)]
    bookmark_id: Option<u64>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    bookmarks: Vec<RawTopicBookmark>,
    #[serde(default)]
    draft_sequence: Option<u32>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    created_at: String,
    #[serde(default)]
    last_posted_at: Option<String>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    closed: bool,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    archived: bool,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    has_accepted_answer: bool,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    tags: Vec<RawTag>,
    #[serde(default)]
    post_stream: Option<RawPostStream>,
    #[serde(
        default,
        rename = "isMegaTopic",
        alias = "is_mega_topic",
        deserialize_with = "deserialize_null_default"
    )]
    is_mega_topic: bool,
    #[serde(
        default,
        rename = "lastId",
        alias = "last_id",
        deserialize_with = "deserialize_optional_u64"
    )]
    last_id: Option<u64>,
    #[serde(default)]
    archetype: Option<String>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pm_with_non_human_user: bool,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    slow_mode_seconds: u32,
    #[serde(default)]
    slow_mode_enabled_until: Option<String>,
    #[serde(default)]
    topic_timer: Option<RawTopicTimer>,
    #[serde(default, deserialize_with = "deserialize_optional_u32")]
    reply_cost: Option<u32>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    is_warning: bool,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    queued_posts_count: u32,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pending_posts: Vec<serde_json::Value>,
}

#[derive(Debug, Deserialize)]
struct RawPostsStreamEnvelope {
    #[serde(default)]
    post_stream: Option<RawPostStream>,
}

/// 解析 `/session/current.json` 响应体。
pub fn parse_current_session_json(json: &str) -> Result<Option<CurrentUser>, serde_json::Error> {
    let envelope: CurrentSessionEnvelope = serde_json::from_str(json)?;
    Ok(envelope.current_user)
}

/// 清洗可选字符串：去除首尾空白并将空串归一为 `None`。
fn clean_optional_str(raw: Option<String>) -> Option<String> {
    raw.map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

/// 从 JSON 值（整数、浮点数或数字字符串）提取正整数限制。
fn parse_positive_u32(val: &serde_json::Value) -> Option<u32> {
    if let Some(n) = val.as_u64() {
        return u32::try_from(n).ok().filter(|&v| v > 0);
    }
    if let Some(n) = val.as_i64() {
        return u32::try_from(n).ok().filter(|&v| v > 0);
    }
    if let Some(n) = val.as_f64()
        && n.is_finite()
        && n > 0.0
    {
        let truncated = n.trunc() as u64;
        return u32::try_from(truncated).ok().filter(|&v| v > 0);
    }
    val.as_str()
        .map(str::trim)
        .and_then(|s| s.parse::<u32>().ok())
        .filter(|&v| v > 0)
}

fn read_category_min_field(
    direct: Option<&serde_json::Value>,
    custom_fields: &serde_json::Value,
    cf_keys: &[&str],
) -> Option<u32> {
    if let Some(v) = direct.and_then(parse_positive_u32) {
        return Some(v);
    }
    let obj = custom_fields.as_object()?;
    for key in cf_keys {
        if let Some(v) = obj.get(*key).and_then(parse_positive_u32) {
            return Some(v);
        }
    }
    None
}

/// 解析 `/site.json` 响应体。
pub fn parse_site_info_json(json: &str, base_url: &str) -> Result<SiteInfo, serde_json::Error> {
    let raw: SiteJsonEnvelope = serde_json::from_str(json)?;
    let mut categories: Vec<SiteCategory> = raw
        .categories
        .into_iter()
        .map(|c| {
            let uploaded_logo_url = c
                .uploaded_logo
                .and_then(|logo| resolve_site_url(&logo.url, base_url));
            let min_post_length = read_category_min_field(
                c.min_post_length.as_ref(),
                &c.custom_fields,
                &["warden_min_post_length", "min_post_length"],
            );
            let min_first_post_length = read_category_min_field(
                c.min_first_post_length.as_ref(),
                &c.custom_fields,
                &["warden_min_first_post_length", "min_first_post_length"],
            );
            let topic_template = c.topic_template.filter(|s| !s.trim().is_empty());
            let required_tag_groups = c
                .required_tag_groups
                .into_iter()
                .filter_map(|g| {
                    let name = g.name.trim().to_string();
                    (!name.is_empty()).then_some(RequiredTagGroup {
                        name,
                        min_count: g.min_count.max(1),
                    })
                })
                .collect();
            let tag_restrictions_known = c.allowed_tags.is_some() && c.allowed_tag_groups.is_some();
            let allowed_tag_items: Vec<SiteTopTag> = c
                .allowed_tags
                .unwrap_or_default()
                .into_iter()
                .filter_map(RawTag::into_top_tag)
                .collect();
            let allowed_tags = allowed_tag_items
                .iter()
                .map(|t| t.display_name().to_string())
                .filter(|s| !s.is_empty())
                .collect();
            let allowed_tag_groups = c
                .allowed_tag_groups
                .unwrap_or_default()
                .into_iter()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect();
            let allow_global_tags = c.allow_global_tags.unwrap_or(true);
            SiteCategory {
                id: c.id,
                name: c.name,
                slug: c.slug,
                color: c.color,
                text_color: c.text_color,
                topic_count: c.topic_count,
                parent_category_id: c.parent_category_id,
                position: c.position,
                description_text: c.description_text,
                has_children: c.has_children,
                read_restricted: c.read_restricted,
                uploaded_logo_url,
                icon: clean_optional_str(c.icon),
                topic_template,
                minimum_required_tags: c.minimum_required_tags,
                required_tag_groups,
                allowed_tags,
                allowed_tag_items,
                allowed_tag_groups,
                allow_global_tags,
                tag_restrictions_known,
                permission: c.permission,
                min_post_length,
                min_first_post_length,
                create_as_post_voting_default: c.create_as_post_voting_default,
                only_post_voting_in_this_category: c.only_post_voting_in_this_category,
                custom_fields: c.custom_fields,
            }
        })
        .collect();
    categories.sort_by_key(|c| (c.position, c.id));
    let top_tags = raw
        .top_tags
        .into_iter()
        .filter_map(RawTag::into_top_tag)
        .collect();
    Ok(SiteInfo {
        categories,
        top_tags,
        can_tag_topics: raw.can_tag_topics,
        can_create_tag: raw.can_create_tag,
    })
}

/// 解析话题列表 JSON（如 `/latest.json`）。
pub fn parse_topic_list_json(
    json: &str,
    base_url: &str,
    requested_page: u32,
) -> Result<TopicListPage, serde_json::Error> {
    let raw: RawTopicListResponse = serde_json::from_str(json)?;
    let user_map: HashMap<i64, RawTopicUser> =
        raw.users.into_iter().map(|u| (u.id, u)).collect();

    let Some(list_body) = raw.topic_list else {
        return Ok(TopicListPage {
            topics: Vec::new(),
            has_more: false,
            next_page: requested_page + 1,
        });
    };

    let has_more = list_body
        .more_topics_url
        .as_deref()
        .map(|s| !s.trim().is_empty())
        .unwrap_or(false);

    let topics = list_body
        .topics
        .into_iter()
        .map(|t| {
            let trusted_op = resolve_trusted_original_poster(&t.posters, &user_map);
            let op_username =
                trusted_op.and_then(|u| clean_optional_str(Some(u.username.clone())));
            let author =
                trusted_op.or_else(|| resolve_original_poster(&t.posters, &user_map));
            let author_username = author
                .map(|u| u.username.clone())
                .or_else(|| t.last_poster_username.clone())
                .unwrap_or_else(|| "未知用户".to_string());
            let author_name = author.and_then(|u| clean_optional_str(u.name.clone()));
            let author_avatar_url =
                author.and_then(|u| resolve_avatar_url(&u.avatar_template, base_url, 96));

            let created_at = t.created_at.unwrap_or_default();
            let last_posted_at = t
                .last_posted_at
                .unwrap_or_else(|| created_at.clone());
            let bumped_at = t
                .bumped_at
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .or_else(|| {
                    (!last_posted_at.trim().is_empty()).then(|| last_posted_at.clone())
                });
            let tags = t
                .tags
                .into_iter()
                .map(RawTag::into_name)
                .filter(|s| !s.trim().is_empty())
                .collect();

            TopicListItem {
                id: t.id,
                title: t.title,
                slug: t.slug,
                category_id: t.category_id.unwrap_or(0),
                posts_count: t.posts_count,
                reply_count: t.reply_count,
                views: t.views,
                like_count: t.like_count,
                excerpt: t.excerpt.map(|e| clean_excerpt_text(&e)).filter(|e| !e.is_empty()),
                created_at,
                last_posted_at,
                bumped_at,
                author_username,
                op_username,
                author_name,
                author_avatar_url,
                last_poster_username: t.last_poster_username,
                pinned: t.pinned,
                closed: t.closed,
                archived: t.archived,
                unseen: t.unseen,
                unread_posts: t.unread_posts,
                new_posts: t.new_posts,
                last_read_post_number: t.last_read_post_number,
                highest_post_number: t.highest_post_number.max(t.posts_count),
                notification_level: t.notification_level.map(|lvl| lvl.min(3)),
                has_accepted_answer: t.has_accepted_answer,
                tags,
                jump_post_number: None,
            }
        })
        .collect();

    Ok(TopicListPage {
        topics,
        has_more,
        next_page: requested_page + 1,
    })
}

/// 解析话题详情 JSON（`/t/{id}.json`）。
pub fn parse_topic_detail_json(
    json: &str,
    base_url: &str,
) -> Result<TopicDetailData, serde_json::Error> {
    let raw: RawTopicDetailEnvelope = serde_json::from_str(json)?;
    let stream = raw.post_stream.unwrap_or(RawPostStream {
        stream: Vec::new(),
        posts: Vec::new(),
        is_mega_topic: false,
        last_id: None,
    });
    let is_mega_topic = stream.is_mega_topic || raw.is_mega_topic;
    let stream_last_id = stream
        .last_id
        .or(raw.last_id)
        .or_else(|| stream.stream.last().copied());

    let mut topic_bookmarked = raw.bookmarked;
    let mut topic_bookmark_id = raw.bookmark_id;
    let mut post_bookmark_map: HashMap<u64, u64> = HashMap::new();
    for bm in &raw.bookmarks {
        match bm.bookmarkable_type.as_deref() {
            Some("Topic") => {
                topic_bookmarked = true;
                if topic_bookmark_id.is_none() {
                    topic_bookmark_id = bm.id;
                }
            }
            Some("Post") => {
                if let (Some(target_id), Some(bm_id)) = (bm.bookmarkable_id, bm.id) {
                    post_bookmark_map.insert(target_id, bm_id);
                }
            }
            _ => {}
        }
    }
    if topic_bookmark_id.is_some() {
        topic_bookmarked = true;
    }

    let posts = stream
        .posts
        .into_iter()
        .map(|p| {
            let mut post = convert_raw_post(p, base_url);
            if let Some(&bm_id) = post_bookmark_map.get(&post.id) {
                post.bookmarked = true;
                post.bookmark_id.get_or_insert(bm_id);
            }
            post
        })
        .collect();
    let tag_items: Vec<SiteTopTag> = raw
        .tags
        .into_iter()
        .filter_map(RawTag::into_top_tag)
        .collect();
    let tags = tag_items
        .iter()
        .map(|t| t.display_name().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    let last_posted_at = raw.last_posted_at.unwrap_or_else(|| raw.created_at.clone());
    let mut notification_level = 1u8;
    let mut created_by_user_id: Option<u64> = None;
    let mut created_by_username: Option<String> = None;
    let mut created_by_name: Option<String> = None;
    let (can_create_post, can_edit, participants) = match raw.details {
        Some(d) => {
            if let Some(level) = d.notification_level {
                notification_level = level.min(3);
            }
            if let Some(creator) = d.created_by {
                created_by_user_id = creator.id;
                created_by_username = clean_optional_str(creator.username);
                created_by_name = clean_optional_str(creator.name);
            }
            let can_create_post = d.can_create_post == Some(true);
            let can_edit = d.can_edit == Some(true);
            let participants = d
                .participants
                .into_iter()
                .take(8)
                .map(|p| TopicParticipant {
                    id: p.id,
                    username: p.username,
                    name: clean_optional_str(p.name),
                    avatar_url: resolve_avatar_url(&p.avatar_template, base_url, 96),
                    post_count: p.post_count,
                })
                .collect();
            (can_create_post, can_edit, participants)
        }
        None => (true, false, Vec::new()),
    };
    let participant_count = if raw.participant_count == 0 && !participants.is_empty() {
        participants.len() as u32
    } else {
        raw.participant_count
    };
    let archetype = clean_optional_str(raw.archetype).unwrap_or_else(default_topic_archetype);
    let slow_mode_enabled_until = clean_optional_str(raw.slow_mode_enabled_until);
    let topic_timer = raw.topic_timer.and_then(|t| {
        let status_type = t.status_type.trim().to_string();
        let execute_at = clean_optional_str(t.execute_at);
        if status_type.is_empty() && execute_at.is_none() && t.duration_minutes == 0 {
            None
        } else {
            Some(TopicTimerInfo {
                status_type,
                duration_minutes: t.duration_minutes,
                execute_at,
                based_on_last_post: t.based_on_last_post,
                category_id: t.category_id,
            })
        }
    });
    let pending_posts: Vec<PendingPost> = raw
        .pending_posts
        .iter()
        .filter_map(|v| parse_pending_post_value_with_topic(v, Some(raw.id)))
        .collect();

    Ok(TopicDetailData {
        id: raw.id,
        title: raw.title,
        slug: raw.slug,
        category_id: raw.category_id.unwrap_or(0),
        posts_count: raw.posts_count,
        last_read_post_number: raw.last_read_post_number,
        highest_post_number: raw.highest_post_number.max(raw.posts_count),
        views: raw.views,
        like_count: raw.like_count,
        participant_count,
        participants,
        created_by_user_id,
        created_by_username,
        created_by_name,
        notification_level,
        bookmarked: topic_bookmarked,
        bookmark_id: topic_bookmark_id,
        draft_sequence: raw.draft_sequence.unwrap_or(0),
        created_at: raw.created_at,
        last_posted_at,
        closed: raw.closed,
        archived: raw.archived,
        has_accepted_answer: raw.has_accepted_answer,
        tags,
        tag_items,
        stream_post_ids: stream.stream,
        posts,
        is_mega_topic,
        stream_last_id,
        can_create_post,
        can_edit,
        archetype,
        pm_with_non_human_user: raw.pm_with_non_human_user,
        slow_mode_seconds: raw.slow_mode_seconds,
        slow_mode_enabled_until,
        topic_timer,
        reply_cost: raw.reply_cost,
        is_warning: raw.is_warning,
        queued_posts_count: raw.queued_posts_count,
        pending_posts,
    })
}

#[derive(Debug, Deserialize)]
struct RawReadonlyPostItem {
    id: u64,
    #[serde(default, deserialize_with = "deserialize_optional_u64")]
    topic_id: Option<u64>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    post_number: u32,
    #[serde(default, deserialize_with = "deserialize_optional_u64")]
    user_id: Option<u64>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    username: String,
    #[serde(default)]
    reply_to_post_number: Option<u32>,
    #[serde(default)]
    raw: Option<String>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    created_at: String,
}

impl RawReadonlyPostItem {
    fn into_snapshot(self, fallback_topic_id: Option<u64>) -> ReadonlyPostSnapshot {
        ReadonlyPostSnapshot {
            id: self.id,
            topic_id: self.topic_id.or(fallback_topic_id),
            post_number: self.post_number,
            user_id: self.user_id,
            username: self.username.trim().to_string(),
            reply_to_post_number: self.reply_to_post_number,
            raw: clean_optional_str(self.raw),
            created_at: self.created_at.trim().to_string(),
        }
    }
}

/// 解析 `/t/{id}.json?track_visit=false` 返回的无副作用只读话题流对账快照。
pub fn parse_readonly_topic_stream_json(
    json: &str,
) -> Result<ReadonlyTopicStreamSnapshot, serde_json::Error> {
    #[derive(Debug, Deserialize)]
    struct RawReadonlyPostStream {
        #[serde(default, deserialize_with = "deserialize_null_default")]
        stream: Vec<u64>,
        #[serde(default, deserialize_with = "deserialize_null_default")]
        posts: Vec<RawReadonlyPostItem>,
        #[serde(
            default,
            rename = "isMegaTopic",
            alias = "is_mega_topic",
            deserialize_with = "deserialize_null_default"
        )]
        is_mega_topic: bool,
        #[serde(
            default,
            rename = "lastId",
            alias = "last_id",
            deserialize_with = "deserialize_optional_u64"
        )]
        last_id: Option<u64>,
    }

    #[derive(Debug, Deserialize)]
    struct RawReadonlyTopicEnvelope {
        id: u64,
        #[serde(default, deserialize_with = "deserialize_null_default")]
        posts_count: u32,
        #[serde(default, deserialize_with = "deserialize_null_default")]
        highest_post_number: u32,
        #[serde(default)]
        post_stream: Option<RawReadonlyPostStream>,
        #[serde(
            default,
            rename = "isMegaTopic",
            alias = "is_mega_topic",
            deserialize_with = "deserialize_null_default"
        )]
        is_mega_topic: bool,
        #[serde(
            default,
            rename = "lastId",
            alias = "last_id",
            deserialize_with = "deserialize_optional_u64"
        )]
        last_id: Option<u64>,
        #[serde(default, deserialize_with = "deserialize_null_default")]
        pending_posts: Vec<serde_json::Value>,
    }

    let raw: RawReadonlyTopicEnvelope = serde_json::from_str(json)?;
    let ps = raw.post_stream.unwrap_or(RawReadonlyPostStream {
        stream: Vec::new(),
        posts: Vec::new(),
        is_mega_topic: false,
        last_id: None,
    });
    let is_mega_topic = ps.is_mega_topic || raw.is_mega_topic;
    let stream_last_id = ps
        .last_id
        .or(raw.last_id)
        .or_else(|| ps.stream.last().copied());
    let posts = ps
        .posts
        .into_iter()
        .map(|p| p.into_snapshot(Some(raw.id)))
        .collect();
    let pending_posts = raw
        .pending_posts
        .iter()
        .filter_map(|v| parse_pending_post_value_with_topic(v, Some(raw.id)))
        .collect();
    Ok(ReadonlyTopicStreamSnapshot {
        topic_id: raw.id,
        stream_post_ids: ps.stream,
        highest_post_number: raw.highest_post_number.max(raw.posts_count),
        posts,
        is_mega_topic,
        stream_last_id,
        pending_posts,
    })
}

/// 解析 `/posts/{post_id}.json`（兼容顶层或 `post` 包裹）返回的单楼层轻量对账快照。
pub fn parse_readonly_post_json(
    json: &str,
) -> Result<ReadonlyPostSnapshot, serde_json::Error> {
    let val: serde_json::Value = serde_json::from_str(json)?;
    let post_val = val.get("post").cloned().unwrap_or(val);
    let raw: RawReadonlyPostItem = serde_json::from_value(post_val)?;
    Ok(raw.into_snapshot(None))
}

/// 解析 `/t/{id}/posts.json` 增量楼层响应。
pub fn parse_post_stream_json(
    json: &str,
    base_url: &str,
) -> Result<Vec<TopicPost>, serde_json::Error> {
    let raw: RawPostsStreamEnvelope = serde_json::from_str(json)?;
    let posts = raw
        .post_stream
        .map(|ps| {
            ps.posts
                .into_iter()
                .map(|p| convert_raw_post(p, base_url))
                .collect()
        })
        .unwrap_or_default();
    Ok(posts)
}

/// 解析单条帖子响应（`/posts/{id}.json` 或含 `{ "post": ... }` 外壳的响应）。
pub fn parse_single_post_json(
    json: &str,
    base_url: &str,
) -> Result<TopicPost, serde_json::Error> {
    let val: serde_json::Value = serde_json::from_str(json)?;
    let post_val = val.get("post").cloned().unwrap_or(val);
    let raw: RawPostItem = serde_json::from_value(post_val)?;
    Ok(convert_raw_post(raw, base_url))
}

/// 解析楼层子回复列表响应（`GET /posts/{id}/replies.json`，兼容顶层数组或 `replies` 包裹）。
pub fn parse_post_replies_json(
    json: &str,
    base_url: &str,
) -> Result<Vec<TopicPost>, serde_json::Error> {
    let val: serde_json::Value = serde_json::from_str(json)?;
    let items: Vec<RawPostItem> = if let Some(arr) = val.get("replies") {
        serde_json::from_value(arr.clone())?
    } else {
        serde_json::from_value(val)?
    };
    Ok(items
        .into_iter()
        .map(|raw| convert_raw_post(raw, base_url))
        .collect())
}

/// 解析发帖/回帖响应，统一提取新楼层、话题 ID、草稿序列号及审核队列标记。
pub fn parse_create_post_response(json: &str, base_url: &str) -> Result<CreatePostOutcome, String> {
    let val: serde_json::Value =
        serde_json::from_str(json).map_err(|e| format!("响应 JSON 解析失败: {e}"))?;

    if val.get("action").and_then(|a| a.as_str()) == Some("enqueued") {
        let pending_post = val.get("pending_post").and_then(parse_pending_post_value);
        let pending_count = val
            .get("pending_count")
            .and_then(|c| c.as_u64())
            .unwrap_or(1) as u32;
        let topic_id = pending_post.as_ref().and_then(|p| p.topic_id);
        return Ok(CreatePostOutcome {
            post: None,
            topic_id,
            enqueued: true,
            pending_count,
            draft_sequence: None,
            pending_post,
        });
    }

    if val.get("success").and_then(|s| s.as_bool()) == Some(false) {
        let err_msg = extract_error_list(&val).unwrap_or_else(|| "发帖或回复被服务端拒绝".into());
        return Err(err_msg);
    }

    let draft_sequence = val
        .get("target")
        .and_then(|t| t.get("draft_sequence"))
        .or_else(|| val.get("draft_sequence"))
        .and_then(|n| n.as_u64())
        .map(|n| n as u32);

    let post_val = val.get("post").filter(|v| v.is_object()).cloned().or_else(|| {
        if val.get("id").is_some() && val.get("post_number").is_some() {
            Some(val.clone())
        } else {
            None
        }
    });

    let post_topic_id = post_val
        .as_ref()
        .and_then(|p| p.get("topic_id"))
        .and_then(|id| id.as_u64());
    let top_topic_id = val.get("topic_id").and_then(|id| id.as_u64());

    let post = match post_val {
        Some(pv) => Some(
            serde_json::from_value::<RawPostItem>(pv)
                .map(|r| convert_raw_post(r, base_url))
                .map_err(|e| format!("解析新建帖子字段失败: {e}"))?,
        ),
        None => None,
    };

    if post.is_none() && top_topic_id.is_none() {
        return Err(extract_error_list(&val).unwrap_or_else(|| "服务端未返回帖子对象或话题 ID".into()));
    }

    Ok(CreatePostOutcome {
        post,
        topic_id: post_topic_id.or(top_topic_id),
        enqueued: false,
        pending_count: 0,
        draft_sequence,
        pending_post: None,
    })
}

pub(crate) fn extract_error_list(val: &serde_json::Value) -> Option<String> {
    if let Some(arr) = val.get("errors").and_then(|e| e.as_array()) {
        let joined: Vec<&str> = arr
            .iter()
            .filter_map(|v| v.as_str().map(str::trim).filter(|s| !s.is_empty()))
            .collect();
        if !joined.is_empty() {
            return Some(joined.join("；"));
        }
    }
    val.get("error")
        .and_then(|e| e.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// 解析切换表情回应响应（`/discourse-reactions/posts/{id}/custom-reactions/{name}/toggle.json`）。
pub fn parse_reaction_toggle_json(json: &str) -> Result<ReactionToggleResult, serde_json::Error> {
    #[derive(Debug, Deserialize)]
    struct RawToggleEnvelope {
        #[serde(default)]
        reactions: Vec<RawPostReaction>,
        #[serde(default)]
        current_user_reaction: Option<RawPostReaction>,
    }

    let raw: RawToggleEnvelope = serde_json::from_str(json)?;
    Ok(ReactionToggleResult {
        reactions: raw
            .reactions
            .into_iter()
            .filter(|r| r.count > 0 && !r.id.is_empty())
            .map(|r| PostReaction {
                id: r.id,
                count: r.count,
            })
            .collect(),
        current_user_reaction: raw
            .current_user_reaction
            .map(|r| r.id)
            .filter(|s| !s.is_empty()),
    })
}

/// 解析全站搜索结果（`/search.json`）。
pub fn parse_global_search_json(
    json: &str,
    base_url: &str,
) -> Result<GlobalSearchResult, serde_json::Error> {
    #[derive(Debug, Deserialize)]
    struct RawSearchTopic {
        id: u64,
        #[serde(default)]
        title: String,
        #[serde(default)]
        category_id: Option<u32>,
    }
    #[derive(Debug, Deserialize)]
    struct RawSearchPost {
        id: u64,
        #[serde(default)]
        topic_id: Option<u64>,
        #[serde(default = "default_post_type")]
        post_number: u32,
        #[serde(default)]
        username: String,
        #[serde(default)]
        name: Option<String>,
        #[serde(default)]
        avatar_template: String,
        #[serde(default)]
        blurb: String,
        #[serde(default)]
        created_at: String,
    }
    #[derive(Debug, Deserialize)]
    struct RawSearchUser {
        id: i64,
        #[serde(default)]
        username: String,
        #[serde(default)]
        name: Option<String>,
        #[serde(default)]
        avatar_template: String,
    }
    #[derive(Debug, Deserialize)]
    struct RawGroupedResult {
        #[serde(default)]
        more_posts: Option<bool>,
        #[serde(default)]
        more_full_page_results: Option<bool>,
    }
    #[derive(Debug, Deserialize)]
    struct RawSearchEnvelope {
        #[serde(default)]
        posts: Vec<RawSearchPost>,
        #[serde(default)]
        topics: Vec<RawSearchTopic>,
        #[serde(default)]
        users: Vec<RawSearchUser>,
        #[serde(default)]
        grouped_search_result: Option<RawGroupedResult>,
    }

    let raw: RawSearchEnvelope = serde_json::from_str(json)?;
    let topic_map: HashMap<u64, RawSearchTopic> =
        raw.topics.into_iter().map(|t| (t.id, t)).collect();

    let posts = raw
        .posts
        .into_iter()
        .filter_map(|p| {
            let tid = p.topic_id?;
            let topic_info = topic_map.get(&tid);
            Some(SearchPostHit {
                post_id: p.id,
                topic_id: tid,
                post_number: p.post_number,
                username: p.username,
                name: clean_optional_str(p.name),
                avatar_url: resolve_avatar_url(&p.avatar_template, base_url, 96),
                blurb: clean_excerpt_text(&p.blurb),
                created_at: p.created_at,
                topic_title: topic_info
                    .map(|t| t.title.clone())
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| format!("话题 #{tid}")),
                category_id: topic_info.and_then(|t| t.category_id),
            })
        })
        .collect();

    let users = raw
        .users
        .into_iter()
        .map(|u| SearchUserHit {
            id: u.id,
            username: u.username,
            name: clean_optional_str(u.name),
            avatar_url: resolve_avatar_url(&u.avatar_template, base_url, 96),
        })
        .collect();

    let has_more_posts = raw
        .grouped_search_result
        .map(|g| g.more_full_page_results.unwrap_or(false) || g.more_posts.unwrap_or(false))
        .unwrap_or(false);

    Ok(GlobalSearchResult {
        posts,
        users,
        has_more_posts,
    })
}

#[allow(clippy::too_many_arguments)]
fn build_notification_item_from_fields(
    id: u64,
    notification_type: u32,
    read: bool,
    created_at: String,
    topic_id: Option<u64>,
    post_number: Option<u32>,
    slug: Option<String>,
    fancy_title: Option<String>,
    acting_user_avatar_template: Option<&str>,
    fallback_topic_title: Option<String>,
    fallback_acting_username: Option<String>,
    fallback_excerpt: Option<&str>,
    data: &serde_json::Value,
    base_url: &str,
) -> NotificationItem {
    let parsed_data_owned: serde_json::Value;
    let data_obj = match data {
        serde_json::Value::String(s) => {
            parsed_data_owned = serde_json::from_str::<serde_json::Value>(s)
                .unwrap_or(serde_json::Value::Null);
            &parsed_data_owned
        }
        other => other,
    };
    let topic_title = data_obj
        .get("topic_title")
        .and_then(|v| v.as_str())
        .map(str::to_string)
        .or(fancy_title)
        .or(fallback_topic_title)
        .map(|s| clean_excerpt_text(&s))
        .filter(|s| !s.is_empty());
    let acting_username = data_obj
        .get("display_username")
        .or_else(|| data_obj.get("username"))
        .or_else(|| data_obj.get("original_username"))
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .or_else(|| {
            fallback_acting_username
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
        });
    let avatar_tmpl = acting_user_avatar_template
        .or_else(|| {
            data_obj
                .get("acting_user_avatar_template")
                .or_else(|| data_obj.get("avatar_template"))
                .and_then(|v| v.as_str())
        })
        .unwrap_or("");
    let excerpt = data_obj
        .get("badge_name")
        .or_else(|| data_obj.get("boost_raw"))
        .or_else(|| data_obj.get("group_name"))
        .or_else(|| data_obj.get("excerpt"))
        .or_else(|| data_obj.get("message"))
        .and_then(|v| v.as_str())
        .or(fallback_excerpt)
        .map(clean_excerpt_text)
        .filter(|s| !s.is_empty());

    NotificationItem {
        id,
        notification_type,
        read,
        created_at,
        topic_id,
        post_number,
        slug: clean_optional_str(slug),
        topic_title,
        acting_username,
        avatar_url: resolve_avatar_url(avatar_tmpl, base_url, 96),
        excerpt,
    }
}

/// 将单条通知 JSON 值解析为强类型 `NotificationItem`（严格校验正数 ID 并过滤非正数话题/楼层号）。
pub(crate) fn parse_notification_item_from_value(
    val: &serde_json::Value,
    base_url: &str,
) -> Option<NotificationItem> {
    let obj = val.as_object()?;
    let id = obj.get("id").and_then(parse_value_u64).filter(|&n| n > 0)?;
    let notification_type = obj
        .get("notification_type")
        .and_then(parse_value_u32)
        .unwrap_or(0);
    let read = obj.get("read").and_then(|v| v.as_bool()).unwrap_or(false);
    let created_at = obj
        .get("created_at")
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_string())
        .unwrap_or_default();
    let topic_id = obj.get("topic_id").and_then(parse_value_u64).filter(|&n| n > 0);
    let post_number = obj
        .get("post_number")
        .and_then(parse_value_u32)
        .filter(|&n| n > 0);
    let slug = obj.get("slug").and_then(|v| v.as_str()).map(str::to_string);
    let fancy_title = obj
        .get("fancy_title")
        .and_then(|v| v.as_str())
        .map(str::to_string);
    let acting_user_avatar_template = obj
        .get("acting_user_avatar_template")
        .and_then(|v| v.as_str());
    let fallback_topic_title = obj
        .get("topic_title")
        .and_then(|v| v.as_str())
        .map(str::to_string);
    let fallback_acting_username = obj
        .get("acting_username")
        .or_else(|| obj.get("username"))
        .and_then(|v| v.as_str())
        .map(str::to_string);
    let fallback_excerpt = obj.get("excerpt").and_then(|v| v.as_str());
    let data = obj.get("data").unwrap_or(&serde_json::Value::Null);

    Some(build_notification_item_from_fields(
        id,
        notification_type,
        read,
        created_at,
        topic_id,
        post_number,
        slug,
        fancy_title,
        acting_user_avatar_template,
        fallback_topic_title,
        fallback_acting_username,
        fallback_excerpt,
        data,
        base_url,
    ))
}

/// 解析用户通知列表 JSON（`/notifications.json`）。
pub fn parse_notifications_json(
    json: &str,
    base_url: &str,
) -> Result<NotificationListData, serde_json::Error> {
    #[derive(Debug, Deserialize)]
    struct RawNotification {
        id: u64,
        #[serde(default)]
        notification_type: u32,
        #[serde(default)]
        read: bool,
        #[serde(default)]
        created_at: String,
        #[serde(default)]
        topic_id: Option<u64>,
        #[serde(default)]
        post_number: Option<u32>,
        #[serde(default)]
        slug: Option<String>,
        #[serde(default)]
        fancy_title: Option<String>,
        #[serde(default)]
        acting_user_avatar_template: Option<String>,
        #[serde(default)]
        data: serde_json::Value,
    }
    #[derive(Debug, Deserialize)]
    struct RawNotificationEnvelope {
        #[serde(default)]
        notifications: Vec<RawNotification>,
        #[serde(default)]
        total_rows_notifications: Option<usize>,
    }

    let raw: RawNotificationEnvelope = serde_json::from_str(json)?;
    let total_rows_explicit = raw.total_rows_notifications.is_some();
    let total = raw.total_rows_notifications.unwrap_or(raw.notifications.len());
    let notifications = raw
        .notifications
        .into_iter()
        .map(|n| {
            build_notification_item_from_fields(
                n.id,
                n.notification_type,
                n.read,
                n.created_at,
                n.topic_id,
                n.post_number,
                n.slug,
                n.fancy_title,
                n.acting_user_avatar_template.as_deref(),
                None,
                None,
                None,
                &n.data,
                base_url,
            )
        })
        .collect();

    Ok(NotificationListData {
        notifications,
        total_rows: total,
        total_rows_explicit,
    })
}

/// 解析 MessageBus `/message-bus/{client_id}/poll` 返回的 JSON 消息数组（兼容 `\n|\n` / `|` 多段分隔格式）。
pub fn parse_message_bus_events(json: &str) -> Result<Vec<MessageBusEvent>, serde_json::Error> {
    let trimmed = json.trim();
    if trimmed.is_empty() {
        return Ok(Vec::new());
    }
    match serde_json::from_str::<Vec<MessageBusEvent>>(trimmed) {
        Ok(events) => Ok(events),
        Err(first_err) => {
            if !trimmed.contains('|') {
                return Err(first_err);
            }
            parse_chunked_message_bus_events(trimmed)
        }
    }
}

fn parse_chunked_message_bus_events(
    input: &str,
) -> Result<Vec<MessageBusEvent>, serde_json::Error> {
    let mut events = Vec::new();
    let mut rest = input;
    while !rest.is_empty() {
        let mut stream =
            serde_json::Deserializer::from_str(rest).into_iter::<Vec<MessageBusEvent>>();
        let mut batch = match stream.next() {
            Some(Ok(batch)) => batch,
            Some(Err(err)) => return Err(err),
            None => break,
        };
        events.append(&mut batch);

        let tail = rest[stream.byte_offset()..].trim_start();
        if tail.is_empty() {
            break;
        }
        if !tail.starts_with('|') {
            return Err(<serde_json::Error as serde::de::Error>::custom(
                "unexpected trailing data after message bus payload",
            ));
        }
        rest = strip_message_bus_separators(tail);
    }
    Ok(events)
}

fn strip_message_bus_separators(mut s: &str) -> &str {
    loop {
        s = s.trim_start();
        if let Some(after_pipe) = s.strip_prefix('|') {
            s = after_pipe;
        } else {
            return s;
        }
    }
}

fn parse_value_u64(val: &serde_json::Value) -> Option<u64> {
    if let Some(n) = val.as_u64() {
        return Some(n);
    }
    if let Some(n) = val.as_i64() {
        return u64::try_from(n).ok();
    }
    val.as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .and_then(|s| s.parse::<u64>().ok())
}

fn parse_value_u32(val: &serde_json::Value) -> Option<u32> {
    parse_value_u64(val).and_then(|n| u32::try_from(n).ok())
}

fn parse_trimmed_text(val: &serde_json::Value) -> Option<String> {
    val.as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// 解析 MessageBus `/notification-alert/{uid}` 实时精准提醒载荷（兼容 JSON 数字或数字字符串，并 trim 文本）。
pub fn parse_notification_alert_payload(
    val: &serde_json::Value,
) -> Option<NotificationAlertPayload> {
    let parsed_owned: serde_json::Value;
    let obj = if let Some(map) = val.as_object() {
        map
    } else {
        let raw_str = val.as_str().map(str::trim).filter(|s| !s.is_empty())?;
        parsed_owned = serde_json::from_str::<serde_json::Value>(raw_str).ok()?;
        parsed_owned.as_object()?
    };

    let payload = NotificationAlertPayload {
        notification_type: obj.get("notification_type").and_then(parse_value_u32),
        topic_id: obj.get("topic_id").and_then(parse_value_u64),
        post_number: obj.get("post_number").and_then(parse_value_u32),
        post_id: obj.get("post_id").and_then(parse_value_u64),
        topic_title: obj.get("topic_title").and_then(parse_trimmed_text),
        excerpt: obj.get("excerpt").and_then(parse_trimmed_text),
        username: obj
            .get("username")
            .or_else(|| obj.get("display_username"))
            .and_then(parse_trimmed_text),
        post_url: obj.get("post_url").and_then(parse_trimmed_text),
        notification_id: obj
            .get("notification_id")
            .or_else(|| obj.get("id"))
            .and_then(parse_value_u64),
    };

    let has_any = payload.notification_type.is_some()
        || payload.topic_id.is_some()
        || payload.post_number.is_some()
        || payload.post_id.is_some()
        || payload.topic_title.is_some()
        || payload.excerpt.is_some()
        || payload.username.is_some()
        || payload.post_url.is_some()
        || payload.notification_id.is_some();
    has_any.then_some(payload)
}

fn resolve_object_value<'a>(
    val: &'a serde_json::Value,
    scratch: &'a mut Option<serde_json::Value>,
) -> Option<&'a serde_json::Value> {
    if val.is_object() {
        Some(val)
    } else if let Some(s) = val.as_str().map(str::trim).filter(|s| !s.is_empty()) {
        let parsed = serde_json::from_str::<serde_json::Value>(s).ok()?;
        if parsed.is_object() {
            Some(scratch.insert(parsed))
        } else {
            None
        }
    } else {
        None
    }
}

/// 解析 MessageBus `/notification/{uid}` 通道内嵌的 `last_notification` 条目：
/// - 若存在 `"notification"` 键（即使值为 `null`），仅解析该子对象且拒绝回退到外层，防止 `notification: null` 误解析；
/// - 否则若 `last_notification` 自身携带正数 `id`，兼容解析扁平结构。
pub fn parse_notification_channel_last_notification(
    val: &serde_json::Value,
    base_url: &str,
) -> Option<NotificationItem> {
    let mut outer_scratch = None;
    let obj = resolve_object_value(val, &mut outer_scratch)?.as_object()?;
    let last_val = obj.get("last_notification")?;

    let mut last_scratch = None;
    let resolved_last = resolve_object_value(last_val, &mut last_scratch)?;
    let last_obj = resolved_last.as_object()?;

    if let Some(inner) = last_obj.get("notification") {
        let mut inner_scratch = None;
        let resolved_inner = resolve_object_value(inner, &mut inner_scratch)?;
        return parse_notification_item_from_value(resolved_inner, base_url);
    }

    if let Some(last_id) = last_obj.get("id").and_then(parse_value_u64)
        && last_id > 0
    {
        return parse_notification_item_from_value(resolved_last, base_url);
    }

    None
}

/// 从 MessageBus `/notification/{uid}` 事件中解析 `recent: [[id, read], ...]` 状态数组。
pub fn parse_notification_channel_recent_read_states(val: &serde_json::Value) -> Vec<(u64, bool)> {
    let mut outer_scratch = None;
    let Some(obj) = resolve_object_value(val, &mut outer_scratch).and_then(|v| v.as_object())
    else {
        return Vec::new();
    };
    let Some(recent_val) = obj.get("recent") else {
        return Vec::new();
    };
    let mut recent_scratch = None;
    let arr = if let Some(a) = recent_val.as_array() {
        a
    } else if let Some(s) = recent_val.as_str().map(str::trim).filter(|s| !s.is_empty()) {
        let Ok(parsed) = serde_json::from_str::<serde_json::Value>(s) else {
            return Vec::new();
        };
        let Some(a) = recent_scratch.insert(parsed).as_array() else {
            return Vec::new();
        };
        a
    } else {
        return Vec::new();
    };
    let mut out = Vec::with_capacity(arr.len());
    for entry in arr {
        let Some(pair) = entry.as_array() else {
            continue;
        };
        if pair.len() < 2 {
            continue;
        }
        let Some(id) = parse_value_u64(&pair[0]).filter(|&n| n > 0) else {
            continue;
        };
        let read = pair[1]
            .as_bool()
            .or_else(|| pair[1].as_u64().map(|n| n != 0))
            .unwrap_or(false);
        out.push((id, read));
    }
    out
}

/// 解析 `/u/{username}.json` 用户资料响应体。
pub fn parse_user_profile_json(
    json: &str,
    base_url: &str,
) -> Result<UserProfile, serde_json::Error> {
    #[derive(Debug, Deserialize)]
    struct RawUserObj {
        #[serde(default)]
        id: i64,
        #[serde(default)]
        username: String,
        #[serde(default)]
        name: Option<String>,
        #[serde(default)]
        avatar_template: String,
        #[serde(default)]
        bio_excerpt: Option<String>,
        #[serde(default)]
        bio_raw: Option<String>,
        #[serde(default)]
        title: Option<String>,
        #[serde(default)]
        trust_level: u8,
        #[serde(default)]
        badge_count: u32,
        #[serde(default)]
        created_at: Option<String>,
        #[serde(default)]
        last_seen_at: Option<String>,
        #[serde(default)]
        gamification_score: Option<i64>,
    }
    #[derive(Debug, Deserialize)]
    struct RawUserEnvelope {
        user: Option<RawUserObj>,
    }

    let val: serde_json::Value = serde_json::from_str(json)?;
    let raw = if val.get("user").is_some() {
        let env: RawUserEnvelope = serde_json::from_value(val)?;
        env.user.unwrap_or(RawUserObj {
            id: 0,
            username: String::new(),
            name: None,
            avatar_template: String::new(),
            bio_excerpt: None,
            bio_raw: None,
            title: None,
            trust_level: 0,
            badge_count: 0,
            created_at: None,
            last_seen_at: None,
            gamification_score: None,
        })
    } else {
        serde_json::from_value(val)?
    };
    let bio = raw
        .bio_excerpt
        .or(raw.bio_raw)
        .map(|s| clean_excerpt_text(&s))
        .filter(|s| !s.is_empty());

    Ok(UserProfile {
        id: raw.id,
        username: raw.username,
        name: clean_optional_str(raw.name),
        avatar_url: resolve_avatar_url(&raw.avatar_template, base_url, 144),
        bio_excerpt: bio,
        title: clean_optional_str(raw.title),
        trust_level: raw.trust_level,
        badge_count: raw.badge_count,
        created_at: clean_optional_str(raw.created_at),
        last_seen_at: clean_optional_str(raw.last_seen_at),
        gamification_score: raw.gamification_score,
    })
}

/// 解析 `/u/{username}/summary.json` 个人统计摘要。
pub fn parse_user_summary_json(json: &str) -> Result<UserSummaryStats, serde_json::Error> {
    #[derive(Debug, Default, Deserialize)]
    struct RawSummary {
        #[serde(default, deserialize_with = "deserialize_null_default")]
        topics_entered: u32,
        #[serde(default, deserialize_with = "deserialize_null_default")]
        posts_read_count: u32,
        #[serde(default, deserialize_with = "deserialize_null_default")]
        days_visited: u32,
        #[serde(default, deserialize_with = "deserialize_null_default")]
        likes_given: u32,
        #[serde(default, deserialize_with = "deserialize_null_default")]
        likes_received: u32,
        #[serde(default, deserialize_with = "deserialize_null_default")]
        topic_count: u32,
        #[serde(default, deserialize_with = "deserialize_null_default")]
        post_count: u32,
        #[serde(default, deserialize_with = "deserialize_null_default")]
        time_read: u64,
        #[serde(default, deserialize_with = "deserialize_null_default")]
        bookmark_count: u32,
    }
    #[derive(Debug, Deserialize)]
    struct RawEnvelope {
        #[serde(default)]
        user_summary: Option<RawSummary>,
    }

    let env: RawEnvelope = serde_json::from_str(json)?;
    let s = env.user_summary.unwrap_or_default();
    Ok(UserSummaryStats {
        topics_entered: s.topics_entered,
        posts_read_count: s.posts_read_count,
        days_visited: s.days_visited,
        likes_given: s.likes_given,
        likes_received: s.likes_received,
        topic_count: s.topic_count,
        post_count: s.post_count,
        time_read_secs: s.time_read,
        bookmark_count: s.bookmark_count,
    })
}

/// 解析 `/u/{username}/bookmarks.json` 书签列表。
pub fn parse_user_bookmarks_json(json: &str) -> Result<Vec<BookmarkEntry>, serde_json::Error> {
    #[derive(Debug, Deserialize)]
    struct RawBookmark {
        id: u64,
        #[serde(default)]
        bookmarkable_id: Option<u64>,
        #[serde(default)]
        bookmarkable_type: Option<String>,
        #[serde(default)]
        topic_id: Option<u64>,
        #[serde(default)]
        linked_post_number: Option<u32>,
        #[serde(default)]
        title: Option<String>,
        #[serde(default)]
        fancy_title: Option<String>,
        #[serde(default)]
        name: Option<String>,
        #[serde(default)]
        created_at: String,
        #[serde(default)]
        reminder_at: Option<String>,
        #[serde(default)]
        excerpt: Option<String>,
    }
    #[derive(Debug, Deserialize)]
    struct RawListWrap {
        #[serde(default)]
        bookmarks: Vec<RawBookmark>,
    }
    #[derive(Debug, Deserialize)]
    struct RawEnvelope {
        #[serde(default)]
        user_bookmark_list: Option<RawListWrap>,
        #[serde(default)]
        bookmarks: Vec<RawBookmark>,
    }

    let env: RawEnvelope = serde_json::from_str(json)?;
    let list = if let Some(wrapped) = env.user_bookmark_list {
        wrapped.bookmarks
    } else {
        env.bookmarks
    };
    Ok(list
        .into_iter()
        .map(|b| {
            let b_type = b
                .bookmarkable_type
                .unwrap_or_else(|| "Topic".to_string());
            let title = b
                .title
                .or(b.fancy_title)
                .map(|s| clean_excerpt_text(&s))
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "无标题书签".to_string());
            let excerpt = b
                .excerpt
                .map(|s| clean_excerpt_text(&s))
                .filter(|s| !s.is_empty());
            BookmarkEntry {
                id: b.id,
                bookmarkable_id: b.bookmarkable_id.or(b.topic_id).unwrap_or(b.id),
                bookmarkable_type: b_type,
                topic_id: b.topic_id,
                post_number: b.linked_post_number,
                title,
                name: clean_optional_str(b.name),
                created_at: b.created_at,
                reminder_at: clean_optional_str(b.reminder_at),
                excerpt,
            }
        })
        .collect())
}

/// 解析 `/chat/api/me/channels` 聊天频道与未读状态快照。
pub fn parse_my_chat_channels_json(
    json: &str,
    base_url: &str,
) -> Result<MyChatChannels, serde_json::Error> {
    let val: serde_json::Value = serde_json::from_str(json)?;
    let channel_tracking = val
        .get("tracking")
        .and_then(|t| t.get("channel_tracking"))
        .and_then(|ct| ct.as_object());

    let parse_list = |key: &str, default_dm: bool| -> Vec<ChatChannelItem> {
        val.get(key)
            .and_then(|arr| arr.as_array())
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| {
                        parse_chat_channel_value(item, channel_tracking, default_dm, base_url)
                    })
                    .collect()
            })
            .unwrap_or_default()
    };

    Ok(MyChatChannels {
        public_channels: parse_list("public_channels", false),
        direct_message_channels: parse_list("direct_message_channels", true),
    })
}

fn parse_chat_channel_value(
    val: &serde_json::Value,
    tracking_map: Option<&serde_json::Map<String, serde_json::Value>>,
    default_dm: bool,
    base_url: &str,
) -> Option<ChatChannelItem> {
    let id = val.get("id").and_then(|v| v.as_u64())?;
    let chatable_type = val
        .get("chatable_type")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let is_direct_message = chatable_type == "DirectMessage" || (chatable_type.is_empty() && default_dm);
    let chatable = val.get("chatable");
    let is_group_dm = chatable
        .and_then(|c| c.get("group"))
        .and_then(|v| v.as_bool())
        .unwrap_or(false);

    let mut dm_usernames = Vec::new();
    let mut dm_avatar_url = None;
    if let Some(users) = chatable.and_then(|c| c.get("users")).and_then(|u| u.as_array()) {
        for user in users {
            if let Some(uname) = user
                .get("username")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                dm_usernames.push(uname.to_string());
            }
            if dm_avatar_url.is_none()
                && let Some(tmpl) = user.get("avatar_template").and_then(|v| v.as_str())
            {
                dm_avatar_url = resolve_avatar_url(tmpl, base_url, 96);
            }
        }
    }

    let raw_title = val
        .get("unicode_title")
        .or_else(|| val.get("title"))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(clean_excerpt_text);

    let title = raw_title.unwrap_or_else(|| {
        if !dm_usernames.is_empty() {
            dm_usernames.join(", ")
        } else {
            format!("频道 #{id}")
        }
    });

    let description = val
        .get("description")
        .and_then(|v| v.as_str())
        .map(clean_excerpt_text)
        .filter(|s| !s.is_empty());

    let category_color = chatable
        .and_then(|c| c.get("color"))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.trim_start_matches('#').to_string());

    let tracking_entry = tracking_map.and_then(|map| map.get(&id.to_string()));
    let unread_count = tracking_entry
        .and_then(|t| t.get("unread_count"))
        .and_then(|v| v.as_u64())
        .unwrap_or(0) as u32;
    let mention_count = tracking_entry
        .and_then(|t| t.get("mention_count"))
        .and_then(|v| v.as_u64())
        .unwrap_or(0) as u32;

    let last_read_message_id = val
        .get("current_user_membership")
        .and_then(|m| m.get("last_read_message_id"))
        .and_then(|v| v.as_u64());
    let message_bus_last_id = val
        .get("meta")
        .and_then(|m| m.get("message_bus_last_ids"))
        .and_then(|ids| ids.get("channel_message_bus_last_id"))
        .and_then(|v| v.as_i64());

    let last_msg = val
        .get("last_message")
        .filter(|m| m.get("id").and_then(|idv| idv.as_u64()).is_some());
    let last_message_preview = last_msg.and_then(|m| {
        let raw = m
            .get("message")
            .and_then(|v| v.as_str())
            .filter(|s| !s.trim().is_empty())
            .map(clean_excerpt_text)
            .or_else(|| {
                m.get("cooked")
                    .and_then(|v| v.as_str())
                    .map(clean_excerpt_text)
            })?;
        if raw.is_empty() { None } else { Some(raw) }
    });
    let last_message_at = last_msg
        .and_then(|m| m.get("created_at"))
        .and_then(|v| v.as_str())
        .map(str::to_string);
    let threading_enabled = val
        .get("threading_enabled")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let members_count = val
        .get("memberships_count")
        .or_else(|| val.get("members_count"))
        .and_then(|v| v.as_u64())
        .unwrap_or(0) as u32;
    let following = val
        .get("current_user_membership")
        .and_then(|m| m.get("following"))
        .and_then(|v| v.as_bool())
        .unwrap_or(false);

    Some(ChatChannelItem {
        id,
        title,
        description,
        is_direct_message,
        is_group_dm,
        dm_usernames,
        dm_avatar_url,
        category_color,
        unread_count,
        mention_count,
        last_message_preview,
        last_message_at,
        last_read_message_id,
        message_bus_last_id,
        threading_enabled,
        members_count,
        following,
    })
}

/// 解析单个 Chat 消息 JSON 对象（供分页拉取与 MessageBus 增量广播共享）。
pub fn parse_chat_message_value(
    val: &serde_json::Value,
    fallback_channel_id: u64,
    base_url: &str,
) -> Option<ChatMessageItem> {
    let id = val.get("id").and_then(|v| v.as_u64())?;
    let channel_id = val
        .get("chat_channel_id")
        .or_else(|| val.get("channel_id"))
        .and_then(|v| v.as_u64())
        .unwrap_or(fallback_channel_id);

    let user = val.get("user");
    let user_id = user.and_then(|u| u.get("id")).and_then(|v| v.as_i64());
    let username = user
        .and_then(|u| u.get("username"))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("system")
        .to_string();
    let name = user
        .and_then(|u| u.get("name"))
        .and_then(|v| v.as_str())
        .and_then(|s| clean_optional_str(Some(s.to_string())));
    let avatar_url = user
        .and_then(|u| u.get("avatar_template"))
        .and_then(|v| v.as_str())
        .and_then(|tmpl| resolve_avatar_url(tmpl, base_url, 96));

    let message = val
        .get("message")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let cooked = val
        .get("cooked")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let created_at = val
        .get("created_at")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let deleted = val
        .get("deleted_at")
        .is_some_and(|v| !v.is_null() && v.as_str().is_some_and(|s| !s.is_empty()));
    let edited = val
        .get("edited")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);

    let reply_ref = val.get("in_reply_to");
    let in_reply_to_id = reply_ref
        .and_then(|r| r.get("id"))
        .and_then(|v| v.as_u64());
    let in_reply_to_user = reply_ref
        .and_then(|r| r.get("user"))
        .and_then(|u| u.get("username"))
        .and_then(|v| v.as_str())
        .map(str::to_string);
    let in_reply_to_excerpt = reply_ref
        .and_then(|r| r.get("excerpt"))
        .and_then(|v| v.as_str())
        .map(clean_excerpt_text)
        .filter(|s| !s.is_empty());

    let reactions = val
        .get("reactions")
        .and_then(|r| r.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|item| {
                    let emoji = item
                        .get("emoji")
                        .and_then(|v| v.as_str())
                        .map(str::trim)
                        .filter(|s| !s.is_empty())?
                        .to_string();
                    let count = item.get("count").and_then(|v| v.as_u64()).unwrap_or(0) as u32;
                    if count == 0 {
                        return None;
                    }
                    let reacted = item
                        .get("reacted")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false);
                    Some(ChatReactionItem {
                        emoji,
                        count,
                        reacted,
                    })
                })
                .collect()
        })
        .unwrap_or_default();

    let thread_id = val
        .get("thread_id")
        .and_then(|v| v.as_u64())
        .or_else(|| {
            val.get("thread")
                .and_then(|t| t.get("id"))
                .and_then(|v| v.as_u64())
        });
    let thread_reply_count = val
        .get("thread_reply_count")
        .and_then(|v| v.as_u64())
        .or_else(|| {
            val.get("thread")
                .and_then(|t| t.get("meta"))
                .and_then(|m| m.get("message_count"))
                .and_then(|v| v.as_u64())
        })
        .unwrap_or(0) as u32;
    let uploads = val
        .get("uploads")
        .and_then(|u| u.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|up| {
                    let up_id = up.get("id").and_then(|v| v.as_u64())?;
                    let raw_url = up.get("url").and_then(|v| v.as_str())?;
                    let resolved = resolve_site_url(raw_url, base_url)?;
                    let original_filename = up
                        .get("original_filename")
                        .and_then(|v| v.as_str())
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .unwrap_or("attachment")
                        .to_string();
                    let width = up.get("width").and_then(|v| v.as_u64()).map(|n| n as u32);
                    let height = up.get("height").and_then(|v| v.as_u64()).map(|n| n as u32);
                    Some(ChatMessageUpload {
                        id: up_id,
                        url: resolved,
                        original_filename,
                        width,
                        height,
                    })
                })
                .collect()
        })
        .unwrap_or_default();

    Some(ChatMessageItem {
        id,
        channel_id,
        user_id,
        username,
        name,
        avatar_url,
        message,
        cooked,
        created_at,
        deleted,
        edited,
        in_reply_to_id,
        in_reply_to_user,
        in_reply_to_excerpt,
        reactions,
        thread_id,
        thread_reply_count,
        uploads,
    })
}

/// 解析 `/chat/api/channels/{id}/messages` 消息分页响应。
pub fn parse_chat_messages_json(
    json: &str,
    channel_id: u64,
    base_url: &str,
) -> Result<ChatMessagesPage, serde_json::Error> {
    let val: serde_json::Value = serde_json::from_str(json)?;
    let messages = val
        .get("messages")
        .and_then(|m| m.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|item| parse_chat_message_value(item, channel_id, base_url))
                .collect()
        })
        .unwrap_or_default();
    let can_load_more_past = val
        .get("meta")
        .and_then(|m| m.get("can_load_more_past"))
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    Ok(ChatMessagesPage {
        messages,
        can_load_more_past,
    })
}

fn convert_raw_boost(raw: RawPostBoost, base_url: &str) -> PostBoost {
    let user_id = raw
        .user
        .as_ref()
        .map(|u| u.id)
        .filter(|&id| id != 0)
        .unwrap_or(raw.user_id);
    let username = if !raw.username.trim().is_empty() {
        raw.username
    } else {
        raw.user
            .as_ref()
            .map(|u| u.username.clone())
            .unwrap_or_default()
    };
    let name = clean_optional_str(raw.name.or_else(|| raw.user.as_ref().and_then(|u| u.name.clone())));
    let avatar_template = clean_optional_str(
        raw.avatar_template
            .or_else(|| raw.user.as_ref().map(|u| u.avatar_template.clone())),
    );
    let avatar_url = avatar_template
        .as_deref()
        .and_then(|tpl| resolve_avatar_url(tpl, base_url, 96));

    PostBoost {
        id: raw.id,
        user_id,
        username,
        name,
        avatar_url,
        avatar_template,
        cooked: raw.cooked,
        raw: raw.raw,
        created_at: raw.created_at,
        can_delete: raw.can_delete,
    }
}

fn convert_raw_post(raw: RawPostItem, base_url: &str) -> TopicPost {
    let like_item = raw.actions_summary.iter().find(|a| a.id == 2);
    let like_from_summary = like_item.map(|a| a.count).unwrap_or(0);
    let like_count = raw.like_count.unwrap_or(like_from_summary);
    let liked = like_item.is_some_and(|a| a.acted);
    let avatar_url = resolve_avatar_url(&raw.avatar_template, base_url, 96);
    let reactions = raw
        .reactions
        .into_iter()
        .filter(|r| r.count > 0 && !r.id.is_empty())
        .map(|r| PostReaction {
            id: r.id,
            count: r.count,
        })
        .collect();
    let current_user_reaction = raw
        .current_user_reaction
        .map(|r| r.id)
        .filter(|s| !s.is_empty());

    let reply_to_user = raw
        .reply_to_user
        .filter(|u| !u.username.trim().is_empty())
        .map(|u| ReplyToUser {
            username: u.username,
            name: clean_optional_str(u.name),
            avatar_url: resolve_avatar_url(&u.avatar_template, base_url, 96),
        });
    let boosts_loaded = raw.boosts.is_some();
    let boosts = raw
        .boosts
        .unwrap_or_default()
        .into_iter()
        .map(|b| convert_raw_boost(b, base_url))
        .collect();
    let can_boost_loaded = raw.can_boost.is_some();
    let can_boost = raw.can_boost.unwrap_or(false);

    TopicPost {
        id: raw.id,
        post_number: raw.post_number,
        post_type: raw.post_type,
        user_id: raw.user_id,
        username: raw.username,
        name: clean_optional_str(raw.name),
        avatar_url,
        cooked: raw.cooked,
        created_at: raw.created_at,
        updated_at: raw.updated_at,
        like_count,
        liked,
        bookmarked: raw.bookmarked,
        bookmark_id: raw.bookmark_id,
        reactions,
        current_user_reaction,
        can_edit: raw.can_edit,
        can_delete: raw.can_delete,
        can_recover: raw.can_recover,
        can_wiki: raw.can_wiki,
        can_view_edit_history: raw.can_view_edit_history,
        wiki: raw.wiki,
        user_deleted: raw.user_deleted,
        edit_reason: clean_optional_str(raw.edit_reason),
        raw: clean_optional_str(raw.raw),
        reply_count: raw.reply_count,
        reply_to_post_number: raw.reply_to_post_number,
        reply_to_user,
        moderator: raw.moderator,
        admin: raw.admin,
        accepted_answer: raw.accepted_answer,
        read: raw.read,
        ios_device_name: clean_optional_str(raw.ios_device_name),
        boosts,
        boosts_loaded,
        can_boost,
        can_boost_loaded,
        deleted_at: clean_optional_str(raw.deleted_at),
        hidden: raw.hidden,
        polls: raw.polls,
        polls_votes: raw.polls_votes,
        version: raw.version.unwrap_or(1).max(1),
    }
}

fn resolve_trusted_original_poster<'a>(
    posters: &[RawTopicPoster],
    user_map: &'a HashMap<i64, RawTopicUser>,
) -> Option<&'a RawTopicUser> {
    let op = posters.iter().find(|p| {
        p.description.contains("Original Poster") || p.description.contains("原始发帖人")
    })?;
    let uid = op.user_id?;
    let user = user_map.get(&uid)?;
    (!user.username.trim().is_empty()).then_some(user)
}

fn resolve_original_poster<'a>(
    posters: &[RawTopicPoster],
    user_map: &'a HashMap<i64, RawTopicUser>,
) -> Option<&'a RawTopicUser> {
    resolve_trusted_original_poster(posters, user_map).or_else(|| {
        let first = posters.first()?;
        let uid = first.user_id?;
        user_map.get(&uid)
    })
}

fn clean_excerpt_text(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut in_tag = false;
    for ch in raw.chars() {
        match ch {
            '<' => in_tag = true,
            '>' => in_tag = false,
            _ if !in_tag => out.push(ch),
            _ => {}
        }
    }
    out.replace("&hellip;", "...")
        .replace("&middot;", "·")
        .replace("&#183;", "·")
        .replace("&bull;", "•")
        .replace("&mdash;", "—")
        .replace("&ndash;", "–")
        .replace("&nbsp;", " ")
        .replace("&ldquo;", "\"")
        .replace("&rdquo;", "\"")
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .trim()
        .to_string()
}

/// 解析 3 层优先级下的编辑器正文字数上下限（对齐 CFluxDo `ComposerMinLengthResolver`）。
///
/// 优先级：
/// 1. 与非真人用户的私信返回 `1`；普通私信采用 `min_personal_message_post_length`；
/// 2. 服务端针对当前用户下发的专属回复下限 `user_override`（`premium_min_post_length`）
///    仅在非首帖、非私信场景生效，且优先级高于通用分类 warden 规则；
/// 3. 分类配置（首帖优先读 `min_first_post_length` / `warden_min_first_post_length`，
///    回复优先读 `min_post_length` / `warden_min_post_length`），结果不超过 `max_post_length`。
pub fn resolve_composer_min_length(
    kind: ComposerLengthKind,
    limits: &SitePostLimits,
    category: Option<&SiteCategory>,
    user_override: Option<u32>,
) -> (usize, usize) {
    let max_len = limits.max_post_length.max(1);
    let min_len = match kind {
        ComposerLengthKind::PrivateMessage { non_human_user: true } => 1,
        ComposerLengthKind::PrivateMessage {
            non_human_user: false,
        } => limits.min_personal_message_post_length.max(1),
        ComposerLengthKind::NewTopic
        | ComposerLengthKind::EditPost {
            is_first_post: true,
        } => {
            let base = limits.min_first_post_length.max(1);
            let cat_min = category.and_then(|c| {
                c.min_first_post_length.filter(|&v| v > 0).or_else(|| {
                    read_category_min_field(
                        None,
                        &c.custom_fields,
                        &["warden_min_first_post_length", "min_first_post_length"],
                    )
                })
            });
            cat_min.map(|v| v.min(max_len)).unwrap_or(base)
        }
        ComposerLengthKind::Reply
        | ComposerLengthKind::EditPost {
            is_first_post: false,
        } => {
            if let Some(u) = user_override.filter(|&v| v > 0) {
                u.min(max_len)
            } else {
                let base = limits.min_post_length.max(1);
                let cat_min = category.and_then(|c| {
                    c.min_post_length.filter(|&v| v > 0).or_else(|| {
                        read_category_min_field(
                            None,
                            &c.custom_fields,
                            &["warden_min_post_length", "min_post_length"],
                        )
                    })
                });
                cat_min.map(|v| v.min(max_len)).unwrap_or(base)
            }
        }
    };
    let clamped_max = max_len.max(min_len);
    (min_len as usize, clamped_max as usize)
}

/// 返回新话题或私信标题的最小与最大字符数限制。
pub fn resolve_topic_title_limits(is_private_message: bool, limits: &SitePostLimits) -> (usize, usize) {
    let min_len = if is_private_message {
        limits.min_personal_message_title_length.max(1)
    } else {
        limits.min_topic_title_length.max(1)
    };
    let max_len = limits.max_topic_title_length.max(min_len);
    (min_len as usize, max_len as usize)
}

fn unescape_html_entities_basic(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(idx) = rest.find('&') {
        out.push_str(&rest[..idx]);
        let after = &rest[idx..];
        if let Some(semi) = after[..after.len().min(12)].find(';') {
            let entity = &after[..=semi];
            let decoded = match entity {
                "&quot;" | "&#34;" | "&#x22;" => Some('"'),
                "&apos;" | "&#39;" | "&#x27;" | "&#X27;" => Some('\''),
                "&lt;" | "&#60;" | "&#x3c;" | "&#x3C;" => Some('<'),
                "&gt;" | "&#62;" | "&#x3e;" | "&#x3E;" => Some('>'),
                "&amp;" | "&#38;" | "&#x26;" => Some('&'),
                _ => None,
            };
            if let Some(ch) = decoded {
                out.push(ch);
                rest = &after[semi + 1..];
                continue;
            }
        }
        out.push('&');
        rest = &after[1..];
    }
    out.push_str(rest);
    out
}

fn extract_html_attr_ci(tag: &str, attr_name: &str) -> Option<String> {
    let lower = tag.to_ascii_lowercase();
    let needle = attr_name.to_ascii_lowercase();
    let mut offset = 0usize;
    while let Some(pos) = lower[offset..].find(&needle) {
        let start = offset + pos;
        let before_ok = start == 0
            || !lower[..start]
                .chars()
                .next_back()
                .is_some_and(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
        let after = &tag[start + needle.len()..];
        let trimmed = after.trim_start();
        if before_ok && let Some(eq_rest) = trimmed.strip_prefix('=') {
            let val_part = eq_rest.trim_start();
            let quote = val_part.chars().next()?;
            if quote == '"' || quote == '\'' {
                let inner = &val_part[quote.len_utf8()..];
                if let Some(end_q) = inner.find(quote) {
                    return Some(unescape_html_entities_basic(&inner[..end_q]));
                }
            }
        }
        offset = start + needle.len();
    }
    None
}

fn extract_preloaded_json_str(html: &str) -> Option<String> {
    // 1. 优先匹配新版 <script ... id="data-preloaded" ...>{...}</script>
    let lower = html.to_ascii_lowercase();
    let mut scan = 0usize;
    while let Some(pos) = lower[scan..].find("<script") {
        let open_start = scan + pos;
        let Some(tag_end_rel) = lower[open_start..].find('>') else {
            break;
        };
        let open_tag = &html[open_start..open_start + tag_end_rel + 1];
        if extract_html_attr_ci(open_tag, "id").as_deref() == Some("data-preloaded") {
            let content_start = open_start + tag_end_rel + 1;
            if let Some(close_rel) = lower[content_start..].find("</script") {
                let body = html[content_start..content_start + close_rel].trim();
                if !body.is_empty() {
                    return Some(body.to_string());
                }
            }
        }
        scan = open_start + 7;
    }

    // 2. 回退旧版属性形态：<div id="data-preloaded" data-preloaded="...">
    let mut attr_scan = 0usize;
    while let Some(pos) = lower[attr_scan..].find("data-preloaded") {
        let idx = attr_scan + pos;
        let line_start = html[..idx].rfind('<').unwrap_or(idx);
        let snippet_end = html[idx..].find('>').map(|e| idx + e + 1).unwrap_or(html.len());
        if let Some(val) = extract_html_attr_ci(&html[line_start..snippet_end], "data-preloaded")
            && !val.trim().is_empty()
        {
            return Some(val);
        }
        attr_scan = idx + "data-preloaded".len();
    }

    None
}

fn extract_meta_content(html: &str, meta_name: &str) -> Option<String> {
    let lower = html.to_ascii_lowercase();
    let mut scan = 0usize;
    while let Some(pos) = lower[scan..].find("<meta") {
        let start = scan + pos;
        let Some(end_rel) = html[start..].find('>') else {
            break;
        };
        let tag = &html[start..start + end_rel + 1];
        if extract_html_attr_ci(tag, "name").as_deref() == Some(meta_name) {
            return extract_html_attr_ci(tag, "content")
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());
        }
        scan = start + 5;
    }
    None
}

fn normalize_setup_url_attr(raw: Option<String>) -> Option<String> {
    raw.map(|s| s.trim().trim_end_matches('/').to_string())
        .filter(|s| !s.is_empty())
}

/// 从首页 HTML 的 `data-discourse-setup` 节点提取是否存在权威节点及 `data-cdn`、`data-s3-cdn`、`data-s3-base-url`。
fn extract_discourse_setup_attrs(
    html: &str,
) -> (bool, Option<String>, Option<String>, Option<String>) {
    let lower = html.to_ascii_lowercase();
    let needle = "data-discourse-setup";
    let mut scan = 0usize;
    while let Some(pos) = lower[scan..].find(needle) {
        let idx = scan + pos;
        let tag_start = html[..idx].rfind('<').unwrap_or(idx);
        let tag_end = html[idx..].find('>').map(|e| idx + e + 1).unwrap_or(html.len());
        let tag = &html[tag_start..tag_end];
        if extract_html_attr_ci(tag, "id")
            .is_some_and(|v| v.trim().eq_ignore_ascii_case(needle))
        {
            let cdn_url = normalize_setup_url_attr(extract_html_attr_ci(tag, "data-cdn"));
            let s3_cdn_url = normalize_setup_url_attr(extract_html_attr_ci(tag, "data-s3-cdn"));
            let s3_base_url = normalize_setup_url_attr(extract_html_attr_ci(tag, "data-s3-base-url"));
            return (true, cdn_url, s3_cdn_url, s3_base_url);
        }
        scan = idx + needle.len();
    }
    (false, None, None, None)
}

fn decode_embedded_json_value(val: Option<&serde_json::Value>) -> Option<serde_json::Value> {
    let val = val?;
    match val {
        serde_json::Value::Object(_) | serde_json::Value::Array(_) => Some(val.clone()),
        serde_json::Value::String(s) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                None
            } else {
                serde_json::from_str::<serde_json::Value>(trimmed).ok()
            }
        }
        _ => None,
    }
}

fn parse_preloaded_config_from_root(
    html: &str,
    root: &serde_json::Value,
) -> PreloadedSiteConfig {
    let shared_session_key_meta = extract_meta_content(html, "shared_session_key");
    let csrf_token = extract_meta_content(html, "csrf-token");
    let (has_setup_meta, cdn_url, s3_cdn_url, s3_base_url) = extract_discourse_setup_attrs(html);

    let site_settings = decode_embedded_json_value(root.get("siteSettings"));
    let site_obj = decode_embedded_json_value(root.get("site"));
    let current_user = decode_embedded_json_value(root.get("currentUser"));

    let mut limits = SitePostLimits::default();
    let mut long_polling_base_url: Option<String> = None;

    if let Some(settings) = site_settings.as_ref() {
        if let Some(v) = settings.get("min_post_length").and_then(parse_positive_u32) {
            limits.min_post_length = v;
        }
        if let Some(v) = settings
            .get("min_first_post_length")
            .and_then(parse_positive_u32)
        {
            limits.min_first_post_length = v;
        }
        if let Some(v) = settings
            .get("min_personal_message_post_length")
            .and_then(parse_positive_u32)
        {
            limits.min_personal_message_post_length = v;
        }
        if let Some(v) = settings
            .get("min_topic_title_length")
            .and_then(parse_positive_u32)
        {
            limits.min_topic_title_length = v;
        }
        if let Some(v) = settings
            .get("max_topic_title_length")
            .and_then(parse_positive_u32)
        {
            limits.max_topic_title_length = v;
        }
        if let Some(v) = settings
            .get("min_personal_message_title_length")
            .and_then(parse_positive_u32)
        {
            limits.min_personal_message_title_length = v;
        }
        if let Some(v) = settings.get("max_post_length").and_then(parse_positive_u32) {
            limits.max_post_length = v;
        }
        if let Some(v) = settings
            .get("max_tags_per_topic")
            .and_then(parse_positive_u32)
        {
            limits.max_tags_per_topic = v;
        }
        if let Some(v) = settings
            .get("max_tag_search_results")
            .and_then(parse_positive_u32)
        {
            limits.max_tag_search_results = Some(v);
        }
        if let Some(v) = settings.get("max_tag_length").and_then(parse_positive_u32) {
            limits.max_tag_length = Some(v);
        }
        if let Some(b) = settings
            .get("force_lowercase_tags")
            .and_then(|v| v.as_bool())
        {
            limits.force_lowercase_tags = Some(b);
        }
        if let Some(v) = settings
            .get("max_attachment_size_kb")
            .and_then(parse_positive_u32)
        {
            limits.max_attachment_size_kb = v;
        }
        if let Some(v) = settings
            .get("max_image_size_kb")
            .and_then(parse_positive_u32)
        {
            limits.max_image_size_kb = v;
        }
        if let Some(b) = settings
            .get("enable_direct_s3_uploads")
            .and_then(|v| v.as_bool())
        {
            limits.enable_direct_s3_uploads = b;
        }
        if let Some(v) = settings
            .get("default_composer_category")
            .and_then(parse_positive_u32)
        {
            limits.default_composer_category = Some(v);
        }
        if let Some(b) = settings.get("tagging_enabled").and_then(|v| v.as_bool()) {
            limits.tagging_enabled = Some(b);
        }
        if let Some(b) = settings
            .get("allow_uncategorized_topics")
            .and_then(|v| v.as_bool())
        {
            limits.allow_uncategorized_topics = b;
        }
        if let Some(b) = settings
            .get("topic_featured_link_enabled")
            .and_then(|v| v.as_bool())
        {
            limits.topic_featured_link_enabled = b;
        }
        if let Some(ext_val) = settings.get("authorized_extensions") {
            if let Some(raw_str) = ext_val.as_str() {
                limits.authorized_extensions = raw_str
                    .split(['|', ','])
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .collect();
            } else if let Some(arr) = ext_val.as_array() {
                limits.authorized_extensions = arr
                    .iter()
                    .filter_map(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .collect();
            }
        }
        long_polling_base_url = settings
            .get("long_polling_base_url")
            .and_then(|v| v.as_str())
            .map(|s| s.trim().trim_end_matches('/').to_string())
            .filter(|s| !s.is_empty());
    }

    limits.uncategorized_category_id = site_obj
        .as_ref()
        .and_then(|s| s.get("uncategorized_category_id"))
        .and_then(parse_positive_u32)
        .or_else(|| {
            site_settings
                .as_ref()
                .and_then(|s| s.get("uncategorized_category_id"))
                .and_then(parse_positive_u32)
        });
    if let Some(arr) = site_obj
        .as_ref()
        .and_then(|s| s.get("topic_featured_link_allowed_category_ids"))
        .or_else(|| {
            site_settings
                .as_ref()
                .and_then(|s| s.get("topic_featured_link_allowed_category_ids"))
        })
        .and_then(|v| v.as_array())
    {
        limits.topic_featured_link_allowed_category_ids =
            arr.iter().filter_map(parse_positive_u32).collect();
    }

    let user_premium_min_post_length = current_user
        .as_ref()
        .and_then(|u| u.get("premium_min_post_length"))
        .and_then(parse_positive_u32);
    let current_user_gamification_score = current_user
        .as_ref()
        .and_then(|u| u.get("gamification_score"))
        .and_then(|v| v.as_i64());

    let shared_session_key = shared_session_key_meta.or_else(|| {
        root.get("shared_session_key")
            .and_then(|v| v.as_str())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
    });

    PreloadedSiteConfig {
        limits,
        long_polling_base_url,
        shared_session_key,
        user_premium_min_post_length,
        current_user_gamification_score,
        cdn_url,
        s3_cdn_url,
        s3_base_url,
        csrf_token,
        has_setup_meta,
    }
}

/// 从 Discourse 首页 HTML 解析 `data-preloaded` 中的站点限制与 MessageBus 配置。
pub fn parse_preloaded_site_config_html(html: &str) -> Result<PreloadedSiteConfig, String> {
    let raw_preloaded = extract_preloaded_json_str(html)
        .ok_or_else(|| "首页 HTML 中未找到 data-preloaded 节点".to_string())?;
    let root: serde_json::Value = serde_json::from_str(&raw_preloaded)
        .map_err(|e| format!("解析 data-preloaded 顶层 JSON 失败: {e}"))?;
    Ok(parse_preloaded_config_from_root(html, &root))
}

/// 从 `data-preloaded` 解析 `topicTrackingStates` 数组，单条格式异常自动跳过不影响首页渲染。
fn parse_preloaded_topic_tracking_states(
    raw: Option<&serde_json::Value>,
) -> Vec<PreloadedTopicTrackingState> {
    let Some(decoded) = decode_embedded_json_value(raw) else {
        return Vec::new();
    };
    let Some(items) = decoded.as_array() else {
        return Vec::new();
    };
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let Some(obj) = item.as_object() else {
            continue;
        };
        let Some(topic_id) = obj
            .get("topic_id")
            .and_then(parse_value_u64)
            .filter(|&id| id > 0)
        else {
            continue;
        };
        let last_read_post_number = obj
            .get("last_read_post_number")
            .and_then(parse_value_u32)
            .filter(|&n| n > 0);
        let highest_post_number = obj
            .get("highest_post_number")
            .and_then(parse_value_u32)
            .unwrap_or(1)
            .max(1);
        let category_id = obj
            .get("category_id")
            .and_then(parse_value_u32)
            .filter(|&id| id > 0);
        let notification_level = obj
            .get("notification_level")
            .and_then(parse_value_u32)
            .and_then(|n| u8::try_from(n).ok())
            .unwrap_or(1)
            .min(3);
        let created_in_new_period = obj
            .get("created_in_new_period")
            .and_then(|v| v.as_bool())
            .unwrap_or_else(|| last_read_post_number.is_none());
        out.push(PreloadedTopicTrackingState {
            topic_id,
            last_read_post_number,
            highest_post_number,
            category_id,
            notification_level,
            created_in_new_period,
        });
    }
    out
}

/// 从 Discourse 首页 HTML 解析首屏所需的完整预加载快照（配置、当前用户与登录态、板块信息、首页话题列表与全局追踪状态）。
pub fn parse_preloaded_home_html(html: &str, base_url: &str) -> Result<PreloadedHomeSnapshot, String> {
    let raw_preloaded = extract_preloaded_json_str(html)
        .ok_or_else(|| "首页 HTML 中未找到 data-preloaded 节点".to_string())?;
    let root: serde_json::Value = serde_json::from_str(&raw_preloaded)
        .map_err(|e| format!("解析 data-preloaded 顶层 JSON 失败: {e}"))?;

    let config = parse_preloaded_config_from_root(html, &root);
    let raw_current_user = root.get("currentUser");
    let (current_user, login_state) = match raw_current_user {
        None | Some(serde_json::Value::Null) => {
            let is_discourse_doc = root.as_object().is_some_and(|obj| {
                obj.contains_key("siteSettings")
                    || obj.contains_key("site")
                    || obj.contains_key("currentUser")
            });
            let state = if is_discourse_doc {
                PreloadedLoginState::ExplicitlyLoggedOut
            } else {
                PreloadedLoginState::Unknown
            };
            (None, state)
        }
        Some(serde_json::Value::String(raw_str))
            if raw_str.trim().is_empty() || raw_str.trim().eq_ignore_ascii_case("null") =>
        {
            (None, PreloadedLoginState::ExplicitlyLoggedOut)
        }
        Some(_) => match decode_embedded_json_value(raw_current_user)
            .and_then(|v| serde_json::from_value::<CurrentUser>(v).ok())
        {
            Some(user) if user.id > 0 => {
                let st = PreloadedLoginState::Authenticated { user_id: user.id };
                (Some(user), st)
            }
            Some(user) => (Some(user), PreloadedLoginState::Unknown),
            None => (None, PreloadedLoginState::Unknown),
        },
    };
    let site_info = decode_embedded_json_value(root.get("site"))
        .and_then(|v| serde_json::to_string(&v).ok())
        .and_then(|s| parse_site_info_json(&s, base_url).ok());

    let top_level_users = decode_embedded_json_value(root.get("users"));
    let topic_list = ["topic_list", "topicList", "latest"]
        .into_iter()
        .find_map(|key| decode_embedded_json_value(root.get(key)))
        .and_then(|val| {
            let envelope = if val.get("topic_list").is_some() {
                val
            } else if val.get("topics").is_some() {
                let users = val
                    .get("users")
                    .cloned()
                    .or(top_level_users)
                    .unwrap_or_else(|| serde_json::Value::Array(Vec::new()));
                serde_json::json!({
                    "topic_list": val,
                    "users": users,
                })
            } else {
                return None;
            };
            let json_str = serde_json::to_string(&envelope).ok()?;
            parse_topic_list_json(&json_str, base_url, 0).ok()
        });
    let topic_tracking_states = parse_preloaded_topic_tracking_states(root.get("topicTrackingStates"));

    Ok(PreloadedHomeSnapshot {
        config,
        login_state,
        current_user,
        site_info,
        topic_list,
        topic_tracking_states,
    })
}

/// 解析 `/discourse-boosts/...` 创建或查询返回的单条 Boost JSON。
pub fn parse_post_boost_json(json: &str, base_url: &str) -> Result<PostBoost, serde_json::Error> {
    let val: serde_json::Value = serde_json::from_str(json)?;
    let target = val.get("boost").cloned().unwrap_or(val);
    let raw: RawPostBoost = serde_json::from_value(target)?;
    Ok(convert_raw_boost(raw, base_url))
}

/// 从单个 JSON Value（外层 `{ "boost": ... }` 或直接 boost 对象）解析 `PostBoost`。
pub fn parse_post_boost_value(val: &serde_json::Value, base_url: &str) -> Option<PostBoost> {
    let target = val.get("boost").unwrap_or(val);
    let obj = target.as_object()?;
    let id = obj.get("id").and_then(|v| {
        v.as_i64()
            .or_else(|| v.as_str().and_then(|s| s.trim().parse::<i64>().ok()))
    })?;
    if id == 0 {
        return None;
    }
    let mut raw: RawPostBoost = serde_json::from_value(target.clone()).ok()?;
    if raw.id == 0 {
        raw.id = id;
    }
    Some(convert_raw_boost(raw, base_url))
}

/// 解析 `/polls/vote`（PUT）投票响应：提取更新后的 `PostPoll` 与当前用户已投选项 ID 列表。
pub fn parse_poll_vote_response_json(
    json: &str,
    requested_options: &[String],
) -> Result<(PostPoll, Vec<String>), serde_json::Error> {
    #[derive(Debug, Deserialize)]
    struct RawVoteResp {
        poll: PostPoll,
        #[serde(default)]
        vote: Option<Vec<Option<String>>>,
    }
    let raw: RawVoteResp = serde_json::from_str(json)?;
    let voted = raw
        .vote
        .map(|arr| arr.into_iter().flatten().filter(|s| !s.is_empty()).collect::<Vec<_>>())
        .filter(|arr| !arr.is_empty())
        .unwrap_or_else(|| requested_options.to_vec());
    Ok((raw.poll, voted))
}

/// 解析 `/polls/vote`（DELETE）撤票响应：提取更新后的 `PostPoll`。
pub fn parse_poll_only_response_json(json: &str) -> Result<PostPoll, serde_json::Error> {
    #[derive(Debug, Deserialize)]
    struct RawPollOnlyResp {
        poll: PostPoll,
    }
    let raw: RawPollOnlyResp = serde_json::from_str(json)?;
    Ok(raw.poll)
}

/// 解析 `/u/search/users.json` 自动补全候选项响应。
pub fn parse_mention_search_json(
    json: &str,
    base_url: &str,
) -> Result<(Vec<MentionUserCandidate>, Vec<MentionGroupCandidate>), serde_json::Error> {
    #[derive(Debug, Deserialize)]
    struct RawUserItem {
        #[serde(default, deserialize_with = "deserialize_null_default")]
        username: String,
        #[serde(default)]
        name: Option<String>,
        #[serde(default, deserialize_with = "deserialize_null_default")]
        avatar_template: String,
    }
    #[derive(Debug, Deserialize)]
    struct RawGroupItem {
        #[serde(default, deserialize_with = "deserialize_null_default")]
        name: String,
        #[serde(default)]
        full_name: Option<String>,
    }
    #[derive(Debug, Deserialize)]
    struct RawEnvelope {
        #[serde(default, deserialize_with = "deserialize_null_default")]
        users: Vec<RawUserItem>,
        #[serde(default, deserialize_with = "deserialize_null_default")]
        groups: Vec<RawGroupItem>,
    }

    let env: RawEnvelope = serde_json::from_str(json)?;
    let users = env
        .users
        .into_iter()
        .filter(|u| !u.username.trim().is_empty())
        .map(|u| MentionUserCandidate {
            username: u.username,
            name: clean_optional_str(u.name),
            avatar_url: resolve_avatar_url(&u.avatar_template, base_url, 96),
        })
        .collect();
    let groups = env
        .groups
        .into_iter()
        .filter(|g| !g.name.trim().is_empty())
        .map(|g| MentionGroupCandidate {
            name: g.name,
            full_name: clean_optional_str(g.full_name),
        })
        .collect();
    Ok((users, groups))
}

/// 解析 `/hashtags/search.json` `#分类/标签` 自动补全响应。
pub fn parse_hashtags_search_json(json: &str) -> Result<Vec<HashtagCandidate>, serde_json::Error> {
    #[derive(Debug, Deserialize)]
    struct RawHashtagItem {
        #[serde(default)]
        slug: Option<String>,
        #[serde(default, deserialize_with = "deserialize_null_default")]
        text: String,
        #[serde(rename = "ref", default, deserialize_with = "deserialize_null_default")]
        ref_name: String,
        #[serde(rename = "type", default, deserialize_with = "deserialize_null_default")]
        kind: String,
        #[serde(default, deserialize_with = "deserialize_null_default")]
        colors: Vec<Option<String>>,
    }
    #[derive(Debug, Deserialize)]
    struct RawEnvelope {
        #[serde(default, deserialize_with = "deserialize_null_default")]
        results: Vec<RawHashtagItem>,
    }

    let env: RawEnvelope = serde_json::from_str(json)?;
    Ok(env
        .results
        .into_iter()
        .filter(|r| !r.ref_name.trim().is_empty())
        .map(|r| {
            let color = r
                .colors
                .into_iter()
                .flatten()
                .map(|c| c.trim().to_string())
                .find(|c| !c.is_empty());
            let slug = r
                .slug
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| r.ref_name.clone());
            let text = if r.text.trim().is_empty() {
                slug.clone()
            } else {
                r.text
            };
            let kind = if r.kind.trim().is_empty() {
                "tag".to_string()
            } else {
                r.kind
            };
            HashtagCandidate {
                slug,
                text,
                ref_name: r.ref_name,
                kind,
                color,
            }
        })
        .collect())
}

/// 解析 `/tags/filter/search.json` 发帖/筛选标签搜索响应。
pub fn parse_tag_search_json(json: &str) -> Result<TagSearchResult, serde_json::Error> {
    #[derive(Debug, Deserialize)]
    struct RawTagItem {
        #[serde(default)]
        id: Option<serde_json::Value>,
        #[serde(default, deserialize_with = "deserialize_null_default")]
        name: String,
        #[serde(default)]
        text: Option<String>,
        #[serde(default, deserialize_with = "deserialize_null_default")]
        count: u32,
        #[serde(default, deserialize_with = "deserialize_null_default")]
        disabled: bool,
    }
    #[derive(Debug, Deserialize)]
    struct RawTagSearchEnvelope {
        #[serde(default, deserialize_with = "deserialize_null_default")]
        results: Vec<RawTagItem>,
        #[serde(default)]
        required_tag_group: Option<RawRequiredTagGroup>,
        #[serde(default)]
        forbidden: Option<serde_json::Value>,
        #[serde(default)]
        forbidden_message: Option<String>,
    }

    let env: RawTagSearchEnvelope = serde_json::from_str(json)?;
    let mut seen = std::collections::HashSet::new();
    let mut seen_disabled = std::collections::HashSet::new();
    let mut results = Vec::with_capacity(env.results.len());
    let mut disabled_names = Vec::new();
    for item in env.results {
        let numeric_id = item
            .id
            .as_ref()
            .and_then(|v| v.as_u64())
            .filter(|&id| id > 0);
        let id_as_name = item
            .id
            .as_ref()
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let mut name = item.name.trim().to_string();
        if name.is_empty()
            && let Some(ref id_str) = id_as_name
        {
            name = id_str.clone();
        }
        let text = item
            .text
            .map(|t| t.trim().to_string())
            .filter(|t| !t.is_empty())
            .unwrap_or_else(|| name.clone());
        if item.disabled {
            for cand in [name, text]
                .into_iter()
                .chain(id_as_name.into_iter())
                .filter(|s| !s.is_empty())
            {
                if seen_disabled.insert(cand.to_ascii_lowercase()) {
                    disabled_names.push(cand);
                }
            }
            continue;
        }
        if name.is_empty() {
            continue;
        }
        let dedup_key = numeric_id
            .map(|id| format!("#{id}"))
            .unwrap_or_else(|| name.to_ascii_lowercase());
        if !seen.insert(dedup_key) {
            continue;
        }
        results.push(TagSearchItem {
            id: numeric_id,
            name,
            text,
            count: item.count,
        });
    }
    let forbidden_from_flag = match env.forbidden.as_ref() {
        Some(serde_json::Value::Bool(b)) => *b,
        Some(serde_json::Value::String(s)) => !s.trim().is_empty(),
        _ => false,
    };
    let forbidden_message = env
        .forbidden_message
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .or_else(|| match env.forbidden.as_ref() {
            Some(serde_json::Value::String(s)) if !s.trim().is_empty() => {
                Some(s.trim().to_string())
            }
            _ => None,
        });
    let forbidden = forbidden_from_flag || forbidden_message.is_some();
    let required_tag_group = env.required_tag_group.and_then(|g| {
        let name = g.name.trim().to_string();
        (!name.is_empty()).then_some(RequiredTagGroup {
            name,
            min_count: g.min_count.max(1),
        })
    });
    Ok(TagSearchResult {
        results,
        disabled_names,
        forbidden,
        forbidden_message,
        required_tag_group,
    })
}

/// 解析 `/follow/posts/{username}.json` 关注动态信息流响应。
pub fn parse_following_feed_json(
    json: &str,
    base_url: &str,
) -> Result<FollowingFeedPage, serde_json::Error> {
    #[derive(Debug, Deserialize)]
    struct RawFollowTopic {
        #[serde(default, deserialize_with = "deserialize_null_default")]
        title: String,
        #[serde(default, deserialize_with = "deserialize_null_default")]
        slug: String,
        #[serde(default)]
        category_id: Option<u32>,
        #[serde(default, deserialize_with = "deserialize_null_default")]
        posts_count: u32,
        #[serde(default, deserialize_with = "deserialize_null_default")]
        closed: bool,
    }
    #[derive(Debug, Deserialize)]
    struct RawFollowUser {
        #[serde(default, deserialize_with = "deserialize_null_default")]
        username: String,
        #[serde(default)]
        name: Option<String>,
        #[serde(default, deserialize_with = "deserialize_null_default")]
        avatar_template: String,
    }
    #[derive(Debug, Deserialize)]
    struct RawFollowPost {
        topic_id: u64,
        #[serde(default, deserialize_with = "deserialize_null_default")]
        post_number: u32,
        #[serde(default, deserialize_with = "deserialize_null_default")]
        created_at: String,
        #[serde(default)]
        excerpt: Option<String>,
        #[serde(default)]
        category_id: Option<u32>,
        topic: Option<RawFollowTopic>,
        user: Option<RawFollowUser>,
    }
    #[derive(Debug, Deserialize)]
    struct RawExtras {
        #[serde(default, deserialize_with = "deserialize_null_default")]
        has_more: bool,
    }
    #[derive(Debug, Deserialize)]
    struct RawFollowResp {
        #[serde(default, deserialize_with = "deserialize_null_default")]
        posts: Vec<RawFollowPost>,
        #[serde(default)]
        extras: Option<RawExtras>,
    }

    let raw: RawFollowResp = serde_json::from_str(json)?;
    let has_more = raw.extras.is_some_and(|e| e.has_more);
    let next_before = raw
        .posts
        .last()
        .map(|p| p.created_at.trim().to_string())
        .filter(|s| !s.is_empty());

    let topics = raw
        .posts
        .into_iter()
        .map(|p| {
            let post_no = p.post_number.max(1);
            let topic = p.topic;
            let user = p.user;
            let title = topic
                .as_ref()
                .map(|t| t.title.clone())
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| format!("话题 #{}", p.topic_id));
            let slug = topic
                .as_ref()
                .map(|t| t.slug.clone())
                .unwrap_or_default();
            let category_id = p
                .category_id
                .or_else(|| topic.as_ref().and_then(|t| t.category_id))
                .unwrap_or(0);
            let posts_count = topic
                .as_ref()
                .map(|t| t.posts_count)
                .unwrap_or(0)
                .max(post_no);
            let closed = topic.as_ref().is_some_and(|t| t.closed);
            let author_username = user
                .as_ref()
                .map(|u| u.username.clone())
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| "未知用户".to_string());
            let author_name = user.as_ref().and_then(|u| clean_optional_str(u.name.clone()));
            let author_avatar_url = user
                .as_ref()
                .and_then(|u| resolve_avatar_url(&u.avatar_template, base_url, 96));
            let excerpt = p
                .excerpt
                .map(|e| clean_excerpt_text(&e))
                .filter(|e| !e.is_empty());

            TopicListItem {
                id: p.topic_id,
                title,
                slug,
                category_id,
                posts_count,
                reply_count: posts_count.saturating_sub(1),
                views: 0,
                like_count: 0,
                excerpt,
                created_at: p.created_at.clone(),
                last_posted_at: p.created_at,
                bumped_at: None,
                author_username,
                op_username: None,
                author_name,
                author_avatar_url,
                last_poster_username: None,
                pinned: false,
                closed,
                archived: false,
                unseen: false,
                unread_posts: 0,
                new_posts: 0,
                last_read_post_number: None,
                highest_post_number: posts_count,
                notification_level: None,
                has_accepted_answer: false,
                tags: Vec::new(),
                jump_post_number: Some(post_no),
            }
        })
        .collect();

    Ok(FollowingFeedPage {
        topics,
        has_more,
        next_before,
    })
}

/// 解析 `/uploads.json` 或 S3 `complete-multipart.json` 响应体。
pub fn parse_upload_result_json(
    json: &str,
    fallback_filename: &str,
    base_url: &str,
) -> Result<UploadResult, serde_json::Error> {
    #[derive(Debug, Deserialize)]
    struct RawUploadResult {
        #[serde(default)]
        id: Option<i64>,
        #[serde(default)]
        url: String,
        #[serde(default)]
        short_url: Option<String>,
        #[serde(default)]
        original_filename: Option<String>,
        #[serde(default)]
        width: Option<u32>,
        #[serde(default)]
        height: Option<u32>,
        #[serde(default)]
        thumbnail_width: Option<u32>,
        #[serde(default)]
        thumbnail_height: Option<u32>,
        #[serde(default)]
        filesize: Option<u64>,
        #[serde(default)]
        human_filesize: Option<String>,
    }

    let val: serde_json::Value = serde_json::from_str(json)?;
    let target = val.get("upload").cloned().unwrap_or(val);
    let raw: RawUploadResult = serde_json::from_value(target)?;
    let resolved_url = resolve_site_url(&raw.url, base_url).unwrap_or(raw.url);
    let short_url = clean_optional_str(raw.short_url);
    let original_filename = clean_optional_str(raw.original_filename)
        .unwrap_or_else(|| fallback_filename.trim().to_string());
    Ok(UploadResult {
        id: raw.id,
        url: resolved_url,
        short_url,
        original_filename,
        width: raw.width,
        height: raw.height,
        thumbnail_width: raw.thumbnail_width,
        thumbnail_height: raw.thumbnail_height,
        filesize: raw.filesize,
        human_filesize: clean_optional_str(raw.human_filesize),
    })
}

/// 用户动态条目（来自 `GET /user_actions.json`）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UserActionItem {
    pub action_type: u32,
    pub topic_id: u64,
    pub post_number: Option<u32>,
    pub title: String,
    pub excerpt: Option<String>,
    pub category_id: Option<u32>,
    pub username: Option<String>,
    pub acting_name: Option<String>,
    pub avatar_url: Option<String>,
    pub acting_at: String,
}

/// 用户快捷名片卡信息（来自 `GET /u/{username}/card.json`）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UserCardInfo {
    pub id: i64,
    pub username: String,
    pub name: Option<String>,
    pub avatar_url: Option<String>,
    pub card_background_url: Option<String>,
    pub title: Option<String>,
    pub bio_excerpt: Option<String>,
    pub trust_level: u8,
    pub badge_count: u32,
    pub created_at: Option<String>,
    pub last_seen_at: Option<String>,
    pub time_read: u64,
    pub topic_post_count: Option<u32>,
    pub can_follow: bool,
    pub is_followed: bool,
    pub can_send_pm: bool,
    pub location: Option<String>,
    pub website_name: Option<String>,
    #[serde(default)]
    pub gamification_score: Option<i64>,
}

/// 用户徽章条目（合并 `/user-badges/{username}.json` 中的 `user_badges`/`badges`/`topics`）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UserBadgeItem {
    pub user_badge_id: u64,
    pub badge_id: u64,
    pub name: String,
    pub description: String,
    pub badge_type_id: u32,
    pub icon: Option<String>,
    pub image_url: Option<String>,
    pub grant_count: u32,
    pub count: u32,
    pub granted_at: String,
    pub is_favorite: bool,
    pub can_favorite: bool,
    pub topic_id: Option<u64>,
    pub post_number: Option<u32>,
    pub topic_title: Option<String>,
}

/// 社区群组条目（来自 `GET /groups.json`）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GroupItem {
    pub id: u64,
    pub name: String,
    pub display_name: String,
    pub full_name: Option<String>,
    pub bio_excerpt: Option<String>,
    pub flair_url: Option<String>,
    pub flair_color: Option<String>,
    pub flair_bg_color: Option<String>,
    pub user_count: u32,
    pub public_admission: bool,
    pub public_exit: bool,
    pub is_member: bool,
    pub automatic: bool,
}

/// 群组目录分页响应。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GroupDirectoryPage {
    pub groups: Vec<GroupItem>,
    pub total: u32,
    pub has_more: bool,
}

/// 帖子楼层修订版本与 Diff 详情（来自 `/posts/{id}/revisions/*.json`）。
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct PostRevisionDetail {
    pub post_id: u64,
    pub first_revision: u32,
    pub previous_revision: u32,
    pub current_revision: u32,
    pub next_revision: Option<u32>,
    pub last_revision: u32,
    pub current_version: u32,
    pub version_count: u32,
    pub username: String,
    pub display_username: Option<String>,
    #[serde(default)]
    pub acting_user_name: Option<String>,
    pub avatar_url: Option<String>,
    pub created_at: String,
    pub edit_reason: Option<String>,
    pub inline_diff_html: Option<String>,
    pub side_by_side_html: Option<String>,
    pub title_before: Option<String>,
    pub title_after: Option<String>,
    pub tags_before: Vec<String>,
    pub tags_after: Vec<String>,
    #[serde(default)]
    pub category_id_before: Option<u32>,
    #[serde(default)]
    pub category_id_after: Option<u32>,
    #[serde(default)]
    pub wiki_before: Option<bool>,
    #[serde(default)]
    pub wiki_after: Option<bool>,
    #[serde(default)]
    pub reply_to_post_number_before: Option<u32>,
    #[serde(default)]
    pub reply_to_post_number_after: Option<u32>,
    pub diff_error: bool,
}

/// 信任等级指标进度条目。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrustLevelMetric {
    pub label: String,
    pub current: u32,
    pub required: u32,
    pub suffix: String,
    pub met: bool,
}

/// 信任等级合规配额条目（如“被举报帖子” 1/5、5 个进度槽）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrustLevelQuota {
    pub label: String,
    pub current: u32,
    pub limit: u32,
    pub used_slots: u32,
    pub total_slots: u32,
    pub met: bool,
}

/// 信任等级否决项条目（如“被禁言”、“被封禁”）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrustLevelVeto {
    pub label: String,
    pub desc: String,
    pub value: String,
    pub met: bool,
}

/// 信任等级升级/保级进度概览（源自 `connect.linux.do` 或本地摘要推算回退）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrustLevelProgress {
    pub current_level: u8,
    pub target_level: u8,
    pub period_days: Option<u32>,
    pub source_label: String,
    pub is_fallback: bool,
    pub metrics: Vec<TrustLevelMetric>,
    pub notes: Vec<String>,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub subtitle: Option<String>,
    #[serde(default)]
    pub badge_text: Option<String>,
    #[serde(default)]
    pub all_met: bool,
    #[serde(default)]
    pub rings: Vec<TrustLevelMetric>,
    #[serde(default)]
    pub bars: Vec<TrustLevelMetric>,
    #[serde(default)]
    pub quotas: Vec<TrustLevelQuota>,
    #[serde(default)]
    pub vetos: Vec<TrustLevelVeto>,
    #[serde(default)]
    pub footer_hint: Option<String>,
    #[serde(default)]
    pub status_text: Option<String>,
}

/// Chat 消息检索分页响应（`/chat/api/search`）。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatSearchPage {
    pub messages: Vec<ChatMessageItem>,
    pub has_more: bool,
}

/// 解析 `/user_actions.json` 动态列表。
pub fn parse_user_actions_json(
    json: &str,
    base_url: &str,
) -> Result<Vec<UserActionItem>, serde_json::Error> {
    let val: serde_json::Value = serde_json::from_str(json)?;
    let arr = val
        .get("user_actions")
        .and_then(|v| v.as_array())
        .map(Vec::as_slice)
        .unwrap_or(&[]);

    Ok(arr
        .iter()
        .filter_map(|item| {
            let topic_id = item.get("topic_id").and_then(|v| v.as_u64())?;
            let action_type = item
                .get("action_type")
                .and_then(|v| v.as_u64())
                .unwrap_or(0) as u32;
            let post_number = item
                .get("post_number")
                .and_then(|v| v.as_u64())
                .map(|n| n as u32);
            let title = item
                .get("title")
                .and_then(|v| v.as_str())
                .map(clean_excerpt_text)
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| format!("话题 #{topic_id}"));
            let excerpt = item
                .get("excerpt")
                .and_then(|v| v.as_str())
                .map(clean_excerpt_text)
                .filter(|s| !s.is_empty());
            let category_id = item
                .get("category_id")
                .and_then(|v| v.as_u64())
                .map(|n| n as u32);
            let username = item
                .get("acting_username")
                .or_else(|| item.get("username"))
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            let acting_name = item
                .get("acting_name")
                .or_else(|| item.get("name"))
                .and_then(|v| v.as_str())
                .and_then(|s| clean_optional_str(Some(s.to_string())));
            let avatar_url = item
                .get("acting_avatar_template")
                .or_else(|| item.get("avatar_template"))
                .and_then(|v| v.as_str())
                .and_then(|tmpl| resolve_avatar_url(tmpl, base_url, 96));
            let acting_at = item
                .get("acting_at")
                .or_else(|| item.get("created_at"))
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            Some(UserActionItem {
                action_type,
                topic_id,
                post_number,
                title,
                excerpt,
                category_id,
                username,
                acting_name,
                avatar_url,
                acting_at,
            })
        })
        .collect())
}

/// 解析 `/u/{username}/card.json` 用户快捷名片。
pub fn parse_user_card_json(json: &str, base_url: &str) -> Result<UserCardInfo, serde_json::Error> {
    let val: serde_json::Value = serde_json::from_str(json)?;
    let user = val.get("user").unwrap_or(&val);
    let id = user.get("id").and_then(|v| v.as_i64()).unwrap_or(0);
    let username = user
        .get("username")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let name = user
        .get("name")
        .and_then(|v| v.as_str())
        .and_then(|s| clean_optional_str(Some(s.to_string())));
    let avatar_url = user
        .get("avatar_template")
        .and_then(|v| v.as_str())
        .and_then(|tmpl| resolve_avatar_url(tmpl, base_url, 144));
    let card_background_url = user
        .get("card_background_upload_url")
        .and_then(|v| v.as_str())
        .and_then(|u| resolve_site_url(u, base_url));
    let title = user
        .get("title")
        .and_then(|v| v.as_str())
        .and_then(|s| clean_optional_str(Some(s.to_string())));
    let bio_excerpt = user
        .get("bio_excerpt")
        .or_else(|| user.get("bio_raw"))
        .and_then(|v| v.as_str())
        .map(clean_excerpt_text)
        .filter(|s| !s.is_empty());
    let trust_level = user
        .get("trust_level")
        .and_then(|v| v.as_u64())
        .unwrap_or(0)
        .min(4) as u8;
    let badge_count = user
        .get("badge_count")
        .and_then(|v| v.as_u64())
        .unwrap_or(0) as u32;
    let created_at = user
        .get("created_at")
        .and_then(|v| v.as_str())
        .and_then(|s| clean_optional_str(Some(s.to_string())));
    let last_seen_at = user
        .get("last_seen_at")
        .and_then(|v| v.as_str())
        .and_then(|s| clean_optional_str(Some(s.to_string())));
    let time_read = user
        .get("time_read")
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    let topic_post_count = user
        .get("topic_post_count")
        .and_then(|v| v.as_u64())
        .map(|n| n as u32);
    let can_follow = user
        .get("can_follow")
        .and_then(|v| v.as_bool())
        .unwrap_or(true);
    let is_followed = user
        .get("is_followed")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let can_send_pm = user
        .get("can_send_private_messages")
        .and_then(|v| v.as_bool())
        .unwrap_or(true);
    let location = user
        .get("location")
        .and_then(|v| v.as_str())
        .and_then(|s| clean_optional_str(Some(s.to_string())));
    let website_name = user
        .get("website_name")
        .and_then(|v| v.as_str())
        .and_then(|s| clean_optional_str(Some(s.to_string())));
    let gamification_score = user.get("gamification_score").and_then(|v| v.as_i64());

    Ok(UserCardInfo {
        id,
        username,
        name,
        avatar_url,
        card_background_url,
        title,
        bio_excerpt,
        trust_level,
        badge_count,
        created_at,
        last_seen_at,
        time_read,
        topic_post_count,
        can_follow,
        is_followed,
        can_send_pm,
        location,
        website_name,
        gamification_score,
    })
}

/// 解析 `/user-badges/{username}.json` 徽章详情响应。
pub fn parse_user_badges_json(
    json: &str,
    base_url: &str,
) -> Result<Vec<UserBadgeItem>, serde_json::Error> {
    let val: serde_json::Value = serde_json::from_str(json)?;
    let mut badge_map: HashMap<u64, &serde_json::Value> = HashMap::new();
    if let Some(badges) = val.get("badges").and_then(|v| v.as_array()) {
        for b in badges {
            if let Some(bid) = b.get("id").and_then(|v| v.as_u64()) {
                badge_map.insert(bid, b);
            }
        }
    }
    let mut topic_map: HashMap<u64, String> = HashMap::new();
    if let Some(topics) = val.get("topics").and_then(|v| v.as_array()) {
        for t in topics {
            if let Some(tid) = t.get("id").and_then(|v| v.as_u64())
                && let Some(title) = t
                    .get("title")
                    .or_else(|| t.get("fancy_title"))
                    .and_then(|v| v.as_str())
            {
                let cleaned = clean_excerpt_text(title);
                if !cleaned.is_empty() {
                    topic_map.insert(tid, cleaned);
                }
            }
        }
    }

    let user_badges = val
        .get("user_badges")
        .and_then(|v| v.as_array())
        .map(Vec::as_slice)
        .unwrap_or(&[]);

    Ok(user_badges
        .iter()
        .filter_map(|ub| {
            let ub_id = ub.get("id").and_then(|v| v.as_u64())?;
            let badge_id = ub.get("badge_id").and_then(|v| v.as_u64())?;
            let badge_obj = ub.get("badge").or_else(|| badge_map.get(&badge_id).copied());
            let name = badge_obj
                .and_then(|b| b.get("name"))
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("未命名徽章")
                .to_string();
            let description = badge_obj
                .and_then(|b| b.get("description"))
                .and_then(|v| v.as_str())
                .map(clean_excerpt_text)
                .unwrap_or_default();
            let badge_type_id = badge_obj
                .and_then(|b| b.get("badge_type_id"))
                .and_then(|v| v.as_u64())
                .unwrap_or(3) as u32;
            let icon = badge_obj
                .and_then(|b| b.get("icon"))
                .and_then(|v| v.as_str())
                .and_then(|s| clean_optional_str(Some(s.to_string())));
            let image_url = badge_obj
                .and_then(|b| b.get("image_url"))
                .and_then(|v| v.as_str())
                .and_then(|u| resolve_site_url(u, base_url));
            let grant_count = badge_obj
                .and_then(|b| b.get("grant_count"))
                .and_then(|v| v.as_u64())
                .unwrap_or(0) as u32;
            let count = ub.get("count").and_then(|v| v.as_u64()).unwrap_or(1).max(1) as u32;
            let granted_at = ub
                .get("granted_at")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let is_favorite = ub
                .get("is_favorite")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let can_favorite = ub
                .get("can_favorite")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let topic_id = ub.get("topic_id").and_then(|v| v.as_u64());
            let post_number = ub
                .get("post_number")
                .and_then(|v| v.as_u64())
                .map(|n| n as u32);
            let topic_title = ub
                .get("topic_title")
                .and_then(|v| v.as_str())
                .and_then(|s| clean_optional_str(Some(s.to_string())))
                .or_else(|| topic_id.and_then(|tid| topic_map.get(&tid).cloned()));

            Some(UserBadgeItem {
                user_badge_id: ub_id,
                badge_id,
                name,
                description,
                badge_type_id,
                icon,
                image_url,
                grant_count,
                count,
                granted_at,
                is_favorite,
                can_favorite,
                topic_id,
                post_number,
                topic_title,
            })
        })
        .collect())
}

/// 解析 `/groups.json` 群组目录分页响应。
pub fn parse_groups_json(json: &str, base_url: &str) -> Result<GroupDirectoryPage, serde_json::Error> {
    let val: serde_json::Value = serde_json::from_str(json)?;
    let arr = val
        .get("groups")
        .and_then(|v| v.as_array())
        .map(Vec::as_slice)
        .unwrap_or(&[]);

    let groups: Vec<GroupItem> = arr
        .iter()
        .filter_map(|g| {
            let id = g.get("id").and_then(|v| v.as_u64())?;
            let name = g
                .get("name")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())?
                .to_string();
            let full_name = g
                .get("full_name")
                .and_then(|v| v.as_str())
                .and_then(|s| clean_optional_str(Some(s.to_string())));
            let display_name = g
                .get("display_name")
                .and_then(|v| v.as_str())
                .and_then(|s| clean_optional_str(Some(s.to_string())))
                .or_else(|| full_name.clone())
                .unwrap_or_else(|| name.clone());
            let bio_excerpt = g
                .get("bio_excerpt")
                .and_then(|v| v.as_str())
                .map(clean_excerpt_text)
                .filter(|s| !s.is_empty());
            let flair_url = g
                .get("flair_url")
                .and_then(|v| v.as_str())
                .and_then(|u| resolve_site_url(u, base_url));
            let flair_color = g
                .get("flair_color")
                .and_then(|v| v.as_str())
                .and_then(|s| clean_optional_str(Some(s.to_string())));
            let flair_bg_color = g
                .get("flair_bg_color")
                .and_then(|v| v.as_str())
                .and_then(|s| clean_optional_str(Some(s.to_string())));
            let user_count = g.get("user_count").and_then(|v| v.as_u64()).unwrap_or(0) as u32;
            let public_admission = g
                .get("public_admission")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let public_exit = g
                .get("public_exit")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let is_member = g
                .get("is_group_user")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let automatic = g
                .get("automatic")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            Some(GroupItem {
                id,
                name,
                display_name,
                full_name,
                bio_excerpt,
                flair_url,
                flair_color,
                flair_bg_color,
                user_count,
                public_admission,
                public_exit,
                is_member,
                automatic,
            })
        })
        .collect();

    let total = val
        .get("total_rows_groups")
        .and_then(|v| v.as_u64())
        .unwrap_or(groups.len() as u64) as u32;
    let has_more = val
        .get("load_more_groups")
        .and_then(|v| v.as_str())
        .is_some_and(|s| !s.trim().is_empty());

    Ok(GroupDirectoryPage {
        groups,
        total,
        has_more,
    })
}

fn extract_revision_pair(
    val: Option<&serde_json::Value>,
) -> (Option<&serde_json::Value>, Option<&serde_json::Value>) {
    match val {
        Some(serde_json::Value::Array(arr)) => (arr.first(), arr.get(1)),
        Some(serde_json::Value::Object(map)) => (map.get("previous"), map.get("current")),
        _ => (None, None),
    }
}

/// 解析 `/posts/{id}/revisions/*.json` 编辑历史与 Diff（兼容 `[previous, current]` 数组与对象格式）。
pub fn parse_post_revision_json(
    json: &str,
    post_id: u64,
    base_url: &str,
) -> Result<PostRevisionDetail, serde_json::Error> {
    let val: serde_json::Value = serde_json::from_str(json)?;
    let current_revision = val
        .get("current_revision")
        .and_then(|v| v.as_u64())
        .unwrap_or(1) as u32;
    let first_revision = val
        .get("first_revision")
        .and_then(|v| v.as_u64())
        .unwrap_or(1) as u32;
    let previous_revision = val
        .get("previous_revision")
        .and_then(|v| v.as_u64())
        .unwrap_or(current_revision as u64) as u32;
    let next_revision = val
        .get("next_revision")
        .and_then(|v| v.as_u64())
        .map(|n| n as u32);
    let last_revision = val
        .get("last_revision")
        .and_then(|v| v.as_u64())
        .unwrap_or(current_revision as u64) as u32;
    let current_version = val
        .get("current_version")
        .and_then(|v| v.as_u64())
        .unwrap_or(current_revision as u64) as u32;
    let version_count = val
        .get("version_count")
        .and_then(|v| v.as_u64())
        .unwrap_or(last_revision as u64) as u32;
    let username = val
        .get("username")
        .and_then(|v| v.as_str())
        .unwrap_or("system")
        .to_string();
    let display_username = val
        .get("display_username")
        .and_then(|v| v.as_str())
        .and_then(|s| clean_optional_str(Some(s.to_string())));
    let acting_user_name = val
        .get("acting_user_name")
        .and_then(|v| v.as_str())
        .and_then(|s| clean_optional_str(Some(s.to_string())));
    let avatar_url = val
        .get("avatar_template")
        .and_then(|v| v.as_str())
        .and_then(|tmpl| resolve_avatar_url(tmpl, base_url, 96));
    let created_at = val
        .get("created_at")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let edit_reason = val
        .get("edit_reason")
        .and_then(|v| v.as_str())
        .and_then(|s| clean_optional_str(Some(s.to_string())));

    let body_changes = val.get("body_changes");
    let inline_diff_html = body_changes
        .and_then(|b| b.get("inline"))
        .and_then(|v| v.as_str())
        .and_then(|s| clean_optional_str(Some(s.to_string())));
    let side_by_side_html = body_changes
        .and_then(|b| b.get("side_by_side"))
        .and_then(|v| v.as_str())
        .and_then(|s| clean_optional_str(Some(s.to_string())));

    let (title_prev, title_curr) = extract_revision_pair(val.get("title_changes"));
    let title_before = title_prev
        .and_then(|v| v.as_str())
        .and_then(|s| clean_optional_str(Some(s.to_string())));
    let title_after = title_curr
        .and_then(|v| v.as_str())
        .and_then(|s| clean_optional_str(Some(s.to_string())));

    let extract_tags = |v: Option<&serde_json::Value>| -> Vec<String> {
        v.and_then(|x| x.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|item| {
                        item.as_str()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(str::to_string)
                            .or_else(|| {
                                item.get("name")
                                    .and_then(|n| n.as_str())
                                    .map(str::trim)
                                    .filter(|s| !s.is_empty())
                                    .map(str::to_string)
                            })
                    })
                    .collect()
            })
            .unwrap_or_default()
    };
    let (tags_prev, tags_curr) = extract_revision_pair(val.get("tags_changes"));
    let tags_before = extract_tags(tags_prev);
    let tags_after = extract_tags(tags_curr);

    let (cat_prev, cat_curr) = extract_revision_pair(val.get("category_id_changes"));
    let category_id_before = cat_prev.and_then(parse_value_u32);
    let category_id_after = cat_curr.and_then(parse_value_u32);

    let (wiki_prev, wiki_curr) = extract_revision_pair(val.get("wiki_changes"));
    let wiki_before = wiki_prev.and_then(|v| v.as_bool());
    let wiki_after = wiki_curr.and_then(|v| v.as_bool());

    let (reply_prev, reply_curr) = extract_revision_pair(val.get("reply_to_post_number_changes"));
    let reply_to_post_number_before = reply_prev.and_then(parse_value_u32);
    let reply_to_post_number_after = reply_curr.and_then(parse_value_u32);

    let diff_error = val
        .get("diff_error")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);

    Ok(PostRevisionDetail {
        post_id: val.get("post_id").and_then(|v| v.as_u64()).unwrap_or(post_id),
        first_revision,
        previous_revision,
        current_revision,
        next_revision,
        last_revision,
        current_version,
        version_count,
        username,
        display_username,
        acting_user_name,
        avatar_url,
        created_at,
        edit_reason,
        inline_diff_html,
        side_by_side_html,
        title_before,
        title_after,
        tags_before,
        tags_after,
        category_id_before,
        category_id_after,
        wiki_before,
        wiki_after,
        reply_to_post_number_before,
        reply_to_post_number_after,
        diff_error,
    })
}

fn parse_pending_post_value(val: &serde_json::Value) -> Option<PendingPost> {
    parse_pending_post_value_with_topic(val, None)
}

fn parse_pending_post_value_with_topic(
    val: &serde_json::Value,
    fallback_topic_id: Option<u64>,
) -> Option<PendingPost> {
    let mut parsed: PendingPost = serde_json::from_value(val.clone()).ok()?;
    if parsed.id == 0 {
        return None;
    }
    if parsed.topic_id.is_none() {
        parsed.topic_id = fallback_topic_id;
    }
    parsed.topic_url = clean_optional_str(parsed.topic_url);
    parsed.title = clean_optional_str(parsed.title);
    parsed.created_at = clean_optional_str(parsed.created_at);
    parsed.username = clean_optional_str(parsed.username);
    Some(parsed)
}

/// 解析 `GET /posts/{username}/pending.json` 响应体。
pub fn parse_pending_posts_json(json: &str) -> Result<Vec<PendingPost>, serde_json::Error> {
    let val: serde_json::Value = serde_json::from_str(json)?;
    let list = if let Some(arr) = val.get("pending_posts").and_then(|v| v.as_array()) {
        arr.as_slice()
    } else if let Some(arr) = val.as_array() {
        arr.as_slice()
    } else {
        return Ok(Vec::new());
    };
    Ok(list.iter().filter_map(parse_pending_post_value).collect())
}

#[derive(Default)]
struct ParsedDraftPayload {
    reply: Option<String>,
    title: Option<String>,
    category_id: Option<u32>,
    tags: Vec<String>,
    reply_to_post_number: Option<u32>,
    action: Option<String>,
    recipients: Vec<String>,
    archetype_id: Option<String>,
    composer_time: Option<u64>,
    typing_time: Option<u64>,
}

fn parse_draft_payload_fields(raw_data: Option<&serde_json::Value>) -> (String, ParsedDraftPayload) {
    let (data_json, obj_opt) = match raw_data {
        Some(serde_json::Value::String(s)) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                return (String::new(), ParsedDraftPayload::default());
            }
            let parsed = serde_json::from_str::<serde_json::Value>(trimmed).ok();
            (s.clone(), parsed)
        }
        Some(v @ serde_json::Value::Object(_)) => {
            (serde_json::to_string(v).unwrap_or_default(), Some(v.clone()))
        }
        _ => return (String::new(), ParsedDraftPayload::default()),
    };

    let Some(obj) = obj_opt.and_then(|v| v.as_object().cloned()) else {
        return (data_json, ParsedDraftPayload::default());
    };

    let reply = obj.get("reply").and_then(|v| v.as_str()).map(str::to_string);
    let title = obj.get("title").and_then(|v| v.as_str()).map(str::to_string);
    let category_id = obj
        .get("categoryId")
        .or_else(|| obj.get("category_id"))
        .and_then(parse_positive_u32);
    let tags = obj
        .get("tags")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|item| {
                    item.as_str()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string)
                        .or_else(|| {
                            item.get("name")
                                .and_then(|n| n.as_str())
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                                .map(str::to_string)
                        })
                })
                .collect()
        })
        .unwrap_or_default();
    let reply_to_post_number = obj
        .get("replyToPostNumber")
        .or_else(|| obj.get("reply_to_post_number"))
        .and_then(parse_positive_u32);
    let action = obj
        .get("action")
        .and_then(|v| v.as_str())
        .and_then(|s| clean_optional_str(Some(s.to_string())));
    let recipients = match obj.get("recipients") {
        Some(serde_json::Value::Array(arr)) => arr
            .iter()
            .filter_map(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect(),
        Some(serde_json::Value::String(s)) => s
            .split(',')
            .map(str::trim)
            .filter(|x| !x.is_empty())
            .map(str::to_string)
            .collect(),
        _ => Vec::new(),
    };
    let archetype_id = obj
        .get("archetypeId")
        .or_else(|| obj.get("archetype_id"))
        .and_then(|v| v.as_str())
        .and_then(|s| clean_optional_str(Some(s.to_string())));
    let composer_time = obj
        .get("composerTime")
        .or_else(|| obj.get("composer_time"))
        .and_then(parse_value_u64);
    let typing_time = obj
        .get("typingTime")
        .or_else(|| obj.get("typing_time"))
        .and_then(parse_value_u64);

    (
        data_json,
        ParsedDraftPayload {
            reply,
            title,
            category_id,
            tags,
            reply_to_post_number,
            action,
            recipients,
            archetype_id,
            composer_time,
            typing_time,
        },
    )
}

fn infer_topic_id_from_draft_key(draft_key: &str) -> Option<u64> {
    let rest = draft_key.strip_prefix("topic_")?;
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    if digits.is_empty() {
        None
    } else {
        digits.parse::<u64>().ok().filter(|&id| id > 0)
    }
}

/// 解析 `GET /drafts/{draft_key}.json` 响应体。
pub fn parse_cloud_draft_single_json(
    json: &str,
    draft_key: &str,
) -> Result<Option<CloudDraftSingle>, serde_json::Error> {
    let val: serde_json::Value = serde_json::from_str(json)?;
    let Some(raw_draft) = val.get("draft") else {
        return Ok(None);
    };
    if raw_draft.is_null() {
        return Ok(None);
    }
    if raw_draft.as_str().is_some_and(|s| s.trim().is_empty()) {
        return Ok(None);
    }
    let (data_json, payload) = parse_draft_payload_fields(Some(raw_draft));
    let draft_sequence = val
        .get("draft_sequence")
        .or_else(|| val.get("sequence"))
        .and_then(parse_value_u32)
        .unwrap_or(0);
    Ok(Some(CloudDraftSingle {
        draft_key: draft_key.trim().to_string(),
        data_json,
        draft_sequence,
        reply: payload.reply,
        title: payload.title,
        category_id: payload.category_id,
        tags: payload.tags,
        reply_to_post_number: payload.reply_to_post_number,
        action: payload.action,
        recipients: payload.recipients,
        archetype_id: payload.archetype_id,
        composer_time: payload.composer_time,
        typing_time: payload.typing_time,
    }))
}

/// 解析 `GET /drafts.json` 草稿列表响应体。
pub fn parse_cloud_drafts_list_json(
    json: &str,
    base_url: &str,
) -> Result<Vec<CloudDraftRecord>, serde_json::Error> {
    let val: serde_json::Value = serde_json::from_str(json)?;
    let items = if let Some(arr) = val.get("drafts").and_then(|v| v.as_array()) {
        arr.as_slice()
    } else if let Some(arr) = val.as_array() {
        arr.as_slice()
    } else {
        return Ok(Vec::new());
    };

    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let Some(obj) = item.as_object() else {
            continue;
        };
        let Some(draft_key) = obj
            .get("draft_key")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
        else {
            continue;
        };
        let (data_json, payload) = parse_draft_payload_fields(obj.get("data"));
        let draft_sequence = obj
            .get("draft_sequence")
            .or_else(|| obj.get("sequence"))
            .and_then(parse_value_u32)
            .unwrap_or(0);
        let title = obj
            .get("title")
            .and_then(|v| v.as_str())
            .and_then(|s| clean_optional_str(Some(s.to_string())));
        let excerpt = obj
            .get("excerpt")
            .and_then(|v| v.as_str())
            .map(clean_excerpt_text)
            .filter(|s| !s.is_empty());
        let updated_at = obj
            .get("updated_at")
            .or_else(|| obj.get("created_at"))
            .and_then(|v| v.as_str())
            .and_then(|s| clean_optional_str(Some(s.to_string())));
        let username = obj
            .get("username")
            .and_then(|v| v.as_str())
            .and_then(|s| clean_optional_str(Some(s.to_string())));
        let avatar_url = obj
            .get("avatar_template")
            .and_then(|v| v.as_str())
            .and_then(|tmpl| resolve_avatar_url(tmpl, base_url, 96));
        let topic_id = obj
            .get("topic_id")
            .and_then(parse_value_u64)
            .filter(|&id| id > 0)
            .or_else(|| infer_topic_id_from_draft_key(&draft_key));
        let archetype = obj
            .get("archetype")
            .and_then(|v| v.as_str())
            .and_then(|s| clean_optional_str(Some(s.to_string())));

        out.push(CloudDraftRecord {
            draft_key,
            data_json,
            draft_sequence,
            title,
            excerpt,
            updated_at,
            username,
            avatar_url,
            topic_id,
            archetype,
            reply: payload.reply,
            draft_title: payload.title,
            category_id: payload.category_id,
            tags: payload.tags,
            reply_to_post_number: payload.reply_to_post_number,
            action: payload.action,
            recipients: payload.recipients,
            archetype_id: payload.archetype_id,
        });
    }
    Ok(out)
}

/// 解析 `GET /composer/mentions` 校验响应体。
pub fn parse_composer_mentions_json(
    json: &str,
) -> Result<ComposerMentionCheckResult, serde_json::Error> {
    serde_json::from_str(json)
}

fn match_quote_open_tag(bytes: &[u8], start: usize) -> Option<usize> {
    let prefix = b"[quote";
    if bytes.len().saturating_sub(start) < prefix.len() + 1 {
        return None;
    }
    if !bytes[start..start + prefix.len()].eq_ignore_ascii_case(prefix) {
        return None;
    }
    let next = bytes[start + prefix.len()];
    if !(next == b']' || next == b'=' || next == b':' || next.is_ascii_whitespace()) {
        return None;
    }
    let mut pos = start + prefix.len();
    let mut quote_char: Option<u8> = None;
    while pos < bytes.len() {
        let b = bytes[pos];
        if let Some(q) = quote_char {
            if b == b'\\' && pos + 1 < bytes.len() {
                pos += 2;
                continue;
            }
            if b == q {
                quote_char = None;
            }
        } else if b == b'"' || b == b'\'' {
            quote_char = Some(b);
        } else if b == b']' {
            return Some(pos + 1);
        } else if b == b'\n' {
            return None;
        }
        pos += 1;
    }
    None
}

fn match_quote_close_tag(bytes: &[u8], start: usize) -> Option<usize> {
    let prefix = b"[/quote";
    if bytes.len().saturating_sub(start) < prefix.len() + 1 {
        return None;
    }
    if !bytes[start..start + prefix.len()].eq_ignore_ascii_case(prefix) {
        return None;
    }
    let mut pos = start + prefix.len();
    while pos < bytes.len() && bytes[pos].is_ascii_whitespace() && bytes[pos] != b'\n' {
        pos += 1;
    }
    if pos < bytes.len() && bytes[pos] == b']' {
        Some(pos + 1)
    } else {
        None
    }
}

/// 剥离 Discourse 正文中的 `[quote...]...[/quote]` 嵌套引用块。
///
/// 支持带属性或不带属性的开标签（如 `[quote="用户, post:1, topic:2"]` 与 `[quote]`）、
/// 大小写不敏感匹配以及多层嵌套引用；若遇到未闭合的残留标签或引号属性内的 `]`，
/// 均能安全容错而不会误删正常正文。
pub fn strip_discourse_quotes(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let len = bytes.len();
    let mut open_stack: Vec<usize> = Vec::new();
    let mut matched_ranges: Vec<(usize, usize)> = Vec::new();
    let mut idx = 0usize;

    while idx < len {
        if bytes[idx] == b'[' {
            if let Some(close_end) = match_quote_close_tag(bytes, idx) {
                if let Some(open_start) = open_stack.pop() {
                    matched_ranges.push((open_start, close_end));
                }
                idx = close_end;
                continue;
            }
            if let Some(open_end) = match_quote_open_tag(bytes, idx) {
                open_stack.push(idx);
                idx = open_end;
                continue;
            }
        }
        idx += 1;
    }

    if matched_ranges.is_empty() {
        return raw.trim().to_string();
    }

    matched_ranges.sort_unstable_by_key(|r| r.0);
    let mut merged: Vec<(usize, usize)> = Vec::with_capacity(matched_ranges.len());
    for (start, end) in matched_ranges {
        if let Some((_, last_end)) = merged.last_mut()
            && start <= *last_end
        {
            if end > *last_end {
                *last_end = end;
            }
        } else {
            merged.push((start, end));
        }
    }

    let mut out = String::with_capacity(raw.len());
    let mut cursor = 0usize;
    for (start, end) in merged {
        if start > cursor {
            out.push_str(&raw[cursor..start]);
        }
        cursor = cursor.max(end);
    }
    if cursor < len {
        out.push_str(&raw[cursor..]);
    }
    out.trim().to_string()
}

fn extract_style_css_number(chunk: &str, var_name: &str) -> Option<u32> {
    let idx = chunk.find(var_name)?;
    let rest = &chunk[idx + var_name.len()..];
    let after_colon = rest.trim_start().strip_prefix(':')?.trim_start();
    let num_str: String = after_colon
        .chars()
        .take_while(|c| c.is_ascii_digit() || *c == '.')
        .collect();
    if num_str.is_empty() {
        return None;
    }
    num_str.parse::<f64>().ok().map(|v| v.round().max(0.0) as u32)
}

fn extract_tag_text_by_class_marker(chunk: &str, marker: &str) -> Option<String> {
    let idx = chunk.find(marker)?;
    let after = &chunk[idx + marker.len()..];
    let gt = after.find('>')?;
    let body = &after[gt + 1..];
    let end = body.find('<')?;
    let cleaned = clean_excerpt_text(&body[..end]);
    if cleaned.is_empty() {
        None
    } else {
        Some(cleaned)
    }
}

fn extract_nums_pair(text: &str) -> Option<(u32, u32)> {
    let mut nums: Vec<u32> = Vec::new();
    let mut cur = String::new();
    for ch in text.chars() {
        if ch.is_ascii_digit() {
            cur.push(ch);
        } else if ch == ',' || ch == '，' {
            continue;
        } else if !cur.is_empty() {
            if let Ok(v) = cur.parse::<u32>() {
                nums.push(v);
            }
            cur.clear();
        }
    }
    if !cur.is_empty()
        && let Ok(v) = cur.parse::<u32>()
    {
        nums.push(v);
    }
    if nums.len() >= 2 {
        Some((nums[0], nums[1]))
    } else {
        None
    }
}

/// 检查某处以 `marker` 开头的 HTML 标签头部的 `class="..."` 属性是否包含指定独立类名。
fn opening_tag_has_class(chunk_after_marker: &str, class_name: &str) -> bool {
    let head = chunk_after_marker
        .split('>')
        .next()
        .unwrap_or("");
    head.split(['"', '\'', ' ', '\t', '\r', '\n'])
        .any(|token| token == class_name)
}

/// 在区间内查找带指定标记元素的开始属性，判断其是否包含 `class_name`。
fn marker_element_has_class(scope: &str, marker: &str, class_name: &str) -> bool {
    let Some(idx) = scope.find(marker) else {
        return false;
    };
    let rest = &scope[idx..];
    let head = rest.split('>').next().unwrap_or("");
    head.split(['"', '\'', ' ', '\t', '\r', '\n'])
        .any(|token| token == class_name)
}

/// 按起始位置切片到下一个常见模块边界之前，防止跨卡片误读取节点。
fn slice_until_any_marker<'a>(chunk: &'a str, max_bytes: usize, stop_markers: &[&str]) -> &'a str {
    let limit = chunk.len().min(max_bytes);
    let mut end = limit;
    // 确保不会落在 UTF-8 多字节字符中间
    while end > 0 && !chunk.is_char_boundary(end) {
        end -= 1;
    }
    let slice = &chunk[..end];
    let mut cut = slice.len();
    for m in stop_markers {
        if let Some(pos) = slice.find(m) {
            cut = cut.min(pos);
        }
    }
    &slice[..cut]
}

/// 解析 `https://connect.linux.do/` HTML 中的 TL2/TL3 周期统计卡片。
pub fn parse_connect_trust_level_html(
    html: &str,
    current_level: u8,
) -> Result<TrustLevelProgress, String> {
    let card_idx = html
        .find("tl3-ring")
        .or_else(|| html.find("tl3-bar-item"))
        .or_else(|| html.find("tl3-quota-card"))
        .ok_or_else(|| "页面中未包含信任等级统计卡片".to_string())?;
    let mut card_scope_start = html[..card_idx]
        .rfind("class=\"card\"")
        .or_else(|| html[..card_idx].rfind("class=\"card "))
        .or_else(|| html[..card_idx].rfind("card-header"))
        .or_else(|| html[..card_idx].rfind("card-title"))
        .unwrap_or_else(|| card_idx.saturating_sub(1024));
    while card_scope_start > 0 && !html.is_char_boundary(card_scope_start) {
        card_scope_start -= 1;
    }
    let mut scope_start = card_idx.saturating_sub(512);
    while scope_start > 0 && !html.is_char_boundary(scope_start) {
        scope_start -= 1;
    }
    let header_scope = &html[card_scope_start..];
    let scope = &html[scope_start..];

    let title = extract_tag_text_by_class_marker(header_scope, "card-title");
    let subtitle = extract_tag_text_by_class_marker(header_scope, "card-subtitle");

    let period_days = subtitle.as_deref().and_then(|sub| {
        let mut digits = String::new();
        for ch in sub.chars() {
            if ch.is_ascii_digit() {
                digits.push(ch);
            } else if !digits.is_empty() {
                break;
            }
        }
        digits.parse::<u32>().ok()
    });

    let (badge_text, badge_is_success, badge_is_explicit) =
        if let Some(txt) = extract_tag_text_by_class_marker(header_scope, "badge-success") {
            (Some(txt), true, true)
        } else if let Some(txt) = extract_tag_text_by_class_marker(header_scope, "badge-danger") {
            (Some(txt), false, true)
        } else if let Some(txt) = extract_tag_text_by_class_marker(header_scope, "badge-warning") {
            (Some(txt), false, true)
        } else {
            (extract_tag_text_by_class_marker(header_scope, "badge"), false, false)
        };

    let mut rings: Vec<TrustLevelMetric> = Vec::new();
    for part in scope.split("tl3-ring\"").skip(1) {
        let window = slice_until_any_marker(
            part,
            800,
            &["tl3-bar-item", "tl3-quota-card", "tl3-veto-item"],
        );
        let Some(label) = extract_tag_text_by_class_marker(window, "tl3-ring-label") else {
            continue;
        };
        let current = extract_style_css_number(window, "--val").unwrap_or(0);
        let required = extract_style_css_number(window, "--max").unwrap_or(0);
        let met = marker_element_has_class(window, "tl3-ring-circle", "met")
            || (required > 0 && current >= required);
        rings.push(TrustLevelMetric {
            label,
            current,
            required,
            suffix: String::new(),
            met,
        });
    }

    let mut bars: Vec<TrustLevelMetric> = Vec::new();
    for part in scope.split("tl3-bar-item").skip(1) {
        let window = slice_until_any_marker(
            part,
            900,
            &["tl3-quota-card", "tl3-veto-item", "tl3-ring\""],
        );
        let Some(label) = extract_tag_text_by_class_marker(window, "tl3-bar-label") else {
            continue;
        };
        let nums_text = extract_tag_text_by_class_marker(window, "tl3-bar-nums");
        let (current, required) = nums_text
            .as_deref()
            .and_then(extract_nums_pair)
            .unwrap_or_else(|| {
                (
                    extract_style_css_number(window, "--val").unwrap_or(0),
                    extract_style_css_number(window, "--max").unwrap_or(0),
                )
            });
        let met = marker_element_has_class(window, "tl3-bar-fill", "met")
            || (required > 0 && current >= required);
        if !bars.iter().any(|m| m.label == label) && !rings.iter().any(|m| m.label == label) {
            bars.push(TrustLevelMetric {
                label,
                current,
                required,
                suffix: String::new(),
                met,
            });
        }
    }

    let mut quotas: Vec<TrustLevelQuota> = Vec::new();
    for part in scope.split("tl3-quota-card").skip(1) {
        let met = !opening_tag_has_class(part, "unmet");
        let window = slice_until_any_marker(part, 1200, &["tl3-veto-item", "card-footer"]);
        let Some(label) = extract_tag_text_by_class_marker(window, "tl3-quota-label") else {
            continue;
        };
        let nums_text = extract_tag_text_by_class_marker(window, "tl3-quota-nums");
        let (current, limit) = nums_text
            .as_deref()
            .and_then(extract_nums_pair)
            .unwrap_or((0, 5));

        let mut total_slots = 0_u32;
        let mut used_slots = 0_u32;
        for slot_part in window.split("tl3-slot").skip(1) {
            // 排除外层容器 `tl3-slots` 等类名误匹配，仅计数独立的 `tl3-slot` 槽位元素
            if slot_part
                .chars()
                .next()
                .is_some_and(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
            {
                continue;
            }
            total_slots += 1;
            if opening_tag_has_class(slot_part, "used") {
                used_slots += 1;
            }
        }
        let total_slots = if total_slots == 0 {
            limit.clamp(1, 10).max(5)
        } else {
            total_slots
        };
        if used_slots == 0 && current > 0 {
            used_slots = current.min(total_slots);
        }

        quotas.push(TrustLevelQuota {
            label,
            current,
            limit,
            used_slots,
            total_slots,
            met,
        });
    }

    let mut vetos: Vec<TrustLevelVeto> = Vec::new();
    for part in scope.split("tl3-veto-item").skip(1) {
        let met = !opening_tag_has_class(part, "unmet");
        let window = slice_until_any_marker(part, 1400, &["card-footer", "status-met", "status-unmet"]);
        let face_slice = if met {
            window
                .find("tl3-veto-front")
                .map(|i| &window[i..])
                .unwrap_or(window)
        } else {
            window
                .find("tl3-veto-back")
                .map(|i| &window[i..])
                .or_else(|| window.find("tl3-veto-front").map(|i| &window[i..]))
                .unwrap_or(window)
        };
        let Some(label) = extract_tag_text_by_class_marker(face_slice, "tl3-veto-label") else {
            continue;
        };
        let desc = extract_tag_text_by_class_marker(face_slice, "tl3-veto-desc")
            .unwrap_or_else(|| "过去 6 个月".to_string());
        let value = extract_tag_text_by_class_marker(face_slice, "tl3-veto-value")
            .unwrap_or_else(|| "0".to_string());
        vetos.push(TrustLevelVeto {
            label,
            desc,
            value,
            met,
        });
    }

    let mut metrics = Vec::with_capacity(rings.len() + bars.len());
    metrics.extend(rings.iter().cloned());
    metrics.extend(bars.iter().cloned());

    if metrics.is_empty() && quotas.is_empty() {
        return Err("未能从 Connect 页面提取出有效指标".to_string());
    }

    let footer_hint = extract_tag_text_by_class_marker(header_scope, "text-hint");
    let (status_text, status_is_met) =
        if let Some(txt) = extract_tag_text_by_class_marker(header_scope, "status-met") {
            (Some(txt), Some(true))
        } else if let Some(txt) = extract_tag_text_by_class_marker(header_scope, "status-unmet") {
            (Some(txt), Some(false))
        } else {
            (
                extract_tag_text_by_class_marker(header_scope, "card-footer"),
                None,
            )
        };

    let all_met = if badge_is_explicit {
        badge_is_success
    } else if let Some(sm) = status_is_met {
        sm
    } else {
        metrics.iter().all(|m| m.met)
            && quotas.iter().all(|q| q.met)
            && vetos.iter().all(|v| v.met)
    };

    let mut notes = Vec::new();
    if let Some(sub) = subtitle.as_ref() {
        notes.push(sub.clone());
    }
    if let Some(hint) = footer_hint.as_ref() {
        notes.push(hint.clone());
    }
    if let Some(st) = status_text.as_ref() {
        notes.push(st.clone());
    }

    let target_level = if current_level >= 3 {
        3
    } else {
        (current_level + 1).min(4)
    };

    Ok(TrustLevelProgress {
        current_level,
        target_level,
        period_days,
        source_label: "connect.linux.do 实时统计".to_string(),
        is_fallback: false,
        metrics,
        notes,
        title,
        subtitle,
        badge_text,
        all_met,
        rings,
        bars,
        quotas,
        vetos,
        footer_hint,
        status_text,
    })
}

/// 当未能直连解析 `connect.linux.do` 时，结合 `UserSummaryStats` 构造 Discourse 标准等级要求参考卡片。
pub fn build_fallback_trust_level_progress(
    current_level: u8,
    summary: Option<&UserSummaryStats>,
    reason: Option<&str>,
) -> TrustLevelProgress {
    let s = summary.cloned().unwrap_or_default();
    let minutes_read = (s.time_read_secs / 60) as u32;
    let (target_level, period_days, rings, bars) = match current_level {
        0 => (
            1,
            None,
            vec![
                TrustLevelMetric {
                    label: "浏览话题数".to_string(),
                    current: s.topics_entered,
                    required: 5,
                    suffix: "篇".to_string(),
                    met: s.topics_entered >= 5,
                },
                TrustLevelMetric {
                    label: "阅读帖子数".to_string(),
                    current: s.posts_read_count,
                    required: 30,
                    suffix: "条".to_string(),
                    met: s.posts_read_count >= 30,
                },
                TrustLevelMetric {
                    label: "累计阅读时长".to_string(),
                    current: minutes_read,
                    required: 10,
                    suffix: "分钟".to_string(),
                    met: minutes_read >= 10,
                },
            ],
            Vec::new(),
        ),
        1 => (
            2,
            None,
            vec![
                TrustLevelMetric {
                    label: "访问天数".to_string(),
                    current: s.days_visited,
                    required: 15,
                    suffix: "天".to_string(),
                    met: s.days_visited >= 15,
                },
                TrustLevelMetric {
                    label: "浏览话题".to_string(),
                    current: s.topics_entered,
                    required: 20,
                    suffix: "篇".to_string(),
                    met: s.topics_entered >= 20,
                },
                TrustLevelMetric {
                    label: "浏览帖子".to_string(),
                    current: s.posts_read_count,
                    required: 100,
                    suffix: "条".to_string(),
                    met: s.posts_read_count >= 100,
                },
            ],
            vec![
                TrustLevelMetric {
                    label: "累计阅读时长（分钟）".to_string(),
                    current: minutes_read,
                    required: 60,
                    suffix: "分钟".to_string(),
                    met: minutes_read >= 60,
                },
                TrustLevelMetric {
                    label: "送出点赞".to_string(),
                    current: s.likes_given,
                    required: 1,
                    suffix: "次".to_string(),
                    met: s.likes_given >= 1,
                },
                TrustLevelMetric {
                    label: "收到点赞".to_string(),
                    current: s.likes_received,
                    required: 1,
                    suffix: "次".to_string(),
                    met: s.likes_received >= 1,
                },
            ],
        ),
        _ => (
            3,
            Some(100),
            vec![
                TrustLevelMetric {
                    label: "访问天数".to_string(),
                    current: s.days_visited,
                    required: 50,
                    suffix: "天".to_string(),
                    met: s.days_visited >= 50,
                },
                TrustLevelMetric {
                    label: "浏览话题".to_string(),
                    current: s.topics_entered,
                    required: 500,
                    suffix: "篇".to_string(),
                    met: s.topics_entered >= 500,
                },
                TrustLevelMetric {
                    label: "浏览帖子".to_string(),
                    current: s.posts_read_count,
                    required: 20_000,
                    suffix: "条".to_string(),
                    met: s.posts_read_count >= 20_000,
                },
            ],
            vec![
                TrustLevelMetric {
                    label: "送出点赞".to_string(),
                    current: s.likes_given,
                    required: 30,
                    suffix: "次".to_string(),
                    met: s.likes_given >= 30,
                },
                TrustLevelMetric {
                    label: "收到点赞".to_string(),
                    current: s.likes_received,
                    required: 20,
                    suffix: "次".to_string(),
                    met: s.likes_received >= 20,
                },
            ],
        ),
    };

    let mut metrics = Vec::with_capacity(rings.len() + bars.len());
    metrics.extend(rings.iter().cloned());
    metrics.extend(bars.iter().cloned());
    let all_met = !metrics.is_empty() && metrics.iter().all(|m| m.met);

    let title = Some(format!("信任级别 {target_level} 的要求"));
    let subtitle = Some(match period_days {
        Some(days) => format!("过去 {days} 天内的数据（论坛摘要估算）"),
        None => "历史统计摘要估算".to_string(),
    });
    let badge_text = Some(if all_met {
        "已达到".to_string()
    } else {
        "进行中".to_string()
    });
    let footer_hint = Some("以上\"话题\"指主帖，\"帖子\"即传统意义的回复。".to_string());
    let status_text = Some(if all_met {
        format!("已达到信任级别 {target_level} 基础活跃指标，请保持。")
    } else {
        format!("部分指标尚未达到信任级别 {target_level} 要求。")
    });

    let mut notes = vec![
        "当前展示基于账号历史统计摘要估算的等级进度参考；TL2/TL3 滚动 100 天精准考核指标由 connect.linux.do 提供。".to_string(),
    ];
    if let Some(r) = reason.map(str::trim).filter(|s| !s.is_empty()) {
        notes.push(format!("Connect 页面暂未直出：{r}"));
    }

    TrustLevelProgress {
        current_level,
        target_level,
        period_days,
        source_label: "论坛资料摘要推算".to_string(),
        is_fallback: true,
        metrics,
        notes,
        title,
        subtitle,
        badge_text,
        all_met,
        rings,
        bars,
        quotas: Vec::new(),
        vetos: Vec::new(),
        footer_hint,
        status_text,
    }
}

/// 解析 `/chat/api/channels` 公共频道目录响应。
pub fn parse_browse_chat_channels_json(
    json: &str,
    base_url: &str,
) -> Result<Vec<ChatChannelItem>, serde_json::Error> {
    let val: serde_json::Value = serde_json::from_str(json)?;
    let arr = val
        .get("channels")
        .and_then(|v| v.as_array())
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    Ok(arr
        .iter()
        .filter_map(|item| parse_chat_channel_value(item, None, false, base_url))
        .collect())
}

/// 解析 `/chat/api/channels/{id}/threads` 创建或获取线程响应，提取 `thread_id`。
pub fn parse_create_chat_thread_json(json: &str) -> Result<u64, String> {
    let val: serde_json::Value =
        serde_json::from_str(json).map_err(|e| format!("解析 Thread 响应失败: {e}"))?;
    val.get("thread")
        .and_then(|t| t.get("id"))
        .or_else(|| val.get("id"))
        .and_then(|v| v.as_u64())
        .ok_or_else(|| "创建线程响应缺少 thread.id".to_string())
}

/// 解析 `/chat/api/search` 聊天消息搜索响应。
pub fn parse_chat_search_json(
    json: &str,
    base_url: &str,
) -> Result<ChatSearchPage, serde_json::Error> {
    let val: serde_json::Value = serde_json::from_str(json)?;
    let messages = val
        .get("messages")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|item| parse_chat_message_value(item, 0, base_url))
                .collect()
        })
        .unwrap_or_default();
    let has_more = val
        .get("meta")
        .and_then(|m| m.get("has_more"))
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    Ok(ChatSearchPage { messages, has_more })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_site_json_with_mixed_top_tags_icons_and_logos() {
        let json = r####"{
            "can_tag_topics": true,
            "categories": [
                {
                    "id": 4,
                    "name": "开发调优",
                    "slug": "develop",
                    "color": "DA7756",
                    "topic_count": 500,
                    "position": 1,
                    "icon": "fa-solid fa-code",
                    "topic_template": "### 问题描述\n请填写详细内容",
                    "minimum_required_tags": 1,
                    "required_tag_groups": [{"name": "优先级", "min_count": 1}],
                    "allowed_tags": ["rust", {"id": 2, "name": "bug"}],
                    "allowed_tag_groups": ["技术标签"],
                    "allow_global_tags": false,
                    "permission": 1,
                    "uploaded_logo": {"url": "/uploads/default/original/1X/dev.png"}
                },
                {
                    "id": 11,
                    "name": "搞七捻三",
                    "slug": "gossip",
                    "color": "7C3AED",
                    "topic_count": 800,
                    "position": 3,
                    "icon": "   ",
                    "permission": 2,
                    "uploaded_logo": {"url": "https://cdn.ldstatic.com/logo.png"}
                }
            ],
            "top_tags": ["rust", {"id": 2, "name": "gpui"}, {"id": 42, "slug": "rust-lang", "name": "Rust 编程"}]
        }"####;

        let site = parse_site_info_json(json, "https://linux.do").unwrap();
        assert!(site.can_tag_topics);
        assert_eq!(site.categories.len(), 2);
        assert_eq!(site.categories[0].name, "开发调优");
        assert_eq!(site.categories[0].icon.as_deref(), Some("fa-solid fa-code"));
        assert_eq!(
            site.categories[0].topic_template.as_deref(),
            Some("### 问题描述\n请填写详细内容")
        );
        assert_eq!(site.categories[0].minimum_required_tags, 1);
        assert_eq!(
            site.categories[0].required_tag_groups,
            vec![RequiredTagGroup {
                name: "优先级".into(),
                min_count: 1
            }]
        );
        assert_eq!(site.categories[0].allowed_tags, vec!["rust", "bug"]);
        assert_eq!(
            site.categories[0].allowed_tag_items,
            vec![
                SiteTopTag::from_name("rust"),
                SiteTopTag {
                    id: Some(2),
                    slug: None,
                    name: "bug".into(),
                }
            ]
        );
        assert_eq!(site.categories[0].allowed_tag_groups, vec!["技术标签"]);
        assert!(!site.categories[0].allow_global_tags);
        assert!(site.categories[0].can_create_topic(true));
        assert!(!site.categories[1].can_create_topic(true));
        assert!(site.categories[1].can_create_topic(false));
        assert_eq!(
            site.categories[0].uploaded_logo_url.as_deref(),
            Some("https://linux.do/uploads/default/original/1X/dev.png")
        );
        assert_eq!(site.categories[1].icon, None);
        assert_eq!(
            site.categories[1].uploaded_logo_url.as_deref(),
            Some("https://cdn.ldstatic.com/logo.png")
        );
        assert_eq!(
            site.top_tags,
            vec![
                SiteTopTag::from_name("rust"),
                SiteTopTag {
                    id: Some(2),
                    slug: None,
                    name: "gpui".into(),
                },
                SiteTopTag {
                    id: Some(42),
                    slug: Some("rust-lang".into()),
                    name: "Rust 编程".into(),
                },
            ]
        );
    }

    #[test]
    fn parses_topic_list_json_with_both_tag_formats_and_users() {
        let json = r#"{
            "users": [
                {"id": 10, "username": "liansishen", "name": "连思神", "avatar_template": "/user_avatar/linux.do/liansishen/{size}/1.png"}
            ],
            "topic_list": {
                "more_topics_url": "/latest?no_definitions=true&page=1",
                "topics": [
                    {
                        "id": 3282056,
                        "title": "Rust GPUI 重写 Linux.do 客户端",
                        "slug": "rust-gpui",
                        "category_id": 4,
                        "posts_count": 12,
                        "reply_count": 11,
                        "views": 600,
                        "like_count": 25,
                        "excerpt": "实测 <b>4K</b> @ 165Hz &hellip;",
                        "created_at": "2026-12-01T10:00:00.000Z",
                        "last_posted_at": "2026-12-01T12:00:00.000Z",
                        "unseen": false,
                        "unread_posts": 2,
                        "last_read_post_number": 12,
                        "tags": ["Rust", {"id": 9, "name": "GPUI", "slug": "gpui"}],
                        "posters": [{"description": "Original Poster", "user_id": 10}]
                    },
                    {
                        "id": 3282057,
                        "title": "未读字段缺失测试",
                        "slug": "missing-read",
                        "category_id": 4,
                        "posts_count": 1,
                        "reply_count": 0,
                        "views": 10,
                        "like_count": 0,
                        "created_at": "2026-12-01T10:00:00.000Z",
                        "last_posted_at": "2026-12-01T10:00:00.000Z",
                        "unseen": true,
                        "tags": []
                    }
                ]
            }
        }"#;

        let page = parse_topic_list_json(json, "https://linux.do", 0).unwrap();
        assert!(page.has_more);
        assert_eq!(page.next_page, 1);
        assert_eq!(page.topics.len(), 2);
        let item = &page.topics[0];
        assert_eq!(item.author_username, "liansishen");
        assert_eq!(item.op_username.as_deref(), Some("liansishen"));
        assert_eq!(item.author_name.as_deref(), Some("连思神"));
        assert_eq!(item.last_read_post_number, Some(12));
        assert_eq!(page.topics[1].last_read_post_number, None);
        assert_eq!(page.topics[1].author_username, "未知用户");
        assert_eq!(page.topics[1].op_username, None);
        assert_eq!(
            item.author_avatar_url.as_deref(),
            Some("https://linux.do/user_avatar/linux.do/liansishen/96/1.png")
        );
        assert_eq!(item.tags, vec!["Rust", "GPUI"]);
        assert_eq!(item.excerpt.as_deref(), Some("实测 4K @ 165Hz ..."));
    }

    #[test]
    fn distinguishes_display_author_from_trusted_op_username() {
        let json = r#"{
            "users": [
                {"id": 10, "username": "alice_op", "name": "Alice", "avatar_template": "/a/{size}.png"},
                {"id": 20, "username": "bob_replier", "name": "Bob", "avatar_template": "/b/{size}.png"}
            ],
            "topic_list": {
                "topics": [
                    {
                        "id": 1,
                        "title": "中文描述首楼作者",
                        "slug": "zh-op",
                        "posters": [
                            {"description": "最新发帖人", "user_id": 20},
                            {"description": "原始发帖人", "user_id": 10}
                        ]
                    },
                    {
                        "id": 2,
                        "title": "仅有回帖者标记不得冒充题主",
                        "slug": "only-recent-poster",
                        "last_poster_username": "bob_replier",
                        "posters": [
                            {"description": "Most Recent Poster", "user_id": 20}
                        ]
                    },
                    {
                        "id": 3,
                        "title": "仅回退 last_poster_username 不得冒充题主",
                        "slug": "only-last-poster",
                        "last_poster_username": "bob_replier",
                        "posters": []
                    }
                ]
            }
        }"#;
        let page = parse_topic_list_json(json, "https://linux.do", 0).unwrap();
        assert_eq!(page.topics[0].author_username, "alice_op");
        assert_eq!(page.topics[0].op_username.as_deref(), Some("alice_op"));

        assert_eq!(page.topics[1].author_username, "bob_replier");
        assert_eq!(page.topics[1].op_username, None);

        assert_eq!(page.topics[2].author_username, "bob_replier");
        assert_eq!(page.topics[2].op_username, None);
    }

    #[test]
    fn parses_topic_detail_participants_device_and_post_stream() {
        let json = r#"{
            "id": 3282056,
            "title": "测试话题",
            "slug": "test-topic",
            "category_id": 4,
            "posts_count": 30,
            "last_read_post_number": 14,
            "highest_post_number": 32,
            "views": 1200,
            "like_count": 40,
            "participant_count": 9,
            "created_at": "2026-12-01T10:00:00.000Z",
            "tags": ["Rust"],
            "details": {
                "participants": [
                    {
                        "id": 1,
                        "username": "neo",
                        "name": "Neo",
                        "avatar_template": "/user_avatar/linux.do/neo/{size}/2.png",
                        "post_count": 5
                    },
                    {
                        "id": 2,
                        "username": "trinity",
                        "name": "",
                        "avatar_template": "/user_avatar/linux.do/trinity/{size}/3.png",
                        "post_count": 2
                    }
                ]
            },
            "post_stream": {
                "stream": [101, 102, 103],
                "posts": [
                    {
                        "id": 101,
                        "username": "neo",
                        "name": "Neo",
                        "avatar_template": "/user_avatar/linux.do/neo/{size}/2.png",
                        "cooked": "<p>Hello Discourse</p>",
                        "post_number": 1,
                        "post_type": 1,
                        "created_at": "2026-12-01T10:00:00.000Z",
                        "updated_at": "2026-12-01T10:00:00.000Z",
                        "actions_summary": [{"id": 2, "count": 7}],
                        "moderator": true,
                        "ios_device_name": "iPhone 16 Pro"
                    }
                ]
            }
        }"#;

        let detail = parse_topic_detail_json(json, "https://linux.do").unwrap();
        assert_eq!(detail.stream_post_ids, vec![101, 102, 103]);
        assert_eq!(detail.last_read_post_number, Some(14));
        assert_eq!(detail.highest_post_number, 32);
        assert_eq!(detail.participant_count, 9);
        assert_eq!(detail.participants.len(), 2);
        assert_eq!(detail.participants[0].username, "neo");
        assert_eq!(
            detail.participants[0].avatar_url.as_deref(),
            Some("https://linux.do/user_avatar/linux.do/neo/96/2.png")
        );
        assert_eq!(detail.participants[1].name, None);
        assert_eq!(detail.posts.len(), 1);
        assert_eq!(detail.posts[0].like_count, 7);
        assert!(detail.posts[0].moderator);
        assert_eq!(
            detail.posts[0].ios_device_name.as_deref(),
            Some("iPhone 16 Pro")
        );
        assert_eq!(detail.posts[0].cooked, "<p>Hello Discourse</p>");
    }

    #[test]
    fn parses_search_notifications_reactions_and_create_post_payloads() {
        let search_json = r#"{
            "topics": [{"id": 100, "title": "GPUI 开发笔记", "category_id": 4}],
            "posts": [{
                "id": 999,
                "topic_id": 100,
                "post_number": 3,
                "username": "neo",
                "avatar_template": "/user_avatar/linux.do/neo/{size}/1.png",
                "blurb": "<span class='search-highlight'>桌面端</span> 性能优化",
                "created_at": "2026-12-01T08:00:00Z"
            }],
            "users": [{
                "id": 7,
                "username": "alice",
                "name": "Alice",
                "avatar_template": "/user_avatar/linux.do/alice/{size}/2.png"
            }],
            "grouped_search_result": {"more_full_page_results": true}
        }"#;
        let search = parse_global_search_json(search_json, "https://linux.do").unwrap();
        assert!(search.has_more_posts);
        assert_eq!(search.posts.len(), 1);
        assert_eq!(search.posts[0].topic_title, "GPUI 开发笔记");
        assert_eq!(search.posts[0].blurb, "桌面端 性能优化");
        assert_eq!(search.users[0].name.as_deref(), Some("Alice"));

        let notif_json = r#"{
            "notifications": [{
                "id": 88,
                "notification_type": 2,
                "read": false,
                "created_at": "2026-12-01T09:00:00Z",
                "topic_id": 100,
                "post_number": 5,
                "data": "{\"topic_title\":\"标题测试\",\"display_username\":\"Bob\"}"
            }],
            "total_rows_notifications": 12
        }"#;
        let notifs = parse_notifications_json(notif_json, "https://linux.do").unwrap();
        assert_eq!(notifs.total_rows, 12);
        assert_eq!(notifs.notifications[0].topic_title.as_deref(), Some("标题测试"));
        assert_eq!(notifs.notifications[0].acting_username.as_deref(), Some("Bob"));

        let react_json = r#"{
            "reactions": [{"id": "heart", "count": 4}, {"id": "tada", "count": 0}],
            "current_user_reaction": {"id": "heart", "count": 1}
        }"#;
        let react = parse_reaction_toggle_json(react_json).unwrap();
        assert_eq!(react.reactions.len(), 1);
        assert_eq!(react.current_user_reaction.as_deref(), Some("heart"));

        let create_json = r#"{
            "action": "create_post",
            "post": {
                "id": 202,
                "topic_id": 100,
                "post_number": 4,
                "username": "neo",
                "cooked": "<p>reply</p>",
                "can_edit": true
            },
            "target": {"draft_sequence": 5}
        }"#;
        let created = parse_create_post_response(create_json, "https://linux.do").unwrap();
        assert!(!created.enqueued);
        assert_eq!(created.topic_id, Some(100));
        assert_eq!(created.draft_sequence, Some(5));
        assert!(created.post.unwrap().can_edit);
    }

    #[test]
    fn parses_user_profile_summary_and_bookmarks_payloads() {
        let user_json = r#"{
            "user": {
                "id": 9,
                "username": "neo",
                "name": "Neo Anderson",
                "avatar_template": "/user_avatar/linux.do/neo/{size}/5.png",
                "bio_excerpt": "<p>Rust &amp; GPUI</p>",
                "title": "L3",
                "trust_level": 3,
                "badge_count": 15,
                "created_at": "2024-01-01T00:00:00Z"
            }
        }"#;
        let prof = parse_user_profile_json(user_json, "https://linux.do").unwrap();
        assert_eq!(prof.username, "neo");
        assert_eq!(prof.trust_level, 3);
        assert_eq!(prof.bio_excerpt.as_deref(), Some("Rust & GPUI"));

        let summary_json = r#"{
            "user_summary": {
                "topics_entered": 120,
                "posts_read_count": 3400,
                "days_visited": 88,
                "likes_given": 42,
                "likes_received": 95,
                "topic_count": 12,
                "post_count": 64,
                "time_read": 7200,
                "bookmark_count": 8
            }
        }"#;
        let sum = parse_user_summary_json(summary_json).unwrap();
        assert_eq!(sum.posts_read_count, 3400);
        assert_eq!(sum.likes_received, 95);

        let bm_json = r#"{
            "user_bookmark_list": {
                "bookmarks": [{
                    "id": 501,
                    "bookmarkable_id": 888,
                    "bookmarkable_type": "Post",
                    "topic_id": 777,
                    "linked_post_number": 9,
                    "title": "深度好文",
                    "name": "待复盘",
                    "created_at": "2026-12-01T01:00:00Z"
                }]
            }
        }"#;
        let bms = parse_user_bookmarks_json(bm_json).unwrap();
        assert_eq!(bms.len(), 1);
        assert_eq!(bms[0].topic_id, Some(777));
        assert_eq!(bms[0].post_number, Some(9));
        assert_eq!(bms[0].name.as_deref(), Some("待复盘"));
    }

    #[test]
    fn parses_chat_channels_and_messages_payloads() {
        let channels_json = r##"{
            "public_channels": [{
                "id": 10,
                "title": "摸鱼闲聊",
                "chatable_type": "Category",
                "chatable": {"color": "#0088CC"},
                "current_user_membership": {"last_read_message_id": 500},
                "last_message": {"id": 502, "message": "晚上吃什么", "created_at": "2026-12-01T12:00:00Z"},
                "meta": {"message_bus_last_ids": {"channel_message_bus_last_id": 88}}
            }],
            "direct_message_channels": [{
                "id": 21,
                "chatable_type": "DirectMessage",
                "chatable": {
                    "group": false,
                    "users": [{"username": "alice", "avatar_template": "/user_avatar/linux.do/alice/{size}/1.png"}]
                },
                "last_message": {"id": 900, "cooked": "<p>私聊测试</p>"}
            }],
            "tracking": {
                "channel_tracking": {
                    "10": {"unread_count": 3, "mention_count": 1},
                    "21": {"unread_count": 2, "mention_count": 0}
                }
            }
        }"##;
        let channels = parse_my_chat_channels_json(channels_json, "https://linux.do").unwrap();
        assert_eq!(channels.total_unread(), 5);
        assert_eq!(channels.public_channels[0].title, "摸鱼闲聊");
        assert_eq!(channels.public_channels[0].category_color.as_deref(), Some("0088CC"));
        assert_eq!(channels.public_channels[0].unread_count, 3);
        assert_eq!(channels.public_channels[0].message_bus_last_id, Some(88));
        assert_eq!(channels.direct_message_channels[0].title, "alice");
        assert_eq!(channels.direct_message_channels[0].unread_count, 2);

        let msgs_json = r#"{
            "messages": [{
                "id": 502,
                "chat_channel_id": 10,
                "message": "晚上吃什么",
                "cooked": "<p>晚上吃什么</p>",
                "created_at": "2026-12-01T12:00:00Z",
                "user": {"id": 2, "username": "bob", "avatar_template": "/user_avatar/linux.do/bob/{size}/2.png"},
                "in_reply_to": {"id": 501, "excerpt": "午饭", "user": {"username": "alice"}},
                "reactions": [{"emoji": "heart", "count": 2, "reacted": true}, {"emoji": "+1", "count": 0, "reacted": false}]
            }],
            "meta": {"can_load_more_past": true}
        }"#;
        let page = parse_chat_messages_json(msgs_json, 10, "https://linux.do").unwrap();
        assert!(page.can_load_more_past);
        assert_eq!(page.messages.len(), 1);
        assert_eq!(page.messages[0].in_reply_to_user.as_deref(), Some("alice"));
        assert_eq!(page.messages[0].reactions.len(), 1);
        assert!(page.messages[0].reactions[0].reacted);
    }

    #[test]
    fn parses_negative_system_user_ids_across_endpoints() {
        let latest_json = r#"{
            "users": [
                {"id": -1, "username": "system", "name": "system", "avatar_template": "/user_avatar/linux.do/system/{size}/1.png"}
            ],
            "topic_list": {
                "topics": [
                    {
                        "id": 1001,
                        "title": "关于论坛维护通知",
                        "slug": "maintenance-notice",
                        "category_id": 1,
                        "posts_count": 3,
                        "posters": [
                            {"description": "Original Poster, Most Recent Poster", "user_id": -1}
                        ]
                    }
                ]
            }
        }"#;
        let list = parse_topic_list_json(latest_json, "https://linux.do", 0).unwrap();
        assert_eq!(list.topics.len(), 1);
        assert_eq!(list.topics[0].author_username, "system");
        assert!(list.topics[0].author_avatar_url.is_some());

        let detail_json = r#"{
            "id": 1001,
            "title": "关于论坛维护通知",
            "slug": "maintenance-notice",
            "details": {
                "participants": [
                    {"id": -1, "username": "system", "post_count": 2},
                    {"id": -2, "username": "discobot", "post_count": 1}
                ]
            },
            "post_stream": {"stream": [10], "posts": []}
        }"#;
        let detail = parse_topic_detail_json(detail_json, "https://linux.do").unwrap();
        assert_eq!(detail.participants.len(), 2);
        assert_eq!(detail.participants[0].id, -1);
        assert_eq!(detail.participants[1].id, -2);

        let search_json = r#"{
            "users": [
                {"id": -1, "username": "system", "name": "系统账号", "avatar_template": "/user_avatar/linux.do/system/{size}/1.png"}
            ]
        }"#;
        let search = parse_global_search_json(search_json, "https://linux.do").unwrap();
        assert_eq!(search.users.len(), 1);
        assert_eq!(search.users[0].id, -1);

        let profile_json = r#"{
            "user": {
                "id": -1,
                "username": "system",
                "name": "系统账号",
                "avatar_template": "/user_avatar/linux.do/system/{size}/1.png"
            }
        }"#;
        let profile = parse_user_profile_json(profile_json, "https://linux.do").unwrap();
        assert_eq!(profile.id, -1);
        assert_eq!(profile.username, "system");
    }

    #[test]
    fn parses_reply_to_user_and_post_replies_array() {
        let replies_json = r#"[
            {
                "id": 9001,
                "post_number": 5,
                "post_type": 1,
                "username": "alice",
                "name": "Alice",
                "avatar_template": "/user_avatar/linux.do/alice/{size}/10.png",
                "cooked": "<p>同意楼上观点</p>",
                "created_at": "2026-01-01T00:00:00Z",
                "updated_at": "2026-01-01T00:00:00Z",
                "reply_count": 0,
                "reply_to_post_number": 2,
                "reply_to_user": {
                    "username": "bob",
                    "name": "Bob",
                    "avatar_template": "/user_avatar/linux.do/bob/{size}/20.png"
                }
            }
        ]"#;
        let parsed = parse_post_replies_json(replies_json, "https://linux.do").unwrap();
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].reply_to_post_number, Some(2));
        let target = parsed[0].reply_to_user.as_ref().expect("解析 reply_to_user");
        assert_eq!(target.username, "bob");
        assert_eq!(target.name.as_deref(), Some("Bob"));
        assert_eq!(
            target.avatar_url.as_deref(),
            Some("https://linux.do/user_avatar/linux.do/bob/96/20.png")
        );
    }

    #[test]
    fn parses_preloaded_html_for_site_limits_and_message_bus_config() {
        let legacy_html = r#"
            <html><head>
              <meta name="shared_session_key" content="sess-xyz-123" />
            </head><body>
              <div id="data-preloaded" data-preloaded="{&quot;siteSettings&quot;:&quot;{\&quot;min_post_length\&quot;:20,\&quot;min_first_post_length\&quot;:25,\&quot;min_personal_message_post_length\&quot;:10,\&quot;min_topic_title_length\&quot;:15,\&quot;max_topic_title_length\&quot;:255,\&quot;min_personal_message_title_length\&quot;:2,\&quot;max_post_length\&quot;:32000,\&quot;max_attachment_size_kb\&quot;:8192,\&quot;max_image_size_kb\&quot;:4096,\&quot;authorized_extensions\&quot;:\&quot;png|jpg|pdf\&quot;,\&quot;enable_direct_s3_uploads\&quot;:true,\&quot;long_polling_base_url\&quot;:\&quot;https://mb.linux.do/\&quot;}&quot;,&quot;currentUser&quot;:&quot;{\&quot;id\&quot;:1,\&quot;premium_min_post_length\&quot;:4}&quot;}"></div>
            </body></html>
        "#;
        let cfg = parse_preloaded_site_config_html(legacy_html).expect("解析旧版 preloaded HTML");
        assert_eq!(cfg.limits.min_post_length, 20);
        assert_eq!(cfg.limits.min_first_post_length, 25);
        assert_eq!(cfg.limits.min_personal_message_post_length, 10);
        assert_eq!(cfg.limits.max_attachment_size_kb, 8192);
        assert!(cfg.limits.enable_direct_s3_uploads);
        assert_eq!(
            cfg.limits.authorized_extensions,
            vec!["png".to_string(), "jpg".to_string(), "pdf".to_string()]
        );
        assert_eq!(
            cfg.long_polling_base_url.as_deref(),
            Some("https://mb.linux.do")
        );
        assert_eq!(cfg.shared_session_key.as_deref(), Some("sess-xyz-123"));
        assert_eq!(cfg.user_premium_min_post_length, Some(4));

        let script_html = r#"
            <html><head>
              <script type="application/json" id="data-preloaded">
                {"siteSettings":{"min_post_length":12,"max_post_length":10000},"currentUser":{"premium_min_post_length":5}}
              </script>
            </head></html>
        "#;
        let cfg2 = parse_preloaded_site_config_html(script_html).expect("解析新版 script preloaded");
        assert_eq!(cfg2.limits.min_post_length, 12);
        assert_eq!(cfg2.limits.max_post_length, 10000);
        assert_eq!(cfg2.user_premium_min_post_length, Some(5));
    }

    #[test]
    fn resolves_composer_min_length_across_all_three_tiers() {
        let limits = SitePostLimits {
            min_post_length: 20,
            min_first_post_length: 30,
            min_personal_message_post_length: 10,
            max_post_length: 32000,
            ..Default::default()
        };
        let warden_cat = SiteCategory {
            id: 4,
            name: "开发".into(),
            slug: "dev".into(),
            color: "0088CC".into(),
            text_color: "FFFFFF".into(),
            topic_count: 10,
            parent_category_id: None,
            position: 0,
            description_text: None,
            has_children: false,
            read_restricted: false,
            uploaded_logo_url: None,
            icon: None,
            topic_template: None,
            minimum_required_tags: 0,
            required_tag_groups: Vec::new(),
            allowed_tags: Vec::new(),
            allowed_tag_items: Vec::new(),
            allowed_tag_groups: Vec::new(),
            allow_global_tags: true,
            tag_restrictions_known: true,
            permission: None,
            min_post_length: Some(50),
            min_first_post_length: Some(80),
            create_as_post_voting_default: false,
            only_post_voting_in_this_category: false,
            custom_fields: serde_json::json!({
                "warden_min_post_length": "50",
                "warden_min_first_post_length": "80"
            }),
        };

        // 首帖：分类 warden 覆盖站点默认，但不受用户回复优惠（4 字）影响
        assert_eq!(
            resolve_composer_min_length(
                ComposerLengthKind::NewTopic,
                &limits,
                Some(&warden_cat),
                Some(4)
            ),
            (80, 32000)
        );
        // 回复无专属优惠：采纳分类 warden（50）
        assert_eq!(
            resolve_composer_min_length(
                ComposerLengthKind::Reply,
                &limits,
                Some(&warden_cat),
                None
            ),
            (50, 32000)
        );
        // 回复有专属优惠：user_override（4）优先级高于分类 warden（50）
        assert_eq!(
            resolve_composer_min_length(
                ComposerLengthKind::Reply,
                &limits,
                Some(&warden_cat),
                Some(4)
            ),
            (4, 32000)
        );
        // 私信与机器人私信
        assert_eq!(
            resolve_composer_min_length(
                ComposerLengthKind::PrivateMessage {
                    non_human_user: false
                },
                &limits,
                Some(&warden_cat),
                Some(4)
            ),
            (10, 32000)
        );
        assert_eq!(
            resolve_composer_min_length(
                ComposerLengthKind::PrivateMessage {
                    non_human_user: true
                },
                &limits,
                Some(&warden_cat),
                Some(4)
            ),
            (1, 32000)
        );
    }

    #[test]
    fn parses_boosts_and_formats_upload_markdown() {
        let post_json = r#"{
            "id": 42,
            "post_number": 3,
            "username": "alice",
            "cooked": "<p>正文</p>",
            "can_boost": true,
            "boosts": [
                {
                    "id": 701,
                    "cooked": "<p>赞一个</p>",
                    "can_delete": true,
                    "user": {
                        "id": 88,
                        "username": "bob",
                        "name": "Bob",
                        "avatar_template": "/user_avatar/linux.do/bob/{size}/12.png"
                    }
                }
            ]
        }"#;
        let post = parse_single_post_json(post_json, "https://linux.do").unwrap();
        assert!(post.can_boost);
        assert_eq!(post.boosts.len(), 1);
        assert_eq!(post.boosts[0].id, 701);
        assert_eq!(post.boosts[0].username, "bob");
        assert!(post.boosts[0].can_delete);
        assert_eq!(
            post.boosts[0].avatar_url.as_deref(),
            Some("https://linux.do/user_avatar/linux.do/bob/96/12.png")
        );

        let img = parse_upload_result_json(
            r#"{
                "id": 11,
                "url": "/uploads/default/original/1X/abc.png",
                "short_url": "upload://abc123.png",
                "original_filename": "demo.png",
                "width": 640,
                "height": 480
            }"#,
            "fallback.png",
            "https://linux.do",
        )
        .unwrap();
        assert_eq!(img.to_markdown(), "![demo.png|640x480](upload://abc123.png)");

        let file = UploadResult {
            id: Some(12),
            url: "https://linux.do/uploads/short-url/xyz.zip".into(),
            short_url: Some("upload://xyz.zip".into()),
            original_filename: "logs.zip".into(),
            width: None,
            height: None,
            thumbnail_width: None,
            thumbnail_height: None,
            filesize: Some(2048),
            human_filesize: Some("2 KB".into()),
        };
        assert_eq!(
            file.to_markdown(),
            "[logs.zip|attachment](upload://xyz.zip) (2 KB)"
        );
    }

    #[test]
    fn parses_topic_detail_when_boolean_and_collection_fields_are_null() {
        let raw = r#"{
            "id": 3287570,
            "title": "测试含 null 布尔字段的话题",
            "slug": "test-null-bools",
            "posts_count": 1,
            "closed": null,
            "archived": null,
            "bookmarked": null,
            "has_accepted_answer": null,
            "tags": null,
            "bookmarks": null,
            "post_stream": {
                "stream": [25557795],
                "posts": [
                    {
                        "id": 25557795,
                        "username": "binaryMan",
                        "avatar_template": "/user_avatar/linux.do/binaryman/{size}/1.png",
                        "cooked": "<p>hello</p>",
                        "post_number": 1,
                        "post_type": null,
                        "read": null,
                        "can_edit": null,
                        "bookmarked": null,
                        "moderator": null,
                        "admin": null,
                        "accepted_answer": null,
                        "can_boost": null,
                        "boosts": null,
                        "actions_summary": null,
                        "reactions": null
                    },
                    {
                        "id": 25557796,
                        "username": "helper",
                        "avatar_template": null,
                        "cooked": "<p>reply</p>",
                        "post_number": 2,
                        "boosts": [
                            {
                                "id": 9001,
                                "cooked": null,
                                "can_delete": null,
                                "user": null
                            }
                        ]
                    }
                ]
            }
        }"#;

        let detail = parse_topic_detail_json(raw, "https://linux.do").unwrap();
        assert_eq!(detail.id, 3287570);
        assert!(!detail.closed);
        assert!(!detail.bookmarked);
        assert_eq!(detail.posts.len(), 2);
        let first = &detail.posts[0];
        assert_eq!(first.post_type, 1);
        assert!(!first.read);
        assert!(!first.can_edit);
        assert!(!first.can_boost);
        assert!(first.boosts.is_empty());
        let second = &detail.posts[1];
        assert_eq!(second.boosts.len(), 1);
        assert!(!second.boosts[0].can_delete);
    }

    #[test]
    fn parses_polls_votes_mention_hashtags_and_following_feed() {
        let topic_raw = r#"{
            "id": 777,
            "title": "包含投票的话题",
            "slug": "poll-topic",
            "posts_count": 1,
            "post_stream": {
                "stream": [101],
                "posts": [
                    {
                        "id": 101,
                        "username": "op",
                        "cooked": "<p>vote</p>",
                        "post_number": 1,
                        "polls": [
                            {
                                "id": 12,
                                "name": "poll",
                                "type": "multiple",
                                "status": "open",
                                "results": "on_vote",
                                "voters": 5,
                                "min": 1,
                                "max": 2,
                                "options": [
                                    {"id": "opt1", "html": "Rust", "votes": 3},
                                    {"id": "opt2", "html": "GPUI", "votes": 2}
                                ]
                            }
                        ],
                        "polls_votes": {
                            "poll": ["opt1", null],
                            "empty": null
                        }
                    }
                ]
            }
        }"#;
        let detail = parse_topic_detail_json(topic_raw, "https://linux.do").unwrap();
        let p = &detail.posts[0];
        assert_eq!(p.polls.len(), 1);
        assert_eq!(p.polls[0].poll_type, "multiple");
        assert_eq!(p.polls[0].options[0].votes, 3);
        assert_eq!(
            p.polls_votes.get("poll").cloned(),
            Some(vec!["opt1".to_string()])
        );
        assert!(!p.polls_votes.contains_key("empty"));

        let vote_resp = r#"{
            "poll": {
                "id": 12,
                "name": "poll",
                "type": "regular",
                "status": "open",
                "results": "always",
                "voters": 6,
                "options": [{"id": "opt2", "html": "GPUI", "votes": 3}]
            },
            "vote": ["opt2"]
        }"#;
        let (updated_poll, voted) = parse_poll_vote_response_json(vote_resp, &[]).unwrap();
        assert_eq!(updated_poll.voters, 6);
        assert_eq!(voted, vec!["opt2"]);

        let (users, groups) = parse_mention_search_json(
            r##"{
                "users": [{"username": "neo", "name": "Neo", "avatar_template": "/a/{size}.png"}],
                "groups": [{"name": "moderators", "full_name": "版主组"}]
            }"##,
            "https://linux.do",
        )
        .unwrap();
        assert_eq!(users.len(), 1);
        assert_eq!(users[0].avatar_url.as_deref(), Some("https://linux.do/a/96.png"));
        assert_eq!(groups[0].name, "moderators");

        let hashtags = parse_hashtags_search_json(
            r##"{
                "results": [
                    {"slug": "dev", "text": "开发调优", "ref": "dev", "type": "category", "colors": ["#0088CC"]},
                    {"slug": "rust", "text": "rust", "ref": "rust", "type": "tag", "colors": []}
                ]
            }"##,
        )
        .unwrap();
        assert_eq!(hashtags.len(), 2);
        assert_eq!(hashtags[0].color.as_deref(), Some("#0088CC"));
        assert_eq!(hashtags[1].kind, "tag");

        let tag_search = parse_tag_search_json(
            r#"{
                "results": [
                    {"id": "rust", "name": "rust", "text": "", "count": 42},
                    {"id": "RUST", "name": "RUST", "text": "RUST", "count": 99},
                    {"id": "gpui", "count": 8},
                    {"id": "  ", "name": " "}
                ],
                "required_tag_group": {"name": "交流分类", "min_count": 2}
            }"#,
        )
        .unwrap();
        assert_eq!(tag_search.results.len(), 2);
        assert_eq!(tag_search.results[0].name, "rust");
        assert_eq!(tag_search.results[0].text, "rust");
        assert_eq!(tag_search.results[0].count, 42);
        assert_eq!(tag_search.results[1].name, "gpui");
        assert_eq!(tag_search.results[1].count, 8);
        assert_eq!(
            tag_search.required_tag_group,
            Some(RequiredTagGroup {
                name: "交流分类".into(),
                min_count: 2
            })
        );

        let tag_search_empty = parse_tag_search_json(r#"{"results": []}"#).unwrap();
        assert!(tag_search_empty.results.is_empty());
        assert_eq!(tag_search_empty.required_tag_group, None);

        let follow = parse_following_feed_json(
            r#"{
                "posts": [
                    {
                        "id": 901,
                        "topic_id": 555,
                        "post_number": 8,
                        "created_at": "2026-12-01T12:00:00Z",
                        "excerpt": "一段<b>摘要</b>",
                        "topic": {"title": "关注动态帖子", "slug": "follow-t", "category_id": 4, "posts_count": 10},
                        "user": {"username": "alice", "name": "Alice", "avatar_template": "/u/{size}.png"}
                    }
                ],
                "extras": {"has_more": true}
            }"#,
            "https://linux.do",
        )
        .unwrap();
        assert!(follow.has_more);
        assert_eq!(follow.next_before.as_deref(), Some("2026-12-01T12:00:00Z"));
        assert_eq!(follow.topics[0].author_username, "alice");
        assert_eq!(follow.topics[0].op_username, None);
        assert_eq!(follow.topics[0].jump_post_number, Some(8));
        assert_eq!(follow.topics[0].excerpt.as_deref(), Some("一段摘要"));
    }

    #[test]
    fn parses_tier2_community_chat_revision_and_connect_trust_models() {
        let card = parse_user_card_json(
            r#"{
                "user": {
                    "id": 77,
                    "username": "neo",
                    "name": "Neo",
                    "avatar_template": "/a/{size}.png",
                    "card_background_upload_url": "/uploads/bg.jpg",
                    "bio_excerpt": "<p>Rust <b>GPUI</b> 爱好者</p>",
                    "trust_level": 3,
                    "badge_count": 12,
                    "time_read": 36000,
                    "topic_post_count": 9,
                    "can_follow": true,
                    "is_followed": true,
                    "can_send_private_messages": true,
                    "location": "Shanghai"
                }
            }"#,
            "https://linux.do",
        )
        .unwrap();
        assert_eq!(card.username, "neo");
        assert_eq!(card.card_background_url.as_deref(), Some("https://linux.do/uploads/bg.jpg"));
        assert_eq!(card.bio_excerpt.as_deref(), Some("Rust GPUI 爱好者"));
        assert_eq!(card.topic_post_count, Some(9));
        assert!(card.is_followed);
        assert_eq!(card.gamification_score, None);

        let card_with_score = parse_user_card_json(
            r#"{
                "user": {
                    "id": 78,
                    "username": "neo2",
                    "gamification_score": 2560
                }
            }"#,
            "https://linux.do",
        )
        .unwrap();
        assert_eq!(card_with_score.gamification_score, Some(2560));

        let badges = parse_user_badges_json(
            r#"{
                "user_badges": [
                    {"id": 1001, "badge_id": 5, "count": 2, "granted_at": "2026-01-02T00:00:00Z", "is_favorite": true, "can_favorite": true, "topic_id": 88}
                ],
                "badges": [
                    {"id": 5, "name": "资深开发者", "description": "<p>技术分享达人</p>", "badge_type_id": 1, "grant_count": 42, "icon": "certificate"}
                ],
                "topics": [
                    {"id": 88, "title": "GPUI 桌面实战"}
                ]
            }"#,
            "https://linux.do",
        )
        .unwrap();
        assert_eq!(badges.len(), 1);
        assert_eq!(badges[0].name, "资深开发者");
        assert_eq!(badges[0].badge_type_id, 1);
        assert!(badges[0].is_favorite);
        assert_eq!(badges[0].topic_title.as_deref(), Some("GPUI 桌面实战"));

        let rev = parse_post_revision_json(
            r#"{
                "post_id": 321,
                "first_revision": 2,
                "previous_revision": 2,
                "current_revision": 3,
                "next_revision": null,
                "last_revision": 3,
                "current_version": 3,
                "version_count": 3,
                "username": "alice",
                "edit_reason": "补充细节",
                "body_changes": {
                    "inline": "<p>原文 <del>旧词</del><ins>新词</ins></p>",
                    "side_by_side": "<table><tr><td>旧</td><td>新</td></tr></table>"
                },
                "title_changes": {"previous": "旧标题", "current": "新标题"},
                "tags_changes": {"previous": ["a"], "current": ["a", "b"]}
            }"#,
            321,
            "https://linux.do",
        )
        .unwrap();
        assert_eq!(rev.current_version, 3);
        assert_eq!(rev.title_after.as_deref(), Some("新标题"));
        assert_eq!(rev.tags_after, vec!["a", "b"]);
        assert!(rev.inline_diff_html.is_some());

        let connect_html = r#"
            <div class="card">
                <div class="card-subtitle">过去 100 天统计周期</div>
                <div class="tl3-ring">
                    <div class="tl3-ring-circle" style="--val: 68; --max: 50;"></div>
                    <div class="tl3-ring-label">访问天数</div>
                </div>
                <div class="tl3-bar-item">
                    <span class="tl3-bar-label">浏览帖子</span>
                    <span class="tl3-bar-fill" style="--val: 12000; --max: 20000;"></span>
                    <span class="tl3-bar-nums">12,000 / 20,000</span>
                </div>
                <div class="card-footer">尚有部分指标待达标</div>
            </div>
        "#;
        let progress = parse_connect_trust_level_html(connect_html, 2).unwrap();
        assert!(!progress.is_fallback);
        assert_eq!(progress.period_days, Some(100));
        assert_eq!(progress.metrics.len(), 2);
        assert_eq!(progress.metrics[0].current, 68);
        assert!(progress.metrics[0].met);
        assert_eq!(progress.metrics[1].current, 12000);
        assert!(!progress.metrics[1].met);

        let full_connect_html = r#"
            <div class="card">
                <div class="card-header">
                    <div>
                        <h2 class="card-title">信任级别 3 的要求</h2>
                        <p class="card-subtitle">@liansishen &middot; 过去 100 天内的数据</p>
                    </div>
                    <span class="badge badge-success">已达到</span>
                </div>
                <div class="tl3-rings">
                    <div class="tl3-ring">
                        <div class="tl3-ring-circle met" style="--val: 100; --max: 50;"></div>
                        <span class="tl3-ring-label">访问天数</span>
                    </div>
                    <div class="tl3-ring">
                        <div class="tl3-ring-circle met" style="--val: 20770; --max: 500;"></div>
                        <span class="tl3-ring-label">浏览话题</span>
                    </div>
                    <div class="tl3-ring">
                        <div class="tl3-ring-circle met" style="--val: 220100; --max: 20000;"></div>
                        <span class="tl3-ring-label">浏览帖子</span>
                    </div>
                </div>
                <div class="tl3-bars">
                    <div class="tl3-bar-item">
                        <span class="tl3-bar-label">回复话题</span>
                        <span class="tl3-bar-nums">1,570/10</span>
                        <div class="tl3-bar-fill met" style="--val: 1570; --max: 10;"></div>
                    </div>
                </div>
                <div class="tl3-quotas">
                    <div class="tl3-quota-card">
                        <span class="tl3-quota-label">被举报帖子</span>
                        <span class="tl3-quota-nums">1 / 5</span>
                        <div class="tl3-slots">
                            <span class="tl3-slot used"></span>
                            <span class="tl3-slot"></span>
                            <span class="tl3-slot"></span>
                            <span class="tl3-slot"></span>
                            <span class="tl3-slot"></span>
                        </div>
                    </div>
                    <div class="tl3-quota-card unmet">
                        <span class="tl3-quota-label">举报用户</span>
                        <span class="tl3-quota-nums">5 / 5</span>
                    </div>
                </div>
                <div class="tl3-vetos">
                    <div class="tl3-veto-item">
                        <div class="tl3-veto-front">
                            <span class="tl3-veto-label">被禁言</span>
                            <span class="tl3-veto-desc">过去 6 个月</span>
                            <span class="tl3-veto-value">0</span>
                        </div>
                    </div>
                    <div class="tl3-veto-item unmet">
                        <div class="tl3-veto-back">
                            <span class="tl3-veto-label">被封禁</span>
                            <span class="tl3-veto-desc">过去 6 个月</span>
                            <span class="tl3-veto-value">1</span>
                        </div>
                    </div>
                </div>
                <p class="text-hint">以上&quot;话题&quot;指主帖，&quot;帖子&quot;即传统意义的回复。</p>
                <div class="status-met">已达到信任级别 3 要求，请保持。</div>
            </div>
        "#;
        let full_tp = parse_connect_trust_level_html(full_connect_html, 3).unwrap();
        assert_eq!(full_tp.title.as_deref(), Some("信任级别 3 的要求"));
        assert_eq!(
            full_tp.subtitle.as_deref(),
            Some("@liansishen · 过去 100 天内的数据")
        );
        assert_eq!(full_tp.badge_text.as_deref(), Some("已达到"));
        assert!(full_tp.all_met);
        assert_eq!(full_tp.rings.len(), 3);
        assert_eq!(full_tp.bars.len(), 1);
        assert_eq!(full_tp.quotas.len(), 2);
        assert_eq!(full_tp.quotas[0].used_slots, 1);
        assert_eq!(full_tp.quotas[0].total_slots, 5);
        assert!(full_tp.quotas[0].met);
        assert!(!full_tp.quotas[1].met);
        assert_eq!(full_tp.vetos.len(), 2);
        assert!(full_tp.vetos[0].met);
        assert!(!full_tp.vetos[1].met);
        assert_eq!(full_tp.vetos[1].value, "1");
        assert_eq!(
            full_tp.status_text.as_deref(),
            Some("已达到信任级别 3 要求，请保持。")
        );

        let fallback = build_fallback_trust_level_progress(1, None, Some("未登录 Connect"));
        assert!(fallback.is_fallback);
        assert_eq!(fallback.target_level, 2);
        assert!(!fallback.metrics.is_empty());

        let search = parse_chat_search_json(
            r#"{
                "messages": [{
                    "id": 900,
                    "chat_channel_id": 12,
                    "message": "你好",
                    "thread_id": 45,
                    "thread": {"id": 45, "meta": {"message_count": 3}},
                    "uploads": [{"id": 7, "url": "/uploads/pic.png", "original_filename": "pic.png", "width": 100, "height": 80}],
                    "user": {"username": "bob"}
                }],
                "meta": {"has_more": true}
            }"#,
            "https://linux.do",
        )
        .unwrap();
        assert!(search.has_more);
        assert_eq!(search.messages[0].thread_id, Some(45));
        assert_eq!(search.messages[0].thread_reply_count, 3);
        assert_eq!(search.messages[0].uploads[0].url, "https://linux.do/uploads/pic.png");

        let user_profile = parse_user_profile_json(
            r#"{"user":{"id":42,"username":"alice","name":"Alice","avatar_template":"/a/{size}.png","trust_level":3,"badge_count":5,"gamification_score":1280}}"#,
            "https://linux.do",
        )
        .unwrap();
        assert_eq!(user_profile.gamification_score, Some(1280));

        let null_summary = parse_user_summary_json(
            r#"{"user_summary":{"topics_entered":null,"posts_read_count":15,"days_visited":null,"likes_given":null,"likes_received":7,"topic_count":null,"post_count":null,"time_read":null,"bookmark_count":null}}"#,
        )
        .unwrap();
        assert_eq!(null_summary.topics_entered, 0);
        assert_eq!(null_summary.posts_read_count, 15);
        assert_eq!(null_summary.likes_received, 7);
    }

    #[test]
    fn normalizes_avatar_sizes_to_discourse_standard_steps() {
        assert_eq!(select_standard_avatar_size(1), 24);
        assert_eq!(select_standard_avatar_size(24), 24);
        assert_eq!(select_standard_avatar_size(40), 48);
        assert_eq!(select_standard_avatar_size(64), 72);
        assert_eq!(select_standard_avatar_size(96), 96);
        assert_eq!(select_standard_avatar_size(120), 144);
        assert_eq!(select_standard_avatar_size(144), 144);
        assert_eq!(select_standard_avatar_size(256), 288);
        assert_eq!(select_standard_avatar_size(512), 288);

        assert_eq!(
            resolve_avatar_url("/user_avatar/linux.do/neo/{size}/2.png", "https://linux.do", 64).as_deref(),
            Some("https://linux.do/user_avatar/linux.do/neo/72/2.png")
        );
        assert_eq!(
            resolve_avatar_url("/u/{size}.png", "https://linux.do", 120).as_deref(),
            Some("https://linux.do/u/144.png")
        );
        assert_eq!(
            resolve_avatar_url("/u/{size}.png", "https://linux.do", 96).as_deref(),
            Some("https://linux.do/u/96.png")
        );

        let preloaded_html = r#"<html><head><meta name="csrf-token" content="csrf-abc"><meta name="shared_session_key" content="mb-key"><meta id="data-discourse-setup" data-cdn="https://cdn.ldstatic.com/" data-s3-cdn="https://cdn3.ldstatic.com/" data-s3-base-url="//linuxdo-uploads.s3.linux.do"></head><body><script id="data-preloaded" type="application/json">{"siteSettings":"{\"min_post_length\":5,\"max_tags_per_topic\":7,\"long_polling_base_url\":\"https://ping.ldstatic.com/\"}","currentUser":"{\"id\":1,\"username\":\"alice\",\"avatar_template\":\"/user_avatar/linux.do/alice/{size}/1.png\",\"trust_level\":3,\"gamification_score\":987,\"premium_min_post_length\":3}","site":"{\"categories\":[{\"id\":4,\"name\":\"开发调优\",\"slug\":\"develop\",\"color\":\"0088CC\",\"topic_count\":10,\"position\":1}],\"top_tags\":[\"rust\"],\"can_tag_topics\":true}","topic_list":"{\"topics\":[{\"id\":101,\"title\":\"测试预载话题\",\"slug\":\"test-topic\",\"category_id\":4,\"posts_count\":2,\"posters\":[{\"user_id\":1}]}],\"more_topics_url\":\"/latest?page=1\"}","users":[{"id":1,"username":"alice","name":"Alice","avatar_template":"/user_avatar/linux.do/alice/{size}/1.png"}]}</script></body></html>"#;
        let cfg = parse_preloaded_site_config_html(preloaded_html).unwrap();
        assert_eq!(cfg.limits.max_tags_per_topic, 7);
        assert_eq!(cfg.current_user_gamification_score, Some(987));
        assert_eq!(cfg.user_premium_min_post_length, Some(3));
        assert_eq!(cfg.cdn_url.as_deref(), Some("https://cdn.ldstatic.com"));
        assert_eq!(cfg.s3_cdn_url.as_deref(), Some("https://cdn3.ldstatic.com"));
        assert_eq!(
            cfg.s3_base_url.as_deref(),
            Some("//linuxdo-uploads.s3.linux.do")
        );
        assert_eq!(cfg.csrf_token.as_deref(), Some("csrf-abc"));

        let snap = parse_preloaded_home_html(preloaded_html, "https://linux.do").unwrap();
        assert_eq!(
            snap.current_user.as_ref().map(|u| u.username.as_str()),
            Some("alice")
        );
        assert_eq!(
            snap.site_info.as_ref().map(|s| s.categories.len()),
            Some(1)
        );
        let list = snap.topic_list.expect("应解析出首页 topic_list");
        assert_eq!(list.topics.len(), 1);
        assert_eq!(list.topics[0].author_username, "alice");
        assert_eq!(
            list.topics[0].author_avatar_url.as_deref(),
            Some("https://linux.do/user_avatar/linux.do/alice/96/1.png")
        );
        assert!(list.has_more);
    }

    #[test]
    fn parses_message_bus_events_with_missing_id_and_chunk_separators() {
        assert!(parse_message_bus_events("   \r\n ").unwrap().is_empty());

        // 服务端 `/__status` 事件缺少 message_id 字段（或为 null）时默认按 0 反序列化
        let status_only = parse_message_bus_events(
            r#"[{"channel":"/__status","data":{"/notification/42":128,"/topic/7":5}}]"#,
        )
        .unwrap();
        assert_eq!(status_only.len(), 1);
        assert_eq!(status_only[0].channel, "/__status");
        assert_eq!(status_only[0].message_id, 0);
        assert_eq!(status_only[0].data["/notification/42"], 128);

        let null_id = parse_message_bus_events(
            r#"[{"channel":"/__status","message_id":null,"data":{"/notification/42":128}}]"#,
        )
        .unwrap();
        assert_eq!(null_id.len(), 1);
        assert_eq!(null_id[0].message_id, 0);

        // 兼容 `\n|\n` 与 `|` 多段分隔格式，且不破坏 JSON 字符串内部含 `|` 的字段
        let multi_newline_pipe = concat!(
            r#"[{"channel":"/chat/1","message_id":5,"data":{"message":"a\n|\nb"}}]"#,
            "\n|\n",
            r#"[{"channel":"/__status","data":{"/chat/1":5,"/notification/42":128}}]"#,
            "\n|\n"
        );
        let parsed_multi = parse_message_bus_events(multi_newline_pipe).unwrap();
        assert_eq!(parsed_multi.len(), 2);
        assert_eq!(parsed_multi[0].channel, "/chat/1");
        assert_eq!(parsed_multi[0].message_id, 5);
        assert_eq!(parsed_multi[0].data["message"], "a\n|\nb");
        assert_eq!(parsed_multi[1].channel, "/__status");
        assert_eq!(parsed_multi[1].message_id, 0);

        let multi_plain_pipe = concat!(
            r#"[{"channel":"/notification/42","message_id":129,"data":{"unread_notifications":1}}]"#,
            "|",
            r#"[{"channel":"/__status","data":{"/notification/42":129}}]"#
        );
        let parsed_pipe = parse_message_bus_events(multi_plain_pipe).unwrap();
        assert_eq!(parsed_pipe.len(), 2);
        assert_eq!(parsed_pipe[0].message_id, 129);
        assert_eq!(parsed_pipe[1].channel, "/__status");

        assert!(parse_message_bus_events("|").is_err());
        assert!(parse_message_bus_events(r#"[{"channel":"/a"}]|broken"#).is_err());
        assert!(parse_message_bus_events(r#"[{"channel":"/a","data":"x|y"}] trailing"#).is_err());
    }

    #[test]
    fn parses_topic_created_by_and_post_user_id_with_whitespace_and_negative_safety() {
        let json = r#"{
            "id": 9001,
            "title": "话题作者字段解析",
            "slug": "topic-created-by",
            "posts_count": 2,
            "highest_post_number": 2,
            "details": {
                "created_by": {
                    "id": 77,
                    "username": " alice_op ",
                    "name": "   "
                }
            },
            "post_stream": {
                "stream": [101, 102],
                "posts": [
                    {
                        "id": 101,
                        "user_id": 77,
                        "username": "alice_op",
                        "post_number": 1,
                        "cooked": "<p>op</p>"
                    },
                    {
                        "id": 102,
                        "user_id": -1,
                        "username": "system",
                        "post_number": 2,
                        "cooked": "<p>sys</p>"
                    }
                ]
            }
        }"#;
        let detail = parse_topic_detail_json(json, "https://linux.do").unwrap();
        assert_eq!(detail.created_by_user_id, Some(77));
        assert_eq!(detail.created_by_username.as_deref(), Some("alice_op"));
        assert_eq!(detail.created_by_name, None);
        assert_eq!(detail.posts[0].user_id, Some(77));
        assert_eq!(detail.posts[1].user_id, None);
    }

    #[test]
    fn parses_readonly_topic_stream_and_post_snapshots() {
        let stream_json = r#"{
            "id": 456,
            "posts_count": 5,
            "highest_post_number": 7,
            "post_stream": {
                "stream": [11, 12, 13],
                "posts": [
                    {
                        "id": 11,
                        "post_number": 1,
                        "user_id": 9,
                        "username": " neo ",
                        "reply_to_post_number": null,
                        "created_at": " 2026-12-01T10:00:00Z "
                    }
                ]
            }
        }"#;
        let snap = parse_readonly_topic_stream_json(stream_json).unwrap();
        assert_eq!(snap.topic_id, 456);
        assert_eq!(snap.stream_post_ids, vec![11, 12, 13]);
        assert_eq!(snap.highest_post_number, 7);
        assert_eq!(snap.posts.len(), 1);
        assert_eq!(snap.posts[0].topic_id, Some(456));
        assert_eq!(snap.posts[0].user_id, Some(9));
        assert_eq!(snap.posts[0].username, "neo");
        assert_eq!(snap.posts[0].created_at, "2026-12-01T10:00:00Z");

        let post_json = r#"{
            "id": 888,
            "topic_id": 456,
            "post_number": 8,
            "user_id": 42,
            "username": " alice ",
            "reply_to_post_number": 3,
            "raw": "  正文内容  ",
            "created_at": "2026-12-01T10:05:00Z"
        }"#;
        let post_snap = parse_readonly_post_json(post_json).unwrap();
        assert_eq!(post_snap.id, 888);
        assert_eq!(post_snap.topic_id, Some(456));
        assert_eq!(post_snap.post_number, 8);
        assert_eq!(post_snap.user_id, Some(42));
        assert_eq!(post_snap.username, "alice");
        assert_eq!(post_snap.reply_to_post_number, Some(3));
        assert_eq!(post_snap.raw.as_deref(), Some("正文内容"));
        assert_eq!(post_snap.created_at, "2026-12-01T10:05:00Z");
    }

    #[test]
    fn parses_notification_alert_payload_with_numbers_strings_and_trimming() {
        let numeric = serde_json::json!({
            "notification_type": 2,
            "topic_id": 3282000,
            "post_number": 15,
            "post_id": 556677,
            "topic_title": "  测试主题  ",
            "excerpt": "  回复内容摘要 ",
            "username": "  bob ",
            "post_url": " /t/test/3282000/15 ",
            "notification_id": 9991
        });
        let p1 = parse_notification_alert_payload(&numeric).expect("应解析数字形式 alert");
        assert_eq!(p1.notification_type, Some(2));
        assert_eq!(p1.topic_id, Some(3282000));
        assert_eq!(p1.post_number, Some(15));
        assert_eq!(p1.post_id, Some(556677));
        assert_eq!(p1.topic_title.as_deref(), Some("测试主题"));
        assert_eq!(p1.excerpt.as_deref(), Some("回复内容摘要"));
        assert_eq!(p1.username.as_deref(), Some("bob"));
        assert_eq!(p1.post_url.as_deref(), Some("/t/test/3282000/15"));
        assert_eq!(p1.notification_id, Some(9991));

        let stringy = serde_json::json!({
            "notification_type": " 5 ",
            "topic_id": "10086",
            "post_number": "3",
            "post_id": " 889900 ",
            "topic_title": "   ",
            "excerpt": "",
            "username": "alice",
            "post_url": null,
            "notification_id": "7788"
        });
        let p2 = parse_notification_alert_payload(&stringy).expect("应解析数字字符串 alert");
        assert_eq!(p2.notification_type, Some(5));
        assert_eq!(p2.topic_id, Some(10086));
        assert_eq!(p2.post_number, Some(3));
        assert_eq!(p2.post_id, Some(889900));
        assert_eq!(p2.topic_title, None);
        assert_eq!(p2.excerpt, None);
        assert_eq!(p2.username.as_deref(), Some("alice"));
        assert_eq!(p2.post_url, None);
        assert_eq!(p2.notification_id, Some(7788));

        let post_id_only = parse_notification_alert_payload(&serde_json::json!({
            "post_id": "4242"
        }))
        .expect("仅含 post_id 的 alert 也应成功解析");
        assert_eq!(post_id_only.post_id, Some(4242));

        let invalid_post_id = parse_notification_alert_payload(&serde_json::json!({
            "post_id": -9,
            "topic_id": 100
        }))
        .unwrap();
        assert_eq!(invalid_post_id.post_id, None);

        let direct_deser: NotificationAlertPayload = serde_json::from_value(serde_json::json!({
            "topic_id": 123,
            "post_id": " 9988 "
        }))
        .unwrap();
        assert_eq!(direct_deser.post_id, Some(9988));

        assert!(parse_notification_alert_payload(&serde_json::json!({})).is_none());
        assert!(parse_notification_alert_payload(&serde_json::Value::Null).is_none());
    }

    #[test]
    fn parses_notification_channel_last_notification_safely() {
        // 1. 标准嵌套 last_notification.notification（含 JSON 字符串形式的 data 与 string id）
        let nested = serde_json::json!({
            "unread_notifications": 2,
            "unread_high_priority_notifications": 1,
            "last_notification": {
                "notification": {
                    "id": "9001",
                    "notification_type": 2,
                    "read": false,
                    "created_at": "2026-12-03T13:17:45Z",
                    "topic_id": 54321,
                    "post_number": 8,
                    "slug": "test-topic",
                    "fancy_title": "<b>标题</b> 预览",
                    "data": "{\"display_username\":\"bob\",\"excerpt\":\"回复内容\"}"
                }
            }
        });
        let item =
            parse_notification_channel_last_notification(&nested, "https://linux.do").unwrap();
        assert_eq!(item.id, 9001);
        assert_eq!(item.notification_type, 2);
        assert!(!item.read);
        assert_eq!(item.topic_id, Some(54321));
        assert_eq!(item.post_number, Some(8));
        assert_eq!(item.acting_username.as_deref(), Some("bob"));
        assert_eq!(item.excerpt.as_deref(), Some("回复内容"));
        assert_eq!(item.topic_title.as_deref(), Some("标题 预览"));

        // 2. notification 显式为 null 时绝不回退到外层（即使外层有 id 也不误解析）
        let null_inner = serde_json::json!({
            "unread_notifications": 1,
            "last_notification": {
                "id": 9002,
                "notification": null,
                "topic_id": 111
            }
        });
        assert!(
            parse_notification_channel_last_notification(&null_inner, "https://linux.do")
                .is_none()
        );

        // 3. 兼容扁平 last_notification（无 notification 键但直接有正整数 id）
        let flat = serde_json::json!({
            "last_notification": {
                "id": 9003,
                "notification_type": 12,
                "read": true,
                "data": { "badge_name": "好人卡" }
            }
        });
        let flat_item =
            parse_notification_channel_last_notification(&flat, "https://linux.do").unwrap();
        assert_eq!(flat_item.id, 9003);
        assert!(flat_item.read);
        assert_eq!(flat_item.topic_id, None);
        assert_eq!(flat_item.excerpt.as_deref(), Some("好人卡"));

        // 4. 非正数 ID 一律过滤
        let zero_id = serde_json::json!({
            "last_notification": { "notification": { "id": 0, "topic_id": 12 } }
        });
        assert!(
            parse_notification_channel_last_notification(&zero_id, "https://linux.do").is_none()
        );
    }

    #[test]
    fn parses_mega_topic_without_stream_array_preserving_is_mega_topic_and_last_id() {
        let mega_json = r#"{
            "id": 9001,
            "title": "Mega Lounge",
            "slug": "mega-lounge",
            "posts_count": 25000,
            "highest_post_number": 25000,
            "created_at": "2026-01-01T00:00:00Z",
            "post_stream": {
                "isMegaTopic": true,
                "lastId": 888999,
                "posts": [
                    {
                        "id": 888998,
                        "username": "alice",
                        "post_number": 24999,
                        "cooked": "<p>prev</p>"
                    },
                    {
                        "id": 888999,
                        "username": "bob",
                        "post_number": 25000,
                        "cooked": "<p>tail</p>"
                    }
                ]
            }
        }"#;
        let detail = parse_topic_detail_json(mega_json, "https://linux.do").unwrap();
        assert!(detail.is_mega_topic);
        assert_eq!(detail.stream_last_id, Some(888999));
        assert!(detail.stream_post_ids.is_empty());
        assert_eq!(detail.posts.len(), 2);

        let readonly = parse_readonly_topic_stream_json(mega_json).unwrap();
        assert!(readonly.is_mega_topic);
        assert_eq!(readonly.stream_last_id, Some(888999));
        assert!(readonly.stream_post_ids.is_empty());
        assert_eq!(readonly.posts.len(), 2);

        // 兼容 snake_case 与字符串数字 last_id，同时验证常规主题未传 lastId 时回落为 stream 尾 ID
        let snake_json = r#"{
            "id": 9002,
            "title": "Snake Mega",
            "slug": "snake-mega",
            "posts_count": 12000,
            "highest_post_number": 12000,
            "created_at": "2026-01-01T00:00:00Z",
            "post_stream": {
                "is_mega_topic": true,
                "last_id": " 777666 ",
                "posts": []
            }
        }"#;
        let snake_detail = parse_topic_detail_json(snake_json, "https://linux.do").unwrap();
        assert!(snake_detail.is_mega_topic);
        assert_eq!(snake_detail.stream_last_id, Some(777666));

        let normal_json = r#"{
            "id": 9003,
            "title": "Normal",
            "slug": "normal",
            "posts_count": 3,
            "highest_post_number": 3,
            "created_at": "2026-01-01T00:00:00Z",
            "post_stream": {
                "stream": [101, 102, 103],
                "posts": []
            }
        }"#;
        let normal_detail = parse_topic_detail_json(normal_json, "https://linux.do").unwrap();
        assert!(!normal_detail.is_mega_topic);
        assert_eq!(normal_detail.stream_last_id, Some(103));
        let normal_ro = parse_readonly_topic_stream_json(normal_json).unwrap();
        assert!(!normal_ro.is_mega_topic);
        assert_eq!(normal_ro.stream_last_id, Some(103));
    }

    #[test]
    fn parses_post_boosts_presence_flags_deleted_hidden_and_value() {
        let missing_json = r#"{
            "id": 11,
            "post_number": 2,
            "username": "alice",
            "cooked": "<p>hi</p>",
            "created_at": "2026-01-01T00:00:00Z",
            "updated_at": "2026-01-01T00:00:00Z"
        }"#;
        let missing_post = parse_single_post_json(missing_json, "https://linux.do").unwrap();
        assert!(!missing_post.boosts_loaded);
        assert!(!missing_post.can_boost_loaded);
        assert!(missing_post.boosts.is_empty());
        assert!(!missing_post.can_boost);
        assert_eq!(missing_post.deleted_at, None);
        assert!(!missing_post.hidden);

        let null_json = r#"{
            "id": 12,
            "post_number": 3,
            "username": "bob",
            "cooked": "<p>hi</p>",
            "created_at": "2026-01-01T00:00:00Z",
            "updated_at": "2026-01-01T00:00:00Z",
            "boosts": null,
            "can_boost": null,
            "deleted_at": "   "
        }"#;
        let null_post = parse_single_post_json(null_json, "https://linux.do").unwrap();
        assert!(!null_post.boosts_loaded);
        assert!(!null_post.can_boost_loaded);
        assert_eq!(null_post.deleted_at, None);

        let explicit_empty_json = r#"{
            "id": 13,
            "post_number": 4,
            "username": "carol",
            "cooked": "<p>deleted</p>",
            "created_at": "2026-01-01T00:00:00Z",
            "updated_at": "2026-01-01T00:00:00Z",
            "boosts": [],
            "can_boost": false,
            "deleted_at": "2026-01-02T00:00:00Z",
            "hidden": true
        }"#;
        let explicit_post = parse_single_post_json(explicit_empty_json, "https://linux.do").unwrap();
        assert!(explicit_post.boosts_loaded);
        assert!(explicit_post.boosts.is_empty());
        assert!(explicit_post.can_boost_loaded);
        assert!(!explicit_post.can_boost);
        assert_eq!(
            explicit_post.deleted_at.as_deref(),
            Some("2026-01-02T00:00:00Z")
        );
        assert!(explicit_post.hidden);

        let boost_val = serde_json::json!({
            "boost": {
                "id": 99,
                "user": {
                    "id": 7,
                    "username": "dave",
                    "name": "Dave",
                    "avatar_template": "/user_avatar/linux.do/dave/{size}/1.png"
                },
                "cooked": "<p>nice</p>",
                "raw": "nice",
                "created_at": "2026-01-03T00:00:00Z",
                "can_delete": true
            }
        });
        let boost = parse_post_boost_value(&boost_val, "https://linux.do").unwrap();
        assert_eq!(boost.id, 99);
        assert_eq!(boost.user_id, 7);
        assert_eq!(boost.username, "dave");
        assert!(boost.can_delete);
        assert!(parse_post_boost_value(&serde_json::json!({}), "https://linux.do").is_none());
    }

    #[test]
    fn parses_notification_total_rows_explicit_and_recent_read_states() {
        let with_explicit = r#"{"notifications":[],"total_rows_notifications":0}"#;
        let d1 = parse_notifications_json(with_explicit, "https://linux.do").unwrap();
        assert!(d1.total_rows_explicit);
        assert_eq!(d1.total_rows, 0);

        let without_explicit = r#"{"notifications":[]}"#;
        let d2 = parse_notifications_json(without_explicit, "https://linux.do").unwrap();
        assert!(!d2.total_rows_explicit);
        assert_eq!(d2.total_rows, 0);

        let bus_val = serde_json::json!({
            "unread_notifications": 2,
            "recent": [[101, true], ["102", false], [0, true], [103, 1]]
        });
        assert_eq!(
            parse_notification_channel_recent_read_states(&bus_val),
            vec![(101, true), (102, false), (103, true)]
        );
    }

    #[test]
    fn parses_topic_list_highest_post_number_and_notification_level_safely() {
        let json = r#"{
            "users": [],
            "topic_list": {
                "topics": [
                    {
                        "id": 101,
                        "title": "常规已读新增楼层",
                        "slug": "regular",
                        "category_id": 1,
                        "posts_count": 5,
                        "highest_post_number": 8,
                        "last_read_post_number": 5,
                        "notification_level": 1,
                        "unseen": false
                    },
                    {
                        "id": 102,
                        "title": "追踪异常值与空值兜底",
                        "slug": "clamped",
                        "category_id": 1,
                        "posts_count": 3,
                        "highest_post_number": null,
                        "notification_level": 9,
                        "unseen": false
                    },
                    {
                        "id": 103,
                        "title": "字段缺省",
                        "slug": "missing",
                        "category_id": 1,
                        "posts_count": 2
                    },
                    {
                        "id": 104,
                        "title": "显式空级别",
                        "slug": "null-level",
                        "category_id": 1,
                        "posts_count": 2,
                        "highest_post_number": 4,
                        "notification_level": null
                    }
                ]
            }
        }"#;
        let page = parse_topic_list_json(json, "https://linux.do", 0).unwrap();
        assert_eq!(page.topics.len(), 4);
        assert_eq!(page.topics[0].highest_post_number, 8);
        assert_eq!(page.topics[0].notification_level, Some(1));
        assert_eq!(page.topics[1].highest_post_number, 3);
        assert_eq!(page.topics[1].notification_level, Some(3));
        assert_eq!(page.topics[2].highest_post_number, 2);
        assert_eq!(page.topics[2].notification_level, None);
        assert_eq!(page.topics[3].highest_post_number, 4);
        assert_eq!(page.topics[3].notification_level, None);
    }

    #[test]
    fn parses_preloaded_topic_tracking_states_for_string_and_array_payloads() {
        let preloaded_string_html = r#"<html><head></head><body><script id="data-preloaded" type="application/json">{"currentUser":"{\"id\":1,\"username\":\"alice\"}","topicTrackingStates":"[{\"topic_id\":10,\"last_read_post_number\":4,\"highest_post_number\":9,\"category_id\":4,\"notification_level\":2,\"created_in_new_period\":false},{\"topic_id\":11,\"last_read_post_number\":null,\"highest_post_number\":3,\"notification_level\":9},{\"topic_id\":0,\"highest_post_number\":2},{\"unexpected\":true}]"}</script></body></html>"#;
        let snap1 = parse_preloaded_home_html(preloaded_string_html, "https://linux.do").unwrap();
        assert_eq!(snap1.topic_tracking_states.len(), 2);
        assert_eq!(
            snap1.topic_tracking_states[0],
            PreloadedTopicTrackingState {
                topic_id: 10,
                last_read_post_number: Some(4),
                highest_post_number: 9,
                category_id: Some(4),
                notification_level: 2,
                created_in_new_period: false,
            }
        );
        assert_eq!(
            snap1.topic_tracking_states[1],
            PreloadedTopicTrackingState {
                topic_id: 11,
                last_read_post_number: None,
                highest_post_number: 3,
                category_id: None,
                notification_level: 3,
                created_in_new_period: true,
            }
        );

        let preloaded_array_html = r#"<html><head></head><body><script id="data-preloaded" type="application/json">{"currentUser":{"id":1,"username":"alice"},"topicTrackingStates":[{"topic_id":"22","last_read_post_number":"7","highest_post_number":10,"category_id":0,"notification_level":0,"created_in_new_period":false},"bad-item"]}</script></body></html>"#;
        let snap2 = parse_preloaded_home_html(preloaded_array_html, "https://linux.do").unwrap();
        assert_eq!(snap2.topic_tracking_states.len(), 1);
        assert_eq!(
            snap2.topic_tracking_states[0],
            PreloadedTopicTrackingState {
                topic_id: 22,
                last_read_post_number: Some(7),
                highest_post_number: 10,
                category_id: None,
                notification_level: 0,
                created_in_new_period: false,
            }
        );
    }

    #[test]
    fn r1_p1_02_parse_preloaded_max_tag_search_results() {
        let html_with_limit = r#"<html><head></head><body><script id="data-preloaded" type="application/json">{"siteSettings":{"max_tag_search_results":5,"max_tags_per_topic":3}}</script></body></html>"#;
        let cfg = parse_preloaded_site_config_html(html_with_limit).unwrap();
        assert_eq!(cfg.limits.max_tag_search_results, Some(5));
        assert_eq!(cfg.limits.max_tags_per_topic, 3);

        let html_without_limit = r#"<html><head></head><body><script id="data-preloaded" type="application/json">{"siteSettings":{"max_tags_per_topic":4}}</script></body></html>"#;
        let cfg_missing = parse_preloaded_site_config_html(html_without_limit).unwrap();
        assert_eq!(cfg_missing.limits.max_tag_search_results, None);
    }

    #[test]
    fn r1_p1_03_parse_tag_search_filters_disabled_items() {
        let json = r#"{
            "results": [
                {"id": "rust", "name": "rust", "text": "rust", "count": 10},
                {"id": "blocked-tag", "name": "blocked-tag", "text": "blocked-tag", "count": 4, "disabled": true},
                {"id": "go", "name": "go", "text": "go", "count": 8, "disabled": false}
            ],
            "required_tag_group": {"name": "语言", "min_count": 1}
        }"#;
        let parsed = parse_tag_search_json(json).unwrap();
        let names: Vec<_> = parsed.results.iter().map(|i| i.name.as_str()).collect();
        assert_eq!(names, vec!["rust", "go"]);
        assert_eq!(
            parsed.required_tag_group,
            Some(RequiredTagGroup {
                name: "语言".to_string(),
                min_count: 1
            })
        );
    }

    #[test]
    fn r1_p1_05_parse_current_user_admin_flag() {
        let session_json = r#"{"current_user":{"id":1,"username":"root","admin":true}}"#;
        let user = parse_current_session_json(session_json).unwrap().unwrap();
        assert!(user.admin);

        let html_non_admin = r#"<html><head></head><body><script id="data-preloaded" type="application/json">{"currentUser":{"id":2,"username":"alice"}}</script></body></html>"#;
        let snap = parse_preloaded_home_html(html_non_admin, "https://linux.do").unwrap();
        assert!(!snap.current_user.unwrap().admin);
    }

    #[test]
    fn r1_p1_06_parse_site_info_can_create_tag() {
        let with_perm = r#"{"categories":[],"top_tags":[],"can_tag_topics":true,"can_create_tag":true}"#;
        let info = parse_site_info_json(with_perm, "https://linux.do").unwrap();
        assert!(info.can_create_tag);

        let without_perm = r#"{"categories":[],"top_tags":[],"can_tag_topics":true}"#;
        let info_default = parse_site_info_json(without_perm, "https://linux.do").unwrap();
        assert!(!info_default.can_create_tag);
    }

    #[test]
    fn r2_p1_03_06_parse_tag_search_preserves_ids_disabled_names_and_forbidden() {
        let json = r#"{
            "results": [
                {"id": 42, "name": "Rust 编程", "text": "Rust 编程", "count": 12},
                {"id": 99, "name": "禁用标签", "text": "forbidden-slug", "count": 3, "disabled": true}
            ],
            "forbidden": true,
            "forbidden_message": "当前板块不允许新增该标签"
        }"#;
        let parsed = parse_tag_search_json(json).unwrap();
        assert_eq!(parsed.results.len(), 1);
        assert_eq!(parsed.results[0].id, Some(42));
        assert_eq!(parsed.results[0].name, "Rust 编程");
        assert!(parsed.disabled_names.iter().any(|n| n == "禁用标签"));
        assert!(parsed.disabled_names.iter().any(|n| n == "forbidden-slug"));
        assert!(parsed.forbidden);
        assert_eq!(
            parsed.forbidden_message.as_deref(),
            Some("当前板块不允许新增该标签")
        );

        let legacy = r#"{"results":[{"id":"rust","name":"rust","text":"rust","count":1}]}"#;
        let parsed_legacy = parse_tag_search_json(legacy).unwrap();
        assert_eq!(parsed_legacy.results[0].id, None);
        assert_eq!(parsed_legacy.results[0].name, "rust");
        assert!(!parsed_legacy.forbidden);
    }

    #[test]
    fn r2_p1_04_preloaded_tag_rules_and_clean_tag_normalization() {
        let html = r#"<html><head></head><body><script id="data-preloaded" type="application/json">{"siteSettings":{"max_tag_length":64,"force_lowercase_tags":false}}</script></body></html>"#;
        let cfg = parse_preloaded_site_config_html(html).unwrap();
        assert_eq!(cfg.limits.max_tag_length, Some(64));
        assert_eq!(cfg.limits.force_lowercase_tags, Some(false));

        // 规则未知时保守按默认 20 字限制并标注 rules_known=false
        let too_long_default = "a".repeat(21);
        assert!(normalize_discourse_new_tag(&too_long_default, None, None).is_none());
        let ok_unknown = normalize_discourse_new_tag(" My New#Tag! ", None, None).unwrap();
        assert_eq!(ok_unknown.name, "my-newtag");
        assert!(!ok_unknown.rules_known);

        // 站点放行 64 字且不强制小写
        let long_51 = format!("CamelTag_{}", "x".repeat(42));
        assert_eq!(long_51.chars().count(), 51);
        let ok_site = normalize_discourse_new_tag(&long_51, Some(64), Some(false)).unwrap();
        assert_eq!(ok_site.name, long_51);
        assert!(ok_site.rules_known);
        assert!(normalize_discourse_new_tag(&"z".repeat(65), Some(64), Some(true)).is_none());
    }

    #[test]
    fn r3_p1_03_new_tag_rejects_emoji_symbols_and_reserved_names() {
        assert_eq!(
            validate_discourse_new_tag("rust🦀", Some(20), Some(true)),
            Err(NewTagRejectReason::UnsupportedChars)
        );
        assert_eq!(
            validate_discourse_new_tag("tag™", Some(20), Some(true)),
            Err(NewTagRejectReason::UnsupportedChars)
        );
        assert!(normalize_discourse_new_tag("rust🦀", Some(20), Some(true)).is_none());

        for reserved in ["none", "None", " none! ", "constructor", "CONSTRUCTOR", "__proto__", "prototype"] {
            assert_eq!(
                validate_discourse_new_tag(reserved, Some(20), Some(false)),
                Err(NewTagRejectReason::ReservedName),
                "应拒绝保留标签名: {reserved}"
            );
            assert!(normalize_discourse_new_tag(reserved, Some(20), Some(false)).is_none());
        }

        // 明确支持的字符集按服务端顺序规范化后满足幂等性
        let cleaned = validate_discourse_new_tag(" My New#Tag! ", Some(20), Some(true)).unwrap();
        assert_eq!(cleaned.name, "my-newtag");
        let re_cleaned = validate_discourse_new_tag(&cleaned.name, Some(20), Some(true)).unwrap();
        assert_eq!(re_cleaned.name, "my-newtag");
    }

    #[test]
    fn r3_p1_04_site_top_tags_preserve_id_slug_and_string_id_fallback() {
        let json = r#"{
            "categories": [],
            "top_tags": [
                {"id": 42, "slug": "rust", "name": "Rust 编程"},
                {"id": "legacy-str", "name": "旧格式对象"},
                "plain-tag"
            ],
            "can_tag_topics": true
        }"#;
        let info = parse_site_info_json(json, "https://linux.do").unwrap();
        assert_eq!(info.top_tags.len(), 3);
        assert_eq!(info.top_tags[0].id, Some(42));
        assert_eq!(info.top_tags[0].slug.as_deref(), Some("rust"));
        assert_eq!(info.top_tags[0].name, "Rust 编程");
        assert_eq!(info.top_tags[1].id, None);
        assert_eq!(info.top_tags[1].name, "旧格式对象");
        assert_eq!(info.top_tags[2], SiteTopTag::from_name("plain-tag"));
    }

    #[test]
    fn r4_p1_01_site_category_distinguishes_missing_tag_whitelist_from_explicit_empty() {
        let json = r####"{
            "can_tag_topics": true,
            "categories": [
                {
                    "id": 1,
                    "name": "省略白名单且禁止全局",
                    "slug": "restricted-hidden",
                    "allow_global_tags": false
                },
                {
                    "id": 2,
                    "name": "省略白名单且允许全局",
                    "slug": "open-global",
                    "allow_global_tags": true
                },
                {
                    "id": 3,
                    "name": "显式空白名单",
                    "slug": "explicit-empty",
                    "allowed_tags": [],
                    "allowed_tag_groups": [],
                    "allow_global_tags": false
                },
                {
                    "id": 4,
                    "name": "显式非空白名单",
                    "slug": "explicit-restricted",
                    "allowed_tags": [{"id": 10, "slug": "rust", "name": "Rust"}],
                    "allowed_tag_groups": [],
                    "allow_global_tags": false
                }
            ],
            "top_tags": []
        }"####;

        let site = parse_site_info_json(json, "https://linux.do").unwrap();
        assert_eq!(site.categories.len(), 4);

        let missing_restricted = &site.categories[0];
        assert!(!missing_restricted.tag_restrictions_known);
        assert!(!missing_restricted.allow_global_tags);
        assert!(!missing_restricted.allows_global_or_new_tags());

        let missing_open = &site.categories[1];
        assert!(!missing_open.tag_restrictions_known);
        assert!(missing_open.allow_global_tags);
        assert!(missing_open.allows_global_or_new_tags());

        let explicit_empty = &site.categories[2];
        assert!(explicit_empty.tag_restrictions_known);
        assert!(!explicit_empty.allow_global_tags);
        assert!(explicit_empty.allows_global_or_new_tags());

        let explicit_restricted = &site.categories[3];
        assert!(explicit_restricted.tag_restrictions_known);
        assert!(!explicit_restricted.allow_global_tags);
        assert!(!explicit_restricted.allows_global_or_new_tags());
    }

    #[test]
    fn r4_p1_02_topic_detail_preserves_localized_tag_identity_items() {
        let json = r#"{
            "id": 888,
            "title": "本地化标签话题",
            "slug": "localized-tags-topic",
            "category_id": 4,
            "posts_count": 1,
            "highest_post_number": 1,
            "created_at": "2026-01-01T00:00:00Z",
            "tags": [
                {"id": 91, "slug": "rust-lang", "name": "Rust 编程语言"},
                "legacy-tag"
            ],
            "post_stream": {
                "stream": [1001],
                "posts": [
                    {
                        "id": 1001,
                        "username": "alice",
                        "post_number": 1,
                        "cooked": "<p>hello</p>",
                        "created_at": "2026-01-01T00:00:00Z"
                    }
                ]
            }
        }"#;
        let detail = parse_topic_detail_json(json, "https://linux.do").unwrap();
        assert_eq!(detail.tags, vec!["Rust 编程语言", "legacy-tag"]);
        assert_eq!(
            detail.tag_items,
            vec![
                SiteTopTag {
                    id: Some(91),
                    slug: Some("rust-lang".into()),
                    name: "Rust 编程语言".into(),
                },
                SiteTopTag::from_name("legacy-tag"),
            ]
        );
        assert_eq!(detail.resolved_tag_items(), detail.tag_items);
    }

    #[test]
    fn parses_enqueued_pending_posts_across_all_three_shapes_and_counts() {
        let enqueued_json = r#"{
            "action": "enqueued",
            "pending_count": 2,
            "pending_post": {
                "id": 9001,
                "raw": "待审回复正文",
                "created_at": "2026-12-01T10:00:00Z"
            }
        }"#;
        let out = parse_create_post_response(enqueued_json, "https://linux.do").unwrap();
        assert!(out.enqueued);
        assert_eq!(out.pending_count, 2);
        let pp = out.pending_post.expect("应解析 pending_post");
        assert_eq!(pp.id, 9001);
        assert_eq!(pp.raw, "待审回复正文");
        assert!(pp.is_new_topic());

        let pending_list_json = r#"{
            "pending_posts": [
                {
                    "id": 9002,
                    "topic_id": 500,
                    "topic_url": "/t/test/500",
                    "title": "话题标题",
                    "raw_text": "待审回复内容",
                    "created_at": "2026-12-01T11:00:00Z",
                    "category_id": 4,
                    "username": "alice"
                },
                {
                    "id": 9003,
                    "topic_id": null,
                    "title": "待审新主题",
                    "raw_text": "新主题正文",
                    "category_id": 11
                }
            ]
        }"#;
        let list = parse_pending_posts_json(pending_list_json).unwrap();
        assert_eq!(list.len(), 2);
        assert!(!list[0].is_new_topic());
        assert_eq!(list[0].topic_id, Some(500));
        assert_eq!(list[0].topic_url.as_deref(), Some("/t/test/500"));
        assert_eq!(list[0].raw, "待审回复内容");
        assert_eq!(list[0].category_id, Some(4));
        assert_eq!(list[0].username.as_deref(), Some("alice"));
        assert!(list[1].is_new_topic());
        assert_eq!(list[1].title.as_deref(), Some("待审新主题"));

        let session_json = r#"{"current_user":{"id":1,"username":"alice","pending_posts_count":3}}"#;
        let cur = parse_current_session_json(session_json).unwrap().unwrap();
        assert_eq!(cur.pending_posts_count, 3);
    }

    #[test]
    fn parses_topic_detail_permissions_slow_mode_timer_pm_and_post_flags() {
        let json = r#"{
            "id": 4201,
            "title": "慢速与私信字段测试",
            "slug": "pm-slow-mode",
            "category_id": 4,
            "posts_count": 1,
            "archetype": "private_message",
            "pm_with_non_human_user": true,
            "slow_mode_seconds": 300,
            "slow_mode_enabled_until": "2026-12-10T00:00:00Z",
            "reply_cost": 5,
            "is_warning": true,
            "queued_posts_count": 4,
            "topic_timer": {
                "status_type": "close",
                "duration_minutes": 1440,
                "execute_at": "2026-12-09T12:00:00Z",
                "based_on_last_post": true,
                "category_id": 4
            },
            "pending_posts": [
                {"id": 777, "raw": "待审草稿", "created_at": "2026-12-08T00:00:00Z"}
            ],
            "details": {
                "can_create_post": false,
                "can_edit": true,
                "participants": []
            },
            "post_stream": {
                "stream": [10],
                "posts": [
                    {
                        "id": 10,
                        "post_number": 1,
                        "username": "alice",
                        "cooked": "<p>hi</p>",
                        "created_at": "2026-12-01T00:00:00Z",
                        "updated_at": "2026-12-01T01:00:00Z",
                        "can_delete": true,
                        "can_recover": false,
                        "can_wiki": true,
                        "can_view_edit_history": true,
                        "wiki": true,
                        "user_deleted": false,
                        "edit_reason": "勘误"
                    }
                ]
            }
        }"#;
        let detail = parse_topic_detail_json(json, "https://linux.do").unwrap();
        assert!(!detail.can_create_post);
        assert!(detail.can_edit);
        assert!(detail.is_private_message());
        assert!(detail.pm_with_non_human_user);
        assert_eq!(detail.slow_mode_seconds, 300);
        assert_eq!(
            detail.slow_mode_enabled_until.as_deref(),
            Some("2026-12-10T00:00:00Z")
        );
        assert_eq!(detail.reply_cost, Some(5));
        assert!(detail.is_warning);
        assert_eq!(detail.queued_posts_count, 4);
        assert_eq!(detail.pending_posts.len(), 1);
        assert_eq!(detail.pending_posts[0].topic_id, Some(4201));
        let timer = detail.topic_timer.as_ref().expect("应解析 topic_timer");
        assert_eq!(timer.status_type, "close");
        assert_eq!(timer.duration_minutes, 1440);
        assert!(timer.based_on_last_post);
        assert_eq!(timer.category_id, Some(4));

        let post = &detail.posts[0];
        assert!(post.can_delete);
        assert!(!post.can_recover);
        assert!(post.can_wiki);
        assert!(post.can_view_edit_history);
        assert!(post.wiki);
        assert!(!post.user_deleted);
        assert_eq!(post.edit_reason.as_deref(), Some("勘误"));

        // details 存在但省略 can_create_post -> false；整个 details 缺失 -> true
        let omitted_can_create = r#"{"id":1,"details":{"can_edit":false},"post_stream":{"stream":[],"posts":[]}}"#;
        assert!(!parse_topic_detail_json(omitted_can_create, "https://linux.do").unwrap().can_create_post);
        let no_details = r#"{"id":2,"pending_posts":[{"id":88,"raw":"p"}],"post_stream":{"stream":[],"posts":[]}}"#;
        let d_no_details = parse_topic_detail_json(no_details, "https://linux.do").unwrap();
        assert!(d_no_details.can_create_post);
        assert!(!d_no_details.is_private_message());

        let ro = parse_readonly_topic_stream_json(no_details).unwrap();
        assert_eq!(ro.pending_posts.len(), 1);
        assert_eq!(ro.pending_posts[0].id, 88);
    }

    #[test]
    fn site_defaults_post_voting_and_preloaded_composer_fields_match_spec() {
        assert_eq!(SitePostLimits::default().min_post_length, 8);
        assert!(SitePostLimits::default().allow_uncategorized_topics);
        assert!(SiteCategory::default().allow_global_tags);

        let site_json = r#"{
            "categories": [
                {
                    "id": 5,
                    "name": "问答区",
                    "slug": "qa",
                    "create_as_post_voting_default": true,
                    "only_post_voting_in_this_category": true
                }
            ],
            "top_tags": [],
            "can_tag_topics": true
        }"#;
        let site = parse_site_info_json(site_json, "https://linux.do").unwrap();
        assert!(site.categories[0].allow_global_tags);
        assert!(site.categories[0].create_as_post_voting_default);
        assert!(site.categories[0].only_post_voting_in_this_category);

        let html = r#"<html><body><script id="data-preloaded" type="application/json">{
            "siteSettings": {
                "default_composer_category": "4",
                "tagging_enabled": true,
                "allow_uncategorized_topics": false,
                "topic_featured_link_enabled": true
            },
            "site": {
                "uncategorized_category_id": 1,
                "topic_featured_link_allowed_category_ids": [4, "11", -1]
            }
        }</script></body></html>"#;
        let cfg = parse_preloaded_site_config_html(html).unwrap();
        assert_eq!(cfg.limits.min_post_length, 8);
        assert_eq!(cfg.limits.default_composer_category, Some(4));
        assert_eq!(cfg.limits.tagging_enabled, Some(true));
        assert!(!cfg.limits.allow_uncategorized_topics);
        assert_eq!(cfg.limits.uncategorized_category_id, Some(1));
        assert!(cfg.limits.topic_featured_link_enabled);
        assert_eq!(
            cfg.limits.topic_featured_link_allowed_category_ids,
            vec![4, 11]
        );

        let html_neg_cat = r#"<html><body><script id="data-preloaded" type="application/json">{
            "siteSettings": {"default_composer_category": -1}
        }</script></body></html>"#;
        let cfg_neg = parse_preloaded_site_config_html(html_neg_cat).unwrap();
        assert_eq!(cfg_neg.limits.default_composer_category, None);
        assert!(cfg_neg.limits.allow_uncategorized_topics);
    }

    #[test]
    fn strips_nested_discourse_quotes_and_preserves_non_quote_content() {
        assert_eq!(
            strip_discourse_quotes("[quote=\"Alice, post:1, topic:2\"]引用文本[/quote]\n\n正文回复"),
            "正文回复"
        );
        assert_eq!(
            strip_discourse_quotes(
                "[QUOTE=\"外层 [tag], post:1\"]外层\n[quote=\"内层\"]内层[/quote]\n外层2[/QUOTE]\n净内容"
            ),
            "净内容"
        );
        assert_eq!(
            strip_discourse_quotes("前段 [quote]引文[/quote] 后段"),
            "前段  后段"
        );
        assert_eq!(
            strip_discourse_quotes("[quotes]不是引用标签[/quotes]"),
            "[quotes]不是引用标签[/quotes]"
        );
        assert_eq!(
            strip_discourse_quotes("[quote=\"unclosed\"]outer [quote]inner[/quote] reply"),
            "[quote=\"unclosed\"]outer  reply"
        );
        assert_eq!(strip_discourse_quotes("[quote]只有引用[/quote]"), "");
    }

    #[test]
    fn parses_cloud_drafts_upload_markdown_mentions_and_array_revisions() {
        let single_json = r#"{
            "draft": "{\"reply\":\"草稿正文\",\"title\":\"标题\",\"categoryId\":4,\"tags\":[{\"id\":1,\"name\":\"rust\"},\"gpui\"],\"replyToPostNumber\":2,\"action\":\"reply\",\"composerTime\":1200,\"typingTime\":800}",
            "draft_sequence": 7
        }"#;
        let single = parse_cloud_draft_single_json(single_json, "topic_100")
            .unwrap()
            .expect("应解析单条草稿");
        assert_eq!(single.draft_key, "topic_100");
        assert_eq!(single.draft_sequence, 7);
        assert_eq!(single.reply.as_deref(), Some("草稿正文"));
        assert_eq!(single.category_id, Some(4));
        assert_eq!(single.tags, vec!["rust", "gpui"]);
        assert_eq!(single.reply_to_post_number, Some(2));
        assert_eq!(single.composer_time, Some(1200));
        assert_eq!(single.typing_time, Some(800));

        assert!(
            parse_cloud_draft_single_json(r#"{"draft":null,"draft_sequence":0}"#, "new_topic")
                .unwrap()
                .is_none()
        );

        let list_json = r#"{
            "drafts": [
                {
                    "draft_key": "topic_55_post_3",
                    "data": "{\"reply\":\"回复草稿\"}",
                    "sequence": 4,
                    "title": "目标话题",
                    "excerpt": "<p>回复草稿</p>",
                    "updated_at": "2026-12-05T08:00:00Z",
                    "username": "alice",
                    "avatar_template": "/user_avatar/linux.do/alice/{size}/1.png",
                    "archetype": "private_message"
                }
            ]
        }"#;
        let drafts = parse_cloud_drafts_list_json(list_json, "https://linux.do").unwrap();
        assert_eq!(drafts.len(), 1);
        assert_eq!(drafts[0].topic_id, Some(55));
        assert_eq!(drafts[0].draft_sequence, 4);
        assert_eq!(drafts[0].archetype.as_deref(), Some("private_message"));
        assert_eq!(drafts[0].reply.as_deref(), Some("回复草稿"));
        assert_eq!(
            drafts[0].avatar_url.as_deref(),
            Some("https://linux.do/user_avatar/linux.do/alice/96/1.png")
        );

        // UploadResult: 缩略图优先、视频/音频、heic/heif/tif/tiff、无点文件名
        let thumb_img = parse_upload_result_json(
            r#"{
                "url": "/uploads/1.heic",
                "short_url": "upload://1.heic",
                "original_filename": "photo.heic",
                "width": 4000,
                "height": 3000,
                "thumbnail_width": 800,
                "thumbnail_height": 600
            }"#,
            "fallback.heic",
            "https://linux.do",
        )
        .unwrap();
        assert_eq!(
            thumb_img.to_markdown(),
            "![photo.heic|800x600](upload://1.heic)"
        );

        let tif_no_dim = UploadResult {
            url: "https://linux.do/uploads/a.tiff".into(),
            short_url: Some("upload://a.tiff".into()),
            original_filename: "scan.tiff".into(),
            ..Default::default()
        };
        assert_eq!(tif_no_dim.to_markdown(), "![scan.tiff](upload://a.tiff)");

        let video = UploadResult {
            url: "https://linux.do/uploads/v.mp4".into(),
            short_url: Some("upload://v.mp4".into()),
            original_filename: "clip.mp4".into(),
            width: Some(1920),
            height: Some(1080),
            ..Default::default()
        };
        assert_eq!(video.to_markdown(), "![clip.mp4|video](upload://v.mp4)");

        let audio = UploadResult {
            url: "https://linux.do/uploads/a.mp3".into(),
            short_url: Some("upload://a.mp3".into()),
            original_filename: "voice.mp3".into(),
            ..Default::default()
        };
        assert_eq!(audio.to_markdown(), "![voice.mp3|audio](upload://a.mp3)");

        let no_ext_png = UploadResult {
            url: "https://linux.do/uploads/png".into(),
            short_url: Some("upload://png".into()),
            original_filename: "png".into(),
            ..Default::default()
        };
        assert_eq!(no_ext_png.to_markdown(), "[png|attachment](upload://png)");

        let mentions_json = r#"{
            "valid": ["alice", "devs"],
            "groups": {"devs": {"user_count": true, "max_mentions": 10}},
            "cannot_see": ["bob"],
            "groups_with_too_many_members": ["all_users"],
            "invalid_groups": ["ghost"]
        }"#;
        let mcheck = parse_composer_mentions_json(mentions_json).unwrap();
        assert_eq!(mcheck.valid, vec!["alice", "devs"]);
        assert_eq!(mcheck.groups["devs"].user_count, 1);
        assert_eq!(mcheck.groups["devs"].max_mentions, 10);
        assert_eq!(mcheck.cannot_see, vec!["bob"]);

        let array_rev_json = r#"{
            "post_id": 500,
            "current_revision": 2,
            "username": "moderator",
            "acting_user_name": "mod_actor",
            "title_changes": ["原标题", "新标题"],
            "tags_changes": [["old"], ["old", "new"]],
            "category_id_changes": [4, 11],
            "wiki_changes": [false, true],
            "reply_to_post_number_changes": [null, 3]
        }"#;
        let rev = parse_post_revision_json(array_rev_json, 500, "https://linux.do").unwrap();
        assert_eq!(rev.acting_user_name.as_deref(), Some("mod_actor"));
        assert_eq!(rev.title_before.as_deref(), Some("原标题"));
        assert_eq!(rev.title_after.as_deref(), Some("新标题"));
        assert_eq!(rev.tags_before, vec!["old"]);
        assert_eq!(rev.tags_after, vec!["old", "new"]);
        assert_eq!(rev.category_id_before, Some(4));
        assert_eq!(rev.category_id_after, Some(11));
        assert_eq!(rev.wiki_before, Some(false));
        assert_eq!(rev.wiki_after, Some(true));
        assert_eq!(rev.reply_to_post_number_before, None);
        assert_eq!(rev.reply_to_post_number_after, Some(3));
    }
}
