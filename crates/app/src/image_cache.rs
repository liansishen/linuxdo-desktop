//! 有界 GPUI 解码位图缓存与安全两帧图集退役调度器。

use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
    time::{Duration, Instant},
};

use gpui_kit::{
    App, AppContext as _, Entity, ImageCache, ImageCacheError, ImageCacheItem, ImageId,
    RenderImage, Resource, WeakEntity, Window, hash,
};

/// 正常前后台阅读期允许持有的已解码 RGBA/BGRA 像素内存上限：96 MiB。
pub(crate) const DEFAULT_IMAGE_CACHE_MAX_BYTES: usize = 96 * 1024 * 1024;
/// 主窗口隐藏进系统托盘后的像素内存预算上限：24 MiB。
pub(crate) const TRAY_IMAGE_CACHE_MAX_BYTES: usize = 24 * 1024 * 1024;
/// 解码位图缓存最大总条目数（含在途与失败项）。
pub(crate) const MAX_CACHED_IMAGE_ENTRIES: usize = 512;
/// 失败条目最大缓存数量。
pub(crate) const MAX_FAILED_IMAGE_ENTRIES: usize = 128;
/// 允许并行保留的最大在途图像解码数。
pub(crate) const MAX_IN_FLIGHT_IMAGE_LOADS: usize = 64;
/// 失败条目 TTL：过期后允许再次发起加载。
pub(crate) const FAILED_IMAGE_TTL: Duration = Duration::from_secs(30);
/// 闲置冷图回收阈值：当已用解码字节超过上限一半且久未访问时回收。
pub(crate) const IDLE_IMAGE_EVICT_AGE: Duration = Duration::from_secs(300);
/// 送入 GPU 图集前的最终物理安全边长上限（低于 DirectXAtlas 16384 硬件上限）。
pub(crate) const MAX_SAFE_GPU_ATLAS_DIM: i32 = 12_288;

/// 校验 `RenderImage` 所有帧尺寸均处于 GPU 图集可安全分配范围内。
pub(crate) fn validate_render_image_for_gpu_atlas(img: &RenderImage) -> Result<(), String> {
    for frame_idx in 0..img.frame_count() {
        let sz = img.size(frame_idx);
        if sz.width.0 > MAX_SAFE_GPU_ATLAS_DIM || sz.height.0 > MAX_SAFE_GPU_ATLAS_DIM {
            return Err(format!(
                "解码位图第 {frame_idx} 帧尺寸 ({}x{}) 超过 GPU 图集安全上限 ({MAX_SAFE_GPU_ATLAS_DIM})",
                sz.width.0, sz.height.0
            ));
        }
    }
    Ok(())
}

/// 将超限的解码位图拦截为 `ImageCacheError`，防止其进入 DirectXAtlas 触发每帧纹理泄漏。
fn guard_loaded_render_image(
    result: Option<Result<Arc<RenderImage>, ImageCacheError>>,
    url: Option<&str>,
    log_on_reject: bool,
) -> Option<Result<Arc<RenderImage>, ImageCacheError>> {
    match result {
        Some(Ok(img)) => {
            if let Err(reason) = validate_render_image_for_gpu_atlas(&img) {
                if log_on_reject {
                    tracing::warn!(
                        url = url.unwrap_or("<non-uri>"),
                        reason = %reason,
                        "拦截超 GPU 图集安全上限的解码位图，阻止触发显存泄漏"
                    );
                }
                Some(Err(ImageCacheError::from(anyhow::anyhow!("{reason}"))))
            } else {
                Some(Ok(img))
            }
        }
        other => other,
    }
}

/// 精确累加 `RenderImage` 所有帧的 decoded RGBA/BGRA 像素字节数（防溢出）。
pub(crate) fn estimate_render_image_bytes(img: &RenderImage) -> usize {
    let mut total = 0usize;
    for frame_idx in 0..img.frame_count() {
        let frame_bytes = img
            .as_bytes(frame_idx)
            .map(|bytes| bytes.len())
            .unwrap_or_else(|| {
                let sz = img.size(frame_idx);
                let w = usize::try_from(sz.width.0.max(0)).unwrap_or(0);
                let h = usize::try_from(sz.height.0.max(0)).unwrap_or(0);
                w.saturating_mul(h).saturating_mul(4)
            });
        total = total.saturating_add(frame_bytes);
    }
    total
}

/// 缓存槽位生命周期状态（单一账本数据源）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CacheSlotState {
    InFlight,
    Decoded { image_id: ImageId, bytes: usize },
    Failed { failed_at: Instant },
}

#[derive(Debug, Clone)]
pub(crate) struct CacheEntryMeta {
    pub url: Option<String>,
    pub context_epoch: u64,
    pub state: CacheSlotState,
    pub access_seq: u64,
    pub last_frame_gen: u64,
    pub last_touched_at: Instant,
}

/// 生成绑定 `context_epoch` 的隔离图像资源缓存键，避免切站/切号/路由变更跨代碰撞。
pub(crate) fn context_scoped_resource_key(context_epoch: u64, resource: &Resource) -> u64 {
    hash(&(context_epoch, resource))
}

/// 判定某缓存项是否处于当前帧或上一帧的活跃可见保护期内。
#[inline]
pub(crate) fn is_frame_protected(entry_frame_gen: u64, current_frame_gen: u64) -> bool {
    entry_frame_gen.saturating_add(1) >= current_frame_gen
}

