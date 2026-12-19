//! 话题导出为 Markdown / 自包含离线 HTML / 纯 Rust 原生 PDF 浮层弹窗与导出历史管理器。

use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use chrono::{DateTime, Local, TimeZone as _};
use gpui_kit::{
    AnyElement, ClipboardItem, Context, InteractiveElement as _, IntoElement,
    ParentElement as _, StatefulInteractiveElement as _, Styled,
    assets::IconName as LucideIcon,
    component::{Disableable as _, Icon, IconName, Sizable as _, StyledExt as _, button::{Button, ButtonVariants as _}, h_flex, v_flex},
    div, prelude::FluentBuilder as _, px, relative,
};
use linuxdo_core::{
    ForumSite,
    local_state::{
        ExportHistoryEntry, ExportHistoryFormat, ExportHistoryScope, ExportHistoryStatus,
        ExportHistoryTarget, now_epoch_secs,
    },
    paths::app_data_dir,
    shell::{atomic_write_file_same_dir, open_local_export_file, reveal_local_file},
};
use linuxdo_discourse::{DiscourseClient, DiscourseError, TopicPost};
use linuxdo_media::DiskMediaCache;
use linuxdo_richtext::{
    EmbeddedImageAsset, ExportPostInput, TopicExportFormat, TopicExportMeta, TopicExportOptions,
    TopicExportScope, collect_unresolved_markdown_upload_urls, extract_html_embeddable_image_urls,
    extract_pdf_embeddable_image_urls, render_single_post_markdown,
    render_single_post_markdown_with_uploads, render_topic_html,
    render_topic_markdown_with_uploads, render_topic_pdf, sanitize_export_filename,
};
use tokio::task::AbortHandle;
use tracing::warn;

use crate::{
    theme::ClaudePalette,
    views::{
        components::build_text_tooltip,
        detail::resolve_topic_op_username,
        tier3_tools::format_byte_size,
    },
    workspace::{WorkspaceView, load_or_fetch_image_bytes_with_entry_ctx, spawn_tokio},
};

/// 导出批量补拉每批楼层数（与 Discourse `/t/{id}/posts.json` 上限一致）。
const EXPORT_FETCH_BATCH_SIZE: usize = 20;
/// 导出批量补拉批间礼貌间隔。
const EXPORT_BATCH_DELAY: Duration = Duration::from_millis(150);
/// 批量补查剩余 `upload://` 图片直链的每批数量。
const EXPORT_UPLOAD_LOOKUP_BATCH_SIZE: usize = 50;
/// Markdown 导出中，若 `include_raw=true` 未返回源码，允许逐楼回退拉取 `/posts/{id}.json` 的上限。
const MAX_INDIVIDUAL_RAW_FALLBACK_POSTS: usize = 30;
/// 大主题顺延分页最大楼层安全上限。
const MAX_MEGA_TOPIC_EXPORT_POSTS: usize = 500;
/// HTML 离线内嵌图片最多处理张数。
const MAX_EMBEDDED_IMAGES: usize = 200;
/// 单张内嵌图片体积上限（8 MiB）。
const MAX_SINGLE_EMBEDDED_IMAGE_BYTES: usize = 8 * 1024 * 1024;
/// 单个导出 HTML 文件累计内嵌图片字节上限（40 MiB）。
const MAX_TOTAL_EMBEDDED_IMAGE_BYTES: usize = 40 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum ExportOverlayTab {
    #[default]
    Export,
    History,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum ExportHistoryFilter {
    #[default]
    All,
    Markdown,
    Html,
    Pdf,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ExportDeliveryKind {
    SaveToFile,
    CopyToClipboard,
}

/// 导出浮层状态。
pub(crate) struct ExportTopicOverlayState {
    pub open: bool,
    pub active_tab: ExportOverlayTab,
    pub scope: TopicExportScope,
    pub format: TopicExportFormat,
    pub include_frontmatter: bool,
    pub html_embed_images: bool,
    pub pdf_embed_images: bool,
    pub history_filter: ExportHistoryFilter,
    pub running: bool,
    pub phase_label: String,
    pub progress_current: usize,
    pub progress_total: usize,
    pub active_job_id: u64,
    pub cancel_flag: Option<Arc<AtomicBool>>,
    pub abort_handle: Option<AbortHandle>,
    pub last_error: Option<String>,
    pub last_saved_path: Option<String>,
    pub last_summary: Option<String>,
}

impl Default for ExportTopicOverlayState {
    fn default() -> Self {
        Self {
            open: false,
            active_tab: ExportOverlayTab::Export,
            scope: TopicExportScope::FirstPostOnly,
            format: TopicExportFormat::Markdown,
            include_frontmatter: false,
            html_embed_images: false,
            pdf_embed_images: true,
            history_filter: ExportHistoryFilter::All,
            running: false,
            phase_label: String::new(),
            progress_current: 0,
            progress_total: 0,
            active_job_id: 0,
            cancel_flag: None,
            abort_handle: None,
            last_error: None,
            last_saved_path: None,
            last_summary: None,
        }
    }
}

#[derive(Clone)]
struct ExportTopicSnapshot {
    site: ForumSite,
    meta: TopicExportMeta,
    op_username: Option<String>,
    stream_post_ids: Vec<u64>,
    is_mega_topic: bool,
    loaded_posts: HashMap<u64, TopicPost>,
}

enum ExportProgressMsg {
    Phase {
        label: String,
        current: usize,
        total: usize,
    },
    Done {
        content: Option<String>,
        post_count: usize,
        raw_posts: usize,
        fallback_posts: usize,
        embedded_images: usize,
        page_count: usize,
        saved_path: Option<PathBuf>,
        byte_size: u64,
    },
    Cancelled,
    Failed(String),
}

fn default_export_initial_dir() -> PathBuf {
    std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)
        .and_then(|home| {
            let dl = home.join("Downloads");
            if dl.is_dir() {
                return Some(dl);
            }
            let docs = home.join("Documents");
            if docs.is_dir() {
                return Some(docs);
            }
            None
        })
        .unwrap_or_else(app_data_dir)
}

fn format_local_export_time(raw_iso: &str) -> String {
    let trimmed = raw_iso.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if let Ok(dt) = DateTime::parse_from_rfc3339(trimmed) {
        return dt.with_timezone(&Local).format("%Y-%m-%d %H:%M").to_string();
    }
    trimmed.to_string()
}

fn format_epoch_local_time(epoch_secs: i64) -> String {
    Local
        .timestamp_opt(epoch_secs, 0)
        .single()
        .map(|dt| dt.format("%Y-%m-%d %H:%M").to_string())
        .unwrap_or_else(|| "-".to_string())
}

async fn lookup_remaining_upload_urls(
    client: &DiscourseClient,
    short_urls: &[String],
    cancel_flag: Option<&Arc<AtomicBool>>,
    mut on_progress: impl FnMut(usize, usize),
) -> HashMap<String, String> {
    let mut resolved = HashMap::new();
    let total = short_urls.len();
    if total == 0 {
        return resolved;
    }
    let mut done = 0usize;
    for (batch_idx, chunk) in short_urls.chunks(EXPORT_UPLOAD_LOOKUP_BATCH_SIZE).enumerate() {
        if let Some(flag) = cancel_flag
            && is_cancelled(flag)
        {
            break;
        }
        if batch_idx > 0 {
            tokio::time::sleep(EXPORT_BATCH_DELAY).await;
        }
        on_progress(done, total);
        match client.lookup_upload_urls(chunk).await {
            Ok(map) => {
                for (short_url, url) in map {
                    let trimmed = url.trim();
                    let lower = trimmed.to_ascii_lowercase();
                    if (lower.starts_with("http://") || lower.starts_with("https://"))
                        && !lower.contains("/uploads/short-url/")
                    {
                        resolved.insert(short_url, trimmed.to_string());
                    }
                }
            }
            Err(err) => {
                warn!("批量解析 upload:// 图片直链失败，未命中短链将保留原样: {err}");
                if matches!(
                    err,
                    DiscourseError::RateLimited { .. }
                        | DiscourseError::CfChallenge { .. }
                        | DiscourseError::Unauthorized
                ) {
                    break;
                }
            }
        }
        done = (done + chunk.len()).min(total);
        on_progress(done, total);
    }
    resolved
}

fn to_export_post_input(post: &TopicPost) -> ExportPostInput {
    ExportPostInput {
        id: post.id,
        post_number: post.post_number,
        username: post.username.clone(),
        display_name: post.name.clone(),
        created_at: format_local_export_time(&post.created_at),
        updated_at: format_local_export_time(&post.updated_at),
        reply_to_post_number: post.reply_to_post_number,
        reply_to_username: post.reply_to_user.as_ref().map(|u| u.username.clone()),
        like_count: post.like_count,
        cooked: post.cooked.clone(),
        raw: post.raw.clone(),
    }
}

fn detect_safe_image_mime(bytes: &[u8], url: &str) -> Option<&'static str> {
    if bytes.is_empty() {
        return None;
    }
    if let Ok(fmt) = image::guess_format(bytes) {
        return match fmt {
            image::ImageFormat::Png => Some("image/png"),
            image::ImageFormat::Jpeg => Some("image/jpeg"),
            image::ImageFormat::Gif => Some("image/gif"),
            image::ImageFormat::WebP => Some("image/webp"),
            image::ImageFormat::Bmp => Some("image/bmp"),
            _ => None,
        };
    }
    let clean_url = url.split('#').next().unwrap_or(url);
    let clean_url = clean_url.split('?').next().unwrap_or(clean_url);
    if clean_url.to_ascii_lowercase().ends_with(".svg") {
        let head_len = bytes.len().min(512);
        if let Ok(head) = std::str::from_utf8(&bytes[..head_len]) {
            let lower = head.to_ascii_lowercase();
            if lower.contains("<svg") {
                return Some("image/svg+xml");
            }
        }
    }
    None
}

