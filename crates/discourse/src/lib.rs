//! Discourse 数据模型、网络客户端与 Stage 0 本地仿真数据模块。

pub mod api_models;
pub mod cf;
pub mod client;
pub mod cookie_store;
pub mod error;
pub mod message_bus;
pub mod mock;
pub mod models;
pub mod scheduler;
pub mod tier3_services;

pub use api_models::{
    BookmarkEntry, ChatChannelItem, ChatMessageItem, ChatMessageUpload, ChatMessagesPage,
    ChatReactionItem, ChatSearchPage, CloudDraftRecord, CloudDraftSingle, ComposerLengthKind,
    ComposerMentionCheckResult, ComposerTagSelection, CreatePostOptions, CreatePostOutcome,
    CurrentUser, DISCOURSE_DEFAULT_MAX_TAG_LENGTH, DEFAULT_FLAG_REASONS, FlagReasonOption,
    FollowingFeedPage, GlobalSearchResult, GroupDirectoryPage, GroupItem, HashtagCandidate,
    MESSAGE_BUS_CURSOR_ESTABLISHED_CHANNEL, MentionCheckGroupInfo, MentionGroupCandidate,
    MentionUserCandidate, MessageBusCursorEstablishedPayload, MessageBusEvent, MyChatChannels,
    NewTagRejectReason, NormalizedNewTagCandidate, NotificationAlertPayload, NotificationItem,
    NotificationListData, PendingPost, PostBoost, PostPoll, PostPollOption, PostReaction,
    PostRevisionDetail, PreloadedHomeSnapshot, PreloadedLoginState, PreloadedSiteConfig,
    PreloadedTopicTrackingState, ReactionToggleResult, ReadonlyPostSnapshot,
    ReadonlyTopicStreamSnapshot, ReplyToUser, RequiredTagGroup, SearchPostHit, SearchUserHit,
    SiteCategory, SiteInfo, SitePostLimits, SiteTopTag, TagSearchItem, TagSearchResult, TopPeriod,
    TopicDetailData, TopicFeedFilter, TopicListItem, TopicListPage, TopicParticipant, TopicPost,
    TopicTimerInfo, TrustLevelMetric, TrustLevelProgress, TrustLevelQuota, TrustLevelVeto,
    UploadResult, UserActionItem, UserBadgeItem, UserCardInfo, UserProfile, UserSummaryStats,
    build_fallback_trust_level_progress, normalize_discourse_new_tag,
    parse_browse_chat_channels_json, parse_chat_message_value, parse_chat_search_json,
    parse_cloud_draft_single_json, parse_cloud_drafts_list_json, parse_composer_mentions_json,
    parse_connect_trust_level_html, parse_create_chat_thread_json, parse_following_feed_json,
    parse_groups_json, parse_hashtags_search_json, parse_mention_search_json,
    parse_message_bus_cursor_established_payload, parse_notification_alert_payload,
    parse_notification_channel_last_notification, parse_notification_channel_recent_read_states,
    parse_pending_posts_json, parse_poll_only_response_json, parse_poll_vote_response_json,
    parse_post_boost_json, parse_post_boost_value, parse_post_replies_json,
    parse_post_revision_json, parse_preloaded_home_html, parse_preloaded_site_config_html,
    parse_readonly_post_json, parse_readonly_topic_stream_json, parse_tag_search_json,
    parse_upload_result_json, parse_user_actions_json, parse_user_badges_json,
    parse_user_card_json, resolve_avatar_url, resolve_composer_min_length, resolve_site_url,
    resolve_topic_title_limits, strip_discourse_quotes, validate_discourse_new_tag,
};
pub use cf::is_cf_challenge;
pub use client::{
    AnonymousMediaFetchOutcome, DiscourseClient, EcoBrowserIdentityOverride, EcoCommitResult,
    EcoIsolatedClient, EcoSingleShotResponse, MediaAuthSnapshot, MediaEntryContext,
    MediaRouteSnapshot, NetworkTransportConfig, RecoveryPersistSettlement, SessionHandoffBundle,
    VerifiedCsrfCommit, is_strict_main_origin_for_auth, normalize_route_template,
    parse_retry_after_secs, sanitize_url_for_log,
};
pub use cookie_store::{
    CookieEvidenceEntry, CookieSetEvidence, ReadOnlyCookieStore, RecordedCookieMutation,
    SharedCookieStore, apply_recorded_cookie_mutations, cookie_matches_https_host,
    cookie_matches_uri, core_auth_cookies_differ, empty_readonly_cookie_store,
    is_core_auth_cookie_name, parse_set_cookie_header_for_uri,
};
pub use error::{DiscourseError, TransportStage};
pub use message_bus::{
    ConfigureAckOutcome, ConfigureAckResponder, MessageBusAuthoritySnapshot, MessageBusCommand,
    MessageBusContextSnapshot, MessageBusDualBaselineSnapshot, MessageBusHandle,
    spawn_message_bus, spawn_message_bus_with_handle,
};
pub use mock::{filter_topics, generate_mock_dataset};
pub use models::{CategoryDef, PostReply, TopicSummary};
pub use scheduler::{
    PhysicalHostSlotGuard, RateLimitConfig, RateLimitScope, RequestPriority, RequestScheduler,
    canonical_host_for_deny_and_scope, is_avatar_media_path,
};
pub use tier3_services::{
    AiChatMessage, AiCompletionRequest, CdkAccountInfo, CdkProjectDetail, CdkReceivedItem,
    DownloadCancelSignal, EcoOAuthPrepared, EcoOwnershipVerdict, EcoReadonlyFetchResult,
    EcoServiceKind, LdStoreCategory, LdStoreProduct, LdStoreProductPage, LdcAccountInfo,
    parse_ai_completion_response, parse_cdk_account_json, parse_cdk_project_json,
    parse_cdk_received_json, parse_connect_oauth_approve_href, parse_eco_oauth_login_url,
    parse_ld_store_categories_json, parse_ld_store_products_json, parse_ldc_account_json,
    parse_ldc_balance_f64, parse_oauth_callback_params, verify_eco_account_ownership,
};
