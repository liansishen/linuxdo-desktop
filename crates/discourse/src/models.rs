//! Discourse 核心领域数据结构定义。

use serde::{Deserialize, Serialize};

/// 频道分类定义。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CategoryDef {
    pub id: u32,
    pub slug: String,
    pub name: String,
    pub color_hex: String,
    pub topic_count: usize,
}

/// 话题回复楼层数据结构。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PostReply {
    pub id: u64,
    pub floor: u32,
    pub author: String,
    pub created_at_utc: String,
    pub markdown_body: String,
}

/// 话题列表条目与详情载体。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TopicSummary {
    pub id: u64,
    pub title: String,
    pub category_id: u32,
    pub tags: Vec<String>,
    pub author: String,
    pub replies_count: u32,
    pub views_count: u32,
    pub unread: bool,
    pub pinned: bool,
    pub last_posted_at_utc: String,
    pub excerpt: String,
    pub markdown_body: String,
    pub initial_replies: Vec<PostReply>,
}
