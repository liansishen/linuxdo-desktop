//! 全局异步请求并发与滑动窗口速率限制调度器（参考 CFluxDo 限流机制）。

use std::{
    cmp::Ordering,
    collections::{BinaryHeap, VecDeque},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering as AtomicOrdering},
    },
    time::{Duration, Instant},
};

use tokio::sync::oneshot;

use crate::error::DiscourseError;

/// 默认最大并发请求数（对应 CFluxDo 均衡预设）。
pub const DEFAULT_MAX_CONCURRENT: u32 = 3;
/// 默认滑动窗口内最大请求数（对应 CFluxDo 均衡预设）。
pub const DEFAULT_MAX_PER_WINDOW: u32 = 6;
/// 默认滑动窗口时长（秒）。
pub const DEFAULT_WINDOW_SECONDS: u32 = 3;
/// 命中 429 真限流且无 Retry-After 时后台请求的默认退避时长（秒）。
const DEFAULT_RATE_LIMIT_BACKOFF_SECS: u64 = 15;
/// Cloudflare 挑战型 429（速率限制规则质询）分级冷却档位（秒）。
const CF_RATE_CHALLENGE_STEPS_SECS: [u64; 4] = [60, 90, 180, 300];
/// 挑战型 429 连续无撞击后重置阶梯档位的时间窗（秒）。
const CF_RATE_STREAK_RESET_SECS: u64 = 600;
/// 挑战型 429 冷却结束后，后台请求维持低速恢复期的时长（秒）。
const CF_RATE_RECOVERY_SECS: u64 = 20;
/// 低速恢复期内连续后台请求的最小发放间隔。
const CF_RATE_RECOVERY_SPACING: Duration = Duration::from_secs(1);

/// 请求调度参数配置（支持用户热更新）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RateLimitConfig {
    pub max_concurrent: u32,
    pub max_per_window: u32,
    pub window_seconds: u32,
}

impl Default for RateLimitConfig {
    fn default() -> Self {
        Self {
            max_concurrent: DEFAULT_MAX_CONCURRENT,
            max_per_window: DEFAULT_MAX_PER_WINDOW,
            window_seconds: DEFAULT_WINDOW_SECONDS,
        }
    }
}

impl RateLimitConfig {
    /// 按安全上下界规范化参数（1..=10 并发，2..=30 次/窗口，1..=10 秒窗口）。
    pub fn normalized(self) -> Self {
        Self {
            max_concurrent: self.max_concurrent.clamp(1, 10),
            max_per_window: self.max_per_window.clamp(2, 30),
            window_seconds: self.window_seconds.clamp(1, 10),
        }
    }
}

/// 请求调度优先级（数值越小优先级越高）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum RequestPriority {
    /// 用户主动写操作（发帖、回复、点赞、收藏、举报等）。
    High = 0,
    /// 普通可读数据请求（列表、详情、通知、搜索、个人资料等）。
    Normal = 1,
    /// 后台静默请求（阅读进度上报、自动保存草稿、后台轮询等）。
    Low = 2,
}

struct Waiter {
    priority: RequestPriority,
    seq: u64,
    tx: oneshot::Sender<SchedulerPermit>,
}

impl PartialEq for Waiter {
    fn eq(&self, other: &Self) -> bool {
        self.priority == other.priority && self.seq == other.seq
    }
}

impl Eq for Waiter {}