/// 从待退役句柄集合中过滤掉仍被活跃条目引用的 `ImageId` 并按 `ImageId` 去重，确保绝不误删重新使用的图集 tile 或重复调用 `drop_image`。
pub(crate) fn filter_retirement_candidates(
    pending: Vec<Arc<RenderImage>>,
    alive_ids: &HashSet<ImageId>,
) -> Vec<Arc<RenderImage>> {
    let mut seen_drop_ids = HashSet::new();
    let mut safe_to_drop = Vec::new();
    for img in pending {
        if !alive_ids.contains(&img.id) && seen_drop_ids.insert(img.id) {
            safe_to_drop.push(img);
        }
    }
    safe_to_drop
}

/// 可独立进行无窗口单元测试的核心图片缓存状态与 LRU 预算账本。
#[derive(Debug)]
pub(crate) struct LruImageLedger {
    pub slots: HashMap<u64, CacheEntryMeta>,
    pub decoded_bytes: usize,
    pub decoded_count: usize,
    pub failed_count: usize,
    pub in_flight_count: usize,
    pub max_bytes: usize,
    pub max_entries: usize,
    pub max_failed_entries: usize,
    pub max_in_flight: usize,
    pub context_epoch: u64,
    pub current_frame_gen: u64,
    pub access_seq: u64,
    pub window_hidden: bool,
}

impl Default for LruImageLedger {
    fn default() -> Self {
        Self::with_limits(
            DEFAULT_IMAGE_CACHE_MAX_BYTES,
            MAX_CACHED_IMAGE_ENTRIES,
            MAX_FAILED_IMAGE_ENTRIES,
            MAX_IN_FLIGHT_IMAGE_LOADS,
        )
    }
}

impl LruImageLedger {
    pub(crate) fn with_limits(
        max_bytes: usize,
        max_entries: usize,
        max_failed_entries: usize,
        max_in_flight: usize,
    ) -> Self {
        Self {
            slots: HashMap::new(),
            decoded_bytes: 0,
            decoded_count: 0,
            failed_count: 0,
            in_flight_count: 0,
            max_bytes,
            max_entries,
            max_failed_entries,
            max_in_flight,
            context_epoch: 1,
            current_frame_gen: 1,
            access_seq: 0,
            window_hidden: false,
        }
    }

    /// 推进解码上下文世代并清除全部不属于新世代的槽位，返回 `(new_epoch, removed_keys)`。
    pub(crate) fn advance_context_epoch(&mut self) -> (u64, Vec<u64>) {
        self.context_epoch = self.context_epoch.wrapping_add(1).max(1);
        let target_epoch = self.context_epoch;
        let stale_keys: Vec<u64> = self
            .slots
            .iter()
            .filter_map(|(&k, meta)| (meta.context_epoch != target_epoch).then_some(k))
            .collect();
        for &key in &stale_keys {
            self.remove_slot(key);
        }
        (target_epoch, stale_keys)
    }

    fn next_access_seq(&mut self) -> u64 {
        self.access_seq = self.access_seq.wrapping_add(1).max(1);
        self.access_seq
    }

    fn add_state_count(&mut self, state: CacheSlotState) {
        match state {
            CacheSlotState::InFlight => self.in_flight_count += 1,
            CacheSlotState::Decoded { bytes, .. } => {
                self.decoded_count += 1;
                self.decoded_bytes = self.decoded_bytes.saturating_add(bytes);
            }
            CacheSlotState::Failed { .. } => self.failed_count += 1,
        }
    }

    fn sub_state_count(&mut self, state: CacheSlotState) {
        match state {
            CacheSlotState::InFlight => {
                self.in_flight_count = self.in_flight_count.saturating_sub(1);
            }
            CacheSlotState::Decoded { bytes, .. } => {
                self.decoded_count = self.decoded_count.saturating_sub(1);
                self.decoded_bytes = self.decoded_bytes.saturating_sub(bytes);
            }
            CacheSlotState::Failed { .. } => {
                self.failed_count = self.failed_count.saturating_sub(1);
            }
        }
    }

    pub(crate) fn begin_frame(&mut self) {
        self.current_frame_gen = self.current_frame_gen.wrapping_add(1).max(1);
    }

    pub(crate) fn insert_in_flight(&mut self, key: u64, url: Option<String>, now: Instant) {
        self.remove_slot(key);
        let seq = self.next_access_seq();
        let meta = CacheEntryMeta {
            url,
            context_epoch: self.context_epoch,
            state: CacheSlotState::InFlight,
            access_seq: seq,
            last_frame_gen: self.current_frame_gen,
            last_touched_at: now,
        };
        self.add_state_count(meta.state);
        self.slots.insert(key, meta);
    }

    pub(crate) fn touch_slot(&mut self, key: u64, now: Instant) {
        let seq = self.next_access_seq();
        let frame_gen = self.current_frame_gen;
        if let Some(meta) = self.slots.get_mut(&key) {
            meta.access_seq = seq;
            meta.last_frame_gen = frame_gen;
            meta.last_touched_at = now;
        }
    }

    pub(crate) fn set_slot_state(&mut self, key: u64, next_state: CacheSlotState) {
        let Some(old_state) = self.slots.get(&key).map(|m| m.state) else {
            return;
        };
        if old_state == next_state {
            return;
        }
        self.sub_state_count(old_state);
        self.add_state_count(next_state);
        if let Some(meta) = self.slots.get_mut(&key) {
            meta.state = next_state;
        }
    }

    pub(crate) fn remove_slot(&mut self, key: u64) -> Option<CacheEntryMeta> {
        let removed = self.slots.remove(&key)?;
        self.sub_state_count(removed.state);
        Some(removed)
    }