fn scope_to_history(scope: TopicExportScope) -> ExportHistoryScope {
    match scope {
        TopicExportScope::FirstPostOnly => ExportHistoryScope::FirstPostOnly,
        TopicExportScope::OpOnly => ExportHistoryScope::OpOnly,
        TopicExportScope::LoadedPosts => ExportHistoryScope::LoadedPosts,
        TopicExportScope::AllPosts => ExportHistoryScope::AllPosts,
    }
}

fn format_to_history(format: TopicExportFormat) -> ExportHistoryFormat {
    match format {
        TopicExportFormat::Markdown => ExportHistoryFormat::Markdown,
        TopicExportFormat::Html => ExportHistoryFormat::Html,
        TopicExportFormat::Pdf => ExportHistoryFormat::Pdf,
    }
}

fn history_scope_label(scope: ExportHistoryScope) -> &'static str {
    match scope {
        ExportHistoryScope::FirstPostOnly => "仅主帖",
        ExportHistoryScope::OpOnly => "仅楼主",
        ExportHistoryScope::LoadedPosts => "已加载",
        ExportHistoryScope::AllPosts => "全部楼层",
        ExportHistoryScope::SinglePost => "单楼",
    }
}

fn make_export_history_id(job_id: u64) -> String {
    format!("exp-{}-{job_id}", now_epoch_secs())
}

fn is_cancelled(flag: &AtomicBool) -> bool {
    flag.load(Ordering::Relaxed)
}

fn collect_sorted_posts_for_scope(
    snap: &ExportTopicSnapshot,
    scope: TopicExportScope,
    collected: &HashMap<u64, TopicPost>,
) -> Vec<TopicPost> {
    let mut posts: Vec<TopicPost> = match scope {
        TopicExportScope::FirstPostOnly => {
            if let Some(first_id) = snap.stream_post_ids.first() {
                collected
                    .get(first_id)
                    .cloned()
                    .into_iter()
                    .collect()
            } else {
                collected
                    .values()
                    .find(|p| p.post_number == 1)
                    .cloned()
                    .into_iter()
                    .collect()
            }
        }
        TopicExportScope::OpOnly => {
            let op_lower = snap
                .op_username
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_ascii_lowercase);
            if let Some(op) = op_lower {
                collected
                    .values()
                    .filter(|p| p.username.trim().eq_ignore_ascii_case(&op))
                    .cloned()
                    .collect()
            } else {
                Vec::new()
            }
        }
        TopicExportScope::LoadedPosts | TopicExportScope::AllPosts => {
            collected.values().cloned().collect()
        }
    };
    posts.sort_by_key(|p| (p.post_number, p.id));
    posts
}

#[allow(clippy::too_many_arguments)]
async fn fetch_embeddable_images_for_export(
    client: &DiscourseClient,
    media_cache: &Arc<DiskMediaCache>,
    urls: Vec<String>,
    cancel_flag: &AtomicBool,
    phase_prefix: &str,
    send_phase: &impl Fn(String, usize, usize),
) -> Option<HashMap<String, EmbeddedImageAsset>> {
    let mut assets: HashMap<String, EmbeddedImageAsset> = HashMap::new();
    let urls: Vec<String> = urls.into_iter().take(MAX_EMBEDDED_IMAGES).collect();
    let total = urls.len();
    let mut total_bytes = 0usize;
    for (idx, url) in urls.into_iter().enumerate() {
        if is_cancelled(cancel_flag) {
            return None;
        }
        if total_bytes >= MAX_TOTAL_EMBEDDED_IMAGE_BYTES {
            break;
        }
        send_phase(
            format!("{phase_prefix} ({}/{total})", idx + 1),
            idx + 1,
            total,
        );
        let entry_ctx = client.capture_media_entry_context(&url);
        match load_or_fetch_image_bytes_with_entry_ctx(media_cache, client, &entry_ctx).await {
            Ok(bytes) => {
                if bytes.len() > MAX_SINGLE_EMBEDDED_IMAGE_BYTES
                    || total_bytes.saturating_add(bytes.len()) > MAX_TOTAL_EMBEDDED_IMAGE_BYTES
                {
                    continue;
                }
                if let Some(mime) = detect_safe_image_mime(&bytes, &url) {
                    total_bytes = total_bytes.saturating_add(bytes.len());
                    assets.insert(
                        url,
                        EmbeddedImageAsset {
                            mime: mime.to_string(),
                            bytes,
                        },
                    );
                }
            }
            Err(err) => {
                warn!(url = %url, "导出内嵌图片拉取失败，跳过或保留占位: {err}");
            }
        }
    }
    Some(assets)
}

