//! Discourse MessageBus 后台实时推送通道（事件驱动长轮询与指数/限流退避）。

use std::{
    collections::{BTreeMap, HashMap},
    pin::pin,
    time::Duration,
};

use futures::{
    channel::mpsc as futures_mpsc,
    future::{Either, select},
};
use tokio::{runtime::Runtime, sync::mpsc as tokio_mpsc};
use tracing::{debug, warn};
use url::Url;

use crate::{
    api_models::{
        MESSAGE_BUS_CURSOR_ESTABLISHED_CHANNEL, MessageBusCursorEstablishedPayload,
        MessageBusEvent,
    },
    client::DiscourseClient,
    error::DiscourseError,
};

/// 默认空闲补偿间隔、收到推送后快速续轮间隔、切帖防抖窗口、过盾恢复延迟与退避上下限。
const DEFAULT_POLL_INTERVAL: Duration = Duration::from_secs(15);
const QUICK_NEXT_INTERVAL: Duration = Duration::from_secs(2);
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
    /// 切换当前阅读话题频道（`Some(topic_id)` 订阅 `/topic/{topic_id}`，`None` 退订）。
    SetTopic(Option<u64>),
    /// 切换当前活跃 Chat 频道（`Some(channel_id)` 订阅 `/chat/{channel_id}`，`None` 退订）。
    SetChatChannel(Option<u64>),
    /// 切号过渡期间暂停/恢复个人通知频道（`/notification/` 与 `/notification-alert/`）拉取与游标推进。
    SetPausedForAccountSwitch(bool),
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

/// 主线程持有的 MessageBus 控制句柄。
#[derive(Clone)]
pub struct MessageBusHandle {
    cmd_tx: tokio_mpsc::UnboundedSender<MessageBusCommand>,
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

