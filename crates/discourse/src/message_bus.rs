//! Discourse MessageBus 后台实时推送通道（事件驱动长轮询与指数/限流退避）。

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    pin::pin,
    sync::{Arc, RwLock},
    time::Duration,
};

use futures::{
    channel::mpsc as futures_mpsc,
    future::{Either, select},
};
use tokio::{
    runtime::{Handle as TokioHandle, Runtime},
    sync::mpsc as tokio_mpsc,
};
use tracing::{debug, warn};
use url::Url;

use crate::{
    api_models::{
        MESSAGE_BUS_CURSOR_ESTABLISHED_CHANNEL, MessageBusCursorEstablishedPayload,
        MessageBusEvent, parse_message_bus_cursor_established_payload,
    },
    client::DiscourseClient,
    cookie_store::CookieSetEvidence,
    error::DiscourseError,
};

/// 默认空闲补偿间隔、收到高优推送后快速续轮间隔、仅列表事件续轮间隔、后台轮询间隔、切帖防抖窗口、过盾恢复延迟与退避上下限。
const DEFAULT_POLL_INTERVAL: Duration = Duration::from_secs(15);
const QUICK_NEXT_INTERVAL: Duration = Duration::from_secs(2);
const LIST_ONLY_NEXT_INTERVAL: Duration = Duration::from_secs(12);
const BACKGROUND_POLL_INTERVAL: Duration = Duration::from_secs(60);
const BACKGROUND_QUICK_NEXT_INTERVAL: Duration = Duration::from_secs(5);
const CHANNEL_CHANGE_DEBOUNCE: Duration = Duration::from_millis(600);
const RESUME_AFTER_CF_DELAY: Duration = Duration::from_secs(4);
const MIN_RATE_LIMIT_DELAY: Duration = Duration::from_secs(15);
const MAX_BACKOFF_DELAY: Duration = Duration::from_secs(180);
const NOT_FOUND_DISABLE_COOLDOWN: Duration = Duration::from_secs(1800);

/// 后台 MessageBus 轮询与事件携带的不可变来源站点与账户世代快照。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MessageBusContextSnapshot {
    pub site_origin: String,
    pub user_id: Option<u64>,
    pub session_epoch: u64,
    pub credential_epoch: u64,
}

impl MessageBusContextSnapshot {
    /// 判断本次轮询快照是否与当前活跃上下文完全一致（站点、用户、会话世代与凭据代次均未漂移）。
    pub fn matches_current(&self, current: &Self) -> bool {
        self.site_origin == current.site_origin
            && self.user_id == current.user_id
            && self.session_epoch == current.session_epoch
            && self.credential_epoch == current.credential_epoch
    }
}

/// 配置/安装指令的严格互斥三态回执。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfigureAckOutcome {
    Applied,
    RejectedStaleOrCrossContext,
    DroppedOrSuperseded,
}

#[derive(Default)]
struct AckSlot(Option<tokio::sync::oneshot::Sender<ConfigureAckOutcome>>);

impl Drop for AckSlot {
    fn drop(&mut self) {
        if let Some(tx) = self.0.take() {
            let _ = tx.send(ConfigureAckOutcome::DroppedOrSuperseded);
        }
    }
}

/// 保证至多且严格发出一次互斥 `ConfigureAckOutcome` 回执的克隆安全响应器；若未显式响应而被销毁自动发出 `DroppedOrSuperseded`。
#[derive(Clone, Default)]
pub struct ConfigureAckResponder {
    slot: Arc<std::sync::Mutex<AckSlot>>,
}

impl std::fmt::Debug for ConfigureAckResponder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ConfigureAckResponder")
    }
}

impl ConfigureAckResponder {
    pub fn pair() -> (
        Self,
        tokio::sync::oneshot::Receiver<ConfigureAckOutcome>,
    ) {
        let (tx, rx) = tokio::sync::oneshot::channel();
        (
            Self {
                slot: Arc::new(std::sync::Mutex::new(AckSlot(Some(tx)))),
            },
            rx,
        )
    }

    pub fn respond(&self, outcome: ConfigureAckOutcome) {
        if let Ok(mut g) = self.slot.lock()
            && let Some(tx) = g.0.take()
        {
            let _ = tx.send(outcome);
        }
    }
}

/// 单次终态写锁组合发布的 MessageBus 权威状态快照（消除 `(new_gen, None)` 或半装撕裂）。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MessageBusAuthoritySnapshot {
    pub context: MessageBusContextSnapshot,
    pub transport_gen: u64,
    pub long_polling_base_url: Option<String>,
    pub shared_session_key_present: bool,
    pub awaiting_shared_session_key: bool,
    pub paused_by_cf: bool,
    pub dual_baseline_ready: Option<MessageBusDualBaselineSnapshot>,
}

/// 控制后台 MessageBus 订阅集合的指令。
#[derive(Debug, Clone)]
pub enum MessageBusCommand {
    /// 切换当前登录用户频道（`Some(user_id)` 成对订阅 `/notification/{user_id}` 与 `/notification-alert/{user_id}`，`None` 成对退订）。
    SetUser(Option<u64>),
    /// 切换当前登录用户并显式绑定来源站点与会话世代（严防跨站同 UID 或旧账号延迟推送串台）。
    SetUserWithEpoch {
        user_id: Option<u64>,
        site_origin: String,
        session_epoch: u64,
    },
    /// 切换或续授当前登录用户会话，显式绑定来源站点、会话世代与独立的凭据代次。
    SetUserSession {
        user_id: Option<u64>,
        site_origin: String,
        session_epoch: u64,
        credential_epoch: u64,
    },
    /// 原子首装/切换会话与预加载传输配置（消除 `SetUserSession` 与 `Configure` 之间的半装中间态），并返回互斥三态回执。
    InstallSessionWithPreloadedConfig {
        user_id: Option<u64>,
        site_origin: String,
        session_epoch: u64,
        credential_epoch: u64,
        long_polling_base_url: Option<String>,
        shared_session_key: Option<String>,
        clear_topic_on_identity_change: bool,
        ack: Option<ConfigureAckResponder>,
    },
    /// 绑定异常恢复重启指令（支持按 `expected_old_sid` 幂等防重与显式用户刷新 CF 阻塞门禁）。
    RestartBindingRecovery {
        site_origin: String,
        user_id: Option<u64>,
        session_epoch: u64,
        credential_epoch: u64,
        expected_old_sid: Option<String>,
    },
    /// 切换当前阅读话题频道（`Some(topic_id)` 成对订阅 `/topic/{topic_id}` 与 `/topic/{topic_id}/reactions`，`None` 成对退订）。
    SetTopic(Option<u64>),
    /// 启用或禁用帖子列表实时追踪频道（已登录订阅 `/latest`、`/new`、`/unread`、`/unread/{uid}`；访客仅订阅 `/latest`）。
    SetTopicListTrackingEnabled(bool),
    /// 切换当前活跃 Chat 频道（`Some(channel_id)` 订阅 `/chat/{channel_id}`，`None` 退订）。
    SetChatChannel(Option<u64>),
    /// 切号过渡期间暂停/恢复个人通知频道（`/notification/` 与 `/notification-alert/`）拉取与游标推进。
    SetPausedForAccountSwitch(bool),
    /// 切换或通知窗口是否处于后台模式（隐藏到托盘或失活时暂停当前帖频道并放宽轮询周期，保留列表与通知频道游标累计）。
    SetBackgroundMode(bool),
    /// 过盾或刷新会话后恢复被 CF 挑战暂停的轮询。
    ResumeAfterCf,
    /// 更新 MessageBus 长轮询基础地址与跨域 `shared_session_key`。
    Configure {
        long_polling_base_url: Option<String>,
        shared_session_key: Option<String>,
    },
    /// 带来源站点、用户与会话世代上下文校验地更新 MessageBus 长轮询配置（过期或跨账号/跨站回包直接丢弃）。
    ConfigureWithContext {
        long_polling_base_url: Option<String>,
        shared_session_key: Option<String>,
        site_origin: String,
        user_id: Option<u64>,
        session_epoch: u64,
    },
    /// 带来源站点、用户、会话世代与凭据代次完整上下文校验地更新 MessageBus 长轮询配置（过期或旧凭据回包直接丢弃）。
    ConfigureWithFullContext {
        long_polling_base_url: Option<String>,
        shared_session_key: Option<String>,
        site_origin: String,
        user_id: Option<u64>,
        session_epoch: u64,
        credential_epoch: u64,
    },
    /// 附带互斥三态回执的配置包装命令，纳管所有配置/遗留配置入同一个挂起单权门。
    ConfigureWithAck {
        inner: Box<MessageBusCommand>,
        ack: ConfigureAckResponder,
    },
    /// 切换社区站点时清空全部订阅、轮询光标与退避状态。
    ResetForSiteSwitch,
    /// 切换社区站点上下文：清空全部订阅、轮询光标与退避状态，并原子更新目标站点 origin 与会话世代。
    SwitchSiteContext {
        site_origin: String,
        session_epoch: u64,
    },
    /// 停止后台轮询循环。
    Stop,
}

/// 已确认就绪的双个人通知频道（`/notification/{uid}` 与 `/notification-alert/{uid}`）不可变状态快照，
/// 绑定准确的站点、账号、会话世代、凭据代次与 `transport_gen`，可供上层随时重查重复消费。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MessageBusDualBaselineSnapshot {
    pub site_origin: String,
    pub user_id: u64,
    pub session_epoch: u64,
    pub credential_epoch: u64,
    pub transport_gen: u64,
    pub notification_cursor: i64,
    pub alert_cursor: i64,
}

/// 主线程持有的 MessageBus 控制句柄。
#[derive(Clone)]
pub struct MessageBusHandle {
    cmd_tx: tokio_mpsc::UnboundedSender<MessageBusCommand>,
    dual_baseline_ready: Arc<RwLock<Option<MessageBusDualBaselineSnapshot>>>,
    authority_snapshot: Arc<RwLock<MessageBusAuthoritySnapshot>>,
}

impl MessageBusHandle {
    /// 更新当前已登录用户 ID 以接收通知实时推送。
    pub fn set_user(&self, user_id: Option<u64>) {
        let _ = self.cmd_tx.send(MessageBusCommand::SetUser(user_id));
    }

    /// 更新当前已登录用户 ID，并原子绑定来源站点 origin 与会话世代号。
    pub fn set_user_with_epoch(
        &self,
        user_id: Option<u64>,
        site_origin: impl Into<String>,
        session_epoch: u64,
    ) {
        let _ = self.cmd_tx.send(MessageBusCommand::SetUserWithEpoch {
            user_id,
            site_origin: site_origin.into(),
            session_epoch,
        });
    }

    /// 更新当前已登录用户 ID，并原子绑定来源站点 origin、会话世代与独立的凭据代次。
    pub fn set_user_session(
        &self,
        user_id: Option<u64>,
        site_origin: impl Into<String>,
        session_epoch: u64,
        credential_epoch: u64,
    ) {
        let _ = self.cmd_tx.send(MessageBusCommand::SetUserSession {
            user_id,
            site_origin: site_origin.into(),
            session_epoch,
            credential_epoch,
        });
    }

    /// 更新当前打开阅读的话题 ID 以感知新楼层及点赞回应实时更新。
    pub fn set_topic(&self, topic_id: Option<u64>) {
        let _ = self.cmd_tx.send(MessageBusCommand::SetTopic(topic_id));
    }

    /// 启用或禁用帖子列表实时追踪频道（`/latest`、`/new`、`/unread`、`/unread/{uid}`）。
    pub fn set_topic_list_tracking_enabled(&self, enabled: bool) {
        let _ = self
            .cmd_tx
            .send(MessageBusCommand::SetTopicListTrackingEnabled(enabled));
    }

    /// 更新当前打开的 Chat 频道 ID（仅活跃频道订阅 `/chat/{id}`）。
    pub fn set_chat_channel(&self, channel_id: Option<u64>) {
        let _ = self
            .cmd_tx
            .send(MessageBusCommand::SetChatChannel(channel_id));
    }

    /// 设置切号过渡期是否暂停同步与推进当前账号通知频道游标（避免切号失败回退后丢失期间精准提醒）。
    pub fn set_paused_for_account_switch(&self, paused: bool) {
        let _ = self
            .cmd_tx
            .send(MessageBusCommand::SetPausedForAccountSwitch(paused));
    }

    /// 设置窗口是否处于后台静默模式（后台仅保留通知、聊天与列表追踪频道，暂停当前阅读话题频道并放宽轮询周期）。
    pub fn set_background_mode(&self, background: bool) {
        let _ = self.cmd_tx.send(MessageBusCommand::SetBackgroundMode(background));
    }

    /// WebView2 过盾完成后恢复实时推送。
    pub fn resume_after_cf(&self) {
        let _ = self.cmd_tx.send(MessageBusCommand::ResumeAfterCf);
    }

    /// 同步预加载配置里的跨域长轮询域名与 `shared_session_key`。
    pub fn configure(
        &self,
        long_polling_base_url: Option<String>,
        shared_session_key: Option<String>,
    ) {
        let _ = self.cmd_tx.send(MessageBusCommand::Configure {
            long_polling_base_url,
            shared_session_key,
        });
    }

    /// 带来源站点、用户与会话世代校验地同步预加载长轮询配置；若上下文已过期或跨账号则自动忽略。
    pub fn configure_with_context(
        &self,
        long_polling_base_url: Option<String>,
        shared_session_key: Option<String>,
        site_origin: impl Into<String>,
        user_id: Option<u64>,
        session_epoch: u64,
    ) {
        let _ = self.cmd_tx.send(MessageBusCommand::ConfigureWithContext {
            long_polling_base_url,
            shared_session_key,
            site_origin: site_origin.into(),
            user_id,
            session_epoch,
        });
    }

    /// 带来源站点、用户、会话世代与凭据代次完整校验地同步预加载长轮询配置；若上下文或凭据代次已过期则自动忽略。
    pub fn configure_with_full_context(
        &self,
        long_polling_base_url: Option<String>,
        shared_session_key: Option<String>,
        site_origin: impl Into<String>,
        user_id: Option<u64>,
        session_epoch: u64,
        credential_epoch: u64,
    ) {
        let _ = self.cmd_tx.send(MessageBusCommand::ConfigureWithFullContext {
            long_polling_base_url,
            shared_session_key,
            site_origin: site_origin.into(),
            user_id,
            session_epoch,
            credential_epoch,
        });
    }

    /// 请求重置所有订阅频道、轮询配置与游标，供无重启切换社区站点使用。
    pub fn reset_for_site_switch(&self) {
        let _ = self.cmd_tx.send(MessageBusCommand::ResetForSiteSwitch);
    }

    /// 切换社区站点时重置全部订阅、轮询配置与游标，并原子绑定目标站点 origin 与世代号。
    pub fn switch_site_context(
        &self,
        site_origin: impl Into<String>,
        session_epoch: u64,
    ) {
        let _ = self.cmd_tx.send(MessageBusCommand::SwitchSiteContext {
            site_origin: site_origin.into(),
            session_epoch,
        });
    }

    /// 带回执地原子首装/切换会话与预加载传输配置（消除 `SetUserSession` + `Configure` 半装窗口）。
    #[allow(clippy::too_many_arguments)]
    pub fn install_session_with_preloaded_config(
        &self,
        user_id: Option<u64>,
        site_origin: impl Into<String>,
        session_epoch: u64,
        credential_epoch: u64,
        long_polling_base_url: Option<String>,
        shared_session_key: Option<String>,
        clear_topic_on_identity_change: bool,
    ) -> tokio::sync::oneshot::Receiver<ConfigureAckOutcome> {
        let (ack, rx) = ConfigureAckResponder::pair();
        let _ = self
            .cmd_tx
            .send(MessageBusCommand::InstallSessionWithPreloadedConfig {
                user_id,
                site_origin: site_origin.into(),
                session_epoch,
                credential_epoch,
                long_polling_base_url,
                shared_session_key,
                clear_topic_on_identity_change,
                ack: Some(ack),
            });
        rx
    }

    /// 请求按 `expected_old_sid` 幂等重启或用户显式刷新恢复绑定。
    pub fn restart_binding_recovery(
        &self,
        site_origin: impl Into<String>,
        user_id: Option<u64>,
        session_epoch: u64,
        credential_epoch: u64,
        expected_old_sid: Option<String>,
    ) {
        let _ = self.cmd_tx.send(MessageBusCommand::RestartBindingRecovery {
            site_origin: site_origin.into(),
            user_id,
            session_epoch,
            credential_epoch,
            expected_old_sid,
        });
    }

    /// 带回执同步完整上下文预加载长轮询配置。
    pub fn configure_with_full_context_ack(
        &self,
        long_polling_base_url: Option<String>,
        shared_session_key: Option<String>,
        site_origin: impl Into<String>,
        user_id: Option<u64>,
        session_epoch: u64,
        credential_epoch: u64,
    ) -> tokio::sync::oneshot::Receiver<ConfigureAckOutcome> {
        let (ack, rx) = ConfigureAckResponder::pair();
        let _ = self.cmd_tx.send(MessageBusCommand::ConfigureWithAck {
            inner: Box::new(MessageBusCommand::ConfigureWithFullContext {
                long_polling_base_url,
                shared_session_key,
                site_origin: site_origin.into(),
                user_id,
                session_epoch,
                credential_epoch,
            }),
            ack,
        });
        rx
    }

    /// 带回执验证遗留 `ConfigureWithContext`。
    pub fn configure_with_context_ack(
        &self,
        long_polling_base_url: Option<String>,
        shared_session_key: Option<String>,
        site_origin: impl Into<String>,
        user_id: Option<u64>,
        session_epoch: u64,
    ) -> tokio::sync::oneshot::Receiver<ConfigureAckOutcome> {
        let (ack, rx) = ConfigureAckResponder::pair();
        let _ = self.cmd_tx.send(MessageBusCommand::ConfigureWithAck {
            inner: Box::new(MessageBusCommand::ConfigureWithContext {
                long_polling_base_url,
                shared_session_key,
                site_origin: site_origin.into(),
                user_id,
                session_epoch,
            }),
            ack,
        });
        rx
    }

    /// 读取单次终态写锁发布的权威组合状态快照（绝无 `(new_gen, None)` 撕裂）。
    pub fn authority_snapshot(&self) -> MessageBusAuthoritySnapshot {
        self.authority_snapshot
            .read()
            .map(|g| g.clone())
            .unwrap_or_default()
    }

    /// 查询当前 `transport_gen` 是否已完成双个人通知频道非负基线确认（可重复消费，切换或换 key 即清空重认）。
    pub fn dual_baseline_ready_snapshot(&self) -> Option<MessageBusDualBaselineSnapshot> {
        self.dual_baseline_ready
            .read()
            .ok()
            .and_then(|g| g.clone())
    }

    /// 请求安全退出后台推送循环。
    pub fn stop(&self) {
        let _ = self.cmd_tx.send(MessageBusCommand::Stop);
    }
}

/// 启动后台 MessageBus 推送循环，返回控制句柄及事件接收流。
pub fn spawn_message_bus(
    rt: &Runtime,
    client: DiscourseClient,
) -> (
    MessageBusHandle,
    futures_mpsc::UnboundedReceiver<MessageBusEvent>,
) {
    spawn_message_bus_with_handle(rt.handle(), client)
}

/// 基于借用的 Tokio `Handle` 启动后台 MessageBus 推送循环，避免调用方持有 `Runtime` 所有权。
pub fn spawn_message_bus_with_handle(
    handle: &TokioHandle,
    client: DiscourseClient,
) -> (
    MessageBusHandle,
    futures_mpsc::UnboundedReceiver<MessageBusEvent>,
) {
    let (cmd_tx, cmd_rx) = tokio_mpsc::unbounded_channel();
    let (event_tx, event_rx) = futures_mpsc::unbounded();
    let dual_baseline_ready = Arc::new(RwLock::new(None));
    let authority_snapshot = Arc::new(RwLock::new(MessageBusAuthoritySnapshot {
        context: MessageBusContextSnapshot {
            site_origin: normalize_site_origin(&client.current_origin()),
            ..Default::default()
        },
        ..Default::default()
    }));

    let client_id = generate_client_id();
    handle.spawn(run_loop(
        client_id,
        client,
        cmd_rx,
        event_tx,
        Arc::clone(&dual_baseline_ready),
        Arc::clone(&authority_snapshot),
    ));

    (
        MessageBusHandle {
            cmd_tx,
            dual_baseline_ready,
            authority_snapshot,
        },
        event_rx,
    )
}

fn generate_client_id() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}

/// 根据上一轮轮询状态计算下次请求间隔。
pub fn compute_poll_delay(
    got_data: bool,
    fail_count: u32,
    rate_limit_secs: Option<u64>,
) -> Duration {
    if let Some(secs) = rate_limit_secs {
        return Duration::from_secs(secs).max(MIN_RATE_LIMIT_DELAY);
    }
    if fail_count >= 2 {
        let backoff_secs = DEFAULT_POLL_INTERVAL
            .as_secs()
            .saturating_mul(u64::from(fail_count));
        return Duration::from_secs(backoff_secs).min(MAX_BACKOFF_DELAY);
    }
    if got_data {
        QUICK_NEXT_INTERVAL
    } else {
        DEFAULT_POLL_INTERVAL
    }
}

/// 按本轮事件优先级（高优通知/帖内/聊天 vs 仅列表追踪噪音）与前后台状态计算下次轮询间隔。
pub(crate) fn compute_poll_delay_for_events(
    has_high_priority_data: bool,
    has_list_only_data: bool,
    status_advanced: bool,
    background_mode: bool,
    fail_count: u32,
    rate_limit_secs: Option<u64>,
) -> Duration {
    if let Some(secs) = rate_limit_secs {
        return Duration::from_secs(secs).max(MIN_RATE_LIMIT_DELAY);
    }
    if fail_count >= 2 {
        let backoff_secs = DEFAULT_POLL_INTERVAL
            .as_secs()
            .saturating_mul(u64::from(fail_count));
        return Duration::from_secs(backoff_secs).min(MAX_BACKOFF_DELAY);
    }
    if status_advanced || has_high_priority_data {
        return if background_mode {
            BACKGROUND_QUICK_NEXT_INTERVAL
        } else {
            QUICK_NEXT_INTERVAL
        };
    }
    if has_list_only_data {
        return if background_mode {
            BACKGROUND_POLL_INTERVAL
        } else {
            LIST_ONLY_NEXT_INTERVAL
        };
    }
    if background_mode {
        BACKGROUND_POLL_INTERVAL
    } else {
        DEFAULT_POLL_INTERVAL
    }
}

fn replace_prefixed_channel(
    channels: &mut HashMap<String, i64>,
    prefix: &str,
    next: Option<String>,
) -> bool {
    let already_matches = match &next {
        Some(target) => {
            channels.contains_key(target)
                && channels.keys().filter(|k| k.starts_with(prefix)).count() == 1
        }
        None => !channels.keys().any(|k| k.starts_with(prefix)),
    };
    if already_matches {
        return false;
    }
    channels.retain(|ch, _| !ch.starts_with(prefix));
    if let Some(target) = next {
        channels.insert(target, -1);
    }
    true
}

#[derive(Default, Clone, PartialEq, Eq)]
struct MessageBusRuntimeConfig {
    long_polling_base_url: Option<String>,
    shared_session_key: Option<String>,
    /// 当已配置跨域 `long_polling_base_url` 且切号/换代次清除了旧 `shared_session_key` 时，
    /// 在新的合法 `ConfigureWithContext` 到位或清除跨域基址前，暂停订阅/推进个人通知游标。
    awaiting_shared_session_key: bool,
}

impl std::fmt::Debug for MessageBusRuntimeConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let key_desc = if self.shared_session_key.is_some() {
            "<redacted>"
        } else {
            "<none>"
        };
        f.debug_struct("MessageBusRuntimeConfig")
            .field("long_polling_base_url", &self.long_polling_base_url)
            .field("shared_session_key", &key_desc)
            .field(
                "awaiting_shared_session_key",
                &self.awaiting_shared_session_key,
            )
            .finish()
    }
}

