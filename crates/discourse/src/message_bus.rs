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

/// 控制后台 MessageBus 订阅集合的指令。
#[derive(Debug, Clone)]
pub enum MessageBusCommand {
    /// 切换当前登录用户频道（`Some(user_id)` 订阅 `/notification/{user_id}`，`None` 退订）。
    SetUser(Option<u64>),
    /// 切换当前阅读话题频道（`Some(topic_id)` 订阅 `/topic/{topic_id}`，`None` 退订）。
    SetTopic(Option<u64>),
    /// 切换当前活跃 Chat 频道（`Some(channel_id)` 订阅 `/chat/{channel_id}`，`None` 退订）。
    SetChatChannel(Option<u64>),
    /// 切换正在生成 AI 摘要的话题（`Some(topic_id)` 订阅 `/discourse-ai/summaries/topic/{topic_id}`，`None` 退订）。
    SetAiSummaryTopic(Option<u64>),
    /// 过盾或刷新会话后恢复被 CF 挑战暂停的轮询。
    ResumeAfterCf,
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

    /// 更新正在监听流式生成的 AI 摘要话题 ID。
    pub fn set_ai_summary_topic(&self, topic_id: Option<u64>) {
        let _ = self
            .cmd_tx
            .send(MessageBusCommand::SetAiSummaryTopic(topic_id));
    }