    pub(crate) fn expired_failed_keys(&self, now: Instant) -> Vec<u64> {
        self.slots
            .iter()
            .filter_map(|(&k, meta)| match meta.state {
                CacheSlotState::Failed { failed_at }
                    if now.saturating_duration_since(failed_at) >= FAILED_IMAGE_TTL =>
                {
                    Some(k)
                }
                _ => None,
            })
            .collect()
    }

    pub(crate) fn is_failed_expired(&self, key: u64, now: Instant) -> bool {
        matches!(
            self.slots.get(&key).map(|m| m.state),
            Some(CacheSlotState::Failed { failed_at })
                if now.saturating_duration_since(failed_at) >= FAILED_IMAGE_TTL
        )
    }

    fn pick_oldest_key<F>(&self, mut pred: F) -> Option<u64>
    where
        F: FnMut(&CacheEntryMeta) -> bool,
    {
        self.slots
            .iter()
            .filter(|(_, meta)| pred(meta))
            .min_by_key(|&(&k, meta)| (meta.access_seq, k))
            .map(|(&k, _)| k)
    }

    /// 针对在途任务过多且准备新添可见条目场景，淘汰最旧的非保护在途项以释放配额。
    pub(crate) fn evict_in_flight_for_room(&mut self, keep_slots: usize) -> Vec<u64> {
        let mut evicted = Vec::new();
        while self.in_flight_count >= self.max_in_flight.saturating_sub(keep_slots) {
            let cur_gen = self.current_frame_gen;
            let Some(victim) = self.pick_oldest_key(|meta| {
                matches!(meta.state, CacheSlotState::InFlight)
                    && !is_frame_protected(meta.last_frame_gen, cur_gen)
            }) else {
                break;
            };
            self.remove_slot(victim);
            evicted.push(victim);
        }
        evicted
    }

    /// 按失败 TTL、失败上限、在途上限、像素字节上限与条目上限裁剪，返回被移除的 `key` 列表。
    pub(crate) fn enforce_budgets(
        &mut self,
        respect_recent_frame_guard: bool,
        now: Instant,
    ) -> Vec<u64> {
        let mut removed = Vec::new();
        let cur_gen = self.current_frame_gen;

        for key in self.expired_failed_keys(now) {
            if self.remove_slot(key).is_some() {
                removed.push(key);
            }
        }

        while self.failed_count > self.max_failed_entries {
            let Some(victim) = self.pick_oldest_key(|meta| {
                matches!(meta.state, CacheSlotState::Failed { .. })
                    && (!respect_recent_frame_guard
                        || !is_frame_protected(meta.last_frame_gen, cur_gen))
            }) else {
                break;
            };
            self.remove_slot(victim);
            removed.push(victim);
        }

        while self.in_flight_count > self.max_in_flight {
            let Some(victim) = self.pick_oldest_key(|meta| {
                matches!(meta.state, CacheSlotState::InFlight)
                    && (!respect_recent_frame_guard
                        || !is_frame_protected(meta.last_frame_gen, cur_gen))
            }) else {
                break;
            };
            self.remove_slot(victim);
            removed.push(victim);
        }

        while self.slots.len() > self.max_entries {
            let victim = self
                .pick_oldest_key(|meta| {
                    matches!(meta.state, CacheSlotState::Failed { .. })
                        && (!respect_recent_frame_guard
                            || !is_frame_protected(meta.last_frame_gen, cur_gen))
                })
                .or_else(|| {
                    self.pick_oldest_key(|meta| {
                        matches!(meta.state, CacheSlotState::Decoded { .. })
                            && (!respect_recent_frame_guard
                                || !is_frame_protected(meta.last_frame_gen, cur_gen))
                    })
                })
                .or_else(|| {
                    self.pick_oldest_key(|meta| {
                        !respect_recent_frame_guard
                            || !is_frame_protected(meta.last_frame_gen, cur_gen)
                    })
                });
            let Some(victim_key) = victim else {
                break;
            };
            self.remove_slot(victim_key);
            removed.push(victim_key);
        }

        while self.decoded_bytes > self.max_bytes {
            let Some(victim) = self.pick_oldest_key(|meta| {
                matches!(meta.state, CacheSlotState::Decoded { .. })
                    && (!respect_recent_frame_guard
                        || !is_frame_protected(meta.last_frame_gen, cur_gen))
            }) else {
                break;
            };
            self.remove_slot(victim);
            removed.push(victim);
        }

        removed
    }

    /// 定期后台回收：若解码内存仍超上限一半，裁剪长期未触达的非保护冷图直到回落至半预算以内。
    pub(crate) fn evict_idle(&mut self, idle_age: Duration, now: Instant) -> Vec<u64> {
        let mut removed = self.enforce_budgets(true, now);
        let half_budget = self.max_bytes / 2;
        let cur_gen = self.current_frame_gen;
        while self.decoded_bytes > half_budget {
            let Some(victim) = self.pick_oldest_key(|meta| {
                matches!(meta.state, CacheSlotState::Decoded { .. })
                    && !is_frame_protected(meta.last_frame_gen, cur_gen)
                    && now.saturating_duration_since(meta.last_touched_at) >= idle_age
            }) else {
                break;
            };
            self.remove_slot(victim);
            removed.push(victim);
        }
        removed
    }

    pub(crate) fn remove_by_url_predicate(&mut self, mut pred: impl FnMut(&str) -> bool) -> Vec<u64> {
        let keys: Vec<u64> = self
            .slots
            .iter()
            .filter(|(_, meta)| meta.url.as_deref().is_some_and(&mut pred))
            .map(|(&k, _)| k)
            .collect();
        for &key in &keys {
            self.remove_slot(key);
        }
        keys
    }

