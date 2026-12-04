//! 生态服务纯内存权威状态机、三阶段提交预留、`NeedsReconcile` 与 `watch` 同步门。

use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::Duration,
};

use anyhow::{Result, anyhow};
use linuxdo_auth_webview::{
    EcoWebviewGate, SessionAuthorityHandle, SessionAuthoritySnapshot, SlotValidityFn,
};
use linuxdo_core::{
    credentials::{
        ECO_COOKIES_SECRET_KEY, EcoCasCommitOutcome, EcoCasMutation, EcoDiskState,
        EcoSlotExpectation, EcoSlotStatus, PersistedEcoService, PersistedSession, RawSecretEntry,
        SecretBackend, StoredCookie, cas_commit_eco_slot_with_backend, eco_slot_key_for_cookie,
        inspect_eco_slot_with_backend,
    },
    site::ForumSite,
    storage_lease::sha256_hex,
};
use linuxdo_discourse::{ReadOnlyCookieStore, empty_readonly_cookie_store};
use tokio::sync::watch;

/// 主站当前会话权威上下文快照。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct MainSessionContext {
    pub active_site: ForumSite,
    pub site_switch_gen: u64,
    pub active_uid: Option<u64>,
    pub session_epoch: u64,
}

impl MainSessionContext {
    pub fn initial(active_site: ForumSite) -> Self {
        Self {
            active_site,
            site_switch_gen: 0,
            active_uid: None,
            session_epoch: 1,
        }
    }
}

/// 进程内生态槽位权威镜像状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum EcoAuthoritySlotStatus {
    Uninitialized,
    Missing,
    Active,
    Revoked,
    Corrupt,
}

/// 通过 `watch` 向并发等待者广播的在途写盘完成状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CommitCompletionState {
    InFlight,
    Done,
    FailedUnwritten,
    NeedsReconcile,
}

/// 单个写盘预留生命周期所处阶段。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CommitPhase {
    Preparing,
    CommittingDurable,
    Published,
}

/// 常规只读生态业务请求在入口领取的一次性不可重用调度令牌。
#[derive(Debug, Clone)]
pub(crate) struct EcoDispatchToken {
    pub service: PersistedEcoService,
    pub slot_instance_id: String,
    pub revision: u64,
    #[cfg_attr(not(test), allow(dead_code))]
    pub profile_epoch: u64,
    pub owner_uid: u64,
    pub revoke_or_reset_epoch: u64,
    pub live_snapshot: Arc<ReadOnlyCookieStore>,
}

/// 后台请求在执行任何持久写/撤销/活仓更改前核验双维度全权的完整上下文令牌。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct EcoRequestAuthorityToken {
    pub expected_site: ForumSite,
    pub expected_site_switch_gen: u64,
    pub expected_uid: u64,
    pub expected_session_epoch: u64,
    pub service: PersistedEcoService,
    pub expected_req_gen: u64,
    pub expected_slot_instance_id: String,
    pub expected_revision: u64,
    pub expected_revoke_epoch: u64,
    pub loading_token: u64,
}

/// UI 最终消费点核验请求归属权所需的主线程捕获上下文。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct EcoRequestOwnership {
    pub expected_site: ForumSite,
    pub expected_site_switch_gen: u64,
    pub expected_uid: Option<u64>,
    pub expected_session_epoch: u64,
    pub service: PersistedEcoService,
    pub expected_req_gen: u64,
    pub loading_token: u64,
}

/// UI 最终发布联合守卫判定输出。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum UiPublishVerdict {
    /// 会话归属最新请求且生态槽仍活跃同代：允许清理 loading 并更新资料/历史 UI。
    Publish { clear_loading: bool },
    /// 请求拥有当前最新批次但槽已在中途撤销/阻塞：仅允许清理 loading，绝不展示旧数据。
    ClearLoadingOnly,
    /// 请求已过期失权：静默丢弃，绝不清除新请求的 loading 或修改任何 UI 状态。
    DropStale,
}

/// `watch` 等待在途提交的收敛输出。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WatchWaitOutcome {
    Terminal(CommitCompletionState),
    ChannelClosedUnknown,
    TimedOut,
}

/// 在途写盘等待句柄（锁外持有，严禁在持任何锁期间 await）。
#[derive(Debug, Clone)]
pub(crate) struct PendingCommitWaiter {
    pub done_rx: watch::Receiver<CommitCompletionState>,
}

/// 从 `EcoAuthorityHub` 只读导出的单槽位镜像视图（无 `Arc<Mutex<_>>` 引用）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct EcoSlotSnapshot {
    pub status: EcoAuthoritySlotStatus,
    pub slot_instance_id: Option<String>,
    pub revision: u64,
    pub profile_epoch: u64,
    pub owner_uid: Option<u64>,
    pub revoke_or_reset_epoch: u64,
    pub latest_req_gen: u64,
    pub active_loading_token: Option<u64>,
    pub needs_reconcile: bool,
    pub durable_overwrite_paused: bool,
    pub reconcile_epoch: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum EcoDispatchDenyReason {
    Retired,
    NeedsReconcile,
    SiteUnsupported,
    NotLoggedIn,
    NotActive(EcoAuthoritySlotStatus),
    OwnerMismatch,
}

struct PendingCommitEntry {
    commit_id: u64,
    done_rx: watch::Receiver<CommitCompletionState>,
}

struct EcoSlotAuthorityState {
    status: EcoAuthoritySlotStatus,
    slot_instance_id: Option<String>,
    revision: u64,
    profile_epoch: u64,
    owner_uid: Option<u64>,
    revoke_or_reset_epoch: u64,
    latest_req_gen: u64,
    active_loading_token: Option<u64>,
    needs_reconcile: bool,
    durable_overwrite_paused: bool,
    reconcile_epoch: u64,
    live_snapshot: Arc<ReadOnlyCookieStore>,
    pending_commit: Option<PendingCommitEntry>,
}

impl EcoSlotAuthorityState {
    fn new(empty_store: &Arc<ReadOnlyCookieStore>) -> Self {
        Self {
            status: EcoAuthoritySlotStatus::Uninitialized,
            slot_instance_id: None,
            revision: 0,
            profile_epoch: 1,
            owner_uid: None,
            revoke_or_reset_epoch: 0,
            latest_req_gen: 1,
            active_loading_token: None,
            needs_reconcile: false,
            durable_overwrite_paused: false,
            reconcile_epoch: 0,
            live_snapshot: Arc::clone(empty_store),
            pending_commit: None,
        }
    }

    fn to_snapshot(&self) -> EcoSlotSnapshot {
        EcoSlotSnapshot {
            status: self.status,
            slot_instance_id: self.slot_instance_id.clone(),
            revision: self.revision,
            profile_epoch: self.profile_epoch,
            owner_uid: self.owner_uid,
            revoke_or_reset_epoch: self.revoke_or_reset_epoch,
            latest_req_gen: self.latest_req_gen,
            active_loading_token: self.active_loading_token,
            needs_reconcile: self.needs_reconcile,
            durable_overwrite_paused: self.durable_overwrite_paused,
            reconcile_epoch: self.reconcile_epoch,
        }
    }
}

struct EcoAuthorityInner {
    retired: bool,
    session: MainSessionContext,
    session_authority: SessionAuthorityHandle,
    next_seq: u64,
    empty_store: Arc<ReadOnlyCookieStore>,
    slots: HashMap<PersistedEcoService, EcoSlotAuthorityState>,
}

impl EcoAuthorityInner {
    fn slot_mut(&mut self, service: PersistedEcoService) -> &mut EcoSlotAuthorityState {
        let empty_store = &self.empty_store;
        self.slots
            .entry(service)
            .or_insert_with(|| EcoSlotAuthorityState::new(empty_store))
    }

    fn slot(&self, service: PersistedEcoService) -> Option<&EcoSlotAuthorityState> {
        self.slots.get(&service)
    }

    fn sync_session_authority_handle(&self) {
        self.session_authority.update(SessionAuthoritySnapshot {
            active_site: self.session.active_site,
            site_switch_gen: self.session.site_switch_gen,
            session_epoch: self.session.session_epoch,
            active_uid: self.session.active_uid,
            retired: self.retired,
        });
    }
}

/// 纯内存生态服务权威中枢：`inner` 始终是微秒级纯内存叶锁（锁内零磁盘/网络/UI 等待、零 `Arc` 析构）。
pub(crate) struct EcoAuthorityHub {
    inner: Arc<Mutex<EcoAuthorityInner>>,
    session_authority: SessionAuthorityHandle,
}

impl EcoAuthorityHub {
    pub fn new(initial_site: ForumSite) -> Arc<Self> {
        let empty_store = empty_readonly_cookie_store();
        let initial_ctx = MainSessionContext::initial(initial_site);
        let session_authority = SessionAuthorityHandle::new(SessionAuthoritySnapshot {
            active_site: initial_ctx.active_site,
            site_switch_gen: initial_ctx.site_switch_gen,
            session_epoch: initial_ctx.session_epoch,
            active_uid: initial_ctx.active_uid,
            retired: false,
        });
        let mut slots = HashMap::new();
        slots.insert(
            PersistedEcoService::Credit,
            EcoSlotAuthorityState::new(&empty_store),
        );
        slots.insert(
            PersistedEcoService::Cdk,
            EcoSlotAuthorityState::new(&empty_store),
        );

        Arc::new(Self {
            session_authority: session_authority.clone(),
            inner: Arc::new(Mutex::new(EcoAuthorityInner {
                retired: false,
                session: initial_ctx,
                session_authority,
                next_seq: 1,
                empty_store,
                slots,
            })),
        })
    }

    pub fn session_authority_handle(&self) -> SessionAuthorityHandle {
        self.session_authority.clone()
    }

    pub fn session_context(&self) -> MainSessionContext {
        let g = self.inner.lock().expect("eco authority lock poisoned");
        g.session
    }

    pub fn slot_snapshot(&self, service: PersistedEcoService) -> EcoSlotSnapshot {
        let g = self.inner.lock().expect("eco authority lock poisoned");
        g.slot(service)
            .map(EcoSlotAuthorityState::to_snapshot)
            .unwrap_or_else(|| EcoSlotAuthorityState::new(&g.empty_store).to_snapshot())
    }

    #[cfg(test)]
    pub fn is_durable_overwrite_paused(&self, service: PersistedEcoService) -> bool {
        let g = self.inner.lock().expect("eco authority lock poisoned");
        g.slot(service).is_some_and(|s| s.durable_overwrite_paused)
    }

    /// 判断指定持久生态槽位是否已明确处于与 `uid` 匹配的 `Active` 状态。
    #[cfg(test)]
    pub fn has_active_slot_for_uid(&self, service: PersistedEcoService, uid: u64) -> bool {
        let g = self.inner.lock().expect("eco authority lock poisoned");
        if g.retired
            || !g.session.active_site.supports_ld_ecosystem()
            || g.session.active_uid != Some(uid)
        {
            return false;
        }
        g.slot(service).is_some_and(|slot| {
            !slot.needs_reconcile
                && !slot.durable_overwrite_paused
                && slot.status == EcoAuthoritySlotStatus::Active
                && slot.owner_uid == Some(uid)
        })
    }

    /// 判断当前是否可安全发起静默/自动生态探测或刷新（未对齐时允许一次对齐建槽，`Missing`/`Revoked`/`Corrupt` 或 I/O 暂停则拒绝盲请求）。
    pub fn may_auto_query_for_uid(&self, service: PersistedEcoService, uid: u64) -> bool {
        let g = self.inner.lock().expect("eco authority lock poisoned");
        if g.retired
            || !g.session.active_site.supports_ld_ecosystem()
            || g.session.active_uid != Some(uid)
        {
            return false;
        }
        match g.slot(service) {
            None => true,
            Some(slot) => {
                !slot.needs_reconcile
                    && !slot.durable_overwrite_paused
                    && (slot.status == EcoAuthoritySlotStatus::Uninitialized
                        || (slot.status == EcoAuthoritySlotStatus::Active
                            && slot.owner_uid == Some(uid)))
            }
        }
    }