#[allow(clippy::too_many_arguments)]
async fn run_export_job(
    client: DiscourseClient,
    media_cache: Arc<DiskMediaCache>,
    snap: ExportTopicSnapshot,
    scope: TopicExportScope,
    format: TopicExportFormat,
    opts: TopicExportOptions,
    save_path: Option<PathBuf>,
    cancel_flag: Arc<AtomicBool>,
    progress_tx: tokio::sync::mpsc::UnboundedSender<ExportProgressMsg>,
) {
    let send_phase = |label: String, current: usize, total: usize| {
        let _ = progress_tx.send(ExportProgressMsg::Phase {
            label,
            current,
            total,
        });
    };

    if is_cancelled(&cancel_flag) {
        let _ = progress_tx.send(ExportProgressMsg::Cancelled);
        return;
    }

    let mut collected: HashMap<u64, TopicPost> = snap.loaded_posts.clone();
    let include_raw = matches!(format, TopicExportFormat::Markdown);

    // 1. 按导出范围补拉缺失楼层
    match scope {
        TopicExportScope::LoadedPosts => {
            send_phase("复用已加载楼层…".into(), collected.len(), collected.len());
        }
        TopicExportScope::FirstPostOnly => {
            let target_id = snap.stream_post_ids.first().copied().or_else(|| {
                collected
                    .values()
                    .find(|p| p.post_number == 1)
                    .map(|p| p.id)
            });
            if let Some(id) = target_id {
                let need_fetch = !collected.contains_key(&id)
                    || (include_raw
                        && collected
                            .get(&id)
                            .and_then(|p| p.raw.as_deref())
                            .is_none_or(|s| s.trim().is_empty()));
                if need_fetch {
                    send_phase("正在拉取主帖内容…".into(), 0, 1);
                    match client
                        .fetch_posts_by_ids_with_raw(snap.meta.topic_id, &[id], include_raw)
                        .await
                    {
                        Ok(fetched) => {
                            for p in fetched {
                                collected.insert(p.id, p);
                            }
                        }
                        Err(err) if !collected.contains_key(&id) => {
                            let _ = progress_tx
                                .send(ExportProgressMsg::Failed(format!("拉取主帖失败: {err}")));
                            return;
                        }
                        Err(err) => {
                            warn!(topic_id = snap.meta.topic_id, "补拉主帖 raw 失败，将走降级: {err}");
                        }
                    }
                    send_phase("已获取主帖内容".into(), 1, 1);
                }
            }
        }
        TopicExportScope::OpOnly | TopicExportScope::AllPosts => {
            let mut target_ids: Vec<u64> = snap.stream_post_ids.clone();
            if target_ids.is_empty() {
                target_ids = collected.keys().copied().collect();
            }
            let missing_ids: Vec<u64> = target_ids
                .iter()
                .copied()
                .filter(|id| {
                    !collected.contains_key(id)
                        || (include_raw
                            && collected
                                .get(id)
                                .and_then(|p| p.raw.as_deref())
                                .is_none_or(|s| s.trim().is_empty()))
                })
                .collect();

            if !missing_ids.is_empty() {
                let total = missing_ids.len();
                let mut done = 0usize;
                for (batch_idx, chunk) in missing_ids.chunks(EXPORT_FETCH_BATCH_SIZE).enumerate() {
                    if is_cancelled(&cancel_flag) {
                        let _ = progress_tx.send(ExportProgressMsg::Cancelled);
                        return;
                    }
                    if batch_idx > 0 {
                        tokio::time::sleep(EXPORT_BATCH_DELAY).await;
                    }
                    send_phase(
                        format!("正在拉取楼层 ({done}/{total})"),
                        done,
                        total,
                    );
                    match client
                        .fetch_posts_by_ids_with_raw(snap.meta.topic_id, chunk, include_raw)
                        .await
                    {
                        Ok(fetched) => {
                            for p in fetched {
                                collected.insert(p.id, p);
                            }
                            done = (done + chunk.len()).min(total);
                            send_phase(
                                format!("正在拉取楼层 ({done}/{total})"),
                                done,
                                total,
                            );
                        }
                        Err(err) => {
                            if matches!(
                                err,
                                DiscourseError::RateLimited { .. }
                                    | DiscourseError::CfChallenge { .. }
                            ) {
                                let _ = progress_tx.send(ExportProgressMsg::Failed(format!(
                                    "请求受限流或安全校验影响，已中止导出: {err}"
                                )));
                                return;
                            }
                            warn!(
                                topic_id = snap.meta.topic_id,
                                batch = batch_idx,
                                "批量拉取导出楼层失败: {err}"
                            );
                            done = (done + chunk.len()).min(total);
                        }
                    }
                }
            }

            // 大主题窗口顺延分页（安全上限 500 楼）
            if snap.is_mega_topic && collected.len() < MAX_MEGA_TOPIC_EXPORT_POSTS {
                let mut last_no = collected.values().map(|p| p.post_number).max().unwrap_or(0);
                while collected.len() < MAX_MEGA_TOPIC_EXPORT_POSTS && last_no > 0 {
                    if is_cancelled(&cancel_flag) {
                        let _ = progress_tx.send(ExportProgressMsg::Cancelled);
                        return;
                    }
                    tokio::time::sleep(EXPORT_BATCH_DELAY).await;
                    send_phase(
                        format!(
                            "大主题顺延拉取中 ({}/{})",
                            collected.len(),
                            MAX_MEGA_TOPIC_EXPORT_POSTS
                        ),
                        collected.len(),
                        MAX_MEGA_TOPIC_EXPORT_POSTS,
                    );
                    match client
                        .fetch_posts_from_post_number(snap.meta.topic_id, last_no, true)
                        .await
                    {
                        Ok(more) => {
                            let mut progressed = false;
                            for p in more {
                                if p.post_number > last_no {
                                    last_no = p.post_number;
                                    progressed = true;
                                }
                                collected.insert(p.id, p);
                                if collected.len() >= MAX_MEGA_TOPIC_EXPORT_POSTS {
                                    break;
                                }
                            }
                            if !progressed {
                                break;
                            }
                        }
                        Err(err) => {
                            warn!(
                                topic_id = snap.meta.topic_id,
                                "大主题顺延拉取中断，保留已抓取楼层: {err}"
                            );
                            break;
                        }
                    }
                }
            }
        }
    }

    if is_cancelled(&cancel_flag) {
        let _ = progress_tx.send(ExportProgressMsg::Cancelled);
        return;
    }

    let mut target_posts = collect_sorted_posts_for_scope(&snap, scope, &collected);
    if target_posts.is_empty() {
        let msg = if matches!(scope, TopicExportScope::OpOnly) && snap.op_username.is_none() {
            "当前话题暂未识别到楼主用户名，无法按「仅楼主」导出".to_string()
        } else {
            "没有可导出的楼层内容".to_string()
        };
        let _ = progress_tx.send(ExportProgressMsg::Failed(msg));
        return;
    }

    // 2. Markdown 模式下对仍缺失 raw 的前 N 楼尝试单楼源码回退
    if matches!(format, TopicExportFormat::Markdown) {
        let missing_raw_indices: Vec<usize> = target_posts
            .iter()
            .enumerate()
            .filter(|(_, p)| p.raw.as_deref().is_none_or(|s| s.trim().is_empty()))
            .map(|(idx, _)| idx)
            .take(MAX_INDIVIDUAL_RAW_FALLBACK_POSTS)
            .collect();
        let total = missing_raw_indices.len();
        if total > 0 {
            for (step, idx) in missing_raw_indices.into_iter().enumerate() {
                if is_cancelled(&cancel_flag) {
                    let _ = progress_tx.send(ExportProgressMsg::Cancelled);
                    return;
                }
                if step > 0 {
                    tokio::time::sleep(EXPORT_BATCH_DELAY).await;
                }
                let post_id = target_posts[idx].id;
                send_phase(
                    format!("正在补全原始 Markdown ({}/{total})", step + 1),
                    step + 1,
                    total,
                );
                match client.fetch_post_raw(post_id).await {
                    Ok(raw) if !raw.trim().is_empty() => {
                        target_posts[idx].raw = Some(raw);
                    }
                    Ok(_) => {}
                    Err(err) => {
                        if matches!(
                            err,
                            DiscourseError::RateLimited { .. }
                                | DiscourseError::CfChallenge { .. }
                        ) {
                            warn!(
                                post_id,
                                "单楼 raw 回退遇到限流/验证，剩余楼层将自动使用结构化 HTML 转换: {err}"
                            );
                            break;
                        }
                        warn!(post_id, "拉取单楼 raw 失败，将走结构化 HTML 降级: {err}");
                    }
                }
            }
        }
    }

    let export_inputs: Vec<ExportPostInput> =
        target_posts.iter().map(to_export_post_input).collect();
    let post_count = export_inputs.len();

    // 3. 渲染内容（Markdown 自动补查剩余 upload:// 图片直链；HTML/PDF 可选离线图片内嵌）
    let (content_opt, out_bytes, raw_posts, fallback_posts, embedded_images, page_count) =
        match format {
            TopicExportFormat::Markdown => {
                let unresolved = collect_unresolved_markdown_upload_urls(
                    &export_inputs,
                    &snap.meta.site_base_url,
                );
                let extra_uploads = if !unresolved.is_empty() {
                    lookup_remaining_upload_urls(
                        &client,
                        &unresolved,
                        Some(&cancel_flag),
                        |done, total| {
                            send_phase(
                                format!("正在解析图片直链 ({done}/{total})"),
                                done,
                                total,
                            );
                        },
                    )
                    .await
                } else {
                    HashMap::new()
                };
                if is_cancelled(&cancel_flag) {
                    let _ = progress_tx.send(ExportProgressMsg::Cancelled);
                    return;
                }
                send_phase("正在生成 Markdown…".into(), 1, 1);
                let (md, stats) = render_topic_markdown_with_uploads(
                    &snap.meta,
                    &export_inputs,
                    &opts,
                    &extra_uploads,
                );
                let bytes = md.as_bytes().to_vec();
                (Some(md), bytes, stats.raw_posts, stats.fallback_posts, 0usize, 0usize)
            }
            TopicExportFormat::Html => {
                let assets = if opts.html_embed_images {
                    let urls = extract_html_embeddable_image_urls(
                        &export_inputs,
                        &snap.meta.site_base_url,
                    );
                    let Some(map) = fetch_embeddable_images_for_export(
                        &client,
                        &media_cache,
                        urls,
                        &cancel_flag,
                        "正在离线内嵌图片",
                        &send_phase,
                    )
                    .await
                    else {
                        let _ = progress_tx.send(ExportProgressMsg::Cancelled);
                        return;
                    };
                    map
                } else {
                    HashMap::new()
                };
                send_phase("正在生成 HTML…".into(), 1, 1);
                let rendered = render_topic_html(&snap.meta, &export_inputs, &opts, &assets);
                let bytes = rendered.html.as_bytes().to_vec();
                (
                    Some(rendered.html),
                    bytes,
                    0usize,
                    0usize,
                    rendered.embedded_image_count,
                    0usize,
                )
            }
            TopicExportFormat::Pdf => {
                let assets = if opts.pdf_embed_images {
                    let urls = extract_pdf_embeddable_image_urls(
                        &export_inputs,
                        &snap.meta.site_base_url,
                    );
                    let Some(map) = fetch_embeddable_images_for_export(
                        &client,
                        &media_cache,
                        urls,
                        &cancel_flag,
                        "正在准备 PDF 内嵌图片",
                        &send_phase,
                    )
                    .await
                    else {
                        let _ = progress_tx.send(ExportProgressMsg::Cancelled);
                        return;
                    };
                    map
                } else {
                    HashMap::new()
                };
                if is_cancelled(&cancel_flag) {
                    let _ = progress_tx.send(ExportProgressMsg::Cancelled);
                    return;
                }
                send_phase("正在排版生成 PDF…".into(), 1, 1);
                let meta_clone = snap.meta.clone();
                let opts_clone = opts.clone();
                let render_res = tokio::task::spawn_blocking(move || {
                    render_topic_pdf(&meta_clone, &export_inputs, &opts_clone, &assets)
                })
                .await;
                let pdf = match render_res {
                    Ok(Ok(pdf)) => pdf,
                    Ok(Err(err)) => {
                        let _ = progress_tx.send(ExportProgressMsg::Failed(err));
                        return;
                    }
                    Err(err) => {
                        let _ = progress_tx
                            .send(ExportProgressMsg::Failed(format!("PDF 渲染任务异常中止: {err}")));
                        return;
                    }
                };
                (
                    None,
                    pdf.bytes,
                    0usize,
                    0usize,
                    pdf.embedded_image_count,
                    pdf.page_count,
                )
            }
        };

    if is_cancelled(&cancel_flag) {
        let _ = progress_tx.send(ExportProgressMsg::Cancelled);
        return;
    }

    let byte_size = out_bytes.len() as u64;
    if let Some(path) = save_path.clone() {
        send_phase("正在写入文件…".into(), 1, 1);
        let write_path = path.clone();
        let write_res = tokio::task::spawn_blocking(move || {
            atomic_write_file_same_dir(&write_path, &out_bytes)
        })
        .await;
        match write_res {
            Ok(Ok(())) => {}
            Ok(Err(err)) => {
                let _ =
                    progress_tx.send(ExportProgressMsg::Failed(format!("保存导出文件失败: {err:#}")));
                return;
            }
            Err(err) => {
                let _ =
                    progress_tx.send(ExportProgressMsg::Failed(format!("写入任务异常中止: {err}")));
                return;
            }
        }
    }

    let _ = progress_tx.send(ExportProgressMsg::Done {
        content: content_opt,
        post_count,
        raw_posts,
        fallback_posts,
        embedded_images,
        page_count,
        saved_path: save_path,
        byte_size,
    });
}