    /// 精确清理磁盘上报已移除来源 URL 对应的内存贴图槽位（自动剥离 `"pub:v1:"` 命名空间前缀）。
    pub(crate) fn remove_by_source_urls(&mut self, removed_urls: &[String]) -> Vec<u64> {
        let targets: HashSet<&str> = removed_urls
            .iter()
            .map(|u| linuxdo_media::strip_public_cache_namespace(u.as_str()))
            .filter(|u| !u.is_empty())
            .collect();
        if targets.is_empty() {
            return Vec::new();
        }
        self.remove_by_url_predicate(|url| {
            targets.contains(linuxdo_media::strip_public_cache_namespace(url))
        })
    }

    /// 清理台账中句柄已缺失的孤儿 `InFlight` 槽位，避免永远滞留占用在途计数。
    pub(crate) fn prune_orphan_in_flight<F>(&mut self, mut has_handle: F) -> Vec<u64>
    where
        F: FnMut(u64) -> bool,
    {
        let orphan_keys: Vec<u64> = self
            .slots
            .iter()
            .filter(|&(&k, meta)| matches!(meta.state, CacheSlotState::InFlight) && !has_handle(k))
            .map(|(&k, _)| k)
            .collect();
        for &k in &orphan_keys {
            self.remove_slot(k);
        }
        orphan_keys
    }

    pub(crate) fn alive_image_ids(&self) -> HashSet<ImageId> {
        self.slots
            .values()
            .filter_map(|meta| match meta.state {
                CacheSlotState::Decoded { image_id, .. } => Some(image_id),
                _ => None,
            })
            .collect()
    }

    pub(crate) fn clear_all(&mut self) -> Vec<u64> {
        let keys: Vec<u64> = self.slots.keys().copied().collect();
        self.slots.clear();
        self.decoded_bytes = 0;
        self.decoded_count = 0;
        self.failed_count = 0;
        self.in_flight_count = 0;
        keys
    }
}

struct SlotHandles {
    item: ImageCacheItem,
    decoded: Option<Arc<RenderImage>>,
    context_epoch: u64,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[allow(dead_code)]
pub(crate) struct LruImageCacheStats {
    pub total_entries: usize,
    pub decoded_count: usize,
    pub in_flight_count: usize,
    pub failed_count: usize,
    pub decoded_bytes: usize,
    pub max_bytes: usize,
    pub pending_drop_count: usize,
}

/// 绑定窗口渲染生命周期的自定义有界 LRU 解码图片缓存（支持双帧安全图集退役与托盘预算收缩）。
pub(crate) struct LruImageCache {
    ledger: LruImageLedger,
    handles: HashMap<u64, SlotHandles>,
    stage_pending_drops: Vec<Arc<RenderImage>>,
    ready_to_drop: Vec<Arc<RenderImage>>,
    retirement_scheduled: bool,
    self_weak: WeakEntity<Self>,
}

impl LruImageCache {
    pub(crate) fn new(cx: &mut App) -> Entity<Self> {
        let entity = cx.new(|cx| Self {
            ledger: LruImageLedger::default(),
            handles: HashMap::new(),
            stage_pending_drops: Vec::new(),
            ready_to_drop: Vec::new(),
            retirement_scheduled: false,
            self_weak: cx.weak_entity(),
        });
        cx.observe_release(&entity, |cache, cx| {
            cache.drop_all_on_release(cx);
        })
        .detach();
        entity
    }

    #[allow(dead_code)]
    pub(crate) fn stats(&self) -> LruImageCacheStats {
        LruImageCacheStats {
            total_entries: self.ledger.slots.len(),
            decoded_count: self.ledger.decoded_count,
            in_flight_count: self.ledger.in_flight_count,
            failed_count: self.ledger.failed_count,
            decoded_bytes: self.ledger.decoded_bytes,
            max_bytes: self.ledger.max_bytes,
            pending_drop_count: self.stage_pending_drops.len() + self.ready_to_drop.len(),
        }
    }

    #[allow(dead_code)]
    pub(crate) fn context_epoch(&self) -> u64 {
        self.ledger.context_epoch
    }

    /// 推进解码上下文世代（切站、切号或路由刷新时调用），淘汰旧世代解码并安全退役纹理。
    #[allow(dead_code)]
    pub(crate) fn advance_context_epoch(&mut self, window: Option<&mut Window>, cx: &mut App) -> u64 {
        let (next_epoch, removed_keys) = self.ledger.advance_context_epoch();
        self.collect_evicted_handles(removed_keys);
        let stale_handle_keys: Vec<u64> = self
            .handles
            .iter()
            .filter_map(|(&k, h)| (h.context_epoch != next_epoch).then_some(k))
            .collect();
        self.collect_evicted_handles(stale_handle_keys);
        self.finish_retirement(window, cx);
        next_epoch
    }

    /// 每次根视图开始渲染前推进帧代次，保护当前可见图不被淘汰。
    pub(crate) fn begin_render_frame(&mut self, window: &mut Window) {
        self.ledger.begin_frame();
        if !self.ledger.window_hidden
            && !self.retirement_scheduled
            && (!self.stage_pending_drops.is_empty() || !self.ready_to_drop.is_empty())
        {
            self.schedule_retirement_if_needed(Some(window));
        }
    }

    fn collect_evicted_handles(&mut self, removed_keys: Vec<u64>) {
        for key in removed_keys {
            if let Some(mut slot) = self.handles.remove(&key)
                && let Some(img) = slot.decoded.take()
            {
                self.stage_pending_drops.push(img);
            }
        }
    }