impl PartialOrd for Waiter {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Waiter {
    fn cmp(&self, other: &Self) -> Ordering {
        // BinaryHeap 为大顶堆，反转比较使高优先级(较小 enum 值)与较小 seq 先出队
        other
            .priority
            .cmp(&self.priority)
            .then_with(|| other.seq.cmp(&self.seq))
    }
}

struct SchedulerInner {
    config: RateLimitConfig,
    running: usize,
    seq: u64,
    timestamps: VecDeque<Instant>,
    waiters: BinaryHeap<Waiter>,
    bg_backoff_until: Option<Instant>,
    cf_rate_streak: u32,
    cf_rate_last_at: Option<Instant>,
    cf_rate_until: Option<Instant>,
    cf_rate_recovery_until: Option<Instant>,
    next_recovery_slot: Option<Instant>,
    next_wake_gen: u64,
    next_wake_at: Option<Instant>,
}

/// 并发槽位守护凭证（Drop 时自动归还槽位并触发后续调度，具备 Cancel-Safety）。
pub struct SchedulerPermit {
    scheduler: Arc<RequestScheduler>,
    armed: bool,
}

impl Drop for SchedulerPermit {
    fn drop(&mut self) {
        if self.armed {
            self.scheduler.release();
        }
    }
}

/// 同域共享的优先级 + 滑动窗口速率限制调度器。
pub struct RequestScheduler {
    inner: Mutex<SchedulerInner>,
    cf_verifying: AtomicBool,
}

impl RequestScheduler {
    /// 创建使用指定配置的调度器实例。
    pub fn new(config: RateLimitConfig) -> Arc<Self> {
        Arc::new(Self {
            inner: Mutex::new(SchedulerInner {
                config: config.normalized(),
                running: 0,
                seq: 0,
                timestamps: VecDeque::with_capacity(32),
                waiters: BinaryHeap::new(),
                bg_backoff_until: None,
                cf_rate_streak: 0,
                cf_rate_last_at: None,
                cf_rate_until: None,
                cf_rate_recovery_until: None,
                next_recovery_slot: None,
                next_wake_gen: 0,
                next_wake_at: None,
            }),
            cf_verifying: AtomicBool::new(false),
        })
    }

    /// 热更新调度参数，若额度放宽则立即尝试唤醒等待请求。
    pub fn update_config(self: &Arc<Self>, config: RateLimitConfig) {
        {
            let mut guard = self.inner.lock().expect("调度器锁被污染");
            guard.config = config.normalized();
            guard.next_wake_at = None;
            guard.next_wake_gen = guard.next_wake_gen.wrapping_add(1);
        }
        self.pump();
    }

    /// 返回当前生效的规范化限流配置。
    pub fn config(&self) -> RateLimitConfig {
        self.inner.lock().expect("调度器锁被污染").config
    }

    /// 标记是否处于 Cloudflare 验证中（期间暂停低优先级后台请求）。
    pub fn set_cf_verifying(&self, verifying: bool) {
        self.cf_verifying.store(verifying, AtomicOrdering::Release);
    }

    /// 查询当前是否正处于 Cloudflare 验证中。
    pub fn is_cf_verifying(&self) -> bool {
        self.cf_verifying.load(AtomicOrdering::Acquire)
    }

    /// 查询当前是否处于过盾验证或 429 后台限流退避期内。
    pub fn is_cf_or_rate_limited(&self) -> bool {
        if self.cf_verifying.load(AtomicOrdering::Acquire) {
            return true;
        }
        let now = Instant::now();
        let mut guard = self.inner.lock().expect("调度器锁被污染");
        if let Some(until) = guard.cf_rate_until {
            if now < until {
                return true;
            }
            guard.cf_rate_until = None;
        }
        if let Some(until) = guard.bg_backoff_until {
            if now < until {
                return true;
            }
            guard.bg_backoff_until = None;
        }
        false
    }

    /// 切换社区站点时清空上一站点的冷却、退避与验证阻塞状态。
    pub fn reset_rate_limit_state(&self) {
        self.cf_verifying.store(false, AtomicOrdering::Release);
        let mut guard = self.inner.lock().expect("调度器锁被污染");
        guard.bg_backoff_until = None;
        guard.cf_rate_streak = 0;
        guard.cf_rate_last_at = None;
        guard.cf_rate_until = None;
        guard.cf_rate_recovery_until = None;
        guard.next_recovery_slot = None;
        guard.timestamps.clear();
        guard.next_wake_at = None;
        guard.next_wake_gen = guard.next_wake_gen.wrapping_add(1);
    }

