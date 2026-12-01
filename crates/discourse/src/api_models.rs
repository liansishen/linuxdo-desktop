//! 真实 Discourse REST API 数据模型与容错反序列化实现。

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

/// 话题频道过滤器类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TopicFeedFilter {
    Latest,
    Top,
    New,
    Unread,
}

impl TopicFeedFilter {
    /// 返回对应 Discourse API 路径段。
    pub fn as_path_segment(self) -> &'static str {
        match self {
            Self::Latest => "latest",
            Self::Top => "top",
            Self::New => "new",
            Self::Unread => "unread",
        }
    }

    /// 返回面向界面展示的中文频道名称。
    pub fn display_name(self) -> &'static str {
        match self {
            Self::Latest => "最新",
            Self::Top => "热门",
            Self::New => "新帖",
            Self::Unread => "未读",
        }
    }
}

/// 兼容新旧 Discourse 标签格式的联合反序列化结构。
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(untagged)]
pub enum RawTag {
    Name(String),
    Object {
        #[serde(default)]
        name: String,
    },
}

impl RawTag {
    pub fn into_name(self) -> String {
        match self {
            Self::Name(s) => s,
            Self::Object { name } => name,
        }
    }
}

/// 当前登录用户概要信息。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CurrentUser {
    pub id: u64,
    pub username: String,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub avatar_template: String,
    #[serde(default)]
    pub trust_level: u8,
    #[serde(default)]
    pub unread_notifications: u32,
    #[serde(default)]
    pub unread_high_priority_notifications: u32,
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
}

fn default_cat_color() -> String {
    "8C827A".to_string()
}

/// 站点基础元数据。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SiteInfo {
    pub categories: Vec<SiteCategory>,
    pub top_tags: Vec<String>,
    pub can_tag_topics: bool,
}

/// 真实话题列表条目（来自 `/latest.json` 等接口）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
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
    pub author_username: String,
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
    pub has_accepted_answer: bool,
    pub tags: Vec<String>,
}

/// 话题列表分页响应结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TopicListPage {
    pub topics: Vec<TopicListItem>,
    pub has_more: bool,
    pub next_page: u32,
}

/// 真实帖子楼层模型。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TopicPost {
    pub id: u64,
    pub post_number: u32,
    pub post_type: u32,
    pub username: String,
    pub name: Option<String>,
    pub avatar_url: Option<String>,
    pub cooked: String,
    pub created_at: String,
    pub updated_at: String,
    pub like_count: u32,
    pub reply_count: u32,
    pub reply_to_post_number: Option<u32>,
    pub moderator: bool,
    pub admin: bool,
    pub accepted_answer: bool,
    pub read: bool,
    #[serde(default)]
    pub ios_device_name: Option<String>,
}

/// 话题参与者概要信息（来自 `details.participants`）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TopicParticipant {
    pub id: u64,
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
    pub views: u32,
    pub like_count: u32,
    #[serde(default)]
    pub participant_count: u32,
    #[serde(default)]
    pub participants: Vec<TopicParticipant>,
    pub created_at: String,
    pub last_posted_at: String,
    pub closed: bool,
    pub archived: bool,
    pub has_accepted_answer: bool,
    pub tags: Vec<String>,
    pub stream_post_ids: Vec<u64>,
    pub posts: Vec<TopicPost>,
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

/// 将 Discourse 的 `avatar_template` 转换为带尺寸的绝对头像 URL。
pub fn resolve_avatar_url(template: &str, base_url: &str, size: u32) -> Option<String> {
    let trimmed = template.trim();
    if trimmed.is_empty() {
        return None;
    }
    let sized = trimmed.replace("{size}", &size.to_string());
    resolve_site_url(&sized, base_url)
}

#[derive(Debug, Deserialize)]
struct CurrentSessionEnvelope {
    #[serde(default)]
    current_user: Option<CurrentUser>,
}

#[derive(Debug, Deserialize)]
struct RawUploadedLogo {
    #[serde(default)]
    url: String,
}

