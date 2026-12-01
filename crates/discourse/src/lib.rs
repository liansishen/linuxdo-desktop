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
    BookmarkEntry, ChatChannelItem, ChatMessageItem, ChatMessagesPage, ChatReactionItem,
    CreatePostOutcome, CurrentUser, GlobalSearchResult, MessageBusEvent, MyChatChannels,
    NotificationItem, NotificationListData, PostReaction, ReactionToggleResult, SearchPostHit,
    SearchUserHit, SiteCategory, SiteInfo, TopicAiSummary, TopicDetailData, TopicFeedFilter,
    TopicListItem, TopicListPage, TopicParticipant, TopicPost, UserProfile, UserSummaryStats,
    parse_chat_message_value, parse_topic_ai_summary_value, resolve_avatar_url, resolve_site_url,
};
pub use cf::is_cf_challenge;
pub use client::DiscourseClient;
pub use cookie_store::SharedCookieStore;
pub use error::DiscourseError;
pub use message_bus::{MessageBusCommand, MessageBusHandle, spawn_message_bus};
pub use mock::{filter_topics, generate_mock_dataset};
pub use models::{CategoryDef, PostReply, TopicSummary};