    /// 主站真实会话变更（切站、切号、登出或同 UID 重新登录）时调用：
    /// 推进全局 `session_epoch`、推进全服务 `latest_req_gen`、换回预制空仓并收集全部在途提交 waiter 供锁外等待。
    pub fn on_main_session_changed(
        &self,
        site: ForumSite,
        site_switch_gen: u64,
        new_uid: Option<u64>,
    ) -> (MainSessionContext, Vec<PendingCommitWaiter>) {
        let mut dropped_arcs = Vec::new();
        let (ctx, waiters) = {
            let mut g = self.inner.lock().expect("eco authority lock poisoned");
            if !g.retired {
                g.session.active_site = site;
                g.session.site_switch_gen = site_switch_gen;
                g.session.active_uid = new_uid;
                g.session.session_epoch = g.session.session_epoch.wrapping_add(1).max(1);
                g.sync_session_authority_handle();
            }
            let empty_clone = Arc::clone(&g.empty_store);
            let mut waiters = Vec::new();
            for slot in g.slots.values_mut() {
                slot.latest_req_gen = slot.latest_req_gen.wrapping_add(1).max(1);
                slot.active_loading_token = None;
                slot.status = EcoAuthoritySlotStatus::Uninitialized;
                slot.owner_uid = None;
                slot.durable_overwrite_paused = false;
                let old_arc = std::mem::replace(&mut slot.live_snapshot, Arc::clone(&empty_clone));
                dropped_arcs.push(old_arc);
                if let Some(pending) = slot.pending_commit.as_ref() {
                    waiters.push(PendingCommitWaiter {
                        done_rx: pending.done_rx.clone(),
                    });
                }
            }
            (g.session, waiters)
        };
        drop(dropped_arcs);
        (ctx, waiters)
    }

    /// 发起单服务业务请求/强刷（同批 CDK `join!` 仅调用一次共用 `cdk_gen`）：
    /// 严格仅递增目标服务的 `latest_req_gen`，绝不递增全局 `session_epoch`。
    pub fn begin_service_request(
        &self,
        service: PersistedEcoService,
    ) -> (u64, u64, MainSessionContext) {
        let mut g = self.inner.lock().expect("eco authority lock poisoned");
        g.next_seq = g.next_seq.wrapping_add(1).max(1);
        let loading_token = g.next_seq;
        let session = g.session;
        let slot = g.slot_mut(service);
        slot.latest_req_gen = slot.latest_req_gen.wrapping_add(1).max(1);
        slot.active_loading_token = Some(loading_token);
        (slot.latest_req_gen, loading_token, session)
    }

    /// 仅尝试领取当前活跃槽位的一次性调度令牌（零阻塞、仅克隆只读 `Arc`）。
    pub fn try_issue_dispatch_token(
        &self,
        service: PersistedEcoService,
    ) -> std::result::Result<EcoDispatchToken, EcoDispatchDenyReason> {
        let g = self.inner.lock().expect("eco authority lock poisoned");
        if g.retired {
            return Err(EcoDispatchDenyReason::Retired);
        }
        if !g.session.active_site.supports_ld_ecosystem() {
            return Err(EcoDispatchDenyReason::SiteUnsupported);
        }
        let Some(uid) = g.session.active_uid else {
            return Err(EcoDispatchDenyReason::NotLoggedIn);
        };
        let Some(slot) = g.slot(service) else {
            return Err(EcoDispatchDenyReason::NotActive(
                EcoAuthoritySlotStatus::Uninitialized,
            ));
        };
        if slot.needs_reconcile || slot.durable_overwrite_paused {
            return Err(EcoDispatchDenyReason::NeedsReconcile);
        }
        if slot.status != EcoAuthoritySlotStatus::Active {
            return Err(EcoDispatchDenyReason::NotActive(slot.status));
        }
        if slot.owner_uid != Some(uid) {
            return Err(EcoDispatchDenyReason::OwnerMismatch);
        }
        let Some(slot_id) = slot.slot_instance_id.as_ref() else {
            return Err(EcoDispatchDenyReason::NotActive(slot.status));
        };
        Ok(EcoDispatchToken {
            service,
            slot_instance_id: slot_id.clone(),
            revision: slot.revision,
            profile_epoch: slot.profile_epoch,
            owner_uid: uid,
            revoke_or_reset_epoch: slot.revoke_or_reset_epoch,
            live_snapshot: Arc::clone(&slot.live_snapshot),
        })
    }

    /// 在准备执行写盘或盘对齐事务前预约唯一 `pending_commit` 槽位。
    pub fn try_reserve_commit(
        &self,
        service: PersistedEcoService,
    ) -> std::result::Result<EcoCommitReservationGuard, PendingCommitWaiter> {
        let mut g = self.inner.lock().expect("eco authority lock poisoned");
        if let Some(existing) = g.slot(service).and_then(|s| s.pending_commit.as_ref()) {
            return Err(PendingCommitWaiter {
                done_rx: existing.done_rx.clone(),
            });
        }
        g.next_seq = g.next_seq.wrapping_add(1).max(1);
        let commit_id = g.next_seq;
        let (done_tx, done_rx) = watch::channel(CommitCompletionState::InFlight);
        let slot = g.slot_mut(service);
        slot.pending_commit = Some(PendingCommitEntry { commit_id, done_rx });
        Ok(EcoCommitReservationGuard {
            inner: Arc::clone(&self.inner),
            service,
            commit_id,
            phase: CommitPhase::Preparing,
            done_tx: Some(done_tx),
        })
    }

    /// 构造供 `EcoWebviewGate` 使用的纯内存只读校验闭包（锁内仅读数值比较，无分配）。
    pub fn make_slot_validity_checker(&self, service: PersistedEcoService) -> SlotValidityFn {
        let inner = Arc::clone(&self.inner);
        Arc::new(move |slot_id, profile_epoch, owner_uid, revoke_epoch| {
            let Ok(g) = inner.lock() else {
                return false;
            };
            if g.retired {
                return false;
            }
            let Some(slot) = g.slot(service) else {
                return false;
            };
            !slot.needs_reconcile
                && !slot.durable_overwrite_paused
                && slot.status == EcoAuthoritySlotStatus::Active
                && slot.slot_instance_id.as_deref() == Some(slot_id)
                && slot.profile_epoch == profile_epoch
                && slot.owner_uid == Some(owner_uid)
                && slot.revoke_or_reset_epoch == revoke_epoch
        })
    }

    /// 后台响应执行任何持久写盘 / 401 撤销 / 改活仓 / 关 STA 前的同步联合全权校验。
    pub fn is_backend_side_effect_authorized(&self, tok: &EcoRequestAuthorityToken) -> bool {
        let g = self.inner.lock().expect("eco authority lock poisoned");
        if g.retired {
            return false;
        }
        if g.session.active_site != tok.expected_site
            || g.session.site_switch_gen != tok.expected_site_switch_gen
            || g.session.active_uid != Some(tok.expected_uid)
            || g.session.session_epoch != tok.expected_session_epoch
        {
            return false;
        }
        let Some(slot) = g.slot(tok.service) else {
            return false;
        };
        !slot.needs_reconcile
            && !slot.durable_overwrite_paused
            && slot.status == EcoAuthoritySlotStatus::Active
            && slot.latest_req_gen == tok.expected_req_gen
            && slot.revoke_or_reset_epoch == tok.expected_revoke_epoch
            && slot.owner_uid == Some(tok.expected_uid)
            && slot.slot_instance_id.as_deref() == Some(tok.expected_slot_instance_id.as_str())
    }

    /// UI `this.update` 最终消费点联合核验：请求所有权与槽位权威必须同时成立才可展示。
    pub fn verify_ui_publish(
        &self,
        own: &EcoRequestOwnership,
        dispatch: Option<&EcoDispatchToken>,
        clear_loading_on_match: bool,
    ) -> UiPublishVerdict {
        let mut g = self.inner.lock().expect("eco authority lock poisoned");
        let base_owner_valid = !g.retired
            && g.session.active_site.supports_ld_ecosystem()
            && g.session.active_site == own.expected_site
            && g.session.site_switch_gen == own.expected_site_switch_gen
            && g.session.active_uid == own.expected_uid
            && g.session.session_epoch == own.expected_session_epoch;
        if !base_owner_valid {
            return UiPublishVerdict::DropStale;
        }
        let Some(slot) = g.slots.get_mut(&own.service) else {
            return UiPublishVerdict::DropStale;
        };
        if slot.latest_req_gen != own.expected_req_gen {
            return UiPublishVerdict::DropStale;
        }
        let matched_loading = slot.active_loading_token == Some(own.loading_token);
        if clear_loading_on_match && matched_loading {
            slot.active_loading_token = None;
        }

        let slot_valid = match dispatch {
            Some(tok) => {
                tok.service == own.service
                    && !slot.needs_reconcile
                    && slot.status == EcoAuthoritySlotStatus::Active
                    && slot.slot_instance_id.as_deref() == Some(tok.slot_instance_id.as_str())
                    && slot.owner_uid == Some(tok.owner_uid)
                    && slot.revoke_or_reset_epoch == tok.revoke_or_reset_epoch
                    && g.session.active_uid == Some(tok.owner_uid)
            }
            None => !slot.needs_reconcile,
        };
        if slot_valid {
            UiPublishVerdict::Publish {
                clear_loading: matched_loading,
            }
        } else {
            UiPublishVerdict::ClearLoadingOnly
        }
    }

    /// V13 全程外层串行边界 `NeedsReconcile` 只读磁盘复核：
    /// 调用方负责在 `run_under_outer_locks` 内持续持有外层 `WritePermit -> with_user_storage_lock -> io_mutex`
    /// 直至内部叶锁发布完成，期间绝不释放外层锁、绝不等待 `watch` 或 UI。
    pub fn reconcile_eco_slot_from_disk<F>(
        &self,
        service: PersistedEcoService,
        run_under_outer_locks: F,
    ) -> Result<EcoAuthoritySlotStatus>
    where
        F: FnOnce(
            &dyn Fn(Result<EcoDiskState>) -> Result<EcoAuthoritySlotStatus>,
        ) -> Result<EcoAuthoritySlotStatus>,
    {
        let (expected_session, captured_reconcile_epoch, empty_store) = {
            let g = self.inner.lock().expect("eco authority lock poisoned");
            let re = g.slot(service).map(|s| s.reconcile_epoch).unwrap_or(0);
            (g.session, re, Arc::clone(&g.empty_store))
        };

        let callback = |disk_res: Result<EcoDiskState>| -> Result<EcoAuthoritySlotStatus> {
            // 读盘报错：fail-closed，强制置 needs_reconcile = true 与 durable_overwrite_paused = true 并退回空仓，
            // 保持 reconcile_epoch 不变以便第 2 笔恢复检查成功后解除暂停并放行签发。
            let disk_state = match disk_res {
                Ok(state) => state,
                Err(err) => {
                    let mut dropped_on_err = None;
                    {
                        let mut g = self.inner.lock().expect("eco authority lock poisoned");
                        let empty_clone = Arc::clone(&g.empty_store);
                        let should_pause = !g.retired
                            && g.session == expected_session
                            && g.slot(service)
                                .is_none_or(|s| s.reconcile_epoch == captured_reconcile_epoch);
                        if should_pause {
                            let slot = g.slot_mut(service);
                            slot.needs_reconcile = true;
                            slot.durable_overwrite_paused = true;
                            dropped_on_err =
                                Some(std::mem::replace(&mut slot.live_snapshot, empty_clone));
                        }
                    }
                    drop(dropped_on_err);
                    return Err(err);
                }
            };
            let active_uid = expected_session.active_uid;
            let site_ok = expected_session.active_site.supports_ld_ecosystem();

            let (next_status, next_slot_id, next_rev, next_pe, next_owner, new_live) =
                match &disk_state {
                    EcoDiskState::MissingEmpty => (
                        EcoAuthoritySlotStatus::Missing,
                        None,
                        0,
                        1,
                        None,
                        Arc::clone(&empty_store),
                    ),
                    EcoDiskState::LegacySplit { .. }
                    | EcoDiskState::LegacyMergedForService { .. } => (
                        EcoAuthoritySlotStatus::Uninitialized,
                        None,
                        0,
                        1,
                        None,
                        Arc::clone(&empty_store),
                    ),
                    EcoDiskState::CorruptReset { .. }
                    | EcoDiskState::CorruptMergedFallback { .. } => (
                        EcoAuthoritySlotStatus::Corrupt,
                        None,
                        0,
                        1,
                        None,
                        Arc::clone(&empty_store),
                    ),
                    EcoDiskState::Envelope(env) => match env.status {
                        EcoSlotStatus::Active => {
                            let store = if site_ok && Some(env.owner_uid) == active_uid {
                                linuxdo_discourse::ReadOnlyCookieStore::from_cookies(
                                    env.cookies.clone(),
                                )
                            } else {
                                Arc::clone(&empty_store)
                            };
                            (
                                EcoAuthoritySlotStatus::Active,
                                Some(env.slot_instance_id.clone()),
                                env.revision,
                                env.profile_epoch,
                                Some(env.owner_uid),
                                store,
                            )
                        }
                        EcoSlotStatus::Revoked => (
                            EcoAuthoritySlotStatus::Revoked,
                            Some(env.slot_instance_id.clone()),
                            env.revision,
                            env.profile_epoch,
                            Some(env.owner_uid),
                            Arc::clone(&empty_store),
                        ),
                    },
                };

            let mut old_arc_to_drop: Option<Arc<ReadOnlyCookieStore>> = None;
            let mut unused_new_live: Option<Arc<ReadOnlyCookieStore>> = None;
            let result_status = {
                let mut g = self.inner.lock().expect("eco authority lock poisoned");
                let can_publish = !g.retired
                    && g.session == expected_session
                    && g.slot(service).is_some_and(|s| {
                        s.reconcile_epoch == captured_reconcile_epoch
                            && (s.needs_reconcile
                                || s.status == EcoAuthoritySlotStatus::Uninitialized)
                    });
                if can_publish {
                    let slot = g.slot_mut(service);
                    let instance_changed = slot.slot_instance_id != next_slot_id
                        || slot.status != next_status
                        || slot.owner_uid != next_owner;
                    if instance_changed && next_status != EcoAuthoritySlotStatus::Active {
                        slot.revoke_or_reset_epoch =
                            slot.revoke_or_reset_epoch.wrapping_add(1).max(1);
                    }
                    slot.status = next_status;
                    slot.slot_instance_id = next_slot_id;
                    slot.revision = next_rev;
                    slot.profile_epoch = next_pe;
                    slot.owner_uid = next_owner;
                    slot.needs_reconcile = false;
                    slot.durable_overwrite_paused = false;
                    old_arc_to_drop = Some(std::mem::replace(&mut slot.live_snapshot, new_live));
                    next_status
                } else {
                    unused_new_live = Some(new_live);
                    g.slot(service)
                        .map(|s| s.status)
                        .unwrap_or(EcoAuthoritySlotStatus::Uninitialized)
                }
            };
            drop(old_arc_to_drop);
            drop(unused_new_live);
            Ok(result_status)
        };

        run_under_outer_locks(&callback)
    }