impl WorkspaceView {
    fn build_active_export_snapshot(&self) -> Option<ExportTopicSnapshot> {
        let detail = self.detail.as_ref()?;
        let data = &detail.data;
        let op_username =
            resolve_topic_op_username(data, &detail.rendered_posts, &self.topics);
        let category_name = self
            .category_map
            .get(&data.category_id)
            .map(|c| c.name.clone())
            .filter(|s| !s.trim().is_empty());
        let mut loaded_posts: HashMap<u64, TopicPost> = HashMap::new();
        for p in &data.posts {
            loaded_posts.insert(p.id, p.clone());
        }
        for rp in &detail.rendered_posts {
            loaded_posts.entry(rp.post.id).or_insert_with(|| rp.post.clone());
        }
        let mut stream_post_ids = data.stream_post_ids.clone();
        let mut seen: HashSet<u64> = stream_post_ids.iter().copied().collect();
        for id in &detail.realtime_appended_stream_ids {
            if seen.insert(*id) {
                stream_post_ids.push(*id);
            }
        }
        let meta = TopicExportMeta {
            topic_id: data.id,
            title: data.title.clone(),
            slug: data.slug.clone(),
            site_base_url: self.site_origin().to_string(),
            category_name,
            tags: data.tags.clone(),
            author_username: op_username.clone(),
            created_at: format_local_export_time(&data.created_at),
            exported_at_iso: Local::now().format("%Y-%m-%d %H:%M").to_string(),
        };
        Some(ExportTopicSnapshot {
            site: self.active_site,
            meta,
            op_username,
            stream_post_ids,
            is_mega_topic: data.is_mega_topic,
            loaded_posts,
        })
    }

    pub(crate) fn open_export_overlay(&mut self, cx: &mut Context<Self>) {
        self.close_floating_overlays_only();
        self.export_overlay.open = true;
        self.export_overlay.active_tab = ExportOverlayTab::Export;
        self.export_overlay.last_error = None;
        if !self.export_overlay.running && self.only_op_filter {
            self.export_overlay.scope = TopicExportScope::OpOnly;
        }
        cx.notify();
    }

    pub(crate) fn open_export_history_overlay(&mut self, cx: &mut Context<Self>) {
        self.close_floating_overlays_only();
        self.export_overlay.open = true;
        self.export_overlay.active_tab = ExportOverlayTab::History;
        cx.notify();
    }

    pub(crate) fn close_export_overlay(&mut self, cancel_running: bool, cx: &mut Context<Self>) {
        if cancel_running && self.export_overlay.running {
            self.cancel_active_export(cx);
        }
        self.export_overlay.open = false;
        cx.notify();
    }

    pub(crate) fn cancel_active_export_silent(&mut self) {
        if let Some(flag) = self.export_overlay.cancel_flag.take() {
            flag.store(true, Ordering::Relaxed);
        }
        if let Some(handle) = self.export_overlay.abort_handle.take() {
            handle.abort();
        }
        self.export_overlay.active_job_id = self.export_overlay.active_job_id.wrapping_add(1);
        self.export_overlay.running = false;
        self.export_overlay.phase_label.clear();
        self.export_overlay.progress_current = 0;
        self.export_overlay.progress_total = 0;
    }

    pub(crate) fn cancel_active_export(&mut self, cx: &mut Context<Self>) {
        self.cancel_active_export_silent();
        self.show_notice("已取消导出任务", cx);
        cx.notify();
    }