    /// 记录一次 429 真限流响应，使后续低优先级后台请求进入短暂退避。
    pub fn report_rate_limited(&self, retry_after_secs: Option<u64>) {
        let secs = retry_after_secs
            .unwrap_or(DEFAULT_RATE_LIMIT_BACKOFF_SECS)
            .clamp(3, 180);
        let until = Instant::now() + Duration::from_secs(secs);
        let mut guard = self.inner.lock().expect("调度器锁被污染");
        if guard.bg_backoff_until.is_none_or(|prev| until > prev) {
            guard.bg_backoff_until = Some(until);
        }
    }

    /// 记录一次 Cloudflare 挑战型 429（速率质询）：进入分级冷却并同步暂停后台请求。
    ///
    /// 若当前已在冷却窗口内，直接返回剩余冷却时间（不升档、不延长时间）。
    pub fn report_cf_rate_challenge(&self, retry_after_secs: Option<u64>) -> Duration {
        let now = Instant::now();
        let mut guard = self.inner.lock().expect("调度器锁被污染");
        if let Some(until) = guard.cf_rate_until {
            if now < until {
                return until.saturating_duration_since(now);
            }
            guard.cf_rate_until = None;
        }

        if guard
            .cf_rate_last_at
            .is_some_and(|last| now.saturating_duration_since(last).as_secs() >= CF_RATE_STREAK_RESET_SECS)
        {
            guard.cf_rate_streak = 0;
        }

        let idx = (guard.cf_rate_streak as usize).min(CF_RATE_CHALLENGE_STEPS_SECS.len() - 1);
        let base = CF_RATE_CHALLENGE_STEPS_SECS[idx];
        let secs = retry_after_secs.unwrap_or(base).max(base).min(300);
        let wait = Duration::from_secs(secs);
        let until = now + wait;

        guard.cf_rate_streak = guard.cf_rate_streak.saturating_add(1);
        guard.cf_rate_last_at = Some(now);
        guard.cf_rate_until = Some(until);
        guard.cf_rate_recovery_until = Some(until + Duration::from_secs(CF_RATE_RECOVERY_SECS));
        guard.next_recovery_slot = None;
        if guard.bg_backoff_until.is_none_or(|prev| until > prev) {
            guard.bg_backoff_until = Some(until);
        }
        wait
    }

    /// 返回当前挑战型 429 剩余冷却时长；无冷却或已过期则归零并返回 `Duration::ZERO`。
    pub fn cf_rate_challenge_remaining(&self) -> Duration {
        let now = Instant::now();
        let mut guard = self.inner.lock().expect("调度器锁被污染");
        if let Some(until) = guard.cf_rate_until {
            if now < until {
                return until.saturating_duration_since(now);
            }
            guard.cf_rate_until = None;
        }
        Duration::ZERO
    }

    /// 记录一次未走调度队列的直发请求（如 CSRF 刷新、OTP 兑换），使其计入共享滑动窗口预算。
    pub fn record_direct_request(&self) {
        let now = Instant::now();
        let mut guard = self.inner.lock().expect("调度器锁被污染");
        Self::evict_expired(&mut guard, now);
        guard.timestamps.push_back(now);
    }