    /// 停机物理退役全进程生态权威：标记 `retired = true` 并清空全部活仓至预制空仓。
    pub fn retire_all(&self) {
        let mut old_arcs = Vec::new();
        {
            let mut g = self.inner.lock().expect("eco authority lock poisoned");
            g.retired = true;
            g.sync_session_authority_handle();
            let empty_clone = Arc::clone(&g.empty_store);
            for slot in g.slots.values_mut() {
                slot.active_loading_token = None;
                slot.latest_req_gen = slot.latest_req_gen.wrapping_add(1).max(1);
                slot.revoke_or_reset_epoch = slot.revoke_or_reset_epoch.wrapping_add(1).max(1);
                let old = std::mem::replace(&mut slot.live_snapshot, Arc::clone(&empty_clone));
                old_arcs.push(old);
            }
        }
        drop(old_arcs);
    }

    /// 构建绑定主站会话与持久生态槽的双维度 WebView2 导航/结果门禁。
    pub fn build_persistent_webview_gate(
        &self,
        service: PersistedEcoService,
        dispatch: &EcoDispatchToken,
        session_ctx: MainSessionContext,
        allowed_hosts: Vec<String>,
    ) -> EcoWebviewGate {
        EcoWebviewGate {
            session_authority: self.session_authority_handle(),
            expected_site: session_ctx.active_site,
            expected_site_switch_gen: session_ctx.site_switch_gen,
            expected_session_epoch: session_ctx.session_epoch,
            expected_uid: dispatch.owner_uid,
            slot_scope: linuxdo_auth_webview::EcoGateSlotScope::PersistentSlot {
                expected_slot_instance_id: dispatch.slot_instance_id.clone(),
                expected_profile_epoch: dispatch.profile_epoch,
                expected_owner_uid: dispatch.owner_uid,
                expected_revoke_or_reset_epoch: dispatch.revoke_or_reset_epoch,
                check_slot_valid: self.make_slot_validity_checker(service),
            },
            allowed_hosts,
        }
    }

    /// 构建绑定主站当前会话的 Connect 进程内临时槽 WebView2 门禁（绝不关联磁盘持久槽）。
    pub fn build_connect_temp_webview_gate(
        &self,
        session_ctx: MainSessionContext,
        owner_uid: u64,
        allowed_hosts: Vec<String>,
    ) -> (u64, EcoWebviewGate) {
        let mut g = self.inner.lock().expect("eco authority lock poisoned");
        g.next_seq = g.next_seq.wrapping_add(1).max(1);
        let token = g.next_seq;
        drop(g);
        let inner = Arc::clone(&self.inner);
        let expected_site = session_ctx.active_site;
        let expected_switch_gen = session_ctx.site_switch_gen;
        let expected_session_epoch = session_ctx.session_epoch;
        let check_token_valid: linuxdo_auth_webview::TokenValidityFn = Arc::new(move |_| {
            let Ok(guard) = inner.lock() else {
                return false;
            };
            !guard.retired
                && guard.session.active_site == expected_site
                && guard.session.site_switch_gen == expected_switch_gen
                && guard.session.session_epoch == expected_session_epoch
                && guard.session.active_uid == Some(owner_uid)
        });
        (
            token,
            EcoWebviewGate {
                session_authority: self.session_authority_handle(),
                expected_site,
                expected_site_switch_gen: expected_switch_gen,
                expected_session_epoch,
                expected_uid: owner_uid,
                slot_scope: linuxdo_auth_webview::EcoGateSlotScope::ConnectTemp {
                    connect_op_token: token,
                    check_token_valid,
                },
                allowed_hosts,
            },
        )
    }

    /// 构建绑定主站当前会话的显式生态重连授权 WebView2 门禁。
    pub fn build_explicit_reconnect_webview_gate(
        &self,
        session_ctx: MainSessionContext,
        owner_uid: u64,
        allowed_hosts: Vec<String>,
    ) -> (u64, EcoWebviewGate) {
        let mut g = self.inner.lock().expect("eco authority lock poisoned");
        g.next_seq = g.next_seq.wrapping_add(1).max(1);
        let token = g.next_seq;
        drop(g);
        let inner = Arc::clone(&self.inner);
        let expected_site = session_ctx.active_site;
        let expected_switch_gen = session_ctx.site_switch_gen;
        let expected_session_epoch = session_ctx.session_epoch;
        let check_token_valid: linuxdo_auth_webview::TokenValidityFn = Arc::new(move |_| {
            let Ok(guard) = inner.lock() else {
                return false;
            };
            !guard.retired
                && guard.session.active_site == expected_site
                && guard.session.site_switch_gen == expected_switch_gen
                && guard.session.session_epoch == expected_session_epoch
                && guard.session.active_uid == Some(owner_uid)
        });
        (
            token,
            EcoWebviewGate {
                session_authority: self.session_authority_handle(),
                expected_site,
                expected_site_switch_gen: expected_switch_gen,
                expected_session_epoch,
                expected_uid: owner_uid,
                slot_scope: linuxdo_auth_webview::EcoGateSlotScope::ExplicitReconnect {
                    reconnect_op_token: token,
                    check_token_valid,
                },
                allowed_hosts,
            },
        )
    }
}

/// 三阶段写盘/对齐事务预留守卫。
///
/// - 在 `Preparing` 阶段失败/早退/panic：证明磁盘未被修改，仅移除 `pending_commit` 并广播 `FailedUnwritten`；
/// - 在 `CommittingDurable` 阶段若未调用 `publish_slot_state` 即发生 panic/异常退出：强制置 `needs_reconcile = true`、
///   将活仓切换回预制空仓并广播 `NeedsReconcile`，确保绝不短暂恢复旧 `Active(r1)`。
pub(crate) struct EcoCommitReservationGuard {
    inner: Arc<Mutex<EcoAuthorityInner>>,
    service: PersistedEcoService,
    commit_id: u64,
    phase: CommitPhase,
    done_tx: Option<watch::Sender<CommitCompletionState>>,
}

impl EcoCommitReservationGuard {
    /// 即将调用 Keyring / 磁盘持久化修改前切换到不可断言未写盘的 `CommittingDurable` 阶段。
    pub fn mark_committing_durable(&mut self) {
        self.phase = CommitPhase::CommittingDurable;
    }

    /// 发布通过读盘/CAS 得到的权威状态（调用方需先在叶锁外构建 `new_live`），严禁回退 `latest_req_gen`/`session_epoch`。
    #[allow(clippy::too_many_arguments)]
    pub fn publish_slot_state(
        mut self,
        status: EcoAuthoritySlotStatus,
        slot_instance_id: Option<String>,
        revision: u64,
        profile_epoch: u64,
        owner_uid: Option<u64>,
        new_live: Option<Arc<ReadOnlyCookieStore>>,
        bump_revoke_or_reset_epoch: bool,
    ) {
        let old_arc = {
            let mut g = self.inner.lock().expect("eco authority lock poisoned");
            let empty_clone = Arc::clone(&g.empty_store);
            let slot = g.slot_mut(self.service);
            if bump_revoke_or_reset_epoch {
                slot.revoke_or_reset_epoch = slot.revoke_or_reset_epoch.wrapping_add(1).max(1);
            }
            slot.status = status;
            slot.slot_instance_id = slot_instance_id;
            slot.revision = revision;
            slot.profile_epoch = profile_epoch;
            slot.owner_uid = owner_uid;
            slot.needs_reconcile = false;
            slot.durable_overwrite_paused = false;
            if slot
                .pending_commit
                .as_ref()
                .is_some_and(|p| p.commit_id == self.commit_id)
            {
                slot.pending_commit = None;
            }
            let target_live = new_live.unwrap_or(empty_clone);
            std::mem::replace(&mut slot.live_snapshot, target_live)
        };
        drop(old_arc);
        self.phase = CommitPhase::Published;
        if let Some(tx) = self.done_tx.take() {
            tx.send_replace(CommitCompletionState::Done);
        }
    }

    /// 在 `Preparing` 阶段确认未执行任何磁盘变更时显式取消退出。
    pub fn finish_unwritten(mut self) {
        let mut g = self.inner.lock().expect("eco authority lock poisoned");
        if let Some(slot) = g.slots.get_mut(&self.service)
            && slot
                .pending_commit
                .as_ref()
                .is_some_and(|p| p.commit_id == self.commit_id)
        {
            slot.pending_commit = None;
        }
        drop(g);
        self.phase = CommitPhase::Published;
        if let Some(tx) = self.done_tx.take() {
            tx.send_replace(CommitCompletionState::FailedUnwritten);
        }
    }
}

impl Drop for EcoCommitReservationGuard {
    fn drop(&mut self) {
        if self.phase == CommitPhase::Published {
            return;
        }
        let mut old_arc: Option<Arc<ReadOnlyCookieStore>> = None;
        let final_state = match self.phase {
            CommitPhase::Preparing => {
                if let Ok(mut g) = self.inner.lock()
                    && let Some(slot) = g.slots.get_mut(&self.service)
                    && slot
                        .pending_commit
                        .as_ref()
                        .is_some_and(|p| p.commit_id == self.commit_id)
                {
                    slot.pending_commit = None;
                }
                CommitCompletionState::FailedUnwritten
            }
            CommitPhase::CommittingDurable => {
                if let Ok(mut g) = self.inner.lock() {
                    let empty_clone = Arc::clone(&g.empty_store);
                    let slot = g.slot_mut(self.service);
                    slot.needs_reconcile = true;
                    slot.durable_overwrite_paused = true;
                    slot.reconcile_epoch = slot.reconcile_epoch.wrapping_add(1).max(1);
                    if slot
                        .pending_commit
                        .as_ref()
                        .is_some_and(|p| p.commit_id == self.commit_id)
                    {
                        slot.pending_commit = None;
                    }
                    old_arc = Some(std::mem::replace(&mut slot.live_snapshot, empty_clone));
                }
                CommitCompletionState::NeedsReconcile
            }
            CommitPhase::Published => return,
        };
        drop(old_arc);
        if let Some(tx) = self.done_tx.take() {
            tx.send_replace(final_state);
        }
    }
}

/// 在完全释放所有锁后通过有记忆 `watch` 通道等待先序提交达到非 `InFlight` 终态：
/// 即拷贝即释 `watch::Ref`，写端未发终态关闭返 `ChannelClosedUnknown`，超时返 `TimedOut`。
pub(crate) async fn wait_for_commit_terminal(
    mut done_rx: watch::Receiver<CommitCompletionState>,
    timeout: Duration,
) -> WatchWaitOutcome {
    let wait_fut = async {
        match done_rx
            .wait_for(|state| !matches!(state, CommitCompletionState::InFlight))
            .await
        {
            Ok(state_ref) => {
                let copied = *state_ref;
                drop(state_ref);
                WatchWaitOutcome::Terminal(copied)
            }
            Err(_) => WatchWaitOutcome::ChannelClosedUnknown,
        }
    };
    match tokio::time::timeout(timeout, wait_fut).await {
        Ok(outcome) => outcome,
        Err(_) => WatchWaitOutcome::TimedOut,
    }
}

/// 磁盘/Keyring 观察到的 `eco_fence` 四态分类（严格区隔 `Active(id)`、`Cleared(fence_id)`、`Absent` 与 `IoError`）。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) enum EcoFenceDiskState {
    /// 磁盘当前正由活跃实例持有（主会话 `persisted_instance_id` 或生态槽 `slot_instance_id`）。
    Active(String),
    /// 磁盘已被显式清除或远端撤销，并绑定唯一清理栅栏 `fence_id`。
    Cleared(String),
    /// 磁盘物理条目不存在或尚未建栅栏（空前提）。
    #[default]
    Absent,
    /// 读盘 I/O 失败或反序列化损坏（绝不作 `Superseded`，且强制暂停耐久覆盖）。
    IoError(String),
}

