//! Discourse MessageBus 后台实时推送通道（事件驱动长轮询与指数/限流退避）。

use std::{collections::HashMap, pin::pin, time::Duration};

use futures::{
    channel::mpsc as futures_mpsc,
    future::{Either, select},
};
use tokio::{runtime::Runtime, sync::mpsc as tokio_mpsc};
use tracing::{debug, warn};

use crate::{api_models::MessageBusEvent, client::DiscourseClient, error::DiscourseError};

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
}

impl MessageBusContextSnapshot {
    /// 判断本次轮询快照是否与当前活跃上下文完全一致（站点、用户与世代号均未漂移）。
    pub fn matches_current(&self, current: &Self) -> bool {
        self.site_origin == current.site_origin
            && self.user_id == current.user_id
            && self.session_epoch == current.session_epoch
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
    /// 切换当前阅读话题频道（`Some(topic_id)` 订阅 `/topic/{topic_id}`，`None` 退订）。
    SetTopic(Option<u64>),
    /// 切换当前活跃 Chat 频道（`Some(channel_id)` 订阅 `/chat/{channel_id}`，`None` 退订）。
    SetChatChannel(Option<u64>),
    /// 过盾或刷新会话后恢复被 CF 挑战暂停的轮询。
    ResumeAfterCf,
    /// 更新 MessageBus 长轮询基础地址与跨域 `shared_session_key`。
    Configure {
        long_polling_base_url: Option<String>,
        shared_session_key: Option<String>,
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
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
struct MessageBusLoopContext {
    site_origin: String,
    user_id: Option<u64>,
    /// 工作区经 `SetUserWithEpoch` / `SwitchSiteContext` 传入的外部会话世代（默认 0，严格原样保存并透传，绝不私自修改）。
    external_session_epoch: u64,
    /// 后台轮询循环内部单调自增代次：仅用于判定轮询期间是否收到过站点/用户控制指令以拦截在途过期回包。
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
        }
    }

    fn matches_exact(&self, other: &Self) -> bool {
        self.site_origin == other.site_origin
            && self.user_id == other.user_id
            && self.external_session_epoch == other.external_session_epoch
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
        | MessageBusCommand::SetUserWithEpoch { user_id, .. } => {
            update_user_channels(channels, user_id)
        }
        MessageBusCommand::SetTopic(topic_id) => {
            replace_prefixed_channel(channels, "/topic/", topic_id.map(|tid| format!("/topic/{tid}")))
        }
        MessageBusCommand::SetChatChannel(channel_id) => {
            replace_prefixed_channel(channels, "/chat/", channel_id.map(|cid| format!("/chat/{cid}")))
        }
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
        } => {
            runtime_config.long_polling_base_url =
                normalize_non_empty_trimmed(long_polling_base_url, true);
            runtime_config.shared_session_key =
                normalize_non_empty_trimmed(shared_session_key, false);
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
        | MessageBusCommand::SetTopic(_)
        | MessageBusCommand::SetChatChannel(_) => Some(CHANNEL_CHANGE_DEBOUNCE),
        MessageBusCommand::Configure { .. }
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
    let mut forwarded = Vec::with_capacity(events.len());
    let mut status_advanced = false;

    for ev in events {
        if ev.channel == "/__status" {
            if let Some(status_map) = ev.data.as_object() {
                for (ch, val) in status_map {
                    if let Some(id) = parse_status_message_id(val)
                        && id >= 0
                        && let Some(cursor) = channels.get_mut(ch)
                        && (*cursor < 0 || id > *cursor)
                    {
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
        if let Some(cursor) = channels.get_mut(&ev.channel)
            && ev.message_id > *cursor
        {
            *cursor = ev.message_id;
        }
        forwarded.push(ev);
    }

    (forwarded, status_advanced)
}

/// 在核验轮询发起快照与当前上下文完全一致后，合并频道游标并为待转发事件写入不可变来源快照；
/// 若来源站点、用户或世代号已过时，则直接丢弃过期响应而不污染频道游标或投递给 UI。
pub fn apply_message_bus_events_with_context(
    channels: &mut HashMap<String, i64>,
    events: Vec<MessageBusEvent>,
    poll_ctx: &MessageBusContextSnapshot,
    current_ctx: &MessageBusContextSnapshot,
) -> (Vec<MessageBusEvent>, bool) {
    if !poll_ctx.matches_current(current_ctx) {
        return (Vec::new(), false);
    }
    let (mut forwarded, status_advanced) = apply_message_bus_events(channels, events);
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
    stopped: bool,
    wait_until: Option<tokio::time::Instant>,
    runtime_config: MessageBusRuntimeConfig,
    client_id: String,
    seq: u64,
    fail_count: u32,
    consecutive_404: u32,
    context: MessageBusLoopContext,
}

impl MessageBusLoopState {
    fn new(client_id: String, initial_origin: &str) -> Self {
        Self {
            channels: HashMap::new(),
            paused_by_cf: false,
            stopped: false,
            wait_until: None,
            runtime_config: MessageBusRuntimeConfig::default(),
            client_id,
            seq: 0,
            fail_count: 0,
            consecutive_404: 0,
            context: MessageBusLoopContext::new(initial_origin),
        }
    }

    fn reset_transport_state(&mut self) {
        self.channels.clear();
        self.paused_by_cf = false;
        self.wait_until = None;
        self.runtime_config = MessageBusRuntimeConfig::default();
        self.client_id = generate_client_id();
        self.seq = 0;
        self.fail_count = 0;
        self.consecutive_404 = 0;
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
            self.context.internal_poll_gen = self.context.internal_poll_gen.wrapping_add(1);
            self.reset_transport_state();
        }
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
                self.client_id = generate_client_id();
                self.seq = 0;
                self.fail_count = 0;
                self.consecutive_404 = 0;
                self.context.user_id = None;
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
                let next_origin = normalize_site_origin(&site_origin);
                let origin_changed =
                    !next_origin.is_empty() && next_origin != self.context.site_origin;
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
                if origin_changed
                    || user_id != self.context.user_id
                    || session_epoch != self.context.external_session_epoch
                {
                    self.context.user_id = user_id;
                    self.context.user_epoch = self.context.user_epoch.wrapping_add(1);
                }
                self.context.external_session_epoch = session_epoch;
                apply_command_with_delay_and_config(
                    MessageBusCommand::SetUserWithEpoch {
                        user_id,
                        site_origin: next_origin,
                        session_epoch,
                    },
                    &mut self.channels,
                    &mut self.paused_by_cf,
                    &mut self.stopped,
                    &mut self.wait_until,
                    &mut self.runtime_config,
                );
            }
            MessageBusCommand::SetUser(user_id) => {
                self.sync_origin_if_needed(client_origin);
                self.context.internal_poll_gen = self.context.internal_poll_gen.wrapping_add(1);
                if user_id != self.context.user_id {
                    self.context.user_id = user_id;
                    self.context.user_epoch = self.context.user_epoch.wrapping_add(1);
                }
                apply_command_with_delay_and_config(
                    MessageBusCommand::SetUser(user_id),
                    &mut self.channels,
                    &mut self.paused_by_cf,
                    &mut self.stopped,
                    &mut self.wait_until,
                    &mut self.runtime_config,
                );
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
                let (forwarded, status_advanced) = apply_message_bus_events_with_context(
                    &mut self.channels,
                    events,
                    &poll_snapshot,
                    &current_snapshot,
                );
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
                debug!("MessageBus 收到 401，已移除通知频道订阅");
                self.channels.retain(|ch, _| {
                    !ch.starts_with("/notification/") && !ch.starts_with("/notification-alert/")
                });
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

        if state.channels.is_empty() || state.paused_by_cf {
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
        if state.channels.is_empty() {
            continue;
        }

        state.seq = state.seq.wrapping_add(1);
        let poll_ctx = state.context.clone();
        let poll_client = client.pinned_to_current_site();
        let snapshot: Vec<(String, i64)> =
            state.channels.iter().map(|(k, v)| (k.clone(), *v)).collect();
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
        };
        let stale_site = MessageBusContextSnapshot {
            site_origin: "https://linux.do".to_string(),
            user_id: Some(42),
            session_epoch: 2,
        };
        let stale_user = MessageBusContextSnapshot {
            site_origin: "https://idcflare.com".to_string(),
            user_id: Some(84),
            session_epoch: 2,
        };
        let stale_epoch = MessageBusContextSnapshot {
            site_origin: "https://idcflare.com".to_string(),
            user_id: Some(42),
            session_epoch: 1,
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
}