    /// 申请必须直连主站的媒体资源调度许可；在过盾、429 冷却或冷却后低速恢复期内直接让路拒绝。
    pub async fn acquire_media_permit(
        self: &Arc<Self>,
    ) -> Result<SchedulerPermit, DiscourseError> {
        if self.cf_verifying.load(AtomicOrdering::Acquire) {
            return Err(DiscourseError::RateLimited {
                retry_after_secs: Some(5),
            });
        }
        {
            let now = Instant::now();
            let mut guard = self.inner.lock().expect("调度器锁被污染");
            if let Some(until) = guard.cf_rate_until {
                if now < until {
                    return Err(DiscourseError::RateLimited {
                        retry_after_secs: Some(until.saturating_duration_since(now).as_secs().max(1)),
                    });
                }
                guard.cf_rate_until = None;
            }
            if let Some(until) = guard.bg_backoff_until {
                if now < until {
                    return Err(DiscourseError::RateLimited {
                        retry_after_secs: Some(until.saturating_duration_since(now).as_secs().max(1)),
                    });
                }
                guard.bg_backoff_until = None;
            }
            if let Some(until) = guard.cf_rate_recovery_until {
                if now < until {
                    return Err(DiscourseError::RateLimited {
                        retry_after_secs: Some(until.saturating_duration_since(now).as_secs().max(1)),
                    });
                }
                guard.cf_rate_recovery_until = None;
                guard.next_recovery_slot = None;
            }
        }
        self.acquire(RequestPriority::Low).await
    }

    /// 检查 `Low` 优先级请求在当前时刻是否应被退避拒绝或需在低速恢复期等待的时长。
    fn check_low_priority_gate(&self) -> Result<Duration, DiscourseError> {
        if self.cf_verifying.load(AtomicOrdering::Acquire) {
            return Err(DiscourseError::RateLimited {
                retry_after_secs: Some(5),
            });
        }
        let now = Instant::now();
        let mut guard = self.inner.lock().expect("调度器锁被污染");
        if let Some(until) = guard.cf_rate_until {
            if now < until {
                let rem = until.saturating_duration_since(now).as_secs().max(1);
                return Err(DiscourseError::RateLimited {
                    retry_after_secs: Some(rem),
                });
            }
            guard.cf_rate_until = None;
        }
        if let Some(until) = guard.bg_backoff_until {
            if now < until {
                let rem = until.saturating_duration_since(now).as_secs().max(1);
                return Err(DiscourseError::RateLimited {
                    retry_after_secs: Some(rem),
                });
            }
            guard.bg_backoff_until = None;
        }
        if let Some(recovery_until) = guard.cf_rate_recovery_until {
            if now < recovery_until {
                let slot = guard
                    .next_recovery_slot
                    .map_or(now, |prev| prev.max(now));
                guard.next_recovery_slot = Some(slot + CF_RATE_RECOVERY_SPACING);
                return Ok(slot.saturating_duration_since(now));
            }
            guard.cf_rate_recovery_until = None;
            guard.next_recovery_slot = None;
        }
        Ok(Duration::ZERO)
    }

    /// 请求并等待发放调度许可；`Low` 优先级在过盾期或 429 退避期内将直接跳过并返回限流错误。
    pub async fn acquire(
        self: &Arc<Self>,
        priority: RequestPriority,
    ) -> Result<SchedulerPermit, DiscourseError> {
        if priority == RequestPriority::Low {
            let recovery_wait = self.check_low_priority_gate()?;
            if !recovery_wait.is_zero() {
                tokio::time::sleep(recovery_wait).await;
                // 睡醒后二次复核是否重新触发了过盾或 429 退避
                if self.cf_verifying.load(AtomicOrdering::Acquire) {
                    return Err(DiscourseError::RateLimited {
                        retry_after_secs: Some(5),
                    });
                }
                let now = Instant::now();
                let mut guard = self.inner.lock().expect("调度器锁被污染");
                if let Some(until) = guard.cf_rate_until {
                    if now < until {
                        return Err(DiscourseError::RateLimited {
                            retry_after_secs: Some(
                                until.saturating_duration_since(now).as_secs().max(1),
                            ),
                        });
                    }
                    guard.cf_rate_until = None;
                }
                if let Some(until) = guard.bg_backoff_until {
                    if now < until {
                        return Err(DiscourseError::RateLimited {
                            retry_after_secs: Some(
                                until.saturating_duration_since(now).as_secs().max(1),
                            ),
                        });
                    }
                    guard.bg_backoff_until = None;
                }
            }
        }

        let rx = {
            let now = Instant::now();
            let mut guard = self.inner.lock().expect("调度器锁被污染");
            Self::evict_expired(&mut guard, now);
            let max_concurrent = guard.config.max_concurrent as usize;
            let max_per_window = guard.config.max_per_window as usize;

            if guard.waiters.is_empty()
                && guard.running < max_concurrent
                && guard.timestamps.len() < max_per_window
            {
                guard.running += 1;
                guard.timestamps.push_back(now);
                return Ok(SchedulerPermit {
                    scheduler: Arc::clone(self),
                    armed: true,
                });
            }

            let (tx, rx) = oneshot::channel();
            let seq = guard.seq;
            guard.seq = guard.seq.wrapping_add(1);
            guard.waiters.push(Waiter { priority, seq, tx });
            rx
        };

        self.pump();

        rx.await.map_err(|_| {
            DiscourseError::Network("请求调度器已关闭或取消".to_string())
        })
    }