impl EcoFenceDiskState {
    /// 从主站持久会话读取结果及可选 WAL 栅栏快照映射为四态观察结果（兼容旧盘 `None` 凭据）。
    pub(crate) fn from_persisted_session_result(
        session_res: Result<Option<&PersistedSession>>,
        wal_cleared_fence: Option<&str>,
    ) -> Self {
        match session_res {
            Err(err) => Self::IoError(err.to_string()),
            Ok(Some(sess)) => {
                if let Some(fence_id) = sess.cleared_fence_id.as_ref().filter(|s| !s.is_empty()) {
                    Self::Cleared(fence_id.clone())
                } else if let Some(inst_id) =
                    sess.persisted_instance_id.as_ref().filter(|s| !s.is_empty())
                {
                    Self::Active(inst_id.clone())
                } else if let Some(fence_id) = wal_cleared_fence.filter(|s| !s.is_empty()) {
                    Self::Cleared(fence_id.to_string())
                } else {
                    Self::Absent
                }
            }
            Ok(None) => match wal_cleared_fence.filter(|s| !s.is_empty()) {
                Some(fence_id) => Self::Cleared(fence_id.to_string()),
                None => Self::Absent,
            },
        }
    }

    /// 从生态槽读盘结果 `Result<EcoDiskState>` 映射为四态观察结果。
    pub(crate) fn from_eco_slot_result(disk_res: Result<&EcoDiskState>) -> Self {
        match disk_res {
            Err(err) => Self::IoError(err.to_string()),
            Ok(EcoDiskState::Envelope(env)) => match env.status {
                EcoSlotStatus::Active => Self::Active(env.slot_instance_id.clone()),
                EcoSlotStatus::Revoked => Self::Cleared(env.slot_instance_id.clone()),
            },
            Ok(EcoDiskState::MissingEmpty) => Self::Absent,
            Ok(EcoDiskState::LegacySplit { expected_sha256, .. }) => {
                Self::Active(format!("legacy_split:{expected_sha256}"))
            }
            Ok(EcoDiskState::LegacyMergedForService {
                expected_merged_sha256,
                ..
            }) => Self::Active(format!("legacy_merged:{expected_merged_sha256}")),
            Ok(EcoDiskState::CorruptReset { .. })
            | Ok(EcoDiskState::CorruptMergedFallback { .. }) => {
                Self::IoError("corrupt eco slot payload".to_string())
            }
        }
    }
}

/// `eco_fence` 5 行真值表判定结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum EcoFenceTruthVerdict {
    /// 行 1：`Active(id)` 且 `id == expected_id` —— 仍锚定在同一活跃实例。
    AllowMatchingActive { active_id: String },
    /// 行 2：`Active(new_id)` 且 `new_id != expected_id` —— 已被 `Present(new_id)` 替代（`Superseded`）。
    DenySupersededNewActive { new_active_id: String },
    /// 行 3：`Cleared(fence_id)` —— 已被显式栅栏清理作废（严区隔于 `Absent`）。
    DenyAlreadyCleared { fence_id: String },
    /// 行 4：`Absent` —— 磁盘无记录（安全空前提）。
    AbsentEmpty,
    /// 行 5：`IoError` —— 读错或损坏：暂停耐久覆盖，绝不作 `Superseded`，保留 WAL 重试。
    PauseOnIoError { reason: String },
}

impl EcoFenceTruthVerdict {
    #[cfg(test)]
    pub(crate) fn is_superseded(&self) -> bool {
        matches!(self, Self::DenySupersededNewActive { .. })
    }

    pub(crate) fn pauses_durable_overwrite(&self) -> bool {
        matches!(self, Self::PauseOnIoError { .. })
    }

    #[cfg(test)]
    pub(crate) fn allows_cleanup_of_expected_slot(&self) -> bool {
        matches!(self, Self::AllowMatchingActive { .. })
    }

    #[cfg(test)]
    pub(crate) fn allows_durable_overwrite_for_existing(&self) -> bool {
        matches!(self, Self::AllowMatchingActive { .. })
    }

    #[cfg(test)]
    pub(crate) fn allows_fresh_establish_or_reconnect(&self) -> bool {
        matches!(
            self,
            Self::AllowMatchingActive { .. }
                | Self::DenyAlreadyCleared { .. }
                | Self::AbsentEmpty
        )
    }

    #[cfg(test)]
    pub(crate) fn is_cleared_fenced(&self) -> bool {
        matches!(self, Self::DenyAlreadyCleared { .. })
    }

    #[cfg(test)]
    pub(crate) fn is_absent(&self) -> bool {
        matches!(self, Self::AbsentEmpty)
    }

    #[cfg(test)]
    pub(crate) fn can_retire_pending_clear_wal_without_slot_delete(&self) -> bool {
        matches!(
            self,
            Self::DenySupersededNewActive { .. }
                | Self::DenyAlreadyCleared { .. }
                | Self::AbsentEmpty
        )
    }
}

/// 严格按 5 行真值表判定 `expected_instance_id` 面对当前磁盘四态 `observed` 的准入与清理语义：
/// 1) `Active(id == expected)` -> `AllowMatchingActive`
/// 2) `Active(id != expected)` -> `DenySupersededNewActive`（保护 `Present(new_id)`）
/// 3) `Cleared(fence_id)` -> `DenyAlreadyCleared`
/// 4) `Absent` -> `AbsentEmpty`
/// 5) `IoError(reason)` -> `PauseOnIoError`（暂停耐久覆盖且绝不作 `Superseded`）
pub(crate) fn evaluate_eco_fence_truth_table(
    expected_instance_id: &str,
    observed: &EcoFenceDiskState,
) -> EcoFenceTruthVerdict {
    match observed {
        EcoFenceDiskState::Active(disk_id) if disk_id == expected_instance_id => {
            EcoFenceTruthVerdict::AllowMatchingActive {
                active_id: disk_id.clone(),
            }
        }
        EcoFenceDiskState::Active(new_id) => EcoFenceTruthVerdict::DenySupersededNewActive {
            new_active_id: new_id.clone(),
        },
        EcoFenceDiskState::Cleared(fence_id) => EcoFenceTruthVerdict::DenyAlreadyCleared {
            fence_id: fence_id.clone(),
        },
        EcoFenceDiskState::Absent => EcoFenceTruthVerdict::AbsentEmpty,
        EcoFenceDiskState::IoError(reason) => EcoFenceTruthVerdict::PauseOnIoError {
            reason: reason.clone(),
        },
    }
}

/// 清理/围栏双 CAS WAL 待办意图。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct EcoFenceWalIntent {
    pub wal_id: String,
    pub expected_old_id: String,
    pub fence_id: String,
    pub service: Option<PersistedEcoService>,
    pub clean_legacy_merged: bool,
}

/// WAL/Keyring 单步 CAS 操作返回三态。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum EcoFenceWalCasStep<T> {
    Committed(T),
    CasConflict,
    IoError(String),
}

/// 四态双 CAS WAL 执行后端抽象（真实盘锁内实现与单元测试故障注入共用）。
pub(crate) trait EcoFenceWalBackend {
    fn read_wal(&self) -> Result<Option<EcoFenceWalIntent>>;
    /// CAS #2：仅当盘上当前 WAL 仍为 `expected_wal_id` 时删除；若已被 `B` 新 WAL 替换返 `Ok(false)`。
    fn cas_delete_wal_if_matches(&self, expected_wal_id: &str) -> Result<bool>;
    fn read_target_fence_state(&self) -> EcoFenceDiskState;
    /// CAS #1：仅当目标槽当前仍匹配 `expected_old_id` 时清理并写入 `fence_id`。
    fn cas_transition_target_to_cleared(
        &self,
        expected_old_id: &str,
        fence_id: &str,
    ) -> EcoFenceWalCasStep<String>;
    fn clean_legacy_merged_service(&self, service: PersistedEcoService) -> Result<bool>;
    fn set_durable_overwrite_paused(&self, paused: bool);
}

/// 四态双 CAS WAL 执行终态。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum DualCasWalOutcome {
    ClearedAndWalRetired { fence_id: String },
    AlreadyClearedWalRetired { fence_id: String },
    AbsentAndWalRetired,
    SupersededPreservedNewActive { new_active_id: String },
    WalAlreadyRetired,
    WalSupersededByNewWal { newer_wal_id: String },
    TargetCasConflictPreservedDisk,
    ClearedTargetWalDeleteFailedKeepWal { fence_id: String, reason: String },
    WalDeleteFailedKeepWal { reason: String },
    PausedIoErrorKeepWal { reason: String },
}

/// 基于 sha256 二次 CAS 安全剥离旧合并槽 `eco:cookies` 中的单个生态服务 Cookie（保留兄弟服务 Cookie）。
pub(crate) fn clean_legacy_merged_eco_service_with_backend(
    backend: &dyn SecretBackend,
    service: PersistedEcoService,
) -> Result<bool> {
    let RawSecretEntry::Present(raw_bytes) = backend.get_secret_raw(ECO_COOKIES_SECRET_KEY)? else {
        return Ok(false);
    };
    let expected_sha = sha256_hex(&raw_bytes);
    let parsed: Vec<StoredCookie> = serde_json::from_slice(&raw_bytes)
        .map_err(|e| anyhow!("解析旧生态合并槽失败: {e}"))?;
    let target_split_key = service.split_key();
    let remaining: Vec<StoredCookie> = parsed
        .iter()
        .filter(|c| eco_slot_key_for_cookie(&c.name, &c.domain) != Some(target_split_key))
        .cloned()
        .collect();
    if remaining.len() == parsed.len() {
        return Ok(false);
    }

    let RawSecretEntry::Present(recheck_bytes) = backend.get_secret_raw(ECO_COOKIES_SECRET_KEY)?
    else {
        return Ok(false);
    };
    if sha256_hex(&recheck_bytes) != expected_sha {
        return Ok(false);
    }

    if remaining.is_empty() {
        backend.delete_secret(ECO_COOKIES_SECRET_KEY)?;
    } else {
        let encoded = serde_json::to_vec(&remaining)?;
        backend.set_secret_raw(ECO_COOKIES_SECRET_KEY, &encoded)?;
    }
    Ok(true)
}

fn try_retire_fence_wal_cas2(
    backend: &dyn EcoFenceWalBackend,
    wal_id: &str,
    already_cleared_fence: Option<String>,
    superseded_new_id: Option<String>,
) -> DualCasWalOutcome {
    match backend.cas_delete_wal_if_matches(wal_id) {
        Ok(true) => {
            backend.set_durable_overwrite_paused(false);
            if let Some(new_active_id) = superseded_new_id {
                DualCasWalOutcome::SupersededPreservedNewActive { new_active_id }
            } else if let Some(fence_id) = already_cleared_fence {
                DualCasWalOutcome::ClearedAndWalRetired { fence_id }
            } else {
                DualCasWalOutcome::AbsentAndWalRetired
            }
        }
        Ok(false) => {
            backend.set_durable_overwrite_paused(false);
            let newer = match backend.read_wal() {
                Ok(Some(w)) => w.wal_id,
                _ => String::new(),
            };
            DualCasWalOutcome::WalSupersededByNewWal {
                newer_wal_id: newer,
            }
        }
        Err(err) => {
            backend.set_durable_overwrite_paused(true);
            let reason = err.to_string();
            if let Some(fence_id) = already_cleared_fence {
                DualCasWalOutcome::ClearedTargetWalDeleteFailedKeepWal { fence_id, reason }
            } else {
                DualCasWalOutcome::WalDeleteFailedKeepWal { reason }
            }
        }
    }
}