    fn reconcile_in_flight(&mut self, now: Instant) {
        let handles = &self.handles;
        let _pruned = self
            .ledger
            .prune_orphan_in_flight(|k| handles.contains_key(&k));
        let active_epoch = self.ledger.context_epoch;
        let in_flight_keys: Vec<u64> = self
            .ledger
            .slots
            .iter()
            .filter_map(|(&k, meta)| matches!(meta.state, CacheSlotState::InFlight).then_some(k))
            .collect();
        for key in in_flight_keys {
            let Some(slot) = self.handles.get(&key) else {
                self.ledger.remove_slot(key);
                continue;
            };
            let slot_epoch = slot.context_epoch;
            let res = slot.item.get();
            if slot_epoch != active_epoch {
                if let Some(Ok(img)) = res {
                    self.stage_pending_drops.push(img);
                }
                self.ledger.remove_slot(key);
                self.collect_evicted_handles(vec![key]);
                continue;
            }
            match res {
                Some(Ok(img)) => {
                    if let Err(reason) = validate_render_image_for_gpu_atlas(&img) {
                        let url = self
                            .ledger
                            .slots
                            .get(&key)
                            .and_then(|m| m.url.as_deref());
                        tracing::warn!(
                            url = url.unwrap_or("<non-uri>"),
                            reason = %reason,
                            "在途解码完成但位图超出 GPU 图集安全上限，已标记失败并丢弃"
                        );
                        if let Some(slot) = self.handles.get_mut(&key) {
                            slot.decoded = None;
                        }
                        self.ledger
                            .set_slot_state(key, CacheSlotState::Failed { failed_at: now });
                    } else {
                        let bytes = estimate_render_image_bytes(&img);
                        let id = img.id;
                        if let Some(slot) = self.handles.get_mut(&key) {
                            slot.decoded = Some(img);
                        }
                        self.ledger
                            .set_slot_state(key, CacheSlotState::Decoded { image_id: id, bytes });
                    }
                }
                Some(Err(_)) => {
                    if let Some(slot) = self.handles.get_mut(&key) {
                        slot.decoded = None;
                    }
                    self.ledger
                        .set_slot_state(key, CacheSlotState::Failed { failed_at: now });
                }
                None => {}
            }
        }
    }

    fn sync_loaded_result(
        &mut self,
        key: u64,
        result: &Option<Result<Arc<RenderImage>, ImageCacheError>>,
        now: Instant,
    ) {
        let active_epoch = self.ledger.context_epoch;
        let slot_epoch = self.handles.get(&key).map(|s| s.context_epoch);
        if slot_epoch != Some(active_epoch) {
            if let Some(Ok(img)) = result {
                self.stage_pending_drops.push(Arc::clone(img));
            }
            self.ledger.remove_slot(key);
            self.collect_evicted_handles(vec![key]);
            return;
        }
        match result {
            Some(Ok(img)) => {
                let target_id = img.id;
                let already_same = matches!(
                    self.ledger.slots.get(&key).map(|m| m.state),
                    Some(CacheSlotState::Decoded { image_id, .. }) if image_id == target_id
                );
                if !already_same {
                    let bytes = estimate_render_image_bytes(img);
                    if let Some(slot) = self.handles.get_mut(&key)
                        && let Some(old_img) = slot.decoded.replace(Arc::clone(img))
                        && old_img.id != target_id
                    {
                        self.stage_pending_drops.push(old_img);
                    }
                    self.ledger.set_slot_state(
                        key,
                        CacheSlotState::Decoded {
                            image_id: target_id,
                            bytes,
                        },
                    );
                }
            }
            Some(Err(_)) => {
                if let Some(slot) = self.handles.get_mut(&key)
                    && let Some(old_img) = slot.decoded.take()
                {
                    self.stage_pending_drops.push(old_img);
                }
                if !matches!(
                    self.ledger.slots.get(&key).map(|m| m.state),
                    Some(CacheSlotState::Failed { .. })
                ) {
                    self.ledger
                        .set_slot_state(key, CacheSlotState::Failed { failed_at: now });
                }
            }
            None => {}
        }
    }

    fn flush_pending_drops_immediate(&mut self, mut window: Option<&mut Window>, cx: &mut App) {
        let mut combined = Vec::new();
        combined.append(&mut self.ready_to_drop);
        combined.append(&mut self.stage_pending_drops);
        if combined.is_empty() {
            return;
        }
        if let Some(win) = window.as_deref_mut() {
            win.refresh();
        }
        let alive = self.ledger.alive_image_ids();
        for img in filter_retirement_candidates(combined, &alive) {
            cx.drop_image(img, window.as_deref_mut());
        }
    }

    fn schedule_retirement_if_needed(&mut self, window: Option<&mut Window>) {
        if self.ledger.window_hidden
            || self.retirement_scheduled
            || (self.stage_pending_drops.is_empty() && self.ready_to_drop.is_empty())
        {
            return;
        }
        let Some(win) = window else {
            return;
        };
        self.retirement_scheduled = true;
        let weak = self.self_weak.clone();
        win.on_next_frame(move |window, cx| {
            let _ = weak.update(cx, |cache, cx| {
                cache.on_retirement_frame(window, cx);
            });
        });
    }

    fn on_retirement_frame(&mut self, window: &mut Window, cx: &mut App) {
        self.retirement_scheduled = false;
        if !self.ready_to_drop.is_empty() {
            let ready = std::mem::take(&mut self.ready_to_drop);
            let alive = self.ledger.alive_image_ids();
            for img in filter_retirement_candidates(ready, &alive) {
                cx.drop_image(img, Some(window));
            }
        }
        if !self.stage_pending_drops.is_empty() {
            self.ready_to_drop.append(&mut self.stage_pending_drops);
            if self.ledger.window_hidden {
                self.flush_pending_drops_immediate(Some(window), cx);
            } else {
                window.refresh();
                self.schedule_retirement_if_needed(Some(window));
            }
        }
    }