    /// WebView2 过盾完成后恢复实时推送。
    pub fn resume_after_cf(&self) {
        let _ = self.cmd_tx.send(MessageBusCommand::ResumeAfterCf);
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
    let pid = std::process::id();
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!("linuxdo{pid:04x}{nanos:016x}")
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

fn apply_command(
    cmd: MessageBusCommand,
    channels: &mut HashMap<String, i64>,
    paused_by_cf: &mut bool,
    stopped: &mut bool,
) {
    match cmd {
        MessageBusCommand::SetUser(user_id) => {
            channels.retain(|ch, _| !ch.starts_with("/notification/"));
            if let Some(uid) = user_id {
                channels.entry(format!("/notification/{uid}")).or_insert(-1);
            }
        }
        MessageBusCommand::SetTopic(topic_id) => {
            channels.retain(|ch, _| !ch.starts_with("/topic/"));
            if let Some(tid) = topic_id {
                channels.entry(format!("/topic/{tid}")).or_insert(-1);
            }
        }
        MessageBusCommand::SetChatChannel(channel_id) => {
            channels.retain(|ch, _| !ch.starts_with("/chat/"));
            if let Some(cid) = channel_id {
                channels.entry(format!("/chat/{cid}")).or_insert(-1);
            }
        }
        MessageBusCommand::SetAiSummaryTopic(topic_id) => {
            channels.retain(|ch, _| !ch.starts_with("/discourse-ai/summaries/topic/"));
            if let Some(tid) = topic_id {
                channels
                    .entry(format!("/discourse-ai/summaries/topic/{tid}"))
                    .or_insert(-1);
            }
        }
        MessageBusCommand::ResumeAfterCf => {
            *paused_by_cf = false;
        }
        MessageBusCommand::Stop => {
            *stopped = true;
        }
    }
}

fn apply_command_with_delay(
    cmd: MessageBusCommand,
    channels: &mut HashMap<String, i64>,
    paused_by_cf: &mut bool,
    stopped: &mut bool,
    wait_until: &mut Option<tokio::time::Instant>,
) {
    let extra_delay = match &cmd {
        MessageBusCommand::ResumeAfterCf => Some(RESUME_AFTER_CF_DELAY),
        MessageBusCommand::SetUser(_)
        | MessageBusCommand::SetTopic(_)
        | MessageBusCommand::SetChatChannel(_)
        | MessageBusCommand::SetAiSummaryTopic(_) => Some(CHANNEL_CHANGE_DEBOUNCE),
        MessageBusCommand::Stop => None,
    };
    apply_command(cmd, channels, paused_by_cf, stopped);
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

async fn run_loop(
    client_id: String,
    client: DiscourseClient,
    mut cmd_rx: tokio_mpsc::UnboundedReceiver<MessageBusCommand>,
    event_tx: futures_mpsc::UnboundedSender<MessageBusEvent>,
) {
    let mut channels: HashMap<String, i64> = HashMap::new();
    let mut seq = 0u64;
    let mut fail_count = 0u32;
    let mut paused_by_cf = false;
    let mut stopped = false;
    let mut wait_until: Option<tokio::time::Instant> = None;

    while !stopped {
        while let Ok(cmd) = cmd_rx.try_recv() {
            apply_command_with_delay(
                cmd,
                &mut channels,
                &mut paused_by_cf,
                &mut stopped,
                &mut wait_until,
            );
        }
        if stopped {
            break;
        }

        if channels.is_empty() || paused_by_cf {
            match cmd_rx.recv().await {
                Some(cmd) => apply_command_with_delay(
                    cmd,
                    &mut channels,
                    &mut paused_by_cf,
                    &mut stopped,
                    &mut wait_until,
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
                            Some(c) => apply_command_with_delay(
                                c,
                                &mut channels,
                                &mut paused_by_cf,
                                &mut stopped,
                                &mut wait_until,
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

        let outcome = {
            let cmd_fut = pin!(cmd_rx.recv());
            let poll_fut = pin!(client.poll_message_bus(&client_id, &snapshot, seq));
            match select(cmd_fut, poll_fut).await {
                Either::Left((cmd, _)) => {
                    match cmd {
                        Some(c) => apply_command_with_delay(
                            c,
                            &mut channels,
                            &mut paused_by_cf,
                            &mut stopped,
                            &mut wait_until,
                        ),
                        None => stopped = true,
                    }
                    continue;
                }
                Either::Right((res, _)) => res,
            }
        };

        let delay = match outcome {
            Ok(events) => {
                fail_count = 0;
                let mut got_data = false;
                for ev in events {
                    if let Some(cursor) = channels.get_mut(&ev.channel)
                        && ev.message_id > *cursor
                    {
                        *cursor = ev.message_id;
                    }
                    if !ev.channel.starts_with("/__status") {
                        got_data = true;
                        let _ = event_tx.unbounded_send(ev);
                    }
                }
                compute_poll_delay(got_data, 0, None)
            }
            Err(DiscourseError::CfChallenge { status, .. }) => {
                warn!(status, "MessageBus 命中 Cloudflare 验证，已静默暂停等待过盾");
                paused_by_cf = true;
                continue;
            }
            Err(DiscourseError::Unauthorized) => {
                debug!("MessageBus 收到 401，已移除通知频道订阅");
                channels.retain(|ch, _| !ch.starts_with("/notification/"));
                fail_count = 0;
                DEFAULT_POLL_INTERVAL
            }
            Err(DiscourseError::RateLimited { retry_after_secs }) => {
                fail_count = fail_count.saturating_add(1);
                compute_poll_delay(false, fail_count, retry_after_secs)
            }
            Err(err) => {
                debug!("MessageBus 轮询暂时失败: {err}");
                fail_count = fail_count.saturating_add(1);
                compute_poll_delay(false, fail_count, None)
            }
        };

        let cmd_fut = pin!(cmd_rx.recv());
        let sleep_fut = pin!(tokio::time::sleep(delay));
        if let Either::Left((cmd, _)) = select(cmd_fut, sleep_fut).await {
            match cmd {
                Some(c) => apply_command_with_delay(
                    c,
                    &mut channels,
                    &mut paused_by_cf,
                    &mut stopped,
                    &mut wait_until,
                ),
                None => stopped = true,
            }
        }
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
        assert_eq!(channels.get("/topic/1001"), Some(&-1));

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
        assert!(!channels.contains_key("/notification/42"));

        apply_command(
            MessageBusCommand::SetChatChannel(Some(77)),
            &mut channels,
            &mut paused,
            &mut stopped,
        );
        apply_command(
            MessageBusCommand::SetAiSummaryTopic(Some(888)),
            &mut channels,
            &mut paused,
            &mut stopped,
        );
        assert_eq!(channels.get("/chat/77"), Some(&-1));
        assert_eq!(channels.get("/discourse-ai/summaries/topic/888"), Some(&-1));

        apply_command(
            MessageBusCommand::SetChatChannel(Some(99)),
            &mut channels,
            &mut paused,
            &mut stopped,
        );
        apply_command(
            MessageBusCommand::SetAiSummaryTopic(None),
            &mut channels,
            &mut paused,
            &mut stopped,
        );
        assert!(!channels.contains_key("/chat/77"));
        assert_eq!(channels.get("/chat/99"), Some(&-1));
        assert!(!channels.contains_key("/discourse-ai/summaries/topic/888"));

        apply_command(
            MessageBusCommand::ResumeAfterCf,
            &mut channels,
            &mut paused,
            &mut stopped,
        );
        assert!(!paused);
    }
}