/// 同锁四态双 CAS WAL 执行器：
/// 1) 校 WAL（`IoError` 暂停耐久覆盖且保 WAL 不作 `Superseded`；已被替换则不删新 WAL）；
/// 2) 查 `eco_fence` 5 行真值表：仅清过期 `Present(old_id)`，绝不擦除 `Present(new_id)`；
/// 3) 可选安全清洗 `LegacyMergedForService`；
/// 4) CAS #2 仅删匹配 `wal_id` 的旧 WAL。
pub(crate) fn execute_dual_cas_fence_wal_under_lock(
    backend: &dyn EcoFenceWalBackend,
    intent: &EcoFenceWalIntent,
) -> DualCasWalOutcome {
    match backend.read_wal() {
        Err(err) => {
            backend.set_durable_overwrite_paused(true);
            return DualCasWalOutcome::PausedIoErrorKeepWal {
                reason: err.to_string(),
            };
        }
        Ok(None) => return DualCasWalOutcome::WalAlreadyRetired,
        Ok(Some(cur_wal)) if cur_wal.wal_id != intent.wal_id => {
            return DualCasWalOutcome::WalSupersededByNewWal {
                newer_wal_id: cur_wal.wal_id,
            };
        }
        Ok(Some(_)) => {}
    }

    let observed = backend.read_target_fence_state();
    match evaluate_eco_fence_truth_table(&intent.expected_old_id, &observed) {
        EcoFenceTruthVerdict::PauseOnIoError { reason } => {
            backend.set_durable_overwrite_paused(true);
            DualCasWalOutcome::PausedIoErrorKeepWal { reason }
        }
        EcoFenceTruthVerdict::DenySupersededNewActive { new_active_id } => {
            try_retire_fence_wal_cas2(backend, &intent.wal_id, None, Some(new_active_id))
        }
        EcoFenceTruthVerdict::AllowMatchingActive { .. } => {
            match backend.cas_transition_target_to_cleared(&intent.expected_old_id, &intent.fence_id)
            {
                EcoFenceWalCasStep::Committed(committed_fence) => {
                    if intent.clean_legacy_merged
                        && let Some(svc) = intent.service
                        && let Err(err) = backend.clean_legacy_merged_service(svc)
                    {
                        backend.set_durable_overwrite_paused(true);
                        return DualCasWalOutcome::PausedIoErrorKeepWal {
                            reason: err.to_string(),
                        };
                    }
                    try_retire_fence_wal_cas2(backend, &intent.wal_id, Some(committed_fence), None)
                }
                EcoFenceWalCasStep::CasConflict => {
                    if matches!(
                        backend.read_target_fence_state(),
                        EcoFenceDiskState::IoError(_)
                    ) {
                        backend.set_durable_overwrite_paused(true);
                    }
                    DualCasWalOutcome::TargetCasConflictPreservedDisk
                }
                EcoFenceWalCasStep::IoError(reason) => {
                    backend.set_durable_overwrite_paused(true);
                    DualCasWalOutcome::PausedIoErrorKeepWal { reason }
                }
            }
        }
        EcoFenceTruthVerdict::DenyAlreadyCleared { fence_id } => {
            if intent.clean_legacy_merged
                && let Some(svc) = intent.service
                && let Err(err) = backend.clean_legacy_merged_service(svc)
            {
                backend.set_durable_overwrite_paused(true);
                return DualCasWalOutcome::PausedIoErrorKeepWal {
                    reason: err.to_string(),
                };
            }
            match backend.cas_delete_wal_if_matches(&intent.wal_id) {
                Ok(true) => {
                    backend.set_durable_overwrite_paused(false);
                    DualCasWalOutcome::AlreadyClearedWalRetired { fence_id }
                }
                Ok(false) => {
                    backend.set_durable_overwrite_paused(false);
                    let newer = match backend.read_wal() {
                        Ok(Some(w)) => w.wal_id,
                        _ => String::new(),
                    };
                    DualCasWalOutcome::WalSupersededByNewWal {
                        newer_wal_id: newer,
                    }
                }
                Err(err) => {
                    backend.set_durable_overwrite_paused(true);
                    DualCasWalOutcome::ClearedTargetWalDeleteFailedKeepWal {
                        fence_id,
                        reason: err.to_string(),
                    }
                }
            }
        }
        EcoFenceTruthVerdict::AbsentEmpty => {
            if intent.clean_legacy_merged
                && let Some(svc) = intent.service
                && let Err(err) = backend.clean_legacy_merged_service(svc)
            {
                backend.set_durable_overwrite_paused(true);
                return DualCasWalOutcome::PausedIoErrorKeepWal {
                    reason: err.to_string(),
                };
            }
            try_retire_fence_wal_cas2(backend, &intent.wal_id, None, None)
        }
    }
}

/// 预分配 `explicit_slot_instance_id` 的持久生态槽建立 WAL（覆盖 3 崩溃点、远端注销与 `LegacyMergedForService` 清洗）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct EcoEstablishWalIntent {
    pub wal_id: String,
    pub service: PersistedEcoService,
    pub owner_uid: u64,
    pub explicit_slot_instance_id: String,
    pub expectation: EcoSlotExpectation,
    pub cookies: Vec<StoredCookie>,
}

