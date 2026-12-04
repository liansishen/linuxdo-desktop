//! Stage 3 灯箱提交门：严格按 `cookie_store.state.read() -> route_state.read() -> lightbox_gate.lock()`
//! 无死锁三锁微秒级联合领取许可，确保任何不匹配分支对门状态零修改。

use std::sync::{Mutex, RwLock};

use linuxdo_discourse::{MediaEntryContext, SharedCookieStore};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct MediaRouteFenceState {
    pub origin: String,
    pub session_epoch: u64,
    pub route_epoch: u64,
}

impl MediaRouteFenceState {
    fn matches(&self, expected: &ExpectedLightboxCommit) -> bool {
        self.origin == expected.origin
            && self.session_epoch == expected.session_epoch
            && self.route_epoch == expected.route_epoch
    }
}

/// 媒体路由与主站会话代次围栏（三锁顺序中第 2 把锁）。
pub(crate) struct MediaRouteFence {
    inner: RwLock<MediaRouteFenceState>,
}

impl MediaRouteFence {
    pub fn new(origin: impl Into<String>, session_epoch: u64) -> Self {
        Self {
            inner: RwLock::new(MediaRouteFenceState {
                origin: origin.into(),
                session_epoch,
                route_epoch: 1,
            }),
        }
    }

    pub fn snapshot(&self) -> MediaRouteFenceState {
        match self.inner.read() {
            Ok(g) => g.clone(),
            Err(poisoned) => poisoned.into_inner().clone(),
        }
    }

    pub fn read_guard(&self) -> std::sync::RwLockReadGuard<'_, MediaRouteFenceState> {
        match self.inner.read() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        }
    }
}

/// 灯箱高风险副作用提交门当前状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LightboxGateState {
    Idle,
    Pending { instance_id: u64, action_id: u64 },
    CommittedBeforeCancel { instance_id: u64, action_id: u64 },
    Rejected { instance_id: u64, action_id: u64 },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct LightboxCommitInner {
    pub cancelled: bool,
    pub state: LightboxGateState,
}

/// 灯箱持久化保存 / 剪贴板写入领取门（三锁顺序中第 3 把叶锁）。
pub(crate) struct LightboxCommitGate {
    inner: Mutex<LightboxCommitInner>,
}

impl Default for LightboxCommitGate {
    fn default() -> Self {
        Self {
            inner: Mutex::new(LightboxCommitInner {
                cancelled: false,
                state: LightboxGateState::Idle,
            }),
        }
    }
}

impl LightboxCommitGate {
    #[cfg(test)]
    pub fn snapshot(&self) -> LightboxCommitInner {
        match self.inner.lock() {
            Ok(g) => *g,
            Err(poisoned) => *poisoned.into_inner(),
        }
    }
}

/// 发起灯箱复制/保存动作时捕获的全部权威匹配条件。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ExpectedLightboxCommit {
    pub core_auth_version: u64,
    pub origin: String,
    pub session_epoch: u64,
    pub route_epoch: u64,
    pub lightbox_instance_id: u64,
    pub action_id: u64,
}

impl ExpectedLightboxCommit {
    /// 与同步入口采样的 `MediaEntryContext` 及路由围栏做交叉一致性对齐；任何失配即拒绝。
    pub(crate) fn from_entry_context(
        core_auth_version: u64,
        route_snap: &MediaRouteFenceState,
        entry_ctx: &MediaEntryContext,
        lightbox_instance_id: u64,
        action_id: u64,
    ) -> Option<Self> {
        if entry_ctx.route_snapshot.base_url != route_snap.origin
            || entry_ctx.route_snapshot.route_epoch != route_snap.route_epoch
            || entry_ctx.session_epoch != route_snap.session_epoch
        {
            return None;
        }
        Some(Self {
            core_auth_version,
            origin: route_snap.origin.clone(),
            session_epoch: route_snap.session_epoch,
            route_epoch: route_snap.route_epoch,
            lightbox_instance_id,
            action_id,
        })
    }

