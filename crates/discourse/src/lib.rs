//! Discourse 数据模型、网络客户端与 Stage 0 本地仿真数据模块。

pub mod api_models;
pub mod cf;
pub mod client;
pub mod cookie_store;
pub mod error;
pub mod message_bus;
pub mod mock;
pub mod models;

pub use api_models::{
    BookmarkEntry, CreatePostOutcome, CurrentUser, GlobalSearchResult, MessageBusEvent,
    NotificationItem, NotificationListData, PostReaction, ReactionToggleResult, SearchPostHit,
    SearchUserHit, SiteCategory, SiteInfo, TopicDetailData, TopicFeedFilter, TopicListItem,
    TopicListPage, TopicParticipant, TopicPost, UserProfile, UserSummaryStats,
    resolve_avatar_url, resolve_site_url,
};
pub use cf::is_cf_challenge;
pub use client::DiscourseClient;
pub use cookie_store::SharedCookieStore;
pub use error::DiscourseError;
pub use message_bus::{MessageBusCommand, MessageBusHandle, spawn_message_bus};
pub use mock::{filter_topics, generate_mock_dataset};
pub use models::{CategoryDef, PostReply, TopicSummary};