/// 生态槽建立 WAL 存储后端抽象。
pub(crate) trait EcoEstablishWalStorage: SecretBackend {
    fn read_establish_wal(&self) -> Result<Option<EcoEstablishWalIntent>>;
    fn cas_delete_establish_wal_if_matches(&self, expected_wal_id: &str) -> Result<bool>;
    fn set_durable_overwrite_paused(&self, paused: bool);
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum EcoEstablishWalReplayOutcome {
    CommittedAndRetired { slot_instance_id: String },
    AlreadyCommittedAndRetired { slot_instance_id: String },
    BlockedByRevokedAndRetired { revoked_slot_id: String },
    StaleConflictPreservedAndRetired,
    WalAlreadyRetired,
    WalSupersededByNewWal { newer_wal_id: String },
    WalDeleteFailedKeepWal { reason: String },
    PausedIoErrorKeepWal { reason: String },
}

fn expectation_matches_disk(exp: &EcoSlotExpectation, disk: &EcoDiskState) -> bool {
    match (exp, disk) {
        (EcoSlotExpectation::MissingEmpty, EcoDiskState::MissingEmpty) => true,
        (
            EcoSlotExpectation::Exact {
                slot_instance_id,
                revision,
                expected_owner,
                expected_status,
            },
            EcoDiskState::Envelope(env),
        ) => {
            env.slot_instance_id == *slot_instance_id
                && env.revision == *revision
                && env.owner_uid == *expected_owner
                && env.status == *expected_status
        }
        (
            EcoSlotExpectation::LegacySplit { expected_sha256 },
            EcoDiskState::LegacySplit {
                expected_sha256: cur,
                ..
            },
        ) => cur == expected_sha256,
        (
            EcoSlotExpectation::LegacyMergedForService {
                target,
                expected_merged_sha256,
            },
            EcoDiskState::LegacyMergedForService {
                target: cur_target,
                expected_merged_sha256: cur_sha,
                ..
            },
        ) => cur_target == target && cur_sha == expected_merged_sha256,
        (
            EcoSlotExpectation::CorruptReset {
                expected_corrupt_sha256,
            },
            EcoDiskState::CorruptReset {
                expected_corrupt_sha256: cur,
            },
        ) => cur == expected_corrupt_sha256,
        (
            EcoSlotExpectation::CorruptMergedFallback {
                expected_merged_sha256,
            },
            EcoDiskState::CorruptMergedFallback {
                expected_merged_sha256: cur,
            },
        ) => cur == expected_merged_sha256,
        _ => false,
    }
}

/// 重放或提交 `EcoEstablishWalIntent`（透传 `explicit_slot_instance_id`，保护远端注销与并发新授权，安全清洗旧合并槽）。
pub(crate) fn replay_eco_establish_wal_under_lock(
    storage: &dyn EcoEstablishWalStorage,
    intent: &EcoEstablishWalIntent,
) -> EcoEstablishWalReplayOutcome {
    match storage.read_establish_wal() {
        Err(err) => {
            storage.set_durable_overwrite_paused(true);
            return EcoEstablishWalReplayOutcome::PausedIoErrorKeepWal {
                reason: err.to_string(),
            };
        }
        Ok(None) => return EcoEstablishWalReplayOutcome::WalAlreadyRetired,
        Ok(Some(cur)) if cur.wal_id != intent.wal_id => {
            return EcoEstablishWalReplayOutcome::WalSupersededByNewWal {
                newer_wal_id: cur.wal_id,
            };
        }
        Ok(Some(_)) => {}
    }

    let disk_state = match inspect_eco_slot_with_backend(storage, intent.service) {
        Ok(d) => d,
        Err(err) => {
            storage.set_durable_overwrite_paused(true);
            return EcoEstablishWalReplayOutcome::PausedIoErrorKeepWal {
                reason: err.to_string(),
            };
        }
    };

    let fence_state = EcoFenceDiskState::from_eco_slot_result(Ok(&disk_state));
    let verdict = evaluate_eco_fence_truth_table(&intent.explicit_slot_instance_id, &fence_state);

    let repair_corrupt_expected = matches!(
        (&intent.expectation, &disk_state),
        (
            EcoSlotExpectation::CorruptReset { .. },
            EcoDiskState::CorruptReset { .. }
        ) | (
            EcoSlotExpectation::CorruptMergedFallback { .. },
            EcoDiskState::CorruptMergedFallback { .. }
        )
    );
    if verdict.pauses_durable_overwrite() && !repair_corrupt_expected {
        storage.set_durable_overwrite_paused(true);
        return EcoEstablishWalReplayOutcome::PausedIoErrorKeepWal {
            reason: "corrupt or unreadable eco slot".to_string(),
        };
    }

    let retire_wal = |storage: &dyn EcoEstablishWalStorage,
                      outcome: EcoEstablishWalReplayOutcome|
     -> EcoEstablishWalReplayOutcome {
        match storage.cas_delete_establish_wal_if_matches(&intent.wal_id) {
            Ok(true) => {
                storage.set_durable_overwrite_paused(false);
                outcome
            }
            Ok(false) => {
                storage.set_durable_overwrite_paused(false);
                let newer = storage
                    .read_establish_wal()
                    .ok()
                    .flatten()
                    .map(|w| w.wal_id)
                    .unwrap_or_default();
                EcoEstablishWalReplayOutcome::WalSupersededByNewWal {
                    newer_wal_id: newer,
                }
            }
            Err(err) => {
                storage.set_durable_overwrite_paused(true);
                EcoEstablishWalReplayOutcome::WalDeleteFailedKeepWal {
                    reason: err.to_string(),
                }
            }
        }
    };

    match verdict {
        EcoFenceTruthVerdict::AllowMatchingActive { active_id } => {
            // Crash Point 2：Keyring 已落盘 `explicit_slot_instance_id`，确保清洗剩余旧合并槽并直接退役 WAL
            if let Err(err) = clean_legacy_merged_eco_service_with_backend(storage, intent.service) {
                storage.set_durable_overwrite_paused(true);
                return EcoEstablishWalReplayOutcome::PausedIoErrorKeepWal {
                    reason: err.to_string(),
                };
            }
            retire_wal(
                storage,
                EcoEstablishWalReplayOutcome::AlreadyCommittedAndRetired {
                    slot_instance_id: active_id,
                },
            )
        }
        EcoFenceTruthVerdict::DenyAlreadyCleared { fence_id }
            if fence_id == intent.explicit_slot_instance_id
                || !expectation_matches_disk(&intent.expectation, &disk_state) =>
        {
            // 期间已发生远端注销/显式 Revoke，绝不复活已注销槽
            retire_wal(
                storage,
                EcoEstablishWalReplayOutcome::BlockedByRevokedAndRetired {
                    revoked_slot_id: fence_id,
                },
            )
        }
        _ => {
            if !expectation_matches_disk(&intent.expectation, &disk_state) {
                return retire_wal(
                    storage,
                    EcoEstablishWalReplayOutcome::StaleConflictPreservedAndRetired,
                );
            }
            let cas_res = cas_commit_eco_slot_with_backend(
                storage,
                intent.service,
                &intent.expectation,
                EcoCasMutation::EstablishActive {
                    owner_uid: intent.owner_uid,
                    cookies: intent.cookies.clone(),
                    rotate_slot_instance_id: true,
                    explicit_slot_instance_id: Some(intent.explicit_slot_instance_id.clone()),
                },
            );
            match cas_res {
                Ok(EcoCasCommitOutcome::Committed(env)) => {
                    if let Err(err) =
                        clean_legacy_merged_eco_service_with_backend(storage, intent.service)
                    {
                        storage.set_durable_overwrite_paused(true);
                        return EcoEstablishWalReplayOutcome::PausedIoErrorKeepWal {
                            reason: err.to_string(),
                        };
                    }
                    retire_wal(
                        storage,
                        EcoEstablishWalReplayOutcome::CommittedAndRetired {
                            slot_instance_id: env.slot_instance_id,
                        },
                    )
                }
                Ok(EcoCasCommitOutcome::StaleConflict) => retire_wal(
                    storage,
                    EcoEstablishWalReplayOutcome::StaleConflictPreservedAndRetired,
                ),
                Err(err) => {
                    storage.set_durable_overwrite_paused(true);
                    EcoEstablishWalReplayOutcome::PausedIoErrorKeepWal {
                        reason: err.to_string(),
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod eco_fence_tests {
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicBool, Ordering};

    use anyhow::anyhow;
    use linuxdo_core::credentials::{
        ECO_CDK_SECRET_KEY, EXACT_CDK_WIRE_AUTH_COOKIES, EcoSlotEnvelopeV1,
    };

    use super::*;

    fn credit_cookie(val: &str) -> StoredCookie {
        StoredCookie {
            name: linuxdo_core::credentials::EXACT_CREDIT_WIRE_AUTH_COOKIES[0].to_string(),
            value: val.to_string(),
            domain: "credit.linux.do".to_string(),
            path: "/".to_string(),
            secure: true,
            http_only: true,
            expires_at_unix: None,
        }
    }

    fn cdk_cookie(val: &str) -> StoredCookie {
        StoredCookie {
            name: EXACT_CDK_WIRE_AUTH_COOKIES[0].to_string(),
            value: val.to_string(),
            domain: "cdk.linux.do".to_string(),
            path: "/".to_string(),
            secure: true,
            http_only: true,
            expires_at_unix: None,
        }
    }

    #[derive(Default)]
    struct StubFenceWalBackend {
        wal: Mutex<Option<EcoFenceWalIntent>>,
        target: Mutex<EcoFenceDiskState>,
        legacy_merged: Mutex<Vec<StoredCookie>>,
        paused: AtomicBool,
        fail_wal_read: AtomicBool,
        fail_wal_delete: AtomicBool,
        fail_target_cas: AtomicBool,
        cas_conflict_next: Mutex<Option<EcoFenceDiskState>>,
    }

    impl EcoFenceWalBackend for StubFenceWalBackend {
        fn read_wal(&self) -> Result<Option<EcoFenceWalIntent>> {
            if self.fail_wal_read.load(Ordering::SeqCst) {
                return Err(anyhow!("stub wal read io error"));
            }
            Ok(self.wal.lock().unwrap().clone())
        }

        fn cas_delete_wal_if_matches(&self, expected_wal_id: &str) -> Result<bool> {
            if self.fail_wal_delete.load(Ordering::SeqCst) {
                return Err(anyhow!("stub wal delete io error"));
            }
            let mut g = self.wal.lock().unwrap();
            match g.as_ref() {
                Some(w) if w.wal_id == expected_wal_id => {
                    *g = None;
                    Ok(true)
                }
                _ => Ok(false),
            }
        }

        fn read_target_fence_state(&self) -> EcoFenceDiskState {
            self.target.lock().unwrap().clone()
        }

        fn cas_transition_target_to_cleared(
            &self,
            expected_old_id: &str,
            fence_id: &str,
        ) -> EcoFenceWalCasStep<String> {
            if self.fail_target_cas.load(Ordering::SeqCst) {
                return EcoFenceWalCasStep::IoError("stub target write io error".to_string());
            }
            if let Some(concurrent) = self.cas_conflict_next.lock().unwrap().take() {
                *self.target.lock().unwrap() = concurrent;
                return EcoFenceWalCasStep::CasConflict;
            }
            let mut g = self.target.lock().unwrap();
            match &*g {
                EcoFenceDiskState::Active(cur) if cur == expected_old_id => {
                    *g = EcoFenceDiskState::Cleared(fence_id.to_string());
                    EcoFenceWalCasStep::Committed(fence_id.to_string())
                }
                EcoFenceDiskState::IoError(msg) => EcoFenceWalCasStep::IoError(msg.clone()),
                _ => EcoFenceWalCasStep::CasConflict,
            }
        }

        fn clean_legacy_merged_service(&self, service: PersistedEcoService) -> Result<bool> {
            let mut g = self.legacy_merged.lock().unwrap();
            let before = g.len();
            g.retain(|c| eco_slot_key_for_cookie(&c.name, &c.domain) != Some(service.split_key()));
            Ok(g.len() != before)
        }

        fn set_durable_overwrite_paused(&self, paused: bool) {
            self.paused.store(paused, Ordering::SeqCst);
        }
    }

    struct StubEstablishBackend {
        secrets: Mutex<HashMap<String, Vec<u8>>>,
        wal: Mutex<Option<EcoEstablishWalIntent>>,
        fail_read_key: Mutex<Option<String>>,
        paused: AtomicBool,
    }

    impl Default for StubEstablishBackend {
        fn default() -> Self {
            Self {
                secrets: Mutex::new(HashMap::new()),
                wal: Mutex::new(None),
                fail_read_key: Mutex::new(None),
                paused: AtomicBool::new(false),
            }
        }
    }

    impl SecretBackend for StubEstablishBackend {
        fn get_secret_raw(&self, key: &str) -> Result<RawSecretEntry> {
            if self.fail_read_key.lock().unwrap().as_deref() == Some(key) {
                return Err(anyhow!("stub keyring read io error for {key}"));
            }
            Ok(match self.secrets.lock().unwrap().get(key) {
                Some(b) => RawSecretEntry::Present(b.clone()),
                None => RawSecretEntry::NoEntry,
            })
        }

        fn set_secret_raw(&self, key: &str, bytes: &[u8]) -> Result<()> {
            self.secrets
                .lock()
                .unwrap()
                .insert(key.to_string(), bytes.to_vec());
            Ok(())
        }

        fn delete_secret(&self, key: &str) -> Result<()> {
            self.secrets.lock().unwrap().remove(key);
            Ok(())
        }
    }

    impl EcoEstablishWalStorage for StubEstablishBackend {
        fn read_establish_wal(&self) -> Result<Option<EcoEstablishWalIntent>> {
            Ok(self.wal.lock().unwrap().clone())
        }

        fn cas_delete_establish_wal_if_matches(&self, expected_wal_id: &str) -> Result<bool> {
            let mut g = self.wal.lock().unwrap();
            match g.as_ref() {
                Some(w) if w.wal_id == expected_wal_id => {
                    *g = None;
                    Ok(true)
                }
                _ => Ok(false),
            }
        }

        fn set_durable_overwrite_paused(&self, paused: bool) {
            self.paused.store(paused, Ordering::SeqCst);
        }
    }

    #[test]
    fn io_error_pauses_durable_overwrite_and_initial_io_error_recovers_dispatch_on_second_attempt()
    {
        let hub = EcoAuthorityHub::new(ForumSite::LinuxDo);
        let _ = hub.on_main_session_changed(ForumSite::LinuxDo, 1, Some(42));
        assert!(hub.may_auto_query_for_uid(PersistedEcoService::Credit, 42));

        // 1. 初始读盘直接遇 IoError：fail-closed，置 needs_reconcile 与 durable_overwrite_paused，拒绝签发与自动查询
        let err_res = hub.reconcile_eco_slot_from_disk(PersistedEcoService::Credit, |cb| {
            cb(Err(anyhow!("transient keyring io timeout")))
        });
        assert!(err_res.is_err());
        let snap1 = hub.slot_snapshot(PersistedEcoService::Credit);
        assert!(snap1.needs_reconcile);
        assert!(snap1.durable_overwrite_paused);
        assert!(hub.is_durable_overwrite_paused(PersistedEcoService::Credit));
        assert!(!hub.may_auto_query_for_uid(PersistedEcoService::Credit, 42));
        assert_eq!(
            hub.try_issue_dispatch_token(PersistedEcoService::Credit)
                .unwrap_err(),
            EcoDispatchDenyReason::NeedsReconcile
        );

        // 2. 第 2 笔恢复检查成功：清零暂停状态与 needs_reconcile，并立刻恢复签发 DispatchToken
        let status2 = hub
            .reconcile_eco_slot_from_disk(PersistedEcoService::Credit, |cb| {
                cb(Ok(EcoDiskState::Envelope(EcoSlotEnvelopeV1 {
                    version: 1,
                    service: PersistedEcoService::Credit,
                    slot_instance_id: "slot-recovered-2".into(),
                    revision: 2,
                    profile_epoch: 1,
                    owner_uid: 42,
                    status: EcoSlotStatus::Active,
                    cookies: vec![credit_cookie("secret_2")],
                })))
            })
            .unwrap();
        assert_eq!(status2, EcoAuthoritySlotStatus::Active);
        assert!(!hub.is_durable_overwrite_paused(PersistedEcoService::Credit));
        let tok = hub
            .try_issue_dispatch_token(PersistedEcoService::Credit)
            .unwrap();
        assert_eq!(tok.slot_instance_id, "slot-recovered-2");
    }

    #[test]
    fn dual_cas_fence_wal_preserves_disk_and_wal_on_cas_conflict() {
        let intent = EcoFenceWalIntent {
            wal_id: "wal-1".into(),
            expected_old_id: "old-id".into(),
            fence_id: "fence-1".into(),
            service: None,
            clean_legacy_merged: false,
        };
        let backend = StubFenceWalBackend {
            wal: Mutex::new(Some(intent.clone())),
            target: Mutex::new(EcoFenceDiskState::Active("old-id".into())),
            // 模拟读写间隙已被并发新授权写入 Present(new-id) 引发 CAS 冲突
            cas_conflict_next: Mutex::new(Some(EcoFenceDiskState::Active("new-id".into()))),
            ..Default::default()
        };

        let out = execute_dual_cas_fence_wal_under_lock(&backend, &intent);
        assert_eq!(out, DualCasWalOutcome::TargetCasConflictPreservedDisk);
        assert_eq!(
            *backend.target.lock().unwrap(),
            EcoFenceDiskState::Active("new-id".into())
        );
        assert!(backend.wal.lock().unwrap().is_some());
    }

    #[test]
    fn dual_cas_fence_wal_io_error_never_treated_as_superseded_and_keeps_wal() {
        let intent = EcoFenceWalIntent {
            wal_id: "wal-io".into(),
            expected_old_id: "old-id".into(),
            fence_id: "fence-io".into(),
            service: None,
            clean_legacy_merged: false,
        };
        let backend = StubFenceWalBackend {
            wal: Mutex::new(Some(intent.clone())),
            target: Mutex::new(EcoFenceDiskState::IoError("corrupt keyring json".into())),
            ..Default::default()
        };

        let truth = evaluate_eco_fence_truth_table(
            &intent.expected_old_id,
            &backend.read_target_fence_state(),
        );
        assert!(!truth.is_superseded());
        assert!(truth.pauses_durable_overwrite());
        assert!(!truth.can_retire_pending_clear_wal_without_slot_delete());

        let out = execute_dual_cas_fence_wal_under_lock(&backend, &intent);
        assert!(matches!(out, DualCasWalOutcome::PausedIoErrorKeepWal { .. }));
        assert!(backend.paused.load(Ordering::SeqCst));
        assert!(backend.wal.lock().unwrap().is_some());

        // WAL 读取 I/O 错同样暂停耐久覆盖、保 WAL 且绝不作 Superseded
        backend.fail_wal_read.store(true, Ordering::SeqCst);
        let wal_err_out = execute_dual_cas_fence_wal_under_lock(&backend, &intent);
        assert!(matches!(
            wal_err_out,
            DualCasWalOutcome::PausedIoErrorKeepWal { .. }
        ));
        assert!(backend.wal.lock().unwrap().is_some());

        // 恢复可读为 Active(old-id) 后清理并退役 WAL、解除暂停
        backend.fail_wal_read.store(false, Ordering::SeqCst);
        *backend.target.lock().unwrap() = EcoFenceDiskState::Active("old-id".into());
        let recovered = execute_dual_cas_fence_wal_under_lock(&backend, &intent);
        assert_eq!(
            recovered,
            DualCasWalOutcome::ClearedAndWalRetired {
                fence_id: "fence-io".into()
            }
        );
        assert!(!backend.paused.load(Ordering::SeqCst));
        assert!(backend.wal.lock().unwrap().is_none());
    }

    #[test]
    fn establish_active_passes_explicit_slot_instance_id_across_three_crash_points_legacy_and_remote_revoke()
    {
        let explicit_id = "11112222333344445555666677778888".to_string();
        let merged_cookies = vec![credit_cookie("legacy_cr"), cdk_cookie("legacy_cdk")];
        let merged_bytes = serde_json::to_vec(&merged_cookies).unwrap();
        let merged_sha = sha256_hex(&merged_bytes);

        let backend = StubEstablishBackend::default();
        backend
            .secrets
            .lock()
            .unwrap()
            .insert(ECO_COOKIES_SECRET_KEY.into(), merged_bytes);

        let intent = EcoEstablishWalIntent {
            wal_id: "est-wal-1".into(),
            service: PersistedEcoService::Credit,
            owner_uid: 100,
            explicit_slot_instance_id: explicit_id.clone(),
            expectation: EcoSlotExpectation::LegacyMergedForService {
                target: PersistedEcoService::Credit,
                expected_merged_sha256: merged_sha,
            },
            cookies: vec![credit_cookie("fresh_cr")],
        };

        // 崩溃点 1：WAL 已写入但尚未提交 Keyring -> 重放透传 explicit_slot_instance_id 并剥离旧合并槽 Credit 保留 CDK
        *backend.wal.lock().unwrap() = Some(intent.clone());
        let out1 = replay_eco_establish_wal_under_lock(&backend, &intent);
        assert_eq!(
            out1,
            EcoEstablishWalReplayOutcome::CommittedAndRetired {
                slot_instance_id: explicit_id.clone()
            }
        );
        let EcoDiskState::Envelope(env1) =
            inspect_eco_slot_with_backend(&backend, PersistedEcoService::Credit).unwrap()
        else {
            panic!("expected envelope");
        };
        assert_eq!(env1.slot_instance_id, explicit_id);
        assert_eq!(env1.revision, 1);
        let cdk_left: Vec<StoredCookie> = serde_json::from_slice(
            backend
                .secrets
                .lock()
                .unwrap()
                .get(ECO_COOKIES_SECRET_KEY)
                .unwrap(),
        )
        .unwrap();
        assert_eq!(cdk_left.len(), 1);
        assert_eq!(
            eco_slot_key_for_cookie(&cdk_left[0].name, &cdk_left[0].domain),
            Some(ECO_CDK_SECRET_KEY)
        );

        // 崩溃点 2：Keyring 已提交 explicit_slot_instance_id 但 WAL 仍存 -> 重放识别匹配实例直接退役 WAL，绝不重复加 revision
        *backend.wal.lock().unwrap() = Some(intent.clone());
        let out2 = replay_eco_establish_wal_under_lock(&backend, &intent);
        assert_eq!(
            out2,
            EcoEstablishWalReplayOutcome::AlreadyCommittedAndRetired {
                slot_instance_id: explicit_id.clone()
            }
        );
        let EcoDiskState::Envelope(env2) =
            inspect_eco_slot_with_backend(&backend, PersistedEcoService::Credit).unwrap()
        else {
            panic!("expected envelope");
        };
        assert_eq!(env2.revision, 1);

        // 崩溃点 3：WAL 已退役但 Hub 未同步 -> reconcile 后立刻可用；期间远端 401 注销后再放 stale Establish WAL 绝不复活
        let hub = EcoAuthorityHub::new(ForumSite::LinuxDo);
        let _ = hub.on_main_session_changed(ForumSite::LinuxDo, 1, Some(100));
        let st3 = hub
            .reconcile_eco_slot_from_disk(PersistedEcoService::Credit, |cb| {
                cb(inspect_eco_slot_with_backend(
                    &backend,
                    PersistedEcoService::Credit,
                ))
            })
            .unwrap();
        assert_eq!(st3, EcoAuthoritySlotStatus::Active);

        // 远端注销置 Revoked
        let _ = cas_commit_eco_slot_with_backend(
            &backend,
            PersistedEcoService::Credit,
            &EcoSlotExpectation::Exact {
                slot_instance_id: explicit_id.clone(),
                revision: 1,
                expected_owner: 100,
                expected_status: EcoSlotStatus::Active,
            },
            EcoCasMutation::Revoke { owner_uid: 100 },
        )
        .unwrap();
        *backend.wal.lock().unwrap() = Some(intent.clone());
        let rev_out = replay_eco_establish_wal_under_lock(&backend, &intent);
        assert_eq!(
            rev_out,
            EcoEstablishWalReplayOutcome::BlockedByRevokedAndRetired {
                revoked_slot_id: explicit_id
            }
        );
        let EcoDiskState::Envelope(env_rev) =
            inspect_eco_slot_with_backend(&backend, PersistedEcoService::Credit).unwrap()
        else {
            panic!("expected revoked envelope");
        };
        assert_eq!(env_rev.status, EcoSlotStatus::Revoked);
    }

    #[test]
    fn dual_cas_cleanup_evicts_stale_old_id_but_protects_present_new_id_and_b_new_wal() {
        let old_wal = EcoFenceWalIntent {
            wal_id: "wal-a".into(),
            expected_old_id: "inst-a".into(),
            fence_id: "fence-a".into(),
            service: Some(PersistedEcoService::Credit),
            clean_legacy_merged: true,
        };

        // 场景 A：盘上仍为 Present(old_id) 且无新 WAL -> 同锁清理至 Cleared(fence-a) 并退役旧 WAL
        let backend_a = StubFenceWalBackend {
            wal: Mutex::new(Some(old_wal.clone())),
            target: Mutex::new(EcoFenceDiskState::Active("inst-a".into())),
            legacy_merged: Mutex::new(vec![credit_cookie("a_old"), cdk_cookie("keep_cdk")]),
            ..Default::default()
        };
        assert_eq!(
            execute_dual_cas_fence_wal_under_lock(&backend_a, &old_wal),
            DualCasWalOutcome::ClearedAndWalRetired {
                fence_id: "fence-a".into()
            }
        );
        assert_eq!(
            *backend_a.target.lock().unwrap(),
            EcoFenceDiskState::Cleared("fence-a".into())
        );
        assert_eq!(backend_a.legacy_merged.lock().unwrap().len(), 1);

        // 场景 B：盘上已有新会话 Present(inst-b) 且 WAL 仍为 wal-a -> 保留 Present(inst-b) 仅退役过期 wal-a
        let backend_b = StubFenceWalBackend {
            wal: Mutex::new(Some(old_wal.clone())),
            target: Mutex::new(EcoFenceDiskState::Active("inst-b".into())),
            ..Default::default()
        };
        assert_eq!(
            execute_dual_cas_fence_wal_under_lock(&backend_b, &old_wal),
            DualCasWalOutcome::SupersededPreservedNewActive {
                new_active_id: "inst-b".into()
            }
        );
        assert_eq!(
            *backend_b.target.lock().unwrap(),
            EcoFenceDiskState::Active("inst-b".into())
        );
        assert!(backend_b.wal.lock().unwrap().is_none());

        // 场景 C：WAL 已被 B 替换为 wal-b -> 迟到 A 不删 wal-b、不擦 Present(inst-b)
        let backend_c = StubFenceWalBackend {
            wal: Mutex::new(Some(EcoFenceWalIntent {
                wal_id: "wal-b".into(),
                expected_old_id: "inst-b".into(),
                fence_id: "fence-b".into(),
                service: None,
                clean_legacy_merged: false,
            })),
            target: Mutex::new(EcoFenceDiskState::Active("inst-b".into())),
            ..Default::default()
        };
        assert_eq!(
            execute_dual_cas_fence_wal_under_lock(&backend_c, &old_wal),
            DualCasWalOutcome::WalSupersededByNewWal {
                newer_wal_id: "wal-b".into()
            }
        );
        assert_eq!(
            backend_c.wal.lock().unwrap().as_ref().map(|w| w.wal_id.as_str()),
            Some("wal-b")
        );

        // 场景 D：CAS #1 成功清为 Cleared(fence-a) 后 WAL 删除 I/O 失败 -> 保留 WAL；重启命中 Cleared 仅退役 WAL
        let backend_d = StubFenceWalBackend {
            wal: Mutex::new(Some(old_wal.clone())),
            target: Mutex::new(EcoFenceDiskState::Active("inst-a".into())),
            fail_wal_delete: AtomicBool::new(true),
            ..Default::default()
        };
        assert!(matches!(
            execute_dual_cas_fence_wal_under_lock(&backend_d, &old_wal),
            DualCasWalOutcome::ClearedTargetWalDeleteFailedKeepWal { .. }
        ));
        assert!(backend_d.wal.lock().unwrap().is_some());
        backend_d.fail_wal_delete.store(false, Ordering::SeqCst);
        assert_eq!(
            execute_dual_cas_fence_wal_under_lock(&backend_d, &old_wal),
            DualCasWalOutcome::AlreadyClearedWalRetired {
                fence_id: "fence-a".into()
            }
        );
        assert!(backend_d.wal.lock().unwrap().is_none());
    }

    #[test]
    fn eco_fence_truth_table_all_five_rows_and_persistence_gating() {
        // 行 1：Active(id == expected)
        let v1 = evaluate_eco_fence_truth_table("inst-A", &EcoFenceDiskState::Active("inst-A".into()));
        assert_eq!(
            v1,
            EcoFenceTruthVerdict::AllowMatchingActive {
                active_id: "inst-A".into()
            }
        );
        assert!(v1.allows_durable_overwrite_for_existing());
        assert!(v1.allows_fresh_establish_or_reconnect());
        assert!(v1.allows_cleanup_of_expected_slot());
        assert!(!v1.is_superseded());
        assert!(!v1.pauses_durable_overwrite());

        // 行 2：Active(id != expected) -> Superseded 保护新实例
        let v2 = evaluate_eco_fence_truth_table("inst-A", &EcoFenceDiskState::Active("inst-B".into()));
        assert_eq!(
            v2,
            EcoFenceTruthVerdict::DenySupersededNewActive {
                new_active_id: "inst-B".into()
            }
        );
        assert!(v2.is_superseded());
        assert!(!v2.allows_durable_overwrite_for_existing());
        assert!(!v2.allows_fresh_establish_or_reconnect());
        assert!(!v2.allows_cleanup_of_expected_slot());

        // 行 3：Cleared(fence_id) -> 已围栏清理，严区隔于 Absent
        let v3 = evaluate_eco_fence_truth_table("inst-A", &EcoFenceDiskState::Cleared("fence-1".into()));
        assert_eq!(
            v3,
            EcoFenceTruthVerdict::DenyAlreadyCleared {
                fence_id: "fence-1".into()
            }
        );
        assert!(v3.is_cleared_fenced());
        assert!(!v3.is_absent());
        assert!(!v3.is_superseded());
        assert!(!v3.allows_durable_overwrite_for_existing());
        assert!(v3.allows_fresh_establish_or_reconnect());

        // 行 4：Absent -> 磁盘无记录
        let v4 = evaluate_eco_fence_truth_table("inst-A", &EcoFenceDiskState::Absent);
        assert_eq!(v4, EcoFenceTruthVerdict::AbsentEmpty);
        assert!(v4.is_absent());
        assert!(!v4.is_cleared_fenced());
        assert!(!v4.is_superseded());
        assert!(!v4.allows_durable_overwrite_for_existing());
        assert!(v4.allows_fresh_establish_or_reconnect());

        // 行 5：IoError -> 暂停耐久覆盖且绝不作 Superseded
        let v5 = evaluate_eco_fence_truth_table("inst-A", &EcoFenceDiskState::IoError("read fail".into()));
        assert!(matches!(v5, EcoFenceTruthVerdict::PauseOnIoError { .. }));
        assert!(v5.pauses_durable_overwrite());
        assert!(!v5.is_superseded());
        assert!(!v5.allows_durable_overwrite_for_existing());
        assert!(!v5.allows_fresh_establish_or_reconnect());
        assert!(!v5.can_retire_pending_clear_wal_without_slot_delete());

        // 验证 PersistedSession 旧盘 None 兼容与 cleared_fence_id / IoError 映射
        let legacy_none = PersistedSession {
            username: Some("u".into()),
            ..Default::default()
        };
        assert_eq!(
            EcoFenceDiskState::from_persisted_session_result(Ok(Some(&legacy_none)), None),
            EcoFenceDiskState::Absent
        );
        assert_eq!(
            EcoFenceDiskState::from_persisted_session_result(Ok(Some(&legacy_none)), Some("f-wal")),
            EcoFenceDiskState::Cleared("f-wal".into())
        );
        let fenced_sess = PersistedSession {
            cleared_fence_id: Some("f-sess".into()),
            persisted_instance_id: Some("inst-A".into()),
            ..legacy_none
        };
        assert_eq!(
            EcoFenceDiskState::from_persisted_session_result(Ok(Some(&fenced_sess)), None),
            EcoFenceDiskState::Cleared("f-sess".into())
        );
        assert!(matches!(
            EcoFenceDiskState::from_persisted_session_result(Err(anyhow!("io")), Some("f-wal")),
            EcoFenceDiskState::IoError(_)
        ));
    }
}

#[cfg(test)]
mod tests {
    use anyhow::anyhow;
    use linuxdo_core::credentials::{EcoSlotEnvelopeV1, StoredCookie};

    use super::*;

    fn credit_cookie(val: &str) -> StoredCookie {
        StoredCookie {
            name: linuxdo_core::credentials::EXACT_CREDIT_WIRE_AUTH_COOKIES[0].to_string(),
            value: val.to_string(),
            domain: "credit.linux.do".to_string(),
            path: "/".to_string(),
            secure: true,
            http_only: true,
            expires_at_unix: None,
        }
    }

    #[test]
    fn watch_waiter_never_loses_wakeup_handles_early_drop_and_timeout() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap();
        rt.block_on(async {
            let hub = EcoAuthorityHub::new(ForumSite::LinuxDo);

            // 1. 先序 A 在等待者 B、C 观察到 pending_commit 之后、调用 await 之前就已经完成，B/C 均立即醒来不丢唤醒
            let res_a = hub.try_reserve_commit(PersistedEcoService::Credit).unwrap();
            let waiter_b = match hub.try_reserve_commit(PersistedEcoService::Credit) {
                Err(w) => w,
                Ok(_) => panic!("expected pending waiter"),
            };
            let waiter_c = match hub.try_reserve_commit(PersistedEcoService::Credit) {
                Err(w) => w,
                Ok(_) => panic!("expected pending waiter"),
            };
            res_a.publish_slot_state(
                EcoAuthoritySlotStatus::Active,
                Some("slot-a".into()),
                1,
                1,
                Some(10),
                Some(ReadOnlyCookieStore::from_cookies(vec![credit_cookie("v1")])),
                false,
            );
            assert_eq!(
                wait_for_commit_terminal(waiter_b.done_rx, Duration::from_secs(1)).await,
                WatchWaitOutcome::Terminal(CommitCompletionState::Done)
            );
            assert_eq!(
                wait_for_commit_terminal(waiter_c.done_rx, Duration::from_secs(1)).await,
                WatchWaitOutcome::Terminal(CommitCompletionState::Done)
            );

            // 2. 超时绝不等价于完成，且写端未发终态提前 drop 时返回 ChannelClosedUnknown
            let mut res_d = hub.try_reserve_commit(PersistedEcoService::Cdk).unwrap();
            let waiter_timeout = match hub.try_reserve_commit(PersistedEcoService::Cdk) {
                Err(w) => w,
                Ok(_) => panic!("expected pending waiter"),
            };
            assert_eq!(
                wait_for_commit_terminal(waiter_timeout.done_rx, Duration::from_millis(25)).await,
                WatchWaitOutcome::TimedOut
            );
            let done_rx_drop = match hub.try_reserve_commit(PersistedEcoService::Cdk) {
                Err(w) => w.done_rx,
                Ok(_) => panic!("expected pending waiter"),
            };
            // 人为取走 done_tx 并直接 drop 模拟异常崩溃前未发终态
            let tx = res_d.done_tx.take().unwrap();
            res_d.phase = CommitPhase::Published;
            drop(tx);
            assert_eq!(
                wait_for_commit_terminal(done_rx_drop, Duration::from_secs(1)).await,
                WatchWaitOutcome::ChannelClosedUnknown
            );
        });
    }

    #[test]
    fn durable_commit_panic_triggers_needs_reconcile_and_reconcile_respects_epoch_and_fail_closed() {
        let hub = EcoAuthorityHub::new(ForumSite::LinuxDo);
        let (_, _, ctx) = hub.begin_service_request(PersistedEcoService::Credit);
        let _ = ctx;
        let _ = hub.on_main_session_changed(ForumSite::LinuxDo, 1, Some(42));

        // 先建立 Active(r1)
        let r1 = hub.try_reserve_commit(PersistedEcoService::Credit).unwrap();
        r1.publish_slot_state(
            EcoAuthoritySlotStatus::Active,
            Some("slot-1".into()),
            1,
            1,
            Some(42),
            Some(ReadOnlyCookieStore::from_cookies(vec![credit_cookie("secret_r1")])),
            false,
        );
        let disp_r1 = hub
            .try_issue_dispatch_token(PersistedEcoService::Credit)
            .expect("active dispatch");
        assert!(!disp_r1.live_snapshot.is_empty());

        // 1. Preparing 阶段退出不触发 needs_reconcile，完整保留 r1
        {
            let _prep = hub.try_reserve_commit(PersistedEcoService::Credit).unwrap();
        }
        assert!(!hub.slot_snapshot(PersistedEcoService::Credit).needs_reconcile);
        assert!(hub.try_issue_dispatch_token(PersistedEcoService::Credit).is_ok());

        // 2. CommittingDurable 阶段异常 Drop：立刻置 needs_reconcile=true 并把活仓切回预制空仓
        {
            let mut dur = hub.try_reserve_commit(PersistedEcoService::Credit).unwrap();
            dur.mark_committing_durable();
            // 故意未调用 publish_slot_state 直接 drop
        }
        let snap = hub.slot_snapshot(PersistedEcoService::Credit);
        assert!(snap.needs_reconcile);
        assert_eq!(
            hub.try_issue_dispatch_token(PersistedEcoService::Credit)
                .err(),
            Some(EcoDispatchDenyReason::NeedsReconcile)
        );
        // 旧请求 UI 发布也被阻断（只能清 loading，绝不写数据）
        let (req_gen, loading_tok, sctx) = hub.begin_service_request(PersistedEcoService::Credit);
        let ui_v = hub.verify_ui_publish(
            &EcoRequestOwnership {
                expected_site: sctx.active_site,
                expected_site_switch_gen: sctx.site_switch_gen,
                expected_uid: sctx.active_uid,
                expected_session_epoch: sctx.session_epoch,
                service: PersistedEcoService::Credit,
                expected_req_gen: req_gen,
                loading_token: loading_tok,
            },
            Some(&disp_r1),
            false,
        );
        assert_eq!(ui_v, UiPublishVerdict::ClearLoadingOnly);

        // 3. 后端读取 Err 时 fail-closed，绝不清除 needs_reconcile
        let err_res = hub.reconcile_eco_slot_from_disk(PersistedEcoService::Credit, |cb| {
            cb(Err(anyhow!("keyring read failed")))
        });
        assert!(err_res.is_err());
        assert!(hub.slot_snapshot(PersistedEcoService::Credit).needs_reconcile);

        // 4. 若在复核读盘前发生新的撤消推进了 reconcile_epoch，陈旧复核绝不把旧 Active(r2) 恢复成当代镜像
        let stale_out = hub
            .reconcile_eco_slot_from_disk(PersistedEcoService::Credit, |cb| {
                // 在回调之前推进一次会话变更模拟期间发生了新变更
                let _ = hub.on_main_session_changed(ForumSite::LinuxDo, 1, Some(99));
                cb(Ok(EcoDiskState::Envelope(EcoSlotEnvelopeV1 {
                    version: 1,
                    service: PersistedEcoService::Credit,
                    slot_instance_id: "slot-1".into(),
                    revision: 2,
                    profile_epoch: 1,
                    owner_uid: 42,
                    status: EcoSlotStatus::Active,
                    cookies: vec![credit_cookie("secret_r2")],
                })))
            })
            .unwrap();
        assert_ne!(stale_out, EcoAuthoritySlotStatus::Active);

        // 5. 同会期有效 Revoked(r3) 复核成功消除阻断且不可恢复旧权限
        let _ = hub.on_main_session_changed(ForumSite::LinuxDo, 1, Some(42));
        {
            let mut dur2 = hub.try_reserve_commit(PersistedEcoService::Credit).unwrap();
            dur2.mark_committing_durable();
        }
        let rev_status = hub
            .reconcile_eco_slot_from_disk(PersistedEcoService::Credit, |cb| {
                cb(Ok(EcoDiskState::Envelope(EcoSlotEnvelopeV1 {
                    version: 1,
                    service: PersistedEcoService::Credit,
                    slot_instance_id: "slot-1".into(),
                    revision: 3,
                    profile_epoch: 2,
                    owner_uid: 42,
                    status: EcoSlotStatus::Revoked,
                    cookies: Vec::new(),
                })))
            })
            .unwrap();
        assert_eq!(rev_status, EcoAuthoritySlotStatus::Revoked);
        assert!(!hub.slot_snapshot(PersistedEcoService::Credit).needs_reconcile);
        assert!(matches!(
            hub.try_issue_dispatch_token(PersistedEcoService::Credit),
            Err(EcoDispatchDenyReason::NotActive(EcoAuthoritySlotStatus::Revoked))
        ));
    }

    #[test]
    fn service_force_refresh_is_decoupled_from_session_epoch_and_blocks_stale_side_effects() {
        let hub = EcoAuthorityHub::new(ForumSite::LinuxDo);
        let (ctx, _) = hub.on_main_session_changed(ForumSite::LinuxDo, 1, Some(7));

        let g_ldc = hub.try_reserve_commit(PersistedEcoService::Credit).unwrap();
        g_ldc.publish_slot_state(
            EcoAuthoritySlotStatus::Active,
            Some("ldc-slot".into()),
            1,
            1,
            Some(7),
            Some(ReadOnlyCookieStore::from_cookies(vec![credit_cookie("c1")])),
            false,
        );
        let ldc_disp_a = hub
            .try_issue_dispatch_token(PersistedEcoService::Credit)
            .unwrap();
        let (ldc_gen_a, ldc_load_a, ctx_a) = hub.begin_service_request(PersistedEcoService::Credit);

        // 启动 CDK 批次 C，随后强刷 LDC（必须绝不递增 session_epoch，也不影响 cdk_gen！）
        let (cdk_gen_c, cdk_load_c, ctx_c) = hub.begin_service_request(PersistedEcoService::Cdk);
        assert_eq!(ctx_c.session_epoch, ctx.session_epoch);

        let (ldc_gen_b, ldc_load_b, ctx_b) = hub.begin_service_request(PersistedEcoService::Credit);
        assert_eq!(ctx_b.session_epoch, ctx.session_epoch);
        assert!(ldc_gen_b > ldc_gen_a);
        assert_eq!(
            hub.slot_snapshot(PersistedEcoService::Cdk).latest_req_gen,
            cdk_gen_c
        );

        // A 晚到 401/Set-Cookie：后台副作用联合核权立即拒绝，绝不改盘/撤销！
        let tok_a = EcoRequestAuthorityToken {
            expected_site: ctx_a.active_site,
            expected_site_switch_gen: ctx_a.site_switch_gen,
            expected_uid: 7,
            expected_session_epoch: ctx_a.session_epoch,
            service: PersistedEcoService::Credit,
            expected_req_gen: ldc_gen_a,
            expected_slot_instance_id: ldc_disp_a.slot_instance_id.clone(),
            expected_revision: ldc_disp_a.revision,
            expected_revoke_epoch: ldc_disp_a.revoke_or_reset_epoch,
            loading_token: ldc_load_a,
        };
        assert!(!hub.is_backend_side_effect_authorized(&tok_a));

        // A 到达 UI 发布点：DropStale，且绝不清掉 B 的 active_loading_token！
        assert_eq!(
            hub.verify_ui_publish(
                &EcoRequestOwnership {
                    expected_site: ctx_a.active_site,
                    expected_site_switch_gen: ctx_a.site_switch_gen,
                    expected_uid: Some(7),
                    expected_session_epoch: ctx_a.session_epoch,
                    service: PersistedEcoService::Credit,
                    expected_req_gen: ldc_gen_a,
                    loading_token: ldc_load_a,
                },
                Some(&ldc_disp_a),
                true,
            ),
            UiPublishVerdict::DropStale
        );
        assert_eq!(
            hub.slot_snapshot(PersistedEcoService::Credit)
                .active_loading_token,
            Some(ldc_load_b)
        );
        assert_eq!(
            hub.verify_ui_publish(
                &EcoRequestOwnership {
                    expected_site: ctx_b.active_site,
                    expected_site_switch_gen: ctx_b.site_switch_gen,
                    expected_uid: Some(7),
                    expected_session_epoch: ctx_b.session_epoch,
                    service: PersistedEcoService::Credit,
                    expected_req_gen: ldc_gen_b,
                    loading_token: ldc_load_b,
                },
                Some(&ldc_disp_a),
                true,
            ),
            UiPublishVerdict::Publish {
                clear_loading: true
            }
        );

        // 同时 CDK 批次 C 不受 LDC 强刷影响，依然正常通过；即使同批内一条轮换 r1->r2（revoke_epoch 不变）另一条仍可 Publish
        assert_eq!(
            hub.verify_ui_publish(
                &EcoRequestOwnership {
                    expected_site: ctx_c.active_site,
                    expected_site_switch_gen: ctx_c.site_switch_gen,
                    expected_uid: Some(7),
                    expected_session_epoch: ctx_c.session_epoch,
                    service: PersistedEcoService::Cdk,
                    expected_req_gen: cdk_gen_c,
                    loading_token: cdk_load_c,
                },
                None,
                true,
            ),
            UiPublishVerdict::Publish {
                clear_loading: true
            }
        );

        // 同 UID 重新登录推进 session_epoch -> 拦截旧会话持有的 token_b 与旧门禁
        let tok_b = EcoRequestAuthorityToken {
            expected_site: ctx_b.active_site,
            expected_site_switch_gen: ctx_b.site_switch_gen,
            expected_uid: 7,
            expected_session_epoch: ctx_b.session_epoch,
            service: PersistedEcoService::Credit,
            expected_req_gen: ldc_gen_b,
            expected_slot_instance_id: ldc_disp_a.slot_instance_id.clone(),
            expected_revision: 1,
            expected_revoke_epoch: ldc_disp_a.revoke_or_reset_epoch,
            loading_token: ldc_load_b,
        };
        let gate_old = hub.build_persistent_webview_gate(
            PersistedEcoService::Credit,
            &ldc_disp_a,
            ctx_b,
            vec!["credit.linux.do".into()],
        );
        assert!(gate_old.is_authority_valid());

        let (ctx_relogin, waiters) =
            hub.on_main_session_changed(ForumSite::LinuxDo, 1, Some(7));
        assert!(waiters.is_empty());
        assert!(ctx_relogin.session_epoch > ctx_b.session_epoch);
        assert!(!gate_old.is_authority_valid());
        assert!(!hub.is_backend_side_effect_authorized(&tok_b));
    }
}