fn digest_to_hex(bytes: [u8; 32]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
struct MessageBusLoopContext {
    site_origin: String,
    user_id: Option<u64>,
    /// 工作区经 `SetUserWithEpoch` / `SetUserSession` / `SwitchSiteContext` 传入的外部会话世代（默认 0，严格原样保存并透传，绝不私自修改）。
    external_session_epoch: u64,
    /// 同站同 UID 下独立的凭据代次（续授或重登录同号时推进，用于退役旧轮询与旧 `shared_session_key`）。
    credential_epoch: u64,
    /// 长轮询传输层配置代数：凡站点/身份/凭据或 `long_polling_base_url`/`shared_session_key` 变更即递增，
    /// 合并游标前严格校验 `poll_ctx.transport_gen == self.context.transport_gen`。
    transport_gen: u64,
    /// 后台轮询循环内部单调自增代次：仅用于判定轮询期间是否收到过站点/用户/凭据控制指令以拦截在途过期回包。
    internal_poll_gen: u64,
    site_epoch: u64,
    user_epoch: u64,
    explicit_origin_managed: bool,
    pending_origin_sync: bool,
}

impl MessageBusLoopContext {
    fn new(initial_origin: &str) -> Self {
        Self {
            site_origin: normalize_site_origin(initial_origin),
            user_id: None,
            external_session_epoch: 0,
            credential_epoch: 0,
            transport_gen: 0,
            internal_poll_gen: 0,
            site_epoch: 0,
            user_epoch: 0,
            explicit_origin_managed: false,
            pending_origin_sync: false,
        }
    }

    fn snapshot(&self) -> MessageBusContextSnapshot {
        MessageBusContextSnapshot {
            site_origin: self.site_origin.clone(),
            user_id: self.user_id,
            session_epoch: self.external_session_epoch,
            credential_epoch: self.credential_epoch,
        }
    }

    fn matches_exact(&self, other: &Self) -> bool {
        self.site_origin == other.site_origin
            && self.user_id == other.user_id
            && self.external_session_epoch == other.external_session_epoch
            && self.credential_epoch == other.credential_epoch
            && self.transport_gen == other.transport_gen
            && self.internal_poll_gen == other.internal_poll_gen
            && self.site_epoch == other.site_epoch
            && self.user_epoch == other.user_epoch
    }
}

fn normalize_site_origin(raw: &str) -> String {
    raw.trim().trim_end_matches('/').to_string()
}

fn normalize_non_empty_trimmed(raw: Option<String>, trim_slash: bool) -> Option<String> {
    raw.map(|s| {
        let trimmed = s.trim();
        if trim_slash {
            trimmed.trim_end_matches('/').to_string()
        } else {
            trimmed.to_string()
        }
    })
    .filter(|s| !s.is_empty())
}

/// 严格判定仅用于双频道个人通知交接（`/__linuxdo_desktop/cursor_established`）的频道。
fn is_handoff_notification_channel(channel: &str) -> bool {
    channel.starts_with("/notification/") || channel.starts_with("/notification-alert/")
}

/// 判定受登录身份、切号过渡暂停、`shared_session_key` 等待及 401 暂退恢复保护约束的认证频道。
fn is_authenticated_account_channel(channel: &str) -> bool {
    is_handoff_notification_channel(channel)
        || channel == "/new"
        || channel == "/unread"
        || channel.starts_with("/unread/")
}

/// 判定属于帖子列表实时追踪范畴的频道。
fn is_topic_list_tracking_channel(channel: &str) -> bool {
    channel == "/latest"
        || channel == "/new"
        || channel == "/unread"
        || channel.starts_with("/unread/")
}

/// 成对维护当前阅读话题的 `/topic/{tid}` 与 `/topic/{tid}/reactions` 频道；
/// 同 `tid` 修复缺失同伴时保留已有成员的非负游标，仅给缺失同伴置 `-1`。
fn update_topic_channels(channels: &mut HashMap<String, i64>, topic_id: Option<u64>) -> bool {
    let mut changed = false;
    let target_pair = topic_id.map(|tid| (format!("/topic/{tid}"), format!("/topic/{tid}/reactions")));
    channels.retain(|ch, _| {
        if !ch.starts_with("/topic/") {
            return true;
        }
        let keep = match &target_pair {
            Some((main_ch, react_ch)) => ch == main_ch || ch == react_ch,
            None => false,
        };
        if !keep {
            changed = true;
        }
        keep
    });
    if let Some((main_ch, react_ch)) = target_pair {
        if let std::collections::hash_map::Entry::Vacant(e) = channels.entry(main_ch) {
            e.insert(-1);
            changed = true;
        }
        if let std::collections::hash_map::Entry::Vacant(e) = channels.entry(react_ch) {
            e.insert(-1);
            changed = true;
        }
    }
    changed
}

/// 按当前站点登录身份原子派生帖子列表追踪频道；同用户续授保留现有非负游标，换身份/关闭时清理。
fn sync_topic_list_tracking_channels(
    channels: &mut HashMap<String, i64>,
    enabled: bool,
    user_id: Option<u64>,
) -> bool {
    let mut targets: Vec<String> = Vec::new();
    if enabled {
        targets.push("/latest".to_string());
        if let Some(uid) = user_id {
            targets.push("/new".to_string());
            targets.push("/unread".to_string());
            targets.push(format!("/unread/{uid}"));
        }
    }
    let mut changed = false;
    channels.retain(|ch, _| {
        if !is_topic_list_tracking_channel(ch) {
            return true;
        }
        let keep = targets.iter().any(|t| t == ch);
        if !keep {
            changed = true;
        }
        keep
    });
    for target in targets {
        if let std::collections::hash_map::Entry::Vacant(e) = channels.entry(target) {
            e.insert(-1);
            changed = true;
        }
    }
    changed
}

fn is_cross_origin_long_polling_base(
    long_polling_base_url: Option<&str>,
    site_origin: &str,
) -> bool {
    let Some(poll_base) = long_polling_base_url
        .map(str::trim)
        .filter(|s| s.starts_with("http://") || s.starts_with("https://"))
    else {
        return false;
    };
    let Ok(poll_url) = Url::parse(poll_base) else {
        return false;
    };
    let normalized_site = normalize_site_origin(site_origin);
    if normalized_site.is_empty() {
        return true;
    }
    let Ok(site_url) = Url::parse(&normalized_site) else {
        return true;
    };
    poll_url.origin() != site_url.origin()
}

fn existing_notification_user_id(channels: &HashMap<String, i64>) -> Option<u64> {
    channels.keys().find_map(|ch| {
        ch.strip_prefix("/notification/")
            .or_else(|| ch.strip_prefix("/notification-alert/"))
            .and_then(|s| s.parse::<u64>().ok())
    })
}

fn update_user_channels(channels: &mut HashMap<String, i64>, user_id: Option<u64>) -> bool {
    let notif_changed = replace_prefixed_channel(
        channels,
        "/notification/",
        user_id.map(|uid| format!("/notification/{uid}")),
    );
    let alert_changed = replace_prefixed_channel(
        channels,
        "/notification-alert/",
        user_id.map(|uid| format!("/notification-alert/{uid}")),
    );
    notif_changed || alert_changed
}

fn apply_command_internal(
    cmd: MessageBusCommand,
    channels: &mut HashMap<String, i64>,
    paused_by_cf: &mut bool,
    stopped: &mut bool,
    runtime_config: &mut MessageBusRuntimeConfig,
) -> bool {
    match cmd {
        MessageBusCommand::SetUser(user_id)
        | MessageBusCommand::SetUserWithEpoch { user_id, .. }
        | MessageBusCommand::SetUserSession { user_id, .. } => {
            let prev_uid = existing_notification_user_id(channels);
            if user_id.is_none() || prev_uid != user_id {
                runtime_config.shared_session_key = None;
            }
            update_user_channels(channels, user_id)
        }
        MessageBusCommand::SetTopic(topic_id) => update_topic_channels(channels, topic_id),
        MessageBusCommand::SetTopicListTrackingEnabled(_) => false,
        MessageBusCommand::SetChatChannel(channel_id) => {
            replace_prefixed_channel(channels, "/chat/", channel_id.map(|cid| format!("/chat/{cid}")))
        }
        MessageBusCommand::SetPausedForAccountSwitch(_) => false,
        MessageBusCommand::SetBackgroundMode(_) => false,
        MessageBusCommand::ResumeAfterCf => {
            if *paused_by_cf {
                *paused_by_cf = false;
                true
            } else {
                false
            }
        }
        MessageBusCommand::Configure {
            long_polling_base_url,
            shared_session_key,
        }
        | MessageBusCommand::ConfigureWithContext {
            long_polling_base_url,
            shared_session_key,
            ..
        }
        | MessageBusCommand::ConfigureWithFullContext {
            long_polling_base_url,
            shared_session_key,
            ..
        } => {
            runtime_config.long_polling_base_url =
                normalize_non_empty_trimmed(long_polling_base_url, true);
            runtime_config.shared_session_key =
                normalize_non_empty_trimmed(shared_session_key, false);
            if runtime_config.long_polling_base_url.is_none()
                || runtime_config.shared_session_key.is_some()
            {
                runtime_config.awaiting_shared_session_key = false;
            }
            false
        }
        MessageBusCommand::InstallSessionWithPreloadedConfig {
            user_id,
            long_polling_base_url,
            shared_session_key,
            clear_topic_on_identity_change,
            ack,
            ..
        } => {
            let prev_uid = existing_notification_user_id(channels);
            if user_id.is_none() || prev_uid != user_id {
                runtime_config.shared_session_key = None;
                if clear_topic_on_identity_change {
                    update_topic_channels(channels, None);
                }
            }
            let ch_changed = update_user_channels(channels, user_id);
            runtime_config.long_polling_base_url =
                normalize_non_empty_trimmed(long_polling_base_url, true);
            runtime_config.shared_session_key =
                normalize_non_empty_trimmed(shared_session_key, false);
            if runtime_config.long_polling_base_url.is_none()
                || runtime_config.shared_session_key.is_some()
            {
                runtime_config.awaiting_shared_session_key = false;
            }
            if let Some(responder) = ack {
                responder.respond(ConfigureAckOutcome::Applied);
            }
            ch_changed
        }
        MessageBusCommand::RestartBindingRecovery { .. } => false,
        MessageBusCommand::ConfigureWithAck { inner, ack } => {
            let changed = apply_command_internal(
                *inner,
                channels,
                paused_by_cf,
                stopped,
                runtime_config,
            );
            ack.respond(ConfigureAckOutcome::Applied);
            changed
        }
        MessageBusCommand::ResetForSiteSwitch
        | MessageBusCommand::SwitchSiteContext { .. } => {
            channels.clear();
            *paused_by_cf = false;
            *runtime_config = MessageBusRuntimeConfig::default();
            true
        }
        MessageBusCommand::Stop => {
            if !*stopped {
                *stopped = true;
                true
            } else {
                false
            }
        }
    }
}

#[cfg(test)]
fn apply_command(
    cmd: MessageBusCommand,
    channels: &mut HashMap<String, i64>,
    paused_by_cf: &mut bool,
    stopped: &mut bool,
) -> bool {
    let mut dummy = MessageBusRuntimeConfig::default();
    apply_command_internal(cmd, channels, paused_by_cf, stopped, &mut dummy)
}

#[cfg(test)]
fn apply_command_with_delay(
    cmd: MessageBusCommand,
    channels: &mut HashMap<String, i64>,
    paused_by_cf: &mut bool,
    stopped: &mut bool,
    wait_until: &mut Option<tokio::time::Instant>,
) {
    let mut dummy = MessageBusRuntimeConfig::default();
    apply_command_with_delay_and_config(
        cmd,
        channels,
        paused_by_cf,
        stopped,
        wait_until,
        &mut dummy,
    );
}

fn apply_command_with_delay_and_config(
    cmd: MessageBusCommand,
    channels: &mut HashMap<String, i64>,
    paused_by_cf: &mut bool,
    stopped: &mut bool,
    wait_until: &mut Option<tokio::time::Instant>,
    runtime_config: &mut MessageBusRuntimeConfig,
) {
    if matches!(
        cmd,
        MessageBusCommand::ResetForSiteSwitch | MessageBusCommand::SwitchSiteContext { .. }
    ) {
        let _ = apply_command_internal(cmd, channels, paused_by_cf, stopped, runtime_config);
        *wait_until = None;
        return;
    }
    let extra_delay = match &cmd {
        MessageBusCommand::ResumeAfterCf => Some(RESUME_AFTER_CF_DELAY),
        MessageBusCommand::SetUser(_)
        | MessageBusCommand::SetUserWithEpoch { .. }
        | MessageBusCommand::SetUserSession { .. }
        | MessageBusCommand::InstallSessionWithPreloadedConfig { .. }
        | MessageBusCommand::SetTopic(_)
        | MessageBusCommand::SetTopicListTrackingEnabled(_)
        | MessageBusCommand::SetChatChannel(_) => Some(CHANNEL_CHANGE_DEBOUNCE),
        MessageBusCommand::Configure { .. }
        | MessageBusCommand::ConfigureWithContext { .. }
        | MessageBusCommand::ConfigureWithFullContext { .. }
        | MessageBusCommand::ConfigureWithAck { .. }
        | MessageBusCommand::RestartBindingRecovery { .. }
        | MessageBusCommand::SetPausedForAccountSwitch(_)
        | MessageBusCommand::SetBackgroundMode(_)
        | MessageBusCommand::Stop
        | MessageBusCommand::ResetForSiteSwitch
        | MessageBusCommand::SwitchSiteContext { .. } => None,
    };
    let changed = apply_command_internal(cmd, channels, paused_by_cf, stopped, runtime_config);
    if !changed {
        return;
    }
    if !*stopped
        && !*paused_by_cf
        && let Some(d) = extra_delay
    {
        let candidate = tokio::time::Instant::now() + d;
        *wait_until = Some(match *wait_until {
            Some(prev) if prev > candidate => prev,
            _ => candidate,
        });
    }
}

fn parse_status_message_id(val: &serde_json::Value) -> Option<i64> {
    val.as_i64()
        .or_else(|| val.as_str().and_then(|s| s.trim().parse::<i64>().ok()))
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct StatusAdvanceFlags {
    any_advanced: bool,
    urgent_advanced: bool,
}

/// 处理一批 MessageBus 轮询事件：更新已订阅频道游标，返回待转发的业务事件与 `/__status` 基线游标推进标记。
pub fn apply_message_bus_events(
    channels: &mut HashMap<String, i64>,
    events: Vec<MessageBusEvent>,
) -> (Vec<MessageBusEvent>, bool) {
    let (forwarded, status_flags, _) =
        apply_message_bus_events_filtered_with_established(channels, events, false);
    (forwarded, status_flags.any_advanced)
}

fn apply_message_bus_events_filtered_with_established(
    channels: &mut HashMap<String, i64>,
    events: Vec<MessageBusEvent>,
    skip_account_notifications: bool,
) -> (Vec<MessageBusEvent>, StatusAdvanceFlags, BTreeMap<String, i64>) {
    apply_message_bus_events_filtered_with_established_and_gens(
        channels,
        events,
        skip_account_notifications,
        None,
    )
}

type ChannelFencePair<'a> = (&'a HashMap<String, u64>, &'a HashMap<String, u64>);

fn apply_message_bus_events_filtered_with_established_and_gens(
    channels: &mut HashMap<String, i64>,
    events: Vec<MessageBusEvent>,
    skip_account_notifications: bool,
    channel_fence: Option<ChannelFencePair<'_>>,
) -> (Vec<MessageBusEvent>, StatusAdvanceFlags, BTreeMap<String, i64>) {
    let mut forwarded = Vec::with_capacity(events.len());
    let mut status_flags = StatusAdvanceFlags::default();
    let mut established_account_cursors = BTreeMap::new();
    let is_channel_gen_valid = |ch: &str| -> bool {
        match channel_fence {
            None => true,
            Some((poll_gens, cur_gens)) => {
                poll_gens.get(ch).is_some() && poll_gens.get(ch) == cur_gens.get(ch)
            }
        }
    };

    for ev in events {
        if ev.channel == "/__status" {
            if let Some(status_map) = ev.data.as_object() {
                for (ch, val) in status_map {
                    if skip_account_notifications && is_authenticated_account_channel(ch) {
                        continue;
                    }
                    if !is_channel_gen_valid(ch) {
                        continue;
                    }
                    if let Some(id) = parse_status_message_id(val)
                        && id >= 0
                        && let Some(cursor) = channels.get_mut(ch)
                        && (*cursor < 0 || id > *cursor)
                    {
                        let was_uninitialized = *cursor < 0;
                        if was_uninitialized && is_handoff_notification_channel(ch) {
                            established_account_cursors.insert(ch.clone(), id);
                        }
                        *cursor = id;
                        status_flags.any_advanced = true;
                        // 列表频道仅首次从 -1 建基线时快速续轮；已初始化后被服务端权限过滤推高的尾包不触发短轮询
                        if was_uninitialized || !is_topic_list_tracking_channel(ch) {
                            status_flags.urgent_advanced = true;
                        }
                    }
                }
            }
            continue;
        }
        if ev.channel.starts_with("/__status") {
            continue;
        }
        if skip_account_notifications && is_authenticated_account_channel(&ev.channel) {
            continue;
        }
        if !is_channel_gen_valid(&ev.channel) {
            continue;
        }
        if channel_fence.is_some() {
            let Some(cursor) = channels.get_mut(&ev.channel) else {
                continue;
            };
            if ev.message_id < 0 || (*cursor >= 0 && ev.message_id <= *cursor) {
                continue;
            }
            *cursor = ev.message_id;
        } else if let Some(cursor) = channels.get_mut(&ev.channel)
            && ev.message_id > *cursor
        {
            *cursor = ev.message_id;
        }
        forwarded.push(ev);
    }

    (forwarded, status_flags, established_account_cursors)
}

/// 在核验轮询发起快照与当前上下文完全一致后，合并频道游标并为待转发事件写入不可变来源快照；
/// 若来源站点、用户或世代号已过时，则直接丢弃过期响应而不污染频道游标或投递给 UI。
///
/// 当 `/__status` 首次将个人通知频道（`/notification/{uid}` 或 `/notification-alert/{uid}`）游标
/// 从 `< 0` 推进到 `>= 0` 时，会合成一条 `/__linuxdo_desktop/cursor_established` 内部事件通知上层执行交接增量补拉。
pub fn apply_message_bus_events_with_context(
    channels: &mut HashMap<String, i64>,
    events: Vec<MessageBusEvent>,
    poll_ctx: &MessageBusContextSnapshot,
    current_ctx: &MessageBusContextSnapshot,
) -> (Vec<MessageBusEvent>, bool) {
    apply_message_bus_events_with_context_filtered(
        channels,
        events,
        poll_ctx,
        current_ctx,
        false,
    )
}

fn apply_message_bus_events_with_context_filtered(
    channels: &mut HashMap<String, i64>,
    events: Vec<MessageBusEvent>,
    poll_ctx: &MessageBusContextSnapshot,
    current_ctx: &MessageBusContextSnapshot,
    skip_account_notifications: bool,
) -> (Vec<MessageBusEvent>, bool) {
    let (forwarded, status_flags) = apply_message_bus_events_with_context_and_gens(
        channels,
        events,
        poll_ctx,
        current_ctx,
        skip_account_notifications,
        None,
    );
    (forwarded, status_flags.any_advanced)
}

fn apply_message_bus_events_with_context_and_gens(
    channels: &mut HashMap<String, i64>,
    events: Vec<MessageBusEvent>,
    poll_ctx: &MessageBusContextSnapshot,
    current_ctx: &MessageBusContextSnapshot,
    skip_account_notifications: bool,
    channel_fence: Option<ChannelFencePair<'_>>,
) -> (Vec<MessageBusEvent>, StatusAdvanceFlags) {
    if !poll_ctx.matches_current(current_ctx) {
        return (Vec::new(), StatusAdvanceFlags::default());
    }
    let (mut forwarded, status_flags, mut established_cursors) =
        apply_message_bus_events_filtered_with_established_and_gens(
            channels,
            events,
            skip_account_notifications,
            channel_fence,
        );
    // A successful poll also confirms reused cursors. Wait for both personal
    // channels so a partial status response cannot close the handoff gap.
    if !skip_account_notifications && poll_ctx.user_id.is_some() {
        let personal: BTreeMap<_, _> = channels.iter()
            .filter(|(ch, _)| is_handoff_notification_channel(ch))
            .map(|(ch, id)| (ch.clone(), *id))
            .collect();
        if personal.len() == 2 && personal.values().all(|id| *id >= 0) {
            established_cursors.extend(personal);
        }
        else {
            established_cursors.clear();
        }
    }
    if !established_cursors.is_empty() {
        let payload = MessageBusCursorEstablishedPayload {
            site_origin: poll_ctx.site_origin.clone(),
            user_id: poll_ctx.user_id,
            session_epoch: poll_ctx.session_epoch,
            credential_epoch: poll_ctx.credential_epoch,
            transport_gen: 0,
            via_inherited_poll_confirm: false,
            cursors: established_cursors,
        };
        if let Ok(data) = serde_json::to_value(payload) {
            forwarded.insert(
                0,
                MessageBusEvent {
                    channel: MESSAGE_BUS_CURSOR_ESTABLISHED_CHANNEL.to_string(),
                    message_id: 0,
                    data,
                    site_origin: poll_ctx.site_origin.clone(),
                    user_id: poll_ctx.user_id,
                    session_epoch: poll_ctx.session_epoch,
                },
            );
        }
    }
    for ev in &mut forwarded {
        ev.site_origin = poll_ctx.site_origin.clone();
        ev.user_id = poll_ctx.user_id;
        ev.session_epoch = poll_ctx.session_epoch;
    }
    (forwarded, status_flags)
}

struct MessageBusLoopState {
    channels: HashMap<String, i64>,
    channel_gens: HashMap<String, u64>,
    next_channel_gen: u64,
    topic_list_tracking_enabled: bool,
    paused_by_cf: bool,
    paused_for_account_switch: bool,
    background_mode: bool,
    stopped: bool,
    wait_until: Option<tokio::time::Instant>,
    runtime_config: MessageBusRuntimeConfig,
    client_id: String,
    seq: u64,
    fail_count: u32,
    consecutive_404: u32,
    context: MessageBusLoopContext,
    has_established_context: bool,
    account_cursors_reported: bool,
    confirmed_transport_gen: Option<u64>,
    dual_baseline_snapshot_cache: Option<MessageBusDualBaselineSnapshot>,
    dual_baseline_ready: Arc<RwLock<Option<MessageBusDualBaselineSnapshot>>>,
    authority_snapshot: Arc<RwLock<MessageBusAuthoritySnapshot>>,
    last_source_core_evidence: Option<CookieSetEvidence>,
    current_binding_sid: Option<String>,
    last_restarted_old_sid: Option<String>,
    /// 同站同 UID 因旧凭据 401 暂退订时保留的非负可信游标 `(site_origin, user_id, {channel -> cursor})`，
    /// 供同 UID 更新 `credential_epoch` 恢复时回填而非退回 `-1`；真正换号/登出/切站即清空。
    suspended_trusted_cursors: Option<(String, u64, HashMap<String, i64>)>,
}

impl MessageBusLoopState {
    #[cfg(test)]
    fn new(client_id: String, initial_origin: &str) -> Self {
        Self::new_with_shared_baseline(client_id, initial_origin, Arc::new(RwLock::new(None)))
    }

    #[cfg_attr(not(test), allow(dead_code))]
    fn new_with_shared_baseline(
        client_id: String,
        initial_origin: &str,
        dual_baseline_ready: Arc<RwLock<Option<MessageBusDualBaselineSnapshot>>>,
    ) -> Self {
        let authority_snapshot = Arc::new(RwLock::new(MessageBusAuthoritySnapshot {
            context: MessageBusContextSnapshot {
                site_origin: normalize_site_origin(initial_origin),
                ..Default::default()
            },
            ..Default::default()
        }));
        Self::new_with_shared_state(
            client_id,
            initial_origin,
            dual_baseline_ready,
            authority_snapshot,
        )
    }

    fn new_with_shared_state(
        client_id: String,
        initial_origin: &str,
        dual_baseline_ready: Arc<RwLock<Option<MessageBusDualBaselineSnapshot>>>,
        authority_snapshot: Arc<RwLock<MessageBusAuthoritySnapshot>>,
    ) -> Self {
        let mut state = Self {
            channels: HashMap::new(),
            channel_gens: HashMap::new(),
            next_channel_gen: 0,
            topic_list_tracking_enabled: false,
            paused_by_cf: false,
            paused_for_account_switch: false,
            background_mode: false,
            stopped: false,
            wait_until: None,
            runtime_config: MessageBusRuntimeConfig::default(),
            client_id,
            seq: 0,
            fail_count: 0,
            consecutive_404: 0,
            context: MessageBusLoopContext::new(initial_origin),
            has_established_context: false,
            account_cursors_reported: false,
            confirmed_transport_gen: None,
            dual_baseline_snapshot_cache: None,
            dual_baseline_ready,
            authority_snapshot,
            last_source_core_evidence: None,
            current_binding_sid: None,
            last_restarted_old_sid: None,
            suspended_trusted_cursors: None,
        };
        state.publish_authority_snapshot();
        state
    }

    fn clear_dual_baseline_ready(&mut self) {
        self.confirmed_transport_gen = None;
        self.account_cursors_reported = false;
        self.dual_baseline_snapshot_cache = None;
        if let Ok(mut guard) = self.dual_baseline_ready.write() {
            *guard = None;
        }
    }

    /// 单次终态写锁组合发布权威状态快照，消除 `(new_gen, None)` 与半装撕裂。
    fn publish_authority_snapshot(&mut self) {
        let snapshot = MessageBusAuthoritySnapshot {
            context: self.context.snapshot(),
            transport_gen: self.context.transport_gen,
            long_polling_base_url: self.runtime_config.long_polling_base_url.clone(),
            shared_session_key_present: self.runtime_config.shared_session_key.is_some(),
            awaiting_shared_session_key: self.runtime_config.awaiting_shared_session_key,
            paused_by_cf: self.paused_by_cf,
            dual_baseline_ready: self.dual_baseline_snapshot_cache.clone(),
        };
        if let Ok(mut ready_guard) = self.dual_baseline_ready.write() {
            *ready_guard = snapshot.dual_baseline_ready.clone();
        }
        if let Ok(mut auth_guard) = self.authority_snapshot.write() {
            *auth_guard = snapshot;
        }
    }

    fn advance_transport_gen(&mut self) {
        self.context.transport_gen = self.context.transport_gen.wrapping_add(1);
        self.clear_dual_baseline_ready();
    }

    fn reset_transport_state(&mut self) {
        self.channels.clear();
        self.channel_gens.clear();
        self.paused_by_cf = false;
        self.paused_for_account_switch = false;
        self.wait_until = None;
        self.runtime_config = MessageBusRuntimeConfig::default();
        self.client_id = generate_client_id();
        self.seq = 0;
        self.fail_count = 0;
        self.consecutive_404 = 0;
        self.suspended_trusted_cursors = None;
        self.last_source_core_evidence = None;
        self.current_binding_sid = None;
        self.last_restarted_old_sid = None;
        self.clear_dual_baseline_ready();
    }

    /// 每次 `self.channels` 变更后对齐频道代次映射（删去的移除、新增或强制重发的递增分配，防止 ABA）。
    fn reconcile_channel_gens_after_diff(
        &mut self,
        prev_keys: &HashSet<String>,
        force_reset_auth_channels: bool,
    ) {
        self.channel_gens
            .retain(|ch, _| self.channels.contains_key(ch));
        for ch in self.channels.keys() {
            let need_new = !prev_keys.contains(ch)
                || !self.channel_gens.contains_key(ch)
                || (force_reset_auth_channels && is_authenticated_account_channel(ch));
            if need_new {
                self.next_channel_gen = self.next_channel_gen.wrapping_add(1).max(1);
                self.channel_gens.insert(ch.clone(), self.next_channel_gen);
            }
        }
    }

    fn snapshot_poll_channel_gens(&self, snapshot: &[(String, i64)]) -> HashMap<String, u64> {
        let mut out = HashMap::with_capacity(snapshot.len());
        for (ch, _) in snapshot {
            if let Some(g) = self.channel_gens.get(ch) {
                out.insert(ch.clone(), *g);
            }
        }
        out
    }

    fn should_suspend_account_notifications(&self) -> bool {
        self.paused_for_account_switch || self.runtime_config.awaiting_shared_session_key
    }

    fn sync_awaiting_shared_session_key_on_user_change(&mut self, cleared_or_switched: bool) {
        if self.context.user_id.is_none() {
            self.runtime_config.awaiting_shared_session_key = false;
            return;
        }
        if cleared_or_switched {
            let cross_origin = is_cross_origin_long_polling_base(
                self.runtime_config.long_polling_base_url.as_deref(),
                &self.context.site_origin,
            );
            self.runtime_config.awaiting_shared_session_key =
                cross_origin && self.runtime_config.shared_session_key.is_none();
        }
    }

    fn refresh_awaiting_shared_session_key_after_configure(&mut self, was_awaiting: bool) {
        let cross_origin = is_cross_origin_long_polling_base(
            self.runtime_config.long_polling_base_url.as_deref(),
            &self.context.site_origin,
        );
        let awaiting = cross_origin
            && self.context.user_id.is_some()
            && self.runtime_config.shared_session_key.is_none();
        self.runtime_config.awaiting_shared_session_key = awaiting;
        if was_awaiting && !awaiting && self.fail_count == 0 && self.consecutive_404 == 0 {
            self.wait_until = None;
        }
    }

    fn active_poll_channels(&self) -> Vec<(String, i64)> {
        let suspend_account = self.should_suspend_account_notifications();
        self.channels
            .iter()
            .filter(|(ch, _)| {
                (!suspend_account || !is_authenticated_account_channel(ch))
                    && (!self.background_mode || !ch.starts_with("/topic/"))
            })
            .map(|(k, v)| (k.clone(), *v))
            .collect()
    }

    fn sync_origin_if_needed(&mut self, client_origin: Option<&str>) {
        if self.context.explicit_origin_managed {
            return;
        }
        let Some(raw_origin) = client_origin else {
            return;
        };
        let normalized = normalize_site_origin(raw_origin);
        if normalized.is_empty() {
            return;
        }
        if self.context.pending_origin_sync {
            if normalized != self.context.site_origin {
                self.context.site_origin = normalized;
            }
            self.context.pending_origin_sync = false;
            return;
        }
        if normalized != self.context.site_origin {
            self.context.site_origin = normalized;
            self.context.site_epoch = self.context.site_epoch.wrapping_add(1);
            self.context.user_epoch = self.context.user_epoch.wrapping_add(1);
            self.context.credential_epoch = 0;
            self.context.internal_poll_gen = self.context.internal_poll_gen.wrapping_add(1);
            self.reset_transport_state();
            self.advance_transport_gen();
        }
    }

    fn apply_user_session_command(
        &mut self,
        user_id: Option<u64>,
        site_origin: String,
        session_epoch: u64,
        credential_epoch: u64,
    ) {
        let next_origin = normalize_site_origin(&site_origin);
        let origin_changed = !next_origin.is_empty() && next_origin != self.context.site_origin;
        if origin_changed {
            self.reset_transport_state();
            self.context.site_origin = next_origin.clone();
            self.context.site_epoch = self.context.site_epoch.wrapping_add(1);
        }
        if !next_origin.is_empty() {
            self.context.explicit_origin_managed = true;
            self.context.pending_origin_sync = false;
        }
        self.context.internal_poll_gen = self.context.internal_poll_gen.wrapping_add(1);

        let identity_changed = origin_changed || user_id != self.context.user_id;
        let epoch_changed = session_epoch != self.context.external_session_epoch
            || credential_epoch != self.context.credential_epoch;
        let any_changed = identity_changed || epoch_changed;

        if user_id.is_none() || any_changed {
            self.advance_transport_gen();
        } else {
            self.account_cursors_reported = false;
        }

        if identity_changed || user_id.is_none() || epoch_changed {
            self.last_source_core_evidence = None;
            self.current_binding_sid = None;
            self.last_restarted_old_sid = None;
        }
        if identity_changed || user_id.is_none() {
            self.suspended_trusted_cursors = None;
        }
        if user_id.is_none() || any_changed {
            self.runtime_config.shared_session_key = None;
            self.fail_count = 0;
            self.consecutive_404 = 0;
            self.wait_until = None;
            self.context.user_id = user_id;
            self.context.user_epoch = self.context.user_epoch.wrapping_add(1);
        }
        self.context.external_session_epoch = session_epoch;
        self.context.credential_epoch = credential_epoch;
        self.sync_awaiting_shared_session_key_on_user_change(user_id.is_none() || any_changed);

        let prev_keys: HashSet<String> = self.channels.keys().cloned().collect();
        apply_command_with_delay_and_config(
            MessageBusCommand::SetUserSession {
                user_id,
                site_origin: next_origin,
                session_epoch,
                credential_epoch,
            },
            &mut self.channels,
            &mut self.paused_by_cf,
            &mut self.stopped,
            &mut self.wait_until,
            &mut self.runtime_config,
        );
        let _ = sync_topic_list_tracking_channels(
            &mut self.channels,
            self.topic_list_tracking_enabled,
            user_id,
        );

        // 若此前同站同 UID 因旧凭据 401 暂退订过个人/列表认证频道，此处从暂存非负可信游标恢复，避免退回 -1
        if !identity_changed
            && let Some(uid) = user_id
            && let Some((saved_origin, saved_uid, saved_cursors)) =
                self.suspended_trusted_cursors.take()
            && saved_origin == self.context.site_origin
            && saved_uid == uid
        {
            for (ch, saved_cursor) in saved_cursors {
                if saved_cursor >= 0
                    && let Some(cur) = self.channels.get_mut(&ch)
                    && *cur < saved_cursor
                {
                    *cur = saved_cursor;
                }
            }
        }
        self.reconcile_channel_gens_after_diff(&prev_keys, identity_changed || user_id.is_none());
    }

    #[allow(clippy::too_many_arguments)]
    fn apply_configure_via_pending_gate_inner(
        &mut self,
        long_polling_base_url: Option<String>,
        shared_session_key: Option<String>,
        explicit_context: Option<(String, Option<u64>, u64, u64)>,
        allow_same_context_credential_zero: bool,
        client_origin: Option<&str>,
    ) -> ConfigureAckOutcome {
        self.sync_origin_if_needed(client_origin);
        match explicit_context {
            None => {
                // 遗留无上下文 Configure：一旦已建立上下文、处于挂起门或 credential_epoch > 0，一律严格拒收
                let reject_legacy = self.has_established_context
                    || self.runtime_config.awaiting_shared_session_key
                    || self.context.credential_epoch > 0
                    || self.context.user_id.is_some()
                    || self.context.external_session_epoch > 0
                    || self.context.site_epoch > 0
                    || self.context.user_epoch > 0;
                if reject_legacy {
                    debug!("拒收已建立上下文或挂起门期间的遗留无上下文 Configure 指令");
                    return ConfigureAckOutcome::RejectedStaleOrCrossContext;
                }
            }
            Some((site_origin, user_id, session_epoch, credential_epoch)) => {
                if !allow_same_context_credential_zero && self.context.credential_epoch > 0 {
                    debug!(
                        current_credential_epoch = self.context.credential_epoch,
                        "拒收隐含 credential_epoch=0 的遗留 ConfigureWithContext 指令"
                    );
                    return ConfigureAckOutcome::RejectedStaleOrCrossContext;
                }
                let expected_ctx = MessageBusContextSnapshot {
                    site_origin: normalize_site_origin(&site_origin),
                    user_id,
                    session_epoch,
                    credential_epoch,
                };
                let current_ctx = self.context.snapshot();
                if !expected_ctx.matches_current(&current_ctx) {
                    debug!(
                        config_origin = %expected_ctx.site_origin,
                        current_origin = %current_ctx.site_origin,
                        config_user_id = ?expected_ctx.user_id,
                        current_user_id = ?current_ctx.user_id,
                        config_session_epoch = expected_ctx.session_epoch,
                        current_session_epoch = current_ctx.session_epoch,
                        config_credential_epoch = expected_ctx.credential_epoch,
                        current_credential_epoch = current_ctx.credential_epoch,
                        "丢弃过期、跨上下文或旧凭据代次的 MessageBus Configure 配置回填"
                    );
                    return ConfigureAckOutcome::RejectedStaleOrCrossContext;
                }
            }
        }

        let was_awaiting = self.runtime_config.awaiting_shared_session_key;
        let prev_transport = (
            self.runtime_config.long_polling_base_url.clone(),
            self.runtime_config.shared_session_key.clone(),
        );
        let current_ctx = self.context.snapshot();
        apply_command_with_delay_and_config(
            MessageBusCommand::ConfigureWithFullContext {
                long_polling_base_url,
                shared_session_key,
                site_origin: current_ctx.site_origin,
                user_id: current_ctx.user_id,
                session_epoch: current_ctx.session_epoch,
                credential_epoch: current_ctx.credential_epoch,
            },
            &mut self.channels,
            &mut self.paused_by_cf,
            &mut self.stopped,
            &mut self.wait_until,
            &mut self.runtime_config,
        );
        let next_transport = (
            self.runtime_config.long_polling_base_url.clone(),
            self.runtime_config.shared_session_key.clone(),
        );
        if next_transport != prev_transport {
            self.advance_transport_gen();
        }
        self.refresh_awaiting_shared_session_key_after_configure(was_awaiting);
        ConfigureAckOutcome::Applied
    }

    fn apply_configure_command_through_gate(
        &mut self,
        cmd: MessageBusCommand,
        client_origin: Option<&str>,
    ) -> Option<ConfigureAckOutcome> {
        match cmd {
            MessageBusCommand::Configure {
                long_polling_base_url,
                shared_session_key,
            } => Some(self.apply_configure_via_pending_gate_inner(
                long_polling_base_url,
                shared_session_key,
                None,
                true,
                client_origin,
            )),
            MessageBusCommand::ConfigureWithContext {
                long_polling_base_url,
                shared_session_key,
                site_origin,
                user_id,
                session_epoch,
            } => Some(self.apply_configure_via_pending_gate_inner(
                long_polling_base_url,
                shared_session_key,
                Some((site_origin, user_id, session_epoch, 0)),
                false,
                client_origin,
            )),
            MessageBusCommand::ConfigureWithFullContext {
                long_polling_base_url,
                shared_session_key,
                site_origin,
                user_id,
                session_epoch,
                credential_epoch,
            } => Some(self.apply_configure_via_pending_gate_inner(
                long_polling_base_url,
                shared_session_key,
                Some((site_origin, user_id, session_epoch, credential_epoch)),
                true,
                client_origin,
            )),
            other => {
                self.dispatch_command_inner(other, client_origin);
                None
            }
        }
    }

    fn perform_binding_restart(&mut self, record_old_sid: Option<String>) {
        if let Some(old_sid) = record_old_sid {
            self.last_restarted_old_sid = Some(old_sid);
        }
        self.client_id = generate_client_id();
        self.seq = 0;
        self.fail_count = 0;
        self.consecutive_404 = 0;
        self.wait_until = None;
        self.context.internal_poll_gen = self.context.internal_poll_gen.wrapping_add(1);
        self.advance_transport_gen();
        if self.runtime_config.shared_session_key.is_none()
            && !is_cross_origin_long_polling_base(
                self.runtime_config.long_polling_base_url.as_deref(),
                &self.context.site_origin,
            )
        {
            self.runtime_config.awaiting_shared_session_key = false;
        }
        let empty_prev = HashSet::new();
        self.reconcile_channel_gens_after_diff(&empty_prev, true);
    }

    fn dispatch_command(&mut self, cmd: MessageBusCommand, client_origin: Option<&str>) {
        self.dispatch_command_inner(cmd, client_origin);
        self.publish_authority_snapshot();
    }

    fn dispatch_command_inner(&mut self, cmd: MessageBusCommand, client_origin: Option<&str>) {
        match cmd {
            MessageBusCommand::ResetForSiteSwitch => {
                apply_command_with_delay_and_config(
                    MessageBusCommand::ResetForSiteSwitch,
                    &mut self.channels,
                    &mut self.paused_by_cf,
                    &mut self.stopped,
                    &mut self.wait_until,
                    &mut self.runtime_config,
                );
                self.channel_gens.clear();
                self.paused_for_account_switch = false;
                self.suspended_trusted_cursors = None;
                self.last_source_core_evidence = None;
                self.current_binding_sid = None;
                self.last_restarted_old_sid = None;
                self.has_established_context = false;
                self.client_id = generate_client_id();
                self.seq = 0;
                self.fail_count = 0;
                self.consecutive_404 = 0;
                self.context.user_id = None;
                self.context.credential_epoch = 0;
                self.context.site_epoch = self.context.site_epoch.wrapping_add(1);
                self.context.user_epoch = self.context.user_epoch.wrapping_add(1);
                self.context.internal_poll_gen = self.context.internal_poll_gen.wrapping_add(1);
                self.context.explicit_origin_managed = false;
                self.context.pending_origin_sync = true;
                self.advance_transport_gen();
            }
            MessageBusCommand::SwitchSiteContext {
                site_origin,
                session_epoch,
            } => {
                let next_origin = normalize_site_origin(&site_origin);
                apply_command_with_delay_and_config(
                    MessageBusCommand::SwitchSiteContext {
                        site_origin: next_origin.clone(),
                        session_epoch,
                    },
                    &mut self.channels,
                    &mut self.paused_by_cf,
                    &mut self.stopped,
                    &mut self.wait_until,
                    &mut self.runtime_config,
                );
                self.channel_gens.clear();
                self.paused_for_account_switch = false;
                self.suspended_trusted_cursors = None;
                self.last_source_core_evidence = None;
                self.current_binding_sid = None;
                self.last_restarted_old_sid = None;
                self.has_established_context = true;
                self.client_id = generate_client_id();
                self.seq = 0;
                self.fail_count = 0;
                self.consecutive_404 = 0;
                if !next_origin.is_empty() {
                    self.context.site_origin = next_origin;
                    self.context.explicit_origin_managed = true;
                    self.context.pending_origin_sync = false;
                } else {
                    self.context.explicit_origin_managed = false;
                    self.context.pending_origin_sync = true;
                }
                self.context.user_id = None;
                self.context.credential_epoch = 0;
                self.context.site_epoch = self.context.site_epoch.wrapping_add(1);
                self.context.user_epoch = self.context.user_epoch.wrapping_add(1);
                self.context.internal_poll_gen = self.context.internal_poll_gen.wrapping_add(1);
                self.context.external_session_epoch = session_epoch;
                self.advance_transport_gen();
            }
            MessageBusCommand::SetUserWithEpoch {
                user_id,
                site_origin,
                session_epoch,
            } => {
                self.has_established_context = true;
                self.apply_user_session_command(user_id, site_origin, session_epoch, 0);
            }
            MessageBusCommand::SetUserSession {
                user_id,
                site_origin,
                session_epoch,
                credential_epoch,
            } => {
                self.has_established_context = true;
                self.apply_user_session_command(
                    user_id,
                    site_origin,
                    session_epoch,
                    credential_epoch,
                );
            }
            MessageBusCommand::InstallSessionWithPreloadedConfig {
                user_id,
                site_origin,
                session_epoch,
                credential_epoch,
                long_polling_base_url,
                shared_session_key,
                clear_topic_on_identity_change,
                ack,
            } => {
                let next_origin = normalize_site_origin(&site_origin);
                let origin_will_change =
                    !next_origin.is_empty() && next_origin != self.context.site_origin;
                let identity_will_change = origin_will_change || user_id != self.context.user_id;
                self.has_established_context = true;
                self.apply_user_session_command(
                    user_id,
                    next_origin,
                    session_epoch,
                    credential_epoch,
                );
                if clear_topic_on_identity_change && identity_will_change {
                    let prev_keys: HashSet<String> = self.channels.keys().cloned().collect();
                    update_topic_channels(&mut self.channels, None);
                    self.reconcile_channel_gens_after_diff(&prev_keys, false);
                }
                let effective_origin = self.context.site_origin.clone();
                let outcome = self.apply_configure_via_pending_gate_inner(
                    long_polling_base_url,
                    shared_session_key,
                    Some((
                        effective_origin,
                        user_id,
                        session_epoch,
                        credential_epoch,
                    )),
                    true,
                    client_origin,
                );
                if let Some(responder) = ack {
                    responder.respond(outcome);
                }
            }
            MessageBusCommand::RestartBindingRecovery {
                site_origin,
                user_id,
                session_epoch,
                credential_epoch,
                expected_old_sid,
            } => {
                self.sync_origin_if_needed(client_origin);
                let expected_ctx = MessageBusContextSnapshot {
                    site_origin: normalize_site_origin(&site_origin),
                    user_id,
                    session_epoch,
                    credential_epoch,
                };
                if !expected_ctx.matches_current(&self.context.snapshot()) {
                    debug!("忽略上下文失配的 MessageBus RestartBindingRecovery 指令");
                    return;
                }
                if self.paused_by_cf {
                    debug!("MessageBus 处于 CF 挑战暂停态，RestartBindingRecovery 保持停发等待过盾");
                    return;
                }
                match expected_old_sid
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                {
                    Some(old_sid) => {
                        if self.last_restarted_old_sid.as_deref() == Some(old_sid.as_str()) {
                            debug!(
                                old_sid = %old_sid,
                                "RestartBindingRecovery 已针对该旧 SID 重启过，幂等跳过"
                            );
                            return;
                        }
                        if self.current_binding_sid.as_deref() != Some(old_sid.as_str()) {
                            debug!(
                                expected_old_sid = %old_sid,
                                current_binding_sid = ?self.current_binding_sid,
                                "RestartBindingRecovery 的 expected_old_sid 与当前绑定 SID 不符，拒绝过时恢复"
                            );
                            return;
                        }
                        self.perform_binding_restart(Some(old_sid));
                    }
                    None => {
                        self.perform_binding_restart(None);
                    }
                }
            }
            MessageBusCommand::SetUser(user_id) => {
                self.sync_origin_if_needed(client_origin);
                self.context.internal_poll_gen = self.context.internal_poll_gen.wrapping_add(1);
                let user_changed = user_id != self.context.user_id;
                if user_id.is_none() || user_changed {
                    self.runtime_config.shared_session_key = None;
                    self.suspended_trusted_cursors = None;
                    self.last_source_core_evidence = None;
                    self.current_binding_sid = None;
                    self.last_restarted_old_sid = None;
                }
                if user_changed {
                    self.context.user_id = user_id;
                    self.context.user_epoch = self.context.user_epoch.wrapping_add(1);
                }
                if user_id.is_none() || user_changed {
                    self.advance_transport_gen();
                }
                self.sync_awaiting_shared_session_key_on_user_change(
                    user_id.is_none() || user_changed,
                );
                let prev_keys: HashSet<String> = self.channels.keys().cloned().collect();
                apply_command_with_delay_and_config(
                    MessageBusCommand::SetUser(user_id),
                    &mut self.channels,
                    &mut self.paused_by_cf,
                    &mut self.stopped,
                    &mut self.wait_until,
                    &mut self.runtime_config,
                );
                let _ = sync_topic_list_tracking_channels(
                    &mut self.channels,
                    self.topic_list_tracking_enabled,
                    user_id,
                );
                self.reconcile_channel_gens_after_diff(&prev_keys, user_changed || user_id.is_none());
            }
            MessageBusCommand::SetTopicListTrackingEnabled(enabled) => {
                self.sync_origin_if_needed(client_origin);
                self.topic_list_tracking_enabled = enabled;
                let prev_keys: HashSet<String> = self.channels.keys().cloned().collect();
                let changed = sync_topic_list_tracking_channels(
                    &mut self.channels,
                    enabled,
                    self.context.user_id,
                );
                self.reconcile_channel_gens_after_diff(&prev_keys, false);
                if changed && !self.stopped && !self.paused_by_cf {
                    let candidate = tokio::time::Instant::now() + CHANNEL_CHANGE_DEBOUNCE;
                    self.wait_until = Some(match self.wait_until {
                        Some(prev) if prev > candidate => prev,
                        _ => candidate,
                    });
                }
            }
            MessageBusCommand::SetPausedForAccountSwitch(paused) => {
                self.sync_origin_if_needed(client_origin);
                if self.paused_for_account_switch != paused {
                    self.paused_for_account_switch = paused;
                    if !paused && self.fail_count == 0 && self.consecutive_404 == 0 {
                        self.wait_until = None;
                    }
                }
            }
            MessageBusCommand::SetBackgroundMode(next_bg) => {
                self.sync_origin_if_needed(client_origin);
                if self.background_mode == next_bg {
                    return;
                }
                self.background_mode = next_bg;
                debug!(background = next_bg, "切换 MessageBus 前后台轮询模式");
                if !next_bg
                    && !self.stopped
                    && !self.paused_by_cf
                    && self.fail_count == 0
                    && self.consecutive_404 == 0
                {
                    let candidate = tokio::time::Instant::now() + CHANNEL_CHANGE_DEBOUNCE;
                    self.wait_until = Some(match self.wait_until {
                        Some(prev) if prev < candidate => prev,
                        _ => candidate,
                    });
                }
            }
            cfg_cmd @ (MessageBusCommand::Configure { .. }
            | MessageBusCommand::ConfigureWithContext { .. }
            | MessageBusCommand::ConfigureWithFullContext { .. }) => {
                let _ = self.apply_configure_command_through_gate(cfg_cmd, client_origin);
            }
            MessageBusCommand::ConfigureWithAck { inner, ack } => {
                let outcome = self
                    .apply_configure_command_through_gate(*inner, client_origin)
                    .unwrap_or(ConfigureAckOutcome::RejectedStaleOrCrossContext);
                ack.respond(outcome);
            }
            other => {
                self.sync_origin_if_needed(client_origin);
                let prev_keys: HashSet<String> = self.channels.keys().cloned().collect();
                apply_command_with_delay_and_config(
                    other,
                    &mut self.channels,
                    &mut self.paused_by_cf,
                    &mut self.stopped,
                    &mut self.wait_until,
                    &mut self.runtime_config,
                );
                self.reconcile_channel_gens_after_diff(&prev_keys, false);
            }
        }
    }

    #[cfg(test)]
    fn process_poll_outcome_if_current(
        &mut self,
        outcome: Result<Vec<MessageBusEvent>, DiscourseError>,
        poll_ctx: &MessageBusLoopContext,
        event_tx: &futures_mpsc::UnboundedSender<MessageBusEvent>,
    ) -> Option<Duration> {
        let cur_gens = self.channel_gens.clone();
        self.process_poll_outcome_with_gens(outcome, poll_ctx, Some(&cur_gens), event_tx)
    }

    fn record_poll_cookie_evidence(
        &mut self,
        poll_ctx: &MessageBusLoopContext,
        send_ev: CookieSetEvidence,
        set_ev: CookieSetEvidence,
    ) {
        if !poll_ctx.matches_exact(&self.context) {
            return;
        }
        let next_evidence = if !set_ev.entries.is_empty() {
            Some(set_ev)
        } else if !send_ev.entries.is_empty() || send_ev.core_auth_version_after > 0 {
            Some(send_ev)
        } else {
            None
        };
        let Some(next) = next_evidence else {
            return;
        };
        let monotonic_ok = self
            .last_source_core_evidence
            .as_ref()
            .is_none_or(|prev| prev.core_auth_version_after <= next.core_auth_version_after);
        if monotonic_ok {
            if let Some(sid_bytes) = next.forum_session_digest() {
                self.current_binding_sid = Some(digest_to_hex(sid_bytes));
            }
            self.last_source_core_evidence = Some(next);
        }
    }

    fn process_poll_outcome_with_gens(
        &mut self,
        outcome: Result<Vec<MessageBusEvent>, DiscourseError>,
        poll_ctx: &MessageBusLoopContext,
        poll_channel_gens: Option<&HashMap<String, u64>>,
        event_tx: &futures_mpsc::UnboundedSender<MessageBusEvent>,
    ) -> Option<Duration> {
        let next_delay = self.process_poll_outcome_with_gens_inner(
            outcome,
            poll_ctx,
            poll_channel_gens,
            event_tx,
        );
        self.publish_authority_snapshot();
        next_delay
    }

    fn process_poll_outcome_with_gens_inner(
        &mut self,
        outcome: Result<Vec<MessageBusEvent>, DiscourseError>,
        poll_ctx: &MessageBusLoopContext,
        poll_channel_gens: Option<&HashMap<String, u64>>,
        event_tx: &futures_mpsc::UnboundedSender<MessageBusEvent>,
    ) -> Option<Duration> {
        if !poll_ctx.matches_exact(&self.context) {
            debug!(
                poll_origin = %poll_ctx.site_origin,
                current_origin = %self.context.site_origin,
                poll_user_id = ?poll_ctx.user_id,
                current_user_id = ?self.context.user_id,
                poll_external_session_epoch = poll_ctx.external_session_epoch,
                current_external_session_epoch = self.context.external_session_epoch,
                poll_internal_poll_gen = poll_ctx.internal_poll_gen,
                current_internal_poll_gen = self.context.internal_poll_gen,
                poll_site_epoch = poll_ctx.site_epoch,
                current_site_epoch = self.context.site_epoch,
                poll_user_epoch = poll_ctx.user_epoch,
                current_user_epoch = self.context.user_epoch,
                "丢弃切站/切号前发出的过期 MessageBus 轮询响应"
            );
            return None;
        }

        let poll_snapshot = poll_ctx.snapshot();
        let current_snapshot = self.context.snapshot();
        let cur_gens_snapshot = self.channel_gens.clone();
        let channel_fence = poll_channel_gens.map(|pg| (pg, &cur_gens_snapshot));
        match outcome {
            Ok(events) => {
                self.fail_count = 0;
                self.consecutive_404 = 0;
                let suspend_account = self.should_suspend_account_notifications();
                let had_non_negative_pair_before = if let Some(uid) = self.context.user_id {
                    self.channels
                        .get(&format!("/notification/{uid}"))
                        .is_some_and(|c| *c >= 0)
                        && self
                            .channels
                            .get(&format!("/notification-alert/{uid}"))
                            .is_some_and(|c| *c >= 0)
                } else {
                    false
                };
                let (mut forwarded, status_flags) = apply_message_bus_events_with_context_and_gens(
                    &mut self.channels,
                    events,
                    &poll_snapshot,
                    &current_snapshot,
                    suspend_account,
                    channel_fence,
                );

                let ready_cursors = if !suspend_account
                    && let Some(uid) = self.context.user_id
                {
                    let n_key = format!("/notification/{uid}");
                    let a_key = format!("/notification-alert/{uid}");
                    match (self.channels.get(&n_key).copied(), self.channels.get(&a_key).copied()) {
                        (Some(nc), Some(ac)) if nc >= 0 && ac >= 0 => Some((uid, n_key, nc, a_key, ac)),
                        _ => None,
                    }
                } else {
                    None
                };

                if let Some((uid, n_key, nc, a_key, ac)) = ready_cursors {
                    let baseline_snapshot = MessageBusDualBaselineSnapshot {
                        site_origin: poll_snapshot.site_origin.clone(),
                        user_id: uid,
                        session_epoch: poll_snapshot.session_epoch,
                        credential_epoch: poll_snapshot.credential_epoch,
                        transport_gen: poll_ctx.transport_gen,
                        notification_cursor: nc,
                        alert_cursor: ac,
                    };
                    self.dual_baseline_snapshot_cache = Some(baseline_snapshot.clone());
                    if let Ok(mut guard) = self.dual_baseline_ready.write() {
                        *guard = Some(baseline_snapshot);
                    }

                    if self.confirmed_transport_gen == Some(poll_ctx.transport_gen) {
                        forwarded.retain(|event| event.channel != MESSAGE_BUS_CURSOR_ESTABLISHED_CHANNEL);
                    } else {
                        self.confirmed_transport_gen = Some(poll_ctx.transport_gen);
                        self.account_cursors_reported = true;
                        let via_inherited = had_non_negative_pair_before && !status_flags.any_advanced;
                        let mut updated = false;
                        for ev in &mut forwarded {
                            if ev.channel == MESSAGE_BUS_CURSOR_ESTABLISHED_CHANNEL {
                                if let Ok(mut payload) =
                                    parse_message_bus_cursor_established_payload(&ev.data)
                                {
                                    payload.transport_gen = poll_ctx.transport_gen;
                                    payload.via_inherited_poll_confirm = via_inherited;
                                    if let Ok(new_data) = serde_json::to_value(payload) {
                                        ev.data = new_data;
                                    }
                                }
                                updated = true;
                            }
                        }
                        if !updated {
                            let mut cursors = BTreeMap::new();
                            cursors.insert(n_key, nc);
                            cursors.insert(a_key, ac);
                            let payload = MessageBusCursorEstablishedPayload {
                                site_origin: poll_snapshot.site_origin.clone(),
                                user_id: Some(uid),
                                session_epoch: poll_snapshot.session_epoch,
                                credential_epoch: poll_snapshot.credential_epoch,
                                transport_gen: poll_ctx.transport_gen,
                                via_inherited_poll_confirm: via_inherited,
                                cursors,
                            };
                            if let Ok(data) = serde_json::to_value(payload) {
                                forwarded.insert(
                                    0,
                                    MessageBusEvent {
                                        channel: MESSAGE_BUS_CURSOR_ESTABLISHED_CHANNEL.to_string(),
                                        message_id: 0,
                                        data,
                                        site_origin: poll_snapshot.site_origin.clone(),
                                        user_id: Some(uid),
                                        session_epoch: poll_snapshot.session_epoch,
                                    },
                                );
                            }
                        }
                    }
                } else {
                    forwarded.retain(|event| event.channel != MESSAGE_BUS_CURSOR_ESTABLISHED_CHANNEL);
                }

                let has_high_priority_data = forwarded.iter().any(|ev| {
                    ev.channel != MESSAGE_BUS_CURSOR_ESTABLISHED_CHANNEL
                        && !is_topic_list_tracking_channel(&ev.channel)
                });
                let has_list_only_data = !has_high_priority_data
                    && (forwarded
                        .iter()
                        .any(|ev| is_topic_list_tracking_channel(&ev.channel))
                        || (status_flags.any_advanced && !status_flags.urgent_advanced));
                for ev in forwarded {
                    let _ = event_tx.unbounded_send(ev);
                }
                // 高优事件或需要快速建基线的 `/__status` 推进走快速续轮；已建基线列表频道的常规追踪或权限过滤尾包按降频间隔续轮
                Some(compute_poll_delay_for_events(
                    has_high_priority_data,
                    has_list_only_data,
                    status_flags.urgent_advanced,
                    self.background_mode,
                    0,
                    None,
                ))
            }
            Err(DiscourseError::CfChallenge { status, .. }) => {
                warn!(status, "MessageBus 命中 Cloudflare 验证，已静默暂停等待过盾");
                self.paused_by_cf = true;
                None
            }
            Err(DiscourseError::MessageBusBindingStale { reason }) => {
                debug!(
                    reason = %reason,
                    "MessageBus 携带 X-Shared-Session-Key 时主仓缺乏有效 _t，保留认证频道与游标等待绑定恢复（不触发远端 401 退订）"
                );
                if self.runtime_config.shared_session_key.is_some() {
                    self.runtime_config.shared_session_key = None;
                    self.advance_transport_gen();
                }
                self.runtime_config.awaiting_shared_session_key = true;
                self.fail_count = 0;
                self.consecutive_404 = 0;
                Some(if self.background_mode {
                    BACKGROUND_POLL_INTERVAL
                } else {
                    DEFAULT_POLL_INTERVAL
                })
            }
            Err(DiscourseError::Unauthorized) => {
                if !self.should_suspend_account_notifications() {
                    if let Some(uid) = self.context.user_id {
                        let saved: HashMap<String, i64> = self
                            .channels
                            .iter()
                            .filter(|(ch, cursor)| {
                                is_authenticated_account_channel(ch) && **cursor >= 0
                            })
                            .map(|(ch, cursor)| (ch.clone(), *cursor))
                            .collect();
                        if !saved.is_empty() {
                            self.suspended_trusted_cursors =
                                Some((self.context.site_origin.clone(), uid, saved));
                        }
                    }
                    debug!("MessageBus 收到 401，已移除账号与私有列表认证频道订阅");
                    self.channels.retain(|ch, _| !is_authenticated_account_channel(ch));
                    self.channel_gens.retain(|ch, _| self.channels.contains_key(ch));
                    self.clear_dual_baseline_ready();
                } else {
                    debug!("MessageBus 切号/等待共享会话键过渡期间收到 401，保留原账号认证频道订阅与游标");
                }
                self.fail_count = 0;
                self.consecutive_404 = 0;
                Some(if self.background_mode {
                    BACKGROUND_POLL_INTERVAL
                } else {
                    DEFAULT_POLL_INTERVAL
                })
            }
            Err(DiscourseError::RateLimited { retry_after_secs }) => {
                self.consecutive_404 = 0;
                self.fail_count = self.fail_count.saturating_add(1);
                Some(compute_poll_delay_for_events(
                    false,
                    false,
                    false,
                    self.background_mode,
                    self.fail_count,
                    retry_after_secs,
                ))
            }
            Err(DiscourseError::HttpStatus { status: 404, .. }) => Some(on_not_found_delay(
                &mut self.fail_count,
                &mut self.consecutive_404,
                &self.client_id,
            )),
            Err(err) => {
                debug!("MessageBus 轮询暂时失败: {err}");
                self.consecutive_404 = 0;
                self.fail_count = self.fail_count.saturating_add(1);
                Some(compute_poll_delay_for_events(
                    false,
                    false,
                    false,
                    self.background_mode,
                    self.fail_count,
                    None,
                ))
            }
        }
    }
}

async fn run_loop(
    client_id: String,
    client: DiscourseClient,
    mut cmd_rx: tokio_mpsc::UnboundedReceiver<MessageBusCommand>,
    event_tx: futures_mpsc::UnboundedSender<MessageBusEvent>,
    dual_baseline_ready: Arc<RwLock<Option<MessageBusDualBaselineSnapshot>>>,
    authority_snapshot: Arc<RwLock<MessageBusAuthoritySnapshot>>,
) {
    let mut state = MessageBusLoopState::new_with_shared_state(
        client_id,
        &client.current_origin(),
        dual_baseline_ready,
        authority_snapshot,
    );

    while !state.stopped {
        while let Ok(cmd) = cmd_rx.try_recv() {
            let origin = client.current_origin();
            state.dispatch_command(cmd, Some(&origin));
        }
        if state.stopped {
            break;
        }

        if state.active_poll_channels().is_empty() || state.paused_by_cf {
            match cmd_rx.recv().await {
                Some(cmd) => {
                    let origin = client.current_origin();
                    state.dispatch_command(cmd, Some(&origin));
                }
                None => break,
            }
            continue;
        }

        if let Some(target) = state.wait_until {
            let now = tokio::time::Instant::now();
            if target > now {
                let cmd_fut = pin!(cmd_rx.recv());
                let sleep_fut = pin!(tokio::time::sleep_until(target));
                match select(cmd_fut, sleep_fut).await {
                    Either::Left((cmd, _)) => {
                        match cmd {
                            Some(c) => {
                                let origin = client.current_origin();
                                state.dispatch_command(c, Some(&origin));
                            }
                            None => state.stopped = true,
                        }
                        continue;
                    }
                    Either::Right(((), _)) => {
                        state.wait_until = None;
                    }
                }
            } else {
                state.wait_until = None;
            }
        }

        let current_origin = client.current_origin();
        state.sync_origin_if_needed(Some(&current_origin));
        let snapshot = state.active_poll_channels();
        if snapshot.is_empty() {
            continue;
        }

        state.seq = state.seq.wrapping_add(1);
        let poll_ctx = state.context.clone();
        let poll_channel_gens = state.snapshot_poll_channel_gens(&snapshot);
        let poll_client = client.pinned_to_current_site();
        let poll_base_owned = state.runtime_config.long_polling_base_url.clone();
        let poll_key_owned = state.runtime_config.shared_session_key.clone();

        let selected = {
            let cmd_fut = pin!(cmd_rx.recv());
            let poll_fut = pin!(poll_client.poll_message_bus_with_config_with_evidence(
                &state.client_id,
                &snapshot,
                state.seq,
                poll_base_owned.as_deref(),
                poll_key_owned.as_deref(),
            ));
            match select(cmd_fut, poll_fut).await {
                Either::Left((cmd, _)) => Err(cmd),
                Either::Right((res, _)) => Ok(res),
            }
        };
        let raw_outcome = match selected {
            Err(cmd) => {
                match cmd {
                    Some(c) => {
                        let origin = client.current_origin();
                        state.dispatch_command(c, Some(&origin));
                    }
                    None => state.stopped = true,
                }
                continue;
            }
            Ok(res) => res,
        };

        while let Ok(cmd) = cmd_rx.try_recv() {
            let origin = client.current_origin();
            state.dispatch_command(cmd, Some(&origin));
        }
        if state.stopped {
            break;
        }

        let outcome = match raw_outcome {
            Ok((events, send_ev, set_ev)) => {
                state.record_poll_cookie_evidence(&poll_ctx, send_ev, set_ev);
                Ok(events)
            }
            Err(err) => Err(err),
        };

        let Some(delay) = state.process_poll_outcome_with_gens(
            outcome,
            &poll_ctx,
            Some(&poll_channel_gens),
            &event_tx,
        ) else {
            continue;
        };

        let next_at = tokio::time::Instant::now() + delay;
        state.wait_until = Some(match state.wait_until {
            Some(prev) if prev > next_at => prev,
            _ => next_at,
        });
    }
}

fn on_not_found_delay(
    fail_count: &mut u32,
    consecutive_404: &mut u32,
    client_id: &str,
) -> Duration {
    *consecutive_404 = consecutive_404.saturating_add(1);
    *fail_count = fail_count.saturating_add(1);
    if *consecutive_404 >= 2 {
        warn!(
            client_id = %client_id,
            "MessageBus 连续返回 404，暂停轮询 30 分钟以避免无效请求触发风控"
        );
        NOT_FOUND_DISABLE_COOLDOWN
    } else {
        compute_poll_delay(false, *fail_count, None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn computes_spec_compliant_poll_delays() {
        assert_eq!(compute_poll_delay(true, 0, None), Duration::from_secs(2));
        assert_eq!(compute_poll_delay(false, 0, None), Duration::from_secs(15));
        assert_eq!(compute_poll_delay(false, 3, None), Duration::from_secs(45));
        assert_eq!(compute_poll_delay(false, 100, None), Duration::from_secs(180));
        assert_eq!(compute_poll_delay(false, 1, Some(5)), Duration::from_secs(15));
        assert_eq!(compute_poll_delay(false, 1, Some(45)), Duration::from_secs(45));

        let mut fail_count = 0;
        let mut c404 = 0;
        assert_eq!(
            on_not_found_delay(&mut fail_count, &mut c404, "0123456789abcdef0123456789abcdef"),
            Duration::from_secs(15)
        );
        assert_eq!(
            on_not_found_delay(&mut fail_count, &mut c404, "0123456789abcdef0123456789abcdef"),
            Duration::from_secs(1800)
        );
    }

    #[test]
    fn updates_channel_subscriptions_cleanly_on_commands() {
        let mut channels = HashMap::new();
        let mut paused = true;
        let mut stopped = false;

        apply_command(
            MessageBusCommand::SetUser(Some(42)),
            &mut channels,
            &mut paused,
            &mut stopped,
        );
        apply_command(
            MessageBusCommand::SetTopic(Some(1001)),
            &mut channels,
            &mut paused,
            &mut stopped,
        );
        assert_eq!(channels.get("/notification/42"), Some(&-1));
        assert_eq!(channels.get("/notification-alert/42"), Some(&-1));
        assert_eq!(channels.get("/topic/1001"), Some(&-1));
        assert_eq!(channels.get("/topic/1001/reactions"), Some(&-1));

        // 切换用户时两类前缀频道必须同步替换且互不冲突
        let changed = apply_command(
            MessageBusCommand::SetUser(Some(84)),
            &mut channels,
            &mut paused,
            &mut stopped,
        );
        assert!(changed);
        assert!(!channels.contains_key("/notification/42"));
        assert!(!channels.contains_key("/notification-alert/42"));
        assert_eq!(channels.get("/notification/84"), Some(&-1));
        assert_eq!(channels.get("/notification-alert/84"), Some(&-1));

        // 仅缺失单个前缀时，重复设置同一用户仍需独立补齐并报告变更
        channels.remove("/notification-alert/84");
        let repaired = apply_command(
            MessageBusCommand::SetUser(Some(84)),
            &mut channels,
            &mut paused,
            &mut stopped,
        );
        assert!(repaired);
        assert_eq!(channels.get("/notification/84"), Some(&-1));
        assert_eq!(channels.get("/notification-alert/84"), Some(&-1));

        // 两个前缀均已一致时再次 SetUser 为幂等无变更
        assert!(!apply_command(
            MessageBusCommand::SetUser(Some(84)),
            &mut channels,
            &mut paused,
            &mut stopped,
        ));

        apply_command(
            MessageBusCommand::SetTopic(Some(2002)),
            &mut channels,
            &mut paused,
            &mut stopped,
        );
        assert!(!channels.contains_key("/topic/1001"));
        assert!(!channels.contains_key("/topic/1001/reactions"));
        assert_eq!(channels.get("/topic/2002"), Some(&-1));
        assert_eq!(channels.get("/topic/2002/reactions"), Some(&-1));

        apply_command(
            MessageBusCommand::SetUser(None),
            &mut channels,
            &mut paused,
            &mut stopped,
        );
        assert!(!channels.contains_key("/notification/84"));
        assert!(!channels.contains_key("/notification-alert/84"));

        apply_command(
            MessageBusCommand::SetChatChannel(Some(77)),
            &mut channels,
            &mut paused,
            &mut stopped,
        );
        assert_eq!(channels.get("/chat/77"), Some(&-1));

        apply_command(
            MessageBusCommand::SetChatChannel(Some(99)),
            &mut channels,
            &mut paused,
            &mut stopped,
        );
        assert!(!channels.contains_key("/chat/77"));
        assert_eq!(channels.get("/chat/99"), Some(&-1));

        apply_command(
            MessageBusCommand::ResumeAfterCf,
            &mut channels,
            &mut paused,
            &mut stopped,
        );
        assert!(!paused);
    }

    #[test]
    fn generates_32_hex_client_id_and_preserves_backoff_on_noop_commands() {
        let cid = generate_client_id();
        assert_eq!(cid.len(), 32);
        assert!(cid.chars().all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()));

        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let mut channels = HashMap::from([
                ("/notification/42".to_string(), -1_i64),
                ("/notification-alert/42".to_string(), -1_i64),
            ]);
            let mut paused = false;
            let mut stopped = false;
            let long_backoff = tokio::time::Instant::now() + Duration::from_secs(600);
            let mut wait_until = Some(long_backoff);

            // 重复 SetUser(42) 与未处于 CF 暂停态时的 ResumeAfterCf 不得改变状态，也不得缩短退避截止时刻
            apply_command_with_delay(
                MessageBusCommand::SetUser(Some(42)),
                &mut channels,
                &mut paused,
                &mut stopped,
                &mut wait_until,
            );
            apply_command_with_delay(
                MessageBusCommand::ResumeAfterCf,
                &mut channels,
                &mut paused,
                &mut stopped,
                &mut wait_until,
            );
            assert_eq!(wait_until, Some(long_backoff));

            // 即使发生实际频道变更，也不得把既有的 600s 长冷却缩短为 600ms
            apply_command_with_delay(
                MessageBusCommand::SetTopic(Some(999)),
                &mut channels,
                &mut paused,
                &mut stopped,
                &mut wait_until,
            );
            assert_eq!(channels.get("/topic/999"), Some(&-1));
            assert_eq!(wait_until, Some(long_backoff));

            let mut runtime_config = MessageBusRuntimeConfig::default();
            apply_command_with_delay_and_config(
                MessageBusCommand::Configure {
                    long_polling_base_url: Some(" https://poll.linux.do/ ".to_string()),
                    shared_session_key: Some(" key-abc ".to_string()),
                },
                &mut channels,
                &mut paused,
                &mut stopped,
                &mut wait_until,
                &mut runtime_config,
            );
            assert_eq!(
                runtime_config.long_polling_base_url.as_deref(),
                Some("https://poll.linux.do")
            );
            assert_eq!(
                runtime_config.shared_session_key.as_deref(),
                Some("key-abc")
            );
            assert_eq!(wait_until, Some(long_backoff));
        });
    }

    #[test]
    fn status_events_advance_subscribed_cursors_and_trigger_quick_repoll() {
        let mut channels = HashMap::from([("/notification/42".to_string(), -1_i64)]);
        let status_events = crate::api_models::parse_message_bus_events(
            r#"[{"channel":"/__status","data":{"/notification/42":128,"/unrelated":9}}]"#,
        )
        .unwrap();

        let (forwarded, status_advanced) =
            apply_message_bus_events(&mut channels, status_events);
        assert!(forwarded.is_empty());
        assert!(status_advanced);
        assert_eq!(channels.get("/notification/42"), Some(&128));
        assert!(!channels.contains_key("/unrelated"));
        assert_eq!(
            compute_poll_delay(!forwarded.is_empty() || status_advanced, 0, None),
            QUICK_NEXT_INTERVAL
        );

        // 后续收到业务事件时推进到 129 并流出
        let biz_events = crate::api_models::parse_message_bus_events(
            r#"[{"channel":"/notification/42","message_id":129,"data":{"unread_notifications":1}}]"#,
        )
        .unwrap();
        let (forwarded, status_advanced) = apply_message_bus_events(&mut channels, biz_events);
        assert_eq!(forwarded.len(), 1);
        assert_eq!(forwarded[0].channel, "/notification/42");
        assert_eq!(forwarded[0].message_id, 129);
        assert!(!status_advanced);
        assert_eq!(channels.get("/notification/42"), Some(&129));
        assert_eq!(
            compute_poll_delay(!forwarded.is_empty() || status_advanced, 0, None),
            QUICK_NEXT_INTERVAL
        );

        // 重复收到旧值或相同基线游标时不推进、不触发快速续轮
        let stale_status = crate::api_models::parse_message_bus_events(
            r#"[{"channel":"/__status","data":{"/notification/42":129}}]"#,
        )
        .unwrap();
        let (forwarded, status_advanced) = apply_message_bus_events(&mut channels, stale_status);
        assert!(forwarded.is_empty());
        assert!(!status_advanced);
        assert_eq!(channels.get("/notification/42"), Some(&129));
        assert_eq!(
            compute_poll_delay(!forwarded.is_empty() || status_advanced, 0, None),
            DEFAULT_POLL_INTERVAL
        );
    }

    #[test]
    fn status_events_support_string_ids_zero_baseline_and_ignore_invalid_values() {
        let mut channels = HashMap::from([
            ("/notification/42".to_string(), -1_i64),
            ("/topic/100".to_string(), 50_i64),
        ]);

        // 非法类型、负值、未订阅频道都不影响现有游标也不插入新频道
        let invalid_status = vec![MessageBusEvent {
            channel: "/__status".to_string(),
            message_id: 0,
            data: serde_json::json!({
                "/notification/42": -3,
                "/topic/100": "not-a-number",
                "/unrelated": 999,
            }),
            ..Default::default()
        }];
        let (forwarded, status_advanced) =
            apply_message_bus_events(&mut channels, invalid_status);
        assert!(forwarded.is_empty());
        assert!(!status_advanced);
        assert_eq!(channels.get("/notification/42"), Some(&-1));
        assert_eq!(channels.get("/topic/100"), Some(&50));
        assert!(!channels.contains_key("/unrelated"));

        // 零基线（初始 -1 -> 0）与字符串数字形式（" 77 "）均能正常推进游标
        let valid_status = vec![MessageBusEvent {
            channel: "/__status".to_string(),
            message_id: 0,
            data: serde_json::json!({
                "/notification/42": 0,
                "/topic/100": " 77 ",
                "/unrelated": "500",
            }),
            ..Default::default()
        }];
        let (forwarded, status_advanced) = apply_message_bus_events(&mut channels, valid_status);
        assert!(forwarded.is_empty());
        assert!(status_advanced);
        assert_eq!(channels.get("/notification/42"), Some(&0));
        assert_eq!(channels.get("/topic/100"), Some(&77));
        assert!(!channels.contains_key("/unrelated"));

        // 负字符串与浮点/布尔等同样不得污染已有游标
        let more_invalid = vec![MessageBusEvent {
            channel: "/__status".to_string(),
            message_id: 0,
            data: serde_json::json!({
                "/notification/42": "-1",
                "/topic/100": 88.5,
            }),
            ..Default::default()
        }];
        let (forwarded, status_advanced) = apply_message_bus_events(&mut channels, more_invalid);
        assert!(forwarded.is_empty());
        assert!(!status_advanced);
        assert_eq!(channels.get("/notification/42"), Some(&0));
        assert_eq!(channels.get("/topic/100"), Some(&77));
    }

    #[test]
    fn reset_for_site_switch_clears_paired_notification_channels_and_state() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let mut state = MessageBusLoopState::new(
                "0123456789abcdef0123456789abcdef".to_string(),
                "https://linux.do",
            );
            state.wait_until = Some(tokio::time::Instant::now() + Duration::from_secs(30));
            state.runtime_config = MessageBusRuntimeConfig {
                long_polling_base_url: Some("https://poll.linux.do".to_string()),
                shared_session_key: Some("sess-key".to_string()),
                awaiting_shared_session_key: false,
            };
            state.seq = 9;
            state.fail_count = 3;
            state.consecutive_404 = 1;

            state.dispatch_command(MessageBusCommand::SetUser(Some(77)), None);
            state.dispatch_command(MessageBusCommand::SetTopic(Some(500)), None);
            assert_eq!(state.channels.get("/notification/77"), Some(&-1));
            assert_eq!(state.channels.get("/notification-alert/77"), Some(&-1));
            assert_eq!(state.channels.get("/topic/500"), Some(&-1));

            state.paused_by_cf = true;
            state.dispatch_command(MessageBusCommand::ResetForSiteSwitch, None);
            assert!(state.channels.is_empty());
            assert!(!state.paused_by_cf);
            assert_eq!(state.wait_until, None);
            assert_eq!(state.runtime_config, MessageBusRuntimeConfig::default());
            assert_eq!(state.seq, 0);
            assert_eq!(state.fail_count, 0);
            assert_eq!(state.consecutive_404, 0);
            assert_ne!(state.client_id, "0123456789abcdef0123456789abcdef");
        });
    }

    #[test]
    fn context_snapshot_filtering_drops_stale_cross_site_and_user_epoch_events() {
        let mut channels = HashMap::from([("/notification/42".to_string(), 10_i64)]);
        let live_ctx = MessageBusContextSnapshot {
            site_origin: "https://idcflare.com".to_string(),
            user_id: Some(42),
            session_epoch: 2,
            credential_epoch: 0,
        };
        let stale_site = MessageBusContextSnapshot {
            site_origin: "https://linux.do".to_string(),
            user_id: Some(42),
            session_epoch: 2,
            credential_epoch: 0,
        };
        let stale_user = MessageBusContextSnapshot {
            site_origin: "https://idcflare.com".to_string(),
            user_id: Some(84),
            session_epoch: 2,
            credential_epoch: 0,
        };
        let stale_epoch = MessageBusContextSnapshot {
            site_origin: "https://idcflare.com".to_string(),
            user_id: Some(42),
            session_epoch: 1,
            credential_epoch: 0,
        };

        let sample_events = vec![
            MessageBusEvent {
                channel: "/__status".to_string(),
                message_id: 0,
                data: serde_json::json!({"/notification/42": 99}),
                ..Default::default()
            },
            MessageBusEvent {
                channel: "/notification/42".to_string(),
                message_id: 100,
                data: serde_json::json!({"unread_notifications": 5}),
                ..Default::default()
            },
        ];

        for stale in [stale_site, stale_user, stale_epoch] {
            let (forwarded, advanced) = apply_message_bus_events_with_context(
                &mut channels,
                sample_events.clone(),
                &stale,
                &live_ctx,
            );
            assert!(forwarded.is_empty());
            assert!(!advanced);
            assert_eq!(channels.get("/notification/42"), Some(&10));
        }

        let (forwarded, advanced) = apply_message_bus_events_with_context(
            &mut channels,
            sample_events,
            &live_ctx,
            &live_ctx,
        );
        assert!(advanced);
        assert_eq!(forwarded.len(), 1);
        assert_eq!(forwarded[0].site_origin, "https://idcflare.com");
        assert_eq!(forwarded[0].user_id, Some(42));
        assert_eq!(forwarded[0].session_epoch, 2);
        assert_eq!(channels.get("/notification/42"), Some(&100));
    }

    #[test]
    fn switch_site_context_and_set_user_with_epoch_enforce_monotonic_epochs_and_drop_stale_outcomes()
    {
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let mut state = MessageBusLoopState::new(
                "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_string(),
                "https://linux.do",
            );
            state.seq = 3;

            // 1. 站点 A 设置用户 42，epoch=1
            state.dispatch_command(
                MessageBusCommand::SetUserWithEpoch {
                    user_id: Some(42),
                    site_origin: "https://linux.do/".to_string(),
                    session_epoch: 1,
                },
                Some("https://linux.do"),
            );
            state.channels.insert("/notification/42".to_string(), 50);
            let poll_ctx_site_a = state.context.clone();
            assert_eq!(poll_ctx_site_a.site_origin, "https://linux.do");
            assert_eq!(poll_ctx_site_a.user_id, Some(42));
            assert_eq!(poll_ctx_site_a.external_session_epoch, 1);
            assert_eq!(poll_ctx_site_a.internal_poll_gen, 1);

            // 2. 即使未先显式调用 SwitchSiteContext，直接切站但同 UID=42 也必须清空旧游标并推进 site_epoch/user_epoch/internal_poll_gen
            state.dispatch_command(
                MessageBusCommand::SetUserWithEpoch {
                    user_id: Some(42),
                    site_origin: "https://idcflare.com".to_string(),
                    session_epoch: 2,
                },
                Some("https://linux.do"),
            );
            assert_eq!(state.context.site_origin, "https://idcflare.com");
            assert_eq!(state.context.external_session_epoch, 2);
            assert_eq!(state.context.internal_poll_gen, 2);
            assert_eq!(state.context.site_epoch, 1);
            assert_eq!(state.context.user_epoch, 2);
            assert_eq!(state.channels.get("/notification/42"), Some(&-1));

            // 3. 站点 A 在途旧轮询返回（包括错误态如 401/CF）必须直接丢弃，不得污染当前站点 B 的状态与队列
            let (event_tx, mut event_rx) = futures_mpsc::unbounded();
            let stale_ok = state.process_poll_outcome_if_current(
                Ok(vec![MessageBusEvent {
                    channel: "/notification/42".to_string(),
                    message_id: 51,
                    data: serde_json::json!({"unread_notifications": 99}),
                    ..Default::default()
                }]),
                &poll_ctx_site_a,
                &event_tx,
            );
            assert!(stale_ok.is_none());
            assert_eq!(state.channels.get("/notification/42"), Some(&-1));
            assert!(event_rx.try_recv().is_err());

            let stale_401 = state.process_poll_outcome_if_current(
                Err(DiscourseError::Unauthorized),
                &poll_ctx_site_a,
                &event_tx,
            );
            assert!(stale_401.is_none());
            assert!(state.channels.contains_key("/notification/42"));

            // 4. SwitchSiteContext 原子重置并切回站点 A 时（ABA 场景），external_session_epoch 原样保存，旧 poll_ctx_site_a 仍因 internal_poll_gen 不同被拦截
            state.dispatch_command(
                MessageBusCommand::SwitchSiteContext {
                    site_origin: "https://linux.do".to_string(),
                    session_epoch: 1,
                },
                Some("https://linux.do"),
            );
            assert_eq!(state.context.site_epoch, 2);
            assert_eq!(state.context.external_session_epoch, 1);
            assert_eq!(state.context.internal_poll_gen, 3);
            assert_eq!(state.context.user_id, None);
            let stale_aba = state.process_poll_outcome_if_current(
                Ok(vec![MessageBusEvent {
                    channel: "/notification/42".to_string(),
                    message_id: 52,
                    data: serde_json::json!({"unread_notifications": 88}),
                    ..Default::default()
                }]),
                &poll_ctx_site_a,
                &event_tx,
            );
            assert!(stale_aba.is_none());
        });
    }

    #[test]
    fn cold_start_zero_epoch_preserved_and_same_epoch_switches_drop_inflight_polls() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let mut state = MessageBusLoopState::new(
                "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb".to_string(),
                "https://linux.do",
            );
            assert_eq!(state.context.external_session_epoch, 0);
            assert_eq!(state.context.internal_poll_gen, 0);

            // 1. 冷启动显式传递 session_epoch = 0：external_session_epoch 绝不可自增为 1，而 internal_poll_gen 单调递增
            state.dispatch_command(
                MessageBusCommand::SwitchSiteContext {
                    site_origin: "https://linux.do".to_string(),
                    session_epoch: 0,
                },
                Some("https://linux.do"),
            );
            assert_eq!(state.context.external_session_epoch, 0);
            assert_eq!(state.context.internal_poll_gen, 1);

            state.dispatch_command(MessageBusCommand::SetTopic(Some(300)), Some("https://linux.do"));
            let cold_poll_ctx = state.context.clone();
            let (event_tx, mut event_rx) = futures_mpsc::unbounded();
            let delay = state.process_poll_outcome_if_current(
                Ok(vec![MessageBusEvent {
                    channel: "/topic/300".to_string(),
                    message_id: 5,
                    data: serde_json::json!({"type": "created", "id": 9001}),
                    ..Default::default()
                }]),
                &cold_poll_ctx,
                &event_tx,
            );
            assert!(delay.is_some());
            let ev = event_rx.try_recv().unwrap();
            assert_eq!(ev.session_epoch, 0);
            assert_eq!(ev.user_id, None);
            assert_eq!(ev.site_origin, "https://linux.do");

            // 2. 匿名分支 SetUser / ResetForSiteSwitch 均不得私自篡改 external_session_epoch
            state.dispatch_command(MessageBusCommand::SetUser(None), Some("https://linux.do"));
            assert_eq!(state.context.external_session_epoch, 0);
            assert_eq!(state.context.internal_poll_gen, 2);

            state.dispatch_command(MessageBusCommand::SetUser(Some(77)), Some("https://linux.do"));
            assert_eq!(state.context.external_session_epoch, 0);
            assert_eq!(state.context.internal_poll_gen, 3);

            state.dispatch_command(MessageBusCommand::ResetForSiteSwitch, Some("https://linux.do"));
            assert_eq!(state.context.external_session_epoch, 0);
            assert_eq!(state.context.internal_poll_gen, 4);

            // 3. 切号失败/同代次相邻切换时（external_session_epoch 均为 5），internal_poll_gen 仍准确拦截旧在途包
            state.dispatch_command(
                MessageBusCommand::SetUserWithEpoch {
                    user_id: Some(10),
                    site_origin: "https://linux.do".to_string(),
                    session_epoch: 5,
                },
                Some("https://linux.do"),
            );
            let inflight_same_epoch_ctx = state.context.clone();
            assert_eq!(inflight_same_epoch_ctx.external_session_epoch, 5);
            assert_eq!(inflight_same_epoch_ctx.internal_poll_gen, 5);

            // 外部重试同一代次与用户/站点控制指令（例如切号失败恢复回原账号并重绑同一 session_epoch=5）
            state.dispatch_command(
                MessageBusCommand::SetUserWithEpoch {
                    user_id: Some(10),
                    site_origin: "https://linux.do".to_string(),
                    session_epoch: 5,
                },
                Some("https://linux.do"),
            );
            assert_eq!(state.context.external_session_epoch, 5);
            assert_eq!(state.context.internal_poll_gen, 6);

            let dropped = state.process_poll_outcome_if_current(
                Ok(vec![MessageBusEvent {
                    channel: "/notification/10".to_string(),
                    message_id: 1,
                    data: serde_json::json!({"unread_notifications": 7}),
                    ..Default::default()
                }]),
                &inflight_same_epoch_ctx,
                &event_tx,
            );
            assert!(dropped.is_none());
            assert!(event_rx.try_recv().is_err());

            let latest_ctx = state.context.clone();
            let accepted = state.process_poll_outcome_if_current(
                Ok(vec![MessageBusEvent {
                    channel: "/notification/10".to_string(),
                    message_id: 2,
                    data: serde_json::json!({"unread_notifications": 2}),
                    ..Default::default()
                }]),
                &latest_ctx,
                &event_tx,
            );
            assert!(accepted.is_some());
            let ok_ev = event_rx.try_recv().unwrap();
            assert_eq!(ok_ev.session_epoch, 5);
            assert_eq!(ok_ev.data["unread_notifications"], 2);
        });
    }

    #[test]
    fn spawn_message_bus_cold_start_anonymous_topic_keeps_zero_epoch_and_drops_same_epoch_stale_poll()
    {
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        };
        use futures::StreamExt;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = listener.local_addr().unwrap().port();
            let poll_hits = Arc::new(AtomicUsize::new(0));
            let poll_hits_c = Arc::clone(&poll_hits);
            let (second_inflight_tx, second_inflight_rx) = tokio::sync::oneshot::channel::<()>();
            let second_inflight_tx = Arc::new(std::sync::Mutex::new(Some(second_inflight_tx)));

            let server = tokio::spawn(async move {
                loop {
                    let Ok((mut stream, _)) = listener.accept().await else {
                        break;
                    };
                    let idx = poll_hits_c.fetch_add(1, Ordering::SeqCst);
                    let tx2 = Arc::clone(&second_inflight_tx);
                    tokio::spawn(async move {
                        let mut buf = [0u8; 4096];
                        let _ = stream.read(&mut buf).await;
                        let body = match idx {
                            0 => {
                                r#"[{"channel":"/topic/1001","message_id":10,"data":{"type":"created","id":5001}}]"#
                            }
                            1 => {
                                if let Ok(mut guard) = tx2.lock()
                                    && let Some(tx) = guard.take()
                                {
                                    let _ = tx.send(());
                                }
                                tokio::time::sleep(Duration::from_millis(120)).await;
                                r#"[{"channel":"/topic/1001","message_id":11,"data":{"type":"created","id":9999}}]"#
                            }
                            _ => {
                                r#"[{"channel":"/notification/42","message_id":12,"data":{"unread_notifications":1}}]"#
                            }
                        };
                        let raw = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            body.len(),
                            body
                        );
                        let _ = stream.write_all(raw.as_bytes()).await;
                    });
                }
            });

            let base = format!("http://127.0.0.1:{port}");
            let client = DiscourseClient::new(&base).unwrap();
            client.cookie_store().replace_all(vec![
                linuxdo_core::credentials::StoredCookie {
                    name: "_t".into(),
                    value: "tok_test_logged_in".into(),
                    domain: "127.0.0.1".into(),
                    path: "/".into(),
                    secure: false,
                    http_only: true,
                    expires_at_unix: None,
                },
            ]);
            let (handle, mut event_rx) = spawn_message_bus(&rt, client);

            // 1. 冷启动外部代次为 0，订阅匿名话题 1001
            handle.switch_site_context(&base, 0);
            handle.set_topic(Some(1001));

            let ev_cold = tokio::time::timeout(Duration::from_secs(5), event_rx.next())
                .await
                .expect("应收到冷启动匿名话题事件")
                .unwrap();
            assert_eq!(ev_cold.channel, "/topic/1001");
            assert_eq!(ev_cold.session_epoch, 0);
            assert_eq!(ev_cold.user_id, None);
            assert_eq!(ev_cold.site_origin, base);

            // 2. 在第二轮轮询在途期间下发同代次(session_epoch=0)的 SetUserWithEpoch，确保在途过期回包(id=9999)被 internal_poll_gen 丢弃
            tokio::time::timeout(Duration::from_secs(5), second_inflight_rx)
                .await
                .expect("第二轮轮询应启动")
                .unwrap();
            handle.set_user_with_epoch(Some(42), &base, 0);

            let ev_next = tokio::time::timeout(Duration::from_secs(5), event_rx.next())
                .await
                .expect("应收到新上下文通知事件")
                .unwrap();
            assert_eq!(ev_next.channel, "/notification/42");
            assert_eq!(ev_next.session_epoch, 0);
            assert_eq!(ev_next.user_id, Some(42));
            assert_eq!(ev_next.data["unread_notifications"], 1);

            handle.stop();
            server.abort();
        });
    }

    #[test]
    fn spawn_message_bus_stamps_events_and_filters_stale_cross_site_same_uid_polls() {
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        };
        use futures::StreamExt;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = listener.local_addr().unwrap().port();
            let poll_hits = Arc::new(AtomicUsize::new(0));
            let poll_hits_c = Arc::clone(&poll_hits);
            let (first_inflight_tx, first_inflight_rx) = tokio::sync::oneshot::channel::<()>();
            let first_inflight_tx = Arc::new(std::sync::Mutex::new(Some(first_inflight_tx)));
            let (second_inflight_tx, second_inflight_rx) = tokio::sync::oneshot::channel::<()>();
            let second_inflight_tx = Arc::new(std::sync::Mutex::new(Some(second_inflight_tx)));

            let server = tokio::spawn(async move {
                loop {
                    let Ok((mut stream, _)) = listener.accept().await else {
                        break;
                    };
                    let idx = poll_hits_c.fetch_add(1, Ordering::SeqCst);
                    let tx1 = Arc::clone(&first_inflight_tx);
                    let tx2 = Arc::clone(&second_inflight_tx);
                    tokio::spawn(async move {
                        let mut buf = [0u8; 4096];
                        let _ = stream.read(&mut buf).await;
                        let body = match idx {
                            0 => {
                                if let Ok(mut guard) = tx1.lock()
                                    && let Some(tx) = guard.take()
                                {
                                    let _ = tx.send(());
                                }
                                tokio::time::sleep(Duration::from_millis(120)).await;
                                r#"[{"channel":"/notification/42","message_id":10,"data":{"unread_notifications":99}}]"#
                            }
                            1 => {
                                r#"[{"channel":"/notification/42","message_id":20,"data":{"unread_notifications":3}}]"#
                            }
                            2 => {
                                if let Ok(mut guard) = tx2.lock()
                                    && let Some(tx) = guard.take()
                                {
                                    let _ = tx.send(());
                                }
                                tokio::time::sleep(Duration::from_millis(120)).await;
                                r#"[{"channel":"/notification/42","message_id":21,"data":{"unread_notifications":77}}]"#
                            }
                            _ => {
                                r#"[{"channel":"/notification/88","message_id":30,"data":{"unread_notifications":5}}]"#
                            }
                        };
                        let raw = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            body.len(),
                            body
                        );
                        let _ = stream.write_all(raw.as_bytes()).await;
                    });
                }
            });

            let base = format!("http://127.0.0.1:{port}");
            let client = DiscourseClient::new(&base).unwrap();
            client.cookie_store().replace_all(vec![
                linuxdo_core::credentials::StoredCookie {
                    name: "_t".into(),
                    value: "tok_test_logged_in".into(),
                    domain: "127.0.0.1".into(),
                    path: "/".into(),
                    secure: false,
                    http_only: true,
                    expires_at_unix: None,
                },
            ]);
            let (handle, mut event_rx) = spawn_message_bus(&rt, client);

            // 1. 站点 A + UID 42（epoch=1）发起首轮轮询
            handle.set_user_with_epoch(Some(42), "https://site-a.example", 1);
            tokio::time::timeout(Duration::from_secs(5), first_inflight_rx)
                .await
                .expect("首轮轮询应启动")
                .unwrap();

            // 2. 在首轮轮询挂起期间切换到站点 B + 同数值 UID 42（epoch=2）
            handle.switch_site_context("https://site-b.example", 2);
            handle.set_user_with_epoch(Some(42), "https://site-b.example", 2);

            let ev_site_b = tokio::time::timeout(Duration::from_secs(5), event_rx.next())
                .await
                .expect("应收到站点 B 事件")
                .unwrap();
            assert_eq!(ev_site_b.channel, "/notification/42");
            assert_eq!(ev_site_b.message_id, 20);
            assert_eq!(ev_site_b.data["unread_notifications"], 3);
            assert_eq!(ev_site_b.site_origin, "https://site-b.example");
            assert_eq!(ev_site_b.user_id, Some(42));
            assert_eq!(ev_site_b.session_epoch, 2);

            // 3. 在站点 B 下一轮（UID 42, epoch=2）在途期间同站切号至 UID 88（epoch=3）
            tokio::time::timeout(Duration::from_secs(5), second_inflight_rx)
                .await
                .expect("第三轮轮询应启动")
                .unwrap();
            handle.set_user_with_epoch(Some(88), "https://site-b.example", 3);

            let ev_user_88 = tokio::time::timeout(Duration::from_secs(6), event_rx.next())
                .await
                .expect("应收到新账号 UID 88 事件")
                .unwrap();
            assert_eq!(ev_user_88.channel, "/notification/88");
            assert_eq!(ev_user_88.message_id, 30);
            assert_eq!(ev_user_88.data["unread_notifications"], 5);
            assert_eq!(ev_user_88.site_origin, "https://site-b.example");
            assert_eq!(ev_user_88.user_id, Some(88));
            assert_eq!(ev_user_88.session_epoch, 3);

            handle.stop();
            server.abort();
        });
    }

    #[test]
    fn account_switch_pause_preserves_notification_cursors_and_redelivers_on_resume() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let mut state = MessageBusLoopState::new(
                "cccccccccccccccccccccccccccccccc".to_string(),
                "https://linux.do",
            );
            state.dispatch_command(
                MessageBusCommand::SetUserWithEpoch {
                    user_id: Some(42),
                    site_origin: "https://linux.do".to_string(),
                    session_epoch: 1,
                },
                Some("https://linux.do"),
            );
            state.dispatch_command(MessageBusCommand::SetTopic(Some(999)), Some("https://linux.do"));

            let (event_tx, mut event_rx) = futures_mpsc::unbounded();
            let ctx = state.context.clone();

            // 1. 正常阶段先推进游标到 100 / 50 / 10
            let init_events = vec![
                MessageBusEvent {
                    channel: "/__status".to_string(),
                    message_id: 0,
                    data: serde_json::json!({
                        "/notification/42": 100,
                        "/notification-alert/42": 50,
                        "/topic/999": 10,
                    }),
                    ..Default::default()
                },
            ];
            let delay = state.process_poll_outcome_if_current(Ok(init_events), &ctx, &event_tx);
            assert!(delay.is_some());
            assert_eq!(state.channels.get("/notification/42"), Some(&100));
            assert_eq!(state.channels.get("/notification-alert/42"), Some(&50));
            assert_eq!(state.channels.get("/topic/999"), Some(&10));
            let est_ev = event_rx.try_recv().unwrap();
            assert_eq!(est_ev.channel, MESSAGE_BUS_CURSOR_ESTABLISHED_CHANNEL);
            assert!(event_rx.try_recv().is_err());

            // 2. 进入切号过渡暂停：active_poll_channels 不再包含账号通知频道，仅保留 topic
            state.dispatch_command(
                MessageBusCommand::SetPausedForAccountSwitch(true),
                Some("https://linux.do"),
            );
            assert!(state.paused_for_account_switch);
            let active: HashMap<String, i64> = state.active_poll_channels().into_iter().collect();
            assert_eq!(active.len(), 2);
            assert_eq!(active.get("/topic/999"), Some(&10));
            assert_eq!(active.get("/topic/999/reactions"), Some(&-1));

            // 暂停期间即使收到在途响应或 /__status 或 401，原账号通知游标 100 / 50 既不推进也不删除，事件不转发；
            // 非账号频道 /topic/999 仍可正常推进与投递
            let paused_events = vec![
                MessageBusEvent {
                    channel: "/__status".to_string(),
                    message_id: 0,
                    data: serde_json::json!({
                        "/notification/42": 105,
                        "/notification-alert/42": 55,
                    }),
                    ..Default::default()
                },
                MessageBusEvent {
                    channel: "/notification/42".to_string(),
                    message_id: 101,
                    data: serde_json::json!({"unread_notifications": 3}),
                    ..Default::default()
                },
                MessageBusEvent {
                    channel: "/notification-alert/42".to_string(),
                    message_id: 51,
                    data: serde_json::json!({"topic_id": 777, "post_number": 2}),
                    ..Default::default()
                },
                MessageBusEvent {
                    channel: "/topic/999".to_string(),
                    message_id: 11,
                    data: serde_json::json!({"type": "created", "id": 1234}),
                    ..Default::default()
                },
            ];
            let _ = state.process_poll_outcome_if_current(Ok(paused_events), &ctx, &event_tx);
            assert_eq!(state.channels.get("/notification/42"), Some(&100));
            assert_eq!(state.channels.get("/notification-alert/42"), Some(&50));
            assert_eq!(state.channels.get("/topic/999"), Some(&11));

            let topic_ev = event_rx.try_recv().unwrap();
            assert_eq!(topic_ev.channel, "/topic/999");
            assert!(event_rx.try_recv().is_err());

            let _ = state.process_poll_outcome_if_current(
                Err(DiscourseError::Unauthorized),
                &ctx,
                &event_tx,
            );
            assert_eq!(state.channels.get("/notification/42"), Some(&100));
            assert_eq!(state.channels.get("/notification-alert/42"), Some(&50));

            // 3. 切号失败恢复原账号：取消暂停，通知频道与原游标完整回归，随后补收 101 / 51 并完整投递
            state.wait_until = Some(tokio::time::Instant::now() + Duration::from_secs(30));
            state.dispatch_command(
                MessageBusCommand::SetPausedForAccountSwitch(false),
                Some("https://linux.do"),
            );
            assert!(!state.paused_for_account_switch);
            assert_eq!(state.wait_until, None);
            let resumed_active: HashMap<String, i64> =
                state.active_poll_channels().into_iter().collect();
            assert_eq!(resumed_active.get("/notification/42"), Some(&100));
            assert_eq!(resumed_active.get("/notification-alert/42"), Some(&50));
            assert_eq!(resumed_active.get("/topic/999"), Some(&11));

            let replay_events = vec![
                MessageBusEvent {
                    channel: "/notification/42".to_string(),
                    message_id: 101,
                    data: serde_json::json!({"unread_notifications": 3}),
                    ..Default::default()
                },
                MessageBusEvent {
                    channel: "/notification-alert/42".to_string(),
                    message_id: 51,
                    data: serde_json::json!({"topic_id": 777, "post_number": 2}),
                    ..Default::default()
                },
            ];
            let _ = state.process_poll_outcome_if_current(Ok(replay_events), &ctx, &event_tx);
            assert_eq!(state.channels.get("/notification/42"), Some(&101));
            assert_eq!(state.channels.get("/notification-alert/42"), Some(&51));
            let ev1 = event_rx.try_recv().unwrap();
            let ev2 = event_rx.try_recv().unwrap();
            assert_eq!(ev1.channel, "/notification/42");
            assert_eq!(ev1.message_id, 101);
            assert_eq!(ev2.channel, "/notification-alert/42");
            assert_eq!(ev2.message_id, 51);
        });
    }

    #[test]
    fn set_user_clears_shared_session_key_and_configure_with_context_rejects_stale_contexts() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            // 1. 直接验证 apply_command_internal 在切号/登出时立即清空 shared_session_key
            let mut channels = HashMap::new();
            let mut paused = false;
            let mut stopped = false;
            let mut runtime_config = MessageBusRuntimeConfig::default();

            apply_command_internal(
                MessageBusCommand::SetUser(Some(42)),
                &mut channels,
                &mut paused,
                &mut stopped,
                &mut runtime_config,
            );
            apply_command_internal(
                MessageBusCommand::Configure {
                    long_polling_base_url: Some("https://poll.linux.do".to_string()),
                    shared_session_key: Some("key-user-42".to_string()),
                },
                &mut channels,
                &mut paused,
                &mut stopped,
                &mut runtime_config,
            );
            assert_eq!(
                runtime_config.shared_session_key.as_deref(),
                Some("key-user-42")
            );

            // 切换到另一账号时必须立刻清空上一账号的 shared_session_key
            apply_command_internal(
                MessageBusCommand::SetUserWithEpoch {
                    user_id: Some(88),
                    site_origin: "https://linux.do".to_string(),
                    session_epoch: 2,
                },
                &mut channels,
                &mut paused,
                &mut stopped,
                &mut runtime_config,
            );
            assert_eq!(runtime_config.shared_session_key, None);

            // 安装新账号 B 的键后再登出（None），同样必须立刻清空
            apply_command_internal(
                MessageBusCommand::ConfigureWithContext {
                    long_polling_base_url: Some("https://poll.linux.do".to_string()),
                    shared_session_key: Some("key-user-88".to_string()),
                    site_origin: "https://linux.do".to_string(),
                    user_id: Some(88),
                    session_epoch: 2,
                },
                &mut channels,
                &mut paused,
                &mut stopped,
                &mut runtime_config,
            );
            assert_eq!(
                runtime_config.shared_session_key.as_deref(),
                Some("key-user-88")
            );
            apply_command_internal(
                MessageBusCommand::SetUser(None),
                &mut channels,
                &mut paused,
                &mut stopped,
                &mut runtime_config,
            );
            assert_eq!(runtime_config.shared_session_key, None);

            // 2. 验证 MessageBusLoopState::dispatch_command 的 ConfigureWithContext 上下文校验
            let mut state = MessageBusLoopState::new(
                "dddddddddddddddddddddddddddddddd".to_string(),
                "https://linux.do",
            );
            state.dispatch_command(
                MessageBusCommand::SetUserWithEpoch {
                    user_id: Some(42),
                    site_origin: "https://linux.do".to_string(),
                    session_epoch: 1,
                },
                Some("https://linux.do"),
            );
            state.dispatch_command(
                MessageBusCommand::ConfigureWithContext {
                    long_polling_base_url: Some("https://poll.linux.do".to_string()),
                    shared_session_key: Some("key-a".to_string()),
                    site_origin: "https://linux.do/".to_string(),
                    user_id: Some(42),
                    session_epoch: 1,
                },
                Some("https://linux.do"),
            );
            assert_eq!(
                state.runtime_config.shared_session_key.as_deref(),
                Some("key-a")
            );

            // 同站切号到 B（uid=88, epoch=2）时立即清空旧键
            state.dispatch_command(
                MessageBusCommand::SetUserWithEpoch {
                    user_id: Some(88),
                    site_origin: "https://linux.do".to_string(),
                    session_epoch: 2,
                },
                Some("https://linux.do"),
            );
            assert_eq!(state.runtime_config.shared_session_key, None);

            // 旧账号 A / 过期代次 / 跨站点的 ConfigureWithContext 回包必须全部被拒
            for stale_cmd in [
                MessageBusCommand::ConfigureWithContext {
                    long_polling_base_url: Some("https://evil.invalid".to_string()),
                    shared_session_key: Some("key-a-stale".to_string()),
                    site_origin: "https://linux.do".to_string(),
                    user_id: Some(42),
                    session_epoch: 2,
                },
                MessageBusCommand::ConfigureWithContext {
                    long_polling_base_url: Some("https://evil.invalid".to_string()),
                    shared_session_key: Some("key-epoch-stale".to_string()),
                    site_origin: "https://linux.do".to_string(),
                    user_id: Some(88),
                    session_epoch: 1,
                },
                MessageBusCommand::ConfigureWithContext {
                    long_polling_base_url: Some("https://evil.invalid".to_string()),
                    shared_session_key: Some("key-site-stale".to_string()),
                    site_origin: "https://idcflare.com".to_string(),
                    user_id: Some(88),
                    session_epoch: 2,
                },
            ] {
                state.dispatch_command(stale_cmd, Some("https://linux.do"));
                assert_eq!(state.runtime_config.shared_session_key, None);
                assert_eq!(
                    state.runtime_config.long_polling_base_url.as_deref(),
                    Some("https://poll.linux.do")
                );
            }

            // 匹配当前 B 上下文的 ConfigureWithContext 正常生效；同 UID 代次变化也清旧键
            state.dispatch_command(
                MessageBusCommand::ConfigureWithContext {
                    long_polling_base_url: Some("https://poll2.linux.do/".to_string()),
                    shared_session_key: Some(" key-b ".to_string()),
                    site_origin: "https://linux.do".to_string(),
                    user_id: Some(88),
                    session_epoch: 2,
                },
                Some("https://linux.do"),
            );
            assert_eq!(
                state.runtime_config.shared_session_key.as_deref(),
                Some("key-b")
            );
            assert_eq!(
                state.runtime_config.long_polling_base_url.as_deref(),
                Some("https://poll2.linux.do")
            );

            state.dispatch_command(
                MessageBusCommand::SetUserWithEpoch {
                    user_id: Some(88),
                    site_origin: "https://linux.do".to_string(),
                    session_epoch: 3,
                },
                Some("https://linux.do"),
            );
            assert_eq!(state.runtime_config.shared_session_key, None);
        });
    }

    #[test]
    fn spawn_message_bus_end_to_end_account_switch_pause_and_shared_session_key_isolation() {
        use std::sync::{
            Arc,
            atomic::{AtomicBool, AtomicUsize, Ordering},
        };
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        #[derive(Debug, Clone)]
        struct RecordedPoll {
            headers_lower: String,
            body: String,
        }

        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = listener.local_addr().unwrap().port();
            let recorded = Arc::new(std::sync::Mutex::new(Vec::<RecordedPoll>::new()));
            let recorded_c = Arc::clone(&recorded);
            let poll_hits = Arc::new(AtomicUsize::new(0));
            let poll_hits_c = Arc::clone(&poll_hits);
            let switch_to_b = Arc::new(AtomicBool::new(false));
            let switch_to_b_c = Arc::clone(&switch_to_b);

            let (first_done_tx, first_done_rx) = tokio::sync::oneshot::channel::<()>();
            let first_done_tx = Arc::new(std::sync::Mutex::new(Some(first_done_tx)));
            let (resume_poll_tx, resume_poll_rx) = tokio::sync::oneshot::channel::<()>();
            let resume_poll_tx = Arc::new(std::sync::Mutex::new(Some(resume_poll_tx)));
            let (b_poll_tx, b_poll_rx) = tokio::sync::oneshot::channel::<()>();
            let b_poll_tx = Arc::new(std::sync::Mutex::new(Some(b_poll_tx)));

            let server = tokio::spawn(async move {
                loop {
                    let Ok((mut stream, _)) = listener.accept().await else {
                        break;
                    };
                    let rec = Arc::clone(&recorded_c);
                    let idx = poll_hits_c.fetch_add(1, Ordering::SeqCst);
                    let is_b = switch_to_b_c.load(Ordering::SeqCst);
                    let first_tx = Arc::clone(&first_done_tx);
                    let resume_tx = Arc::clone(&resume_poll_tx);
                    let b_tx = Arc::clone(&b_poll_tx);

                    tokio::spawn(async move {
                        let mut buf = Vec::new();
                        let mut tmp = [0u8; 4096];
                        let mut expected_total: Option<usize> = None;
                        loop {
                            let n = stream.read(&mut tmp).await.unwrap_or(0);
                            if n == 0 {
                                break;
                            }
                            buf.extend_from_slice(&tmp[..n]);
                            if expected_total.is_none()
                                && let Some(hdr_end) = buf.windows(4).position(|w| w == b"\r\n\r\n")
                            {
                                let hdr_str = String::from_utf8_lossy(&buf[..hdr_end]);
                                let content_len = hdr_str
                                    .lines()
                                    .find_map(|line| {
                                        let (k, v) = line.split_once(':')?;
                                        k.trim()
                                            .eq_ignore_ascii_case("content-length")
                                            .then(|| v.trim().parse::<usize>().ok())
                                            .flatten()
                                    })
                                    .unwrap_or(0);
                                expected_total = Some(hdr_end + 4 + content_len);
                            }
                            if let Some(total) = expected_total
                                && buf.len() >= total
                            {
                                break;
                            }
                        }
                        let raw_req = String::from_utf8_lossy(&buf).to_string();
                        let (hdr_part, body_part) =
                            raw_req.split_once("\r\n\r\n").unwrap_or((&raw_req, ""));
                        if let Ok(mut g) = rec.lock() {
                            g.push(RecordedPoll {
                                headers_lower: hdr_part.to_ascii_lowercase(),
                                body: body_part.to_string(),
                            });
                        }

                        let body = if is_b {
                            if let Ok(mut g) = b_tx.lock()
                                && let Some(tx) = g.take()
                            {
                                let _ = tx.send(());
                            }
                            r#"[{"channel":"/notification-alert/88","message_id":7,"data":{"topic_id":888,"post_number":1}}]"#
                        } else if idx == 0 {
                            if let Ok(mut g) = first_tx.lock()
                                && let Some(tx) = g.take()
                            {
                                let _ = tx.send(());
                            }
                            r#"[{"channel":"/notification/42","message_id":100,"data":{"unread_notifications":1}},{"channel":"/notification-alert/42","message_id":50,"data":{"topic_id":700,"post_number":1}}]"#
                        } else {
                            if let Ok(mut g) = resume_tx.lock()
                                && let Some(tx) = g.take()
                            {
                                let _ = tx.send(());
                            }
                            r#"[{"channel":"/notification-alert/42","message_id":51,"data":{"topic_id":777,"post_number":3}}]"#
                        };
                        let raw = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            body.len(),
                            body
                        );
                        let _ = stream.write_all(raw.as_bytes()).await;
                    });
                }
            });

            let base = format!("http://127.0.0.1:{port}");
            let client = DiscourseClient::new(&base).unwrap();
            client.cookie_store().replace_all(vec![
                linuxdo_core::credentials::StoredCookie {
                    name: "_t".into(),
                    value: "tok_test_logged_in".into(),
                    domain: "127.0.0.1".into(),
                    path: "/".into(),
                    secure: false,
                    http_only: true,
                    expires_at_unix: None,
                },
            ]);
            let (handle, mut event_rx) = spawn_message_bus(&rt, client);

            async fn next_business_event(
                rx: &mut futures_mpsc::UnboundedReceiver<MessageBusEvent>,
            ) -> MessageBusEvent {
                use futures::StreamExt;
                loop {
                    let ev = tokio::time::timeout(Duration::from_secs(5), rx.next())
                        .await
                        .expect("应按时收到 MessageBus 事件")
                        .unwrap();
                    if ev.channel != MESSAGE_BUS_CURSOR_ESTABLISHED_CHANNEL {
                        return ev;
                    }
                }
            }

            // 1. A (uid=42, epoch=1) 绑定共享键 key_a，首轮轮询将游标推进到 100 / 50
            handle.set_user_with_epoch(Some(42), &base, 1);
            handle.configure_with_context(
                Some(base.clone()),
                Some("key_a".to_string()),
                &base,
                Some(42),
                1,
            );
            tokio::time::timeout(Duration::from_secs(5), first_done_rx)
                .await
                .expect("首轮轮询应到达服务端")
                .unwrap();
            let ev_init_1 = next_business_event(&mut event_rx).await;
            let ev_init_2 = next_business_event(&mut event_rx).await;
            assert_eq!(ev_init_1.message_id, 100);
            assert_eq!(ev_init_2.message_id, 50);

            // 2. 切号暂停：期间不会向服务端拉取通知频道，且原游标保持 100 / 50
            handle.set_paused_for_account_switch(true);
            tokio::time::sleep(Duration::from_millis(80)).await;
            let hits_while_paused = poll_hits.load(Ordering::SeqCst);
            assert_eq!(hits_while_paused, 1, "暂停期间不得发起新的通知轮询");

            // 3. 切号失败恢复 A：取消暂停，立即带着未推进的原游标 (100, 50) 补收精准提醒 51
            handle.set_paused_for_account_switch(false);
            tokio::time::timeout(Duration::from_secs(5), resume_poll_rx)
                .await
                .expect("恢复后应重新发起通知轮询")
                .unwrap();

            let ev_replayed = next_business_event(&mut event_rx).await;
            assert_eq!(ev_replayed.channel, "/notification-alert/42");
            assert_eq!(ev_replayed.message_id, 51);
            assert_eq!(ev_replayed.user_id, Some(42));
            assert_eq!(ev_replayed.session_epoch, 1);

            let rec_snapshot = recorded.lock().unwrap().clone();
            assert!(
                rec_snapshot[0]
                    .headers_lower
                    .contains("x-shared-session-key: key_a"),
                "账号 A 首轮轮询应携带匹配的 key_a: {}",
                rec_snapshot[0].headers_lower
            );
            let resumed_poll = rec_snapshot
                .last()
                .expect("恢复后应记录到轮询请求");
            assert!(
                resumed_poll.body.contains("%2Fnotification%2F42=100")
                    || resumed_poll.body.contains("/notification/42=100"),
                "恢复轮询应保持原游标 100: {}",
                resumed_poll.body
            );
            assert!(
                resumed_poll.body.contains("%2Fnotification-alert%2F42=50")
                    || resumed_poll.body.contains("/notification-alert/42=50"),
                "恢复轮询应保持原游标 50: {}",
                resumed_poll.body
            );

            // 4. 同站切号到 B (uid=88, epoch=2)：立刻清除 key_a，且过期 A 配置回包被拒绝
            switch_to_b.store(true, Ordering::SeqCst);
            handle.set_user_with_epoch(Some(88), &base, 2);
            handle.configure_with_context(
                Some(base.clone()),
                Some("key_a_stale".to_string()),
                &base,
                Some(42),
                1,
            );

            tokio::time::timeout(Duration::from_secs(5), b_poll_rx)
                .await
                .expect("账号 B 应发起轮询")
                .unwrap();

            let ev_b = next_business_event(&mut event_rx).await;
            assert_eq!(ev_b.channel, "/notification-alert/88");
            assert_eq!(ev_b.user_id, Some(88));
            assert_eq!(ev_b.session_epoch, 2);

            let b_poll = recorded.lock().unwrap().last().cloned().unwrap();
            assert!(
                !b_poll.headers_lower.contains("x-shared-session-key"),
                "切号后 B 的轮询请求绝不可携带旧账号 key_a: {}",
                b_poll.headers_lower
            );

            handle.stop();
            server.abort();
        });
    }

    #[test]
    fn cross_origin_switch_awaits_shared_session_key_before_polling_or_advancing_user_cursors() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let (event_tx, mut event_rx) = futures_mpsc::unbounded();
            let mut state = MessageBusLoopState::new(
                "eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee".to_string(),
                "https://linux.do",
            );

            // 1. 账号 A (uid=42, epoch=1) 绑定跨域长轮询基址与有效 key-a
            state.dispatch_command(
                MessageBusCommand::SetUserWithEpoch {
                    user_id: Some(42),
                    site_origin: "https://linux.do".to_string(),
                    session_epoch: 1,
                },
                Some("https://linux.do"),
            );
            state.dispatch_command(MessageBusCommand::SetTopic(Some(100)), Some("https://linux.do"));
            state.dispatch_command(
                MessageBusCommand::ConfigureWithContext {
                    long_polling_base_url: Some("https://poll.linux.do".to_string()),
                    shared_session_key: Some("key-a".to_string()),
                    site_origin: "https://linux.do".to_string(),
                    user_id: Some(42),
                    session_epoch: 1,
                },
                Some("https://linux.do"),
            );
            assert!(!state.runtime_config.awaiting_shared_session_key);
            let active_a: HashMap<String, i64> = state.active_poll_channels().into_iter().collect();
            assert_eq!(active_a.get("/notification/42"), Some(&-1));
            assert_eq!(active_a.get("/notification-alert/42"), Some(&-1));
            assert_eq!(active_a.get("/topic/100"), Some(&-1));

            // 2. 跨域下同站切号到 B (uid=88, epoch=2)：清除旧键并标记 awaiting_shared_session_key = true
            state.dispatch_command(
                MessageBusCommand::SetUserWithEpoch {
                    user_id: Some(88),
                    site_origin: "https://linux.do".to_string(),
                    session_epoch: 2,
                },
                Some("https://linux.do"),
            );
            assert_eq!(state.runtime_config.shared_session_key, None);
            assert!(state.runtime_config.awaiting_shared_session_key);

            // 个人通知频道暂停订阅，但 /topic/100 仍可正常订阅
            let active_waiting: HashMap<String, i64> =
                state.active_poll_channels().into_iter().collect();
            assert!(!active_waiting.contains_key("/notification/88"));
            assert!(!active_waiting.contains_key("/notification-alert/88"));
            assert_eq!(active_waiting.get("/topic/100"), Some(&-1));

            // 等待期间即使话题轮询回包附带匿名 /__status 或通知事件，绝不推进 B 的个人游标
            let ctx_b = state.context.clone();
            let anon_events = vec![
                MessageBusEvent {
                    channel: "/__status".to_string(),
                    message_id: 0,
                    data: serde_json::json!({
                        "/notification/88": 999,
                        "/notification-alert/88": 888,
                        "/topic/100": 12
                    }),
                    ..Default::default()
                },
                MessageBusEvent {
                    channel: "/notification-alert/88".to_string(),
                    message_id: 777,
                    data: serde_json::json!({"topic_id": 1, "post_number": 1}),
                    ..Default::default()
                },
            ];
            let _ = state.process_poll_outcome_if_current(Ok(anon_events), &ctx_b, &event_tx);
            assert_eq!(state.channels.get("/notification/88"), Some(&-1));
            assert_eq!(state.channels.get("/notification-alert/88"), Some(&-1));
            assert_eq!(state.channels.get("/topic/100"), Some(&12));
            assert!(event_rx.try_recv().is_err());

            // 等待期间即使收到 401 也不删个人频道占位
            let _ = state.process_poll_outcome_if_current(
                Err(DiscourseError::Unauthorized),
                &ctx_b,
                &event_tx,
            );
            assert_eq!(state.channels.get("/notification/88"), Some(&-1));
            assert_eq!(state.channels.get("/notification-alert/88"), Some(&-1));

            // 过期上下文或仍无 key 的跨域 ConfigureWithContext 不得解除等待
            state.dispatch_command(
                MessageBusCommand::ConfigureWithContext {
                    long_polling_base_url: Some("https://poll.linux.do".to_string()),
                    shared_session_key: Some("key-a-stale".to_string()),
                    site_origin: "https://linux.do".to_string(),
                    user_id: Some(42),
                    session_epoch: 1,
                },
                Some("https://linux.do"),
            );
            assert!(state.runtime_config.awaiting_shared_session_key);

            state.dispatch_command(
                MessageBusCommand::ConfigureWithContext {
                    long_polling_base_url: Some("https://poll.linux.do".to_string()),
                    shared_session_key: None,
                    site_origin: "https://linux.do".to_string(),
                    user_id: Some(88),
                    session_epoch: 2,
                },
                Some("https://linux.do"),
            );
            assert!(state.runtime_config.awaiting_shared_session_key);

            // 3. 收到匹配 B 上下文且带合法 shared_session_key 的 ConfigureWithContext 后立即恢复
            state.wait_until = Some(tokio::time::Instant::now() + Duration::from_secs(30));
            state.dispatch_command(
                MessageBusCommand::ConfigureWithContext {
                    long_polling_base_url: Some("https://poll.linux.do".to_string()),
                    shared_session_key: Some("key-b".to_string()),
                    site_origin: "https://linux.do".to_string(),
                    user_id: Some(88),
                    session_epoch: 2,
                },
                Some("https://linux.do"),
            );
            assert!(!state.runtime_config.awaiting_shared_session_key);
            assert_eq!(state.wait_until, None);
            let active_resumed: HashMap<String, i64> =
                state.active_poll_channels().into_iter().collect();
            assert_eq!(active_resumed.get("/notification/88"), Some(&-1));
            assert_eq!(active_resumed.get("/notification-alert/88"), Some(&-1));

            // 4. 同 UID 会话代次推进同样清空旧键并重新等待新键；若清除跨域基址（回落主站）则同样解除等待
            state.dispatch_command(
                MessageBusCommand::SetUserWithEpoch {
                    user_id: Some(88),
                    site_origin: "https://linux.do".to_string(),
                    session_epoch: 3,
                },
                Some("https://linux.do"),
            );
            assert!(state.runtime_config.awaiting_shared_session_key);
            assert!(
                !state
                    .active_poll_channels()
                    .iter()
                    .any(|(ch, _)| is_authenticated_account_channel(ch))
            );
            state.dispatch_command(
                MessageBusCommand::ConfigureWithContext {
                    long_polling_base_url: None,
                    shared_session_key: None,
                    site_origin: "https://linux.do".to_string(),
                    user_id: Some(88),
                    session_epoch: 3,
                },
                Some("https://linux.do"),
            );
            assert!(!state.runtime_config.awaiting_shared_session_key);
            assert!(
                state
                    .active_poll_channels()
                    .iter()
                    .any(|(ch, _)| ch == "/notification/88")
            );
        });
    }

    #[test]
    fn spawn_message_bus_cross_origin_switch_suspends_user_polling_until_configure_with_context() {
        use std::sync::{
            Arc,
            atomic::{AtomicU8, Ordering},
        };
        use futures::StreamExt;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        #[derive(Debug, Clone)]
        struct CrossOriginPollReq {
            headers_lower: String,
            body: String,
        }

        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            // 主站 origin（127.0.0.1）与独立跨域长轮询端点（localhost）
            let main_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let main_port = main_listener.local_addr().unwrap().port();
            let poll_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let poll_port = poll_listener.local_addr().unwrap().port();

            let main_origin = format!("http://127.0.0.1:{main_port}");
            let poll_origin = format!("http://localhost:{poll_port}");

            let recorded = Arc::new(std::sync::Mutex::new(Vec::<CrossOriginPollReq>::new()));
            let recorded_c = Arc::clone(&recorded);
            let phase = Arc::new(AtomicU8::new(0));
            let phase_c = Arc::clone(&phase);

            let (a_done_tx, a_done_rx) = tokio::sync::oneshot::channel::<()>();
            let a_done_tx = Arc::new(std::sync::Mutex::new(Some(a_done_tx)));
            let (b_done_tx, b_done_rx) = tokio::sync::oneshot::channel::<()>();
            let b_done_tx = Arc::new(std::sync::Mutex::new(Some(b_done_tx)));

            let poll_srv = tokio::spawn(async move {
                loop {
                    let Ok((mut stream, _)) = poll_listener.accept().await else {
                        break;
                    };
                    let rec = Arc::clone(&recorded_c);
                    let ph = phase_c.load(Ordering::SeqCst);
                    let a_tx = Arc::clone(&a_done_tx);
                    let b_tx = Arc::clone(&b_done_tx);

                    tokio::spawn(async move {
                        let mut buf = Vec::new();
                        let mut tmp = [0u8; 4096];
                        let mut expected_total: Option<usize> = None;
                        loop {
                            let n = stream.read(&mut tmp).await.unwrap_or(0);
                            if n == 0 {
                                break;
                            }
                            buf.extend_from_slice(&tmp[..n]);
                            if expected_total.is_none()
                                && let Some(hdr_end) = buf.windows(4).position(|w| w == b"\r\n\r\n")
                            {
                                let hdr_str = String::from_utf8_lossy(&buf[..hdr_end]);
                                let content_len = hdr_str
                                    .lines()
                                    .find_map(|line| {
                                        let (k, v) = line.split_once(':')?;
                                        k.trim()
                                            .eq_ignore_ascii_case("content-length")
                                            .then(|| v.trim().parse::<usize>().ok())
                                            .flatten()
                                    })
                                    .unwrap_or(0);
                                expected_total = Some(hdr_end + 4 + content_len);
                            }
                            if let Some(total) = expected_total
                                && buf.len() >= total
                            {
                                break;
                            }
                        }
                        let raw_req = String::from_utf8_lossy(&buf).to_string();
                        let (hdr_part, body_part) =
                            raw_req.split_once("\r\n\r\n").unwrap_or((&raw_req, ""));
                        if let Ok(mut g) = rec.lock() {
                            g.push(CrossOriginPollReq {
                                headers_lower: hdr_part.to_ascii_lowercase(),
                                body: body_part.to_string(),
                            });
                        }

                        let body = if ph == 0 {
                            if let Ok(mut g) = a_tx.lock()
                                && let Some(tx) = g.take()
                            {
                                let _ = tx.send(());
                            }
                            r#"[{"channel":"/notification-alert/42","message_id":10,"data":{"topic_id":101,"post_number":1}}]"#
                        } else if hdr_part.to_ascii_lowercase().contains("x-shared-session-key: key_b") {
                            if let Ok(mut g) = b_tx.lock()
                                && let Some(tx) = g.take()
                            {
                                let _ = tx.send(());
                            }
                            r#"[{"channel":"/notification-alert/88","message_id":25,"data":{"topic_id":202,"post_number":2}}]"#
                        } else {
                            // 若未携带 key_b 却收到个人频道轮询，服务端模拟匿名推进 /__status
                            r#"[{"channel":"/__status","data":{"/notification/88":999,"/notification-alert/88":999}}]"#
                        };
                        let raw = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            body.len(),
                            body
                        );
                        let _ = stream.write_all(raw.as_bytes()).await;
                    });
                }
            });

            // main_listener 保持空闲监听即可（确保 origin 端口合法）
            let main_srv = tokio::spawn(async move {
                loop {
                    let Ok((mut stream, _)) = main_listener.accept().await else {
                        break;
                    };
                    let _ = stream.shutdown().await;
                }
            });

            let client = DiscourseClient::new(&main_origin).unwrap();
            client.cookie_store().replace_all(vec![
                linuxdo_core::credentials::StoredCookie {
                    name: "_t".into(),
                    value: "tok_test_logged_in_cross".into(),
                    domain: "127.0.0.1".into(),
                    path: "/".into(),
                    secure: false,
                    http_only: true,
                    expires_at_unix: None,
                },
            ]);
            let (handle, mut event_rx) = spawn_message_bus(&rt, client);

            // 1. 账号 A (uid=42, epoch=1) 使用跨域轮询 + key_a
            handle.set_user_with_epoch(Some(42), &main_origin, 1);
            handle.configure_with_context(
                Some(poll_origin.clone()),
                Some("key_a".to_string()),
                &main_origin,
                Some(42),
                1,
            );
            tokio::time::timeout(Duration::from_secs(5), a_done_rx)
                .await
                .expect("账号 A 应向跨域端点发起轮询")
                .unwrap();
            let ev_a = tokio::time::timeout(Duration::from_secs(5), event_rx.next())
                .await
                .expect("应收到账号 A 提醒")
                .unwrap();
            assert_eq!(ev_a.channel, "/notification-alert/42");

            // 2. 同站切号到 B (uid=88, epoch=2)，此时尚无 B 的 ConfigureWithContext
            phase.store(1, Ordering::SeqCst);
            handle.set_user_with_epoch(Some(88), &main_origin, 2);
            // 投递一个旧账号 A 的延迟回填（必须被忽略且不得解除等待）
            handle.configure_with_context(
                Some(poll_origin.clone()),
                Some("key_a_late".to_string()),
                &main_origin,
                Some(42),
                1,
            );

            // 等待超过防抖窗口（600ms），确认绝不以匿名请求向跨域端点订阅 B 的个人通知频道
            tokio::time::sleep(Duration::from_millis(800)).await;
            {
                let reqs = recorded.lock().unwrap();
                assert!(
                    reqs.iter().all(|r| !r.body.contains("88")),
                    "shared_session_key 就绪前绝不得以匿名请求订阅 B 的个人频道: {reqs:?}"
                );
            }

            // 3. 收到匹配 B 上下文的 ConfigureWithContext 后，立即恢复并用 key_b + 初始游标 -1 拉取
            handle.configure_with_context(
                Some(poll_origin),
                Some("key_b".to_string()),
                &main_origin,
                Some(88),
                2,
            );
            tokio::time::timeout(Duration::from_secs(5), b_done_rx)
                .await
                .expect("收到新配置后应立即恢复跨域轮询")
                .unwrap();
            let ev_b = tokio::time::timeout(Duration::from_secs(5), event_rx.next())
                .await
                .expect("应收到账号 B 精准提醒事件")
                .unwrap();
            assert_eq!(ev_b.channel, "/notification-alert/88");
            assert_eq!(ev_b.message_id, 25);
            assert_eq!(ev_b.user_id, Some(88));
            assert_eq!(ev_b.session_epoch, 2);

            let last_req = recorded.lock().unwrap().last().cloned().unwrap();
            assert!(
                last_req.headers_lower.contains("x-shared-session-key: key_b"),
                "恢复后应携带新账号 key_b: {}",
                last_req.headers_lower
            );
            assert!(
                last_req.body.contains("%2Fnotification-alert%2F88=-1")
                    || last_req.body.contains("/notification-alert/88=-1"),
                "等待期间未推进匿名游标，恢复后应仍以 -1 起始: {}",
                last_req.body
            );

            handle.stop();
            poll_srv.abort();
            main_srv.abort();
        });
    }

    #[test]
    fn same_uid_credential_epoch_update_retires_old_polls_and_keys_while_preserving_trusted_cursors()
    {
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let (event_tx, mut event_rx) = futures_mpsc::unbounded();
            let mut state = MessageBusLoopState::new(
                "ffffffffffffffffffffffffffffffff".to_string(),
                "https://linux.do",
            );

            // 1. 登录 UID=42 (session_epoch=1, credential_epoch=1) 并配置跨域键 key-cred-1
            state.dispatch_command(
                MessageBusCommand::SetUserSession {
                    user_id: Some(42),
                    site_origin: "https://linux.do".to_string(),
                    session_epoch: 1,
                    credential_epoch: 1,
                },
                Some("https://linux.do"),
            );
            state.dispatch_command(
                MessageBusCommand::ConfigureWithFullContext {
                    long_polling_base_url: Some("https://poll.linux.do".to_string()),
                    shared_session_key: Some("key-cred-1".to_string()),
                    site_origin: "https://linux.do".to_string(),
                    user_id: Some(42),
                    session_epoch: 1,
                    credential_epoch: 1,
                },
                Some("https://linux.do"),
            );
            assert!(!state.runtime_config.awaiting_shared_session_key);

            // 推进同 UID 个人通知游标到非负可信位点 150 / 42
            let ctx_cred_1 = state.context.clone();
            let _ = state.process_poll_outcome_if_current(
                Ok(vec![
                    MessageBusEvent {
                        channel: "/notification/42".to_string(),
                        message_id: 150,
                        data: serde_json::json!({"unread_notifications": 1}),
                        ..Default::default()
                    },
                    MessageBusEvent {
                        channel: "/notification-alert/42".to_string(),
                        message_id: 42,
                        data: serde_json::json!({"topic_id": 11, "post_number": 2}),
                        ..Default::default()
                    },
                ]),
                &ctx_cred_1,
                &event_tx,
            );
            assert_eq!(state.channels.get("/notification/42"), Some(&150));
            assert_eq!(state.channels.get("/notification-alert/42"), Some(&42));
            while event_rx.try_recv().is_ok() {}

            // 模拟旧凭据失效期间曾触发过 404 冷却与 401 退订
            state.consecutive_404 = 2;
            state.fail_count = 3;
            state.wait_until = Some(tokio::time::Instant::now() + Duration::from_secs(1800));
            let _ = state.process_poll_outcome_if_current(
                Err(DiscourseError::Unauthorized),
                &ctx_cred_1,
                &event_tx,
            );
            assert!(!state.channels.contains_key("/notification/42"));

            // 2. 同站同 UID 续授新凭据（session_epoch 保持 1 不变，credential_epoch 推进为 2）
            state.dispatch_command(
                MessageBusCommand::SetUserSession {
                    user_id: Some(42),
                    site_origin: "https://linux.do".to_string(),
                    session_epoch: 1,
                    credential_epoch: 2,
                },
                Some("https://linux.do"),
            );
            assert_eq!(state.context.credential_epoch, 2);
            assert!(state.context.internal_poll_gen > ctx_cred_1.internal_poll_gen);
            assert_eq!(state.runtime_config.shared_session_key, None);
            assert!(state.runtime_config.awaiting_shared_session_key);
            assert_eq!(state.fail_count, 0);
            assert_eq!(state.consecutive_404, 0);
            assert!(
                state
                    .wait_until
                    .is_none_or(|t| t <= tokio::time::Instant::now() + Duration::from_secs(2))
            );
            // 同 UID 非负可信游标完整保留，绝不跌回 -1
            assert_eq!(state.channels.get("/notification/42"), Some(&150));
            assert_eq!(state.channels.get("/notification-alert/42"), Some(&42));
            assert!(
                !state
                    .active_poll_channels()
                    .iter()
                    .any(|(ch, _)| is_authenticated_account_channel(ch))
            );

            // 3. 旧凭据代次 (credential_epoch=1) 遗留的轮询结果与旧配置回包必须全部被拦截
            let stale_poll = state.process_poll_outcome_if_current(
                Ok(vec![MessageBusEvent {
                    channel: "/notification-alert/42".to_string(),
                    message_id: 999,
                    data: serde_json::json!({"topic_id": 99}),
                    ..Default::default()
                }]),
                &ctx_cred_1,
                &event_tx,
            );
            assert!(stale_poll.is_none());
            assert!(event_rx.try_recv().is_err());
            assert_eq!(state.channels.get("/notification-alert/42"), Some(&42));

            state.dispatch_command(
                MessageBusCommand::ConfigureWithFullContext {
                    long_polling_base_url: Some("https://poll.linux.do".to_string()),
                    shared_session_key: Some("key-cred-1-late".to_string()),
                    site_origin: "https://linux.do".to_string(),
                    user_id: Some(42),
                    session_epoch: 1,
                    credential_epoch: 1,
                },
                Some("https://linux.do"),
            );
            assert_eq!(state.runtime_config.shared_session_key, None);
            assert!(state.runtime_config.awaiting_shared_session_key);

            // 未带 credential_epoch 的旧式 ConfigureWithContext（隐含 0）也必须被拒
            state.dispatch_command(
                MessageBusCommand::ConfigureWithContext {
                    long_polling_base_url: Some("https://poll.linux.do".to_string()),
                    shared_session_key: Some("key-legacy-0".to_string()),
                    site_origin: "https://linux.do".to_string(),
                    user_id: Some(42),
                    session_epoch: 1,
                },
                Some("https://linux.do"),
            );
            assert_eq!(state.runtime_config.shared_session_key, None);
            assert!(state.runtime_config.awaiting_shared_session_key);

            // 4. 同 UID 新凭据代次 (credential_epoch=2) 的配置到达后立即恢复，并保留原游标 150 / 42
            state.dispatch_command(
                MessageBusCommand::ConfigureWithFullContext {
                    long_polling_base_url: Some("https://poll.linux.do".to_string()),
                    shared_session_key: Some("key-cred-2".to_string()),
                    site_origin: "https://linux.do".to_string(),
                    user_id: Some(42),
                    session_epoch: 1,
                    credential_epoch: 2,
                },
                Some("https://linux.do"),
            );
            assert!(!state.runtime_config.awaiting_shared_session_key);
            assert_eq!(
                state.runtime_config.shared_session_key.as_deref(),
                Some("key-cred-2")
            );
            let active_resumed: HashMap<String, i64> =
                state.active_poll_channels().into_iter().collect();
            assert_eq!(active_resumed.get("/notification/42"), Some(&150));
            assert_eq!(active_resumed.get("/notification-alert/42"), Some(&42));

            // 再次同 UID 直接更新 credential_epoch=3（未经过 401）：同样清键等待并保留既有游标
            state.dispatch_command(
                MessageBusCommand::SetUserSession {
                    user_id: Some(42),
                    site_origin: "https://linux.do".to_string(),
                    session_epoch: 1,
                    credential_epoch: 3,
                },
                Some("https://linux.do"),
            );
            assert_eq!(state.runtime_config.shared_session_key, None);
            assert!(state.runtime_config.awaiting_shared_session_key);
            assert_eq!(state.channels.get("/notification/42"), Some(&150));
            assert_eq!(state.channels.get("/notification-alert/42"), Some(&42));

            // 5. 真正换人（UID=88）时按正常新身份重置频道游标为 -1
            state.dispatch_command(
                MessageBusCommand::SetUserSession {
                    user_id: Some(88),
                    site_origin: "https://linux.do".to_string(),
                    session_epoch: 2,
                    credential_epoch: 1,
                },
                Some("https://linux.do"),
            );
            assert_eq!(state.channels.get("/notification/42"), None);
            assert_eq!(state.channels.get("/notification/88"), Some(&-1));
            assert_eq!(state.channels.get("/notification-alert/88"), Some(&-1));
        });
    }

    #[test]
    fn spawn_message_bus_same_uid_credential_epoch_update_resumes_from_preserved_cursor() {
        use std::sync::{
            Arc,
            atomic::{AtomicU8, Ordering},
        };
        use futures::StreamExt;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        #[derive(Debug, Clone)]
        struct RecordedCrossReq {
            headers_lower: String,
            body: String,
        }

        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let main_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let main_port = main_listener.local_addr().unwrap().port();
            let poll_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let poll_port = poll_listener.local_addr().unwrap().port();

            let main_origin = format!("http://127.0.0.1:{main_port}");
            let poll_origin = format!("http://localhost:{poll_port}");

            let recorded = Arc::new(std::sync::Mutex::new(Vec::<RecordedCrossReq>::new()));
            let recorded_c = Arc::clone(&recorded);
            let phase = Arc::new(AtomicU8::new(0));
            let phase_c = Arc::clone(&phase);

            let (cred1_done_tx, cred1_done_rx) = tokio::sync::oneshot::channel::<()>();
            let cred1_done_tx = Arc::new(std::sync::Mutex::new(Some(cred1_done_tx)));
            let (cred2_done_tx, cred2_done_rx) = tokio::sync::oneshot::channel::<()>();
            let cred2_done_tx = Arc::new(std::sync::Mutex::new(Some(cred2_done_tx)));

            let poll_srv = tokio::spawn(async move {
                loop {
                    let Ok((mut stream, _)) = poll_listener.accept().await else {
                        break;
                    };
                    let rec = Arc::clone(&recorded_c);
                    let ph = phase_c.load(Ordering::SeqCst);
                    let c1_tx = Arc::clone(&cred1_done_tx);
                    let c2_tx = Arc::clone(&cred2_done_tx);

                    tokio::spawn(async move {
                        let mut buf = Vec::new();
                        let mut tmp = [0u8; 4096];
                        let mut expected_total: Option<usize> = None;
                        loop {
                            let n = stream.read(&mut tmp).await.unwrap_or(0);
                            if n == 0 {
                                break;
                            }
                            buf.extend_from_slice(&tmp[..n]);
                            if expected_total.is_none()
                                && let Some(hdr_end) = buf.windows(4).position(|w| w == b"\r\n\r\n")
                            {
                                let hdr_str = String::from_utf8_lossy(&buf[..hdr_end]);
                                let content_len = hdr_str
                                    .lines()
                                    .find_map(|line| {
                                        let (k, v) = line.split_once(':')?;
                                        k.trim()
                                            .eq_ignore_ascii_case("content-length")
                                            .then(|| v.trim().parse::<usize>().ok())
                                            .flatten()
                                    })
                                    .unwrap_or(0);
                                expected_total = Some(hdr_end + 4 + content_len);
                            }
                            if let Some(total) = expected_total
                                && buf.len() >= total
                            {
                                break;
                            }
                        }
                        let raw_req = String::from_utf8_lossy(&buf).to_string();
                        let (hdr_part, body_part) =
                            raw_req.split_once("\r\n\r\n").unwrap_or((&raw_req, ""));
                        let hdr_lower = hdr_part.to_ascii_lowercase();
                        if let Ok(mut g) = rec.lock() {
                            g.push(RecordedCrossReq {
                                headers_lower: hdr_lower.clone(),
                                body: body_part.to_string(),
                            });
                        }

                        let body = if ph == 0 {
                            if let Ok(mut g) = c1_tx.lock()
                                && let Some(tx) = g.take()
                            {
                                let _ = tx.send(());
                            }
                            r#"[{"channel":"/notification-alert/42","message_id":30,"data":{"topic_id":500,"post_number":1}}]"#
                        } else if hdr_lower.contains("x-shared-session-key: key_cred_2") {
                            if let Ok(mut g) = c2_tx.lock()
                                && let Some(tx) = g.take()
                            {
                                let _ = tx.send(());
                            }
                            r#"[{"channel":"/notification-alert/42","message_id":31,"data":{"topic_id":500,"post_number":2}}]"#
                        } else {
                            r#"[]"#
                        };
                        let raw = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            body.len(),
                            body
                        );
                        let _ = stream.write_all(raw.as_bytes()).await;
                    });
                }
            });

            let main_srv = tokio::spawn(async move {
                loop {
                    let Ok((mut stream, _)) = main_listener.accept().await else {
                        break;
                    };
                    let _ = stream.shutdown().await;
                }
            });

            let client = DiscourseClient::new(&main_origin).unwrap();
            client.cookie_store().replace_all(vec![
                linuxdo_core::credentials::StoredCookie {
                    name: "_t".into(),
                    value: "tok_test_logged_in_cred".into(),
                    domain: "127.0.0.1".into(),
                    path: "/".into(),
                    secure: false,
                    http_only: true,
                    expires_at_unix: None,
                },
            ]);
            let (handle, mut event_rx) = spawn_message_bus(&rt, client);

            // 1. 凭据代次 1：收到 message_id=30，建立同 UID 可信游标
            handle.set_user_session(Some(42), &main_origin, 1, 1);
            handle.configure_with_full_context(
                Some(poll_origin.clone()),
                Some("key_cred_1".to_string()),
                &main_origin,
                Some(42),
                1,
                1,
            );
            tokio::time::timeout(Duration::from_secs(5), cred1_done_rx)
                .await
                .expect("凭据代次 1 应发起轮询")
                .unwrap();
            let ev1 = tokio::time::timeout(Duration::from_secs(5), event_rx.next())
                .await
                .expect("应收到凭据代次 1 事件")
                .unwrap();
            assert_eq!(ev1.message_id, 30);

            // 2. 同 UID 更新 credential_epoch=2（session_epoch 仍为 1）：清旧键、暂停个人频道，拒绝旧配置
            phase.store(1, Ordering::SeqCst);
            let count_before_switch = recorded.lock().unwrap().len();
            handle.set_user_session(Some(42), &main_origin, 1, 2);
            handle.configure_with_full_context(
                Some(poll_origin.clone()),
                Some("key_cred_1_late".to_string()),
                &main_origin,
                Some(42),
                1,
                1,
            );

            tokio::time::sleep(Duration::from_millis(800)).await;
            {
                let reqs = recorded.lock().unwrap();
                assert_eq!(
                    reqs.len(),
                    count_before_switch,
                    "新凭据代次 shared_session_key 就绪前绝不得以旧键或匿名发起个人频道轮询: {reqs:?}"
                );
            }

            // 3. 收到匹配 credential_epoch=2 的新配置后立即恢复，且请求体携带原可信游标 30 而非 -1
            handle.configure_with_full_context(
                Some(poll_origin),
                Some("key_cred_2".to_string()),
                &main_origin,
                Some(42),
                1,
                2,
            );
            tokio::time::timeout(Duration::from_secs(5), cred2_done_rx)
                .await
                .expect("收到凭据代次 2 新配置后应立即恢复轮询")
                .unwrap();
            let ev2 = tokio::time::timeout(Duration::from_secs(5), event_rx.next())
                .await
                .expect("应收到凭据代次 2 新提醒")
                .unwrap();
            assert_eq!(ev2.message_id, 31);
            assert_eq!(ev2.user_id, Some(42));
            assert_eq!(ev2.session_epoch, 1);

            let last_req = recorded.lock().unwrap().last().cloned().unwrap();
            assert!(
                last_req.headers_lower.contains("x-shared-session-key: key_cred_2"),
                "恢复后应携带新凭据键 key_cred_2: {}",
                last_req.headers_lower
            );
            assert!(
                last_req.body.contains("%2Fnotification-alert%2F42=30")
                    || last_req.body.contains("/notification-alert/42=30"),
                "同 UID 更新 credential_epoch 后恢复轮询必须保留原可信游标 30，绝不重置为 -1: {}",
                last_req.body
            );

            handle.stop();
            poll_srv.abort();
            main_srv.abort();
        });
    }

    #[test]
    fn apply_message_bus_events_with_context_reports_established_and_reused_cursors()
    {
        use crate::api_models::parse_message_bus_cursor_established_payload;

        let mut channels = HashMap::from([
            ("/notification/42".to_string(), -1_i64),
            ("/notification-alert/42".to_string(), -1_i64),
            ("/topic/100".to_string(), -1_i64),
        ]);
        let live_ctx = MessageBusContextSnapshot {
            site_origin: "https://linux.do".to_string(),
            user_id: Some(42),
            session_epoch: 3,
            credential_epoch: 5,
        };
        let stale_ctx = MessageBusContextSnapshot {
            credential_epoch: 4,
            ..live_ctx.clone()
        };

        let first_status = vec![MessageBusEvent {
            channel: "/__status".to_string(),
            message_id: 0,
            data: serde_json::json!({
                "/notification/42": 0,
                "/notification-alert/42": 88,
                "/topic/100": 12,
            }),
            ..Default::default()
        }];

        // 1. 过期上下文被拦截，绝不发出基线确立事件
        let (stale_forwarded, stale_adv) = apply_message_bus_events_with_context(
            &mut channels,
            first_status.clone(),
            &stale_ctx,
            &live_ctx,
        );
        assert!(stale_forwarded.is_empty());
        assert!(!stale_adv);
        assert_eq!(channels.get("/notification/42"), Some(&-1));

        // 2. 首次从 < 0 推进个人频道游标到 >= 0 时，发出合成基线确立事件（不含 /topic/100）
        let (forwarded, advanced) = apply_message_bus_events_with_context(
            &mut channels,
            first_status,
            &live_ctx,
            &live_ctx,
        );
        assert!(advanced);
        assert_eq!(forwarded.len(), 1);
        assert_eq!(forwarded[0].channel, MESSAGE_BUS_CURSOR_ESTABLISHED_CHANNEL);
        assert_eq!(forwarded[0].site_origin, "https://linux.do");
        assert_eq!(forwarded[0].user_id, Some(42));
        assert_eq!(forwarded[0].session_epoch, 3);
        let payload = parse_message_bus_cursor_established_payload(&forwarded[0].data).unwrap();
        assert_eq!(payload.site_origin, "https://linux.do");
        assert_eq!(payload.user_id, Some(42));
        assert_eq!(payload.session_epoch, 3);
        assert_eq!(payload.credential_epoch, 5);
        assert_eq!(payload.cursors.len(), 2);
        assert_eq!(payload.cursors.get("/notification/42"), Some(&0));
        assert_eq!(payload.cursors.get("/notification-alert/42"), Some(&88));
        assert!(!payload.cursors.contains_key("/topic/100"));

        // 3. 已有可信游标也明确回执，供上层决定是否回补。
        let follow_status = vec![MessageBusEvent {
            channel: "/__status".to_string(),
            message_id: 0,
            data: serde_json::json!({
                "/notification/42": 5,
                "/notification-alert/42": 90,
            }),
            ..Default::default()
        }];
        let (forwarded_2, advanced_2) = apply_message_bus_events_with_context(
            &mut channels,
            follow_status,
            &live_ctx,
            &live_ctx,
        );
        assert!(advanced_2);
        assert_eq!(forwarded_2[0].channel, MESSAGE_BUS_CURSOR_ESTABLISHED_CHANNEL);
        assert_eq!(channels.get("/notification/42"), Some(&5));
        assert_eq!(channels.get("/notification-alert/42"), Some(&90));

        // 4. skip_account_notifications=true 时不推进也不发合成事件
        let mut paused_channels = HashMap::from([("/notification/42".to_string(), -1_i64)]);
        let (paused_fwd, paused_adv) = apply_message_bus_events_with_context_filtered(
            &mut paused_channels,
            vec![MessageBusEvent {
                channel: "/__status".to_string(),
                message_id: 0,
                data: serde_json::json!({ "/notification/42": 10 }),
                ..Default::default()
            }],
            &live_ctx,
            &live_ctx,
            true,
        );
        assert!(paused_fwd.is_empty());
        assert!(!paused_adv);
        assert_eq!(paused_channels.get("/notification/42"), Some(&-1));
    }

    #[test]
    fn spawn_message_bus_emits_cursor_established_event_after_initial_status() {
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        };
        use futures::StreamExt;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use crate::api_models::parse_message_bus_cursor_established_payload;

        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = listener.local_addr().unwrap().port();
            let hits = Arc::new(AtomicUsize::new(0));
            let hits_c = Arc::clone(&hits);

            let server = tokio::spawn(async move {
                loop {
                    let Ok((mut stream, _)) = listener.accept().await else {
                        break;
                    };
                    let idx = hits_c.fetch_add(1, Ordering::SeqCst);
                    tokio::spawn(async move {
                        let mut buf = [0u8; 4096];
                        let _ = stream.read(&mut buf).await;
                        let body = if idx == 0 {
                            r#"[{"channel":"/__status","data":{"/notification/42":120,"/notification-alert/42":55}}]"#
                        } else {
                            r#"[{"channel":"/notification-alert/42","message_id":56,"data":{"topic_id":77,"post_number":3}}]"#
                        };
                        let raw = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            body.len(),
                            body
                        );
                        let _ = stream.write_all(raw.as_bytes()).await;
                    });
                }
            });

            let base = format!("http://127.0.0.1:{port}");
            let client = DiscourseClient::new(&base).unwrap();
            client.cookie_store().replace_all(vec![
                linuxdo_core::credentials::StoredCookie {
                    name: "_t".into(),
                    value: "tok_test_logged_in".into(),
                    domain: "127.0.0.1".into(),
                    path: "/".into(),
                    secure: false,
                    http_only: true,
                    expires_at_unix: None,
                },
            ]);
            let (handle, mut event_rx) = spawn_message_bus(&rt, client);
            handle.set_user_session(Some(42), &base, 2, 7);

            let ev_established = tokio::time::timeout(Duration::from_secs(5), event_rx.next())
                .await
                .expect("首轮 /__status 建立基线后应发出 cursor_established 合成事件")
                .unwrap();
            assert_eq!(ev_established.channel, MESSAGE_BUS_CURSOR_ESTABLISHED_CHANNEL);
            assert_eq!(ev_established.site_origin, base);
            assert_eq!(ev_established.user_id, Some(42));
            assert_eq!(ev_established.session_epoch, 2);
            let payload =
                parse_message_bus_cursor_established_payload(&ev_established.data).unwrap();
            assert_eq!(payload.credential_epoch, 7);
            assert_eq!(payload.cursors.get("/notification/42"), Some(&120));
            assert_eq!(payload.cursors.get("/notification-alert/42"), Some(&55));

            let ev_alert = tokio::time::timeout(Duration::from_secs(5), event_rx.next())
                .await
                .expect("后续轮询应收到业务提醒事件")
                .unwrap();
            assert_eq!(ev_alert.channel, "/notification-alert/42");
            assert_eq!(ev_alert.message_id, 56);

            handle.stop();
            server.abort();
        });
    }

    #[test]
    fn topic_channels_pair_maintenance_and_missing_companion_repair() {
        let mut channels = HashMap::from([("/notification/42".to_string(), 15_i64)]);
        assert!(update_topic_channels(&mut channels, Some(100)));
        assert_eq!(channels.get("/topic/100"), Some(&-1));
        assert_eq!(channels.get("/topic/100/reactions"), Some(&-1));

        // 推进主频道游标后仅移除 reactions 同伴：再次设同话题必须保留主频道非负游标并只补同伴
        channels.insert("/topic/100".to_string(), 88);
        channels.remove("/topic/100/reactions");
        assert!(update_topic_channels(&mut channels, Some(100)));
        assert_eq!(channels.get("/topic/100"), Some(&88));
        assert_eq!(channels.get("/topic/100/reactions"), Some(&-1));

        // 同话题双频道完整时应幂等
        assert!(!update_topic_channels(&mut channels, Some(100)));
        assert_eq!(channels.get("/topic/100"), Some(&88));

        // 成对退订仅清理 /topic/*，保留个人频道
        assert!(update_topic_channels(&mut channels, None));
        assert!(!channels.contains_key("/topic/100"));
        assert!(!channels.contains_key("/topic/100/reactions"));
        assert_eq!(channels.get("/notification/42"), Some(&15));
    }

    #[test]
    fn channel_gen_fence_blocks_topic_aba_duplicate_and_unsubscribed_events() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let mut state = MessageBusLoopState::new(
                "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb".to_string(),
                "https://linux.do",
            );
            state.dispatch_command(
                MessageBusCommand::SetUserSession {
                    user_id: Some(42),
                    site_origin: "https://linux.do".to_string(),
                    session_epoch: 1,
                    credential_epoch: 1,
                },
                Some("https://linux.do"),
            );
            state.dispatch_command(MessageBusCommand::SetTopic(Some(100)), Some("https://linux.do"));

            // 记录 topic 100 发出时的 poll 上下文与频道代次快照
            let poll_ctx = state.context.clone();
            let poll_snapshot = state.active_poll_channels();
            let poll_gens = state.snapshot_poll_channel_gens(&poll_snapshot);

            // 轮询期间发生 A(100) -> B(200) -> A(100) 切换，/topic/100* 获得新代次而 /notification/42 不变
            state.dispatch_command(MessageBusCommand::SetTopic(Some(200)), Some("https://linux.do"));
            state.dispatch_command(MessageBusCommand::SetTopic(Some(100)), Some("https://linux.do"));
            assert_ne!(poll_gens.get("/topic/100"), state.channel_gens.get("/topic/100"));
            assert_eq!(
                poll_gens.get("/notification/42"),
                state.channel_gens.get("/notification/42")
            );

            let (event_tx, mut event_rx) = futures_mpsc::unbounded();
            let incoming = vec![
                MessageBusEvent {
                    channel: "/__status".to_string(),
                    message_id: 0,
                    data: serde_json::json!({
                        "/topic/100": 99,
                        "/notification/42": 10,
                        "/notification-alert/42": 20,
                    }),
                    ..Default::default()
                },
                MessageBusEvent {
                    channel: "/topic/100".to_string(),
                    message_id: 100,
                    data: serde_json::json!({"type": "liked", "id": 501}),
                    ..Default::default()
                },
                MessageBusEvent {
                    channel: "/unsubscribed".to_string(),
                    message_id: 5,
                    data: serde_json::json!({}),
                    ..Default::default()
                },
                MessageBusEvent {
                    channel: "/notification/42".to_string(),
                    message_id: 11,
                    data: serde_json::json!({"unread_notifications": 2}),
                    ..Default::default()
                },
                // 重复的旧 message_id（<= 11）必须被过滤
                MessageBusEvent {
                    channel: "/notification/42".to_string(),
                    message_id: 11,
                    data: serde_json::json!({"unread_notifications": 99}),
                    ..Default::default()
                },
            ];

            let _ = state.process_poll_outcome_with_gens(
                Ok(incoming),
                &poll_ctx,
                Some(&poll_gens),
                &event_tx,
            );

            // 旧 /topic/100 游标不得被推进到 99，且事件被丢弃；未变更的通知频道照常生效并去重
            assert_eq!(state.channels.get("/topic/100"), Some(&-1));
            assert_eq!(state.channels.get("/notification/42"), Some(&11));

            let ev1 = event_rx.try_recv().unwrap();
            assert_eq!(ev1.channel, MESSAGE_BUS_CURSOR_ESTABLISHED_CHANNEL);
            let ev2 = event_rx.try_recv().unwrap();
            assert_eq!(ev2.channel, "/notification/42");
            assert_eq!(ev2.message_id, 11);
            assert!(event_rx.try_recv().is_err());
        });
    }

    #[test]
    fn topic_list_tracking_handles_guest_auth_401_recovery_and_handoff_isolation() {
        use crate::api_models::parse_message_bus_cursor_established_payload;

        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let mut state = MessageBusLoopState::new(
                "cccccccccccccccccccccccccccccccc".to_string(),
                "https://linux.do",
            );
            state.dispatch_command(
                MessageBusCommand::SetTopicListTrackingEnabled(true),
                Some("https://linux.do"),
            );
            // 匿名模式仅订阅公开 /latest
            assert_eq!(state.channels.get("/latest"), Some(&-1));
            assert!(!state.channels.contains_key("/new"));
            assert!(!state.channels.contains_key("/unread"));

            // 登录后补全 /new, /unread, /unread/42 与双通知频道
            state.dispatch_command(
                MessageBusCommand::SetUserSession {
                    user_id: Some(42),
                    site_origin: "https://linux.do".to_string(),
                    session_epoch: 1,
                    credential_epoch: 1,
                },
                Some("https://linux.do"),
            );
            for ch in [
                "/latest",
                "/new",
                "/unread",
                "/unread/42",
                "/notification/42",
                "/notification-alert/42",
            ] {
                assert_eq!(state.channels.get(ch), Some(&-1), "missing {ch}");
            }

            // 建立状态游标：交接事件严格仅含两个个人通知频道，不得受 /unread/42 干扰
            let ctx = state.context.clone();
            let poll_gens = state.snapshot_poll_channel_gens(&state.active_poll_channels());
            let (event_tx, mut event_rx) = futures_mpsc::unbounded();
            let _ = state.process_poll_outcome_with_gens(
                Ok(vec![MessageBusEvent {
                    channel: "/__status".to_string(),
                    message_id: 0,
                    data: serde_json::json!({
                        "/latest": 5,
                        "/new": 8,
                        "/unread": 12,
                        "/unread/42": 19,
                        "/notification/42": 30,
                        "/notification-alert/42": 40,
                    }),
                    ..Default::default()
                }]),
                &ctx,
                Some(&poll_gens),
                &event_tx,
            );
            let est = event_rx.try_recv().unwrap();
            assert_eq!(est.channel, MESSAGE_BUS_CURSOR_ESTABLISHED_CHANNEL);
            let payload = parse_message_bus_cursor_established_payload(&est.data).unwrap();
            assert_eq!(payload.cursors.len(), 2);
            assert!(!payload.cursors.contains_key("/unread/42"));

            // 切号暂停应同步暂停 /new, /unread, /unread/42 与通知频道，保留公开 /latest
            state.dispatch_command(
                MessageBusCommand::SetPausedForAccountSwitch(true),
                Some("https://linux.do"),
            );
            let paused_active: HashMap<String, i64> =
                state.active_poll_channels().into_iter().collect();
            assert_eq!(paused_active.get("/latest"), Some(&5));
            assert!(!paused_active.contains_key("/new"));
            assert!(!paused_active.contains_key("/unread/42"));
            assert!(!paused_active.contains_key("/notification/42"));
            state.dispatch_command(
                MessageBusCommand::SetPausedForAccountSwitch(false),
                Some("https://linux.do"),
            );

            // 401 暂退移除所有认证频道但保留非负游标；同 UID 续授恢复全部非负游标
            let _ = state.process_poll_outcome_if_current(
                Err(DiscourseError::Unauthorized),
                &ctx,
                &event_tx,
            );
            assert_eq!(state.channels.get("/latest"), Some(&5));
            assert!(!state.channels.contains_key("/unread/42"));
            assert!(!state.channels.contains_key("/notification/42"));

            state.dispatch_command(
                MessageBusCommand::SetUserSession {
                    user_id: Some(42),
                    site_origin: "https://linux.do".to_string(),
                    session_epoch: 1,
                    credential_epoch: 2,
                },
                Some("https://linux.do"),
            );
            assert_eq!(state.channels.get("/new"), Some(&8));
            assert_eq!(state.channels.get("/unread"), Some(&12));
            assert_eq!(state.channels.get("/unread/42"), Some(&19));
            assert_eq!(state.channels.get("/notification/42"), Some(&30));
        });
    }

    #[test]
    fn transport_gen_fences_stale_polls_and_requires_new_gen_poll_for_dual_baseline_ready() {
        let rt = Runtime::new().unwrap();
        rt.block_on(async {
            let shared_ready = Arc::new(RwLock::new(None));
            let mut state = MessageBusLoopState::new_with_shared_baseline(
                "cid-tgen".to_string(),
                "https://linux.do",
                Arc::clone(&shared_ready),
            );
            let (event_tx, mut event_rx) = futures_mpsc::unbounded();

            state.dispatch_command(
                MessageBusCommand::SetUserSession {
                    user_id: Some(77),
                    site_origin: "https://linux.do".to_string(),
                    session_epoch: 1,
                    credential_epoch: 1,
                },
                Some("https://linux.do"),
            );
            state.dispatch_command(
                MessageBusCommand::ConfigureWithFullContext {
                    long_polling_base_url: Some("https://ping.ldstatic.com".to_string()),
                    shared_session_key: Some("k1".to_string()),
                    site_origin: "https://linux.do".to_string(),
                    user_id: Some(77),
                    session_epoch: 1,
                    credential_epoch: 1,
                },
                Some("https://linux.do"),
            );
            let ctx_gen_1 = state.context.clone();
            let poll_gens_1 = state.channel_gens.clone();

            // 在 gen_1 上通过 /__status 确立双个人游标 -> dual_baseline_ready 立刻可用并绑定 transport_gen
            let _ = state.process_poll_outcome_with_gens(
                Ok(vec![MessageBusEvent {
                    channel: "/__status".to_string(),
                    message_id: 0,
                    data: serde_json::json!({
                        "/notification/77": 100,
                        "/notification-alert/77": 200
                    }),
                    ..Default::default()
                }]),
                &ctx_gen_1,
                Some(&poll_gens_1),
                &event_tx,
            );
            let est_1 = event_rx.try_recv().unwrap();
            let p1 = parse_message_bus_cursor_established_payload(&est_1.data).unwrap();
            assert_eq!(p1.transport_gen, ctx_gen_1.transport_gen);
            assert!(!p1.via_inherited_poll_confirm);
            assert_eq!(
                shared_ready.read().unwrap().as_ref().map(|s| (
                    s.transport_gen,
                    s.notification_cursor,
                    s.alert_cursor
                )),
                Some((ctx_gen_1.transport_gen, 100, 200))
            );

            // 模拟发出第二个 in-flight gen_1 请求期间，Configure 更换 shared_session_key = k2 -> 推进 transport_gen
            let stale_gen1_ctx = state.context.clone();
            let stale_gen1_ch_gens = state.channel_gens.clone();
            state.dispatch_command(
                MessageBusCommand::ConfigureWithFullContext {
                    long_polling_base_url: Some("https://ping.ldstatic.com".to_string()),
                    shared_session_key: Some("k2".to_string()),
                    site_origin: "https://linux.do".to_string(),
                    user_id: Some(77),
                    session_epoch: 1,
                    credential_epoch: 1,
                },
                Some("https://linux.do"),
            );
            // 换 key 后可信双游标保留在 self.channels，但新 transport_gen 的 dual_baseline_ready 必须清空为 None
            assert_eq!(state.channels.get("/notification/77"), Some(&100));
            assert_eq!(state.channels.get("/notification-alert/77"), Some(&200));
            assert!(shared_ready.read().unwrap().is_none());

            // 迟到旧 transport_gen 轮询携更老或错误游标回来必须被彻底拦截
            assert!(state
                .process_poll_outcome_with_gens(
                    Ok(vec![MessageBusEvent {
                        channel: "/__status".to_string(),
                        message_id: 0,
                        data: serde_json::json!({
                            "/notification/77": 999,
                            "/notification-alert/77": 999
                        }),
                        ..Default::default()
                    }]),
                    &stale_gen1_ctx,
                    Some(&stale_gen1_ch_gens),
                    &event_tx,
                )
                .is_none());
            assert_eq!(state.channels.get("/notification/77"), Some(&100));
            assert!(shared_ready.read().unwrap().is_none());

            // 新 transport_gen 的首个成功 poll（即便空事件 Ok(vec![])）确认继承双游标就绪
            let ctx_gen_2 = state.context.clone();
            assert!(ctx_gen_2.transport_gen > ctx_gen_1.transport_gen);
            let _ = state.process_poll_outcome_with_gens(
                Ok(Vec::new()),
                &ctx_gen_2,
                Some(&state.channel_gens.clone()),
                &event_tx,
            );
            let est_2 = event_rx.try_recv().unwrap();
            let p2 = parse_message_bus_cursor_established_payload(&est_2.data).unwrap();
            assert_eq!(p2.transport_gen, ctx_gen_2.transport_gen);
            assert!(p2.via_inherited_poll_confirm);
            // 可重复读取快照而不被独占消费清除
            let snap_first = shared_ready.read().unwrap().clone().unwrap();
            let snap_second = shared_ready.read().unwrap().clone().unwrap();
            assert_eq!(snap_first, snap_second);
            assert_eq!(snap_first.transport_gen, ctx_gen_2.transport_gen);
            assert_eq!(snap_first.notification_cursor, 100);
            assert_eq!(snap_first.alert_cursor, 200);

            // 401 清除凭据立即重置 dual_baseline_ready
            let _ = state.process_poll_outcome_if_current(
                Err(DiscourseError::Unauthorized),
                &ctx_gen_2,
                &event_tx,
            );
            assert!(shared_ready.read().unwrap().is_none());
        });
    }

    #[test]
    fn compute_poll_delay_for_events_separates_list_noise_from_high_priority_and_background() {
        assert_eq!(
            compute_poll_delay_for_events(true, false, false, false, 0, None),
            Duration::from_secs(2)
        );
        assert_eq!(
            compute_poll_delay_for_events(false, true, false, false, 0, None),
            Duration::from_secs(12)
        );
        assert_eq!(
            compute_poll_delay_for_events(false, false, false, false, 0, None),
            Duration::from_secs(15)
        );
        assert_eq!(
            compute_poll_delay_for_events(false, false, true, false, 0, None),
            Duration::from_secs(2)
        );

        // 后台模式下，列表事件或空数据均放宽为 60 秒，高优事件为 5 秒
        assert_eq!(
            compute_poll_delay_for_events(true, false, false, true, 0, None),
            Duration::from_secs(5)
        );
        assert_eq!(
            compute_poll_delay_for_events(false, true, false, true, 0, None),
            Duration::from_secs(60)
        );
        assert_eq!(
            compute_poll_delay_for_events(false, false, false, true, 0, None),
            Duration::from_secs(60)
        );

        // 限流或连续失败退避优先级高于普通事件分支
        assert_eq!(
            compute_poll_delay_for_events(true, false, false, false, 3, None),
            Duration::from_secs(45)
        );
        assert_eq!(
            compute_poll_delay_for_events(true, false, false, true, 1, Some(30)),
            Duration::from_secs(30)
        );
    }

    #[test]
    fn background_mode_keeps_list_channels_and_preserves_cursors_on_resume() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap();
        rt.block_on(async {
            let mut state = MessageBusLoopState::new(
                "bg-mode-test".to_string(),
                "https://linux.do",
            );
            state.dispatch_command(
                MessageBusCommand::SetUserSession {
                    user_id: Some(77),
                    site_origin: "https://linux.do".to_string(),
                    session_epoch: 1,
                    credential_epoch: 1,
                },
                Some("https://linux.do"),
            );
            state.dispatch_command(
                MessageBusCommand::SetTopicListTrackingEnabled(true),
                Some("https://linux.do"),
            );
            state.dispatch_command(
                MessageBusCommand::SetTopic(Some(9001)),
                Some("https://linux.do"),
            );
            state.dispatch_command(
                MessageBusCommand::SetChatChannel(Some(55)),
                Some("https://linux.do"),
            );

            state.channels.insert("/notification/77".to_string(), 101);
            state.channels.insert("/notification-alert/77".to_string(), 202);
            state.channels.insert("/latest".to_string(), 5000);
            state.channels.insert("/new".to_string(), 600);
            state.channels.insert("/unread".to_string(), 700);
            state.channels.insert("/unread/77".to_string(), 800);
            state.channels.insert("/topic/9001".to_string(), 12);
            state.channels.insert("/topic/9001/reactions".to_string(), 13);
            state.channels.insert("/chat/55".to_string(), 88);

            let prev_latest_gen = state.channel_gens.get("/latest").copied().unwrap_or(0);
            let prev_new_gen = state.channel_gens.get("/new").copied().unwrap_or(0);
            let prev_notif_gen = state.channel_gens.get("/notification/77").copied().unwrap_or(0);

            // 进入后台模式：保留通知、聊天与列表追踪频道，仅暂停当前阅读话题频道
            state.dispatch_command(MessageBusCommand::SetBackgroundMode(true), Some("https://linux.do"));
            assert!(state.background_mode);
            let bg_channels: HashMap<String, i64> =
                state.active_poll_channels().into_iter().collect();
            assert_eq!(bg_channels.get("/notification/77"), Some(&101));
            assert_eq!(bg_channels.get("/notification-alert/77"), Some(&202));
            assert_eq!(bg_channels.get("/chat/55"), Some(&88));
            assert_eq!(bg_channels.get("/latest"), Some(&5000));
            assert_eq!(bg_channels.get("/new"), Some(&600));
            assert_eq!(bg_channels.get("/unread"), Some(&700));
            assert_eq!(bg_channels.get("/unread/77"), Some(&800));
            assert!(!bg_channels.contains_key("/topic/9001"));
            assert!(!bg_channels.contains_key("/topic/9001/reactions"));

            // 模拟后台 60s 周期内列表游标继续向前累计
            state.channels.insert("/latest".to_string(), 5018);

            // 模拟后台长轮询存在超长 wait_until
            state.wait_until = Some(tokio::time::Instant::now() + Duration::from_secs(60));

            // 恢复前台模式：严格保留全部非负列表游标与 channel_gens，仅缩短超长 wait_until 以便快速补齐
            state.dispatch_command(MessageBusCommand::SetBackgroundMode(false), Some("https://linux.do"));
            assert!(!state.background_mode);
            assert_eq!(state.channels.get("/notification/77"), Some(&101));
            assert_eq!(state.channels.get("/notification-alert/77"), Some(&202));
            assert_eq!(state.channels.get("/chat/55"), Some(&88));
            assert_eq!(state.channels.get("/topic/9001"), Some(&12));
            assert_eq!(state.channels.get("/latest"), Some(&5018));
            assert_eq!(state.channels.get("/new"), Some(&600));
            assert_eq!(state.channels.get("/unread"), Some(&700));
            assert_eq!(state.channels.get("/unread/77"), Some(&800));
            assert_eq!(
                state.channel_gens.get("/latest").copied().unwrap_or(0),
                prev_latest_gen
            );
            assert_eq!(
                state.channel_gens.get("/new").copied().unwrap_or(0),
                prev_new_gen
            );
            assert_eq!(
                state.channel_gens.get("/notification/77").copied().unwrap_or(0),
                prev_notif_gen
            );
            assert!(
                state
                    .wait_until
                    .is_some_and(|t| t <= tokio::time::Instant::now() + CHANNEL_CHANGE_DEBOUNCE + Duration::from_millis(50))
            );
        });
    }

    #[test]
    fn runtime_config_debug_redacts_shared_session_key_plaintext() {
        let cfg = MessageBusRuntimeConfig {
            long_polling_base_url: Some("https://poll.linux.do".to_string()),
            shared_session_key: Some("super_secret_shared_session_key_value_9988".to_string()),
            awaiting_shared_session_key: true,
        };
        let formatted = format!("{cfg:?}");
        assert!(
            !formatted.contains("super_secret_shared_session_key_value_9988"),
            "Debug 输出不得泄漏 shared_session_key 明文: {formatted}"
        );
        assert!(formatted.contains("https://poll.linux.do"));
        assert!(formatted.contains("<redacted>"));
    }

    #[test]
    fn single_terminal_write_lock_publishes_authority_snapshot_without_tearing_and_installs_atomically() {
        let rt = Runtime::new().unwrap();
        rt.block_on(async {
            let shared_ready = Arc::new(RwLock::new(None));
            let shared_auth = Arc::new(RwLock::new(MessageBusAuthoritySnapshot::default()));
            let mut state = MessageBusLoopState::new_with_shared_state(
                "cid-auth".to_string(),
                "https://linux.do",
                Arc::clone(&shared_ready),
                Arc::clone(&shared_auth),
            );
            state.dispatch_command(MessageBusCommand::SetTopic(Some(555)), Some("https://linux.do"));

            let (ack1, mut rx1) = ConfigureAckResponder::pair();
            state.dispatch_command(
                MessageBusCommand::InstallSessionWithPreloadedConfig {
                    user_id: Some(42),
                    site_origin: "https://linux.do".to_string(),
                    session_epoch: 1,
                    credential_epoch: 1,
                    long_polling_base_url: Some("https://ping.ldstatic.com".to_string()),
                    shared_session_key: Some("secret-k1".to_string()),
                    clear_topic_on_identity_change: false,
                    ack: Some(ack1),
                },
                Some("https://linux.do"),
            );
            assert_eq!(rx1.try_recv().unwrap(), ConfigureAckOutcome::Applied);

            let snap = shared_auth.read().unwrap().clone();
            assert_eq!(snap.context.user_id, Some(42));
            assert_eq!(snap.context.session_epoch, 1);
            assert_eq!(snap.context.credential_epoch, 1);
            assert_eq!(
                snap.long_polling_base_url.as_deref(),
                Some("https://ping.ldstatic.com")
            );
            assert!(snap.shared_session_key_present);
            assert!(!snap.awaiting_shared_session_key);
            assert!(state.channels.contains_key("/topic/555"));

            // 确认双基线后再次原子切换账号（并要求清空 topic）
            let (event_tx, _event_rx) = futures_mpsc::unbounded();
            let ctx1 = state.context.clone();
            let gens1 = state.channel_gens.clone();
            let _ = state.process_poll_outcome_with_gens(
                Ok(vec![MessageBusEvent {
                    channel: "/__status".to_string(),
                    message_id: 0,
                    data: serde_json::json!({
                        "/notification/42": 10,
                        "/notification-alert/42": 20,
                    }),
                    ..Default::default()
                }]),
                &ctx1,
                Some(&gens1),
                &event_tx,
            );
            let snap_ready = shared_auth.read().unwrap().clone();
            assert!(snap_ready.dual_baseline_ready.is_some());
            assert_eq!(
                snap_ready.dual_baseline_ready.as_ref().unwrap().transport_gen,
                snap_ready.transport_gen
            );

            let (ack2, mut rx2) = ConfigureAckResponder::pair();
            state.dispatch_command(
                MessageBusCommand::InstallSessionWithPreloadedConfig {
                    user_id: Some(88),
                    site_origin: "https://idcflare.com".to_string(),
                    session_epoch: 2,
                    credential_epoch: 1,
                    long_polling_base_url: Some("https://poll.idcflare.com".to_string()),
                    shared_session_key: Some("secret-k2".to_string()),
                    clear_topic_on_identity_change: true,
                    ack: Some(ack2),
                },
                Some("https://idcflare.com"),
            );
            assert_eq!(rx2.try_recv().unwrap(), ConfigureAckOutcome::Applied);
            let snap2 = shared_auth.read().unwrap().clone();
            assert_eq!(snap2.context.site_origin, "https://idcflare.com");
            assert_eq!(snap2.context.user_id, Some(88));
            assert!(snap2.shared_session_key_present);
            assert!(!snap2.awaiting_shared_session_key);
            assert!(snap2.dual_baseline_ready.is_none());
            assert!(snap2.transport_gen > snap_ready.transport_gen);
            assert!(!state.channels.contains_key("/topic/555"));
        });
    }

    #[test]
    fn configure_ack_outcome_strictly_mutually_exclusive_and_gates_legacy_configure_commands() {
        let rt = Runtime::new().unwrap();
        rt.block_on(async {
            // 1. Responder 互斥三态：只能发出一次；Drop 自动发 DroppedOrSuperseded
            let (resp_a, mut rx_a) = ConfigureAckResponder::pair();
            resp_a.respond(ConfigureAckOutcome::Applied);
            resp_a.respond(ConfigureAckOutcome::RejectedStaleOrCrossContext);
            assert_eq!(rx_a.try_recv().unwrap(), ConfigureAckOutcome::Applied);

            let (resp_drop, mut rx_drop) = ConfigureAckResponder::pair();
            drop(resp_drop);
            assert_eq!(
                rx_drop.try_recv().unwrap(),
                ConfigureAckOutcome::DroppedOrSuperseded
            );

            // 2. 已建立上下文 / 挂起门 / credential_epoch > 0 时严拒遗留 Configure 与隐含 0 的 ConfigureWithContext
            let mut state = MessageBusLoopState::new(
                "cid-legacy-gate".to_string(),
                "https://linux.do",
            );
            state.dispatch_command(
                MessageBusCommand::SetUserSession {
                    user_id: Some(42),
                    site_origin: "https://linux.do".to_string(),
                    session_epoch: 1,
                    credential_epoch: 1,
                },
                Some("https://linux.do"),
            );

            // 裸 Configure 被拒
            let (ack_legacy, mut rx_legacy) = ConfigureAckResponder::pair();
            state.dispatch_command(
                MessageBusCommand::ConfigureWithAck {
                    inner: Box::new(MessageBusCommand::Configure {
                        long_polling_base_url: Some("https://evil.invalid".to_string()),
                        shared_session_key: Some("legacy-hijack".to_string()),
                    }),
                    ack: ack_legacy,
                },
                Some("https://linux.do"),
            );
            assert_eq!(
                rx_legacy.try_recv().unwrap(),
                ConfigureAckOutcome::RejectedStaleOrCrossContext
            );
            assert_eq!(state.runtime_config.shared_session_key, None);

            // 隐含 credential_epoch=0 的 ConfigureWithContext 在 credential_epoch=1 下被拒
            let (ack_ctx0, mut rx_ctx0) = ConfigureAckResponder::pair();
            state.dispatch_command(
                MessageBusCommand::ConfigureWithAck {
                    inner: Box::new(MessageBusCommand::ConfigureWithContext {
                        long_polling_base_url: Some("https://poll.linux.do".to_string()),
                        shared_session_key: Some("legacy-ctx0".to_string()),
                        site_origin: "https://linux.do".to_string(),
                        user_id: Some(42),
                        session_epoch: 1,
                    }),
                    ack: ack_ctx0,
                },
                Some("https://linux.do"),
            );
            assert_eq!(
                rx_ctx0.try_recv().unwrap(),
                ConfigureAckOutcome::RejectedStaleOrCrossContext
            );
            assert_eq!(state.runtime_config.shared_session_key, None);

            // 完整四元组匹配的 ConfigureWithFullContext 被接受并回执 Applied
            let (ack_full, mut rx_full) = ConfigureAckResponder::pair();
            state.dispatch_command(
                MessageBusCommand::ConfigureWithAck {
                    inner: Box::new(MessageBusCommand::ConfigureWithFullContext {
                        long_polling_base_url: Some("https://poll.linux.do".to_string()),
                        shared_session_key: Some("valid-cred-1".to_string()),
                        site_origin: "https://linux.do".to_string(),
                        user_id: Some(42),
                        session_epoch: 1,
                        credential_epoch: 1,
                    }),
                    ack: ack_full,
                },
                Some("https://linux.do"),
            );
            assert_eq!(rx_full.try_recv().unwrap(), ConfigureAckOutcome::Applied);
            assert_eq!(
                state.runtime_config.shared_session_key.as_deref(),
                Some("valid-cred-1")
            );
        });
    }

    #[test]
    fn binding_stale_keeps_auth_channels_and_cursors_separate_from_remote_401() {
        let rt = Runtime::new().unwrap();
        rt.block_on(async {
            let mut state = MessageBusLoopState::new(
                "cid-binding-stale".to_string(),
                "https://linux.do",
            );
            let (event_tx, _event_rx) = futures_mpsc::unbounded();
            state.dispatch_command(
                MessageBusCommand::InstallSessionWithPreloadedConfig {
                    user_id: Some(77),
                    site_origin: "https://linux.do".to_string(),
                    session_epoch: 1,
                    credential_epoch: 1,
                    long_polling_base_url: Some("https://poll.linux.do".to_string()),
                    shared_session_key: Some("k-valid".to_string()),
                    clear_topic_on_identity_change: false,
                    ack: None,
                },
                Some("https://linux.do"),
            );
            state.dispatch_command(
                MessageBusCommand::SetTopicListTrackingEnabled(true),
                Some("https://linux.do"),
            );

            let ctx = state.context.clone();
            let gens = state.channel_gens.clone();
            let _ = state.process_poll_outcome_with_gens(
                Ok(vec![MessageBusEvent {
                    channel: "/__status".to_string(),
                    message_id: 0,
                    data: serde_json::json!({
                        "/notification/77": 120,
                        "/notification-alert/77": 85,
                        "/new": 12,
                    }),
                    ..Default::default()
                }]),
                &ctx,
                Some(&gens),
                &event_tx,
            );
            assert_eq!(state.channels.get("/notification/77"), Some(&120));
            assert_eq!(state.channels.get("/notification-alert/77"), Some(&85));
            assert_eq!(state.channels.get("/new"), Some(&12));

            // 发生本地 MessageBusBindingStale（如主仓无有效 _t）：绝不删认证频道，保留原游标并进入挂起等待
            let stale_ctx = state.context.clone();
            let stale_gens = state.channel_gens.clone();
            let delay = state.process_poll_outcome_with_gens(
                Err(DiscourseError::MessageBusBindingStale {
                    reason: "missing _t".to_string(),
                }),
                &stale_ctx,
                Some(&stale_gens),
                &event_tx,
            );
            assert!(delay.is_some());
            assert!(state.runtime_config.awaiting_shared_session_key);
            assert_eq!(state.channels.get("/notification/77"), Some(&120));
            assert_eq!(state.channels.get("/notification-alert/77"), Some(&85));
            assert_eq!(state.channels.get("/new"), Some(&12));

            // 真正远端 401 时（若未处挂起门）正常执行退订移除认证频道
            state.runtime_config.awaiting_shared_session_key = false;
            let unauth_ctx = state.context.clone();
            let unauth_gens = state.channel_gens.clone();
            let _ = state.process_poll_outcome_with_gens(
                Err(DiscourseError::Unauthorized),
                &unauth_ctx,
                Some(&unauth_gens),
                &event_tx,
            );
            assert!(!state.channels.contains_key("/notification/77"));
            assert!(!state.channels.contains_key("/notification-alert/77"));
            assert!(!state.channels.contains_key("/new"));
        });
    }

    #[test]
    fn restart_binding_recovery_handles_expected_old_sid_four_cases_and_cf_pause_gate() {
        let rt = Runtime::new().unwrap();
        rt.block_on(async {
            let mut state = MessageBusLoopState::new(
                "cid-restart-recovery".to_string(),
                "https://linux.do",
            );
            state.dispatch_command(
                MessageBusCommand::SetUserSession {
                    user_id: Some(42),
                    site_origin: "https://linux.do".to_string(),
                    session_epoch: 1,
                    credential_epoch: 1,
                },
                Some("https://linux.do"),
            );
            state.channels.insert("/notification/42".to_string(), 99);
            state.current_binding_sid = Some("sid-old-aaa".to_string());

            // 若 paused_by_cf == true，RestartBindingRecovery 保持停发
            state.paused_by_cf = true;
            let cid_before_cf = state.client_id.clone();
            state.dispatch_command(
                MessageBusCommand::RestartBindingRecovery {
                    site_origin: "https://linux.do".to_string(),
                    user_id: Some(42),
                    session_epoch: 1,
                    credential_epoch: 1,
                    expected_old_sid: Some("sid-old-aaa".to_string()),
                },
                Some("https://linux.do"),
            );
            assert!(state.paused_by_cf);
            assert_eq!(state.client_id, cid_before_cf);
            state.paused_by_cf = false;

            // 用例 1：expected_old_sid = Some("sid-old-aaa") 命中 current_binding_sid -> 重启绑定并记录
            state.wait_until = Some(tokio::time::Instant::now() + Duration::from_secs(60));
            state.dispatch_command(
                MessageBusCommand::RestartBindingRecovery {
                    site_origin: "https://linux.do".to_string(),
                    user_id: Some(42),
                    session_epoch: 1,
                    credential_epoch: 1,
                    expected_old_sid: Some("sid-old-aaa".to_string()),
                },
                Some("https://linux.do"),
            );
            let cid_after_case1 = state.client_id.clone();
            assert_ne!(cid_after_case1, cid_before_cf);
            assert_eq!(state.wait_until, None);
            assert_eq!(state.channels.get("/notification/42"), Some(&99));
            assert_eq!(state.last_restarted_old_sid.as_deref(), Some("sid-old-aaa"));

            // 用例 2：重复以同一 expected_old_sid 请求 -> 幂等跳过，不二次换 client_id
            state.dispatch_command(
                MessageBusCommand::RestartBindingRecovery {
                    site_origin: "https://linux.do".to_string(),
                    user_id: Some(42),
                    session_epoch: 1,
                    credential_epoch: 1,
                    expected_old_sid: Some("sid-old-aaa".to_string()),
                },
                Some("https://linux.do"),
            );
            assert_eq!(state.client_id, cid_after_case1);

            // 用例 3：current_binding_sid 已切换为 sid-new-bbb，旧 expected_old_sid="sid-other-old" 被拒绝
            state.current_binding_sid = Some("sid-new-bbb".to_string());
            state.dispatch_command(
                MessageBusCommand::RestartBindingRecovery {
                    site_origin: "https://linux.do".to_string(),
                    user_id: Some(42),
                    session_epoch: 1,
                    credential_epoch: 1,
                    expected_old_sid: Some("sid-other-old".to_string()),
                },
                Some("https://linux.do"),
            );
            assert_eq!(state.client_id, cid_after_case1);

            // 用例 4：expected_old_sid = None（用户显式刷新）-> 无视 sid 隔离门禁立刻重启，且不污染 last_restarted_old_sid
            state.dispatch_command(
                MessageBusCommand::RestartBindingRecovery {
                    site_origin: "https://linux.do".to_string(),
                    user_id: Some(42),
                    session_epoch: 1,
                    credential_epoch: 1,
                    expected_old_sid: None,
                },
                Some("https://linux.do"),
            );
            assert_ne!(state.client_id, cid_after_case1);
            assert_eq!(state.last_restarted_old_sid.as_deref(), Some("sid-old-aaa"));
        });
    }

    #[test]
    fn poll_message_bus_returns_binding_stale_when_shared_session_key_lacks_t_over_network() {
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        };

        let rt = Runtime::new().unwrap();
        rt.block_on(async {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = listener.local_addr().unwrap().port();
            let hits = Arc::new(AtomicUsize::new(0));
            let hits_c = Arc::clone(&hits);
            let srv = tokio::spawn(async move {
                while let Ok((_s, _)) = listener.accept().await {
                    hits_c.fetch_add(1, Ordering::SeqCst);
                }
            });

            let base = format!("http://127.0.0.1:{port}");
            let client = DiscourseClient::new(&base).unwrap();
            // 仅写入无 _t 的 _forum_session Cookie，携带 shared_session_key 发起 poll
            client.cookie_store().replace_all(vec![
                linuxdo_core::credentials::StoredCookie {
                    name: "_forum_session".to_string(),
                    value: "sid_only_no_t".to_string(),
                    domain: "127.0.0.1".to_string(),
                    path: "/".to_string(),
                    secure: false,
                    http_only: true,
                    expires_at_unix: None,
                },
            ]);
            let err = client
                .poll_message_bus_with_config_with_evidence(
                    "cid-stale-net",
                    &[("/notification/42".to_string(), -1)],
                    1,
                    Some(&base),
                    Some("shared-key-present"),
                )
                .await
                .unwrap_err();
            assert!(matches!(err, DiscourseError::MessageBusBindingStale { .. }));
            assert_eq!(
                hits.load(Ordering::SeqCst),
                0,
                "本地检测缺 _t 时必须在发包前拦下，不得空打远端"
            );

            // 补齐有效 _t 与 _forum_session 后本地门禁放行（若无服务端写 404/网络错则不会返回 BindingStale）
            srv.abort();
        });
    }

    #[test]
    fn initialized_list_status_tail_uses_downgraded_interval_without_quick_poll_storm() {
        let mut state =
            MessageBusLoopState::new("list-status-test".to_string(), "https://linux.do");
        state.dispatch_command(
            MessageBusCommand::SetUserSession {
                user_id: Some(77),
                site_origin: "https://linux.do".to_string(),
                session_epoch: 1,
                credential_epoch: 1,
            },
            Some("https://linux.do"),
        );
        state.dispatch_command(
            MessageBusCommand::SetTopicListTrackingEnabled(true),
            Some("https://linux.do"),
        );
        state.channels.insert("/notification/77".to_string(), 10);
        state.channels.insert("/notification-alert/77".to_string(), 20);
        state.reconcile_channel_gens_after_diff(&HashSet::new(), false);

        let (tx, _rx) = futures_mpsc::unbounded();

        // 1. 列表频道首次从 -1 建基线 -> 快速续轮 2s
        let poll_ctx = state.context.clone();
        let delay_init = state.process_poll_outcome_if_current(
            Ok(vec![MessageBusEvent {
                channel: "/__status".to_string(),
                message_id: -1,
                data: serde_json::json!({
                    "/latest": 1000,
                    "/new": 200,
                    "/unread": 300,
                    "/unread/77": 400
                }),
                ..Default::default()
            }]),
            &poll_ctx,
            &tx,
        );
        assert_eq!(delay_init, Some(QUICK_NEXT_INTERVAL));
        assert_eq!(state.channels.get("/latest"), Some(&1000));

        // 2. 列表频道已建立非负游标后，仅收到 /__status 对 /latest 的尾包推进 -> 走前台 12s 降频
        let delay_tail_fg = state.process_poll_outcome_if_current(
            Ok(vec![MessageBusEvent {
                channel: "/__status".to_string(),
                message_id: -1,
                data: serde_json::json!({ "/latest": 1005 }),
                ..Default::default()
            }]),
            &poll_ctx,
            &tx,
        );
        assert_eq!(delay_tail_fg, Some(LIST_ONLY_NEXT_INTERVAL));
        assert_eq!(state.channels.get("/latest"), Some(&1005));

        // 3. 伴随可见 /latest 事件与尾包 /__status 推进 -> 仍走前台 12s 降频，绝不触发 2s 短轮询
        let delay_events_and_tail_fg = state.process_poll_outcome_if_current(
            Ok(vec![
                MessageBusEvent {
                    channel: "/latest".to_string(),
                    message_id: 1006,
                    data: serde_json::json!({ "topic_id": 888, "message_type": "latest" }),
                    ..Default::default()
                },
                MessageBusEvent {
                    channel: "/__status".to_string(),
                    message_id: -1,
                    data: serde_json::json!({ "/latest": 1009 }),
                    ..Default::default()
                },
            ]),
            &poll_ctx,
            &tx,
        );
        assert_eq!(delay_events_and_tail_fg, Some(LIST_ONLY_NEXT_INTERVAL));
        assert_eq!(state.channels.get("/latest"), Some(&1009));

        // 4. 后台模式下已建立游标的列表事件与尾包 /__status 推进 -> 走 60s 降频，不触发 5s 短轮询
        state.dispatch_command(
            MessageBusCommand::SetBackgroundMode(true),
            Some("https://linux.do"),
        );
        let delay_tail_bg = state.process_poll_outcome_if_current(
            Ok(vec![
                MessageBusEvent {
                    channel: "/latest".to_string(),
                    message_id: 1010,
                    data: serde_json::json!({ "topic_id": 889, "message_type": "latest" }),
                    ..Default::default()
                },
                MessageBusEvent {
                    channel: "/__status".to_string(),
                    message_id: -1,
                    data: serde_json::json!({ "/latest": 1012 }),
                    ..Default::default()
                },
            ]),
            &poll_ctx,
            &tx,
        );
        assert_eq!(delay_tail_bg, Some(BACKGROUND_POLL_INTERVAL));

        // 5. 高优频道（个人通知）通过 /__status 推进 -> 恢复走快速续轮（后台 5s / 前台 2s）
        let delay_notif_bg = state.process_poll_outcome_if_current(
            Ok(vec![MessageBusEvent {
                channel: "/__status".to_string(),
                message_id: -1,
                data: serde_json::json!({ "/notification/77": 12 }),
                ..Default::default()
            }]),
            &poll_ctx,
            &tx,
        );
        assert_eq!(delay_notif_bg, Some(BACKGROUND_QUICK_NEXT_INTERVAL));

        state.dispatch_command(
            MessageBusCommand::SetBackgroundMode(false),
            Some("https://linux.do"),
        );
        let delay_notif_fg = state.process_poll_outcome_if_current(
            Ok(vec![MessageBusEvent {
                channel: "/__status".to_string(),
                message_id: -1,
                data: serde_json::json!({ "/notification/77": 13 }),
                ..Default::default()
            }]),
            &poll_ctx,
            &tx,
        );
        assert_eq!(delay_notif_fg, Some(QUICK_NEXT_INTERVAL));
    }
}