    fn release(self: &Arc<Self>) {
        {
            let mut guard = self.inner.lock().expect("调度器锁被污染");
            guard.running = guard.running.saturating_sub(1);
        }
        self.pump();
    }

    fn evict_expired(guard: &mut SchedulerInner, now: Instant) {
        let window = Duration::from_secs(u64::from(guard.config.window_seconds));
        while let Some(&front) = guard.timestamps.front() {
            if now.saturating_duration_since(front) >= window {
                guard.timestamps.pop_front();
            } else {
                break;
            }
        }
    }

    fn pump(self: &Arc<Self>) {
        let schedule_wake: Option<(Instant, u64)>;

        {
            let now = Instant::now();
            let mut guard = self.inner.lock().expect("调度器锁被污染");
            Self::evict_expired(&mut guard, now);

            let max_concurrent = guard.config.max_concurrent as usize;
            let max_per_window = guard.config.max_per_window as usize;
            let window = Duration::from_secs(u64::from(guard.config.window_seconds));
            let mut wake_needed: Option<Instant> = None;

            while guard.running < max_concurrent && !guard.waiters.is_empty() {
                if guard.timestamps.len() >= max_per_window {
                    if let Some(&oldest) = guard.timestamps.front() {
                        let candidate = oldest + window + Duration::from_millis(2);
                        wake_needed = Some(candidate);
                    }
                    break;
                }

                let Some(waiter) = guard.waiters.pop() else {
                    break;
                };
                if waiter.tx.is_closed() {
                    continue;
                }

                guard.running += 1;
                let permit = SchedulerPermit {
                    scheduler: Arc::clone(self),
                    armed: true,
                };
                match waiter.tx.send(permit) {
                    Ok(()) => {
                        guard.timestamps.push_back(now);
                    }
                    Err(mut rejected) => {
                        rejected.armed = false;
                        guard.running = guard.running.saturating_sub(1);
                    }
                }
            }

            schedule_wake = if let Some(target_at) = wake_needed {
                let need_new = match guard.next_wake_at {
                    None => true,
                    Some(prev) => prev <= now || target_at < prev,
                };
                if need_new {
                    guard.next_wake_at = Some(target_at);
                    guard.next_wake_gen = guard.next_wake_gen.wrapping_add(1);
                    Some((target_at, guard.next_wake_gen))
                } else {
                    None
                }
            } else {
                None
            };
        }

        if let Some((wake_at, gen_id)) = schedule_wake
            && let Ok(rt) = tokio::runtime::Handle::try_current()
        {
            let sched = Arc::clone(self);
            rt.spawn(async move {
                tokio::time::sleep_until(tokio::time::Instant::from_std(wake_at)).await;
                {
                    let mut guard = sched.inner.lock().expect("调度器锁被污染");
                    if guard.next_wake_gen == gen_id {
                        guard.next_wake_at = None;
                    }
                }
                sched.pump();
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    use std::time::{Duration, Instant};

    use tokio::sync::Mutex as AsyncMutex;

    use super::{RateLimitConfig, RequestPriority, RequestScheduler};
    use crate::error::DiscourseError;

    #[test]
    fn normalizes_rate_limit_config_bounds() {
        let low = RateLimitConfig {
            max_concurrent: 0,
            max_per_window: 1,
            window_seconds: 0,
        }
        .normalized();
        assert_eq!(
            low,
            RateLimitConfig {
                max_concurrent: 1,
                max_per_window: 2,
                window_seconds: 1,
            }
        );

        let high = RateLimitConfig {
            max_concurrent: 99,
            max_per_window: 99,
            window_seconds: 99,
        }
        .normalized();
        assert_eq!(
            high,
            RateLimitConfig {
                max_concurrent: 10,
                max_per_window: 30,
                window_seconds: 10,
            }
        );
    }

    #[test]
    fn enforces_max_concurrent_and_priority_order() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let sched = RequestScheduler::new(RateLimitConfig {
                max_concurrent: 1,
                max_per_window: 20,
                window_seconds: 2,
            });

            let hold = sched.acquire(RequestPriority::Normal).await.expect("首槽位");
            let order = Arc::new(AsyncMutex::new(Vec::<&'static str>::new()));

            let s1 = Arc::clone(&sched);
            let o1 = Arc::clone(&order);
            let t_low = tokio::spawn(async move {
                let _p = s1.acquire(RequestPriority::Low).await.unwrap();
                o1.lock().await.push("low");
            });

            tokio::time::sleep(Duration::from_millis(15)).await;

            let s2 = Arc::clone(&sched);
            let o2 = Arc::clone(&order);
            let t_high = tokio::spawn(async move {
                let _p = s2.acquire(RequestPriority::High).await.unwrap();
                o2.lock().await.push("high");
            });

            tokio::time::sleep(Duration::from_millis(15)).await;
            drop(hold);

            t_low.await.unwrap();
            t_high.await.unwrap();
            assert_eq!(*order.lock().await, vec!["high", "low"]);
        });
    }

    #[test]
    fn sliding_window_paces_burst_requests_and_supports_hot_update() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let sched = RequestScheduler::new(RateLimitConfig {
                max_concurrent: 5,
                max_per_window: 2,
                window_seconds: 1,
            });

            let start = Instant::now();
            let active = Arc::new(AtomicUsize::new(0));
            let max_seen = Arc::new(AtomicUsize::new(0));

            let mut handles = Vec::new();
            for _ in 0..3 {
                let s = Arc::clone(&sched);
                let active_c = Arc::clone(&active);
                let max_c = Arc::clone(&max_seen);
                handles.push(tokio::spawn(async move {
                    let _p = s.acquire(RequestPriority::Normal).await.unwrap();
                    let cur = active_c.fetch_add(1, Ordering::SeqCst) + 1;
                    max_c.fetch_max(cur, Ordering::SeqCst);
                    tokio::time::sleep(Duration::from_millis(20)).await;
                    active_c.fetch_sub(1, Ordering::SeqCst);
                }));
            }
            for h in handles {
                h.await.unwrap();
            }
            assert!(start.elapsed() >= Duration::from_millis(850));
            assert!(max_seen.load(Ordering::SeqCst) <= 2);

            sched.update_config(RateLimitConfig {
                max_concurrent: 6,
                max_per_window: 15,
                window_seconds: 3,
            });
            assert_eq!(sched.config().max_per_window, 15);
        });
    }