    /// 核对当前提交凭据与已采样媒体入口上下文仍锚定于同站点、同会话代次与同路由代次。
    pub(crate) fn matches_entry_context(&self, entry_ctx: &MediaEntryContext) -> bool {
        self.origin == entry_ctx.route_snapshot.base_url
            && self.session_epoch == entry_ctx.session_epoch
            && self.route_epoch == entry_ctx.route_snapshot.route_epoch
    }
}

/// 三锁微秒级联合领取输出。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ClaimOutcome {
    /// 全部权威匹配，已将门推进为 `CommittedBeforeCancel` 并授权门外执行落盘/写入剪贴板。
    Granted,
    /// 当前门仍是本动作 `Pending`，但 `core_auth_version` / 路由 / `cancelled` 已失效，已置 `Rejected`。
    Rejected,
    /// 门内已不是本动作（如已切到 `Pending(B)` / 已领取 / 已空闲），严格只读未修改任何门字段。
    StaleNotOwner,
}

/// 在用户显式触发复制或保存动作时，于锁外将当前门置为唯一 `Pending`。
pub(crate) fn register_pending_action(
    gate: &LightboxCommitGate,
    instance_id: u64,
    action_id: u64,
) {
    let mut g = match gate.inner.lock() {
        Ok(g) => g,
        Err(poisoned) => poisoned.into_inner(),
    };
    g.cancelled = false;
    g.state = LightboxGateState::Pending {
        instance_id,
        action_id,
    };
}

/// 同实例切图、关闭灯箱或用户取消当前动作时，置 `cancelled = true`。
pub(crate) fn cancel_active_action(gate: &LightboxCommitGate) {
    let mut g = match gate.inner.lock() {
        Ok(g) => g,
        Err(poisoned) => poisoned.into_inner(),
    };
    g.cancelled = true;
}

/// 切站 / 登出 / 切号 / `MediaRouteState` 变更时严格按 `2. route_fence.write() -> 3. gate.lock()` 推进并置取消。
pub(crate) fn advance_route_and_cancel_lightbox(
    route_fence: &MediaRouteFence,
    gate: &LightboxCommitGate,
    origin: Option<String>,
    session_epoch: Option<u64>,
) -> MediaRouteFenceState {
    let mut r = match route_fence.inner.write() {
        Ok(g) => g,
        Err(poisoned) => poisoned.into_inner(),
    };
    if let Some(o) = origin {
        r.origin = o;
    }
    if let Some(se) = session_epoch {
        r.session_epoch = se;
    }
    r.route_epoch = r.route_epoch.wrapping_add(1).max(1);
    let snap = r.clone();

    let mut g = match gate.inner.lock() {
        Ok(g) => g,
        Err(poisoned) => poisoned.into_inner(),
    };
    g.cancelled = true;
    drop(g);
    drop(r);
    snap
}

/// 严格按 `1. cookie_store.state.read() -> 2. route_fence.read() -> 3. gate.lock()`
/// 微秒级联合领取提交许可；任何不匹配分支对 `gate` 严格只读返回 `StaleNotOwner`。
pub(crate) fn try_claim_lightbox_commit(
    cookie_store: &SharedCookieStore,
    route_fence: &MediaRouteFence,
    gate: &LightboxCommitGate,
    expected: &ExpectedLightboxCommit,
) -> ClaimOutcome {
    cookie_store.with_state_read_lock(|core_auth_version| {
        let route_guard = route_fence.read_guard();
        let mut gate_guard = match gate.inner.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };

        let is_owner_pending = matches!(
            gate_guard.state,
            LightboxGateState::Pending {
                instance_id,
                action_id
            } if instance_id == expected.lightbox_instance_id && action_id == expected.action_id
        );

        let outcome = if !is_owner_pending {
            // 严格只读：禁止触摸 gate_guard 任何字段，完整保护后继动作 Pending(B)
            ClaimOutcome::StaleNotOwner
        } else if core_auth_version == expected.core_auth_version
            && route_guard.matches(expected)
            && !gate_guard.cancelled
        {
            gate_guard.state = LightboxGateState::CommittedBeforeCancel {
                instance_id: expected.lightbox_instance_id,
                action_id: expected.action_id,
            };
            ClaimOutcome::Granted
        } else {
            gate_guard.state = LightboxGateState::Rejected {
                instance_id: expected.lightbox_instance_id,
                action_id: expected.action_id,
            };
            ClaimOutcome::Rejected
        };

        drop(gate_guard);
        drop(route_guard);
        outcome
    })
}