#[derive(Debug, Deserialize)]
struct RawSiteCategory {
    id: u32,
    #[serde(default)]
    name: String,
    #[serde(default)]
    slug: String,
    #[serde(default = "default_cat_color")]
    color: String,
    #[serde(default)]
    text_color: String,
    #[serde(default)]
    topic_count: usize,
    #[serde(default)]
    parent_category_id: Option<u32>,
    #[serde(default)]
    position: i32,
    #[serde(default)]
    description_text: Option<String>,
    #[serde(default)]
    has_children: bool,
    #[serde(default)]
    read_restricted: bool,
    #[serde(default)]
    uploaded_logo: Option<RawUploadedLogo>,
    #[serde(default)]
    icon: Option<String>,
}

#[derive(Debug, Deserialize)]
struct SiteJsonEnvelope {
    #[serde(default)]
    categories: Vec<RawSiteCategory>,
    #[serde(default)]
    top_tags: Vec<RawTag>,
    #[serde(default)]
    can_tag_topics: bool,
}

#[derive(Debug, Deserialize)]
struct RawTopicUser {
    id: u64,
    #[serde(default)]
    username: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    avatar_template: String,
}

#[derive(Debug, Deserialize)]
struct RawTopicPoster {
    #[serde(default)]
    description: String,
    #[serde(default)]
    user_id: Option<u64>,
}

#[derive(Debug, Deserialize)]
struct RawTopicItem {
    id: u64,
    #[serde(default)]
    title: String,
    #[serde(default)]
    slug: String,
    #[serde(default)]
    category_id: Option<u32>,
    #[serde(default)]
    posts_count: u32,
    #[serde(default)]
    reply_count: u32,
    #[serde(default)]
    views: u32,
    #[serde(default)]
    like_count: u32,
    #[serde(default)]
    excerpt: Option<String>,
    #[serde(default)]
    created_at: Option<String>,
    #[serde(default)]
    last_posted_at: Option<String>,
    #[serde(default)]
    last_poster_username: Option<String>,
    #[serde(default)]
    pinned: bool,
    #[serde(default)]
    closed: bool,
    #[serde(default)]
    archived: bool,
    #[serde(default)]
    unseen: bool,
    #[serde(default)]
    unread_posts: u32,
    #[serde(default)]
    new_posts: u32,
    #[serde(default)]
    last_read_post_number: Option<u32>,
    #[serde(default)]
    has_accepted_answer: bool,
    #[serde(default)]
    tags: Vec<RawTag>,
    #[serde(default)]
    posters: Vec<RawTopicPoster>,
}

#[derive(Debug, Deserialize)]
struct RawTopicListBody {
    #[serde(default)]
    topics: Vec<RawTopicItem>,
    #[serde(default)]
    more_topics_url: Option<String>,
}

#[derive(Debug, Deserialize)]
struct RawTopicListResponse {
    #[serde(default)]
    users: Vec<RawTopicUser>,
    #[serde(default)]
    topic_list: Option<RawTopicListBody>,
}

#[derive(Debug, Deserialize)]
struct RawActionSummaryItem {
    #[serde(default)]
    id: u32,
    #[serde(default)]
    count: u32,
}

#[derive(Debug, Deserialize)]
struct RawPostItem {
    id: u64,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    username: String,
    #[serde(default)]
    avatar_template: String,
    #[serde(default)]
    cooked: String,
    #[serde(default)]
    post_number: u32,
    #[serde(default = "default_post_type")]
    post_type: u32,
    #[serde(default)]
    created_at: String,
    #[serde(default)]
    updated_at: String,
    #[serde(default)]
    like_count: Option<u32>,
    #[serde(default)]
    actions_summary: Vec<RawActionSummaryItem>,
    #[serde(default)]
    reply_count: u32,
    #[serde(default)]
    reply_to_post_number: Option<u32>,
    #[serde(default)]
    moderator: bool,
    #[serde(default)]
    admin: bool,
    #[serde(default)]
    accepted_answer: bool,
    #[serde(default)]
    read: bool,
    #[serde(default)]
    ios_device_name: Option<String>,
}

