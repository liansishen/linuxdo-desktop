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

/// 控制后台 MessageBus 订阅集合的指令。
#[derive(Debug, Clone)]
pub enum MessageBusCommand {
    /// 切换当前登录用户频道（`Some(user_id)` 成对订阅 `/notification/{user_id}` 与 `/notification-alert/{user_id}`，`None` 成对退订）。
    SetUser(Option<u64>),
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

fn apply_command_internal(
    cmd: MessageBusCommand,
    channels: &mut HashMap<String, i64>,
    paused_by_cf: &mut bool,
    stopped: &mut bool,
    runtime_config: &mut MessageBusRuntimeConfig,
) -> bool {
    match cmd {
        MessageBusCommand::SetUser(user_id) => {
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
        MessageBusCommand::ResetForSiteSwitch => {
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
    if matches!(cmd, MessageBusCommand::ResetForSiteSwitch) {
        let _ = apply_command_internal(cmd, channels, paused_by_cf, stopped, runtime_config);
        *wait_until = None;
        return;
    }
    let extra_delay = match &cmd {
        MessageBusCommand::ResumeAfterCf => Some(RESUME_AFTER_CF_DELAY),
        MessageBusCommand::SetUser(_)
        | MessageBusCommand::SetTopic(_)
        | MessageBusCommand::SetChatChannel(_) => Some(CHANNEL_CHANGE_DEBOUNCE),
        MessageBusCommand::Configure { .. }
        | MessageBusCommand::Stop
        | MessageBusCommand::ResetForSiteSwitch => None,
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

#[allow(clippy::too_many_arguments)]
fn dispatch_loop_command(
    cmd: MessageBusCommand,
    channels: &mut HashMap<String, i64>,
    paused_by_cf: &mut bool,
    stopped: &mut bool,
    wait_until: &mut Option<tokio::time::Instant>,
    runtime_config: &mut MessageBusRuntimeConfig,
    client_id: &mut String,
    seq: &mut u64,
    fail_count: &mut u32,
    consecutive_404: &mut u32,
) {
    let is_reset = matches!(cmd, MessageBusCommand::ResetForSiteSwitch);
    apply_command_with_delay_and_config(
        cmd,
        channels,
        paused_by_cf,
        stopped,
        wait_until,
        runtime_config,
    );
    if is_reset {
        *client_id = generate_client_id();
        *seq = 0;
        *fail_count = 0;
        *consecutive_404 = 0;
    }
}

async fn run_loop(
    mut client_id: String,
    client: DiscourseClient,
    mut cmd_rx: tokio_mpsc::UnboundedReceiver<MessageBusCommand>,
    event_tx: futures_mpsc::UnboundedSender<MessageBusEvent>,
) {
    let mut channels: HashMap<String, i64> = HashMap::new();
    let mut seq = 0u64;
    let mut fail_count = 0u32;
    let mut consecutive_404 = 0u32;
    let mut paused_by_cf = false;
    let mut stopped = false;
    let mut wait_until: Option<tokio::time::Instant> = None;
    let mut runtime_config = MessageBusRuntimeConfig::default();

    while !stopped {
        while let Ok(cmd) = cmd_rx.try_recv() {
            dispatch_loop_command(
                cmd,
                &mut channels,
                &mut paused_by_cf,
                &mut stopped,
                &mut wait_until,
                &mut runtime_config,
                &mut client_id,
                &mut seq,
                &mut fail_count,
                &mut consecutive_404,
            );
        }
        if stopped {
            break;
        }

        if channels.is_empty() || paused_by_cf {
            match cmd_rx.recv().await {
                Some(cmd) => dispatch_loop_command(
                    cmd,
                    &mut channels,
                    &mut paused_by_cf,
                    &mut stopped,
                    &mut wait_until,
                    &mut runtime_config,
                    &mut client_id,
                    &mut seq,
                    &mut fail_count,
                    &mut consecutive_404,
                ),
                None => break,
            }
            continue;
        }

        if let Some(target) = wait_until {
            let now = tokio::time::Instant::now();
            if target > now {
                let cmd_fut = pin!(cmd_rx.recv());
                let sleep_fut = pin!(tokio::time::sleep_until(target));
                match select(cmd_fut, sleep_fut).await {
                    Either::Left((cmd, _)) => {
                        match cmd {
                            Some(c) => dispatch_loop_command(
                                c,
                                &mut channels,
                                &mut paused_by_cf,
                                &mut stopped,
                                &mut wait_until,
                                &mut runtime_config,
                                &mut client_id,
                                &mut seq,
                                &mut fail_count,
                                &mut consecutive_404,
                            ),
                            None => stopped = true,
                        }
                        continue;
                    }
                    Either::Right(((), _)) => {
                        wait_until = None;
                    }
                }
            } else {
                wait_until = None;
            }
        }

        seq = seq.wrapping_add(1);
        let snapshot: Vec<(String, i64)> = channels.iter().map(|(k, v)| (k.clone(), *v)).collect();
        let poll_base_owned = runtime_config.long_polling_base_url.clone();
        let poll_key_owned = runtime_config.shared_session_key.clone();

        let selected = {
            let cmd_fut = pin!(cmd_rx.recv());
            let poll_fut = pin!(client.poll_message_bus_with_config(
                &client_id,
                &snapshot,
                seq,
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
                    Some(c) => dispatch_loop_command(
                        c,
                        &mut channels,
                        &mut paused_by_cf,
                        &mut stopped,
                        &mut wait_until,
                        &mut runtime_config,
                        &mut client_id,
                        &mut seq,
                        &mut fail_count,
                        &mut consecutive_404,
                    ),
                    None => stopped = true,
                }
                continue;
            }
            Ok(res) => res,
        };

        let delay = match outcome {
            Ok(events) => {
                fail_count = 0;
                consecutive_404 = 0;
                let (forwarded, status_advanced) =
                    apply_message_bus_events(&mut channels, events);
                let got_data = !forwarded.is_empty();
                for ev in forwarded {
                    let _ = event_tx.unbounded_send(ev);
                }
                // 收到业务事件或首次通过 `/__status` 推进基线游标后，2 秒内快速发起带真实游标的长轮询
                compute_poll_delay(got_data || status_advanced, 0, None)
            }
            Err(DiscourseError::CfChallenge { status, .. }) => {
                warn!(status, "MessageBus 命中 Cloudflare 验证，已静默暂停等待过盾");
                paused_by_cf = true;
                continue;
            }
            Err(DiscourseError::Unauthorized) => {
                debug!("MessageBus 收到 401，已移除通知频道订阅");
                channels.retain(|ch, _| {
                    !ch.starts_with("/notification/") && !ch.starts_with("/notification-alert/")
                });
                fail_count = 0;
                consecutive_404 = 0;
                DEFAULT_POLL_INTERVAL
            }
            Err(DiscourseError::RateLimited { retry_after_secs }) => {
                consecutive_404 = 0;
                fail_count = fail_count.saturating_add(1);
                compute_poll_delay(false, fail_count, retry_after_secs)
            }
            Err(DiscourseError::HttpStatus { status: 404, .. }) => {
                on_not_found_delay(&mut fail_count, &mut consecutive_404, &client_id)
            }
            Err(err) => {
                debug!("MessageBus 轮询暂时失败: {err}");
                consecutive_404 = 0;
                fail_count = fail_count.saturating_add(1);
                compute_poll_delay(false, fail_count, None)
            }
        };

        let next_at = tokio::time::Instant::now() + delay;
        wait_until = Some(match wait_until {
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
            let mut channels = HashMap::new();
            let mut paused = false;
            let mut stopped = false;
            let mut wait_until = Some(tokio::time::Instant::now() + Duration::from_secs(30));
            let mut runtime_config = MessageBusRuntimeConfig {
                long_polling_base_url: Some("https://poll.linux.do".to_string()),
                shared_session_key: Some("sess-key".to_string()),
            };
            let mut client_id = "0123456789abcdef0123456789abcdef".to_string();
            let mut seq = 9_u64;
            let mut fail_count = 3_u32;
            let mut consecutive_404 = 1_u32;

            dispatch_loop_command(
                MessageBusCommand::SetUser(Some(77)),
                &mut channels,
                &mut paused,
                &mut stopped,
                &mut wait_until,
                &mut runtime_config,
                &mut client_id,
                &mut seq,
                &mut fail_count,
                &mut consecutive_404,
            );
            dispatch_loop_command(
                MessageBusCommand::SetTopic(Some(500)),
                &mut channels,
                &mut paused,
                &mut stopped,
                &mut wait_until,
                &mut runtime_config,
                &mut client_id,
                &mut seq,
                &mut fail_count,
                &mut consecutive_404,
            );
            assert_eq!(channels.get("/notification/77"), Some(&-1));
            assert_eq!(channels.get("/notification-alert/77"), Some(&-1));
            assert_eq!(channels.get("/topic/500"), Some(&-1));

            paused = true;
            dispatch_loop_command(
                MessageBusCommand::ResetForSiteSwitch,
                &mut channels,
                &mut paused,
                &mut stopped,
                &mut wait_until,
                &mut runtime_config,
                &mut client_id,
                &mut seq,
                &mut fail_count,
                &mut consecutive_404,
            );
            assert!(channels.is_empty());
            assert!(!paused);
            assert_eq!(wait_until, None);
            assert_eq!(runtime_config, MessageBusRuntimeConfig::default());
            assert_eq!(seq, 0);
            assert_eq!(fail_count, 0);
            assert_eq!(consecutive_404, 0);
            assert_ne!(client_id, "0123456789abcdef0123456789abcdef");
        });
    }
}