    #[test]
    fn low_priority_skips_during_cf_or_rate_limit_backoff() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let sched = RequestScheduler::new(RateLimitConfig::default());
            sched.set_cf_verifying(true);
            assert!(matches!(
                sched.acquire(RequestPriority::Low).await,
                Err(DiscourseError::RateLimited { .. })
            ));
            let _high = sched
                .acquire(RequestPriority::High)
                .await
                .expect("高优先级不受阻塞");
            sched.set_cf_verifying(false);

            sched.report_rate_limited(Some(10));
            assert!(sched.is_cf_or_rate_limited());
            assert!(matches!(
                sched.acquire(RequestPriority::Low).await,
                Err(DiscourseError::RateLimited { .. })
            ));
        });
    }

    #[test]
    fn cf_rate_challenge_escalates_steps_without_double_counting_active_window() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let sched = RequestScheduler::new(RateLimitConfig::default());

            // 首次命中挑战型 429 -> 60s 冷却并冻结 Low 优先级后台流量
            let w1 = sched.report_cf_rate_challenge(None);
            assert_eq!(w1, Duration::from_secs(60));
            assert!(sched.cf_rate_challenge_remaining() > Duration::ZERO);
            assert!(sched.is_cf_or_rate_limited());
            assert!(matches!(
                sched.acquire(RequestPriority::Low).await,
                Err(DiscourseError::RateLimited { .. })
            ));

            // 仍在同一冷却窗口内再次触发 -> 不升档、不延长
            let w_dup = sched.report_cf_rate_challenge(Some(120));
            assert!(w_dup <= Duration::from_secs(60));
            assert_eq!(sched.inner.lock().unwrap().cf_rate_streak, 1);

            // 模拟首轮冷却过期后再次触发 -> 升级到 90s
            {
                let mut guard = sched.inner.lock().unwrap();
                let expired = Instant::now() - Duration::from_secs(1);
                guard.cf_rate_until = Some(expired);
                guard.bg_backoff_until = Some(expired);
            }
            assert_eq!(sched.cf_rate_challenge_remaining(), Duration::ZERO);
            let w2 = sched.report_cf_rate_challenge(None);
            assert_eq!(w2, Duration::from_secs(90));
            assert_eq!(sched.inner.lock().unwrap().cf_rate_streak, 2);
        });
    }

    #[test]
    fn media_permit_rejects_backoff_and_recovery_spaces_low_requests() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let sched = RequestScheduler::new(RateLimitConfig {
                max_concurrent: 4,
                max_per_window: 2,
                window_seconds: 1,
            });

            // 1. 直发请求也计入滑窗，超出 max_per_window=2 后下一次 acquire 须等待滑窗推进
            sched.record_direct_request();
            sched.record_direct_request();
            let direct_wait_start = Instant::now();
            let _p = sched.acquire(RequestPriority::Normal).await.unwrap();
            assert!(direct_wait_start.elapsed() >= Duration::from_millis(850));

            // 2. 触发挑战型 429 后，media permit 与 Low 均立即被拒
            let _ = sched.report_cf_rate_challenge(None);
            assert!(matches!(
                sched.acquire_media_permit().await,
                Err(DiscourseError::RateLimited { .. })
            ));

            // 3. 模拟冷却刚刚到期（处于 20s 低速恢复期）：media 仍拒绝；连续 2 个 Low 间隔约 1s
            {
                let mut guard = sched.inner.lock().unwrap();
                let expired = Instant::now() - Duration::from_millis(10);
                guard.cf_rate_until = Some(expired);
                guard.bg_backoff_until = Some(expired);
                guard.cf_rate_recovery_until = Some(Instant::now() + Duration::from_secs(10));
                guard.next_recovery_slot = None;
                guard.timestamps.clear();
            }
            assert!(matches!(
                sched.acquire_media_permit().await,
                Err(DiscourseError::RateLimited { .. })
            ));
            let t0 = Instant::now();
            let _l1 = sched.acquire(RequestPriority::Low).await.unwrap();
            let _l2 = sched.acquire(RequestPriority::Low).await.unwrap();
            assert!(t0.elapsed() >= Duration::from_millis(850));
        });
    }
}