fn default_post_type() -> u32 {
    1
}

#[derive(Debug, Deserialize)]
struct RawPostStream {
    #[serde(default)]
    stream: Vec<u64>,
    #[serde(default)]
    posts: Vec<RawPostItem>,
}

#[derive(Debug, Deserialize)]
struct RawTopicParticipant {
    #[serde(default)]
    id: u64,
    #[serde(default)]
    username: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    avatar_template: String,
    #[serde(default)]
    post_count: u32,
}

#[derive(Debug, Deserialize)]
struct RawTopicDetails {
    #[serde(default)]
    participants: Vec<RawTopicParticipant>,
}

#[derive(Debug, Deserialize)]
struct RawTopicDetailEnvelope {
    id: u64,
    #[serde(default)]
    title: String,
    #[serde(default)]
    slug: String,
    #[serde(default)]
    category_id: Option<u32>,
    #[serde(default)]
    posts_count: u32,
    #[serde(default)]
    views: u32,
    #[serde(default)]
    like_count: u32,
    #[serde(default)]
    participant_count: u32,
    #[serde(default)]
    details: Option<RawTopicDetails>,
    #[serde(default)]
    created_at: String,
    #[serde(default)]
    last_posted_at: Option<String>,
    #[serde(default)]
    closed: bool,
    #[serde(default)]
    archived: bool,
    #[serde(default)]
    has_accepted_answer: bool,
    #[serde(default)]
    tags: Vec<RawTag>,
    #[serde(default)]
    post_stream: Option<RawPostStream>,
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
            }
        })
        .collect();
    categories.sort_by_key(|c| (c.position, c.id));
    let top_tags = raw
        .top_tags
        .into_iter()
        .map(RawTag::into_name)
        .filter(|s| !s.trim().is_empty())
        .collect();
    Ok(SiteInfo {
        categories,
        top_tags,
        can_tag_topics: raw.can_tag_topics,
    })
}

/// 解析话题列表 JSON（如 `/latest.json`）。
pub fn parse_topic_list_json(
    json: &str,
    base_url: &str,
    requested_page: u32,
) -> Result<TopicListPage, serde_json::Error> {
    let raw: RawTopicListResponse = serde_json::from_str(json)?;
    let user_map: HashMap<u64, RawTopicUser> =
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
            let author = resolve_original_poster(&t.posters, &user_map);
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
                author_username,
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
                has_accepted_answer: t.has_accepted_answer,
                tags,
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
    });
    let posts = stream
        .posts
        .into_iter()
        .map(|p| convert_raw_post(p, base_url))
        .collect();
    let tags = raw
        .tags
        .into_iter()
        .map(RawTag::into_name)
        .filter(|s| !s.trim().is_empty())
        .collect();
    let last_posted_at = raw.last_posted_at.unwrap_or_else(|| raw.created_at.clone());
    let participants: Vec<TopicParticipant> = raw
        .details
        .map(|d| {
            d.participants
                .into_iter()
                .take(8)
                .map(|p| TopicParticipant {
                    id: p.id,
                    username: p.username,
                    name: clean_optional_str(p.name),
                    avatar_url: resolve_avatar_url(&p.avatar_template, base_url, 64),
                    post_count: p.post_count,
                })
                .collect()
        })
        .unwrap_or_default();
    let participant_count = if raw.participant_count == 0 && !participants.is_empty() {
        participants.len() as u32
    } else {
        raw.participant_count
    };

    Ok(TopicDetailData {
        id: raw.id,
        title: raw.title,
        slug: raw.slug,
        category_id: raw.category_id.unwrap_or(0),
        posts_count: raw.posts_count,
        views: raw.views,
        like_count: raw.like_count,
        participant_count,
        participants,
        created_at: raw.created_at,
        last_posted_at,
        closed: raw.closed,
        archived: raw.archived,
        has_accepted_answer: raw.has_accepted_answer,
        tags,
        stream_post_ids: stream.stream,
        posts,
    })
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