    fn finish_retirement(&mut self, window: Option<&mut Window>, cx: &mut App) {
        if self.ledger.window_hidden || window.is_none() {
            self.flush_pending_drops_immediate(window, cx);
        } else {
            self.schedule_retirement_if_needed(window);
        }
    }

    /// 显式退役单个独立 `RenderImage`（例如灯箱旋转产生并替换出的旧纹理）。
    pub(crate) fn retire_render_image(
        &mut self,
        img: Arc<RenderImage>,
        window: Option<&mut Window>,
        cx: &mut App,
    ) {
        self.stage_pending_drops.push(img);
        self.finish_retirement(window, cx);
    }

    pub(crate) fn clear_all(&mut self, window: Option<&mut Window>, cx: &mut App) {
        let removed_keys = self.ledger.clear_all();
        self.collect_evicted_handles(removed_keys);
        self.finish_retirement(window, cx);
    }

    pub(crate) fn clear_by_url_predicate(
        &mut self,
        pred: impl FnMut(&str) -> bool,
        window: Option<&mut Window>,
        cx: &mut App,
    ) {
        let removed_keys = self.ledger.remove_by_url_predicate(pred);
        self.collect_evicted_handles(removed_keys);
        self.finish_retirement(window, cx);
    }

    pub(crate) fn clear_by_source_urls(
        &mut self,
        removed_urls: &[String],
        window: Option<&mut Window>,
        cx: &mut App,
    ) {
        let removed_keys = self.ledger.remove_by_source_urls(removed_urls);
        self.collect_evicted_handles(removed_keys);
        self.finish_retirement(window, cx);
    }

    /// 窗口隐藏至系统托盘后收缩像素预算，并立即释放已淘汰贴图，防止闲置期间无后续重绘导致图集长期驻留。
    pub(crate) fn enter_tray_hidden_mode(
        &mut self,
        mut window: Option<&mut Window>,
        cx: &mut App,
    ) {
        let now = Instant::now();
        self.ledger.window_hidden = true;
        self.ledger.max_bytes = TRAY_IMAGE_CACHE_MAX_BYTES;
        self.reconcile_in_flight(now);
        let removed = self.ledger.enforce_budgets(false, now);
        self.collect_evicted_handles(removed);
        if let Some(win) = window.as_deref_mut() {
            win.refresh();
        }
        self.flush_pending_drops_immediate(window, cx);
    }

    /// 主窗口从托盘恢复显示时恢复默认像素预算并触发整窗视图失效重绘。
    pub(crate) fn leave_tray_hidden_mode(&mut self, window: Option<&mut Window>) {
        self.ledger.window_hidden = false;
        self.ledger.max_bytes = DEFAULT_IMAGE_CACHE_MAX_BYTES;
        if let Some(win) = window {
            win.refresh();
        }
    }

    /// 定期回收：结算已完成的后台解码计费，清理超时失败项并按闲置时间回收冷图。
    pub(crate) fn sweep_idle(&mut self, window: Option<&mut Window>, cx: &mut App) {
        let now = Instant::now();
        self.reconcile_in_flight(now);
        let removed = self.ledger.evict_idle(IDLE_IMAGE_EVICT_AGE, now);
        self.collect_evicted_handles(removed);
        self.finish_retirement(window, cx);
    }