    /// 更新当前打开阅读的话题 ID 以感知新楼层实时更新。
    pub fn set_topic(&self, topic_id: Option<u64>) {
        let _ = self.cmd_tx.send(MessageBusCommand::SetTopic(topic_id));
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
    let (cmd_tx, cmd_rx) = tokio_mpsc::unbounded_channel();
    let (event_tx, event_rx) = futures_mpsc::unbounded();

    let client_id = generate_client_id();
    rt.spawn(run_loop(client_id, client, cmd_rx, event_tx));

    (MessageBusHandle { cmd_tx }, event_rx)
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

#[derive(Debug, Default, Clone, PartialEq, Eq)]
struct MessageBusRuntimeConfig {
    long_polling_base_url: Option<String>,
    shared_session_key: Option<String>,
    /// 当已配置跨域 `long_polling_base_url` 且切号/换代次清除了旧 `shared_session_key` 时，
    /// 在新的合法 `ConfigureWithContext` 到位或清除跨域基址前，暂停订阅/推进个人通知游标。
    awaiting_shared_session_key: bool,
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
struct MessageBusLoopContext {
    site_origin: String,
    user_id: Option<u64>,
    /// 工作区经 `SetUserWithEpoch` / `SetUserSession` / `SwitchSiteContext` 传入的外部会话世代（默认 0，严格原样保存并透传，绝不私自修改）。
    external_session_epoch: u64,
    /// 同站同 UID 下独立的凭据代次（续授或重登录同号时推进，用于退役旧轮询与旧 `shared_session_key`）。
    credential_epoch: u64,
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

fn is_account_notification_channel(channel: &str) -> bool {
    channel.starts_with("/notification/") || channel.starts_with("/notification-alert/")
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
        MessageBusCommand::SetTopic(topic_id) => {
            replace_prefixed_channel(channels, "/topic/", topic_id.map(|tid| format!("/topic/{tid}")))
        }
        MessageBusCommand::SetChatChannel(channel_id) => {
            replace_prefixed_channel(channels, "/chat/", channel_id.map(|cid| format!("/chat/{cid}")))
        }
        MessageBusCommand::SetPausedForAccountSwitch(_) => false,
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
        | MessageBusCommand::SetTopic(_)
        | MessageBusCommand::SetChatChannel(_) => Some(CHANNEL_CHANGE_DEBOUNCE),
        MessageBusCommand::Configure { .. }
        | MessageBusCommand::ConfigureWithContext { .. }
        | MessageBusCommand::ConfigureWithFullContext { .. }
        | MessageBusCommand::SetPausedForAccountSwitch(_)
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

/// 处理一批 MessageBus 轮询事件：更新已订阅频道游标，返回待转发的业务事件与 `/__status` 基线游标推进标记。
pub fn apply_message_bus_events(
    channels: &mut HashMap<String, i64>,
    events: Vec<MessageBusEvent>,
) -> (Vec<MessageBusEvent>, bool) {
    let (forwarded, status_advanced, _) =
        apply_message_bus_events_filtered_with_established(channels, events, false);
    (forwarded, status_advanced)
}

fn apply_message_bus_events_filtered_with_established(
    channels: &mut HashMap<String, i64>,
    events: Vec<MessageBusEvent>,
    skip_account_notifications: bool,
) -> (Vec<MessageBusEvent>, bool, BTreeMap<String, i64>) {
    let mut forwarded = Vec::with_capacity(events.len());
    let mut status_advanced = false;
    let mut established_account_cursors = BTreeMap::new();

    for ev in events {
        if ev.channel == "/__status" {
            if let Some(status_map) = ev.data.as_object() {
                for (ch, val) in status_map {
                    if skip_account_notifications && is_account_notification_channel(ch) {
                        continue;
                    }
                    if let Some(id) = parse_status_message_id(val)
                        && id >= 0
                        && let Some(cursor) = channels.get_mut(ch)
                        && (*cursor < 0 || id > *cursor)
                    {
                        if *cursor < 0 && is_account_notification_channel(ch) {
                            established_account_cursors.insert(ch.clone(), id);
                        }
                        *cursor = id;
                        status_advanced = true;
                    }
                }
            }
            continue;
        }
        if ev.channel.starts_with("/__status") {
            continue;
        }
        if skip_account_notifications && is_account_notification_channel(&ev.channel) {
            continue;
        }
        if let Some(cursor) = channels.get_mut(&ev.channel)
            && ev.message_id > *cursor
        {
            *cursor = ev.message_id;
        }
        forwarded.push(ev);
    }

    (forwarded, status_advanced, established_account_cursors)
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
    if !poll_ctx.matches_current(current_ctx) {
        return (Vec::new(), false);
    }
    let (mut forwarded, status_advanced, mut established_cursors) =
        apply_message_bus_events_filtered_with_established(
            channels,
            events,
            skip_account_notifications,
        );
    // A successful poll also confirms reused cursors. Wait for both personal
    // channels so a partial status response cannot close the handoff gap.
    if !skip_account_notifications && poll_ctx.user_id.is_some() {
        let personal: BTreeMap<_, _> = channels.iter()
            .filter(|(ch, _)| is_account_notification_channel(ch))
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
    (forwarded, status_advanced)
}

struct MessageBusLoopState {
    channels: HashMap<String, i64>,
    paused_by_cf: bool,
    paused_for_account_switch: bool,
    stopped: bool,
    wait_until: Option<tokio::time::Instant>,
    runtime_config: MessageBusRuntimeConfig,
    client_id: String,
    seq: u64,
    fail_count: u32,
    consecutive_404: u32,
    context: MessageBusLoopContext,
    account_cursors_reported: bool,
    /// 同站同 UID 因旧凭据 401 暂退订时保留的非负可信游标 `(site_origin, user_id, {channel -> cursor})`，
    /// 供同 UID 更新 `credential_epoch` 恢复时回填而非退回 `-1`；真正换号/登出/切站即清空。
    suspended_trusted_cursors: Option<(String, u64, HashMap<String, i64>)>,
}

impl MessageBusLoopState {
    fn new(client_id: String, initial_origin: &str) -> Self {
        Self {
            channels: HashMap::new(),
            paused_by_cf: false,
            paused_for_account_switch: false,
            stopped: false,
            wait_until: None,
            runtime_config: MessageBusRuntimeConfig::default(),
            client_id,
            seq: 0,
            fail_count: 0,
            consecutive_404: 0,
            context: MessageBusLoopContext::new(initial_origin),
            account_cursors_reported: false,
            suspended_trusted_cursors: None,
        }
    }

    fn reset_transport_state(&mut self) {
        self.channels.clear();
        self.paused_by_cf = false;
        self.paused_for_account_switch = false;
        self.wait_until = None;
        self.runtime_config = MessageBusRuntimeConfig::default();
        self.client_id = generate_client_id();
        self.seq = 0;
        self.fail_count = 0;
        self.consecutive_404 = 0;
        self.account_cursors_reported = false;
        self.suspended_trusted_cursors = None;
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
            .filter(|(ch, _)| !suspend_account || !is_account_notification_channel(ch))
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
        self.account_cursors_reported = false;

        let identity_changed = origin_changed || user_id != self.context.user_id;
        let epoch_changed = session_epoch != self.context.external_session_epoch
            || credential_epoch != self.context.credential_epoch;
        let any_changed = identity_changed || epoch_changed;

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

        // 若此前同站同 UID 因旧凭据 401 暂退订过个人频道，此处从暂存非负可信游标恢复，避免退回 -1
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
    }

    #[allow(clippy::too_many_arguments)]
    fn apply_configure_with_context(
        &mut self,
        long_polling_base_url: Option<String>,
        shared_session_key: Option<String>,
        site_origin: String,
        user_id: Option<u64>,
        session_epoch: u64,
        credential_epoch: u64,
        client_origin: Option<&str>,
    ) {
        self.sync_origin_if_needed(client_origin);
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
            return;
        }
        let was_awaiting = self.runtime_config.awaiting_shared_session_key;
        apply_command_with_delay_and_config(
            MessageBusCommand::ConfigureWithFullContext {
                long_polling_base_url,
                shared_session_key,
                site_origin: expected_ctx.site_origin,
                user_id,
                session_epoch,
                credential_epoch,
            },
            &mut self.channels,
            &mut self.paused_by_cf,
            &mut self.stopped,
            &mut self.wait_until,
            &mut self.runtime_config,
        );
        self.refresh_awaiting_shared_session_key_after_configure(was_awaiting);
    }

    fn dispatch_command(&mut self, cmd: MessageBusCommand, client_origin: Option<&str>) {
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
                self.paused_for_account_switch = false;
                self.suspended_trusted_cursors = None;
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
                self.paused_for_account_switch = false;
                self.suspended_trusted_cursors = None;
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
            }
            MessageBusCommand::SetUserWithEpoch {
                user_id,
                site_origin,
                session_epoch,
            } => {
                self.apply_user_session_command(user_id, site_origin, session_epoch, 0);
            }
            MessageBusCommand::SetUserSession {
                user_id,
                site_origin,
                session_epoch,
                credential_epoch,
            } => {
                self.apply_user_session_command(
                    user_id,
                    site_origin,
                    session_epoch,
                    credential_epoch,
                );
            }
            MessageBusCommand::SetUser(user_id) => {
                self.sync_origin_if_needed(client_origin);
                self.context.internal_poll_gen = self.context.internal_poll_gen.wrapping_add(1);
                let user_changed = user_id != self.context.user_id;
                if user_id.is_none() || user_changed {
                    self.runtime_config.shared_session_key = None;
                    self.suspended_trusted_cursors = None;
                }
                if user_changed {
                    self.context.user_id = user_id;
                    self.context.user_epoch = self.context.user_epoch.wrapping_add(1);
                }
                self.sync_awaiting_shared_session_key_on_user_change(
                    user_id.is_none() || user_changed,
                );
                apply_command_with_delay_and_config(
                    MessageBusCommand::SetUser(user_id),
                    &mut self.channels,
                    &mut self.paused_by_cf,
                    &mut self.stopped,
                    &mut self.wait_until,
                    &mut self.runtime_config,
                );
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
            MessageBusCommand::ConfigureWithContext {
                long_polling_base_url,
                shared_session_key,
                site_origin,
                user_id,
                session_epoch,
            } => {
                self.apply_configure_with_context(
                    long_polling_base_url,
                    shared_session_key,
                    site_origin,
                    user_id,
                    session_epoch,
                    0,
                    client_origin,
                );
            }
            MessageBusCommand::ConfigureWithFullContext {
                long_polling_base_url,
                shared_session_key,
                site_origin,
                user_id,
                session_epoch,
                credential_epoch,
            } => {
                self.apply_configure_with_context(
                    long_polling_base_url,
                    shared_session_key,
                    site_origin,
                    user_id,
                    session_epoch,
                    credential_epoch,
                    client_origin,
                );
            }
            MessageBusCommand::Configure {
                long_polling_base_url,
                shared_session_key,
            } => {
                self.sync_origin_if_needed(client_origin);
                let was_awaiting = self.runtime_config.awaiting_shared_session_key;
                apply_command_with_delay_and_config(
                    MessageBusCommand::Configure {
                        long_polling_base_url,
                        shared_session_key,
                    },
                    &mut self.channels,
                    &mut self.paused_by_cf,
                    &mut self.stopped,
                    &mut self.wait_until,
                    &mut self.runtime_config,
                );
                self.refresh_awaiting_shared_session_key_after_configure(was_awaiting);
            }
            other => {
                self.sync_origin_if_needed(client_origin);
                apply_command_with_delay_and_config(
                    other,
                    &mut self.channels,
                    &mut self.paused_by_cf,
                    &mut self.stopped,
                    &mut self.wait_until,
                    &mut self.runtime_config,
                );
            }
        }
    }

    fn process_poll_outcome_if_current(
        &mut self,
        outcome: Result<Vec<MessageBusEvent>, DiscourseError>,
        poll_ctx: &MessageBusLoopContext,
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
        match outcome {
            Ok(events) => {
                self.fail_count = 0;
                self.consecutive_404 = 0;
                let suspend_account = self.should_suspend_account_notifications();
                let (mut forwarded, status_advanced) = apply_message_bus_events_with_context_filtered(
                    &mut self.channels,
                    events,
                    &poll_snapshot,
                    &current_snapshot,
                    suspend_account,
                );
                if self.account_cursors_reported {
                    forwarded.retain(|event| event.channel != MESSAGE_BUS_CURSOR_ESTABLISHED_CHANNEL);
                } else if forwarded.iter().any(|event| event.channel == MESSAGE_BUS_CURSOR_ESTABLISHED_CHANNEL) {
                    self.account_cursors_reported = true;
                }
                let got_data = !forwarded.is_empty();
                for ev in forwarded {
                    let _ = event_tx.unbounded_send(ev);
                }
                // 收到业务事件或首次通过 `/__status` 推进基线游标后，2 秒内快速发起带真实游标的长轮询
                Some(compute_poll_delay(got_data || status_advanced, 0, None))
            }
            Err(DiscourseError::CfChallenge { status, .. }) => {
                warn!(status, "MessageBus 命中 Cloudflare 验证，已静默暂停等待过盾");
                self.paused_by_cf = true;
                None
            }
            Err(DiscourseError::Unauthorized) => {
                if !self.should_suspend_account_notifications() {
                    if let Some(uid) = self.context.user_id {
                        let saved: HashMap<String, i64> = self
                            .channels
                            .iter()
                            .filter(|(ch, cursor)| {
                                is_account_notification_channel(ch) && **cursor >= 0
                            })
                            .map(|(ch, cursor)| (ch.clone(), *cursor))
                            .collect();
                        if !saved.is_empty() {
                            self.suspended_trusted_cursors =
                                Some((self.context.site_origin.clone(), uid, saved));
                        }
                    }
                    debug!("MessageBus 收到 401，已移除通知频道订阅");
                    self.channels.retain(|ch, _| !is_account_notification_channel(ch));
                } else {
                    debug!("MessageBus 切号/等待共享会话键过渡期间收到 401，保留原账号通知频道订阅与游标");
                }
                self.fail_count = 0;
                self.consecutive_404 = 0;
                Some(DEFAULT_POLL_INTERVAL)
            }
            Err(DiscourseError::RateLimited { retry_after_secs }) => {
                self.consecutive_404 = 0;
                self.fail_count = self.fail_count.saturating_add(1);
                Some(compute_poll_delay(false, self.fail_count, retry_after_secs))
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
                Some(compute_poll_delay(false, self.fail_count, None))
            }
        }
    }
}

async fn run_loop(
    client_id: String,
    client: DiscourseClient,
    mut cmd_rx: tokio_mpsc::UnboundedReceiver<MessageBusCommand>,
    event_tx: futures_mpsc::UnboundedSender<MessageBusEvent>,
) {
    let mut state = MessageBusLoopState::new(client_id, &client.current_origin());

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
        let poll_client = client.pinned_to_current_site();
        let poll_base_owned = state.runtime_config.long_polling_base_url.clone();
        let poll_key_owned = state.runtime_config.shared_session_key.clone();

        let selected = {
            let cmd_fut = pin!(cmd_rx.recv());
            let poll_fut = pin!(poll_client.poll_message_bus_with_config(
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
        let outcome = match selected {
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

        let Some(delay) = state.process_poll_outcome_if_current(outcome, &poll_ctx, &event_tx)
        else {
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
        assert_eq!(channels.get("/topic/2002"), Some(&-1));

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
            let active = state.active_poll_channels();
            assert_eq!(active, vec![("/topic/999".to_string(), 10)]);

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
                    .any(|(ch, _)| is_account_notification_channel(ch))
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
                    .any(|(ch, _)| is_account_notification_channel(ch))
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
}