fn convert_raw_post(raw: RawPostItem, base_url: &str) -> TopicPost {
    let like_from_summary = raw
        .actions_summary
        .iter()
        .find(|a| a.id == 2)
        .map(|a| a.count)
        .unwrap_or(0);
    let like_count = raw.like_count.unwrap_or(like_from_summary);
    let avatar_url = resolve_avatar_url(&raw.avatar_template, base_url, 96);

    TopicPost {
        id: raw.id,
        post_number: raw.post_number,
        post_type: raw.post_type,
        username: raw.username,
        name: clean_optional_str(raw.name),
        avatar_url,
        cooked: raw.cooked,
        created_at: raw.created_at,
        updated_at: raw.updated_at,
        like_count,
        reply_count: raw.reply_count,
        reply_to_post_number: raw.reply_to_post_number,
        moderator: raw.moderator,
        admin: raw.admin,
        accepted_answer: raw.accepted_answer,
        read: raw.read,
        ios_device_name: clean_optional_str(raw.ios_device_name),
    }
}

fn resolve_original_poster<'a>(
    posters: &[RawTopicPoster],
    user_map: &'a HashMap<u64, RawTopicUser>,
) -> Option<&'a RawTopicUser> {
    let op = posters
        .iter()
        .find(|p| {
            p.description.contains("Original Poster")
                || p.description.contains("原始发帖人")
        })
        .or_else(|| posters.first())?;
    let uid = op.user_id?;
    user_map.get(&uid)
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
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .trim()
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_site_json_with_mixed_top_tags_icons_and_logos() {
        let json = r#"{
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
                    "uploaded_logo": {"url": "https://cdn.ldstatic.com/logo.png"}
                }
            ],
            "top_tags": ["rust", {"id": 2, "name": "gpui"}]
        }"#;

        let site = parse_site_info_json(json, "https://linux.do").unwrap();
        assert!(site.can_tag_topics);
        assert_eq!(site.categories.len(), 2);
        assert_eq!(site.categories[0].name, "开发调优");
        assert_eq!(site.categories[0].icon.as_deref(), Some("fa-solid fa-code"));
        assert_eq!(
            site.categories[0].uploaded_logo_url.as_deref(),
            Some("https://linux.do/uploads/default/original/1X/dev.png")
        );
        assert_eq!(site.categories[1].icon, None);
        assert_eq!(
            site.categories[1].uploaded_logo_url.as_deref(),
            Some("https://cdn.ldstatic.com/logo.png")
        );
        assert_eq!(site.top_tags, vec!["rust", "gpui"]);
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
        assert_eq!(item.author_name.as_deref(), Some("连思神"));
        assert_eq!(item.last_read_post_number, Some(12));
        assert_eq!(page.topics[1].last_read_post_number, None);
        assert_eq!(
            item.author_avatar_url.as_deref(),
            Some("https://linux.do/user_avatar/linux.do/liansishen/96/1.png")
        );
        assert_eq!(item.tags, vec!["Rust", "GPUI"]);
        assert_eq!(item.excerpt.as_deref(), Some("实测 4K @ 165Hz ..."));
    }

    #[test]
    fn parses_topic_detail_participants_device_and_post_stream() {
        let json = r#"{
            "id": 3282056,
            "title": "测试话题",
            "slug": "test-topic",
            "category_id": 4,
            "posts_count": 30,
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
        assert_eq!(detail.participant_count, 9);
        assert_eq!(detail.participants.len(), 2);
        assert_eq!(detail.participants[0].username, "neo");
        assert_eq!(
            detail.participants[0].avatar_url.as_deref(),
            Some("https://linux.do/user_avatar/linux.do/neo/64/2.png")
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
}