#[cfg(test)]
mod tests {
    use linuxdo_core::credentials::StoredCookie;
    use linuxdo_discourse::{MediaRouteSnapshot, RateLimitScope};

    use super::*;

    fn auth_cookie(val: &str) -> StoredCookie {
        StoredCookie {
            name: "_t".to_string(),
            value: val.to_string(),
            domain: ".linux.do".to_string(),
            path: "/".to_string(),
            secure: true,
            http_only: true,
            expires_at_unix: None,
        }
    }

    #[test]
    fn three_lock_claim_immediately_rejects_on_core_auth_version_change_before_ui_notification() {
        let store = SharedCookieStore::new();
        store.replace_all(vec![auth_cookie("session_a")]);
        let fence = MediaRouteFence::new("https://linux.do", 1);
        let gate = LightboxCommitGate::default();

        let core_v = store.core_auth_version();
        let r_snap = fence.snapshot();
        register_pending_action(&gate, 10, 1);

        let expected = ExpectedLightboxCommit {
            core_auth_version: core_v,
            origin: r_snap.origin,
            session_epoch: r_snap.session_epoch,
            route_epoch: r_snap.route_epoch,
            lightbox_instance_id: 10,
            action_id: 1,
        };

        // 写锁刚切换核心登录 Cookie（甚至尚未触发异步 UI 刷新通知），三锁联合必须立刻拦截
        store.replace_all(vec![auth_cookie("session_b")]);
        assert_eq!(
            try_claim_lightbox_commit(&store, &fence, &gate, &expected),
            ClaimOutcome::Rejected
        );
        assert_eq!(
            gate.snapshot().state,
            LightboxGateState::Rejected {
                instance_id: 10,
                action_id: 1
            }
        );
    }

    #[test]
    fn stale_action_a_leaves_pending_b_intact_and_cannot_double_claim() {
        let store = SharedCookieStore::new();
        store.replace_all(vec![auth_cookie("session_a")]);
        let fence = MediaRouteFence::new("https://linux.do", 1);
        let gate = LightboxCommitGate::default();

        let core_v = store.core_auth_version();
        let r_snap = fence.snapshot();

        register_pending_action(&gate, 20, 1);
        let expected_a = ExpectedLightboxCommit {
            core_auth_version: core_v,
            origin: r_snap.origin.clone(),
            session_epoch: r_snap.session_epoch,
            route_epoch: r_snap.route_epoch,
            lightbox_instance_id: 20,
            action_id: 1,
        };

        // 同实例切图/启动新动作 B（未递增 route_epoch，仅切换 Pending(20, 2)）
        cancel_active_action(&gate);
        register_pending_action(&gate, 20, 2);
        let expected_b = ExpectedLightboxCommit {
            core_auth_version: core_v,
            origin: r_snap.origin,
            session_epoch: r_snap.session_epoch,
            route_epoch: r_snap.route_epoch,
            lightbox_instance_id: 20,
            action_id: 2,
        };

        // 滞留门外的旧动作 A 返回 StaleNotOwner，且严格未改动门内 cancelled=false / Pending(20, 2)
        assert_eq!(
            try_claim_lightbox_commit(&store, &fence, &gate, &expected_a),
            ClaimOutcome::StaleNotOwner
        );
        assert!(!gate.snapshot().cancelled);
        assert_eq!(
            gate.snapshot().state,
            LightboxGateState::Pending {
                instance_id: 20,
                action_id: 2
            }
        );

        // 新动作 B 随后仍合法领取成功
        assert_eq!(
            try_claim_lightbox_commit(&store, &fence, &gate, &expected_b),
            ClaimOutcome::Granted
        );
        assert_eq!(
            gate.snapshot().state,
            LightboxGateState::CommittedBeforeCancel {
                instance_id: 20,
                action_id: 2
            }
        );

        // 已 CommittedBeforeCancel 不可重复领取
        assert_eq!(
            try_claim_lightbox_commit(&store, &fence, &gate, &expected_b),
            ClaimOutcome::StaleNotOwner
        );
    }