    pub(crate) fn start_topic_export(
        &mut self,
        delivery: ExportDeliveryKind,
        cx: &mut Context<Self>,
    ) {
        if self.export_overlay.running {
            return;
        }
        let Some(snap) = self.build_active_export_snapshot() else {
            self.export_overlay.last_error = Some("当前未打开任何话题，请先进入需要导出的帖子".into());
            cx.notify();
            return;
        };

        let scope = self.export_overlay.scope;
        let format = self.export_overlay.format;
        if format == TopicExportFormat::Pdf && delivery == ExportDeliveryKind::CopyToClipboard {
            self.export_overlay.last_error =
                Some("PDF 为二进制文档，请使用「保存到文件…」导出".into());
            cx.notify();
            return;
        }
        let opts = TopicExportOptions {
            include_frontmatter: self.export_overlay.include_frontmatter,
            html_embed_images: self.export_overlay.html_embed_images,
            html_dark_auto: true,
            pdf_embed_images: self.export_overlay.pdf_embed_images,
        };

        self.export_overlay.last_error = None;
        self.export_overlay.last_saved_path = None;
        self.export_overlay.last_summary = None;

        let path_rx = match delivery {
            ExportDeliveryKind::SaveToFile => {
                let suggested = sanitize_export_filename(
                    &snap.meta.title,
                    snap.meta.topic_id,
                    format.extension(),
                );
                let initial_dir = default_export_initial_dir();
                Some(cx.prompt_for_new_path(&initial_dir, Some(&suggested)))
            }
            ExportDeliveryKind::CopyToClipboard => None,
        };

        let client = self.client.clone();
        let media_cache = Arc::clone(&self.media_cache);
        let tokio_rt = self.tokio_rt.clone();
        let job_id = self.export_overlay.active_job_id.wrapping_add(1);
        self.export_overlay.active_job_id = job_id;
        let cancel_flag = Arc::new(AtomicBool::new(false));
        self.export_overlay.cancel_flag = Some(Arc::clone(&cancel_flag));
        self.export_overlay.running = path_rx.is_none();
        self.export_overlay.phase_label = if path_rx.is_some() {
            "等待选择保存路径…".into()
        } else {
            "正在准备导出…".into()
        };
        self.export_overlay.progress_current = 0;
        self.export_overlay.progress_total = 0;
        cx.notify();

        cx.spawn(async move |this, cx| {
            let save_path = if let Some(rx) = path_rx {
                match rx.await {
                    Ok(Ok(Some(path))) => Some(path),
                    Ok(Ok(None)) | Err(_) => {
                        let _ = this.update(cx, |view, cx| {
                            if view.export_overlay.active_job_id == job_id {
                                view.export_overlay.running = false;
                                view.export_overlay.cancel_flag = None;
                                view.export_overlay.phase_label.clear();
                                cx.notify();
                            }
                        });
                        return;
                    }
                    Ok(Err(err)) => {
                        let _ = this.update(cx, |view, cx| {
                            if view.export_overlay.active_job_id == job_id {
                                view.export_overlay.running = false;
                                view.export_overlay.cancel_flag = None;
                                view.export_overlay.phase_label.clear();
                                view.export_overlay.last_error =
                                    Some(format!("打开保存对话框失败: {err:#}"));
                                cx.notify();
                            }
                        });
                        return;
                    }
                }
            } else {
                None
            };

            let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
            let join_handle = tokio_rt.spawn(run_export_job(
                client,
                media_cache,
                snap.clone(),
                scope,
                format,
                opts,
                save_path,
                Arc::clone(&cancel_flag),
                tx,
            ));
            let abort_handle = join_handle.abort_handle();

            let still_owner = this
                .update(cx, |view, cx| {
                    if view.export_overlay.active_job_id == job_id {
                        view.export_overlay.running = true;
                        view.export_overlay.abort_handle = Some(abort_handle.clone());
                        view.export_overlay.phase_label = "正在准备导出…".into();
                        cx.notify();
                        true
                    } else {
                        abort_handle.abort();
                        false
                    }
                })
                .unwrap_or(false);
            if !still_owner {
                abort_handle.abort();
                return;
            }

            while let Some(msg) = rx.recv().await {
                let mut should_break = false;
                let _ = this.update(cx, |view, cx| {
                    if view.export_overlay.active_job_id != job_id {
                        should_break = true;
                        return;
                    }
                    match msg {
                        ExportProgressMsg::Phase {
                            label,
                            current,
                            total,
                        } => {
                            view.export_overlay.phase_label = label;
                            view.export_overlay.progress_current = current;
                            view.export_overlay.progress_total = total;
                            cx.notify();
                        }
                        ExportProgressMsg::Cancelled => {
                            view.export_overlay.running = false;
                            view.export_overlay.cancel_flag = None;
                            view.export_overlay.abort_handle = None;
                            view.export_overlay.phase_label.clear();
                            cx.notify();
                            should_break = true;
                        }
                        ExportProgressMsg::Failed(err_msg) => {
                            view.export_overlay.running = false;
                            view.export_overlay.cancel_flag = None;
                            view.export_overlay.abort_handle = None;
                            view.export_overlay.phase_label.clear();
                            view.export_overlay.last_error = Some(err_msg.clone());
                            view.show_error(format!("导出失败: {err_msg}"), false, cx);
                            cx.notify();
                            should_break = true;
                        }
                        ExportProgressMsg::Done {
                            content,
                            post_count,
                            raw_posts,
                            fallback_posts,
                            embedded_images,
                            page_count,
                            saved_path,
                            byte_size,
                        } => {
                            view.export_overlay.running = false;
                            view.export_overlay.cancel_flag = None;
                            view.export_overlay.abort_handle = None;
                            view.export_overlay.phase_label.clear();
                            view.export_overlay.progress_current = 0;
                            view.export_overlay.progress_total = 0;

                            if view.active_site != snap.site {
                                should_break = true;
                                cx.notify();
                                return;
                            }

                            let is_clipboard = saved_path.is_none();
                            if is_clipboard
                                && let Some(text_content) = content
                            {
                                cx.write_to_clipboard(ClipboardItem::new_string(text_content));
                            }

                            let file_path_str =
                                saved_path.as_ref().map(|p| p.to_string_lossy().to_string());
                            let detail_note = match format {
                                TopicExportFormat::Markdown if fallback_posts > 0 => {
                                    format!("源码 {raw_posts} 楼 / 转换 {fallback_posts} 楼")
                                }
                                TopicExportFormat::Markdown => format!("全部 {raw_posts} 楼原始源码"),
                                TopicExportFormat::Html if embedded_images > 0 => {
                                    format!("已内嵌 {embedded_images} 张图片")
                                }
                                TopicExportFormat::Html => "在线图片绝对链接".to_string(),
                                TopicExportFormat::Pdf if embedded_images > 0 => {
                                    format!("共 {page_count} 页 · 内嵌 {embedded_images} 张图")
                                }
                                TopicExportFormat::Pdf => format!("共 {page_count} 页 · 纯文字版"),
                            };
                            let summary = if let Some(ref p) = file_path_str {
                                format!(
                                    "已导出 {post_count} 楼（{} · {detail_note}）→ {p}",
                                    format_byte_size(byte_size)
                                )
                            } else {
                                format!(
                                    "已复制 {post_count} 楼 {} 到剪贴板（{} · {detail_note}）",
                                    format.display_name(),
                                    format_byte_size(byte_size)
                                )
                            };

                            view.export_overlay.last_saved_path = file_path_str.clone();
                            view.export_overlay.last_summary = Some(summary.clone());

                            view.local_state.record_export_history(ExportHistoryEntry {
                                id: make_export_history_id(job_id),
                                topic_id: snap.meta.topic_id,
                                title: snap.meta.title.clone(),
                                slug: snap.meta.slug.clone(),
                                format: format_to_history(format),
                                scope: scope_to_history(scope),
                                target: if is_clipboard {
                                    ExportHistoryTarget::Clipboard
                                } else {
                                    ExportHistoryTarget::LocalFile
                                },
                                file_path: file_path_str,
                                byte_size,
                                post_count: post_count as u32,
                                embedded_images: embedded_images as u32,
                                status: ExportHistoryStatus::Success,
                                error: None,
                                exported_at_epoch: now_epoch_secs(),
                            });
                            view.persist_local_state_async();
                            view.show_notice(summary, cx);
                            cx.notify();
                            should_break = true;
                        }
                    }
                });
                if should_break {
                    break;
                }
            }
        })
        .detach();
    }

    /// 复制单楼为 Markdown（优先使用内存或服务端 `raw`，失败则走结构化 HTML 降级）。
    pub(crate) fn copy_single_post_markdown(&mut self, post_id: u64, cx: &mut Context<Self>) {
        let Some((site, base_url, topic_id, topic_title, topic_slug, post)) =
            self.detail.as_ref().and_then(|d| {
                let found = d
                    .rendered_posts
                    .iter()
                    .find(|rp| rp.post.id == post_id)
                    .map(|rp| rp.post.clone())
                    .or_else(|| d.data.posts.iter().find(|p| p.id == post_id).cloned())?;
                Some((
                    self.active_site,
                    self.site_origin().to_string(),
                    d.data.id,
                    d.data.title.clone(),
                    d.data.slug.clone(),
                    found,
                ))
            })
        else {
            self.show_error("未找到目标楼层内容", false, cx);
            return;
        };

        let post_no = post.post_number;
        let has_local_raw = post
            .raw
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty());
        if has_local_raw {
            let input = to_export_post_input(&post);
            let unresolved =
                collect_unresolved_markdown_upload_urls(std::slice::from_ref(&input), &base_url);
            if unresolved.is_empty() {
                let (md, _) = render_single_post_markdown(&input, &base_url);
                let byte_size = md.len() as u64;
                cx.write_to_clipboard(ClipboardItem::new_string(md));
                self.local_state.record_export_history(ExportHistoryEntry {
                    id: make_export_history_id(post_id),
                    topic_id,
                    title: format!("{topic_title} (#{post_no} 楼)"),
                    slug: topic_slug,
                    format: ExportHistoryFormat::Markdown,
                    scope: ExportHistoryScope::SinglePost,
                    target: ExportHistoryTarget::Clipboard,
                    file_path: None,
                    byte_size,
                    post_count: 1,
                    embedded_images: 0,
                    status: ExportHistoryStatus::Success,
                    error: None,
                    exported_at_epoch: now_epoch_secs(),
                });
                self.persist_local_state_async();
                self.show_notice(format!("已复制 #{post_no} 楼原始 Markdown"), cx);
                return;
            }
        }