    fn drop_all_on_release(&mut self, cx: &mut App) {
        let removed_keys = self.ledger.clear_all();
        self.collect_evicted_handles(removed_keys);
        let mut combined = Vec::new();
        combined.append(&mut self.ready_to_drop);
        combined.append(&mut self.stage_pending_drops);
        self.retirement_scheduled = false;
        let empty_alive = HashSet::new();
        for img in filter_retirement_candidates(combined, &empty_alive) {
            cx.drop_image(img, None);
        }
    }
}

impl ImageCache for LruImageCache {
    fn load(
        &mut self,
        resource: &Resource,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<Result<Arc<RenderImage>, ImageCacheError>> {
        let now = Instant::now();
        let active_epoch = self.ledger.context_epoch;
        let key = context_scoped_resource_key(active_epoch, resource);
        let url = match resource {
            Resource::Uri(uri) => Some(uri.as_ref().to_string()),
            _ => None,
        };

        if self.ledger.is_failed_expired(key, now) {
            let removed = self.ledger.remove_slot(key).is_some();
            if removed {
                self.collect_evicted_handles(vec![key]);
            }
        }

        if self.ledger.slots.contains_key(&key) {
            self.ledger.touch_slot(key, now);
            let already_failed = matches!(
                self.ledger.slots.get(&key).map(|m| m.state),
                Some(CacheSlotState::Failed { .. })
            );
            let raw_result = self
                .handles
                .get(&key)
                .and_then(|slot| slot.item.use_image(window));
            let result = guard_loaded_render_image(raw_result, url.as_deref(), !already_failed);
            self.sync_loaded_result(key, &result, now);
            let removed = self.ledger.enforce_budgets(true, now);
            self.collect_evicted_handles(removed);
            self.schedule_retirement_if_needed(Some(window));
            return result;
        }

        // 先结算此前已在后台完成解码的在途项，释放真实名额与准确计费
        self.reconcile_in_flight(now);
        let in_flight_evicted = self.ledger.evict_in_flight_for_room(1);
        self.collect_evicted_handles(in_flight_evicted);

        let item = ImageCacheItem::new(resource, cx);
        let raw_result = item.use_image(window);
        let result = guard_loaded_render_image(raw_result, url.as_deref(), true);
        self.handles.insert(
            key,
            SlotHandles {
                item,
                decoded: None,
                context_epoch: active_epoch,
            },
        );
        self.ledger.insert_in_flight(key, url, now);
        self.sync_loaded_result(key, &result, now);

        let removed = self.ledger.enforce_budgets(true, now);
        self.collect_evicted_handles(removed);
        self.schedule_retirement_if_needed(Some(window));
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{Frame, ImageBuffer, Rgba};

    fn make_test_render_image(width: u32, height: u32, frames: usize) -> Arc<RenderImage> {
        let frame = Frame::new(ImageBuffer::from_pixel(width, height, Rgba([1, 2, 3, 255])));
        let list: Vec<Frame> = (0..frames).map(|_| frame.clone()).collect();
        Arc::new(RenderImage::new(list))
    }

    #[test]
    fn estimates_static_and_animated_render_image_bytes_accurately() {
        let single = make_test_render_image(10, 20, 1);
        assert_eq!(estimate_render_image_bytes(&single), 10 * 20 * 4);

        let animated = make_test_render_image(8, 5, 4);
        assert_eq!(estimate_render_image_bytes(&animated), 8 * 5 * 4 * 4);

        let empty = make_test_render_image(10, 10, 0);
        assert_eq!(estimate_render_image_bytes(&empty), 0);
    }

    #[test]
    fn lru_ledger_enforces_byte_budget_with_dual_frame_protection() {
        let t0 = Instant::now();
        // 预算仅容得下约 200 字节，同时开启双帧保护
        let mut ledger = LruImageLedger::with_limits(220, 16, 8, 8);

        // Frame 1: 插入两张 100B 冷图
        ledger.current_frame_gen = 1;
        ledger.insert_in_flight(1, Some("https://linux.do/a.png".into()), t0);
        ledger.set_slot_state(
            1,
            CacheSlotState::Decoded {
                image_id: ImageId(1),
                bytes: 100,
            },
        );
        ledger.insert_in_flight(2, Some("https://linux.do/b.png".into()), t0);
        ledger.set_slot_state(
            2,
            CacheSlotState::Decoded {
                image_id: ImageId(2),
                bytes: 100,
            },
        );
        assert_eq!(ledger.enforce_budgets(true, t0), Vec::<u64>::new());
        assert_eq!(ledger.decoded_bytes, 200);

        // Frame 2: 激活图 3（100B），此时 Frame 1 图仍属“上一帧（n-1）”受双帧保护，允许短暂超额至 300B
        ledger.current_frame_gen = 2;
        ledger.insert_in_flight(3, Some("https://linux.do/c.png".into()), t0);
        ledger.set_slot_state(
            3,
            CacheSlotState::Decoded {
                image_id: ImageId(3),
                bytes: 100,
            },
        );
        assert_eq!(ledger.enforce_budgets(true, t0), Vec::<u64>::new());
        assert_eq!(ledger.decoded_bytes, 300);

        // Frame 3: 先访问续期图 1，使其变为 Frame 3，于是唯一不受双帧保护的仅剩 Frame 1 的图 2
        ledger.current_frame_gen = 3;
        ledger.touch_slot(1, t0);
        let evicted = ledger.enforce_budgets(true, t0);
        assert_eq!(evicted, vec![2]);
        assert!(ledger.slots.contains_key(&1));
        assert!(ledger.slots.contains_key(&3));
        assert_eq!(ledger.decoded_bytes, 200);

        // 托盘模式下取消双帧保护并收缩到 90B，所有超预算已解码图可被立即淘汰
        ledger.window_hidden = true;
        ledger.max_bytes = 90;
        let tray_evicted = ledger.enforce_budgets(false, t0);
        assert_eq!(tray_evicted.len(), 2);
        assert_eq!(ledger.decoded_bytes, 0);
    }

    #[test]
    fn failed_ttl_predicate_cleanup_and_idle_eviction_work_as_expected() {
        let t0 = Instant::now();
        let mut ledger = LruImageLedger::with_limits(200, 16, 4, 8);

        // 失败条目 TTL：未过期前保留，过期后清除
        ledger.current_frame_gen = 5;
        ledger.insert_in_flight(10, Some("https://linux.do/err.png".into()), t0);
        ledger.set_slot_state(10, CacheSlotState::Failed { failed_at: t0 });
        assert!(!ledger.is_failed_expired(10, t0 + Duration::from_secs(10)));
        assert!(ledger.is_failed_expired(10, t0 + FAILED_IMAGE_TTL));

        // 解码冷图：120B > 200 / 2，超过闲置阈值且跨帧后应被 evict_idle 回收；而头像与帖子图分开清理
        ledger.current_frame_gen = 1;
        ledger.insert_in_flight(
            20,
            Some("https://linux.do/user_avatar/linux.do/u/96/1.png".into()),
            t0,
        );
        ledger.set_slot_state(
            20,
            CacheSlotState::Decoded {
                image_id: ImageId(20),
                bytes: 60,
            },
        );
        ledger.insert_in_flight(
            30,
            Some("https://linux.do/uploads/default/original/1X/post.png".into()),
            t0,
        );
        ledger.set_slot_state(
            30,
            CacheSlotState::Decoded {
                image_id: ImageId(30),
                bytes: 120,
            },
        );

        let mut pred_removed = ledger.remove_by_url_predicate(|u| !u.contains("/user_avatar/"));
        pred_removed.sort_unstable();
        assert_eq!(pred_removed, vec![10, 30]);
        assert!(ledger.slots.contains_key(&20));
        assert_eq!(ledger.decoded_bytes, 60);

        // 再放一个过期失败项与占 80B 的冷帖子图 -> 60 + 80 = 140 > half(100)
        ledger.insert_in_flight(11, Some("https://linux.do/err2.png".into()), t0);
        ledger.set_slot_state(11, CacheSlotState::Failed { failed_at: t0 });
        ledger.insert_in_flight(
            31,
            Some("https://linux.do/uploads/default/original/1X/cold.png".into()),
            t0,
        );
        ledger.set_slot_state(
            31,
            CacheSlotState::Decoded {
                image_id: ImageId(31),
                bytes: 80,
            },
        );
        ledger.current_frame_gen = 10;
        let idle_removed = ledger.evict_idle(IDLE_IMAGE_EVICT_AGE, t0 + IDLE_IMAGE_EVICT_AGE);
        assert!(idle_removed.contains(&11));
        assert!(idle_removed.contains(&20));
        assert!(ledger.decoded_bytes <= 100);
    }

    #[test]
    fn retirement_filter_dedups_and_spares_alive_image_ids() {
        let img_a = make_test_render_image(2, 2, 1);
        let img_a_dup = Arc::clone(&img_a);
        let img_b = make_test_render_image(2, 2, 1);
        let mut alive = HashSet::new();
        alive.insert(img_b.id);

        let filtered = filter_retirement_candidates(vec![img_a.clone(), img_a_dup, img_b], &alive);
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0].id, img_a.id);
    }