    #[test]
    fn route_advance_cancels_active_pending_commit() {
        let store = SharedCookieStore::new();
        let fence = MediaRouteFence::new("https://linux.do", 1);
        let gate = LightboxCommitGate::default();
        let core_v = store.core_auth_version();
        let r_snap = fence.snapshot();

        register_pending_action(&gate, 30, 5);
        let expected = ExpectedLightboxCommit {
            core_auth_version: core_v,
            origin: r_snap.origin,
            session_epoch: r_snap.session_epoch,
            route_epoch: r_snap.route_epoch,
            lightbox_instance_id: 30,
            action_id: 5,
        };

        advance_route_and_cancel_lightbox(&fence, &gate, Some("https://idcflare.com".into()), Some(2));
        assert_eq!(
            try_claim_lightbox_commit(&store, &fence, &gate, &expected),
            ClaimOutcome::Rejected
        );
    }

    #[test]
    fn media_entry_context_alignment_gates_rotation_copy_and_save_commits() {
        let store = SharedCookieStore::new();
        let fence = MediaRouteFence::new("https://linux.do", 1);
        let gate = LightboxCommitGate::default();
        let core_v = store.core_auth_version();
        let r_snap = fence.snapshot();

        let matched_ctx = MediaEntryContext {
            url: "https://linux.do/uploads/1.png".into(),
            target_url: "https://linux.do/uploads/1.png".into(),
            used_cdn: false,
            is_public_anonymous: false,
            route_snapshot: MediaRouteSnapshot {
                base_url: "https://linux.do".into(),
                cdn_url: None,
                s3_cdn_url: None,
                s3_base_url: None,
                route_epoch: r_snap.route_epoch,
            },
            session_epoch: r_snap.session_epoch,
            scope: RateLimitScope::Main,
        };
        let drifted_ctx = MediaEntryContext {
            session_epoch: r_snap.session_epoch + 1,
            ..matched_ctx.clone()
        };
        assert!(ExpectedLightboxCommit::from_entry_context(core_v, &r_snap, &drifted_ctx, 50, 1).is_none());

        register_pending_action(&gate, 50, 1);
        let rot_expected =
            ExpectedLightboxCommit::from_entry_context(core_v, &r_snap, &matched_ctx, 50, 1)
                .unwrap();
        assert!(rot_expected.matches_entry_context(&matched_ctx));
        assert_eq!(
            try_claim_lightbox_commit(&store, &fence, &gate, &rot_expected),
            ClaimOutcome::Granted
        );

        // 旋转提交后，同一灯箱随后执行保存，若切站则拦截保存提交
        register_pending_action(&gate, 50, 2);
        let save_expected =
            ExpectedLightboxCommit::from_entry_context(core_v, &r_snap, &matched_ctx, 50, 2)
                .unwrap();
        advance_route_and_cancel_lightbox(
            &fence,
            &gate,
            Some("https://idcflare.com".into()),
            Some(2),
        );
        assert_eq!(
            try_claim_lightbox_commit(&store, &fence, &gate, &save_expected),
            ClaimOutcome::Rejected
        );
    }
}