        let client = self.client.clone();
        let tokio_rt = self.tokio_rt.clone();
        cx.spawn(async move |this, cx| {
            let (md, used_raw) = spawn_tokio(&tokio_rt, async move {
                let mut input = to_export_post_input(&post);
                if input.raw.as_deref().is_none_or(|s| s.trim().is_empty()) {
                    input.raw = client
                        .fetch_post_raw(post_id)
                        .await
                        .ok()
                        .filter(|s| !s.trim().is_empty());
                }
                let unresolved = collect_unresolved_markdown_upload_urls(
                    std::slice::from_ref(&input),
                    &base_url,
                );
                let extra = if !unresolved.is_empty() {
                    lookup_remaining_upload_urls(&client, &unresolved, None, |_, _| {}).await
                } else {
                    HashMap::new()
                };
                render_single_post_markdown_with_uploads(&input, &base_url, &extra)
            })
            .await
            .unwrap_or_else(|_| (String::new(), false));
            let byte_size = md.len() as u64;

            let _ = this.update(cx, |view, cx| {
                if view.active_site != site {
                    return;
                }
                cx.write_to_clipboard(ClipboardItem::new_string(md));
                view.local_state.record_export_history(ExportHistoryEntry {
                    id: make_export_history_id(post_id),
                    topic_id,
                    title: format!("{topic_title} (#{post_no} 楼)"),
                    slug: topic_slug,
                    format: ExportHistoryFormat::Markdown,
                    scope: ExportHistoryScope::SinglePost,
                    target: ExportHistoryTarget::Clipboard,
                    file_path: None,
                    byte_size,
                    post_count: 1,
                    embedded_images: 0,
                    status: ExportHistoryStatus::Success,
                    error: None,
                    exported_at_epoch: now_epoch_secs(),
                });
                view.persist_local_state_async();
                if used_raw {
                    view.show_notice(format!("已复制 #{post_no} 楼原始 Markdown"), cx);
                } else {
                    view.show_notice(
                        format!("已复制 #{post_no} 楼 Markdown（由 HTML 结构化转换）"),
                        cx,
                    );
                }
            });
        })
        .detach();
    }

    pub(crate) fn open_export_history_file(&mut self, path: &str, cx: &mut Context<Self>) {
        if let Err(err) = open_local_export_file(std::path::Path::new(path)) {
            self.show_error(format!("打开导出文件失败: {err:#}"), false, cx);
        }
    }

    pub(crate) fn reveal_export_history_file(&mut self, path: &str, cx: &mut Context<Self>) {
        if let Err(err) = reveal_local_file(std::path::Path::new(path)) {
            self.show_error(format!("定位导出文件失败: {err:#}"), false, cx);
        }
    }

    pub(crate) fn render_export_overlay(
        &self,
        palette: &ClaudePalette,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if !self.export_overlay.open {
            return None;
        }
        let st = &self.export_overlay;
        let history_len = self.local_state.export_history.len();

        let header_tabs = h_flex()
            .gap_1()
            .child(
                Button::new("exp-tab-export")
                    .ghost()
                    .small()
                    .when(st.active_tab == ExportOverlayTab::Export, |b| b.primary())
                    .label("导出文章")
                    .on_click(cx.listener(|view, _, _, cx| {
                        view.export_overlay.active_tab = ExportOverlayTab::Export;
                        cx.notify();
                    })),
            )
            .child(
                Button::new("exp-tab-history")
                    .ghost()
                    .small()
                    .when(st.active_tab == ExportOverlayTab::History, |b| b.primary())
                    .label(format!("导出历史 ({history_len})"))
                    .on_click(cx.listener(|view, _, _, cx| {
                        view.export_overlay.active_tab = ExportOverlayTab::History;
                        cx.notify();
                    })),
            )
            .into_any_element();

        let body = match st.active_tab {
            ExportOverlayTab::Export => self.render_export_config_body(palette, cx),
            ExportOverlayTab::History => self.render_export_history_body(palette, cx),
        };

        Some(Self::render_overlay_frame(
            "export-overlay-backdrop",
            "导出文章",
            LucideIcon::Download,
            720.0,
            palette,
            cx.listener(|view, _, _, cx| {
                view.close_export_overlay(false, cx);
            }),
            Some(header_tabs),
            body,
            cx,
            |view, _| {
                view.export_overlay.open = false;
            },
        ))
    }

    fn render_export_config_body(
        &self,
        palette: &ClaudePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let st = &self.export_overlay;
        let Some(detail) = self.detail.as_ref() else {
            return v_flex()
                .flex_1()
                .min_h_0()
                .items_center()
                .justify_center()
                .gap_3()
                .p_6()
                .text_color(palette.text_muted)
                .child(Icon::new(LucideIcon::FileText).size(px(30.)))
                .child("当前未打开话题，请先在列表中选择一篇帖子后再导出")
                .child(
                    Button::new("exp-empty-go-history")
                        .ghost()
                        .small()
                        .label("查看导出历史")
                        .on_click(cx.listener(|view, _, _, cx| {
                            view.export_overlay.active_tab = ExportOverlayTab::History;
                            cx.notify();
                        })),
                )
                .into_any_element();
        };

        let loaded_count = detail.rendered_posts.len();
        let total_stream_count = detail.data.stream_post_ids.len().max(loaded_count);
        let ratio = if st.progress_total > 0 {
            (st.progress_current as f32 / st.progress_total as f32).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let has_op =
            resolve_topic_op_username(&detail.data, &detail.rendered_posts, &self.topics).is_some();

        let scope_btn = |id: &'static str,
                         label: String,
                         value: TopicExportScope,
                         disabled: bool,
                         cx: &mut Context<Self>| {
            let active = st.scope == value;
            div()
                .id(id)
                .px_3()
                .py_1p5()
                .rounded(px(8.))
                .border_1()
                .text_size(px(12.5))
                .font_medium()
                .bg(if active {
                    palette.accent.opacity(0.14)
                } else {
                    palette.background
                })
                .border_color(if active {
                    palette.accent
                } else {
                    palette.border
                })
                .text_color(if disabled {
                    palette.text_muted
                } else if active {
                    palette.accent
                } else {
                    palette.text_primary
                })
                .when(disabled, |el| el.opacity(0.5))
                .when(!disabled && !st.running, |el| {
                    el.cursor_pointer()
                        .hover(|s| s.border_color(palette.accent.opacity(0.7)))
                        .on_click(cx.listener(move |view, _, _, cx| {
                            view.export_overlay.scope = value;
                            cx.notify();
                        }))
                })
                .child(label)
        };

        let format_btn = |id: &'static str,
                          label: &'static str,
                          desc: &'static str,
                          value: TopicExportFormat,
                          cx: &mut Context<Self>| {
            let active = st.format == value;
            v_flex()
                .id(id)
                .flex_1()
                .min_w_0()
                .p_3()
                .gap_1()
                .rounded(px(10.))
                .border_1()
                .bg(if active {
                    palette.accent.opacity(0.10)
                } else {
                    palette.background
                })
                .border_color(if active {
                    palette.accent
                } else {
                    palette.border
                })
                .when(!st.running, |el| {
                    el.cursor_pointer()
                        .hover(|s| s.border_color(palette.accent.opacity(0.7)))
                        .on_click(cx.listener(move |view, _, _, cx| {
                            view.export_overlay.format = value;
                            cx.notify();
                        }))
                })
                .child(
                    div()
                        .w_full()
                        .min_w_0()
                        .text_size(px(13.5))
                        .font_semibold()
                        .text_color(if active {
                            palette.accent
                        } else {
                            palette.text_primary
                        })
                        .child(label),
                )
                .child(
                    div()
                        .w_full()
                        .min_w_0()
                        .text_size(px(11.5))
                        .text_color(palette.text_muted)
                        .child(desc),
                )
        };

        let render_toggle = |id: &'static str,
                             checked: bool,
                             label: &'static str,
                             hint: &'static str,
                             on_toggle: fn(&mut Self),
                             cx: &mut Context<Self>| {
            h_flex()
                .id(id)
                .w_full()
                .min_w_0()
                .p_2p5()
                .gap_2p5()
                .rounded(px(8.))
                .bg(palette.background)
                .border_1()
                .border_color(palette.border)
                .items_start()
                .when(!st.running, |el| {
                    el.cursor_pointer()
                        .hover(|s| s.border_color(palette.border_strong))
                        .on_click(cx.listener(move |view, _, _, cx| {
                            on_toggle(view);
                            cx.notify();
                        }))
                })
                .child(
                    div()
                        .mt(px(2.))
                        .size(px(16.))
                        .rounded(px(4.))
                        .border_1()
                        .flex()
                        .items_center()
                        .justify_center()
                        .bg(if checked {
                            palette.accent
                        } else {
                            palette.surface1
                        })
                        .border_color(if checked {
                            palette.accent
                        } else {
                            palette.border_strong
                        })
                        .when(checked, |b| {
                            b.child(
                                Icon::new(LucideIcon::Check)
                                    .size(px(11.))
                                    .text_color(palette.on_accent),
                            )
                        }),
                )
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .gap_0p5()
                        .child(
                            div()
                                .text_size(px(12.5))
                                .font_medium()
                                .text_color(palette.text_primary)
                                .child(label),
                        )
                        .child(
                            div()
                                .text_size(px(11.5))
                                .text_color(palette.text_muted)
                                .child(hint),
                        ),
                )
        };

        let last_saved_for_open = st.last_saved_path.clone();
        let last_saved_for_reveal = st.last_saved_path.clone();

        v_flex()
            .flex_1()
            .w_full()
            .min_w_0()
            .min_h_0()
            .child(
                div()
                    .id("export-config-scroll")
                    .flex_1()
                    .w_full()
                    .min_w_0()
                    .min_h_0()
                    .overflow_y_scroll()
                    .p_4()
                    .child(
                        v_flex()
                            .w_full()
                            .min_w_0()
                            .gap_4()
                            // 话题摘要卡片
                            .child(
                                v_flex()
                                    .w_full()
                                    .min_w_0()
                                    .p_3()
                                    .gap_1()
                                    .rounded(px(10.))
                                    .bg(palette.background)
                                    .border_1()
                                    .border_color(palette.border)
                                    .child(
                                        div()
                                            .text_size(px(13.5))
                                            .font_semibold()
                                            .text_color(palette.text_primary)
                                            .child(detail.data.title.clone()),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(12.))
                                            .text_color(palette.text_muted)
                                            .child(format!(
                                                "话题 #{} · 已加载 {} / {} 楼 · 站点 {}",
                                                detail.data.id,
                                                loaded_count,
                                                total_stream_count,
                                                self.active_site.display_name()
                                            )),
                                    ),
                            )
                            // 导出范围
                            .child(
                                v_flex()
                                    .w_full()
                                    .min_w_0()
                                    .gap_2()
                                    .child(
                                        div()
                                            .text_size(px(12.5))
                                            .font_semibold()
                                            .text_color(palette.text_secondary)
                                            .child("导出范围"),
                                    )
                                    .child(
                                        h_flex()
                                            .flex_wrap()
                                            .gap_2()
                                            .child(scope_btn(
                                                "exp-scope-first",
                                                "仅主帖".into(),
                                                TopicExportScope::FirstPostOnly,
                                                false,
                                                cx,
                                            ))
                                            .child(scope_btn(
                                                "exp-scope-op",
                                                "仅楼主".into(),
                                                TopicExportScope::OpOnly,
                                                !has_op,
                                                cx,
                                            ))
                                            .child(scope_btn(
                                                "exp-scope-loaded",
                                                format!("已加载 ({loaded_count})"),
                                                TopicExportScope::LoadedPosts,
                                                false,
                                                cx,
                                            ))
                                            .child(scope_btn(
                                                "exp-scope-all",
                                                format!("全部楼层 ({total_stream_count})"),
                                                TopicExportScope::AllPosts,
                                                false,
                                                cx,
                                            )),
                                    ),
                            )
                            // 文件格式
                            .child(
                                v_flex()
                                    .w_full()
                                    .min_w_0()
                                    .gap_2()
                                    .child(
                                        div()
                                            .text_size(px(12.5))
                                            .font_semibold()
                                            .text_color(palette.text_secondary)
                                            .child("导出格式"),
                                    )
                                    .child(
                                        h_flex()
                                            .w_full()
                                            .min_w_0()
                                            .items_stretch()
                                            .gap_2p5()
                                            .child(format_btn(
                                                "exp-fmt-md",
                                                "Markdown (.md)",
                                                "自动还原 CDN 直链，缺失源码自动结构化转换",
                                                TopicExportFormat::Markdown,
                                                cx,
                                            ))
                                            .child(format_btn(
                                                "exp-fmt-html",
                                                "HTML (.html)",
                                                "自包含单文件、亮暗自适应、支持离线内嵌图",
                                                TopicExportFormat::Html,
                                                cx,
                                            ))
                                            .child(format_btn(
                                                "exp-fmt-pdf",
                                                "PDF (.pdf)",
                                                "纯 Rust 单文件图文，免 CF 盾、适合发给 AI",
                                                TopicExportFormat::Pdf,
                                                cx,
                                            )),
                                    ),
                            )
                            // 格式专属选项
                            .child(match st.format {
                                TopicExportFormat::Markdown => render_toggle(
                                    "exp-opt-frontmatter",
                                    st.include_frontmatter,
                                    "包含 YAML Frontmatter 元数据",
                                    "在文件头写入 title、source、author、category、tags 与导出时间，便于导入 Obsidian / 知识库；缺失 raw 超过 30 楼后自动由 HTML 结构化转换，不会截断。",
                                    |view| {
                                        view.export_overlay.include_frontmatter =
                                            !view.export_overlay.include_frontmatter;
                                    },
                                    cx,
                                ),
                                TopicExportFormat::Html => render_toggle(
                                    "exp-opt-embed-images",
                                    st.html_embed_images,
                                    "离线内嵌图片（Base64 单文件）",
                                    "优先复用本地缓存原图并移除 srcset，确保断网双击打开不裂图（单张上限 8 MB，累计上限 40 MB，超限自动保留在线链接）。",
                                    |view| {
                                        view.export_overlay.html_embed_images =
                                            !view.export_overlay.html_embed_images;
                                    },
                                    cx,
                                ),
                                TopicExportFormat::Pdf => render_toggle(
                                    "exp-opt-pdf-embed-images",
                                    st.pdf_embed_images,
                                    "内嵌帖子原图（推荐，单文件发给 AI 可同时看文字和截图）",
                                    "复用客户端登录态与本地缓存拉取原图并嵌入 PDF，绕开 CF 盾与板块权限限制；单张上限 8 MB，累计上限 40 MB。",
                                    |view| {
                                        view.export_overlay.pdf_embed_images =
                                            !view.export_overlay.pdf_embed_images;
                                    },
                                    cx,
                                ),
                            })
                            // 运行中进度条
                            .when(st.running, |col| {
                                col.child(
                                    v_flex()
                                        .p_3()
                                        .gap_2()
                                        .rounded(px(10.))
                                        .bg(palette.accent.opacity(0.08))
                                        .border_1()
                                        .border_color(palette.accent.opacity(0.35))
                                        .child(
                                            h_flex()
                                                .items_center()
                                                .justify_between()
                                                .gap_2()
                                                .child(
                                                    div()
                                                        .text_size(px(12.5))
                                                        .text_color(palette.accent)
                                                        .child(st.phase_label.clone()),
                                                )
                                                .child(
                                                    Button::new("exp-cancel-btn")
                                                        .ghost()
                                                        .small()
                                                        .label("取消导出")
                                                        .on_click(cx.listener(|view, _, _, cx| {
                                                            view.cancel_active_export(cx);
                                                        })),
                                                ),
                                        )
                                        .when(st.progress_total > 0, |inner| {
                                            inner.child(
                                                div()
                                                    .w_full()
                                                    .h(px(6.))
                                                    .rounded_full()
                                                    .bg(palette.surface2)
                                                    .overflow_hidden()
                                                    .child(
                                                        div()
                                                            .h_full()
                                                            .w(relative(ratio))
                                                            .bg(palette.accent),
                                                    ),
                                            )
                                        }),
                                )
                            })
                            // 错误提示
                            .when_some(st.last_error.clone(), |col, err_txt| {
                                col.child(
                                    div()
                                        .p_3()
                                        .rounded(px(8.))
                                        .bg(palette.error.opacity(0.10))
                                        .border_1()
                                        .border_color(palette.error.opacity(0.35))
                                        .text_size(px(12.))
                                        .text_color(palette.error)
                                        .child(err_txt),
                                )
                            })
                            // 最近导出结果快捷条
                            .when_some(st.last_summary.clone(), |col, summary| {
                                col.child(
                                    v_flex()
                                        .w_full()
                                        .min_w_0()
                                        .p_3()
                                        .gap_2()
                                        .rounded(px(8.))
                                        .bg(palette.success.opacity(0.10))
                                        .border_1()
                                        .border_color(palette.success.opacity(0.35))
                                        .child(
                                            div()
                                                .w_full()
                                                .min_w_0()
                                                .text_size(px(12.))
                                                .text_color(palette.success)
                                                .child(summary),
                                        )
                                        .when(last_saved_for_open.is_some(), |inner| {
                                            let p_open = last_saved_for_open.clone().unwrap();
                                            let p_reveal = last_saved_for_reveal.clone().unwrap();
                                            inner.child(
                                                h_flex()
                                                    .gap_2()
                                                    .child(
                                                        Button::new("exp-open-last")
                                                            .ghost()
                                                            .small()
                                                            .icon(IconName::ExternalLink)
                                                            .label("打开文件")
                                                            .on_click(cx.listener(
                                                                move |view, _, _, cx| {
                                                                    view.open_export_history_file(
                                                                        &p_open, cx,
                                                                    );
                                                                },
                                                            )),
                                                    )
                                                    .child(
                                                        Button::new("exp-reveal-last")
                                                            .ghost()
                                                            .small()
                                                            .icon(LucideIcon::Folder)
                                                            .label("打开目录")
                                                            .on_click(cx.listener(
                                                                move |view, _, _, cx| {
                                                                    view.reveal_export_history_file(
                                                                        &p_reveal, cx,
                                                                    );
                                                                },
                                                            )),
                                                    ),
                                            )
                                        }),
                                )
                            }),
                    ),
            )
            // 底部动作栏
            .child(
                h_flex()
                    .px_4()
                    .py_3()
                    .border_t_1()
                    .border_color(palette.border)
                    .justify_end()
                    .gap_2()
                    .when(st.format != TopicExportFormat::Pdf, |row| {
                        row.child(
                            Button::new("exp-copy-clipboard-btn")
                                .ghost()
                                .icon(LucideIcon::Copy)
                                .label("复制到剪贴板")
                                .disabled(st.running)
                                .on_click(cx.listener(|view, _, _, cx| {
                                    view.start_topic_export(ExportDeliveryKind::CopyToClipboard, cx);
                                })),
                        )
                    })
                    .child(
                        Button::new("exp-save-file-btn")
                            .primary()
                            .icon(LucideIcon::Download)
                            .label("保存到文件…")
                            .disabled(st.running)
                            .on_click(cx.listener(|view, _, _, cx| {
                                view.start_topic_export(ExportDeliveryKind::SaveToFile, cx);
                            })),
                    ),
            )
            .into_any_element()
    }

    fn render_export_history_body(
        &self,
        palette: &ClaudePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let filter = self.export_overlay.history_filter;
        let items: Vec<&ExportHistoryEntry> = self
            .local_state
            .export_history
            .iter()
            .filter(|entry| match filter {
                ExportHistoryFilter::All => true,
                ExportHistoryFilter::Markdown => entry.format == ExportHistoryFormat::Markdown,
                ExportHistoryFilter::Html => entry.format == ExportHistoryFormat::Html,
                ExportHistoryFilter::Pdf => entry.format == ExportHistoryFormat::Pdf,
            })
            .collect();

        let filter_btn = |id: &'static str,
                          label: &'static str,
                          value: ExportHistoryFilter,
                          cx: &mut Context<Self>| {
            let active = filter == value;
            Button::new(id)
                .ghost()
                .small()
                .when(active, |b| b.primary())
                .label(label)
                .on_click(cx.listener(move |view, _, _, cx| {
                    view.export_overlay.history_filter = value;
                    cx.notify();
                }))
        };

        v_flex()
            .flex_1()
            .min_h_0()
            .child(
                h_flex()
                    .px_4()
                    .py_2()
                    .border_b_1()
                    .border_color(palette.border.opacity(0.6))
                    .items_center()
                    .justify_between()
                    .child(
                        h_flex()
                            .gap_1()
                            .child(filter_btn("exp-hist-all", "全部", ExportHistoryFilter::All, cx))
                            .child(filter_btn(
                                "exp-hist-md",
                                "Markdown",
                                ExportHistoryFilter::Markdown,
                                cx,
                            ))
                            .child(filter_btn(
                                "exp-hist-html",
                                "HTML",
                                ExportHistoryFilter::Html,
                                cx,
                            ))
                            .child(filter_btn(
                                "exp-hist-pdf",
                                "PDF",
                                ExportHistoryFilter::Pdf,
                                cx,
                            )),
                    )
                    .child(
                        Button::new("exp-hist-clear-btn")
                            .ghost()
                            .small()
                            .icon(LucideIcon::Trash)
                            .label("清空全部")
                            .disabled(self.local_state.export_history.is_empty())
                            .on_click(cx.listener(|view, _, _, cx| {
                                view.local_state.clear_export_history();
                                view.persist_local_state_async();
                                view.show_notice("已清空导出历史记录", cx);
                                cx.notify();
                            })),
                    ),
            )
            .child(
                div()
                    .id("export-history-scroll")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .p_4()
                    .child(if items.is_empty() {
                        v_flex()
                            .py_12()
                            .items_center()
                            .gap_2()
                            .text_size(px(13.))
                            .text_color(palette.text_muted)
                            .child(Icon::new(LucideIcon::FileText).size(px(28.)))
                            .child("暂无导出历史记录")
                            .into_any_element()
                    } else {
                        v_flex()
                            .gap_2p5()
                            .children(items.into_iter().enumerate().map(|(idx, entry)| {
                                let entry_id = entry.id.clone();
                                let entry_id_del = entry.id.clone();
                                let topic_id = entry.topic_id;
                                let fmt_badge = match entry.format {
                                    ExportHistoryFormat::Markdown => "MD",
                                    ExportHistoryFormat::Html => "HTML",
                                    ExportHistoryFormat::Pdf => "PDF",
                                };
                                let fmt_color = match entry.format {
                                    ExportHistoryFormat::Markdown => palette.accent,
                                    ExportHistoryFormat::Html => palette.success,
                                    ExportHistoryFormat::Pdf => palette.warning,
                                };
                                let target_label = match entry.target {
                                    ExportHistoryTarget::LocalFile => "本地文件",
                                    ExportHistoryTarget::Clipboard => "剪贴板",
                                };
                                let mut meta_parts = vec![
                                    history_scope_label(entry.scope).to_string(),
                                    target_label.to_string(),
                                    format!("{} 楼", entry.post_count),
                                    format_byte_size(entry.byte_size),
                                ];
                                if entry.embedded_images > 0 {
                                    meta_parts.push(format!("内嵌 {} 图", entry.embedded_images));
                                }
                                meta_parts.push(format_epoch_local_time(entry.exported_at_epoch));

                                let fp_open = entry.file_path.clone();
                                let fp_reveal = entry.file_path.clone();

                                v_flex()
                                    .p_3()
                                    .gap_1p5()
                                    .rounded(px(10.))
                                    .bg(palette.background)
                                    .border_1()
                                    .border_color(palette.border)
                                    .child(
                                        h_flex()
                                            .items_center()
                                            .gap_2()
                                            .child(
                                                div()
                                                    .px_1p5()
                                                    .py(px(1.))
                                                    .rounded(px(4.))
                                                    .bg(fmt_color.opacity(0.14))
                                                    .text_size(px(11.))
                                                    .font_semibold()
                                                    .text_color(fmt_color)
                                                    .child(fmt_badge),
                                            )
                                            .child(
                                                div()
                                                    .id(("exp-hist-topic", idx))
                                                    .flex_1()
                                                    .min_w_0()
                                                    .truncate()
                                                    .cursor_pointer()
                                                    .text_size(px(13.))
                                                    .font_semibold()
                                                    .text_color(palette.text_primary)
                                                    .hover(|s| s.text_color(palette.accent))
                                                    .tooltip(build_text_tooltip("点击跳转到原话题"))
                                                    .on_click(cx.listener(
                                                        move |view, _, _, cx| {
                                                            view.export_overlay.open = false;
                                                            view.select_topic(topic_id, None, cx);
                                                        },
                                                    ))
                                                    .child(entry.title.clone()),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(11.5))
                                            .text_color(palette.text_muted)
                                            .child(meta_parts.join(" · ")),
                                    )
                                    .when_some(entry.file_path.clone(), |col, fp| {
                                        col.child(
                                            div()
                                                .truncate()
                                                .text_size(px(11.))
                                                .text_color(palette.text_muted)
                                                .child(fp),
                                        )
                                    })
                                    .child(
                                        h_flex()
                                            .justify_end()
                                            .gap_1()
                                            .when_some(fp_open, |row, p| {
                                                row.child(
                                                    Button::new(("exp-hist-open", idx))
                                                        .ghost()
                                                        .small()
                                                        .icon(IconName::ExternalLink)
                                                        .label("打开")
                                                        .on_click(cx.listener(
                                                            move |view, _, _, cx| {
                                                                view.open_export_history_file(
                                                                    &p, cx,
                                                                );
                                                            },
                                                        )),
                                                )
                                            })
                                            .when_some(fp_reveal, |row, p| {
                                                row.child(
                                                    Button::new(("exp-hist-dir", idx))
                                                        .ghost()
                                                        .small()
                                                        .icon(LucideIcon::Folder)
                                                        .label("目录")
                                                        .on_click(cx.listener(
                                                            move |view, _, _, cx| {
                                                                view.reveal_export_history_file(
                                                                    &p, cx,
                                                                );
                                                            },
                                                        )),
                                                )
                                            })
                                            .child(
                                                Button::new(("exp-hist-del", idx))
                                                    .ghost()
                                                    .small()
                                                    .icon(LucideIcon::Trash)
                                                    .tooltip(format!("删除记录 {entry_id}"))
                                                    .on_click(cx.listener(
                                                        move |view, _, _, cx| {
                                                            if view
                                                                .local_state
                                                                .remove_export_history(
                                                                    &entry_id_del,
                                                                )
                                                            {
                                                                view.persist_local_state_async();
                                                                cx.notify();
                                                            }
                                                        },
                                                    )),
                                            ),
                                    )
                            }))
                            .into_any_element()
                    }),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::{detect_safe_image_mime, collect_sorted_posts_for_scope, ExportTopicSnapshot};
    use linuxdo_core::ForumSite;
    use linuxdo_discourse::TopicPost;
    use linuxdo_richtext::{TopicExportMeta, TopicExportScope};
    use std::collections::HashMap;

    #[test]
    fn detect_safe_image_mime_accepts_real_images_and_rejects_html_error_pages() {
        let png = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0, 0, 0, 0];
        assert_eq!(
            detect_safe_image_mime(&png, "https://cdn.example.com/a"),
            Some("image/png")
        );
        let html_403 = b"<!DOCTYPE html><html><body>403 Forbidden</body></html>";
        assert_eq!(
            detect_safe_image_mime(html_403, "https://cdn.example.com/a.png"),
            None
        );
        let svg = b"<svg xmlns=\"http://www.w3.org/2000/svg\"></svg>";
        assert_eq!(
            detect_safe_image_mime(svg, "https://cdn.example.com/icon.svg?v=1"),
            Some("image/svg+xml")
        );
    }

    #[test]
    fn collect_sorted_posts_for_scope_handles_op_only_case_insensitively() {
        let make_post = |id: u64, no: u32, user: &str| TopicPost {
            id,
            post_number: no,
            username: user.to_string(),
            cooked: format!("<p>{no}</p>"),
            ..Default::default()
        };
        let mut loaded = HashMap::new();
        loaded.insert(1, make_post(1, 1, "Alice"));
        loaded.insert(2, make_post(2, 2, "Bob"));
        loaded.insert(3, make_post(3, 3, "alice"));

        let snap = ExportTopicSnapshot {
            site: ForumSite::LinuxDo,
            meta: TopicExportMeta::default(),
            op_username: Some("ALICE".into()),
            stream_post_ids: vec![1, 2, 3],
            is_mega_topic: false,
            loaded_posts: loaded,
        };
        let op_posts = collect_sorted_posts_for_scope(&snap, TopicExportScope::OpOnly, &snap.loaded_posts);
        assert_eq!(op_posts.iter().map(|p| p.post_number).collect::<Vec<_>>(), vec![1, 3]);
    }
}