    #[test]
    fn lru_ledger_context_epoch_isolation_evicts_stale_slots_and_separates_keys() {
        let t0 = Instant::now();
        let res = Resource::Uri("https://cdn.linux.do/avatar.png".into());
        let k1 = context_scoped_resource_key(1, &res);
        let k2 = context_scoped_resource_key(2, &res);
        assert_ne!(k1, k2);

        let mut ledger = LruImageLedger::with_limits(1024, 16, 8, 8);
        assert_eq!(ledger.context_epoch, 1);
        ledger.insert_in_flight(k1, Some("https://cdn.linux.do/avatar.png".into()), t0);
        ledger.set_slot_state(
            k1,
            CacheSlotState::Decoded {
                image_id: ImageId(101),
                bytes: 256,
            },
        );
        assert_eq!(ledger.decoded_count, 1);
        assert_eq!(ledger.decoded_bytes, 256);

        let (next_epoch, removed) = ledger.advance_context_epoch();
        assert_eq!(next_epoch, 2);
        assert_eq!(removed, vec![k1]);
        assert!(ledger.slots.is_empty());
        assert_eq!(ledger.decoded_count, 0);
        assert_eq!(ledger.decoded_bytes, 0);
    }

    #[test]
    fn orphan_in_flight_prune_and_pub_v1_source_url_clear_remove_only_a_preserving_b() {
        let t0 = Instant::now();
        let mut ledger = LruImageLedger::with_limits(4096, 16, 8, 8);
        ledger.insert_in_flight(10, Some("https://cdn.linux.do/a.png".into()), t0);
        ledger.set_slot_state(
            10,
            CacheSlotState::Decoded {
                image_id: ImageId(10),
                bytes: 64,
            },
        );
        ledger.insert_in_flight(20, Some("https://cdn.linux.do/b.png".into()), t0);
        ledger.set_slot_state(
            20,
            CacheSlotState::Decoded {
                image_id: ImageId(20),
                bytes: 64,
            },
        );
        // 孤儿 in-flight 句柄缺失（k=30）与保留在途句柄（k=40）
        ledger.insert_in_flight(30, Some("https://cdn.linux.do/orphan.png".into()), t0);
        ledger.insert_in_flight(40, Some("https://cdn.linux.do/live_inflight.png".into()), t0);
        assert_eq!(ledger.in_flight_count, 2);

        let live_handles: HashSet<u64> = [10, 20, 40].into_iter().collect();
        let pruned = ledger.prune_orphan_in_flight(|k| live_handles.contains(&k));
        assert_eq!(pruned, vec![30]);
        assert!(!ledger.slots.contains_key(&30));
        assert!(ledger.slots.contains_key(&40));
        assert_eq!(ledger.in_flight_count, 1);

        // 传入带 pub:v1: 前缀的 A URL，精准清 A 并完整保留 B
        let removed_a = ledger.remove_by_source_urls(&["pub:v1:https://cdn.linux.do/a.png".into()]);
        assert_eq!(removed_a, vec![10]);
        assert!(!ledger.slots.contains_key(&10));
        assert!(ledger.slots.contains_key(&20));
        assert_eq!(ledger.decoded_count, 1);
    }

    #[test]
    fn validate_render_image_for_gpu_atlas_blocks_oversized_frames() {
        let normal = make_test_render_image(64, 64, 1);
        assert!(validate_render_image_for_gpu_atlas(&normal).is_ok());

        let oversized_single = make_test_render_image(1, (MAX_SAFE_GPU_ATLAS_DIM + 1) as u32, 1);
        assert!(validate_render_image_for_gpu_atlas(&oversized_single).is_err());

        let small_frame = Frame::new(ImageBuffer::from_pixel(16, 16, Rgba([1, 2, 3, 255])));
        let wide_frame = Frame::new(ImageBuffer::from_pixel(
            (MAX_SAFE_GPU_ATLAS_DIM + 1) as u32,
            1,
            Rgba([4, 5, 6, 255]),
        ));
        let oversized_anim = Arc::new(RenderImage::new(vec![small_frame, wide_frame]));
        assert!(validate_render_image_for_gpu_atlas(&oversized_anim).is_err());

        let guarded = guard_loaded_render_image(
            Some(Ok(oversized_single)),
            Some("https://example.com/tall.png"),
            false,
        );
        assert!(matches!(guarded, Some(Err(_))));
    }
}
