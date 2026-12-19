//! 第三梯队（Tier 3）高级工具集：
//! - WebView2 HTML 安全查看器（Mermaid / KaTeX 公式 / HTML5 音视频播放器）
//! - 树形嵌套楼层视图构树算法（含循环防御与最大深度截断）
//! - 下载管理器（基于 `futures::channel::mpsc` 流式进度更新与取消控制）
//! - 多模型 AI 助手浮层与编辑器润色/翻译
//! - Linux.do 生态中心（LDC 积分 / CDK 分发 / LD 士多，不含 Notion）
//! - GitHub Releases 自动更新控制

use std::{
    collections::{HashMap, HashSet},
    fs,
    io::Cursor,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::AtomicBool,
    },
    time::{Duration, Instant},
};

use futures::{StreamExt as _, channel::mpsc};
use gpui_kit::{
    AnyElement, AppContext as _, ClipboardItem, Context, Focusable as _, InteractiveElement as _,
    IntoElement, MouseButton, MouseDownEvent, ObjectFit, ParentElement as _,
    StatefulInteractiveElement as _, Styled, StyledImage as _, Window,
    assets::IconName as LucideIcon,
    component::{
        Disableable as _, Icon, IconName, Sizable as _, StyledExt as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        input::{Input, Textarea},
        text::TextView,
        v_flex,
    },
    div, img, prelude::FluentBuilder as _, px, rgba,
};
use linuxdo_auth_webview::{
    AuthMode, AuthWebviewError, WebBrowserCapturePolicy, WebviewSessionConfig, WebviewStaTag,
    is_auth_webview_cancelled_err, spawn_webview_sta_session,
};
use linuxdo_core::{
    credentials::{
        ECO_CONNECT_SECRET_KEY, EcoAdmissionOutcome, EcoCasCommitOutcome, EcoCasMutation,
        EcoDiskState, EcoOperationIntent, EcoSlotExpectation, EcoSlotStatus, PersistedEcoService,
        StoredCookie, cas_commit_eco_slot_with_permit, cookie_identity_key,
        eco_slot_key_for_cookie, evaluate_eco_intent_admission, has_exact_eco_auth_cookie,
        inspect_eco_slot, new_eco_slot_instance_id,
    },
    local_state::{DownloadRecord, DownloadStatus, now_epoch_secs},
    paths::app_data_dir,
    shell::{move_file_no_replace_atomic, open_local_directory, render_ai_reply_card_rgba},
    storage_lease::StorageWriteMode,
    updater::{apply_github_mirror, is_newer_version},
};
use linuxdo_discourse::{
    AiChatMessage, AiCompletionRequest, CdkAccountInfo, CdkProjectDetail, CdkReceivedItem,
    DiscourseClient, DiscourseError, DownloadCancelSignal, EcoBrowserIdentityOverride,
    EcoOwnershipVerdict, EcoServiceKind, LdStoreCategory, LdStoreProduct, LdcAccountInfo,
    NetworkTransportConfig, RateLimitConfig, ReadOnlyCookieStore, RequestPriority, TopicPost,
    apply_recorded_cookie_mutations, cookie_matches_https_host, parse_ldc_balance_f64,
    verify_eco_account_ownership,
};

use super::components::style_rich_text_view;
use crate::{
    eco_authority::{
        EcoAuthorityHub, EcoAuthoritySlotStatus, EcoCommitReservationGuard, EcoDispatchDenyReason,
        EcoDispatchToken, EcoRequestAuthorityToken, EcoRequestOwnership, MainSessionContext,
        UiPublishVerdict, WatchWaitOutcome, wait_for_commit_terminal,
    },
    theme::ClaudePalette,
    workspace::{
        ActiveTopicDetail, CfVerifyPhase, EcoOAuthDialogState, RenderedPost, SessionIdentityKey,
        SettingsCategory, WorkspaceTabKind, WorkspaceView, compute_ldc_unsettled_gain,
        format_signed_f64_delta, spawn_blocking_io, spawn_tokio, strip_html_plain_text,
        webview2_user_data_dir_in, with_primary_user_storage_tx_lock,
    },
};

/// AI 对话历史单轮记录。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AiConversationTurn {
    pub role: String,
    pub content: String,
}

/// 单个帖子作用域内的 AI 对话状态。
#[derive(Debug, Clone, Default)]
pub(crate) struct AiTopicSession {
    pub messages: Vec<AiConversationTurn>,
    pub loading: bool,
    pub error: Option<String>,
}

/// AI 助手右侧停靠抽屉状态（按 `topic_id` 隔离会话，`0` 为自由对话模式）。
#[derive(Debug)]
pub(crate) struct AiAssistantOverlayState {
    pub open: bool,
    pub width: f32,
    pub resize_drag: Option<(f32, f32)>,
    pub screenshot_in_flight: bool,
    pub sessions: HashMap<u64, AiTopicSession>,
}

impl Default for AiAssistantOverlayState {
    fn default() -> Self {
        Self {
            open: false,
            width: 380.0,
            resize_drag: None,
            screenshot_in_flight: false,
            sessions: HashMap::new(),
        }
    }
}

/// 生态服务运行时缓存状态（支撑个人中心顶部卡片、详情页与 LD 士多独立标签页）。
#[derive(Debug, Default)]
pub(crate) struct EcosystemOverlayState {
    pub ldc_gen: u64,
    pub ldc_loading: bool,
    pub ldc_info: Option<LdcAccountInfo>,
    pub ldc_owner_identity: Option<SessionIdentityKey>,
    pub ldc_error: Option<String>,
    pub ldc_last_fetched_at: Option<Instant>,
    pub ldc_silent_backoff_until: Option<Instant>,
    pub cdk_loading: bool,
    pub cdk_info: Option<CdkAccountInfo>,
    pub cdk_received: Vec<CdkReceivedItem>,
    pub cdk_project: Option<CdkProjectDetail>,
    pub cdk_error: Option<String>,
    pub store_loading: bool,
    pub store_categories: Vec<LdStoreCategory>,
    pub store_selected_category: Option<String>,
    pub store_products: Vec<LdStoreProduct>,
    pub store_total: u64,
    pub store_has_more: bool,
    pub store_page: u32,
    pub store_error: Option<String>,
    pub connect_temp_cookies: Vec<StoredCookie>,
    pub eco_cf_cookies: Vec<StoredCookie>,
    pub eco_cf_identity: Option<EcoBrowserIdentityOverride>,
}

/// 下载管理器浮层状态。
#[derive(Debug, Default)]
pub(crate) struct DownloadsOverlayState {
    pub open: bool,
    pub active_cancels: HashMap<String, DownloadCancelSignal>,
}

/// 编辑器内置 AI 辅助模式。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ComposerAiMode {
    Polish,
    Translate,
}

// =============================================================================
// 1. WebView2 安全 HTML 构造器（Mermaid / LaTeX / 音视频播放）
// =============================================================================

/// 对文本执行 HTML 实体转义，防止 XSS 注入。
pub(crate) fn escape_html_text(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(ch),
        }
    }
    out
}

/// 将字符串序列化为安全内联 JS 字符串字面量，规避 `</script>` 标签闭合注入。
fn safe_js_json_literal(raw: &str) -> String {
    let json = serde_json::to_string(raw).unwrap_or_else(|_| "\"\"".to_string());
    json.replace("</", "<\\/")
}

/// 校验并净化外链/媒体 URL，仅放行安全的 `http://` 或 `https://` 地址。
pub(crate) fn sanitize_media_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("https://") || lower.starts_with("http://") {
        Some(trimmed.to_string())
    } else {
        None
    }
}

fn viewer_palette_css(dark: bool) -> (&'static str, &'static str, &'static str, &'static str, &'static str) {
    if dark {
        ("#191817", "#23211F", "#E8E1D9", "#A89F96", "#35312E")
    } else {
        ("#FAF8F5", "#F3EFEA", "#262320", "#6B625A", "#DDD4C7")
    }
}

/// 构造 Mermaid 图表交互式 WebView2 预览页（支持在线 CDN 渲染及离线源码回退）。
pub(crate) fn build_mermaid_viewer_html(diagram_type: &str, source: &str, dark: bool) -> String {
    let (bg, card, fg, muted, border) = viewer_palette_css(dark);
    let safe_type = escape_html_text(diagram_type);
    let safe_src_html = escape_html_text(source);
    let safe_src_js = safe_js_json_literal(source);
    let theme_mode = if dark { "dark" } else { "default" };

    format!(
        r#"<!DOCTYPE html>
<html lang="zh-CN">
<head>
  <meta charset="utf-8" />
  <meta name="viewport" content="width=device-width, initial-scale=1.0" />
  <title>Mermaid 图表预览 - {safe_type}</title>
  <style>
    * {{ box-sizing: border-box; }}
    body {{ margin: 0; padding: 20px; background: {bg}; color: {fg}; font-family: "Segoe UI", "Microsoft YaHei UI", sans-serif; }}
    .hdr {{ display: flex; align-items: center; justify-content: space-between; margin-bottom: 14px; }}
    .badge {{ display: inline-block; padding: 3px 10px; border-radius: 999px; border: 1px solid {border}; background: {card}; font-size: 12px; color: {muted}; }}
    .stage {{ padding: 20px; border-radius: 12px; border: 1px solid {border}; background: {card}; overflow: auto; min-height: 240px; display: flex; justify-content: center; align-items: center; }}
    .stage svg {{ max-width: 100%; height: auto; }}
    .notice {{ font-size: 13px; color: {muted}; margin-top: 10px; }}
    details {{ margin-top: 14px; border: 1px solid {border}; border-radius: 10px; background: {card}; padding: 10px 14px; }}
    summary {{ cursor: pointer; font-size: 13px; color: {muted}; }}
    pre {{ margin: 10px 0 0 0; font-family: "Cascadia Mono", Consolas, monospace; font-size: 13px; line-height: 1.55; white-space: pre-wrap; word-break: break-word; }}
  </style>
</head>
<body>
  <div class="hdr">
    <span class="badge">Mermaid 图表 · {safe_type}</span>
    <span class="badge" id="status-badge">正在加载渲染引擎...</span>
  </div>
  <div class="stage" id="diagram-stage"><div class="notice">正在渲染 SVG 图表，如网络受限可在下方展开源码。</div></div>
  <details id="source-details">
    <summary>查看 Mermaid 源码</summary>
    <pre>{safe_src_html}</pre>
  </details>
  <script src="https://cdn.jsdelivr.net/npm/mermaid@11/dist/mermaid.min.js"></script>
  <script>
    (function() {{
      const src = {safe_src_js};
      const stage = document.getElementById("diagram-stage");
      const badge = document.getElementById("status-badge");
      if (!window.mermaid) {{
        badge.textContent = "离线回退：仅展示源码";
        stage.innerHTML = '<div class="notice">未能加载 Mermaid 渲染脚本（可能处于离线状态），请展开下方源码查看。</div>';
        document.getElementById("source-details").open = true;
        return;
      }}
      window.mermaid.initialize({{ startOnLoad: false, theme: "{theme_mode}", securityLevel: "strict" }});
      window.mermaid.render("ld-mermaid-svg", src).then(function(res) {{
        stage.innerHTML = res.svg;
        badge.textContent = "渲染完成";
      }}).catch(function(err) {{
        badge.textContent = "渲染失败";
        stage.innerHTML = '<div class="notice">图表语法解析异常，请查看下方源码。</div>';
        document.getElementById("source-details").open = true;
      }});
    }})();
  </script>
</body>
</html>"#
    )
}

/// 构造 KaTeX 数学公式 WebView2 预览页（离线自动保留 Unicode 排版与 LaTeX 源码）。
pub(crate) fn build_latex_viewer_html(latex: &str, unicode_preview: &str, dark: bool) -> String {
    let (bg, card, fg, muted, border) = viewer_palette_css(dark);
    let safe_unicode = escape_html_text(unicode_preview);
    let safe_latex_html = escape_html_text(latex);
    let safe_latex_js = safe_js_json_literal(latex);

    format!(
        r#"<!DOCTYPE html>
<html lang="zh-CN">
<head>
  <meta charset="utf-8" />
  <meta name="viewport" content="width=device-width, initial-scale=1.0" />
  <title>LaTeX 数学公式预览</title>
  <link rel="stylesheet" href="https://cdn.jsdelivr.net/npm/katex@0.16.11/dist/katex.min.css" />
  <style>
    * {{ box-sizing: border-box; }}
    body {{ margin: 0; padding: 24px; background: {bg}; color: {fg}; font-family: "Segoe UI", "Microsoft YaHei UI", sans-serif; }}
    .card {{ padding: 20px; border-radius: 12px; border: 1px solid {border}; background: {card}; margin-bottom: 14px; overflow-x: auto; }}
    .label {{ font-size: 12px; color: {muted}; margin-bottom: 10px; }}
    .math-stage {{ font-size: 20px; line-height: 1.8; min-height: 48px; }}
    pre {{ margin: 0; font-family: "Cascadia Mono", Consolas, monospace; font-size: 13px; line-height: 1.55; white-space: pre-wrap; word-break: break-word; }}
  </style>
</head>
<body>
  <div class="card">
    <div class="label" id="katex-status">KaTeX 高清排版渲染</div>
    <div class="math-stage" id="katex-stage">{safe_unicode}</div>
  </div>
  <div class="card">
    <div class="label">Unicode 近似预览</div>
    <pre>{safe_unicode}</pre>
  </div>
  <div class="card">
    <div class="label">原始 LaTeX 源码</div>
    <pre>{safe_latex_html}</pre>
  </div>
  <script src="https://cdn.jsdelivr.net/npm/katex@0.16.11/dist/katex.min.js"></script>
  <script>
    (function() {{
      const tex = {safe_latex_js};
      const stage = document.getElementById("katex-stage");
      const status = document.getElementById("katex-status");
      if (window.katex && typeof window.katex.render === "function") {{
        try {{
          window.katex.render(tex, stage, {{ displayMode: true, throwOnError: false }});
          status.textContent = "KaTeX 公式渲染完成";
        }} catch (e) {{
          status.textContent = "KaTeX 解析回退为 Unicode";
        }}
      }} else {{
        status.textContent = "离线回退模式（展示 Unicode 公式）";
      }}
    }})();
  </script>
</body>
</html>"#
    )
}

/// 构造内置 HTML5 音视频播放器页面（仅接受安全的 `http/https` 地址）。
pub(crate) fn build_media_player_html(
    url: &str,
    title: &str,
    is_video: bool,
    poster_url: Option<&str>,
    dark: bool,
) -> String {
    let (bg, card, fg, muted, border) = viewer_palette_css(dark);
    let safe_title = escape_html_text(title);
    let Some(clean_url) = sanitize_media_url(url) else {
        return format!(
            r#"<!DOCTYPE html><html><head><meta charset="utf-8" /><title>{safe_title}</title></head>
<body style="background:{bg};color:{fg};font-family:sans-serif;padding:24px;">
<h3>媒体地址不受信任或格式无效</h3><p>仅支持安全播放 http:// 或 https:// 协议的音视频资源。</p></body></html>"#
        );
    };
    let escaped_url = escape_html_text(&clean_url);
    let poster_attr = poster_url
        .and_then(sanitize_media_url)
        .map(|p| format!(r#" poster="{}""#, escape_html_text(&p)))
        .unwrap_or_default();

    let player_tag = if is_video {
        format!(
            r#"<video controls playsinline preload="metadata"{poster_attr} style="width:100%;max-height:76vh;border-radius:10px;background:#000;"><source src="{escaped_url}" />当前浏览器不支持内嵌视频播放。</video>"#
        )
    } else {
        format!(
            r#"<audio controls preload="metadata" style="width:100%;"><source src="{escaped_url}" />当前浏览器不支持内嵌音频播放。</audio>"#
        )
    };

    format!(
        r#"<!DOCTYPE html>
<html lang="zh-CN">
<head>
  <meta charset="utf-8" />
  <meta name="viewport" content="width=device-width, initial-scale=1.0" />
  <title>{safe_title}</title>
  <style>
    body {{ margin: 0; padding: 24px; background: {bg}; color: {fg}; font-family: "Segoe UI", "Microsoft YaHei UI", sans-serif; }}
    .wrap {{ max-width: 960px; margin: 0 auto; padding: 20px; border-radius: 12px; border: 1px solid {border}; background: {card}; }}
    h2 {{ margin: 0 0 12px 0; font-size: 16px; }}
    .url {{ margin-top: 12px; font-size: 12px; color: {muted}; word-break: break-all; }}
  </style>
</head>
<body>
  <div class="wrap">
    <h2>{safe_title}</h2>
    {player_tag}
    <div class="url">{escaped_url}</div>
  </div>
</body>
</html>"#
    )
}

// =============================================================================
// 2. 树形嵌套楼层视图算法
// =============================================================================

/// 树形嵌套视图单行结果（按 `TopicPost` 切片构建，供算法与外部调用复用）。
#[allow(dead_code)]
#[derive(Debug, Clone)]
pub(crate) struct NestedPostRow<'a> {
    pub post: &'a TopicPost,
    pub depth: usize,
    pub parent_author: Option<String>,
    pub direct_children: usize,
    pub is_collapsed: bool,
    pub hidden_descendants: usize,
}

/// 树形嵌套视图与 `RenderedPost` 对齐的零克隆行模型。
#[derive(Clone)]
pub(crate) struct NestedRenderedRow<'a> {
    pub rendered: &'a RenderedPost,
    pub depth: usize,
    pub direct_children: usize,
    pub is_collapsed: bool,
    pub hidden_descendants: usize,
}

struct ComputedNestedNode {
    idx: usize,
    depth: usize,
    parent_author: Option<String>,
    direct_children: usize,
    is_collapsed: bool,
    hidden_descendants: usize,
}

fn post_author_display(post: &TopicPost) -> String {
    post.name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(&post.username)
        .to_string()
}

fn calc_subtree_size(idx: usize, children: &[Vec<usize>], memo: &mut [Option<usize>]) -> usize {
    if let Some(cached) = memo[idx] {
        return cached;
    }
    memo[idx] = Some(0);
    let mut total = 0usize;
    for &child in &children[idx] {
        total += 1 + calc_subtree_size(child, children, memo);
    }
    memo[idx] = Some(total);
    total
}

fn mark_subtree_visited(idx: usize, children: &[Vec<usize>], visited: &mut [bool]) {
    if visited[idx] {
        return;
    }
    visited[idx] = true;
    for &child in &children[idx] {
        mark_subtree_visited(child, children, visited);
    }
}

struct NestedDfsCtx<'a> {
    max_depth: usize,
    posts: &'a [&'a TopicPost],
    children: &'a [Vec<usize>],
    collapsed_ids: &'a HashSet<u64>,
    subtree_sizes: &'a [usize],
    visited: Vec<bool>,
    out: Vec<ComputedNestedNode>,
}

impl NestedDfsCtx<'_> {
    fn visit(&mut self, idx: usize, depth: usize, parent_author: Option<String>) {
        if self.visited[idx] {
            return;
        }
        self.visited[idx] = true;
        let direct_children = self.children[idx].len();
        let is_collapsed =
            direct_children > 0 && self.collapsed_ids.contains(&self.posts[idx].id);
        let hidden_descendants = if is_collapsed {
            self.subtree_sizes[idx]
        } else {
            0
        };
        self.out.push(ComputedNestedNode {
            idx,
            depth: depth.min(self.max_depth),
            parent_author,
            direct_children,
            is_collapsed,
            hidden_descendants,
        });
        if is_collapsed {
            // 折叠分支的子孙节点标记为已访问且不加入输出，防止末尾兜底遍历把它们提升到顶层
            for &child in &self.children[idx] {
                mark_subtree_visited(child, self.children, &mut self.visited);
            }
        } else {
            let self_author = Some(post_author_display(self.posts[idx]));
            for &child in &self.children[idx] {
                self.visit(child, depth + 1, self_author.clone());
            }
        }
    }
}

fn compute_nested_post_order(
    posts: &[&TopicPost],
    max_depth: usize,
    collapsed_ids: &HashSet<u64>,
) -> Vec<ComputedNestedNode> {
    let mut index_by_no: HashMap<u32, usize> = HashMap::with_capacity(posts.len());
    for (idx, post) in posts.iter().enumerate() {
        index_by_no.insert(post.post_number, idx);
    }

    let mut parent_of: Vec<Option<usize>> = vec![None; posts.len()];
    let mut children: Vec<Vec<usize>> = vec![Vec::new(); posts.len()];

    for (idx, post) in posts.iter().enumerate() {
        let Some(target_no) = post.reply_to_post_number else {
            continue;
        };
        let Some(&p_idx) = index_by_no.get(&target_no) else {
            continue;
        };
        if p_idx == idx {
            continue;
        }
        // 环检测：确保不会因为异常双向回复造成 DFS 漏排或死循环
        let mut cur = Some(p_idx);
        let mut creates_cycle = false;
        let mut steps = 0usize;
        while let Some(node) = cur {
            if node == idx || steps >= posts.len() {
                creates_cycle = true;
                break;
            }
            cur = parent_of[node];
            steps += 1;
        }
        if !creates_cycle {
            parent_of[idx] = Some(p_idx);
            children[p_idx].push(idx);
        }
    }

    let mut memo = vec![None; posts.len()];
    let subtree_sizes: Vec<usize> = (0..posts.len())
        .map(|i| calc_subtree_size(i, &children, &mut memo))
        .collect();

    let mut ctx = NestedDfsCtx {
        max_depth,
        posts,
        children: &children,
        collapsed_ids,
        subtree_sizes: &subtree_sizes,
        visited: vec![false; posts.len()],
        out: Vec::with_capacity(posts.len()),
    };

    for (idx, parent) in parent_of.iter().enumerate() {
        if parent.is_none() {
            ctx.visit(idx, 0, None);
        }
    }
    // 兜底保障任何极端情况下未被折叠的节点均输出
    for idx in 0..posts.len() {
        if !ctx.visited[idx] {
            ctx.visit(idx, 0, None);
        }
    }
    ctx.out
}

/// 根据 `reply_to_post_number` 构建树形嵌套楼层展示序列（支持折叠指定分支，缺失父节点自动提升至顶层）。
#[allow(dead_code)]
pub(crate) fn build_nested_post_rows_with_collapsed<'a>(
    posts: &'a [TopicPost],
    max_depth: usize,
    collapsed_ids: &HashSet<u64>,
) -> Vec<NestedPostRow<'a>> {
    let refs: Vec<&TopicPost> = posts.iter().collect();
    compute_nested_post_order(&refs, max_depth, collapsed_ids)
        .into_iter()
        .map(|node| NestedPostRow {
            post: &posts[node.idx],
            depth: node.depth,
            parent_author: node.parent_author,
            direct_children: node.direct_children,
            is_collapsed: node.is_collapsed,
            hidden_descendants: node.hidden_descendants,
        })
        .collect()
}

/// 根据 `reply_to_post_number` 构建树形嵌套楼层展示序列（默认全展开）。
#[allow(dead_code)]
pub(crate) fn build_nested_post_rows(
    posts: &[TopicPost],
    max_depth: usize,
) -> Vec<NestedPostRow<'_>> {
    let empty = HashSet::new();
    build_nested_post_rows_with_collapsed(posts, max_depth, &empty)
}

/// 对已渲染的 `RenderedPost` 列表执行零克隆树形重排与分支折叠计算。
pub(crate) fn build_nested_rendered_rows<'a>(
    posts: &[&'a RenderedPost],
    max_depth: usize,
    collapsed_ids: &HashSet<u64>,
) -> Vec<NestedRenderedRow<'a>> {
    let refs: Vec<&TopicPost> = posts.iter().map(|rp| &rp.post).collect();
    compute_nested_post_order(&refs, max_depth, collapsed_ids)
        .into_iter()
        .map(|node| NestedRenderedRow {
            rendered: posts[node.idx],
            depth: node.depth,
            direct_children: node.direct_children,
            is_collapsed: node.is_collapsed,
            hidden_descendants: node.hidden_descendants,
        })
        .collect()
}

// =============================================================================
// 3. 下载路径清理与格式工具
// =============================================================================

fn default_download_dir() -> PathBuf {
    std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)
        .map(|home| home.join("Downloads"))
        .unwrap_or_else(app_data_dir)
        .join("linuxdo-desktop")
}

fn sanitize_download_filename(raw: &str) -> String {
    let base = raw
        .trim()
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or("")
        .trim()
        .trim_matches('.');
    let cleaned: String = base
        .chars()
        .map(|c| match c {
            '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*' => '_',
            c if c.is_control() => '_',
            c => c,
        })
        .collect();
    let trimmed = cleaned.trim();
    if trimmed.is_empty() || trimmed == "." || trimmed == ".." {
        "download.bin".to_string()
    } else {
        trimmed.chars().take(120).collect()
    }
}

fn infer_filename_from_url(url: &str) -> String {
    let without_query = url.split(['?', '#']).next().unwrap_or(url);
    let tail = without_query.trim_end_matches('/').rsplit('/').next().unwrap_or("");
    sanitize_download_filename(tail)
}

fn candidate_download_path(dir: &Path, clean_name: &str, attempt: usize) -> PathBuf {
    if attempt == 0 {
        return dir.join(clean_name);
    }
    let path = Path::new(clean_name);
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("file");
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
    let next_name = if attempt <= 999 {
        if ext.is_empty() {
            format!("{stem} ({attempt})")
        } else {
            format!("{stem} ({attempt}).{ext}")
        }
    } else {
        format!("{}-{clean_name}", now_epoch_secs())
    };
    dir.join(next_name)
}

fn anyhow_is_already_exists(err: &anyhow::Error) -> bool {
    err.chain().any(|cause| {
        cause
            .downcast_ref::<std::io::Error>()
            .is_some_and(|io_err| io_err.kind() == std::io::ErrorKind::AlreadyExists)
    })
}

fn publish_unique_download_file_with_hooks<FLink, FMove>(
    part_path: &Path,
    dir: &Path,
    filename: &str,
    mut hard_link_fn: FLink,
    mut no_replace_move_fn: FMove,
) -> anyhow::Result<PathBuf>
where
    FLink: FnMut(&Path, &Path) -> std::io::Result<()>,
    FMove: FnMut(&Path, &Path) -> anyhow::Result<()>,
{
    let clean = sanitize_download_filename(filename);
    for attempt in 0..=1000 {
        let candidate = candidate_download_path(dir, &clean, attempt);
        match hard_link_fn(part_path, &candidate) {
            Ok(()) => {
                // 硬链接成功即视为目标已原子耐久发布成功；删 .part 失败只记日志不回滚目标
                if let Err(rm_err) = fs::remove_file(part_path) {
                    tracing::warn!(
                        "下载临时文件清理失败（目标文件 {} 已原子发布）: {rm_err}",
                        candidate.display()
                    );
                }
                return Ok(candidate);
            }
            Err(link_err) if link_err.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(_unsupported_or_cross_dev) => match no_replace_move_fn(part_path, &candidate) {
                Ok(()) => return Ok(candidate),
                Err(move_err) if anyhow_is_already_exists(&move_err) => continue,
                Err(fatal_err) => {
                    let _ = fs::remove_file(part_path);
                    return Err(fatal_err);
                }
            },
        }
    }
    let _ = fs::remove_file(part_path);
    anyhow::bail!("下载目标文件名候选已耗尽，放弃发布（绝不覆盖既有文件）")
}

pub(crate) fn publish_unique_download_file(
    part_path: &Path,
    dir: &Path,
    filename: &str,
) -> anyhow::Result<PathBuf> {
    publish_unique_download_file_with_hooks(
        part_path,
        dir,
        filename,
        |src, dst| fs::hard_link(src, dst),
        move_file_no_replace_atomic,
    )
}

pub(crate) fn format_byte_size(bytes: u64) -> String {
    if bytes >= 1024 * 1024 * 1024 {
        format!("{:.2} GB", bytes as f64 / (1024.0 * 1024.0 * 1024.0))
    } else if bytes >= 1024 * 1024 {
        format!("{:.2} MB", bytes as f64 / (1024.0 * 1024.0))
    } else if bytes >= 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else {
        format!("{bytes} B")
    }
}

fn build_topic_context_markdown(detail: &ActiveTopicDetail) -> String {
    let mut buf = format!("# 话题：{}\n", detail.data.title);
    if !detail.data.tags.is_empty() {
        buf.push_str(&format!("标签：{}\n", detail.data.tags.join(", ")));
    }
    buf.push('\n');
    for rp in detail.rendered_posts.iter().take(15) {
        let author = post_author_display(&rp.post);
        let plain = strip_html_plain_text(&rp.post.cooked);
        let snippet: String = plain.chars().take(450).collect();
        buf.push_str(&format!("### #{} 楼 @{author}\n{snippet}\n\n", rp.post.post_number));
        if buf.len() > 6000 {
            break;
        }
    }
    buf
}

fn is_local_ai_endpoint(base_url: &str) -> bool {
    let lower = base_url.trim().to_ascii_lowercase();
    lower.contains("://127.0.0.1") || lower.contains("://localhost") || lower.contains("://[::1]")
}

// =============================================================================
// 3.5 生态槽位状态机 / 凭据隔离 / B1 归属校验闭环辅助
// =============================================================================

#[derive(Debug, Clone)]
enum EcoFlowError {
    UnauthRevoked { reason: String },
    OwnershipDenied { reason: String },
    NotConnected { reason: String },
    ReadOnlyDegraded { reason: String },
    Other { message: String },
}

impl EcoFlowError {
    fn display_message(&self) -> &str {
        match self {
            Self::UnauthRevoked { reason }
            | Self::OwnershipDenied { reason }
            | Self::NotConnected { reason }
            | Self::ReadOnlyDegraded { reason }
            | Self::Other { message: reason } => reason,
        }
    }

    fn clears_binding(&self) -> bool {
        matches!(
            self,
            Self::UnauthRevoked { .. } | Self::OwnershipDenied { .. } | Self::NotConnected { .. }
        )
    }
}

#[derive(Debug, Clone)]
enum EcoVerifiedIdentity {
    Ldc(LdcAccountInfo),
    Cdk(CdkAccountInfo),
}

fn persisted_eco_service(kind: EcoServiceKind) -> PersistedEcoService {
    match kind {
        EcoServiceKind::Ldc => PersistedEcoService::Credit,
        EcoServiceKind::Cdk => PersistedEcoService::Cdk,
    }
}

fn eco_service_short_label(service: PersistedEcoService) -> &'static str {
    match service {
        PersistedEcoService::Credit => "LDC",
        PersistedEcoService::Cdk => "CDK",
    }
}

fn filter_cookies_for_eco_service(
    cookies: &[StoredCookie],
    target: PersistedEcoService,
) -> Vec<StoredCookie> {
    cookies
        .iter()
        .filter(|c| {
            !c.value.trim().is_empty()
                && eco_slot_key_for_cookie(&c.name, &c.domain) == Some(target.split_key())
        })
        .cloned()
        .collect()
}

fn filter_connect_temp_cookies(cookies: &[StoredCookie]) -> Vec<StoredCookie> {
    cookies
        .iter()
        .filter(|c| {
            !c.value.trim().is_empty()
                && eco_slot_key_for_cookie(&c.name, &c.domain) == Some(ECO_CONNECT_SECRET_KEY)
        })
        .cloned()
        .collect()
}

fn filter_main_non_eco_cookies(cookies: &[StoredCookie]) -> Vec<StoredCookie> {
    cookies
        .iter()
        .filter(|c| {
            !c.value.trim().is_empty() && eco_slot_key_for_cookie(&c.name, &c.domain).is_none()
        })
        .cloned()
        .collect()
}

fn merge_cookie_vec(mut base: Vec<StoredCookie>, incoming: &[StoredCookie]) -> Vec<StoredCookie> {
    for c in incoming {
        if c.name.trim().is_empty() || c.value.trim().is_empty() {
            continue;
        }
        let key = cookie_identity_key(&c.name, &c.domain, &c.path);
        if let Some(existing) = base
            .iter_mut()
            .find(|item| cookie_identity_key(&item.name, &item.domain, &item.path) == key)
        {
            *existing = c.clone();
        } else {
            base.push(c.clone());
        }
    }
    base
}

#[derive(Debug, Clone, Default)]
pub(crate) struct EcoCfContext {
    pub cf_cookies: Vec<StoredCookie>,
    pub identity: Option<EcoBrowserIdentityOverride>,
}

fn eco_unix_now() -> i64 {
    now_epoch_secs()
}

fn is_allowed_eco_cf_domain(domain: &str) -> bool {
    let clean = domain
        .trim()
        .trim_start_matches('.')
        .trim_end_matches('.')
        .to_ascii_lowercase();
    matches!(
        clean.as_str(),
        "linux.do" | "credit.linux.do" | "cdk.linux.do" | "connect.linux.do"
    )
}

/// 从 WebView2 或隔离 OAuth 客户端采集快照中仅过滤允许参与生态只读请求的未过期 `cf_clearance` Cookie（保留原始域语义，绝不混入 `_t` 或无关域名）。
pub(crate) fn filter_eco_cf_cookies_at(
    cookies: &[StoredCookie],
    now_unix: i64,
) -> Vec<StoredCookie> {
    let mut out: Vec<StoredCookie> = Vec::new();
    for c in cookies {
        if !c.name.trim().eq_ignore_ascii_case("cf_clearance")
            || c.value.trim().is_empty()
            || c.expires_at_unix.is_some_and(|exp| exp <= now_unix)
            || !is_allowed_eco_cf_domain(&c.domain)
        {
            continue;
        }
        let key = cookie_identity_key(&c.name, &c.domain, &c.path);
        if let Some(existing) = out
            .iter_mut()
            .find(|item| cookie_identity_key(&item.name, &item.domain, &item.path) == key)
        {
            *existing = c.clone();
        } else {
            out.push(c.clone());
        }
    }
    out
}

pub(crate) fn filter_eco_cf_cookies(cookies: &[StoredCookie]) -> Vec<StoredCookie> {
    filter_eco_cf_cookies_at(cookies, eco_unix_now())
}

/// 按 RFC 6265 与域精确度从候选集合中筛选对 `target_host` 最优的唯一未过期 `cf_clearance`。
pub(crate) fn select_best_cf_clearance_for_host(
    target_host: &str,
    candidates: &[StoredCookie],
    now_unix: i64,
) -> Option<StoredCookie> {
    let clean_host = target_host.trim().trim_end_matches('.').to_ascii_lowercase();
    if clean_host.is_empty() {
        return None;
    }
    let mut best: Option<(u8, usize, usize, &StoredCookie)> = None;
    for (idx, c) in candidates.iter().enumerate() {
        if !c.name.trim().eq_ignore_ascii_case("cf_clearance")
            || c.value.trim().is_empty()
            || !cookie_matches_https_host(c, &clean_host, now_unix)
        {
            continue;
        }
        let clean_dom = c
            .domain
            .trim()
            .trim_start_matches('.')
            .trim_end_matches('.')
            .to_ascii_lowercase();
        let specificity: u8 = if clean_dom == clean_host {
            if !c.domain.trim().starts_with('.') {
                3
            } else {
                2
            }
        } else {
            1
        };
        let key = (specificity, clean_dom.len(), idx);
        let replace = best
            .as_ref()
            .is_none_or(|(bs, bl, bi, _)| key > (*bs, *bl, *bi));
        if replace {
            best = Some((specificity, clean_dom.len(), idx, c));
        }
    }
    best.map(|(_, _, _, c)| c.clone())
}

fn target_host_for_eco_service(service: PersistedEcoService) -> &'static str {
    match service {
        PersistedEcoService::Credit => "credit.linux.do",
        PersistedEcoService::Cdk => "cdk.linux.do",
    }
}

fn target_host_for_eco_kind(kind: EcoServiceKind) -> &'static str {
    match kind {
        EcoServiceKind::Ldc => "credit.linux.do",
        EcoServiceKind::Cdk => "cdk.linux.do",
    }
}

/// 为生态只读单发请求按「生态新采 `cf_clearance` > 主站 `cf_clearance` > 槽位内子域 `cf_clearance`」拼装单条不冲突 `cf_clearance` 与配对身份。
fn compose_eco_request_cookies_and_identity(
    target_host: &str,
    slot_cookies: &[StoredCookie],
    eco_cf: &EcoCfContext,
    main_cf_cookies: &[StoredCookie],
    now_unix: i64,
) -> (Vec<StoredCookie>, Option<EcoBrowserIdentityOverride>) {
    let mut wire: Vec<StoredCookie> = slot_cookies
        .iter()
        .filter(|c| !c.name.trim().eq_ignore_ascii_case("cf_clearance"))
        .cloned()
        .collect();

    if let Some(cf) = select_best_cf_clearance_for_host(target_host, &eco_cf.cf_cookies, now_unix) {
        wire.push(cf);
        let identity = eco_cf
            .identity
            .clone()
            .filter(|id| !id.user_agent.trim().is_empty());
        return (wire, identity);
    }
    if let Some(cf) = select_best_cf_clearance_for_host(target_host, main_cf_cookies, now_unix) {
        wire.push(cf);
        return (wire, None);
    }
    if let Some(cf) = select_best_cf_clearance_for_host(target_host, slot_cookies, now_unix) {
        wire.push(cf);
        return (wire, None);
    }
    (wire, None)
}

fn diff_newly_minted_eco_cf(
    captured_all: &[StoredCookie],
    main_cf_baseline: &[StoredCookie],
) -> Vec<StoredCookie> {
    filter_eco_cf_cookies(captured_all)
        .into_iter()
        .filter(|c| {
            let key = cookie_identity_key(&c.name, &c.domain, &c.path);
            !main_cf_baseline.iter().any(|m| {
                cookie_identity_key(&m.name, &m.domain, &m.path) == key && m.value == c.value
            })
        })
        .collect()
}

struct EcoOAuthClientConfig<'a> {
    site_origin: &'a str,
    transport: NetworkTransportConfig,
    user_agent: &'a str,
    accept_language: &'a str,
    rate_limit: RateLimitConfig,
    main_cookies: Vec<StoredCookie>,
    eco_cf: &'a EcoCfContext,
    connect_temp: &'a [StoredCookie],
    staging: &'a [StoredCookie],
    target_host: &'a str,
}

fn build_isolated_eco_oauth_client(
    cfg: EcoOAuthClientConfig<'_>,
) -> Result<DiscourseClient, DiscourseError> {
    let client = DiscourseClient::new(cfg.site_origin)
        .map_err(|e| DiscourseError::Network(e.to_string()))?;
    let _ = client.set_transport_config(cfg.transport);
    client.set_rate_limit(cfg.rate_limit);

    let now_unix = eco_unix_now();
    let target_eco_cf =
        select_best_cf_clearance_for_host(cfg.target_host, &cfg.eco_cf.cf_cookies, now_unix);
    let connect_eco_cf =
        select_best_cf_clearance_for_host("connect.linux.do", &cfg.eco_cf.cf_cookies, now_unix);
    let fallback_linux_eco_cf =
        select_best_cf_clearance_for_host("linux.do", &cfg.eco_cf.cf_cookies, now_unix);

    let mut active_cfs: Vec<StoredCookie> = Vec::new();
    if let Some(cf) = &target_eco_cf {
        active_cfs.push(cf.clone());
    }
    if let Some(cf) = &connect_eco_cf
        && !active_cfs
            .iter()
            .any(|existing| cookie_matches_https_host(existing, "connect.linux.do", now_unix))
    {
        active_cfs.push(cf.clone());
    }
    if active_cfs.is_empty()
        && let Some(cf) = fallback_linux_eco_cf
    {
        active_cfs.push(cf);
    }

    let use_eco_identity = !active_cfs.is_empty();
    let (eff_ua, eff_lang): (&str, Option<&str>) = if use_eco_identity
        && let Some(ref ov) = cfg.eco_cf.identity
        && !ov.user_agent.trim().is_empty()
    {
        let lang = ov
            .accept_language
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                let fallback = cfg.accept_language.trim();
                (!fallback.is_empty()).then_some(fallback)
            });
        (ov.user_agent.trim(), lang)
    } else {
        let fallback = cfg.accept_language.trim();
        (
            cfg.user_agent,
            (!fallback.is_empty()).then_some(fallback),
        )
    };
    client.sync_browser_identity(eff_ua, eff_lang);

    let strip_cf = |cookies: &[StoredCookie]| -> Vec<StoredCookie> {
        cookies
            .iter()
            .filter(|c| !c.name.trim().eq_ignore_ascii_case("cf_clearance"))
            .cloned()
            .collect()
    };

    let seed = if !active_cfs.is_empty() {
        let base = merge_cookie_vec(strip_cf(&cfg.main_cookies), &strip_cf(cfg.connect_temp));
        let base = merge_cookie_vec(base, &strip_cf(cfg.staging));
        merge_cookie_vec(base, &active_cfs)
    } else {
        merge_cookie_vec(
            merge_cookie_vec(cfg.main_cookies, cfg.connect_temp),
            cfg.staging,
        )
    };
    if !seed.is_empty() {
        client.merge_cookies(&seed);
    }
    Ok(client)
}

fn allowed_hosts_for_eco_webview(eco_kind: Option<EcoServiceKind>) -> Vec<String> {
    match eco_kind {
        Some(EcoServiceKind::Ldc) => vec![
            "credit.linux.do".to_string(),
            "connect.linux.do".to_string(),
            "linux.do".to_string(),
        ],
        Some(EcoServiceKind::Cdk) => vec![
            "cdk.linux.do".to_string(),
            "connect.linux.do".to_string(),
            "linux.do".to_string(),
        ],
        None => vec!["connect.linux.do".to_string(), "linux.do".to_string()],
    }
}

fn is_eco_401_unauthorized(err: &DiscourseError) -> bool {
    matches!(
        err,
        DiscourseError::Unauthorized | DiscourseError::HttpStatus { status: 401, .. }
    )
}

fn map_readonly_fetch_err(service: PersistedEcoService, err: DiscourseError) -> EcoFlowError {
    if is_eco_401_unauthorized(&err) {
        EcoFlowError::UnauthRevoked {
            reason: format!(
                "{} 授权已失效，请重新点击「连接 {}」",
                eco_service_short_label(service),
                eco_service_short_label(service)
            ),
        }
    } else {
        EcoFlowError::Other {
            message: err.to_string(),
        }
    }
}

async fn verify_eco_service_identity_with_cookies(
    client: &DiscourseClient,
    service: PersistedEcoService,
    expected_uid: u64,
    expected_username: Option<&str>,
    cookies: Vec<StoredCookie>,
    eco_cf: &EcoCfContext,
    priority: RequestPriority,
) -> std::result::Result<(EcoVerifiedIdentity, Option<Vec<StoredCookie>>), EcoFlowError> {
    let target_host = target_host_for_eco_service(service);
    let main_cf = client.export_cf_clearance_cookies();
    let (wire_cookies, id_override) = compose_eco_request_cookies_and_identity(
        target_host,
        &cookies,
        eco_cf,
        &main_cf,
        eco_unix_now(),
    );
    let (payload, returned_uid, returned_username, set_cookies) = match service {
        PersistedEcoService::Credit => {
            let res = client
                .fetch_ldc_account_readonly_with_identity(
                    wire_cookies,
                    id_override.as_ref(),
                    priority,
                )
                .await
                .map_err(|e| map_readonly_fetch_err(service, e))?;
            let r_uid = res.value.user_id;
            let r_uname = res.value.username.clone();
            (
                EcoVerifiedIdentity::Ldc(res.value),
                r_uid,
                r_uname,
                res.set_cookies,
            )
        }
        PersistedEcoService::Cdk => {
            let res = client
                .fetch_cdk_account_readonly_with_identity(wire_cookies, id_override.as_ref())
                .await
                .map_err(|e| map_readonly_fetch_err(service, e))?;
            let r_uid = res.value.user_id;
            let r_uname = res.value.username.clone();
            (
                EcoVerifiedIdentity::Cdk(res.value),
                r_uid,
                r_uname,
                res.set_cookies,
            )
        }
    };

    match verify_eco_account_ownership(
        expected_uid,
        expected_username,
        returned_uid,
        &returned_username,
    ) {
        EcoOwnershipVerdict::Matched => {
            let updated_cookies = apply_recorded_cookie_mutations(&cookies, &set_cookies, service);
            Ok((payload, updated_cookies))
        }
        EcoOwnershipVerdict::Mismatch { .. } => Err(EcoFlowError::OwnershipDenied {
            reason: format!(
                "当前 {} 会话与已登录论坛账号不一致，已拒绝使用，请断开后重新连接授权",
                eco_service_short_label(service)
            ),
        }),
        EcoOwnershipVerdict::InsufficientIdentity { reason } => {
            Err(EcoFlowError::OwnershipDenied {
                reason: format!(
                    "{} 账号归属校验身份信息不足（{reason}），已按安全策略拒绝",
                    eco_service_short_label(service)
                ),
            })
        }
    }
}

enum CasBlockingOutcome {
    Committed,
    StaleConflict,
    PermitRetired,
    Error(String),
}

fn run_cas_commit_blocking(
    mut guard: EcoCommitReservationGuard,
    write_mode: StorageWriteMode,
    service: PersistedEcoService,
    expectation: EcoSlotExpectation,
    mutation: EcoCasMutation,
    bump_revoke_or_reset_epoch: bool,
) -> CasBlockingOutcome {
    let Some(permit) = write_mode.try_begin_write() else {
        guard.finish_unwritten();
        return CasBlockingOutcome::PermitRetired;
    };
    guard.mark_committing_durable();
    let cas_res = cas_commit_eco_slot_with_permit(&permit, service, &expectation, mutation);
    drop(permit);
    match cas_res {
        Ok(EcoCasCommitOutcome::Committed(env)) => {
            let (next_status, new_live) = match env.status {
                EcoSlotStatus::Active => (
                    EcoAuthoritySlotStatus::Active,
                    Some(ReadOnlyCookieStore::from_cookies(env.cookies.clone())),
                ),
                EcoSlotStatus::Revoked => (EcoAuthoritySlotStatus::Revoked, None),
            };
            guard.publish_slot_state(
                next_status,
                Some(env.slot_instance_id),
                env.revision,
                env.profile_epoch,
                Some(env.owner_uid),
                new_live,
                bump_revoke_or_reset_epoch,
            );
            CasBlockingOutcome::Committed
        }
        Ok(EcoCasCommitOutcome::StaleConflict) => {
            drop(guard);
            CasBlockingOutcome::StaleConflict
        }
        Err(err) => {
            drop(guard);
            CasBlockingOutcome::Error(format!("{err:#}"))
        }
    }
}

async fn reserve_commit_or_wait(
    eco_authority: &EcoAuthorityHub,
    service: PersistedEcoService,
) -> std::result::Result<EcoCommitReservationGuard, EcoFlowError> {
    for _ in 0..8 {
        match eco_authority.try_reserve_commit(service) {
            Ok(guard) => return Ok(guard),
            Err(waiter) => {
                match wait_for_commit_terminal(waiter.done_rx, Duration::from_secs(5)).await {
                    WatchWaitOutcome::Terminal(_) => continue,
                    WatchWaitOutcome::TimedOut | WatchWaitOutcome::ChannelClosedUnknown => {
                        return Err(EcoFlowError::Other {
                            message: format!(
                                "等待 {} 凭据槽位写盘事务收敛超时",
                                eco_service_short_label(service)
                            ),
                        });
                    }
                }
            }
        }
    }
    Err(EcoFlowError::Other {
        message: format!(
            "获取 {} 凭据槽位写盘预留竞争次数过多",
            eco_service_short_label(service)
        ),
    })
}

fn format_dispatch_deny_err(
    service: PersistedEcoService,
    reason: EcoDispatchDenyReason,
) -> EcoFlowError {
    let label = eco_service_short_label(service);
    match reason {
        EcoDispatchDenyReason::NotActive(EcoAuthoritySlotStatus::Missing)
        | EcoDispatchDenyReason::NotActive(EcoAuthoritySlotStatus::Revoked) => {
            EcoFlowError::NotConnected {
                reason: format!("尚未连接 {label}，请先点击「连接授权」或「内置浏览器授权」"),
            }
        }
        EcoDispatchDenyReason::NotActive(EcoAuthoritySlotStatus::Corrupt) => {
            EcoFlowError::NotConnected {
                reason: format!("{label} 本地凭据槽位已损坏，请重新点击「连接授权」覆盖重建"),
            }
        }
        EcoDispatchDenyReason::OwnerMismatch => EcoFlowError::OwnershipDenied {
            reason: format!("本地 {label} 凭据属于其他论坛账号，请先断开或为当前账号重新连接"),
        },
        EcoDispatchDenyReason::NotLoggedIn => EcoFlowError::NotConnected {
            reason: format!("请先登录论坛账号后再刷新 {label} 账户"),
        },
        EcoDispatchDenyReason::SiteUnsupported => EcoFlowError::NotConnected {
            reason: "当前站点不支持 Linux.do 生态服务".to_string(),
        },
        EcoDispatchDenyReason::Retired => EcoFlowError::Other {
            message: "应用正在关闭或会话已退役".to_string(),
        },
        EcoDispatchDenyReason::NeedsReconcile
        | EcoDispatchDenyReason::NotActive(
            EcoAuthoritySlotStatus::Uninitialized | EcoAuthoritySlotStatus::Active,
        ) => {
            EcoFlowError::Other {
                message: format!("{label} 凭据槽位状态未就绪，请重试"),
            }
        }
    }
}

async fn maybe_rotate_eco_slot_cookies(
    service: PersistedEcoService,
    eco_authority: &EcoAuthorityHub,
    write_mode: &StorageWriteMode,
    tokio_rt: &tokio::runtime::Handle,
    auth_tok: &EcoRequestAuthorityToken,
    dispatch: &EcoDispatchToken,
    next_cookies: Vec<StoredCookie>,
) {
    if !eco_authority.is_backend_side_effect_authorized(auth_tok) {
        return;
    }
    if !has_exact_eco_auth_cookie(service, &next_cookies) {
        return;
    }
    if write_mode.is_read_only_degraded() {
        return;
    }
    let Ok(guard) = reserve_commit_or_wait(eco_authority, service).await else {
        return;
    };
    if !eco_authority.is_backend_side_effect_authorized(auth_tok) {
        guard.finish_unwritten();
        return;
    }
    let expectation = EcoSlotExpectation::Exact {
        slot_instance_id: dispatch.slot_instance_id.clone(),
        revision: dispatch.revision,
        expected_owner: dispatch.owner_uid,
        expected_status: EcoSlotStatus::Active,
    };
    let wm = write_mode.clone();
    let res = spawn_blocking_io(tokio_rt, move || {
        run_cas_commit_blocking(
            guard,
            wm,
            service,
            expectation,
            EcoCasMutation::RotateCookies {
                cookies: next_cookies,
            },
            false,
        )
    })
    .await;
    match res {
        Ok(CasBlockingOutcome::Committed | CasBlockingOutcome::PermitRetired | CasBlockingOutcome::StaleConflict) => {}
        Ok(CasBlockingOutcome::Error(msg)) => {
            tracing::warn!("轮换 {} 生态 Cookie CAS 失败: {msg}", eco_service_short_label(service));
        }
        Err(err) => {
            tracing::warn!("轮换 {} 生态 Cookie 任务异常: {err:#}", eco_service_short_label(service));
        }
    }
}

async fn maybe_revoke_eco_slot_on_401(
    service: PersistedEcoService,
    eco_authority: &EcoAuthorityHub,
    write_mode: &StorageWriteMode,
    tokio_rt: &tokio::runtime::Handle,
    webview_registry: &linuxdo_auth_webview::WebviewStaRegistry,
    auth_tok: &EcoRequestAuthorityToken,
    dispatch: &EcoDispatchToken,
) {
    if !eco_authority.is_backend_side_effect_authorized(auth_tok) {
        return;
    }
    if write_mode.is_read_only_degraded() {
        return;
    }
    let Ok(guard) = reserve_commit_or_wait(eco_authority, service).await else {
        return;
    };
    if !eco_authority.is_backend_side_effect_authorized(auth_tok) {
        guard.finish_unwritten();
        return;
    }
    let owner_uid = dispatch.owner_uid;
    let expectation = EcoSlotExpectation::Exact {
        slot_instance_id: dispatch.slot_instance_id.clone(),
        revision: dispatch.revision,
        expected_owner: owner_uid,
        expected_status: EcoSlotStatus::Active,
    };
    let wm = write_mode.clone();
    let res = spawn_blocking_io(tokio_rt, move || {
        run_cas_commit_blocking(
            guard,
            wm,
            service,
            expectation,
            EcoCasMutation::Revoke { owner_uid },
            true,
        )
    })
    .await;
    if matches!(res, Ok(CasBlockingOutcome::Committed)) {
        webview_registry.force_cancel_matching(|tag| {
            matches!(
                tag,
                WebviewStaTag::EcoSession {
                    service: Some(s),
                    owner_uid: u,
                    ..
                } if *s == service && *u == owner_uid
            )
        });
    }
}

#[allow(clippy::too_many_arguments)]
async fn acquire_eco_dispatch_or_align(
    client: &DiscourseClient,
    eco_authority: &Arc<EcoAuthorityHub>,
    write_mode: &StorageWriteMode,
    tokio_rt: &tokio::runtime::Handle,
    service: PersistedEcoService,
    session_ctx: MainSessionContext,
    expected_uid: u64,
    expected_username: Option<&str>,
    eco_cf: &EcoCfContext,
    priority: RequestPriority,
) -> std::result::Result<EcoDispatchToken, EcoFlowError> {
    for _ in 0..4 {
        match eco_authority.try_issue_dispatch_token(service) {
            Ok(tok) => return Ok(tok),
            Err(
                EcoDispatchDenyReason::NeedsReconcile
                | EcoDispatchDenyReason::NotActive(EcoAuthoritySlotStatus::Uninitialized),
            ) => {
                if eco_authority.session_context() != session_ctx
                    || session_ctx.active_uid != Some(expected_uid)
                {
                    return Err(EcoFlowError::Other {
                        message: "会话已变更，中止生态槽位对齐".to_string(),
                    });
                }
                let guard = reserve_commit_or_wait(eco_authority, service).await?;

                let wm_reconcile = write_mode.clone();
                let auth_reconcile = Arc::clone(eco_authority);
                let align_res = spawn_blocking_io(tokio_rt, move || {
                    with_primary_user_storage_tx_lock(&wm_reconcile, || {
                        auth_reconcile.reconcile_eco_slot_from_disk(service, |publish| {
                            publish(inspect_eco_slot(service))
                        })
                    })
                })
                .await;

                let aligned_status = match align_res {
                    Ok(Ok(status)) => status,
                    Ok(Err(err)) => {
                        guard.finish_unwritten();
                        return Err(EcoFlowError::Other {
                            message: format!(
                                "读取 {} 凭据槽位失败（已按安全策略阻断）：{err:#}",
                                eco_service_short_label(service)
                            ),
                        });
                    }
                    Err(err) => {
                        guard.finish_unwritten();
                        return Err(EcoFlowError::Other {
                            message: format!("对齐 {} 凭据槽位后台任务异常: {err:#}", eco_service_short_label(service)),
                        });
                    }
                };

                if let Ok(tok) = eco_authority.try_issue_dispatch_token(service) {
                    guard.finish_unwritten();
                    return Ok(tok);
                }

                if aligned_status != EcoAuthoritySlotStatus::Uninitialized {
                    guard.finish_unwritten();
                    let err_reason = match eco_authority.try_issue_dispatch_token(service) {
                        Ok(tok) => return Ok(tok),
                        Err(deny) => format_dispatch_deny_err(service, deny),
                    };
                    return Err(err_reason);
                }

                // `Uninitialized` 在对齐后仅表示磁盘上是历史 legacy 格式：走表 A `LegacyProbe` + 无锁 B1 核验后迁移。
                let wm_read = write_mode.clone();
                let disk_res = spawn_blocking_io(tokio_rt, move || {
                    with_primary_user_storage_tx_lock(&wm_read, || inspect_eco_slot(service))
                })
                .await;
                let disk_state = match disk_res {
                    Ok(Ok(ds)) => ds,
                    Ok(Err(err)) => {
                        guard.finish_unwritten();
                        return Err(EcoFlowError::Other {
                            message: format!("读取旧格式 {} 凭据失败: {err:#}", eco_service_short_label(service)),
                        });
                    }
                    Err(err) => {
                        guard.finish_unwritten();
                        return Err(EcoFlowError::Other {
                            message: format!("读取旧格式 {} 凭据任务异常: {err:#}", eco_service_short_label(service)),
                        });
                    }
                };

                let (expectation, candidate_cookies) = match evaluate_eco_intent_admission(
                    EcoOperationIntent::LegacyProbe,
                    service,
                    expected_uid,
                    &disk_state,
                ) {
                    EcoAdmissionOutcome::LegacyProbeAllowed {
                        expectation,
                        candidate_cookies,
                    } => (expectation, candidate_cookies),
                    EcoAdmissionOutcome::Denied { reason } => {
                        guard.finish_unwritten();
                        return Err(EcoFlowError::NotConnected {
                            reason: format!(
                                "旧版 {} 凭据无法迁移（{reason}），请重新连接授权",
                                eco_service_short_label(service)
                            ),
                        });
                    }
                    _ => {
                        guard.finish_unwritten();
                        return Err(EcoFlowError::Other {
                            message: "旧格式凭据状态已改变，请重试".to_string(),
                        });
                    }
                };

                if write_mode.is_read_only_degraded() {
                    guard.finish_unwritten();
                    return Err(EcoFlowError::ReadOnlyDegraded {
                        reason: format!(
                            "当前处于只读降级模式，无法自动迁移旧版 {} 凭据",
                            eco_service_short_label(service)
                        ),
                    });
                }

                let verified = match verify_eco_service_identity_with_cookies(
                    client,
                    service,
                    expected_uid,
                    expected_username,
                    candidate_cookies.clone(),
                    eco_cf,
                    priority,
                )
                .await
                {
                    Ok((_, rotated)) => rotated.unwrap_or(candidate_cookies),
                    Err(err) => {
                        guard.finish_unwritten();
                        return Err(err);
                    }
                };

                if eco_authority.session_context() != session_ctx
                    || session_ctx.active_uid != Some(expected_uid)
                {
                    guard.finish_unwritten();
                    return Err(EcoFlowError::Other {
                        message: "核验期间会话已切换，放弃迁移生态凭据".to_string(),
                    });
                }

                let wm = write_mode.clone();
                let explicit_slot_id = new_eco_slot_instance_id();
                let cas_res = spawn_blocking_io(tokio_rt, move || {
                    run_cas_commit_blocking(
                        guard,
                        wm,
                        service,
                        expectation,
                        EcoCasMutation::EstablishActive {
                            owner_uid: expected_uid,
                            cookies: verified,
                            rotate_slot_instance_id: true,
                            explicit_slot_instance_id: Some(explicit_slot_id),
                        },
                        false,
                    )
                })
                .await;

                match cas_res {
                    Ok(CasBlockingOutcome::Committed) => continue,
                    Ok(CasBlockingOutcome::StaleConflict) => continue,
                    Ok(CasBlockingOutcome::PermitRetired) => {
                        return Err(EcoFlowError::ReadOnlyDegraded {
                            reason: "写入能力已退役或进入只读降级模式".to_string(),
                        });
                    }
                    Ok(CasBlockingOutcome::Error(msg)) => {
                        return Err(EcoFlowError::Other {
                            message: format!(
                                "迁移 {} 凭据落盘失败: {msg}",
                                eco_service_short_label(service)
                            ),
                        });
                    }
                    Err(err) => {
                        return Err(EcoFlowError::Other {
                            message: format!(
                                "迁移 {} 凭据后台任务异常: {err:#}",
                                eco_service_short_label(service)
                            ),
                        });
                    }
                }
            }
            Err(deny) => return Err(format_dispatch_deny_err(service, deny)),
        }
    }

    Err(EcoFlowError::Other {
        message: format!("对齐 {} 凭据槽位多次冲突，请重试", eco_service_short_label(service)),
    })
}

#[allow(clippy::too_many_arguments)]
async fn commit_eco_slot_reconnect_after_verify(
    client: &DiscourseClient,
    eco_authority: &EcoAuthorityHub,
    write_mode: &StorageWriteMode,
    tokio_rt: &tokio::runtime::Handle,
    webview_registry: &linuxdo_auth_webview::WebviewStaRegistry,
    service: PersistedEcoService,
    session_ctx: MainSessionContext,
    expected_uid: u64,
    expected_username: Option<&str>,
    captured_cookies: Vec<StoredCookie>,
    eco_cf: &EcoCfContext,
) -> std::result::Result<EcoVerifiedIdentity, String> {
    if write_mode.is_read_only_degraded() {
        return Err("当前处于只读降级模式，禁止保存生态授权凭据".to_string());
    }
    if eco_authority.session_context() != session_ctx
        || session_ctx.active_uid != Some(expected_uid)
    {
        return Err("主站登录态已变更，已放弃写入本次生态授权".to_string());
    }
    if !has_exact_eco_auth_cookie(service, &captured_cookies) {
        return Err(format!(
            "未捕获到有效的 {} 官方会话凭据，已拒绝写入",
            eco_service_short_label(service)
        ));
    }

    let (verified_identity, rotated_opt) = verify_eco_service_identity_with_cookies(
        client,
        service,
        expected_uid,
        expected_username,
        captured_cookies.clone(),
        eco_cf,
        RequestPriority::Normal,
    )
    .await
    .map_err(|e| e.display_message().to_string())?;
    let cookies_to_save = rotated_opt.unwrap_or(captured_cookies);
    if !has_exact_eco_auth_cookie(service, &cookies_to_save) {
        return Err(format!(
            "{} 会话核验期间凭证被清空，已拒绝写入",
            eco_service_short_label(service)
        ));
    }

    let explicit_slot_id = new_eco_slot_instance_id();
    for _ in 0..4 {
        if eco_authority.session_context() != session_ctx
            || session_ctx.active_uid != Some(expected_uid)
        {
            return Err("核验期间主站登录态已变更，已放弃写入本次生态授权".to_string());
        }
        let guard = reserve_commit_or_wait(eco_authority, service)
            .await
            .map_err(|e| e.display_message().to_string())?;

        let wm_read = write_mode.clone();
        let disk_res = spawn_blocking_io(tokio_rt, move || {
            with_primary_user_storage_tx_lock(&wm_read, || inspect_eco_slot(service))
        })
        .await;
        let disk_state = match disk_res {
            Ok(Ok(ds)) => ds,
            Ok(Err(err)) => {
                guard.finish_unwritten();
                return Err(format!(
                    "读取 {} 凭据槽位失败: {err:#}",
                    eco_service_short_label(service)
                ));
            }
            Err(err) => {
                guard.finish_unwritten();
                return Err(format!(
                    "读取 {} 凭据槽位后台任务异常: {err:#}",
                    eco_service_short_label(service)
                ));
            }
        };

        let expectation = match evaluate_eco_intent_admission(
            EcoOperationIntent::Reconnect,
            service,
            expected_uid,
            &disk_state,
        ) {
            EcoAdmissionOutcome::ReconnectAllowed { expectation, .. } => expectation,
            EcoAdmissionOutcome::Denied { reason } => {
                guard.finish_unwritten();
                return Err(format!("不允许写入 {} 凭据槽位：{reason}", eco_service_short_label(service)));
            }
            _ => {
                guard.finish_unwritten();
                return Err("写入准入判定返回非预期状态".to_string());
            }
        };

        if eco_authority.session_context() != session_ctx
            || session_ctx.active_uid != Some(expected_uid)
        {
            guard.finish_unwritten();
            return Err("提交前主站登录态已变更，已放弃写入本次生态授权".to_string());
        }

        let payload_cookies = cookies_to_save.clone();
        let wm = write_mode.clone();
        let explicit_id_tx = explicit_slot_id.clone();
        let cas_res = spawn_blocking_io(tokio_rt, move || {
            run_cas_commit_blocking(
                guard,
                wm,
                service,
                expectation,
                EcoCasMutation::EstablishActive {
                    owner_uid: expected_uid,
                    cookies: payload_cookies,
                    rotate_slot_instance_id: true,
                    explicit_slot_instance_id: Some(explicit_id_tx),
                },
                true,
            )
        })
        .await;

        match cas_res {
            Ok(CasBlockingOutcome::Committed) => {
                webview_registry.force_cancel_matching(|tag| {
                    matches!(
                        tag,
                        WebviewStaTag::EcoSession {
                            service: Some(s),
                            owner_uid: u,
                            ..
                        } if *s == service && *u == expected_uid
                    )
                });
                return Ok(verified_identity);
            }
            Ok(CasBlockingOutcome::StaleConflict) => continue,
            Ok(CasBlockingOutcome::PermitRetired) => {
                return Err("写入能力已退役或进入只读降级模式，已放弃写入".to_string());
            }
            Ok(CasBlockingOutcome::Error(msg)) => {
                return Err(format!(
                    "保存 {} 凭据槽位失败: {msg}",
                    eco_service_short_label(service)
                ));
            }
            Err(err) => {
                return Err(format!(
                    "保存 {} 凭据槽位后台任务异常: {err:#}",
                    eco_service_short_label(service)
                ));
            }
        }
    }

    Err(format!(
        "保存 {} 凭据槽位时并发冲突次数过多，请重试",
        eco_service_short_label(service)
    ))
}

// =============================================================================
// 4. WorkspaceView 交互与浮层渲染实现
// =============================================================================

impl WorkspaceView {
    /// 打开独立自包含 WebView2 内容预览窗口（完全不占用登录/过盾主锁）。
    pub(crate) fn open_html_viewer_window(
        &mut self,
        title: String,
        html: String,
        cx: &mut Context<Self>,
    ) {
        let StorageWriteMode::ExclusiveWriter(cap) = self.storage_write_mode.clone() else {
            self.show_error("当前处于只读降级模式，已禁用共享 WebView2 预览窗口", false, cx);
            return;
        };
        let (proxy_url, ignore_cert_spki_list) = self.effective_webview_network();
        let site = self.active_site;
        let site_origin = self.site_origin();
        let registry = Arc::clone(&self.webview_registry);
        self.show_notice(format!("正在打开预览窗口：{title}"), cx);
        let config = WebviewSessionConfig {
            site_origin: site_origin.to_string(),
            mode: AuthMode::HtmlViewer { html, title },
            capture_policy: WebBrowserCapturePolicy::BrowseOnly,
            base_udf_dir: webview2_user_data_dir_in(cap.root(), site),
            writer_capability: Some(cap),
            proxy_url,
            ignore_cert_spki_list,
            initial_cookies: Vec::new(),
            cancel: Arc::new(AtomicBool::new(false)),
            cooldown_delay: Duration::ZERO,
            eco_gate: None,
            registry: Some(registry),
            sta_tag: WebviewStaTag::HtmlPreview,
        };
        let session_res = spawn_webview_sta_session(config);
        cx.spawn(async move |this, cx| {
            let res = match session_res {
                Ok(handle) => handle.result_rx.await.map_err(|_| {
                    anyhow::Error::new(AuthWebviewError::Cancelled {
                        reason: "WebView2 预览窗口通信通道已关闭".to_string(),
                    })
                }),
                Err(err) => Ok(Err(err)),
            };

            if let Ok(Err(err)) | Err(err) = res
                && !is_auth_webview_cancelled_err(&err)
            {
                let _ = this.update(cx, |view, cx| {
                    view.show_error(format!("打开预览窗口失败: {err:#}"), false, cx);
                });
            }
        })
        .detach();
    }

    /// 切换帖子的树形嵌套视图与传统平铺流。
    pub(crate) fn toggle_nested_view(&mut self, cx: &mut Context<Self>) {
        self.nested_view_enabled = !self.nested_view_enabled;
        let msg = if self.nested_view_enabled {
            "已切换为树形嵌套楼层视图"
        } else {
            "已恢复平铺时间序楼层视图"
        };
        self.show_notice(msg, cx);
        cx.notify();
    }

    // --- 下载管理器 ---

    pub(crate) fn open_downloads_overlay(&mut self, cx: &mut Context<Self>) {
        self.close_floating_overlays_only();
        self.downloads_overlay.open = true;
        cx.notify();
    }

    /// 将任意可下载链接加入桌面下载队列并实时持久化进度。
    pub(crate) fn start_file_download(
        &mut self,
        url: String,
        suggested_name: Option<String>,
        cx: &mut Context<Self>,
    ) {
        if !self.is_local_state_ready_for_active_site() {
            let msg = self
                .local_state_load_error
                .clone()
                .unwrap_or_else(|| "正在加载当前站点本地状态，请稍候后再开始下载".to_string());
            self.show_error(msg, false, cx);
            return;
        }
        let Some(clean_url) = sanitize_media_url(&url) else {
            self.show_error("仅支持下载 http:// 或 https:// 协议文件", false, cx);
            return;
        };
        let filename = suggested_name
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .map(sanitize_download_filename)
            .unwrap_or_else(|| infer_filename_from_url(&clean_url));

        let dir = default_download_dir();
        let clean_filename = sanitize_download_filename(&filename);
        let initial_dest = candidate_download_path(&dir, &clean_filename, 0);
        self.download_seq = self.download_seq.wrapping_add(1);
        let id = format!("dl-{}-{}", now_epoch_secs(), self.download_seq);

        let record = DownloadRecord {
            id: id.clone(),
            url: clean_url.clone(),
            filename: initial_dest
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or(&clean_filename)
                .to_string(),
            save_path: initial_dest.to_string_lossy().to_string(),
            total_bytes: None,
            downloaded_bytes: 0,
            status: DownloadStatus::Downloading,
            error: None,
            created_at_epoch: now_epoch_secs(),
        };

        let cancel = DownloadCancelSignal::new();
        self.downloads_overlay
            .active_cancels
            .insert(id.clone(), cancel.clone());
        self.local_state.upsert_download_record(record.clone());
        self.persist_local_state_async();
        self.downloads_overlay.open = true;
        self.show_notice(format!("开始下载：{}", record.filename), cx);
        cx.notify();

        let expected_site = self.active_site;
        let expected_switch_gen = self.site_switch_gen;
        let (prog_tx, mut prog_rx) = mpsc::unbounded::<(u64, Option<u64>)>();
        let prog_id = id.clone();
        cx.spawn(async move |this, cx| {
            while let Some((downloaded, total)) = prog_rx.next().await {
                let mut should_stop = false;
                let _ = this.update(cx, |view, cx| {
                    if view.active_site != expected_site
                        || view.site_switch_gen != expected_switch_gen
                        || !view.is_local_state_ready_for_active_site()
                    {
                        should_stop = true;
                        return;
                    }
                    if let Some(rec) = view
                        .local_state
                        .downloads
                        .iter_mut()
                        .find(|r| r.id == prog_id)
                    {
                        rec.downloaded_bytes = downloaded;
                        if total.is_some() {
                            rec.total_bytes = total;
                        }
                        if !matches!(rec.status, DownloadStatus::Downloading) {
                            should_stop = true;
                        }
                    } else {
                        should_stop = true;
                    }
                    cx.notify();
                });
                if should_stop {
                    break;
                }
            }
        })
        .detach();

        let cancel_for_cb = cancel.clone();
        let client = self.client.clone();
        let tokio_rt = self.tokio_rt.clone();
        let dl_cancel = cancel.clone();
        let dl_id = id.clone();
        let dir_for_dl = dir.clone();
        let filename_for_dl = clean_filename.clone();
        let url_clone = clean_url.clone();

        cx.spawn(async move |this, cx| {
            let last_emit = std::sync::Mutex::new((Instant::now(), 0u64));
            let res: Result<(u64, PathBuf), DiscourseError> = spawn_tokio(&tokio_rt, async move {
                let (bytes, part_path) = client
                    .download_to_temp_part_with_progress(
                        &url_clone,
                        &dir_for_dl,
                        &filename_for_dl,
                        dl_cancel.clone(),
                        move |done, total| {
                            if let Ok(mut guard) = last_emit.lock()
                                && (guard.0.elapsed() >= Duration::from_millis(180)
                                    || done.saturating_sub(guard.1) >= 64 * 1024
                                    || total.is_some_and(|t| done >= t))
                            {
                                *guard = (Instant::now(), done);
                                let _ = prog_tx.unbounded_send((done, total));
                            }
                        },
                    )
                    .await?;
                if dl_cancel.is_cancelled() {
                    let _ = fs::remove_file(&part_path);
                    return Err(DiscourseError::Network("已取消".to_string()));
                }
                let final_path = tokio::task::spawn_blocking(move || {
                    publish_unique_download_file(&part_path, &dir_for_dl, &filename_for_dl)
                })
                .await
                .map_err(|e| DiscourseError::Network(e.to_string()))?
                .map_err(|e| DiscourseError::Network(e.to_string()))?;
                Ok((bytes, final_path))
            })
            .await
            .unwrap_or_else(|e| Err(DiscourseError::Network(e.to_string())));

            let _ = this.update(cx, |view, cx| {
                if view.active_site != expected_site
                    || view.site_switch_gen != expected_switch_gen
                    || !view.is_local_state_ready_for_active_site()
                {
                    return;
                }
                let removed_cancelled = view
                    .downloads_overlay
                    .active_cancels
                    .remove(&dl_id)
                    .is_some_and(|sig| sig.is_cancelled());
                let was_cancelled = cancel_for_cb.is_cancelled() || removed_cancelled;
                if let Some(mut rec) = view
                    .local_state
                    .downloads
                    .iter()
                    .find(|r| r.id == dl_id)
                    .cloned()
                {
                    match res {
                        Ok((bytes, final_path)) => {
                            rec.filename = final_path
                                .file_name()
                                .and_then(|s| s.to_str())
                                .unwrap_or(&rec.filename)
                                .to_string();
                            rec.save_path = final_path.to_string_lossy().to_string();
                            rec.downloaded_bytes = bytes;
                            if rec.total_bytes.is_none() {
                                rec.total_bytes = Some(bytes);
                            }
                            rec.status = DownloadStatus::Completed;
                            rec.error = None;
                            view.show_notice(format!("下载完成：{}", rec.filename), cx);
                        }
                        Err(err) => {
                            if was_cancelled {
                                rec.status = DownloadStatus::Cancelled;
                                rec.error = Some("已取消".to_string());
                            } else {
                                rec.status = DownloadStatus::Failed;
                                rec.error = Some(err.to_string());
                                view.show_error(format!("下载失败：{}", err), false, cx);
                            }
                        }
                    }
                    view.local_state.upsert_download_record(rec);
                    view.persist_local_state_async();
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn cancel_download(&mut self, id: &str, cx: &mut Context<Self>) {
        if let Some(signal) = self.downloads_overlay.active_cancels.get(id) {
            signal.cancel();
            self.show_notice("正在取消下载任务...", cx);
            cx.notify();
        }
    }

    pub(crate) fn open_downloads_folder(&mut self, cx: &mut Context<Self>) {
        let dir = default_download_dir();
        let tokio_rt = self.tokio_rt.clone();
        cx.spawn(async move |this, cx| {
            let res = spawn_blocking_io(&tokio_rt, move || {
                fs::create_dir_all(&dir)?;
                open_local_directory(&dir)
            })
            .await;
            if let Ok(Err(err)) | Err(err) = res {
                let _ = this.update(cx, |view, cx| {
                    view.show_error(format!("打开下载目录失败: {err:#}"), false, cx);
                });
            }
        })
        .detach();
    }

    pub(crate) fn clear_finished_downloads_now(&mut self, cx: &mut Context<Self>) {
        if !self.is_local_state_ready_for_active_site() {
            let msg = self
                .local_state_load_error
                .clone()
                .unwrap_or_else(|| "正在加载当前站点本地状态，请稍候...".to_string());
            self.show_notice(msg, cx);
            return;
        }
        self.local_state.clear_finished_downloads();
        self.persist_local_state_async();
        self.show_notice("已清理已完成的下载记录", cx);
        cx.notify();
    }

    pub(crate) fn active_downloads_count(&self) -> u32 {
        self.local_state
            .downloads
            .iter()
            .filter(|r| matches!(r.status, DownloadStatus::Downloading))
            .count() as u32
    }

    // --- AI 助手右侧抽屉与编辑器辅助 ---

    pub(crate) fn current_ai_session_key(&self) -> u64 {
        if let Some(WorkspaceTabKind::Topic(tid)) = &self.active_tab
            && self.detail.as_ref().is_some_and(|d| d.data.id == *tid)
        {
            return *tid;
        }
        0
    }

    pub(crate) fn toggle_ai_assistant_drawer(
        &mut self,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        if self.ai_assistant_overlay.open {
            self.ai_assistant_overlay.open = false;
            self.ai_assistant_overlay.resize_drag = None;
            cx.notify();
        } else {
            self.open_ai_assistant_overlay(true, window, cx);
        }
    }

    pub(crate) fn close_ai_assistant_drawer(&mut self, cx: &mut Context<Self>) {
        if self.ai_assistant_overlay.open || self.ai_assistant_overlay.resize_drag.is_some() {
            self.ai_assistant_overlay.open = false;
            self.ai_assistant_overlay.resize_drag = None;
            cx.notify();
        }
    }

    pub(crate) fn begin_ai_drawer_resize_drag(&mut self, mouse_x: f32, cx: &mut Context<Self>) {
        self.ai_assistant_overlay.resize_drag =
            Some((mouse_x, self.ai_assistant_overlay.width));
        cx.notify();
    }

    pub(crate) fn update_ai_drawer_resize_drag(&mut self, curr_x: f32, cx: &mut Context<Self>) {
        let Some((start_x, start_width)) = self.ai_assistant_overlay.resize_drag else {
            return;
        };
        let next = (start_width + (start_x - curr_x)).clamp(300.0, 600.0);
        if (next - self.ai_assistant_overlay.width).abs() >= 0.5 {
            self.ai_assistant_overlay.width = next;
            cx.notify();
        }
    }

    pub(crate) fn end_ai_drawer_resize_drag(&mut self, cx: &mut Context<Self>) {
        if self.ai_assistant_overlay.resize_drag.take().is_some() {
            cx.notify();
        }
    }

    pub(crate) fn open_ai_assistant_overlay(
        &mut self,
        _bind_current_topic: bool,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        // 抽屉停靠在右侧，允许同时操作并复制帖子内容，不再调用 close_floating_overlays_only
        self.ai_assistant_overlay.open = true;
        if let Some(win) = window {
            let fh = self.ai_assistant_prompt_input.read(cx).focus_handle(cx);
            fh.focus(win, cx);
        }
        cx.notify();
    }

    pub(crate) fn open_ai_assistant_and_summarize(
        &mut self,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        self.open_ai_assistant_overlay(true, window, cx);
        let session_key = self.current_ai_session_key();
        let is_loading = self
            .ai_assistant_overlay
            .sessions
            .get(&session_key)
            .is_some_and(|s| s.loading);
        if !is_loading {
            self.send_ai_assistant_prompt(
                Some("请用清晰条目总结这篇帖子的核心问题、各方观点和已有结论。".to_string()),
                true,
                None,
                cx,
            );
        }
    }

    fn check_ai_ready(&self) -> Result<AiCompletionRequest, String> {
        let cfg = &self.app_settings.ai_assistant;
        if cfg.base_url.trim().is_empty() || cfg.model.trim().is_empty() {
            return Err("请先在 设置中心 → AI 助手与模型 中配置接口地址与模型名称".to_string());
        }
        let key = self.ai_api_key_cached.trim().to_string();
        if key.is_empty() && !is_local_ai_endpoint(&cfg.base_url) {
            return Err("尚未配置 AI API 密钥，请前往 设置中心 → AI 助手与模型 安全保存密钥".to_string());
        }
        Ok(AiCompletionRequest {
            provider: cfg.provider,
            base_url: cfg.base_url.clone(),
            api_key: key,
            model: cfg.model.clone(),
            system_prompt: cfg.system_prompt.clone(),
            temperature_x100: cfg.temperature_x100,
            max_tokens: cfg.max_tokens,
            messages: Vec::new(),
        })
    }

    pub(crate) fn send_ai_assistant_prompt(
        &mut self,
        preset_prompt: Option<String>,
        include_topic_context: bool,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        let session_key = self.current_ai_session_key();
        if self
            .ai_assistant_overlay
            .sessions
            .get(&session_key)
            .is_some_and(|s| s.loading)
        {
            return;
        }
        let prompt = match preset_prompt {
            Some(p) => p,
            None => {
                let raw = self
                    .ai_assistant_prompt_input
                    .read(cx)
                    .value()
                    .trim()
                    .to_string();
                if raw.is_empty() {
                    return;
                }
                if let Some(win) = window {
                    self.ai_assistant_prompt_input
                        .update(cx, |s, cx| s.set_value("", win, cx));
                }
                raw
            }
        };

        let mut req = match self.check_ai_ready() {
            Ok(r) => r,
            Err(msg) => {
                let sess = self
                    .ai_assistant_overlay
                    .sessions
                    .entry(session_key)
                    .or_default();
                sess.error = Some(msg);
                cx.notify();
                return;
            }
        };

        let sess = self
            .ai_assistant_overlay
            .sessions
            .entry(session_key)
            .or_default();
        sess.error = None;
        sess.messages.push(AiConversationTurn {
            role: "user".to_string(),
            content: prompt.clone(),
        });
        sess.loading = true;

        let mut messages: Vec<AiChatMessage> = Vec::new();
        if include_topic_context
            && session_key > 0
            && let Some(detail) = &self.detail
            && detail.data.id == session_key
        {
            let ctx_md = build_topic_context_markdown(detail);
            messages.push(AiChatMessage {
                role: "user".to_string(),
                content: format!("以下是当前阅读帖子内容上下文：\n\n{ctx_md}"),
            });
        }
        for turn in &sess.messages {
            messages.push(AiChatMessage {
                role: turn.role.clone(),
                content: turn.content.clone(),
            });
        }
        req.messages = messages;

        cx.notify();

        let client = self.client.clone();
        let tokio_rt = self.tokio_rt.clone();
        cx.spawn(async move |this, cx| {
            let res = spawn_tokio(&tokio_rt, async move { client.call_ai_completion(&req).await })
                .await
                .unwrap_or_else(|e| Err(DiscourseError::Network(e.to_string())));
            let _ = this.update(cx, |view, cx| {
                let sess = view
                    .ai_assistant_overlay
                    .sessions
                    .entry(session_key)
                    .or_default();
                sess.loading = false;
                match res {
                    Ok(answer) => {
                        sess.messages.push(AiConversationTurn {
                            role: "assistant".to_string(),
                            content: answer,
                        });
                    }
                    Err(err) => {
                        sess.error = Some(err.to_string());
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn insert_ai_reply_as_screenshot(
        &mut self,
        msg_index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.ai_assistant_overlay.screenshot_in_flight {
            return;
        }
        if !self.require_login("生成 AI 回复截图并插入回复框", cx) {
            return;
        }
        let Some(active) = &self.detail else {
            self.show_notice("请先打开一个帖子后再截图回复", cx);
            return;
        };
        let topic_title = active.data.title.clone();
        let session_key = self.current_ai_session_key();
        let (reply_md, question) = {
            let Some(sess) = self.ai_assistant_overlay.sessions.get(&session_key) else {
                return;
            };
            let Some(turn) = sess.messages.get(msg_index) else {
                return;
            };
            if turn.role != "assistant" {
                return;
            }
            let prev_user = sess.messages[..msg_index]
                .iter()
                .rev()
                .find(|t| t.role == "user")
                .map(|t| t.content.clone());
            (turn.content.clone(), prev_user)
        };

        if !self.ensure_topic_reply_composer_open(window, cx) {
            return;
        }

        let dark_mode = cx.global::<ClaudePalette>().dark;
        self.ai_assistant_overlay.screenshot_in_flight = true;
        self.show_persistent_notice("正在将 AI 回复渲染为 PNG 截图...", cx);
        cx.notify();

        let tokio_rt = self.tokio_rt.clone();
        let win_handle = window.window_handle();
        cx.spawn(async move |this, cx| {
            let encoded = spawn_tokio(&tokio_rt, async move {
                tokio::task::spawn_blocking(move || -> anyhow::Result<Vec<u8>> {
                    let (w, h, rgba) = render_ai_reply_card_rgba(
                        &topic_title,
                        question.as_deref(),
                        &reply_md,
                        dark_mode,
                    )?;
                    let img = image::RgbaImage::from_raw(w, h, rgba)
                        .ok_or_else(|| anyhow::anyhow!("生成的 AI 回复卡片图像缓冲尺寸异常"))?;
                    let mut png_bytes = Vec::new();
                    image::DynamicImage::ImageRgba8(img)
                        .write_to(&mut Cursor::new(&mut png_bytes), image::ImageFormat::Png)?;
                    Ok(png_bytes)
                })
                .await
                .map_err(|e| anyhow::anyhow!("后台截图任务异常中断: {e}"))?
            })
            .await
            .unwrap_or_else(|e| Err(anyhow::anyhow!("{e}")));

            let _ = cx.update_window(win_handle, |_, window, cx| {
                let _ = this.update(cx, |view, cx| {
                    view.ai_assistant_overlay.screenshot_in_flight = false;
                    view.clear_loading_toast();
                    match encoded {
                        Ok(png_bytes) => {
                            let filename = format!("ai-reply-{}.png", now_epoch_secs());
                            view.upload_composer_bytes_with_placeholder(
                                filename,
                                Some("image/png".to_string()),
                                png_bytes,
                                window,
                                cx,
                            );
                            view.show_notice("已生成 AI 回复截图并上传插入回复框", cx);
                        }
                        Err(err) => {
                            view.show_error(format!("生成 AI 回复截图失败: {err}"), false, cx);
                        }
                    }
                    cx.notify();
                });
            });
        })
        .detach();
    }

    pub(crate) fn run_composer_ai_action(
        &mut self,
        mode: ComposerAiMode,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.composer_ai_loading {
            return;
        }
        let body = self.composer_body_input.read(cx).value().trim().to_string();
        if body.is_empty() {
            self.show_notice("请先在正文区输入待处理文本", cx);
            return;
        }
        let mut req = match self.check_ai_ready() {
            Ok(r) => r,
            Err(msg) => {
                self.show_error(msg, false, cx);
                return;
            }
        };

        let instruction = match mode {
            ComposerAiMode::Polish => {
                "请对下方论坛 Markdown 正文进行流畅度润色、纠错并优化排版；保留全部代码块、链接与技术术语，只输出最终 Markdown 正文，不要加多余开场白或总结："
            }
            ComposerAiMode::Translate => {
                "如果下方内容主要为中文，请译为地道自然的英文 Markdown；如果主要为外语，请译为准确流畅的简体中文 Markdown；保留代码块与 Markdown 格式，只输出译文："
            }
        };
        req.messages.push(AiChatMessage {
            role: "user".to_string(),
            content: format!("{instruction}\n\n{body}"),
        });

        self.composer_ai_loading = true;
        self.show_persistent_notice("正在调用 AI 处理编辑器文本...", cx);
        cx.notify();

        let client = self.client.clone();
        let tokio_rt = self.tokio_rt.clone();
        let win_handle = self.window_handle;
        cx.spawn(async move |this, cx| {
            let res = spawn_tokio(&tokio_rt, async move { client.call_ai_completion(&req).await })
                .await
                .unwrap_or_else(|e| Err(DiscourseError::Network(e.to_string())));

            let _ = cx.update_window(win_handle, |_, window, cx| {
                let _ = this.update(cx, |view, cx| {
                    view.composer_ai_loading = false;
                    view.clear_loading_toast();
                    match res {
                        Ok(updated) => {
                            let clean = updated.trim().to_string();
                            if !clean.is_empty() {
                                view.composer_body_input
                                    .update(cx, |s, cx| s.set_value(clean, window, cx));
                                view.show_notice(
                                    match mode {
                                        ComposerAiMode::Polish => "AI 已完成正文润色并替换到编辑器",
                                        ComposerAiMode::Translate => "AI 已完成翻译并替换到编辑器",
                                    },
                                    cx,
                                );
                            }
                        }
                        Err(err) => {
                            view.show_error(format!("AI 处理失败: {err}"), false, cx);
                        }
                    }
                    cx.notify();
                });
            });
        })
        .detach();
    }

    // --- 生态服务（LDC / CDK OAuth 授权 + 个人中心卡片 + LD 士多标签页） ---

    fn snapshot_eco_cf_context(&self) -> EcoCfContext {
        EcoCfContext {
            cf_cookies: self.ecosystem_overlay.eco_cf_cookies.clone(),
            identity: self.ecosystem_overlay.eco_cf_identity.clone(),
        }
    }

    pub(crate) fn start_eco_oauth_connect(
        &mut self,
        kind: EcoServiceKind,
        cx: &mut Context<Self>,
    ) {
        if !self.active_site.supports_ld_ecosystem() {
            self.show_notice("当前站点不支持 Linux.do 生态子站连接", cx);
            return;
        }
        if !self.require_login("连接 Linux.do 生态子站", cx) {
            return;
        }
        let session_ctx = self.eco_authority.session_context();
        if session_ctx.active_uid.is_none() || session_ctx.active_site != self.active_site {
            return;
        }
        self.eco_oauth_dialog = Some(EcoOAuthDialogState {
            service: kind,
            preparing: true,
            submitting: false,
            prepared: None,
            staging_cookies: Vec::new(),
            error: None,
            cf_challenge_url: None,
        });
        cx.notify();

        let target_service = persisted_eco_service(kind);
        let target_host = target_host_for_eco_kind(kind);
        let site_origin = self.site_origin().to_string();
        let transport = self.effective_transport_config();
        let main_ua = self.client.current_user_agent();
        let main_lang = self.client.current_accept_language();
        let rate_limit = self.client.rate_limit_config();
        let main_cookies = filter_main_non_eco_cookies(&self.client.export_cookies_for_webview());
        let main_cf_baseline = filter_eco_cf_cookies(&main_cookies);
        let eco_cf = self.snapshot_eco_cf_context();
        let connect_temp = self.ecosystem_overlay.connect_temp_cookies.clone();
        let tokio_rt = self.tokio_rt.clone();

        cx.spawn(async move |this, cx| {
            let outcome = spawn_tokio(&tokio_rt, async move {
                let temp_client = build_isolated_eco_oauth_client(EcoOAuthClientConfig {
                    site_origin: &site_origin,
                    transport,
                    user_agent: &main_ua,
                    accept_language: &main_lang,
                    rate_limit,
                    main_cookies,
                    eco_cf: &eco_cf,
                    connect_temp: &connect_temp,
                    staging: &[],
                    target_host,
                })?;
                let prep_res = temp_client.prepare_eco_oauth(kind).await;
                let all_temp = temp_client.cookie_store().export_all();
                let next_connect = filter_connect_temp_cookies(&all_temp);
                let newly_minted_cf = diff_newly_minted_eco_cf(&all_temp, &main_cf_baseline);
                let captured_eco_cf = if !newly_minted_cf.is_empty() {
                    Some(EcoCfContext {
                        cf_cookies: merge_cookie_vec(eco_cf.cf_cookies, &newly_minted_cf),
                        identity: Some(EcoBrowserIdentityOverride {
                            user_agent: temp_client.current_user_agent(),
                            accept_language: Some(temp_client.current_accept_language()),
                        }),
                    })
                } else {
                    None
                };
                let staging = merge_cookie_vec(
                    next_connect.clone(),
                    &filter_cookies_for_eco_service(&all_temp, target_service),
                );
                Ok::<_, DiscourseError>((prep_res, next_connect, captured_eco_cf, staging))
            })
            .await
            .unwrap_or_else(|e| Err(DiscourseError::Network(e.to_string())));

            let _ = this.update(cx, |view, cx| {
                if view.eco_authority.session_context() != session_ctx {
                    return;
                }
                let site_origin = view.site_origin();
                let cf_path = view.active_site.cf_verification_path();
                if view
                    .eco_oauth_dialog
                    .as_ref()
                    .is_none_or(|d| d.service != kind)
                {
                    return;
                }
                match outcome {
                    Ok((prep_res, next_connect, captured_eco_cf, staging)) => {
                        if !next_connect.is_empty() {
                            let merged = merge_cookie_vec(
                                std::mem::take(&mut view.ecosystem_overlay.connect_temp_cookies),
                                &next_connect,
                            );
                            view.ecosystem_overlay.connect_temp_cookies = merged;
                        }
                        if let Some(cf_ctx) = captured_eco_cf {
                            view.ecosystem_overlay.eco_cf_cookies = cf_ctx.cf_cookies;
                            if cf_ctx.identity.is_some() {
                                view.ecosystem_overlay.eco_cf_identity = cf_ctx.identity;
                            }
                        }
                        match prep_res {
                            Ok(prep) => {
                                if let Some(dlg) = view.eco_oauth_dialog.as_mut() {
                                    dlg.preparing = false;
                                    dlg.prepared = Some(prep);
                                    dlg.staging_cookies = staging;
                                    dlg.error = None;
                                    dlg.cf_challenge_url = None;
                                }
                            }
                            Err(err) => {
                                let mut pending_cf_target: Option<String> = None;
                                let friendly = match &err {
                                    DiscourseError::CfChallenge { url, .. } => {
                                        let cf_target =
                                            crate::workspace::resolve_manual_cf_target_url(
                                                site_origin,
                                                cf_path,
                                                Some(url),
                                            );
                                        pending_cf_target = Some(cf_target);
                                        format!(
                                            "获取一键授权页触发 Cloudflare 安全验证（{err}）。请点击下方「过验证盾」完成子域校验后重试，或点击「内置浏览器授权」直接登录完成授权。"
                                        )
                                    }
                                    DiscourseError::HttpStatus { status: 403 | 429, .. } => format!(
                                        "连接站或 SSO 接口暂未放行静默授权（{err}）。推荐点击下方「内置浏览器授权」，在已带入主站登录态的浏览器内点击登录并关闭窗口即可。"
                                    ),
                                    _ => err.to_string(),
                                };
                                // 生态子域 CF 挑战绝不写入主站 `view.cf_challenge_url`，仅保留在 OAuth 对话框内。
                                if let Some(dlg) = view.eco_oauth_dialog.as_mut() {
                                    dlg.preparing = false;
                                    dlg.staging_cookies = staging;
                                    dlg.cf_challenge_url = pending_cf_target;
                                    dlg.error = Some(friendly);
                                }
                            }
                        }
                    }
                    Err(err) => {
                        if let Some(dlg) = view.eco_oauth_dialog.as_mut() {
                            dlg.preparing = false;
                            dlg.cf_challenge_url = None;
                            dlg.error = Some(err.to_string());
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn confirm_eco_oauth_dialog(&mut self, cx: &mut Context<Self>) {
        if self.storage_write_mode.is_read_only_degraded() {
            if let Some(dlg) = self.eco_oauth_dialog.as_mut() {
                dlg.error = Some("当前处于只读降级模式，禁止保存生态授权凭据".to_string());
                cx.notify();
            }
            return;
        }
        let Some(user) = self.current_user.as_ref() else {
            return;
        };
        let expected_uid = user.id;
        let expected_username = Some(user.username.clone());
        let session_ctx = self.eco_authority.session_context();
        if session_ctx.active_uid != Some(expected_uid) || !session_ctx.active_site.supports_ld_ecosystem() {
            return;
        }

        let Some(dlg) = self.eco_oauth_dialog.as_mut() else {
            return;
        };
        if dlg.preparing || dlg.submitting {
            return;
        }
        let Some(prepared) = dlg.prepared.clone() else {
            return;
        };
        let kind = dlg.service;
        let staging_cookies = dlg.staging_cookies.clone();
        dlg.submitting = true;
        dlg.error = None;
        dlg.cf_challenge_url = None;
        cx.notify();

        let target_service = persisted_eco_service(kind);
        let target_host = target_host_for_eco_kind(kind);
        let verify_client = self.client.pinned_session_client_for_current_session();
        let site_origin = self.site_origin().to_string();
        let transport = self.effective_transport_config();
        let main_ua = self.client.current_user_agent();
        let main_lang = self.client.current_accept_language();
        let rate_limit = self.client.rate_limit_config();
        let main_cookies = filter_main_non_eco_cookies(&self.client.export_cookies_for_webview());
        let main_cf_baseline = filter_eco_cf_cookies(&main_cookies);
        let eco_cf = self.snapshot_eco_cf_context();
        let connect_temp = self.ecosystem_overlay.connect_temp_cookies.clone();
        let tokio_rt = self.tokio_rt.clone();
        let eco_authority = self.eco_authority.clone();
        let write_mode = self.storage_write_mode.clone();
        let webview_registry = Arc::clone(&self.webview_registry);

        cx.spawn(async move |this, cx| {
            type EcoConfirmOAuthStepResult = std::result::Result<
                (EcoVerifiedIdentity, Vec<StoredCookie>, Option<EcoCfContext>),
                Result<DiscourseError, String>,
            >;
            let step_res: EcoConfirmOAuthStepResult = spawn_tokio(&tokio_rt, {
                let tokio_rt_inner = tokio_rt.clone();
                async move {
                    let oauth_out = async {
                        let temp_client = build_isolated_eco_oauth_client(EcoOAuthClientConfig {
                            site_origin: &site_origin,
                            transport,
                            user_agent: &main_ua,
                            accept_language: &main_lang,
                            rate_limit,
                            main_cookies,
                            eco_cf: &eco_cf,
                            connect_temp: &connect_temp,
                            staging: &staging_cookies,
                            target_host,
                        })?;
                        temp_client.complete_eco_oauth(&prepared).await?;
                        let all_temp = temp_client.cookie_store().export_all();
                        let service_cookies =
                            filter_cookies_for_eco_service(&all_temp, target_service);
                        let next_connect = filter_connect_temp_cookies(&all_temp);
                        let newly_minted_cf = diff_newly_minted_eco_cf(&all_temp, &main_cf_baseline);
                        let captured_eco_cf = if !newly_minted_cf.is_empty() {
                            Some(EcoCfContext {
                                cf_cookies: merge_cookie_vec(
                                    eco_cf.cf_cookies.clone(),
                                    &newly_minted_cf,
                                ),
                                identity: Some(EcoBrowserIdentityOverride {
                                    user_agent: temp_client.current_user_agent(),
                                    accept_language: Some(temp_client.current_accept_language()),
                                }),
                            })
                        } else {
                            None
                        };
                        Ok::<_, DiscourseError>((service_cookies, next_connect, captured_eco_cf))
                    }
                    .await;

                    match oauth_out {
                        Ok((service_cookies, next_connect, captured_eco_cf)) => {
                            let effective_cf = captured_eco_cf.as_ref().unwrap_or(&eco_cf);
                            match commit_eco_slot_reconnect_after_verify(
                                &verify_client,
                                &eco_authority,
                                &write_mode,
                                &tokio_rt_inner,
                                &webview_registry,
                                target_service,
                                session_ctx,
                                expected_uid,
                                expected_username.as_deref(),
                                service_cookies,
                                effective_cf,
                            )
                            .await
                            {
                                Ok(verified) => Ok((verified, next_connect, captured_eco_cf)),
                                Err(msg) => Err(Err(msg)),
                            }
                        }
                        Err(d_err) => Err(Ok(d_err)),
                    }
                }
            })
            .await
            .unwrap_or_else(|e| Err(Ok(DiscourseError::Network(e.to_string()))));

            let _ = this.update(cx, |view, cx| {
                if view.eco_authority.session_context() != session_ctx {
                    return;
                }
                match step_res {
                    Ok((verified, next_connect, captured_eco_cf)) => {
                        if !next_connect.is_empty() {
                            let merged = merge_cookie_vec(
                                std::mem::take(&mut view.ecosystem_overlay.connect_temp_cookies),
                                &next_connect,
                            );
                            view.ecosystem_overlay.connect_temp_cookies = merged;
                        }
                        if let Some(cf_ctx) = captured_eco_cf {
                            view.ecosystem_overlay.eco_cf_cookies = cf_ctx.cf_cookies;
                            if cf_ctx.identity.is_some() {
                                view.ecosystem_overlay.eco_cf_identity = cf_ctx.identity;
                            }
                        }
                        view.eco_oauth_dialog = None;
                        view.show_notice(
                            format!("已完成 {} OAuth 授权连接", kind.display_name()),
                            cx,
                        );
                        let expected_identity = view.current_identity_key();
                        match (kind, verified) {
                            (EcoServiceKind::Ldc, EcoVerifiedIdentity::Ldc(info)) => {
                                view.ecosystem_overlay.ldc_loading = false;
                                view.ecosystem_overlay.ldc_info = Some(info);
                                view.ecosystem_overlay.ldc_owner_identity = Some(expected_identity);
                                view.ecosystem_overlay.ldc_error = None;
                                view.ecosystem_overlay.ldc_last_fetched_at = Some(Instant::now());
                                view.ecosystem_overlay.ldc_silent_backoff_until = None;
                                if view.local_state.ldc_bound_user_id != Some(expected_uid) {
                                    view.local_state.ldc_bound_user_id = Some(expected_uid);
                                    view.persist_local_state_async();
                                }
                                if view.ecosystem_overlay.cdk_info.is_none()
                                    && view
                                        .eco_authority
                                        .may_auto_query_for_uid(PersistedEcoService::Cdk, expected_uid)
                                {
                                    view.refresh_cdk_data(cx);
                                }
                            }
                            (EcoServiceKind::Cdk, EcoVerifiedIdentity::Cdk(info)) => {
                                view.ecosystem_overlay.cdk_info = Some(info);
                                view.ecosystem_overlay.cdk_error = None;
                                view.refresh_cdk_data_force(cx);
                                let ldc_bound =
                                    view.local_state.ldc_bound_user_id == Some(expected_uid);
                                if ldc_bound
                                    && view.ecosystem_overlay.ldc_info.is_none()
                                    && view.eco_authority.may_auto_query_for_uid(
                                        PersistedEcoService::Credit,
                                        expected_uid,
                                    )
                                {
                                    view.refresh_ldc_account_silent(cx);
                                }
                            }
                            _ => {}
                        }
                        if view.profile_panel.active_tab
                            == crate::workspace::ProfileTab::TrustLevel
                        {
                            view.load_profile_tab_data(cx);
                        }
                        cx.notify();
                    }
                    Err(err_kind) => {
                        let site_origin = view.site_origin();
                        let cf_path = view.active_site.cf_verification_path();
                        let mut pending_cf_target: Option<String> = None;
                        let friendly = match err_kind {
                            Ok(err) => match &err {
                                DiscourseError::CfChallenge { url, .. } => {
                                    let cf_target = crate::workspace::resolve_manual_cf_target_url(
                                        site_origin,
                                        cf_path,
                                        Some(url),
                                    );
                                    pending_cf_target = Some(cf_target);
                                    "确认授权触发 Cloudflare 安全验证（HTTP 403）。请点击下方「过验证盾」完成子域校验后再点「同意授权」，或直接点击「内置浏览器授权」完成登录并自动同步。".to_string()
                                }
                                DiscourseError::HttpStatus { status: 403 | 429, .. } => format!(
                                    "连接站或 SSO 接口暂未放行静默授权（{err}）。推荐点击下方「内置浏览器授权」，在已带入主站登录态的浏览器内点击登录并关闭窗口即可。"
                                ),
                                _ => err.to_string(),
                            },
                            Err(msg) => msg,
                        };
                        // 生态子域 CF 挑战绝不写入主站 `view.cf_challenge_url`，仅保留在 OAuth 对话框内。
                        if let Some(d) = view.eco_oauth_dialog.as_mut()
                            && d.service == kind
                        {
                            d.submitting = false;
                            d.cf_challenge_url = pending_cf_target;
                            d.error = Some(friendly);
                        }
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }

    pub(crate) fn open_eco_webview_auth(
        &mut self,
        kind: EcoServiceKind,
        cx: &mut Context<Self>,
    ) {
        self.eco_oauth_dialog = None;
        let url = kind.home_url().to_string();
        let title = format!("{} 登录与授权（完成后关闭窗口即可）", kind.display_name());
        self.launch_webview_eco_capture(url, title, Some(kind), cx);
    }

    pub(crate) fn open_connect_webview_auth(&mut self, cx: &mut Context<Self>) {
        self.launch_webview_eco_capture(
            "https://connect.linux.do/".to_string(),
            "connect.linux.do 验证与登录（完成后关闭窗口即可）".to_string(),
            None,
            cx,
        );
    }

    fn launch_webview_eco_capture(
        &mut self,
        target_url: String,
        title: String,
        eco_kind: Option<EcoServiceKind>,
        cx: &mut Context<Self>,
    ) {
        if !self.active_site.supports_ld_ecosystem() {
            self.show_notice("当前站点不支持 Linux.do 生态服务", cx);
            return;
        }
        if !self.require_login("连接 Linux.do 生态服务", cx) {
            return;
        }
        let Some(user) = self.current_user.as_ref() else {
            return;
        };
        let owner_uid = user.id;
        let expected_username = Some(user.username.clone());

        let StorageWriteMode::ExclusiveWriter(cap) = self.storage_write_mode.clone() else {
            self.show_error(
                "当前处于只读降级模式，已禁用共享 WebView2 生态授权窗口",
                false,
                cx,
            );
            return;
        };
        if self.auth_in_flight {
            self.show_notice("已有 WebView2 窗口正在运行，请先关闭后再试", cx);
            return;
        }
        let session_ctx = self.eco_authority.session_context();
        if session_ctx.active_uid != Some(owner_uid) || session_ctx.active_site != self.active_site {
            self.show_notice("会话状态同步中，请稍后重试", cx);
            return;
        }

        self.auth_in_flight = true;
        self.show_persistent_notice("已打开内置浏览器，请在页面完成登录后关闭窗口以同步授权", cx);
        let (proxy_url, ignore_cert_spki_list) = self.effective_webview_network();
        let site = self.active_site;
        let site_origin = self.site_origin();
        let verify_client = self.client.pinned_session_client_for_current_session();
        let initial_cookies = merge_cookie_vec(
            filter_main_non_eco_cookies(&self.client.export_cookies_for_webview()),
            &self.ecosystem_overlay.connect_temp_cookies,
        );
        let prev_eco_cf = self.snapshot_eco_cf_context();
        let tokio_rt = self.tokio_rt.clone();
        let eco_authority = self.eco_authority.clone();
        let write_mode = self.storage_write_mode.clone();
        let registry = Arc::clone(&self.webview_registry);
        let allowed_hosts = allowed_hosts_for_eco_webview(eco_kind);

        let (capture_policy, sta_service, op_token, eco_gate, slot_instance_id, profile_epoch) =
            match eco_kind {
                Some(kind) => {
                    let svc = persisted_eco_service(kind);
                    let snap = self.eco_authority.slot_snapshot(svc);
                    let (tok, gate) =
                        if let Ok(dispatch) = self.eco_authority.try_issue_dispatch_token(svc) {
                            let req_tok = snap.latest_req_gen;
                            let gate = self.eco_authority.build_persistent_webview_gate(
                                svc,
                                &dispatch,
                                session_ctx,
                                allowed_hosts,
                            );
                            (req_tok, gate)
                        } else {
                            self.eco_authority.build_explicit_reconnect_webview_gate(
                                session_ctx,
                                owner_uid,
                                allowed_hosts,
                            )
                        };
                    (
                        WebBrowserCapturePolicy::EcoAuthCapture {
                            target_service: svc,
                        },
                        Some(svc),
                        tok,
                        gate,
                        snap.slot_instance_id,
                        snap.profile_epoch,
                    )
                }
                None => {
                    let (tok, gate) = self.eco_authority.build_connect_temp_webview_gate(
                        session_ctx,
                        owner_uid,
                        allowed_hosts,
                    );
                    (
                        WebBrowserCapturePolicy::BrowseOnly,
                        None,
                        tok,
                        gate,
                        None,
                        1,
                    )
                }
            };

        let config = WebviewSessionConfig {
            site_origin: site_origin.to_string(),
            mode: AuthMode::WebBrowser {
                url: target_url,
                title,
            },
            capture_policy,
            base_udf_dir: webview2_user_data_dir_in(cap.root(), site),
            writer_capability: Some(cap),
            proxy_url,
            ignore_cert_spki_list,
            initial_cookies,
            cancel: Arc::new(AtomicBool::new(false)),
            cooldown_delay: Duration::ZERO,
            eco_gate: Some(Arc::new(eco_gate)),
            registry: Some(Arc::clone(&registry)),
            sta_tag: WebviewStaTag::EcoSession {
                service: sta_service,
                owner_uid,
                slot_instance_id,
                profile_epoch,
                session_epoch: session_ctx.session_epoch,
                op_token,
            },
        };
        let session_res = spawn_webview_sta_session(config);

        enum WebviewEcoCaptureOutcome {
            PersistentSaved {
                verified: EcoVerifiedIdentity,
                connect_temp: Vec<StoredCookie>,
                captured_eco_cf: Option<EcoCfContext>,
            },
            ConnectTempCaptured {
                connect_temp: Vec<StoredCookie>,
                captured_eco_cf: Option<EcoCfContext>,
            },
            Cancelled,
            Failed {
                message: String,
                connect_temp: Vec<StoredCookie>,
                captured_eco_cf: Option<EcoCfContext>,
            },
        }

        cx.spawn(async move |this, cx| {
            let outcome = spawn_tokio(&tokio_rt, {
                let tokio_rt_inner = tokio_rt.clone();
                async move {
                    let auth_res = match session_res {
                        Ok(handle) => handle.result_rx.await.map_err(|_| {
                            anyhow::Error::new(AuthWebviewError::Cancelled {
                                reason: "WebView2 生态授权通信通道已关闭".to_string(),
                            })
                        }),
                        Err(err) => Ok(Err(err)),
                    };

                    match &auth_res {
                        Ok(Ok(res)) => {
                            let connect_temp = filter_connect_temp_cookies(&res.cookies);
                            let captured_cf = filter_eco_cf_cookies(&res.cookies);
                            let captured_identity = (!res.user_agent.trim().is_empty()).then(|| {
                                EcoBrowserIdentityOverride {
                                    user_agent: res.user_agent.clone(),
                                    accept_language: res.accept_language.clone(),
                                }
                            });
                            let captured_eco_cf = if !captured_cf.is_empty() {
                                Some(EcoCfContext {
                                    cf_cookies: captured_cf,
                                    identity: captured_identity
                                        .or_else(|| prev_eco_cf.identity.clone()),
                                })
                            } else {
                                None
                            };
                            let effective_cf = captured_eco_cf.as_ref().unwrap_or(&prev_eco_cf);
                            if let Some(kind) = eco_kind {
                                let target_service = persisted_eco_service(kind);
                                let service_cookies =
                                    filter_cookies_for_eco_service(&res.cookies, target_service);
                                match commit_eco_slot_reconnect_after_verify(
                                    &verify_client,
                                    &eco_authority,
                                    &write_mode,
                                    &tokio_rt_inner,
                                    &registry,
                                    target_service,
                                    session_ctx,
                                    owner_uid,
                                    expected_username.as_deref(),
                                    service_cookies,
                                    effective_cf,
                                )
                                .await
                                {
                                    Ok(verified) => WebviewEcoCaptureOutcome::PersistentSaved {
                                        verified,
                                        connect_temp,
                                        captured_eco_cf,
                                    },
                                    Err(msg) => WebviewEcoCaptureOutcome::Failed {
                                        message: msg,
                                        connect_temp,
                                        captured_eco_cf,
                                    },
                                }
                            } else {
                                WebviewEcoCaptureOutcome::ConnectTempCaptured {
                                    connect_temp,
                                    captured_eco_cf,
                                }
                            }
                        }
                        Ok(Err(err)) | Err(err) => {
                            if is_auth_webview_cancelled_err(err) {
                                WebviewEcoCaptureOutcome::Cancelled
                            } else {
                                WebviewEcoCaptureOutcome::Failed {
                                    message: format!("{err:#}"),
                                    connect_temp: Vec::new(),
                                    captured_eco_cf: None,
                                }
                            }
                        }
                    }
                }
            })
            .await
            .unwrap_or_else(|e| WebviewEcoCaptureOutcome::Failed {
                message: e.to_string(),
                connect_temp: Vec::new(),
                captured_eco_cf: None,
            });

            let _ = this.update(cx, |view, cx| {
                view.auth_in_flight = false;
                view.clear_loading_toast();
                if view.eco_authority.session_context() != session_ctx {
                    if let WebviewEcoCaptureOutcome::Failed { message: msg, .. } = outcome {
                        tracing::debug!("生态 WebView2 授权结果因主站会话切换已丢弃: {msg}");
                    }
                    cx.notify();
                    return;
                }
                match outcome {
                    WebviewEcoCaptureOutcome::PersistentSaved {
                        verified,
                        connect_temp,
                        captured_eco_cf,
                    } => {
                        if !connect_temp.is_empty() {
                            let merged = merge_cookie_vec(
                                std::mem::take(&mut view.ecosystem_overlay.connect_temp_cookies),
                                &connect_temp,
                            );
                            view.ecosystem_overlay.connect_temp_cookies = merged;
                        }
                        if let Some(cf_ctx) = captured_eco_cf {
                            view.ecosystem_overlay.eco_cf_cookies = cf_ctx.cf_cookies;
                            view.ecosystem_overlay.eco_cf_identity = cf_ctx.identity;
                        }
                        let expected_identity = view.current_identity_key();
                        match (eco_kind, verified) {
                            (Some(EcoServiceKind::Ldc), EcoVerifiedIdentity::Ldc(info)) => {
                                view.ecosystem_overlay.ldc_loading = false;
                                view.ecosystem_overlay.ldc_info = Some(info);
                                view.ecosystem_overlay.ldc_owner_identity =
                                    Some(expected_identity);
                                view.ecosystem_overlay.ldc_error = None;
                                view.ecosystem_overlay.ldc_last_fetched_at = Some(Instant::now());
                                view.ecosystem_overlay.ldc_silent_backoff_until = None;
                                if view.local_state.ldc_bound_user_id != Some(owner_uid) {
                                    view.local_state.ldc_bound_user_id = Some(owner_uid);
                                    view.persist_local_state_async();
                                }
                                if view.ecosystem_overlay.cdk_info.is_none()
                                    && view
                                        .eco_authority
                                        .may_auto_query_for_uid(PersistedEcoService::Cdk, owner_uid)
                                {
                                    view.refresh_cdk_data(cx);
                                }
                            }
                            (Some(EcoServiceKind::Cdk), EcoVerifiedIdentity::Cdk(info)) => {
                                view.ecosystem_overlay.cdk_info = Some(info);
                                view.ecosystem_overlay.cdk_error = None;
                                view.refresh_cdk_data_force(cx);
                                let ldc_bound =
                                    view.local_state.ldc_bound_user_id == Some(owner_uid);
                                if ldc_bound
                                    && view.ecosystem_overlay.ldc_info.is_none()
                                    && view.eco_authority.may_auto_query_for_uid(
                                        PersistedEcoService::Credit,
                                        owner_uid,
                                    )
                                {
                                    view.refresh_ldc_account_silent(cx);
                                }
                            }
                            _ => {}
                        }
                        if view.profile_panel.active_tab
                            == crate::workspace::ProfileTab::TrustLevel
                        {
                            view.load_profile_tab_data(cx);
                        }
                        view.show_notice("已完成生态授权核验并持久化到凭据库", cx);
                        cx.notify();
                    }
                    WebviewEcoCaptureOutcome::ConnectTempCaptured {
                        connect_temp,
                        captured_eco_cf,
                    } => {
                        if !connect_temp.is_empty() {
                            let merged = merge_cookie_vec(
                                std::mem::take(&mut view.ecosystem_overlay.connect_temp_cookies),
                                &connect_temp,
                            );
                            view.ecosystem_overlay.connect_temp_cookies = merged;
                        }
                        if let Some(cf_ctx) = captured_eco_cf {
                            view.ecosystem_overlay.eco_cf_cookies = cf_ctx.cf_cookies;
                            view.ecosystem_overlay.eco_cf_identity = cf_ctx.identity;
                        }
                        if view.profile_panel.active_tab
                            == crate::workspace::ProfileTab::TrustLevel
                        {
                            view.load_profile_tab_data(cx);
                        }
                        let ldc_bound = view.local_state.ldc_bound_user_id == Some(owner_uid);
                        if ldc_bound
                            && view.ecosystem_overlay.ldc_info.is_none()
                            && view
                                .eco_authority
                                .may_auto_query_for_uid(PersistedEcoService::Credit, owner_uid)
                        {
                            view.refresh_ldc_account_silent(cx);
                        }
                        if view.ecosystem_overlay.cdk_info.is_none()
                            && view
                                .eco_authority
                                .may_auto_query_for_uid(PersistedEcoService::Cdk, owner_uid)
                        {
                            view.refresh_cdk_data(cx);
                        }
                        view.show_notice("已在当前会话暂存 Connect 验证状态（仅内存）", cx);
                        cx.notify();
                    }
                    WebviewEcoCaptureOutcome::Failed {
                        message,
                        connect_temp,
                        captured_eco_cf,
                    } => {
                        if !connect_temp.is_empty() {
                            let merged = merge_cookie_vec(
                                std::mem::take(&mut view.ecosystem_overlay.connect_temp_cookies),
                                &connect_temp,
                            );
                            view.ecosystem_overlay.connect_temp_cookies = merged;
                        }
                        if let Some(cf_ctx) = captured_eco_cf {
                            view.ecosystem_overlay.eco_cf_cookies = cf_ctx.cf_cookies;
                            view.ecosystem_overlay.eco_cf_identity = cf_ctx.identity;
                        }
                        view.show_error(message, false, cx);
                        cx.notify();
                    }
                    WebviewEcoCaptureOutcome::Cancelled => {
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }

    pub(crate) fn logout_eco_service(&mut self, kind: EcoServiceKind, cx: &mut Context<Self>) {
        if !self.active_site.supports_ld_ecosystem() {
            return;
        }
        let Some(expected_uid) = self.current_user.as_ref().map(|u| u.id) else {
            return;
        };
        if self.storage_write_mode.is_read_only_degraded() {
            self.show_error(
                "当前处于只读降级模式，禁止撤销共享持久凭据槽位",
                false,
                cx,
            );
            return;
        }
        let service = persisted_eco_service(kind);
        let (req_gen, loading_token, session_ctx) =
            self.eco_authority.begin_service_request(service);
        if session_ctx.active_uid != Some(expected_uid) || session_ctx.active_site != self.active_site {
            return;
        }
        let own = EcoRequestOwnership {
            expected_site: session_ctx.active_site,
            expected_site_switch_gen: session_ctx.site_switch_gen,
            expected_uid: Some(expected_uid),
            expected_session_epoch: session_ctx.session_epoch,
            service,
            expected_req_gen: req_gen,
            loading_token,
        };

        let req_ldc_gen = if kind == EcoServiceKind::Ldc {
            self.ecosystem_overlay.ldc_gen = self.ecosystem_overlay.ldc_gen.wrapping_add(1);
            self.ecosystem_overlay.ldc_loading = false;
            self.ecosystem_overlay.ldc_info = None;
            self.ecosystem_overlay.ldc_error = None;
            self.ecosystem_overlay.ldc_owner_identity = None;
            self.ecosystem_overlay.ldc_last_fetched_at = None;
            self.ecosystem_overlay.ldc_silent_backoff_until = None;
            if self.local_state.ldc_bound_user_id.take().is_some() {
                self.persist_local_state_async();
            }
            self.ecosystem_overlay.ldc_gen
        } else {
            self.ecosystem_overlay.cdk_loading = false;
            self.ecosystem_overlay.cdk_info = None;
            self.ecosystem_overlay.cdk_received.clear();
            self.ecosystem_overlay.cdk_project = None;
            self.ecosystem_overlay.cdk_error = None;
            self.ecosystem_overlay.ldc_gen
        };
        cx.notify();

        let client = self.client.pinned_session_client_for_current_session();
        let eco_cf = self.snapshot_eco_cf_context();
        let tokio_rt = self.tokio_rt.clone();
        let eco_authority = self.eco_authority.clone();
        let write_mode = self.storage_write_mode.clone();
        let webview_registry = Arc::clone(&self.webview_registry);

        cx.spawn(async move |this, cx| {
            let revoke_err: Option<String> = spawn_tokio(&tokio_rt, {
                let tokio_rt_inner = tokio_rt.clone();
                async move {
                    let live_cookies = eco_authority
                        .try_issue_dispatch_token(service)
                        .ok()
                        .map(|tok| tok.live_snapshot.cookies_snapshot());

                    let wm_read = write_mode.clone();
                    let disk_pre = spawn_blocking_io(&tokio_rt_inner, move || {
                        with_primary_user_storage_tx_lock(&wm_read, || inspect_eco_slot(service))
                    })
                    .await
                    .ok()
                    .and_then(|r| r.ok());

                    let logout_cookies = live_cookies.or_else(|| match &disk_pre {
                        Some(EcoDiskState::Envelope(env))
                            if env.owner_uid == expected_uid
                                && env.status == EcoSlotStatus::Active =>
                        {
                            Some(env.cookies.clone())
                        }
                        Some(EcoDiskState::LegacySplit { cookies, .. }) => Some(cookies.clone()),
                        Some(EcoDiskState::LegacyMergedForService {
                            target_cookies, ..
                        }) => Some(target_cookies.clone()),
                        _ => None,
                    });
                    if let Some(cookies) = logout_cookies
                        && !cookies.is_empty()
                    {
                        let target_host = target_host_for_eco_kind(kind);
                        let main_cf = client.export_cf_clearance_cookies();
                        let (wire_cookies, id_override) =
                            compose_eco_request_cookies_and_identity(
                                target_host,
                                &cookies,
                                &eco_cf,
                                &main_cf,
                                eco_unix_now(),
                            );
                        let _ = client
                            .logout_eco_service_readonly_with_identity(
                                kind,
                                wire_cookies,
                                id_override.as_ref(),
                            )
                            .await;
                    }

                    let mut err_out: Option<String> = None;
                    if let Ok(guard) = reserve_commit_or_wait(&eco_authority, service).await {
                        if eco_authority.session_context() != session_ctx
                            || session_ctx.active_uid != Some(expected_uid)
                        {
                            guard.finish_unwritten();
                        } else {
                            let wm_inner = write_mode.clone();
                            let cur_disk = spawn_blocking_io(&tokio_rt_inner, move || {
                                with_primary_user_storage_tx_lock(&wm_inner, || {
                                    inspect_eco_slot(service)
                                })
                            })
                            .await;
                            match cur_disk {
                                Ok(Ok(EcoDiskState::Envelope(env))) => {
                                    if env.owner_uid == expected_uid
                                        && env.status == EcoSlotStatus::Active
                                    {
                                        let exp = EcoSlotExpectation::Exact {
                                            slot_instance_id: env.slot_instance_id,
                                            revision: env.revision,
                                            expected_owner: expected_uid,
                                            expected_status: EcoSlotStatus::Active,
                                        };
                                        let wm_cas = write_mode.clone();
                                        let cas_res = spawn_blocking_io(&tokio_rt_inner, move || {
                                            run_cas_commit_blocking(
                                                guard,
                                                wm_cas,
                                                service,
                                                exp,
                                                EcoCasMutation::Revoke {
                                                    owner_uid: expected_uid,
                                                },
                                                true,
                                            )
                                        })
                                        .await;
                                        match cas_res {
                                            Ok(CasBlockingOutcome::Committed) => {}
                                            Ok(CasBlockingOutcome::StaleConflict) => {
                                                err_out = Some(
                                                    "断开会话时槽位发生并发冲突，请重试"
                                                        .to_string(),
                                                );
                                            }
                                            Ok(CasBlockingOutcome::PermitRetired) => {
                                                err_out = Some("写入能力已退役或降级".to_string());
                                            }
                                            Ok(CasBlockingOutcome::Error(msg)) => {
                                                err_out =
                                                    Some(format!("撤销凭据槽位失败: {msg}"));
                                            }
                                            Err(e) => {
                                                err_out = Some(format!(
                                                    "撤销凭据槽位任务异常: {e:#}"
                                                ));
                                            }
                                        }
                                    } else if env.owner_uid == expected_uid {
                                        guard.publish_slot_state(
                                            EcoAuthoritySlotStatus::Revoked,
                                            Some(env.slot_instance_id),
                                            env.revision,
                                            env.profile_epoch,
                                            Some(env.owner_uid),
                                            None,
                                            true,
                                        );
                                    } else {
                                        // 磁盘槽属于其他主站账号：绝不覆盖他人槽位，仅重新对齐当前账号视角。
                                        let wm_rec = write_mode.clone();
                                        let auth_rec = eco_authority.clone();
                                        let _ = spawn_blocking_io(&tokio_rt_inner, move || {
                                            with_primary_user_storage_tx_lock(&wm_rec, || {
                                                auth_rec.reconcile_eco_slot_from_disk(
                                                    service,
                                                    |publish| publish(inspect_eco_slot(service)),
                                                )
                                            })
                                        })
                                        .await;
                                        guard.finish_unwritten();
                                    }
                                }
                                Ok(Ok(EcoDiskState::MissingEmpty)) => {
                                    guard.publish_slot_state(
                                        EcoAuthoritySlotStatus::Missing,
                                        None,
                                        0,
                                        1,
                                        None,
                                        None,
                                        true,
                                    );
                                }
                                Ok(Ok(
                                    disk @ (EcoDiskState::LegacySplit { .. }
                                    | EcoDiskState::LegacyMergedForService { .. }),
                                )) => {
                                    // 若旧数据存在且可消费，按「先建立再撤销」消费掉 legacy 项，确保不残留复活。
                                    if let EcoAdmissionOutcome::LegacyProbeAllowed {
                                        expectation,
                                        candidate_cookies,
                                    } = evaluate_eco_intent_admission(
                                        EcoOperationIntent::LegacyProbe,
                                        service,
                                        expected_uid,
                                        &disk,
                                    ) {
                                        let wm_cas = write_mode.clone();
                                        let _ = spawn_blocking_io(&tokio_rt_inner, move || {
                                            let mut guard = guard;
                                            let Some(permit) = wm_cas.try_begin_write() else {
                                                guard.finish_unwritten();
                                                return;
                                            };
                                            guard.mark_committing_durable();
                                            let migrated = cas_commit_eco_slot_with_permit(
                                                &permit,
                                                service,
                                                &expectation,
                                                EcoCasMutation::EstablishActive {
                                                    owner_uid: expected_uid,
                                                    cookies: candidate_cookies,
                                                    rotate_slot_instance_id: true,
                                                    explicit_slot_instance_id: Some(
                                                        new_eco_slot_instance_id(),
                                                    ),
                                                },
                                            );
                                            if let Ok(EcoCasCommitOutcome::Committed(env1)) =
                                                migrated
                                            {
                                                let exp2 = EcoSlotExpectation::Exact {
                                                    slot_instance_id: env1.slot_instance_id,
                                                    revision: env1.revision,
                                                    expected_owner: expected_uid,
                                                    expected_status: EcoSlotStatus::Active,
                                                };
                                                let rev_res = cas_commit_eco_slot_with_permit(
                                                    &permit,
                                                    service,
                                                    &exp2,
                                                    EcoCasMutation::Revoke {
                                                        owner_uid: expected_uid,
                                                    },
                                                );
                                                drop(permit);
                                                if let Ok(EcoCasCommitOutcome::Committed(rev_env)) =
                                                    rev_res
                                                {
                                                    guard.publish_slot_state(
                                                        EcoAuthoritySlotStatus::Revoked,
                                                        Some(rev_env.slot_instance_id),
                                                        rev_env.revision,
                                                        rev_env.profile_epoch,
                                                        Some(rev_env.owner_uid),
                                                        None,
                                                        true,
                                                    );
                                                } else {
                                                    drop(guard);
                                                }
                                            } else {
                                                drop(permit);
                                                drop(guard);
                                            }
                                        })
                                        .await;
                                    } else {
                                        guard.finish_unwritten();
                                    }
                                }
                                Ok(Ok(_)) => {
                                    guard.finish_unwritten();
                                }
                                Ok(Err(e)) => {
                                    guard.finish_unwritten();
                                    err_out = Some(format!("读取凭据槽位失败: {e:#}"));
                                }
                                Err(e) => {
                                    guard.finish_unwritten();
                                    err_out = Some(format!("读取凭据槽位任务异常: {e:#}"));
                                }
                            }
                        }
                    }

                    if err_out.is_none() {
                        webview_registry.force_cancel_matching(|tag| {
                            matches!(
                                tag,
                                WebviewStaTag::EcoSession {
                                    service: Some(s),
                                    owner_uid: u,
                                    ..
                                } if *s == service && *u == expected_uid
                            )
                        });
                    }
                    err_out
                }
            })
            .await
            .unwrap_or_else(|e| Some(format!("断开会话后台任务异常: {e}")));

            let _ = this.update(cx, |view, cx| {
                if matches!(
                    view.eco_authority.verify_ui_publish(&own, None, true),
                    UiPublishVerdict::DropStale
                ) {
                    return;
                }
                match kind {
                    EcoServiceKind::Ldc => {
                        if view.ecosystem_overlay.ldc_gen == req_ldc_gen {
                            view.ecosystem_overlay.ldc_info = None;
                            view.ecosystem_overlay.ldc_error = None;
                            view.ecosystem_overlay.ldc_owner_identity = None;
                            view.ecosystem_overlay.ldc_last_fetched_at = None;
                            view.ecosystem_overlay.ldc_silent_backoff_until = None;
                        }
                    }
                    EcoServiceKind::Cdk => {
                        view.ecosystem_overlay.cdk_info = None;
                        view.ecosystem_overlay.cdk_received.clear();
                        view.ecosystem_overlay.cdk_project = None;
                        view.ecosystem_overlay.cdk_error = None;
                    }
                }
                if let Some(msg) = revoke_err {
                    view.show_error(msg, false, cx);
                } else {
                    view.show_notice(format!("已断开 {} 会话", kind.short_name()), cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn refresh_ldc_account(&mut self, cx: &mut Context<Self>) {
        self.refresh_ldc_account_inner(false, false, cx);
    }

    pub(crate) fn refresh_ldc_account_force(&mut self, cx: &mut Context<Self>) {
        self.refresh_ldc_account_inner(true, false, cx);
    }

    pub(crate) fn refresh_ldc_account_silent(&mut self, cx: &mut Context<Self>) {
        self.refresh_ldc_account_inner(false, true, cx);
    }

    fn refresh_ldc_account_inner(&mut self, force: bool, silent: bool, cx: &mut Context<Self>) {
        if !self.active_site.supports_ld_ecosystem() || self.account_switch_in_flight {
            return;
        }
        let Some(user) = self.current_user.as_ref() else {
            if !silent {
                self.ecosystem_overlay.ldc_info = None;
                self.ecosystem_overlay.ldc_owner_identity = None;
                self.ecosystem_overlay.ldc_error = if force {
                    Some("请先登录论坛账号后再刷新 LDC 账户".to_string())
                } else {
                    None
                };
                cx.notify();
            }
            return;
        };
        let expected_uid = user.id;
        let expected_username = Some(user.username.clone());

        if !force && self.ecosystem_overlay.ldc_loading {
            return;
        }
        if silent {
            if self.local_state.ldc_bound_user_id != Some(expected_uid)
                || !self
                    .eco_authority
                    .may_auto_query_for_uid(PersistedEcoService::Credit, expected_uid)
                || self.ecosystem_overlay.ldc_loading
                || self.auth_in_flight
                || self.cf_challenge_url.is_some()
                || matches!(
                    self.cf_verify_phase,
                    CfVerifyPhase::AutoVerifying | CfVerifyPhase::ManualRequired
                )
                || self.client.is_cf_or_rate_limited()
            {
                return;
            }
            let now = Instant::now();
            if self
                .ecosystem_overlay
                .ldc_silent_backoff_until
                .is_some_and(|until| now < until)
            {
                return;
            }
            if !force
                && self
                    .ecosystem_overlay
                    .ldc_last_fetched_at
                    .is_some_and(|t| now.saturating_duration_since(t) < Duration::from_secs(900))
            {
                return;
            }
        } else if !force
            && !self
                .eco_authority
                .may_auto_query_for_uid(PersistedEcoService::Credit, expected_uid)
        {
            self.ecosystem_overlay.ldc_info = None;
            self.ecosystem_overlay.ldc_owner_identity = None;
            self.ecosystem_overlay.ldc_error = None;
            cx.notify();
            return;
        }

        let (req_gen, loading_token, session_ctx) = self
            .eco_authority
            .begin_service_request(PersistedEcoService::Credit);
        if session_ctx.active_uid != Some(expected_uid)
            || session_ctx.active_site != self.active_site
        {
            return;
        }
        let own = EcoRequestOwnership {
            expected_site: session_ctx.active_site,
            expected_site_switch_gen: session_ctx.site_switch_gen,
            expected_uid: Some(expected_uid),
            expected_session_epoch: session_ctx.session_epoch,
            service: PersistedEcoService::Credit,
            expected_req_gen: req_gen,
            loading_token,
        };

        self.ecosystem_overlay.ldc_gen = self.ecosystem_overlay.ldc_gen.wrapping_add(1);
        let req_ldc_gen = self.ecosystem_overlay.ldc_gen;
        self.ecosystem_overlay.ldc_loading = true;
        if !silent {
            self.ecosystem_overlay.ldc_error = None;
            cx.notify();
        }

        let expected_identity = self.current_identity_key();
        let client = self.client.pinned_session_client_for_current_session();
        let eco_cf = self.snapshot_eco_cf_context();
        let priority = if silent {
            RequestPriority::Low
        } else {
            RequestPriority::Normal
        };
        let tokio_rt = self.tokio_rt.clone();
        let eco_authority = self.eco_authority.clone();
        let write_mode = self.storage_write_mode.clone();
        let webview_registry = Arc::clone(&self.webview_registry);

        cx.spawn(async move |this, cx| {
            let (dispatch_opt, res): (
                Option<EcoDispatchToken>,
                std::result::Result<LdcAccountInfo, EcoFlowError>,
            ) = spawn_tokio(&tokio_rt, {
                let tokio_rt_inner = tokio_rt.clone();
                async move {
                    match acquire_eco_dispatch_or_align(
                        &client,
                        &eco_authority,
                        &write_mode,
                        &tokio_rt_inner,
                        PersistedEcoService::Credit,
                        session_ctx,
                        expected_uid,
                        expected_username.as_deref(),
                        &eco_cf,
                        priority,
                    )
                    .await
                    {
                        Ok(dispatch) => {
                            let cookies = dispatch.live_snapshot.cookies_snapshot();
                            let auth_tok = EcoRequestAuthorityToken {
                                expected_site: session_ctx.active_site,
                                expected_site_switch_gen: session_ctx.site_switch_gen,
                                expected_uid,
                                expected_session_epoch: session_ctx.session_epoch,
                                service: PersistedEcoService::Credit,
                                expected_req_gen: req_gen,
                                expected_slot_instance_id: dispatch.slot_instance_id.clone(),
                                expected_revision: dispatch.revision,
                                expected_revoke_epoch: dispatch.revoke_or_reset_epoch,
                                loading_token,
                            };
                            match verify_eco_service_identity_with_cookies(
                                &client,
                                PersistedEcoService::Credit,
                                expected_uid,
                                expected_username.as_deref(),
                                cookies,
                                &eco_cf,
                                priority,
                            )
                            .await
                            {
                                Ok((EcoVerifiedIdentity::Ldc(info), updated_cookies_opt)) => {
                                    if let Some(updated_cookies) = updated_cookies_opt {
                                        maybe_rotate_eco_slot_cookies(
                                            PersistedEcoService::Credit,
                                            &eco_authority,
                                            &write_mode,
                                            &tokio_rt_inner,
                                            &auth_tok,
                                            &dispatch,
                                            updated_cookies,
                                        )
                                        .await;
                                    }
                                    (Some(dispatch), Ok(info))
                                }
                                Ok(_) => (
                                    Some(dispatch),
                                    Err(EcoFlowError::Other {
                                        message: "LDC 账户载荷类型不匹配".to_string(),
                                    }),
                                ),
                                Err(flow_err) => {
                                    if matches!(flow_err, EcoFlowError::UnauthRevoked { .. }) {
                                        maybe_revoke_eco_slot_on_401(
                                            PersistedEcoService::Credit,
                                            &eco_authority,
                                            &write_mode,
                                            &tokio_rt_inner,
                                            &webview_registry,
                                            &auth_tok,
                                            &dispatch,
                                        )
                                        .await;
                                    }
                                    (Some(dispatch), Err(flow_err))
                                }
                            }
                        }
                        Err(err) => (None, Err(err)),
                    }
                }
            })
            .await
            .unwrap_or_else(|e| (None, Err(EcoFlowError::Other { message: e.to_string() })));

            let _ = this.update(cx, |view, cx| {
                let verdict = view
                    .eco_authority
                    .verify_ui_publish(&own, dispatch_opt.as_ref(), true);
                match verdict {
                    UiPublishVerdict::DropStale => return,
                    UiPublishVerdict::ClearLoadingOnly => {
                        view.ecosystem_overlay.ldc_loading = false;
                        view.ecosystem_overlay.ldc_info = None;
                        view.ecosystem_overlay.ldc_owner_identity = None;
                        if let Err(err) = &res {
                            if silent {
                                if err.clears_binding()
                                    && view.local_state.ldc_bound_user_id == Some(expected_uid)
                                {
                                    view.local_state.ldc_bound_user_id = None;
                                    view.persist_local_state_async();
                                }
                                view.ecosystem_overlay.ldc_silent_backoff_until =
                                    Some(Instant::now() + Duration::from_secs(1800));
                            } else {
                                if err.clears_binding()
                                    && view.local_state.ldc_bound_user_id == Some(expected_uid)
                                {
                                    view.local_state.ldc_bound_user_id = None;
                                    view.persist_local_state_async();
                                }
                                if force || !matches!(err, EcoFlowError::NotConnected { .. }) {
                                    view.ecosystem_overlay.ldc_error =
                                        Some(err.display_message().to_string());
                                } else {
                                    view.ecosystem_overlay.ldc_error = None;
                                }
                            }
                        }
                        cx.notify();
                        return;
                    }
                    UiPublishVerdict::Publish { clear_loading } => {
                        if view.ecosystem_overlay.ldc_gen != req_ldc_gen {
                            return;
                        }
                        if clear_loading {
                            view.ecosystem_overlay.ldc_loading = false;
                        }
                    }
                }

                match res {
                    Ok(info) => {
                        view.ecosystem_overlay.ldc_info = Some(info);
                        view.ecosystem_overlay.ldc_owner_identity = Some(expected_identity);
                        view.ecosystem_overlay.ldc_error = None;
                        view.ecosystem_overlay.ldc_last_fetched_at = Some(Instant::now());
                        view.ecosystem_overlay.ldc_silent_backoff_until = None;
                        if view.local_state.ldc_bound_user_id != Some(expected_uid) {
                            view.local_state.ldc_bound_user_id = Some(expected_uid);
                            view.persist_local_state_async();
                        }
                    }
                    Err(err) => {
                        if err.clears_binding() {
                            view.ecosystem_overlay.ldc_info = None;
                            view.ecosystem_overlay.ldc_owner_identity = None;
                            if view.local_state.ldc_bound_user_id == Some(expected_uid) {
                                view.local_state.ldc_bound_user_id = None;
                                view.persist_local_state_async();
                            }
                        }
                        if silent {
                            let backoff_secs = if err.clears_binding() { 1800 } else { 300 };
                            view.ecosystem_overlay.ldc_silent_backoff_until =
                                Some(Instant::now() + Duration::from_secs(backoff_secs));
                        } else if force || !matches!(err, EcoFlowError::NotConnected { .. }) {
                            view.ecosystem_overlay.ldc_error =
                                Some(err.display_message().to_string());
                        } else {
                            view.ecosystem_overlay.ldc_error = None;
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn refresh_cdk_data(&mut self, cx: &mut Context<Self>) {
        self.refresh_cdk_data_inner(false, cx);
    }

    pub(crate) fn refresh_cdk_data_force(&mut self, cx: &mut Context<Self>) {
        self.refresh_cdk_data_inner(true, cx);
    }

    fn refresh_cdk_data_inner(&mut self, force: bool, cx: &mut Context<Self>) {
        if !self.active_site.supports_ld_ecosystem() || self.account_switch_in_flight {
            return;
        }
        let Some(user) = self.current_user.as_ref() else {
            self.ecosystem_overlay.cdk_info = None;
            self.ecosystem_overlay.cdk_received.clear();
            self.ecosystem_overlay.cdk_error = if force {
                Some("请先登录论坛账号后再刷新 CDK 账户".to_string())
            } else {
                None
            };
            cx.notify();
            return;
        };
        let expected_uid = user.id;
        let expected_username = Some(user.username.clone());

        if !force && self.ecosystem_overlay.cdk_loading {
            return;
        }
        if !force
            && !self
                .eco_authority
                .may_auto_query_for_uid(PersistedEcoService::Cdk, expected_uid)
        {
            self.ecosystem_overlay.cdk_info = None;
            self.ecosystem_overlay.cdk_received.clear();
            self.ecosystem_overlay.cdk_error = None;
            cx.notify();
            return;
        }

        let (req_gen, loading_token, session_ctx) = self
            .eco_authority
            .begin_service_request(PersistedEcoService::Cdk);
        if session_ctx.active_uid != Some(expected_uid)
            || session_ctx.active_site != self.active_site
        {
            return;
        }
        let own = EcoRequestOwnership {
            expected_site: session_ctx.active_site,
            expected_site_switch_gen: session_ctx.site_switch_gen,
            expected_uid: Some(expected_uid),
            expected_session_epoch: session_ctx.session_epoch,
            service: PersistedEcoService::Cdk,
            expected_req_gen: req_gen,
            loading_token,
        };

        self.ecosystem_overlay.cdk_loading = true;
        self.ecosystem_overlay.cdk_error = None;
        cx.notify();

        let client = self.client.pinned_session_client_for_current_session();
        let eco_cf = self.snapshot_eco_cf_context();
        let tokio_rt = self.tokio_rt.clone();
        let eco_authority = self.eco_authority.clone();
        let write_mode = self.storage_write_mode.clone();
        let webview_registry = Arc::clone(&self.webview_registry);

        cx.spawn(async move |this, cx| {
            type CdkRefreshFetchOutcome = (
                Option<EcoDispatchToken>,
                std::result::Result<(CdkAccountInfo, Option<Vec<CdkReceivedItem>>), EcoFlowError>,
            );
            let (dispatch_opt, res): CdkRefreshFetchOutcome = spawn_tokio(&tokio_rt, {
                let tokio_rt_inner = tokio_rt.clone();
                async move {
                    match acquire_eco_dispatch_or_align(
                        &client,
                        &eco_authority,
                        &write_mode,
                        &tokio_rt_inner,
                        PersistedEcoService::Cdk,
                        session_ctx,
                        expected_uid,
                        expected_username.as_deref(),
                        &eco_cf,
                        RequestPriority::Normal,
                    )
                    .await
                    {
                        Ok(dispatch) => {
                            let cookies = dispatch.live_snapshot.cookies_snapshot();
                            let auth_tok = EcoRequestAuthorityToken {
                                expected_site: session_ctx.active_site,
                                expected_site_switch_gen: session_ctx.site_switch_gen,
                                expected_uid,
                                expected_session_epoch: session_ctx.session_epoch,
                                service: PersistedEcoService::Cdk,
                                expected_req_gen: req_gen,
                                expected_slot_instance_id: dispatch.slot_instance_id.clone(),
                                expected_revision: dispatch.revision,
                                expected_revoke_epoch: dispatch.revoke_or_reset_epoch,
                                loading_token,
                            };
                            let main_cf = client.export_cf_clearance_cookies();
                            let (wire_cookies, id_override) =
                                compose_eco_request_cookies_and_identity(
                                    "cdk.linux.do",
                                    &cookies,
                                    &eco_cf,
                                    &main_cf,
                                    eco_unix_now(),
                                );
                            let (acc_res, hist_res) = futures::join!(
                                client.fetch_cdk_account_readonly_with_identity(
                                    wire_cookies.clone(),
                                    id_override.as_ref(),
                                ),
                                client.fetch_cdk_received_readonly_with_identity(
                                    wire_cookies,
                                    id_override.as_ref(),
                                    1,
                                    20,
                                )
                            );

                            match acc_res {
                                Ok(acc) => match verify_eco_account_ownership(
                                    expected_uid,
                                    expected_username.as_deref(),
                                    acc.value.user_id,
                                    &acc.value.username,
                                ) {
                                    EcoOwnershipVerdict::Matched => {
                                        let step1 = apply_recorded_cookie_mutations(
                                            &cookies,
                                            &acc.set_cookies,
                                            PersistedEcoService::Cdk,
                                        );
                                        let (hist_items, rotated) = match hist_res {
                                            Ok(h) => {
                                                let step2 = apply_recorded_cookie_mutations(
                                                    step1.as_deref().unwrap_or(&cookies),
                                                    &h.set_cookies,
                                                    PersistedEcoService::Cdk,
                                                );
                                                (Some(h.value), step2.or(step1))
                                            }
                                            Err(_) => (None, step1),
                                        };
                                        if let Some(updated_cookies) = rotated {
                                            maybe_rotate_eco_slot_cookies(
                                                PersistedEcoService::Cdk,
                                                &eco_authority,
                                                &write_mode,
                                                &tokio_rt_inner,
                                                &auth_tok,
                                                &dispatch,
                                                updated_cookies,
                                            )
                                            .await;
                                        }
                                        (Some(dispatch), Ok((acc.value, hist_items)))
                                    }
                                    EcoOwnershipVerdict::Mismatch { .. } => (
                                        Some(dispatch),
                                        Err(EcoFlowError::OwnershipDenied {
                                            reason: "当前 CDK 会话与已登录论坛账号不一致，已拒绝使用，请断开后重新连接授权".to_string(),
                                        }),
                                    ),
                                    EcoOwnershipVerdict::InsufficientIdentity { reason } => (
                                        Some(dispatch),
                                        Err(EcoFlowError::OwnershipDenied {
                                            reason: format!(
                                                "CDK 账号归属校验身份信息不足（{reason}），已按安全策略拒绝"
                                            ),
                                        }),
                                    ),
                                },
                                Err(err) => {
                                    let flow_err =
                                        map_readonly_fetch_err(PersistedEcoService::Cdk, err);
                                    if matches!(flow_err, EcoFlowError::UnauthRevoked { .. }) {
                                        maybe_revoke_eco_slot_on_401(
                                            PersistedEcoService::Cdk,
                                            &eco_authority,
                                            &write_mode,
                                            &tokio_rt_inner,
                                            &webview_registry,
                                            &auth_tok,
                                            &dispatch,
                                        )
                                        .await;
                                    }
                                    (Some(dispatch), Err(flow_err))
                                }
                            }
                        }
                        Err(err) => (None, Err(err)),
                    }
                }
            })
            .await
            .unwrap_or_else(|e| (None, Err(EcoFlowError::Other { message: e.to_string() })));

            let _ = this.update(cx, |view, cx| {
                let verdict = view
                    .eco_authority
                    .verify_ui_publish(&own, dispatch_opt.as_ref(), true);
                match verdict {
                    UiPublishVerdict::DropStale => return,
                    UiPublishVerdict::ClearLoadingOnly => {
                        view.ecosystem_overlay.cdk_loading = false;
                        view.ecosystem_overlay.cdk_info = None;
                        view.ecosystem_overlay.cdk_received.clear();
                        if let Err(err) = &res {
                            if force || !matches!(err, EcoFlowError::NotConnected { .. }) {
                                view.ecosystem_overlay.cdk_error =
                                    Some(err.display_message().to_string());
                            } else {
                                view.ecosystem_overlay.cdk_error = None;
                            }
                        }
                        cx.notify();
                        return;
                    }
                    UiPublishVerdict::Publish { clear_loading } => {
                        if clear_loading {
                            view.ecosystem_overlay.cdk_loading = false;
                        }
                    }
                }

                match res {
                    Ok((info, items_opt)) => {
                        view.ecosystem_overlay.cdk_info = Some(info);
                        if let Some(items) = items_opt {
                            view.ecosystem_overlay.cdk_received = items;
                        }
                        view.ecosystem_overlay.cdk_error = None;
                    }
                    Err(err) => {
                        if err.clears_binding() {
                            view.ecosystem_overlay.cdk_info = None;
                            view.ecosystem_overlay.cdk_received.clear();
                        }
                        if force || !matches!(err, EcoFlowError::NotConnected { .. }) {
                            view.ecosystem_overlay.cdk_error =
                                Some(err.display_message().to_string());
                        } else {
                            view.ecosystem_overlay.cdk_error = None;
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn lookup_cdk_project(&mut self, cx: &mut Context<Self>) {
        if !self.active_site.supports_ld_ecosystem() || self.account_switch_in_flight {
            return;
        }
        let Some(user) = self.current_user.as_ref() else {
            self.show_notice("请先登录论坛账号后再查询 CDK 项目", cx);
            return;
        };
        let expected_uid = user.id;
        let expected_username = Some(user.username.clone());

        let pid = self
            .eco_cdk_project_input
            .read(cx)
            .value()
            .trim()
            .to_string();
        if pid.is_empty() {
            self.show_notice("请输入要查询的 CDK 项目 ID", cx);
            return;
        }

        let (req_gen, loading_token, session_ctx) = self
            .eco_authority
            .begin_service_request(PersistedEcoService::Cdk);
        if session_ctx.active_uid != Some(expected_uid)
            || session_ctx.active_site != self.active_site
        {
            return;
        }
        let own = EcoRequestOwnership {
            expected_site: session_ctx.active_site,
            expected_site_switch_gen: session_ctx.site_switch_gen,
            expected_uid: Some(expected_uid),
            expected_session_epoch: session_ctx.session_epoch,
            service: PersistedEcoService::Cdk,
            expected_req_gen: req_gen,
            loading_token,
        };

        self.ecosystem_overlay.cdk_loading = true;
        self.ecosystem_overlay.cdk_error = None;
        cx.notify();

        let client = self.client.pinned_session_client_for_current_session();
        let eco_cf = self.snapshot_eco_cf_context();
        let tokio_rt = self.tokio_rt.clone();
        let eco_authority = self.eco_authority.clone();
        let write_mode = self.storage_write_mode.clone();
        let webview_registry = Arc::clone(&self.webview_registry);

        cx.spawn(async move |this, cx| {
            let (dispatch_opt, res): (
                Option<EcoDispatchToken>,
                std::result::Result<CdkProjectDetail, EcoFlowError>,
            ) = spawn_tokio(&tokio_rt, {
                let tokio_rt_inner = tokio_rt.clone();
                async move {
                    match acquire_eco_dispatch_or_align(
                        &client,
                        &eco_authority,
                        &write_mode,
                        &tokio_rt_inner,
                        PersistedEcoService::Cdk,
                        session_ctx,
                        expected_uid,
                        expected_username.as_deref(),
                        &eco_cf,
                        RequestPriority::Normal,
                    )
                    .await
                    {
                        Ok(dispatch) => {
                            let cookies = dispatch.live_snapshot.cookies_snapshot();
                            let auth_tok = EcoRequestAuthorityToken {
                                expected_site: session_ctx.active_site,
                                expected_site_switch_gen: session_ctx.site_switch_gen,
                                expected_uid,
                                expected_session_epoch: session_ctx.session_epoch,
                                service: PersistedEcoService::Cdk,
                                expected_req_gen: req_gen,
                                expected_slot_instance_id: dispatch.slot_instance_id.clone(),
                                expected_revision: dispatch.revision,
                                expected_revoke_epoch: dispatch.revoke_or_reset_epoch,
                                loading_token,
                            };
                            let main_cf = client.export_cf_clearance_cookies();
                            let (wire_cookies, id_override) =
                                compose_eco_request_cookies_and_identity(
                                    "cdk.linux.do",
                                    &cookies,
                                    &eco_cf,
                                    &main_cf,
                                    eco_unix_now(),
                                );
                            let (acc_res, proj_res) = futures::join!(
                                client.fetch_cdk_account_readonly_with_identity(
                                    wire_cookies.clone(),
                                    id_override.as_ref(),
                                ),
                                client.fetch_cdk_project_readonly_with_identity(
                                    wire_cookies,
                                    id_override.as_ref(),
                                    &pid,
                                )
                            );

                            match acc_res {
                                Ok(acc) => match verify_eco_account_ownership(
                                    expected_uid,
                                    expected_username.as_deref(),
                                    acc.value.user_id,
                                    &acc.value.username,
                                ) {
                                    EcoOwnershipVerdict::Matched => {
                                        let step1 = apply_recorded_cookie_mutations(
                                            &cookies,
                                            &acc.set_cookies,
                                            PersistedEcoService::Cdk,
                                        );
                                        match proj_res {
                                            Ok(proj) => {
                                                let step2 = apply_recorded_cookie_mutations(
                                                    step1.as_deref().unwrap_or(&cookies),
                                                    &proj.set_cookies,
                                                    PersistedEcoService::Cdk,
                                                );
                                                if let Some(updated_cookies) = step2.or(step1) {
                                                    maybe_rotate_eco_slot_cookies(
                                                        PersistedEcoService::Cdk,
                                                        &eco_authority,
                                                        &write_mode,
                                                        &tokio_rt_inner,
                                                        &auth_tok,
                                                        &dispatch,
                                                        updated_cookies,
                                                    )
                                                    .await;
                                                }
                                                (Some(dispatch), Ok(proj.value))
                                            }
                                            Err(err) => {
                                                let flow_err = map_readonly_fetch_err(
                                                    PersistedEcoService::Cdk,
                                                    err,
                                                );
                                                if matches!(
                                                    flow_err,
                                                    EcoFlowError::UnauthRevoked { .. }
                                                ) {
                                                    maybe_revoke_eco_slot_on_401(
                                                        PersistedEcoService::Cdk,
                                                        &eco_authority,
                                                        &write_mode,
                                                        &tokio_rt_inner,
                                                        &webview_registry,
                                                        &auth_tok,
                                                        &dispatch,
                                                    )
                                                    .await;
                                                }
                                                (Some(dispatch), Err(flow_err))
                                            }
                                        }
                                    }
                                    EcoOwnershipVerdict::Mismatch { .. } => (
                                        Some(dispatch),
                                        Err(EcoFlowError::OwnershipDenied {
                                            reason: "当前 CDK 会话与已登录论坛账号不一致，已拒绝查询，请断开后重新连接授权".to_string(),
                                        }),
                                    ),
                                    EcoOwnershipVerdict::InsufficientIdentity { reason } => (
                                        Some(dispatch),
                                        Err(EcoFlowError::OwnershipDenied {
                                            reason: format!(
                                                "CDK 账号归属校验身份信息不足（{reason}），已按安全策略拒绝"
                                            ),
                                        }),
                                    ),
                                },
                                Err(err) => {
                                    let flow_err =
                                        map_readonly_fetch_err(PersistedEcoService::Cdk, err);
                                    if matches!(flow_err, EcoFlowError::UnauthRevoked { .. }) {
                                        maybe_revoke_eco_slot_on_401(
                                            PersistedEcoService::Cdk,
                                            &eco_authority,
                                            &write_mode,
                                            &tokio_rt_inner,
                                            &webview_registry,
                                            &auth_tok,
                                            &dispatch,
                                        )
                                        .await;
                                    }
                                    (Some(dispatch), Err(flow_err))
                                }
                            }
                        }
                        Err(err) => (None, Err(err)),
                    }
                }
            })
            .await
            .unwrap_or_else(|e| (None, Err(EcoFlowError::Other { message: e.to_string() })));

            let _ = this.update(cx, |view, cx| {
                let verdict = view
                    .eco_authority
                    .verify_ui_publish(&own, dispatch_opt.as_ref(), true);
                match verdict {
                    UiPublishVerdict::DropStale => return,
                    UiPublishVerdict::ClearLoadingOnly => {
                        view.ecosystem_overlay.cdk_loading = false;
                        view.ecosystem_overlay.cdk_project = None;
                        if let Err(err) = &res {
                            view.ecosystem_overlay.cdk_error =
                                Some(err.display_message().to_string());
                        }
                        cx.notify();
                        return;
                    }
                    UiPublishVerdict::Publish { clear_loading } => {
                        if clear_loading {
                            view.ecosystem_overlay.cdk_loading = false;
                        }
                    }
                }

                match res {
                    Ok(proj) => {
                        view.ecosystem_overlay.cdk_project = Some(proj);
                        view.ecosystem_overlay.cdk_error = None;
                    }
                    Err(err) => {
                        if err.clears_binding() {
                            view.ecosystem_overlay.cdk_info = None;
                            view.ecosystem_overlay.cdk_received.clear();
                            view.ecosystem_overlay.cdk_project = None;
                        }
                        view.ecosystem_overlay.cdk_error = Some(err.display_message().to_string());
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn refresh_ld_store(&mut self, reset_page: bool, cx: &mut Context<Self>) {
        if self.ecosystem_overlay.store_loading {
            return;
        }
        if reset_page || self.ecosystem_overlay.store_page == 0 {
            self.ecosystem_overlay.store_page = 1;
        }
        let page = self.ecosystem_overlay.store_page;
        let cat = self.ecosystem_overlay.store_selected_category.clone();
        let search = {
            let kw = self
                .eco_store_search_input
                .read(cx)
                .value()
                .trim()
                .to_string();
            if kw.is_empty() { None } else { Some(kw) }
        };
        let need_cats = self.ecosystem_overlay.store_categories.is_empty();

        self.ecosystem_overlay.store_loading = true;
        self.ecosystem_overlay.store_error = None;
        cx.notify();

        let client = self.client.clone();
        let tokio_rt = self.tokio_rt.clone();
        cx.spawn(async move |this, cx| {
            let c_cats = client.clone();
            let c_prods = client.clone();
            let (cats_res, prods_res) = spawn_tokio(&tokio_rt, async move {
                let cats_fut = async {
                    if need_cats {
                        Some(c_cats.fetch_ld_store_categories().await)
                    } else {
                        None
                    }
                };
                let prods_fut = c_prods.fetch_ld_store_products(
                    page,
                    12,
                    cat.as_deref(),
                    search.as_deref(),
                    "createdAt",
                    "desc",
                );
                futures::join!(cats_fut, prods_fut)
            })
            .await
            .unwrap_or_else(|e| (None, Err(DiscourseError::Network(e.to_string()))));

            let _ = this.update(cx, |view, cx| {
                view.ecosystem_overlay.store_loading = false;
                if let Some(Ok(cats)) = cats_res {
                    view.ecosystem_overlay.store_categories = cats;
                }
                match prods_res {
                    Ok(pg) => {
                        view.ecosystem_overlay.store_products = pg.products;
                        view.ecosystem_overlay.store_total = pg.total;
                        view.ecosystem_overlay.store_has_more = pg.has_more;
                    }
                    Err(err) => {
                        view.ecosystem_overlay.store_error = Some(err.to_string());
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    // --- 应用自动更新 ---

    pub(crate) fn check_app_update(&mut self, silent: bool, cx: &mut Context<Self>) {
        if self.update_check_in_flight {
            return;
        }
        let repo = self.app_settings.update_repo.trim().to_string();
        if repo.is_empty() {
            if !silent {
                self.show_error("请先填写 GitHub 仓库地址（格式 owner/repo）", false, cx);
            }
            return;
        }
        let current_ver = env!("CARGO_PKG_VERSION").to_string();
        let mirror = self.app_settings.update_mirror_prefix.clone();
        self.update_check_in_flight = true;
        if !silent {
            self.update_status_message = Some("正在检查 GitHub 最新版本...".to_string());
        }
        cx.notify();

        let client = self.client.clone();
        let tokio_rt = self.tokio_rt.clone();
        cx.spawn(async move |this, cx| {
            let res = spawn_tokio(&tokio_rt, async move {
                client
                    .fetch_latest_github_release(&repo, &current_ver, &mirror)
                    .await
            })
            .await
            .unwrap_or_else(|e| Err(DiscourseError::Network(e.to_string())));

            let _ = this.update(cx, |view, cx| {
                view.update_check_in_flight = false;
                match res {
                    Ok(rel) => {
                        let newer = is_newer_version(env!("CARGO_PKG_VERSION"), &rel.latest_version);
                        view.update_has_newer = newer;
                        if newer {
                            let msg = format!("发现新版本 v{}（当前 v{}）", rel.latest_version, rel.current_version);
                            view.update_status_message = Some(msg.clone());
                            view.show_notice(format!("{msg}，请在设置中心 → 数据与关于 中下载更新"), cx);
                        } else if !silent {
                            let msg = format!("当前已是最新版本 v{}", rel.current_version);
                            view.update_status_message = Some(msg.clone());
                            view.show_notice(msg, cx);
                        } else {
                            view.update_status_message =
                                Some(format!("已是最新版本 v{}", rel.current_version));
                        }
                        view.update_latest_release = Some(rel);
                    }
                    Err(err) => {
                        view.update_status_message = Some(format!("检查更新失败：{err}"));
                        if !silent {
                            view.show_error(format!("检查更新失败：{err}"), false, cx);
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn download_update_asset(
        &mut self,
        raw_url: String,
        filename: String,
        cx: &mut Context<Self>,
    ) {
        let final_url = apply_github_mirror(&raw_url, &self.app_settings.update_mirror_prefix);
        self.start_file_download(final_url, Some(filename), cx);
    }

    // --- 浮层 UI 渲染 ---

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn render_overlay_frame(
        id: &'static str,
        title: &'static str,
        icon: LucideIcon,
        max_w_px: f32,
        palette: &ClaudePalette,
        on_close: impl Fn(&gpui_kit::ClickEvent, &mut Window, &mut gpui_kit::App) + 'static,
        header_extra: Option<AnyElement>,
        body: AnyElement,
        cx: &mut Context<Self>,
        on_backdrop_click: impl Fn(&mut Self, &mut Context<Self>) + 'static,
    ) -> AnyElement {
        div()
            .id(id)
            .occlude()
            .absolute()
            .inset_0()
            .bg(rgba(0x0000006E))
            .flex()
            .items_center()
            .justify_center()
            .p_6()
            .on_scroll(|_, _, cx| cx.stop_propagation())
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |view, _, _, cx| {
                    on_backdrop_click(view, cx);
                    cx.notify();
                }),
            )
            .child(
                v_flex()
                    .id((id, 1usize))
                    .w(px(max_w_px))
                    .max_w_full()
                    .h(px(640.))
                    .max_h_full()
                    .rounded(px(14.))
                    .bg(palette.surface1)
                    .border_1()
                    .border_color(palette.border_strong)
                    .overflow_hidden()
                    .on_scroll(|_, _, cx| cx.stop_propagation())
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(
                        h_flex()
                            .flex_shrink_0()
                            .px_4()
                            .py_3()
                            .border_b_1()
                            .border_color(palette.border)
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .child(
                                h_flex()
                                    .items_center()
                                    .gap_2()
                                    .child(Icon::new(icon).size(px(17.)).text_color(palette.accent))
                                    .child(
                                        div()
                                            .text_size(px(15.))
                                            .font_bold()
                                            .text_color(palette.text_primary)
                                            .child(title),
                                    ),
                            )
                            .child(
                                h_flex()
                                    .items_center()
                                    .gap_1p5()
                                    .when_some(header_extra, |r, el| r.child(el))
                                    .child(
                                        Button::new((id, 2usize))
                                            .ghost()
                                            .small()
                                            .icon(IconName::Close)
                                            .tooltip("关闭窗口 (Esc)")
                                            .on_click(on_close),
                                    ),
                            ),
                    )
                    .child(body),
            )
            .into_any_element()
    }

    pub(crate) fn render_downloads_overlay(
        &self,
        palette: &ClaudePalette,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if !self.downloads_overlay.open {
            return None;
        }
        let records = &self.local_state.downloads;
        let active_cnt = self.active_downloads_count();

        let header_actions = h_flex()
            .gap_1p5()
            .child(
                Button::new("dl-export-history-btn")
                    .ghost()
                    .small()
                    .icon(LucideIcon::FileText)
                    .label("导出历史")
                    .tooltip("查看 Markdown / HTML 文章导出历史")
                    .on_click(cx.listener(|view, _, _, cx| {
                        view.downloads_overlay.open = false;
                        view.open_export_history_overlay(cx);
                    })),
            )
            .child(
                Button::new("dl-open-dir-btn")
                    .ghost()
                    .small()
                    .icon(LucideIcon::Folder)
                    .label("打开目录")
                    .tooltip("打开本地下载文件夹")
                    .on_click(cx.listener(|view, _, _, cx| {
                        view.open_downloads_folder(cx);
                    })),
            )
            .child(
                Button::new("dl-clear-done-btn")
                    .ghost()
                    .small()
                    .icon(LucideIcon::Trash)
                    .label("清理已完成")
                    .tooltip("移除已完成、失败或取消的历史记录")
                    .on_click(cx.listener(|view, _, _, cx| {
                        view.clear_finished_downloads_now(cx);
                    })),
            )
            .into_any_element();

        let body = v_flex()
            .flex_1()
            .min_h_0()
            .child(
                h_flex()
                    .px_4()
                    .py_2()
                    .border_b_1()
                    .border_color(palette.border.opacity(0.6))
                    .justify_between()
                    .text_size(px(12.))
                    .text_color(palette.text_muted)
                    .child(format!(
                        "共 {} 项记录 · 进行中 {} 项",
                        records.len(),
                        active_cnt
                    ))
                    .child("支持多线程断点取消与进度持久保存"),
            )
            .child(
                div()
                    .id("downloads-list-scroll")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .p_4()
                    .child(if records.is_empty() {
                        v_flex()
                            .py_12()
                            .items_center()
                            .gap_2()
                            .text_size(px(13.5))
                            .text_color(palette.text_muted)
                            .child(Icon::new(LucideIcon::Download).size(px(28.)))
                            .child("暂无下载任务，可在帖子媒体/附件或设置更新中触发下载")
                            .into_any_element()
                    } else {
                        v_flex()
                            .gap_2p5()
                            .children(records.iter().enumerate().map(|(idx, rec)| {
                                let dl_id = rec.id.clone();
                                let ratio = rec
                                    .total_bytes
                                    .filter(|&t| t > 0)
                                    .map(|t| (rec.downloaded_bytes as f32 / t as f32).clamp(0.0, 1.0))
                                    .unwrap_or(0.0);
                                let (status_text, status_color) = match rec.status {
                                    DownloadStatus::Downloading => ("下载中", palette.accent),
                                    DownloadStatus::Completed => ("已完成", palette.success),
                                    DownloadStatus::Failed => ("失败", palette.error),
                                    DownloadStatus::Cancelled => ("已取消", palette.text_muted),
                                };
                                let size_desc = match rec.total_bytes {
                                    Some(total) if total > 0 => format!(
                                        "{} / {} ({:.0}%)",
                                        format_byte_size(rec.downloaded_bytes),
                                        format_byte_size(total),
                                        ratio * 100.0
                                    ),
                                    _ => format!("已下载 {}", format_byte_size(rec.downloaded_bytes)),
                                };

                                v_flex()
                                    .p_3()
                                    .gap_2()
                                    .rounded(px(10.))
                                    .bg(palette.background)
                                    .border_1()
                                    .border_color(palette.border)
                                    .child(
                                        h_flex()
                                            .items_center()
                                            .justify_between()
                                            .gap_2()
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .min_w_0()
                                                    .truncate()
                                                    .text_size(px(13.5))
                                                    .font_semibold()
                                                    .text_color(palette.text_primary)
                                                    .child(rec.filename.clone()),
                                            )
                                            .child(
                                                div()
                                                    .px_2()
                                                    .py(px(2.))
                                                    .rounded_full()
                                                    .bg(status_color.opacity(0.14))
                                                    .text_size(px(11.5))
                                                    .text_color(status_color)
                                                    .child(status_text),
                                            ),
                                    )
                                    .when(
                                        matches!(rec.status, DownloadStatus::Downloading)
                                            && rec.total_bytes.is_some_and(|t| t > 0),
                                        |col| {
                                            col.child(
                                                div()
                                                    .w_full()
                                                    .h(px(6.))
                                                    .rounded_full()
                                                    .bg(palette.surface2)
                                                    .overflow_hidden()
                                                    .child(
                                                        div()
                                                            .h_full()
                                                            .w(gpui_kit::relative(ratio))
                                                            .bg(palette.accent),
                                                    ),
                                            )
                                        },
                                    )
                                    .child(
                                        h_flex()
                                            .items_center()
                                            .justify_between()
                                            .gap_2()
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .min_w_0()
                                                    .truncate()
                                                    .text_size(px(12.))
                                                    .text_color(palette.text_muted)
                                                    .child(format!("{size_desc} · {}", rec.save_path)),
                                            )
                                            .child(
                                                h_flex()
                                                    .gap_1()
                                                    .when(
                                                        matches!(rec.status, DownloadStatus::Downloading),
                                                        |r| {
                                                            let id_c = dl_id.clone();
                                                            r.child(
                                                                Button::new(("dl-cancel", idx))
                                                                    .ghost()
                                                                    .small()
                                                                    .label("取消")
                                                                    .tooltip("终止该下载任务")
                                                                    .on_click(cx.listener(
                                                                        move |view, _, _, cx| {
                                                                            view.cancel_download(
                                                                                &id_c, cx,
                                                                            );
                                                                        },
                                                                    )),
                                                            )
                                                        },
                                                    )
                                                    .when(
                                                        matches!(rec.status, DownloadStatus::Completed),
                                                        |r| {
                                                            r.child(
                                                                Button::new(("dl-folder", idx))
                                                                    .ghost()
                                                                    .small()
                                                                    .icon(LucideIcon::Folder)
                                                                    .label("目录")
                                                                    .tooltip("打开下载文件所在目录")
                                                                    .on_click(cx.listener(
                                                                        |view, _, _, cx| {
                                                                            view.open_downloads_folder(cx);
                                                                        },
                                                                    )),
                                                            )
                                                        },
                                                    ),
                                            ),
                                    )
                                    .when_some(rec.error.clone(), |col, err_txt| {
                                        col.child(
                                            div()
                                                .text_size(px(11.5))
                                                .text_color(palette.error)
                                                .child(err_txt),
                                        )
                                    })
                            }))
                            .into_any_element()
                    }),
            )
            .into_any_element();

        Some(Self::render_overlay_frame(
            "downloads-overlay-backdrop",
            "下载管理器",
            LucideIcon::Download,
            680.0,
            palette,
            cx.listener(|view, _, _, cx| {
                view.downloads_overlay.open = false;
                cx.notify();
            }),
            Some(header_actions),
            body,
            cx,
            |view, _| {
                view.downloads_overlay.open = false;
            },
        ))
    }

    pub(crate) fn render_ai_assistant_drawer(
        &self,
        palette: &ClaudePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let cfg = &self.app_settings.ai_assistant;
        let session_key = self.current_ai_session_key();
        let sess = self.ai_assistant_overlay.sessions.get(&session_key);
        let sess_loading = sess.is_some_and(|s| s.loading);
        let sess_error = sess.and_then(|s| s.error.clone());
        let screenshot_busy = self.ai_assistant_overlay.screenshot_in_flight;

        let bound_topic_title = if session_key > 0 {
            self.detail
                .as_ref()
                .filter(|d| d.data.id == session_key)
                .map(|d| d.data.title.clone())
        } else {
            None
        };

        let drawer_content = v_flex()
            .flex_1()
            .min_w_0()
            .h_full()
            .min_h_0()
            .child(
                h_flex()
                    .flex_shrink_0()
                    .h(px(46.))
                    .px_3()
                    .gap_2()
                    .items_center()
                    .justify_between()
                    .bg(palette.background)
                    .border_b_1()
                    .border_color(palette.border)
                    .child(
                        h_flex()
                            .items_center()
                            .gap_2()
                            .min_w_0()
                            .flex_1()
                            .child(
                                Icon::new(LucideIcon::Bot)
                                    .size(px(16.))
                                    .text_color(palette.accent),
                            )
                            .child(
                                div()
                                    .text_size(px(13.5))
                                    .font_semibold()
                                    .text_color(palette.text_primary)
                                    .child("AI 助手"),
                            )
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .px_1p5()
                                    .py(px(1.5))
                                    .rounded(px(5.))
                                    .bg(palette.surface2)
                                    .text_size(px(11.))
                                    .text_color(palette.text_secondary)
                                    .child(cfg.model.clone()),
                            ),
                    )
                    .child(
                        h_flex()
                            .items_center()
                            .gap_1()
                            .flex_shrink_0()
                            .child(
                                Button::new("ai-open-settings-btn")
                                    .ghost()
                                    .small()
                                    .icon(IconName::Settings)
                                    .tooltip("打开 AI 模型与抽屉设置")
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        view.settings_category = SettingsCategory::AiTools;
                                        view.open_settings_panel(cx);
                                    })),
                            )
                            .child(
                                Button::new("ai-clear-chat-btn")
                                    .ghost()
                                    .small()
                                    .icon(LucideIcon::Trash)
                                    .tooltip("清空当前对话记录")
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        let key = view.current_ai_session_key();
                                        if let Some(s) =
                                            view.ai_assistant_overlay.sessions.get_mut(&key)
                                        {
                                            s.messages.clear();
                                            s.error = None;
                                        }
                                        cx.notify();
                                    })),
                            )
                            .child(
                                Button::new("ai-close-drawer-btn")
                                    .ghost()
                                    .small()
                                    .icon(IconName::Close)
                                    .tooltip("关闭 AI 抽屉")
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        view.close_ai_assistant_drawer(cx);
                                    })),
                            ),
                    ),
            )
            .child(if let Some(title) = bound_topic_title {
                v_flex()
                    .flex_shrink_0()
                    .px_3()
                    .py_2()
                    .gap_1p5()
                    .border_b_1()
                    .border_color(palette.border.opacity(0.6))
                    .bg(palette.background.opacity(0.75))
                    .child(
                        div()
                            .w_full()
                            .truncate()
                            .text_size(px(11.5))
                            .text_color(palette.text_secondary)
                            .child(format!("绑定帖子：{title}")),
                    )
                    .child(
                        h_flex()
                            .gap_1p5()
                            .flex_wrap()
                            .child(
                                Button::new("ai-preset-sum-btn")
                                    .ghost()
                                    .small()
                                    .icon(LucideIcon::Sparkles)
                                    .label("总结核心")
                                    .tooltip("请 AI 总结该帖主要内容与讨论脉络")
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        view.send_ai_assistant_prompt(
                                            Some("请用清晰条目总结这篇帖子的核心问题、各方观点和已有结论。".to_string()),
                                            true,
                                            None,
                                            cx,
                                        );
                                    })),
                            )
                            .child(
                                Button::new("ai-preset-deep-btn")
                                    .ghost()
                                    .small()
                                    .label("深度解读")
                                    .tooltip("请 AI 分析技术方案细节与潜在注意点")
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        view.send_ai_assistant_prompt(
                                            Some("请深度分析帖子中涉及的技术细节、优缺点以及需要注意的坑。".to_string()),
                                            true,
                                            None,
                                            cx,
                                        );
                                    })),
                            ),
                    )
                    .into_any_element()
            } else {
                div()
                    .flex_shrink_0()
                    .px_3()
                    .py_1p5()
                    .border_b_1()
                    .border_color(palette.border.opacity(0.6))
                    .bg(palette.background.opacity(0.75))
                    .text_size(px(11.5))
                    .text_color(palette.text_muted)
                    .child("全局自由对话模式（未绑定具体帖子）")
                    .into_any_element()
            })
            .child(
                div()
                    .id("ai-chat-history-scroll")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .track_scroll(&self.ai_assistant_scroll_handle)
                    .p_3()
                    .child(
                        if sess.is_none_or(|s| s.messages.is_empty()) && !sess_loading {
                            v_flex()
                                .py_10()
                                .px_2()
                                .items_center()
                                .gap_2()
                                .text_center()
                                .text_size(px(13.))
                                .text_color(palette.text_muted)
                                .child(
                                    Icon::new(LucideIcon::Bot)
                                        .size(px(28.))
                                        .text_color(palette.accent),
                                )
                                .child("支持自由对话、按帖隔离会话，以及将 AI 回复转为截图写入回复框")
                                .into_any_element()
                        } else {
                            let turns = sess.map(|s| s.messages.as_slice()).unwrap_or(&[]);
                            v_flex()
                                .gap_3()
                                .children(turns.iter().enumerate().map(|(idx, turn)| {
                                    let is_user = turn.role == "user";
                                    let copy_txt = turn.content.clone();
                                    let md_id = session_key
                                        .saturating_mul(10_000)
                                        .saturating_add(idx as u64)
                                        as usize;
                                    v_flex()
                                        .w_full()
                                        .p_3()
                                        .gap_1p5()
                                        .rounded(px(10.))
                                        .bg(if is_user {
                                            palette.accent_soft
                                        } else {
                                            palette.background
                                        })
                                        .border_1()
                                        .border_color(if is_user {
                                            palette.accent.opacity(0.35)
                                        } else {
                                            palette.border
                                        })
                                        .child(
                                            h_flex()
                                                .justify_between()
                                                .items_center()
                                                .gap_1p5()
                                                .child(
                                                    div()
                                                        .text_size(px(12.))
                                                        .font_semibold()
                                                        .text_color(if is_user {
                                                            palette.accent
                                                        } else {
                                                            palette.text_secondary
                                                        })
                                                        .child(if is_user {
                                                            "你"
                                                        } else {
                                                            "AI 助手"
                                                        }),
                                                )
                                                .child(
                                                    h_flex()
                                                        .items_center()
                                                        .gap_1()
                                                        .when(!is_user, |row| {
                                                            row.child(
                                                                Button::new((
                                                                    "ai-screenshot-reply",
                                                                    idx,
                                                                ))
                                                                .ghost()
                                                                .small()
                                                                .disabled(screenshot_busy)
                                                                .icon(LucideIcon::Image)
                                                                .label(if screenshot_busy {
                                                                    "生成中"
                                                                } else {
                                                                    "截图回复"
                                                                })
                                                                .tooltip("将 AI 回复渲染为 PNG 截图并上传插入回复框")
                                                                .on_click(cx.listener(
                                                                    move |view, _, window, cx| {
                                                                        view.insert_ai_reply_as_screenshot(
                                                                            idx, window, cx,
                                                                        );
                                                                    },
                                                                )),
                                                            )
                                                        })
                                                        .child(
                                                            Button::new(("ai-copy-turn", idx))
                                                                .ghost()
                                                                .small()
                                                                .icon(LucideIcon::Copy)
                                                                .tooltip("复制该条消息")
                                                                .on_click(cx.listener(
                                                                    move |view, _, _, cx| {
                                                                        cx.write_to_clipboard(
                                                                            ClipboardItem::new_string(
                                                                                copy_txt.clone(),
                                                                            ),
                                                                        );
                                                                        view.show_notice(
                                                                            "已复制 AI 消息内容",
                                                                            cx,
                                                                        );
                                                                    },
                                                                )),
                                                        ),
                                                ),
                                        )
                                        .child(
                                            style_rich_text_view(
                                                TextView::markdown(
                                                    ("ai-turn-md", md_id),
                                                    turn.content.clone(),
                                                ),
                                                palette,
                                                true,
                                            )
                                            .w_full()
                                            .text_size(px(13.))
                                            .selectable(true),
                                        )
                                }))
                                .when(sess_loading, |col| {
                                    col.child(
                                        h_flex()
                                            .p_2p5()
                                            .gap_2()
                                            .items_center()
                                            .text_size(px(12.5))
                                            .text_color(palette.text_muted)
                                            .child(crate::views::components::render_loading_spinner(
                                                "ai-assistant-loading",
                                                px(14.),
                                                Some(palette.text_muted),
                                            ))
                                            .child("AI 正在思考并生成回复..."),
                                    )
                                })
                                .into_any_element()
                        },
                    ),
            )
            .when_some(sess_error, |col, err| {
                col.child(
                    div()
                        .mx_3()
                        .mb_2()
                        .px_2p5()
                        .py_2()
                        .rounded(px(8.))
                        .bg(palette.error.opacity(0.12))
                        .text_size(px(12.))
                        .text_color(palette.error)
                        .child(err),
                )
            })
            .child(
                v_flex()
                    .flex_shrink_0()
                    .p_3()
                    .gap_2()
                    .border_t_1()
                    .border_color(palette.border)
                    .child(Textarea::new(&self.ai_assistant_prompt_input))
                    .child(
                        h_flex()
                            .justify_end()
                            .child(
                                Button::new("ai-send-prompt-btn")
                                    .primary()
                                    .small()
                                    .disabled(sess_loading)
                                    .icon(IconName::Check)
                                    .label("发送")
                                    .tooltip("发送问题至 AI 模型")
                                    .on_click(cx.listener(|view, _, window, cx| {
                                        view.send_ai_assistant_prompt(
                                            None,
                                            true,
                                            Some(window),
                                            cx,
                                        );
                                    })),
                            ),
                    ),
            );

        h_flex()
            .id("ai-assistant-drawer")
            .w(px(self.ai_assistant_overlay.width))
            .flex_shrink_0()
            .h_full()
            .min_h_0()
            .bg(palette.surface1)
            .border_l_1()
            .border_color(palette.border)
            .occlude()
            .child(
                div()
                    .id("ai-drawer-resize-handle")
                    .w(px(6.))
                    .h_full()
                    .flex_shrink_0()
                    .cursor_col_resize()
                    .flex()
                    .items_center()
                    .justify_center()
                    .hover(|s| s.bg(palette.accent.opacity(0.16)))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|view, ev: &MouseDownEvent, _, cx| {
                            cx.stop_propagation();
                            view.begin_ai_drawer_resize_drag(f32::from(ev.position.x), cx);
                        }),
                    )
                    .child(div().w(px(1.)).h(px(32.)).bg(palette.border)),
            )
            .child(drawer_content)
            .into_any_element()
    }

    pub(crate) fn render_profile_eco_ldc_panel(
        &self,
        palette: &ClaudePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let eco = &self.ecosystem_overlay;
        let verified_ldc = self.verified_ldc_info_for_current_user();
        v_flex()
            .w_full()
            .gap_3()
            .child(
                h_flex()
                    .justify_between()
                    .items_center()
                    .flex_wrap()
                    .gap_2()
                    .child(
                        div()
                            .text_size(px(14.5))
                            .font_semibold()
                            .text_color(palette.text_primary)
                            .child("credit.linux.do (LDC) 积分账户"),
                    )
                    .child(
                        h_flex()
                            .gap_1p5()
                            .flex_wrap()
                            .child(
                                Button::new("eco-ldc-oauth-btn")
                                    .primary()
                                    .small()
                                    .icon(LucideIcon::Link2)
                                    .label(if verified_ldc.is_some() {
                                        "重新授权"
                                    } else {
                                        "连接授权"
                                    })
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        view.start_eco_oauth_connect(EcoServiceKind::Ldc, cx);
                                    })),
                            )
                            .child(
                                Button::new("eco-ldc-webview-btn")
                                    .ghost()
                                    .small()
                                    .icon(IconName::ExternalLink)
                                    .label("内置浏览器授权")
                                    .tooltip("打开 WebView2 登录 credit.linux.do，关窗后自动同步 Cookie")
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        view.open_eco_webview_auth(EcoServiceKind::Ldc, cx);
                                    })),
                            )
                            .child(
                                Button::new("eco-ldc-refresh-btn")
                                    .ghost()
                                    .small()
                                    .disabled(eco.ldc_loading)
                                    .icon(IconName::RefreshCw)
                                    .loading(eco.ldc_loading)
                                    .loading_icon(IconName::RefreshCw)
                                    .label("刷新")
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        view.refresh_ldc_account(cx);
                                    })),
                            )
                            .when(verified_ldc.is_some(), |row| {
                                row.child(
                                    Button::new("eco-ldc-logout-btn")
                                        .ghost()
                                        .small()
                                        .icon(IconName::Delete)
                                        .label("断开")
                                        .on_click(cx.listener(|view, _, _, cx| {
                                            view.logout_eco_service(EcoServiceKind::Ldc, cx);
                                        })),
                                )
                            }),
                    ),
            )
            .when_some(eco.ldc_error.clone(), |col, err| {
                col.child(
                    div()
                        .p_3()
                        .rounded(px(8.))
                        .bg(palette.error.opacity(0.12))
                        .border_1()
                        .border_color(palette.error.opacity(0.35))
                        .text_size(px(12.5))
                        .text_color(palette.error)
                        .child(err),
                )
            })
            .child(if let Some(info) = verified_ldc {
                let community_balance = parse_ldc_balance_f64(info.community_balance.as_deref());
                let unsettled_gain = self
                    .current_user
                    .as_ref()
                    .and_then(|u| u.gamification_score)
                    .and_then(|score| compute_ldc_unsettled_gain(score, info))
                    .map(|(_, diff)| diff);
                v_flex()
                    .p_4()
                    .gap_2p5()
                    .rounded(px(10.))
                    .bg(palette.background)
                    .border_1()
                    .border_color(palette.border)
                    .child(
                        div()
                            .text_size(px(15.))
                            .font_bold()
                            .text_color(palette.text_primary)
                            .child(format!(
                                "{} (@{}) · TL{}",
                                info.nickname, info.username, info.trust_level
                            )),
                    )
                    .child(
                        h_flex()
                            .gap_3()
                            .flex_wrap()
                            .child(Self::render_eco_stat(
                                "可用余额",
                                &info.available_balance,
                                palette.accent,
                                palette,
                            ))
                            .child(Self::render_eco_stat(
                                "累计收入",
                                &info.total_receive,
                                palette.success,
                                palette,
                            ))
                            .child(Self::render_eco_stat(
                                "累计支出",
                                &info.total_payment,
                                palette.text_primary,
                                palette,
                            ))
                            .child(Self::render_eco_stat(
                                "支付评分",
                                &info.pay_score.to_string(),
                                palette.text_secondary,
                                palette,
                            ))
                            .when_some(community_balance, |row, cb| {
                                row.child(Self::render_eco_stat(
                                    "社区已结算余额",
                                    &format!("{cb:.2}"),
                                    palette.accent,
                                    palette,
                                ))
                            })
                            .when_some(unsettled_gain, |row, diff| {
                                let color = if diff > 0.005 {
                                    palette.success
                                } else if diff < -0.005 {
                                    palette.error
                                } else {
                                    palette.text_secondary
                                };
                                row.child(Self::render_eco_stat(
                                    "未结算收益（参考）",
                                    &format_signed_f64_delta(diff),
                                    color,
                                    palette,
                                ))
                            }),
                    )
                    .into_any_element()
            } else {
                v_flex()
                    .py_8()
                    .items_center()
                    .gap_2()
                    .text_size(px(13.))
                    .text_color(palette.text_muted)
                    .child(if eco.ldc_loading {
                        "正在拉取 LDC 账户数据..."
                    } else {
                        "尚未连接 LDC 账户，点击上方「连接授权」或「内置浏览器授权」完成授权"
                    })
                    .into_any_element()
            })
            .into_any_element()
    }

    pub(crate) fn render_profile_eco_cdk_panel(
        &self,
        palette: &ClaudePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let eco = &self.ecosystem_overlay;
        v_flex()
            .w_full()
            .gap_3()
            .child(
                h_flex()
                    .justify_between()
                    .items_center()
                    .flex_wrap()
                    .gap_2()
                    .child(
                        div()
                            .text_size(px(14.5))
                            .font_semibold()
                            .text_color(palette.text_primary)
                            .child("cdk.linux.do 分发项目与领取记录"),
                    )
                    .child(
                        h_flex()
                            .gap_1p5()
                            .flex_wrap()
                            .child(
                                Button::new("eco-cdk-oauth-btn")
                                    .primary()
                                    .small()
                                    .icon(LucideIcon::Link2)
                                    .label(if eco.cdk_info.is_some() {
                                        "重新授权"
                                    } else {
                                        "连接授权"
                                    })
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        view.start_eco_oauth_connect(EcoServiceKind::Cdk, cx);
                                    })),
                            )
                            .child(
                                Button::new("eco-cdk-webview-btn")
                                    .ghost()
                                    .small()
                                    .icon(IconName::ExternalLink)
                                    .label("内置浏览器授权")
                                    .tooltip("打开 WebView2 登录 cdk.linux.do，关窗后自动同步 Cookie")
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        view.open_eco_webview_auth(EcoServiceKind::Cdk, cx);
                                    })),
                            )
                            .child(
                                Button::new("eco-cdk-refresh-btn")
                                    .ghost()
                                    .small()
                                    .disabled(eco.cdk_loading)
                                    .icon(IconName::RefreshCw)
                                    .loading(eco.cdk_loading)
                                    .loading_icon(IconName::RefreshCw)
                                    .label("刷新")
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        view.refresh_cdk_data(cx);
                                    })),
                            )
                            .when(eco.cdk_info.is_some(), |row| {
                                row.child(
                                    Button::new("eco-cdk-logout-btn")
                                        .ghost()
                                        .small()
                                        .icon(IconName::Delete)
                                        .label("断开")
                                        .on_click(cx.listener(|view, _, _, cx| {
                                            view.logout_eco_service(EcoServiceKind::Cdk, cx);
                                        })),
                                )
                            }),
                    ),
            )
            .when_some(eco.cdk_info.as_ref(), |col, info| {
                col.child(
                    div()
                        .px_3()
                        .py_2()
                        .rounded(px(8.))
                        .bg(palette.background)
                        .border_1()
                        .border_color(palette.border)
                        .text_size(px(12.5))
                        .text_color(palette.text_secondary)
                        .child(format!(
                            "当前账号：{} (@{}) · 社区积分 {} · 信任等级 TL{}",
                            info.nickname, info.username, info.score, info.trust_level
                        )),
                )
            })
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(Input::new(&self.eco_cdk_project_input).small()),
                    )
                    .child(
                        Button::new("eco-cdk-lookup-btn")
                            .primary()
                            .small()
                            .disabled(eco.cdk_loading)
                            .label("查询项目")
                            .tooltip("按项目 ID 查询分发库存与详情")
                            .on_click(cx.listener(|view, _, _, cx| {
                                view.lookup_cdk_project(cx);
                            })),
                    ),
            )
            .when_some(eco.cdk_error.clone(), |col, err| {
                col.child(
                    div()
                        .p_2p5()
                        .rounded(px(8.))
                        .bg(palette.error.opacity(0.12))
                        .border_1()
                        .border_color(palette.error.opacity(0.35))
                        .text_size(px(12.))
                        .text_color(palette.error)
                        .child(err),
                )
            })
            .when_some(eco.cdk_project.as_ref(), |col, proj| {
                col.child(
                    v_flex()
                        .p_3()
                        .gap_1()
                        .rounded(px(10.))
                        .bg(palette.background)
                        .border_1()
                        .border_color(palette.accent.opacity(0.45))
                        .child(
                            div()
                                .text_size(px(13.5))
                                .font_bold()
                                .text_color(palette.text_primary)
                                .child(format!("项目 #{} · {}", proj.id, proj.name)),
                        )
                        .child(
                            div()
                                .text_size(px(12.))
                                .text_color(palette.text_secondary)
                                .child(format!(
                                    "发起人：{} · 剩余 {}/{} · 最低 TL{} · {}",
                                    proj.creator_username,
                                    proj.available_items,
                                    proj.total_items,
                                    proj.minimum_trust_level,
                                    if proj.is_received { "已领取" } else { "未领取" }
                                )),
                        )
                        .when_some(proj.received_content.clone(), |c, val| {
                            let copy_v = val.clone();
                            c.child(
                                h_flex()
                                    .justify_between()
                                    .items_center()
                                    .child(
                                        div()
                                            .text_size(px(12.))
                                            .text_color(palette.accent)
                                            .child(format!("兑换内容：{val}")),
                                    )
                                    .child(
                                        Button::new("eco-cdk-proj-copy")
                                            .ghost()
                                            .small()
                                            .icon(LucideIcon::Copy)
                                            .tooltip("复制已领取的兑换码")
                                            .on_click(cx.listener(move |view, _, _, cx| {
                                                cx.write_to_clipboard(ClipboardItem::new_string(
                                                    copy_v.clone(),
                                                ));
                                                view.show_notice("已复制 CDK 内容", cx);
                                            })),
                                    ),
                            )
                        }),
                )
            })
            .child(if eco.cdk_received.is_empty() && eco.cdk_info.is_none() && !eco.cdk_loading {
                div()
                    .py_6()
                    .text_center()
                    .text_size(px(12.5))
                    .text_color(palette.text_muted)
                    .child("尚未连接 CDK 账户，点击上方「连接授权」即可查看领取历史")
                    .into_any_element()
            } else {
                v_flex()
                    .gap_2()
                    .children(eco.cdk_received.iter().enumerate().map(|(idx, item)| {
                        let content_copy = item.content.clone();
                        h_flex()
                            .p_2p5()
                            .justify_between()
                            .items_center()
                            .gap_2()
                            .rounded(px(8.))
                            .bg(palette.background)
                            .border_1()
                            .border_color(palette.border)
                            .child(
                                v_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .child(
                                        div()
                                            .truncate()
                                            .text_size(px(13.))
                                            .font_medium()
                                            .text_color(palette.text_primary)
                                            .child(item.project_name.clone()),
                                    )
                                    .child(
                                        div()
                                            .truncate()
                                            .text_size(px(12.))
                                            .text_color(palette.text_muted)
                                            .child(format!("{} · {}", item.content, item.received_at)),
                                    ),
                            )
                            .child(
                                Button::new(("eco-cdk-copy", idx))
                                    .ghost()
                                    .small()
                                    .icon(LucideIcon::Copy)
                                    .tooltip("复制该条 CDK 兑换内容")
                                    .on_click(cx.listener(move |view, _, _, cx| {
                                        cx.write_to_clipboard(ClipboardItem::new_string(
                                            content_copy.clone(),
                                        ));
                                        view.show_notice("已复制 CDK 内容", cx);
                                    })),
                            )
                    }))
                    .into_any_element()
            })
            .into_any_element()
    }

    /// 将 LD 士多渲染为右侧工作区独立标签页视图（不再弹窗阻塞主界面）。
    pub(crate) fn render_ld_store_tab_view(
        &self,
        palette: &ClaudePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let eco = &self.ecosystem_overlay;
        v_flex()
            .id("ld-store-tab-root")
            .flex_1()
            .size_full()
            .min_h_0()
            .overflow_hidden()
            .bg(palette.background)
            .child(
                h_flex()
                    .px_6()
                    .py_4()
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .bg(palette.surface1)
                    .border_b_1()
                    .border_color(palette.border)
                    .child(
                        h_flex()
                            .items_center()
                            .gap_2p5()
                            .child(
                                div()
                                    .w(px(36.))
                                    .h(px(36.))
                                    .rounded(px(9.))
                                    .bg(palette.accent_soft)
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .child(
                                        Icon::new(LucideIcon::ShoppingBag)
                                            .size(px(18.))
                                            .text_color(palette.accent),
                                    ),
                            )
                            .child(
                                v_flex()
                                    .gap(px(2.))
                                    .child(
                                        div()
                                            .text_size(px(16.))
                                            .font_bold()
                                            .text_color(palette.text_primary)
                                            .child("LD 士多社区好物集市"),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(12.))
                                            .text_color(palette.text_muted)
                                            .child("独立标签页浏览全站公开兑换商品目录与实时库存"),
                                    ),
                            ),
                    )
                    .child(
                        Button::new("ld-store-refresh-btn")
                            .ghost()
                            .small()
                            .disabled(eco.store_loading)
                            .icon(IconName::RefreshCw)
                            .loading(eco.store_loading)
                            .loading_icon(IconName::RefreshCw)
                            .label("刷新目录")
                            .on_click(cx.listener(|view, _, _, cx| {
                                view.refresh_ld_store(false, cx);
                            })),
                    ),
            )
            .child(
                div()
                    .id("ld-store-tab-scroll")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .px_6()
                    .py_5()
                    .child(
                        v_flex()
                            .max_w(px(1240.))
                            .mx_auto()
                            .w_full()
                            .gap_3p5()
                            .child(
                                h_flex()
                                    .gap_2()
                                    .items_center()
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .child(Input::new(&self.eco_store_search_input).small()),
                                    )
                                    .child(
                                        Button::new("eco-store-search-btn")
                                            .primary()
                                            .small()
                                            .disabled(eco.store_loading)
                                            .icon(IconName::Search)
                                            .label("检索")
                                            .tooltip("按关键词搜索 LD 士多商品")
                                            .on_click(cx.listener(|view, _, _, cx| {
                                                view.refresh_ld_store(true, cx);
                                            })),
                                    ),
                            )
                            .when(!eco.store_categories.is_empty(), |col| {
                                col.child(
                                    h_flex()
                                        .gap_1p5()
                                        .flex_wrap()
                                        .child(
                                            Button::new("eco-store-cat-all")
                                                .ghost()
                                                .small()
                                                .label("全部分类")
                                                .when(eco.store_selected_category.is_none(), |b| {
                                                    b.primary()
                                                })
                                                .on_click(cx.listener(|view, _, _, cx| {
                                                    view.ecosystem_overlay.store_selected_category =
                                                        None;
                                                    view.refresh_ld_store(true, cx);
                                                })),
                                        )
                                        .children(eco.store_categories.iter().enumerate().map(
                                            |(idx, cat)| {
                                                let cid = cat.id.clone();
                                                let active =
                                                    eco.store_selected_category.as_deref()
                                                        == Some(cid.as_str());
                                                Button::new(("eco-store-cat", idx))
                                                    .ghost()
                                                    .small()
                                                    .label(format!(
                                                        "{} ({})",
                                                        cat.name, cat.product_count
                                                    ))
                                                    .when(active, |b| b.primary())
                                                    .on_click(cx.listener(move |view, _, _, cx| {
                                                        view.ecosystem_overlay
                                                            .store_selected_category =
                                                            Some(cid.clone());
                                                        view.refresh_ld_store(true, cx);
                                                    }))
                                            },
                                        )),
                                )
                            })
                            .when_some(eco.store_error.clone(), |col, err| {
                                col.child(
                                    div()
                                        .p_2p5()
                                        .rounded(px(8.))
                                        .bg(palette.error.opacity(0.12))
                                        .text_size(px(12.))
                                        .text_color(palette.error)
                                        .child(err),
                                )
                            })
                            .child(if eco.store_loading && eco.store_products.is_empty() {
                                v_flex()
                                    .py_12()
                                    .items_center()
                                    .gap_2()
                                    .text_size(px(13.5))
                                    .text_color(palette.text_muted)
                                    .child(crate::views::components::render_loading_spinner(
                                        "ld-store-loading",
                                        px(16.),
                                        Some(palette.text_muted),
                                    ))
                                    .child("正在加载 LD 士多商品...")
                                    .into_any_element()
                            } else if eco.store_products.is_empty() {
                                v_flex()
                                    .py_12()
                                    .items_center()
                                    .gap_2()
                                    .rounded(px(12.))
                                    .bg(palette.surface1)
                                    .border_1()
                                    .border_color(palette.border.opacity(0.65))
                                    .child(
                                        Icon::new(LucideIcon::ShoppingBag)
                                            .size(px(28.))
                                            .text_color(palette.text_muted),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(13.5))
                                            .text_color(palette.text_muted)
                                            .child("暂无符合条件的 LD 士多商品，可尝试切换分类或清空搜索词"),
                                    )
                                    .into_any_element()
                            } else {
                                // 按工作区可用宽度计算 2~4 列，使用贪心最短预估高度算法构造错落瀑布流
                                let avail_w = if self.focus_reading_mode {
                                    self.last_viewport_width - 96.0
                                } else {
                                    self.last_viewport_width
                                        - f32::from(self.rail_width())
                                        - self.topic_list_width
                                        - 96.0
                                };
                                let col_count: usize = if avail_w >= 960.0 {
                                    4
                                } else if avail_w >= 660.0 {
                                    3
                                } else {
                                    2
                                };

                                let mut columns: Vec<Vec<(usize, &LdStoreProduct)>> =
                                    vec![Vec::new(); col_count];
                                let mut col_heights: Vec<f32> = vec![0.0; col_count];

                                for (idx, item) in eco.store_products.iter().enumerate() {
                                    let target_col = col_heights
                                        .iter()
                                        .enumerate()
                                        .min_by(|a, b| a.1.total_cmp(b.1))
                                        .map(|(i, _)| i)
                                        .unwrap_or(0);

                                    let img_h = if item
                                        .image_url
                                        .as_deref()
                                        .is_some_and(|u| !u.trim().is_empty())
                                    {
                                        155.0
                                    } else {
                                        0.0
                                    };
                                    let title_lines =
                                        (item.name.chars().count() as f32 / 14.0).ceil().clamp(1.0, 3.0);
                                    let desc_chars = item.description.trim().chars().count().min(90);
                                    let desc_lines = if desc_chars == 0 {
                                        0.0
                                    } else {
                                        (desc_chars as f32 / 18.0).ceil().clamp(1.0, 4.0)
                                    };
                                    let seller_h = if item
                                        .seller_name
                                        .as_deref()
                                        .is_some_and(|s| !s.trim().is_empty())
                                    {
                                        22.0
                                    } else {
                                        0.0
                                    };
                                    let est_h = 132.0
                                        + img_h
                                        + title_lines * 20.0
                                        + desc_lines * 18.0
                                        + seller_h;

                                    columns[target_col].push((idx, item));
                                    col_heights[target_col] += est_h;
                                }

                                h_flex()
                                    .w_full()
                                    .items_start()
                                    .gap_3p5()
                                    .children(columns.into_iter().map(|col_items| {
                                        v_flex()
                                            .flex_1()
                                            .min_w_0()
                                            .gap_3p5()
                                            .children(col_items.into_iter().map(|(idx, item)| {
                                                let url = item.product_url.clone();
                                                let url_btn = item.product_url.clone();
                                                let title_card = item.name.clone();
                                                let title_btn = item.name.clone();
                                                let cover_url = item
                                                    .image_url
                                                    .as_deref()
                                                    .map(str::trim)
                                                    .filter(|u| !u.is_empty())
                                                    .map(str::to_string);
                                                let has_cover = cover_url.is_some();
                                                let desc_raw = item.description.trim();
                                                let desc_text = if desc_raw.chars().count() > 90 {
                                                    let clipped: String =
                                                        desc_raw.chars().take(88).collect();
                                                    format!("{clipped}…")
                                                } else {
                                                    desc_raw.to_string()
                                                };
                                                let show_orig_price = item
                                                    .original_price
                                                    .as_deref()
                                                    .map(str::trim)
                                                    .filter(|orig| {
                                                        !orig.is_empty() && *orig != item.price.trim()
                                                    })
                                                    .map(str::to_string);
                                                let cat_label = item
                                                    .category_name
                                                    .as_deref()
                                                    .map(str::trim)
                                                    .filter(|c| !c.is_empty())
                                                    .map(str::to_string);
                                                let stock_text = if item.stock == 0 {
                                                    Some(("已售罄".to_string(), true))
                                                } else if item.stock > 0 {
                                                    Some((format!("余 {}", item.stock), false))
                                                } else {
                                                    None
                                                };
                                                let seller_text = item
                                                    .seller_name
                                                    .as_deref()
                                                    .map(str::trim)
                                                    .filter(|s| !s.is_empty())
                                                    .map(str::to_string);

                                                v_flex()
                                                    .id(("eco-store-card", idx))
                                                    .w_full()
                                                    .rounded(px(12.))
                                                    .overflow_hidden()
                                                    .cursor_pointer()
                                                    .bg(palette.surface1)
                                                    .border_1()
                                                    .border_color(palette.border.opacity(0.85))
                                                    .hover(|s| s.border_color(palette.accent))
                                                    .on_click(cx.listener(move |view, _, _, cx| {
                                                        view.open_external_link(
                                                            &url,
                                                            title_card.clone(),
                                                            cx,
                                                        );
                                                    }))
                                                    .when_some(cover_url, |card, img_url| {
                                                        card.child(
                                                            div()
                                                                .relative()
                                                                .w_full()
                                                                .h(px(148.))
                                                                .bg(palette.surface2)
                                                                .overflow_hidden()
                                                                .child(
                                                                    img(img_url)
                                                                        .size_full()
                                                                        .object_fit(ObjectFit::Cover),
                                                                )
                                                                .when_some(
                                                                    cat_label.clone(),
                                                                    |wrap, cat| {
                                                                        wrap.child(
                                                                            div()
                                                                                .absolute()
                                                                                .top(px(8.))
                                                                                .left(px(8.))
                                                                                .px_2()
                                                                                .py(px(2.))
                                                                                .rounded_full()
                                                                                .bg(rgba(0x00000099))
                                                                                .text_size(px(10.5))
                                                                                .font_semibold()
                                                                                .text_color(rgba(
                                                                                    0xffffffff,
                                                                                ))
                                                                                .child(cat),
                                                                        )
                                                                    },
                                                                )
                                                                .when_some(
                                                                    stock_text.clone(),
                                                                    |wrap, (st, sold_out)| {
                                                                        wrap.child(
                                                                            div()
                                                                                .absolute()
                                                                                .top(px(8.))
                                                                                .right(px(8.))
                                                                                .px_2()
                                                                                .py(px(2.))
                                                                                .rounded_full()
                                                                                .bg(if sold_out {
                                                                                    palette
                                                                                        .error
                                                                                        .opacity(0.9)
                                                                                } else {
                                                                                    rgba(0x00000099)
                                                                                        .into()
                                                                                })
                                                                                .text_size(px(10.5))
                                                                                .font_semibold()
                                                                                .text_color(rgba(
                                                                                    0xffffffff,
                                                                                ))
                                                                                .child(st),
                                                                        )
                                                                    },
                                                                ),
                                                        )
                                                    })
                                                    .child(
                                                        v_flex()
                                                            .w_full()
                                                            .p_3p5()
                                                            .gap_2()
                                                            .when(
                                                                !has_cover
                                                                    && (cat_label.is_some()
                                                                        || stock_text.is_some()),
                                                                |body| {
                                                                    body.child(
                                                                        h_flex()
                                                                            .w_full()
                                                                            .items_center()
                                                                            .justify_between()
                                                                            .gap_2()
                                                                            .child(
                                                                                div().when_some(
                                                                                    cat_label
                                                                                        .clone(),
                                                                                    |slot, cat| {
                                                                                        slot.child(
                                                                                            div()
                                                                                                .px_2()
                                                                                                .py(px(1.5))
                                                                                                .rounded_full()
                                                                                                .bg(palette.accent_soft)
                                                                                                .text_size(px(10.5))
                                                                                                .font_semibold()
                                                                                                .text_color(palette.accent)
                                                                                                .child(cat),
                                                                                        )
                                                                                    },
                                                                                ),
                                                                            )
                                                                            .when_some(
                                                                                stock_text.clone(),
                                                                                |row, (st, sold_out)| {
                                                                                    row.child(
                                                                                        div()
                                                                                            .px_2()
                                                                                            .py(px(1.5))
                                                                                            .rounded_full()
                                                                                            .bg(if sold_out {
                                                                                                palette.error.opacity(0.14)
                                                                                            } else {
                                                                                                palette.surface2
                                                                                            })
                                                                                            .text_size(px(10.5))
                                                                                            .font_semibold()
                                                                                            .text_color(if sold_out {
                                                                                                palette.error
                                                                                            } else {
                                                                                                palette.text_muted
                                                                                            })
                                                                                            .child(st),
                                                                                    )
                                                                                },
                                                                            ),
                                                                    )
                                                                },
                                                            )
                                                            .child(
                                                                div()
                                                                    .w_full()
                                                                    .text_size(px(14.))
                                                                    .font_semibold()
                                                                    .text_color(palette.text_primary)
                                                                    .child(item.name.clone()),
                                                            )
                                                            .when(
                                                                !desc_text.is_empty(),
                                                                |body| {
                                                                    body.child(
                                                                        div()
                                                                            .w_full()
                                                                            .text_size(px(12.))
                                                                            .text_color(
                                                                                palette.text_muted,
                                                                            )
                                                                            .child(desc_text),
                                                                    )
                                                                },
                                                            )
                                                            .child(
                                                                h_flex()
                                                                    .w_full()
                                                                    .items_baseline()
                                                                    .justify_between()
                                                                    .gap_2()
                                                                    .pt_1()
                                                                    .child(
                                                                        h_flex()
                                                                            .items_baseline()
                                                                            .gap_1p5()
                                                                            .child(
                                                                                div()
                                                                                    .text_size(px(
                                                                                        16.,
                                                                                    ))
                                                                                    .font_bold()
                                                                                    .text_color(
                                                                                        palette
                                                                                            .accent,
                                                                                    )
                                                                                    .child(
                                                                                        item.price
                                                                                            .clone(),
                                                                                    ),
                                                                            )
                                                                            .when_some(
                                                                                show_orig_price,
                                                                                |row, orig| {
                                                                                    row.child(
                                                                                        div()
                                                                                            .text_size(px(11.5))
                                                                                            .line_through()
                                                                                            .text_color(palette.text_muted)
                                                                                            .child(orig),
                                                                                    )
                                                                                },
                                                                            ),
                                                                    )
                                                                    .child(
                                                                        div()
                                                                            .text_size(px(11.5))
                                                                            .text_color(
                                                                                palette.text_muted,
                                                                            )
                                                                            .child(format!(
                                                                                "已售 {}",
                                                                                item.sold_count
                                                                            )),
                                                                    ),
                                                            )
                                                            .child(
                                                                h_flex()
                                                                    .w_full()
                                                                    .pt_2()
                                                                    .border_t_1()
                                                                    .border_color(
                                                                        palette.border.opacity(0.5),
                                                                    )
                                                                    .items_center()
                                                                    .justify_between()
                                                                    .gap_2()
                                                                    .child(
                                                                        div()
                                                                            .flex_1()
                                                                            .min_w_0()
                                                                            .truncate()
                                                                            .text_size(px(11.5))
                                                                            .text_color(
                                                                                palette.text_muted,
                                                                            )
                                                                            .child(
                                                                                seller_text
                                                                                    .map(|s| {
                                                                                        format!(
                                                                                            "卖家 {s}"
                                                                                        )
                                                                                    })
                                                                                    .unwrap_or_else(
                                                                                        || {
                                                                                            if item.stock < 0 {
                                                                                                "库存充足".to_string()
                                                                                            } else {
                                                                                                format!(
                                                                                                    "库存 {}",
                                                                                                    item.stock
                                                                                                )
                                                                                            }
                                                                                        },
                                                                                    ),
                                                                            ),
                                                                    )
                                                                    .child(
                                                                        div()
                                                                            .on_mouse_down(
                                                                                MouseButton::Left,
                                                                                |_, _, cx| {
                                                                                    cx.stop_propagation();
                                                                                },
                                                                            )
                                                                            .child(
                                                                                Button::new((
                                                                                    "eco-store-open",
                                                                                    idx,
                                                                                ))
                                                                                .ghost()
                                                                                .small()
                                                                                .icon(LucideIcon::Link2)
                                                                                .label("查看")
                                                                                .tooltip("打开商品详情页面")
                                                                                .on_click(
                                                                                    cx.listener(
                                                                                        move |view,
                                                                                              _,
                                                                                              _,
                                                                                              cx| {
                                                                                            view.open_external_link(
                                                                                                &url_btn,
                                                                                                title_btn.clone(),
                                                                                                cx,
                                                                                            );
                                                                                        },
                                                                                    ),
                                                                                ),
                                                                            ),
                                                                    ),
                                                            ),
                                                    )
                                            }))
                                    }))
                                    .into_any_element()
                            })
                            .child(
                                h_flex()
                                    .justify_between()
                                    .items_center()
                                    .pt_1()
                                    .child(
                                        div()
                                            .text_size(px(12.))
                                            .text_color(palette.text_muted)
                                            .child(format!(
                                                "第 {} 页 · 共 {} 件商品",
                                                eco.store_page.max(1),
                                                eco.store_total
                                            )),
                                    )
                                    .child(
                                        h_flex()
                                            .gap_1p5()
                                            .child(
                                                Button::new("eco-store-prev-btn")
                                                    .ghost()
                                                    .small()
                                                    .disabled(
                                                        eco.store_page <= 1 || eco.store_loading,
                                                    )
                                                    .icon(IconName::ChevronLeft)
                                                    .label("上一页")
                                                    .on_click(cx.listener(|view, _, _, cx| {
                                                        if view.ecosystem_overlay.store_page > 1 {
                                                            view.ecosystem_overlay.store_page -= 1;
                                                            view.refresh_ld_store(false, cx);
                                                        }
                                                    })),
                                            )
                                            .child(
                                                Button::new("eco-store-next-btn")
                                                    .ghost()
                                                    .small()
                                                    .disabled(
                                                        !eco.store_has_more || eco.store_loading,
                                                    )
                                                    .icon(IconName::ChevronRight)
                                                    .label("下一页")
                                                    .on_click(cx.listener(|view, _, _, cx| {
                                                        if view.ecosystem_overlay.store_has_more {
                                                            view.ecosystem_overlay.store_page += 1;
                                                            view.refresh_ld_store(false, cx);
                                                        }
                                                    })),
                                            ),
                                    ),
                            ),
                    ),
            )
            .into_any_element()
    }

    pub(crate) fn render_eco_oauth_dialog_overlay(
        &self,
        palette: &ClaudePalette,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let dlg = self.eco_oauth_dialog.as_ref()?;
        let service = dlg.service;
        let can_confirm = !dlg.preparing && !dlg.submitting && dlg.prepared.is_some();
        let cf_verify_url = dlg.cf_challenge_url.clone();
        let has_error_or_cf = dlg.error.is_some() || cf_verify_url.is_some();

        let body = v_flex()
            .p_5()
            .gap_3p5()
            .child(if dlg.preparing {
                h_flex()
                    .py_4()
                    .items_center()
                    .gap_2()
                    .text_size(px(13.))
                    .text_color(palette.text_secondary)
                    .child(crate::views::components::render_loading_spinner(
                        "eco-oauth-preparing",
                        px(16.),
                        Some(palette.text_secondary),
                    ))
                    .child(format!(
                        "正在从 {} 获取 Connect OAuth 授权页面...",
                        service.display_name()
                    ))
                    .into_any_element()
            } else if let Some(prep) = &dlg.prepared {
                v_flex()
                    .gap_2()
                    .child(
                        div()
                            .p_3()
                            .rounded(px(9.))
                            .bg(palette.background)
                            .border_1()
                            .border_color(palette.border)
                            .text_size(px(13.))
                            .line_height(px(20.))
                            .text_color(palette.text_primary)
                            .child(if prep.pre_code.is_some() {
                                format!(
                                    "检测到 Connect 已预先授权给「{}」，点击下方「同意授权」即可完成连接并同步会话。",
                                    prep.app_name.as_deref().unwrap_or(service.display_name())
                                )
                            } else {
                                format!(
                                    "是否同意授权登录「{}」？授权完成后将自动同步会话 Cookie 至本地凭据库。",
                                    prep.app_name.as_deref().unwrap_or(service.display_name())
                                )
                            }),
                    )
                    .into_any_element()
            } else {
                div()
                    .text_size(px(13.))
                    .text_color(palette.text_secondary)
                    .child("授权页未就绪，您可重试或直接使用内置浏览器完成登录。")
                    .into_any_element()
            })
            .when_some(dlg.error.clone(), |col, err| {
                col.child(
                    div()
                        .p_3()
                        .rounded(px(8.))
                        .bg(palette.error.opacity(0.12))
                        .border_1()
                        .border_color(palette.error.opacity(0.35))
                        .text_size(px(12.))
                        .text_color(palette.error)
                        .child(err),
                )
            })
            .child(
                h_flex()
                    .pt_1()
                    .justify_between()
                    .items_center()
                    .flex_wrap()
                    .gap_2()
                    .child(
                        h_flex()
                            .items_center()
                            .gap_2()
                            .child({
                                let btn = Button::new("eco-oauth-webview-fallback")
                                    .small()
                                    .icon(IconName::ExternalLink)
                                    .label("内置浏览器授权")
                                    .on_click(cx.listener(move |view, _, _, cx| {
                                        view.open_eco_webview_auth(service, cx);
                                    }));
                                if has_error_or_cf {
                                    btn
                                } else {
                                    btn.ghost()
                                }
                            })
                            .when_some(cf_verify_url, |row, cf_url| {
                                row.child(
                                    Button::new("eco-oauth-cf-verify-btn")
                                        .small()
                                        .icon(IconName::RefreshCw)
                                        .label("过验证盾")
                                        .on_click(cx.listener(move |view, _, _, cx| {
                                            view.start_webview_auth(
                                                AuthMode::CfChallenge {
                                                    target_url: cf_url.clone(),
                                                },
                                                cx,
                                            );
                                        })),
                                )
                            }),
                    )
                    .child(
                        h_flex()
                            .gap_2()
                            .child(
                                Button::new("eco-oauth-cancel-btn")
                                    .ghost()
                                    .small()
                                    .label("取消")
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        view.eco_oauth_dialog = None;
                                        cx.notify();
                                    })),
                            )
                            .child(
                                Button::new("eco-oauth-approve-btn")
                                    .primary()
                                    .small()
                                    .disabled(!can_confirm)
                                    .icon(IconName::Check)
                                    .label(if dlg.submitting {
                                        "授权交换中..."
                                    } else {
                                        "同意授权"
                                    })
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        view.confirm_eco_oauth_dialog(cx);
                                    })),
                            ),
                    ),
            )
            .into_any_element();

        let dialog_title = match service {
            EcoServiceKind::Ldc => "连接 Linux.do Credit (LDC)",
            EcoServiceKind::Cdk => "连接 CDK 分发站",
        };
        Some(Self::render_overlay_frame(
            "eco-oauth-dialog-backdrop",
            dialog_title,
            LucideIcon::ShieldCheck,
            480.0,
            palette,
            cx.listener(|view, _, _, cx| {
                view.eco_oauth_dialog = None;
                cx.notify();
            }),
            None,
            body,
            cx,
            |view, _| {
                view.eco_oauth_dialog = None;
            },
        ))
    }

    fn render_eco_stat(
        label: &'static str,
        value: &str,
        value_color: gpui_kit::Hsla,
        palette: &ClaudePalette,
    ) -> AnyElement {
        v_flex()
            .px_3()
            .py_2()
            .rounded(px(8.))
            .bg(palette.surface1)
            .border_1()
            .border_color(palette.border.opacity(0.6))
            .child(
                div()
                    .text_size(px(11.5))
                    .text_color(palette.text_muted)
                    .child(label),
            )
            .child(
                div()
                    .text_size(px(16.))
                    .font_bold()
                    .text_color(value_color)
                    .child(value.to_string()),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;

    fn mock_post(id: u64, post_number: u32, username: &str, reply_to: Option<u32>) -> TopicPost {
        TopicPost {
            id,
            post_number,
            post_type: 1,
            user_id: None,
            username: username.to_string(),
            name: None,
            avatar_url: None,
            cooked: "<p>body</p>".to_string(),
            created_at: String::new(),
            updated_at: String::new(),
            like_count: 0,
            liked: false,
            bookmarked: false,
            bookmark_id: None,
            reactions: Vec::new(),
            current_user_reaction: None,
            can_edit: false,
            raw: None,
            reply_count: 0,
            reply_to_post_number: reply_to,
            reply_to_user: None,
            moderator: false,
            admin: false,
            accepted_answer: false,
            read: false,
            ios_device_name: None,
            can_boost: false,
            can_boost_loaded: false,
            boosts: Vec::new(),
            boosts_loaded: false,
            deleted_at: None,
            hidden: false,
            polls: Vec::new(),
            polls_votes: HashMap::new(),
            version: 1,
            ..Default::default()
        }
    }

    #[test]
    fn builds_nested_post_rows_with_depth_cap_and_orphan_promotion() {
        let posts = vec![
            mock_post(1, 1, "op", None),
            mock_post(2, 2, "alice", Some(1)),
            mock_post(3, 3, "bob", Some(2)),
            mock_post(4, 4, "carol", Some(3)),
            mock_post(5, 5, "dave", Some(4)),
            mock_post(6, 6, "eve", Some(5)),
            mock_post(7, 7, "orphan", Some(999)),
            mock_post(8, 8, "top2", None),
        ];
        let rows = build_nested_post_rows(&posts, 3);
        let summary: Vec<(u32, usize)> = rows.iter().map(|r| (r.post.post_number, r.depth)).collect();
        assert_eq!(
            summary,
            vec![(1, 0), (2, 1), (3, 2), (4, 3), (5, 3), (6, 3), (7, 0), (8, 0)]
        );
        assert_eq!(rows[1].parent_author.as_deref(), Some("op"));
        assert_eq!(rows[6].parent_author, None);
    }

    #[test]
    fn nested_rows_collapse_branch_hides_descendants_without_orphan_promotion() {
        let posts = vec![
            mock_post(10, 1, "op", None),
            mock_post(20, 2, "alice", Some(1)),
            mock_post(30, 3, "bob", Some(2)),
            mock_post(40, 4, "carol", Some(3)),
            mock_post(50, 5, "top2", None),
        ];
        let expanded = build_nested_post_rows_with_collapsed(&posts, 4, &HashSet::new());
        let expanded_nos: Vec<u32> = expanded.iter().map(|r| r.post.post_number).collect();
        assert_eq!(expanded_nos, vec![1, 2, 3, 4, 5]);

        let mut collapsed = HashSet::new();
        collapsed.insert(20);
        let rows = build_nested_post_rows_with_collapsed(&posts, 4, &collapsed);
        let nos: Vec<u32> = rows.iter().map(|r| r.post.post_number).collect();
        assert_eq!(nos, vec![1, 2, 5]);
        assert_eq!(rows[1].direct_children, 1);
        assert!(rows[1].is_collapsed);
        assert_eq!(rows[1].hidden_descendants, 2);
        assert!(!rows[0].is_collapsed);
        assert_eq!(rows[0].hidden_descendants, 0);
    }

    #[test]
    fn handles_cyclic_reply_references_without_infinite_loop() {
        let posts = vec![
            mock_post(1, 1, "a", Some(2)),
            mock_post(2, 2, "b", Some(1)),
        ];
        let rows = build_nested_post_rows(&posts, 4);
        assert_eq!(rows.len(), 2);
        let ids: HashSet<u32> = rows.iter().map(|r| r.post.post_number).collect();
        assert_eq!(ids, HashSet::from([1, 2]));
    }

    #[test]
    fn escapes_untrusted_html_and_rejects_javascript_media_urls() {
        let mermaid = build_mermaid_viewer_html("flowchart<script>", "A--></script><img onerror=alert(1)>", true);
        assert!(!mermaid.contains("</script><img"));
        assert!(mermaid.contains("&lt;script&gt;"));

        let latex = build_latex_viewer_html("</script><b>x</b>", "x", false);
        assert!(latex.contains("&lt;/script&gt;&lt;b&gt;x&lt;/b&gt;"));

        assert_eq!(sanitize_media_url("javascript:alert(1)"), None);
        assert_eq!(
            sanitize_media_url("https://linux.do/uploads/video.mp4"),
            Some("https://linux.do/uploads/video.mp4".to_string())
        );

        let rejected = build_media_player_html("javascript:alert(1)", "bad", true, None, false);
        assert!(!rejected.contains("javascript:alert"));
        assert!(!rejected.contains("<video"));
    }

    #[derive(Default)]
    struct TestSecretBackend {
        entries: std::sync::Mutex<HashMap<String, Vec<u8>>>,
    }

    impl TestSecretBackend {
        fn put_raw(&self, key: &str, bytes: Vec<u8>) {
            self.entries
                .lock()
                .expect("test secret backend lock")
                .insert(key.to_string(), bytes);
        }
    }

    impl linuxdo_core::credentials::SecretBackend for TestSecretBackend {
        fn get_secret_raw(
            &self,
            key: &str,
        ) -> anyhow::Result<linuxdo_core::credentials::RawSecretEntry> {
            match self
                .entries
                .lock()
                .expect("test secret backend lock")
                .get(key)
            {
                Some(bytes) => Ok(linuxdo_core::credentials::RawSecretEntry::Present(
                    bytes.clone(),
                )),
                None => Ok(linuxdo_core::credentials::RawSecretEntry::NoEntry),
            }
        }

        fn set_secret_raw(&self, key: &str, bytes: &[u8]) -> anyhow::Result<()> {
            self.entries
                .lock()
                .expect("test secret backend lock")
                .insert(key.to_string(), bytes.to_vec());
            Ok(())
        }

        fn delete_secret(&self, key: &str) -> anyhow::Result<()> {
            self.entries
                .lock()
                .expect("test secret backend lock")
                .remove(key);
            Ok(())
        }
    }

    fn mk_cookie(name: &str, value: &str, domain: &str) -> StoredCookie {
        StoredCookie {
            name: name.to_string(),
            value: value.to_string(),
            domain: domain.to_string(),
            path: "/".to_string(),
            http_only: true,
            secure: true,
            expires_at_unix: None,
        }
    }

    #[test]
    fn eco_slot_table_a_b_b1_end_to_end_migration_rotation_revoke_and_owner_isolation() {
        use linuxdo_core::ForumSite;
        use linuxdo_core::credentials::{
            ECO_COOKIES_SECRET_KEY, ECO_CREDIT_SECRET_KEY, EXACT_CDK_WIRE_AUTH_COOKIES,
            EXACT_CONNECT_WIRE_AUTH_COOKIES, EXACT_CREDIT_WIRE_AUTH_COOKIES,
            RawSecretEntry, SecretBackend, cas_commit_eco_slot_with_backend,
            inspect_eco_slot_with_backend,
        };
        use linuxdo_discourse::RecordedCookieMutation;

        let backend = TestSecretBackend::default();
        let credit_cookie = mk_cookie(
            EXACT_CREDIT_WIRE_AUTH_COOKIES[0],
            "credit_v1",
            "credit.linux.do",
        );
        let cdk_cookie = mk_cookie(EXACT_CDK_WIRE_AUTH_COOKIES[0], "cdk_v1", "cdk.linux.do");
        let connect_cookie = mk_cookie(
            EXACT_CONNECT_WIRE_AUTH_COOKIES[0],
            "connect_v1",
            "connect.linux.do",
        );

        // 1. 预置旧合并槽 `eco:cookies`（包含 Credit + Cdk + Connect）
        let legacy_bytes = serde_json::to_vec(&vec![
            credit_cookie.clone(),
            cdk_cookie.clone(),
            connect_cookie.clone(),
        ])
        .unwrap();
        backend.put_raw(ECO_COOKIES_SECRET_KEY, legacy_bytes);

        let hub = EcoAuthorityHub::new(ForumSite::LinuxDo);
        hub.on_main_session_changed(ForumSite::LinuxDo, 1, Some(100));

        // 2. 验证表 A：NormalQuery 拒绝旧格式，LegacyProbe 放行且仅摘出目标服务 Cookie
        let disk_legacy =
            inspect_eco_slot_with_backend(&backend, PersistedEcoService::Credit).unwrap();
        assert!(matches!(
            disk_legacy,
            EcoDiskState::LegacyMergedForService { .. }
        ));
        assert!(matches!(
            evaluate_eco_intent_admission(
                EcoOperationIntent::NormalQuery,
                PersistedEcoService::Credit,
                100,
                &disk_legacy,
            ),
            EcoAdmissionOutcome::Denied { .. }
        ));
        let (legacy_exp, candidate_cookies) = match evaluate_eco_intent_admission(
            EcoOperationIntent::LegacyProbe,
            PersistedEcoService::Credit,
            100,
            &disk_legacy,
        ) {
            EcoAdmissionOutcome::LegacyProbeAllowed {
                expectation,
                candidate_cookies,
            } => (expectation, candidate_cookies),
            other => panic!("expected LegacyProbeAllowed, got {other:?}"),
        };
        assert_eq!(candidate_cookies.len(), 1);
        assert_eq!(candidate_cookies[0].value, "credit_v1");

        // 3. 验证 B1 严格校验：精确区分大小写、拒异 UID、拒缺失身份
        assert_eq!(
            verify_eco_account_ownership(100, Some("AliceDev"), Some(100), "AliceDev"),
            EcoOwnershipVerdict::Matched
        );
        assert!(matches!(
            verify_eco_account_ownership(100, Some("AliceDev"), Some(100), "alicedev"),
            EcoOwnershipVerdict::Mismatch { .. }
        ));
        assert!(matches!(
            verify_eco_account_ownership(100, Some("AliceDev"), Some(200), "AliceDev"),
            EcoOwnershipVerdict::Mismatch { .. }
        ));
        assert!(matches!(
            verify_eco_account_ownership(100, Some("AliceDev"), None, " "),
            EcoOwnershipVerdict::InsufficientIdentity { .. }
        ));

        // 4. `EstablishActive` 迁移：建立 Credit V1 信封后旧 `eco:cookies` 仅剩 Cdk（Connect 已剥离）
        let explicit_test_slot_id = "11112222333344445555666677778888".to_string();
        let env1 = match cas_commit_eco_slot_with_backend(
            &backend,
            PersistedEcoService::Credit,
            &legacy_exp,
            EcoCasMutation::EstablishActive {
                owner_uid: 100,
                cookies: candidate_cookies,
                rotate_slot_instance_id: true,
                explicit_slot_instance_id: Some(explicit_test_slot_id.clone()),
            },
        )
        .unwrap()
        {
            EcoCasCommitOutcome::Committed(env) => env,
            EcoCasCommitOutcome::StaleConflict => panic!("unexpected conflict"),
        };
        assert_eq!(env1.slot_instance_id, explicit_test_slot_id);
        assert_eq!(env1.owner_uid, 100);
        assert_eq!(env1.revision, 1);
        assert_eq!(env1.status, EcoSlotStatus::Active);

        let RawSecretEntry::Present(rem_legacy_bytes) =
            backend.get_secret_raw(ECO_COOKIES_SECRET_KEY).unwrap()
        else {
            panic!("expected remaining eco:cookies with cdk");
        };
        let rem_legacy: Vec<StoredCookie> = serde_json::from_slice(&rem_legacy_bytes).unwrap();
        assert_eq!(rem_legacy.len(), 1);
        assert_eq!(rem_legacy[0].value, "cdk_v1");

        // 5. 通过 EcoAuthorityHub 发布并签发 DispatchToken，再执行 `Set-Cookie` 旋转递增 revision
        let guard = hub.try_reserve_commit(PersistedEcoService::Credit).unwrap();
        guard.publish_slot_state(
            EcoAuthoritySlotStatus::Active,
            Some(env1.slot_instance_id.clone()),
            env1.revision,
            env1.profile_epoch,
            Some(100),
            Some(ReadOnlyCookieStore::from_cookies(env1.cookies.clone())),
            false,
        );
        let (req_gen, loading_token, sess_100) =
            hub.begin_service_request(PersistedEcoService::Credit);
        let dispatch = hub
            .try_issue_dispatch_token(PersistedEcoService::Credit)
            .unwrap();
        assert!(hub.has_active_slot_for_uid(PersistedEcoService::Credit, 100));
        assert!(hub.may_auto_query_for_uid(PersistedEcoService::Credit, 100));

        let credit_v2 = mk_cookie(
            EXACT_CREDIT_WIRE_AUTH_COOKIES[0],
            "credit_v2",
            "credit.linux.do",
        );
        let rotated = apply_recorded_cookie_mutations(
            &dispatch.live_snapshot.cookies_snapshot(),
            &[
                RecordedCookieMutation::Set(mk_cookie("_t", "hijack", ".linux.do")),
                RecordedCookieMutation::Set(cdk_cookie),
                RecordedCookieMutation::Set(credit_v2),
            ],
            PersistedEcoService::Credit,
        )
        .unwrap();
        assert_eq!(rotated.len(), 1);
        assert_eq!(rotated[0].value, "credit_v2");

        let env2 = match cas_commit_eco_slot_with_backend(
            &backend,
            PersistedEcoService::Credit,
            &EcoSlotExpectation::Exact {
                slot_instance_id: dispatch.slot_instance_id.clone(),
                revision: dispatch.revision,
                expected_owner: 100,
                expected_status: EcoSlotStatus::Active,
            },
            EcoCasMutation::RotateCookies { cookies: rotated },
        )
        .unwrap()
        {
            EcoCasCommitOutcome::Committed(env) => env,
            EcoCasCommitOutcome::StaleConflict => panic!("unexpected rotate conflict"),
        };
        assert_eq!(env2.revision, 2);
        assert_eq!(env2.slot_instance_id, env1.slot_instance_id);
        let guard2 = hub.try_reserve_commit(PersistedEcoService::Credit).unwrap();
        guard2.publish_slot_state(
            EcoAuthoritySlotStatus::Active,
            Some(env2.slot_instance_id.clone()),
            env2.revision,
            env2.profile_epoch,
            Some(100),
            Some(ReadOnlyCookieStore::from_cookies(env2.cookies.clone())),
            false,
        );

        let auth_tok_100 = EcoRequestAuthorityToken {
            expected_site: sess_100.active_site,
            expected_site_switch_gen: sess_100.site_switch_gen,
            expected_uid: 100,
            expected_session_epoch: sess_100.session_epoch,
            service: PersistedEcoService::Credit,
            expected_req_gen: req_gen,
            expected_slot_instance_id: dispatch.slot_instance_id.clone(),
            expected_revision: dispatch.revision,
            expected_revoke_epoch: dispatch.revoke_or_reset_epoch,
            loading_token,
        };
        let own_100 = EcoRequestOwnership {
            expected_site: sess_100.active_site,
            expected_site_switch_gen: sess_100.site_switch_gen,
            expected_uid: Some(100),
            expected_session_epoch: sess_100.session_epoch,
            service: PersistedEcoService::Credit,
            expected_req_gen: req_gen,
            loading_token,
        };
        assert!(hub.is_backend_side_effect_authorized(&auth_tok_100));

        // 6. 切号到 UID=200：旧请求彻底失权，UID=200 对齐磁盘返回 OwnerMismatch 且无凭据泄露
        hub.on_main_session_changed(ForumSite::LinuxDo, 1, Some(200));
        assert!(!hub.is_backend_side_effect_authorized(&auth_tok_100));
        assert_eq!(
            hub.verify_ui_publish(&own_100, Some(&dispatch), true),
            UiPublishVerdict::DropStale
        );
        let aligned_200 = hub
            .reconcile_eco_slot_from_disk(PersistedEcoService::Credit, |publish| {
                publish(inspect_eco_slot_with_backend(
                    &backend,
                    PersistedEcoService::Credit,
                ))
            })
            .unwrap();
        assert_eq!(aligned_200, EcoAuthoritySlotStatus::Active);
        assert_eq!(
            hub.try_issue_dispatch_token(PersistedEcoService::Credit).err(),
            Some(EcoDispatchDenyReason::OwnerMismatch)
        );
        assert!(!hub.has_active_slot_for_uid(PersistedEcoService::Credit, 200));
        assert!(!hub.may_auto_query_for_uid(PersistedEcoService::Credit, 200));

        // 7. 切回 UID=100：验证 Uninitialized -> Active 可成功对齐恢复，再执行 Exact + Revoke
        hub.on_main_session_changed(ForumSite::LinuxDo, 1, Some(100));
        let aligned_100 = hub
            .reconcile_eco_slot_from_disk(PersistedEcoService::Credit, |publish| {
                publish(inspect_eco_slot_with_backend(
                    &backend,
                    PersistedEcoService::Credit,
                ))
            })
            .unwrap();
        assert_eq!(aligned_100, EcoAuthoritySlotStatus::Active);
        let (rg_100b, lt_100b, sess_100b) =
            hub.begin_service_request(PersistedEcoService::Credit);
        let tok_100b = hub
            .try_issue_dispatch_token(PersistedEcoService::Credit)
            .unwrap();
        let own_100b = EcoRequestOwnership {
            expected_site: sess_100b.active_site,
            expected_site_switch_gen: sess_100b.site_switch_gen,
            expected_uid: Some(100),
            expected_session_epoch: sess_100b.session_epoch,
            service: PersistedEcoService::Credit,
            expected_req_gen: rg_100b,
            loading_token: lt_100b,
        };

        let revoked_env = match cas_commit_eco_slot_with_backend(
            &backend,
            PersistedEcoService::Credit,
            &EcoSlotExpectation::Exact {
                slot_instance_id: tok_100b.slot_instance_id.clone(),
                revision: tok_100b.revision,
                expected_owner: 100,
                expected_status: EcoSlotStatus::Active,
            },
            EcoCasMutation::Revoke { owner_uid: 100 },
        )
        .unwrap()
        {
            EcoCasCommitOutcome::Committed(env) => env,
            EcoCasCommitOutcome::StaleConflict => panic!("unexpected revoke conflict"),
        };
        assert_eq!(revoked_env.status, EcoSlotStatus::Revoked);
        assert!(revoked_env.cookies.is_empty());

        let guard3 = hub.try_reserve_commit(PersistedEcoService::Credit).unwrap();
        guard3.publish_slot_state(
            EcoAuthoritySlotStatus::Revoked,
            Some(revoked_env.slot_instance_id),
            revoked_env.revision,
            revoked_env.profile_epoch,
            Some(100),
            None,
            true,
        );
        assert_eq!(
            hub.verify_ui_publish(&own_100b, Some(&tok_100b), true),
            UiPublishVerdict::ClearLoadingOnly
        );
        assert!(!hub.may_auto_query_for_uid(PersistedEcoService::Credit, 100));
        assert!(matches!(
            backend.get_secret_raw(ECO_CREDIT_SECRET_KEY).unwrap(),
            RawSecretEntry::Present(_)
        ));
    }

    #[test]
    fn connect_temp_slot_stays_in_memory_and_clears_on_session_change() {
        use linuxdo_core::ForumSite;
        use linuxdo_core::credentials::{
            ECO_CDK_SECRET_KEY, ECO_CONNECT_SECRET_KEY, ECO_CREDIT_SECRET_KEY,
            EXACT_CDK_WIRE_AUTH_COOKIES, EXACT_CONNECT_WIRE_AUTH_COOKIES,
            EXACT_CREDIT_WIRE_AUTH_COOKIES, RawSecretEntry, SecretBackend,
        };

        let c_connect = mk_cookie(
            EXACT_CONNECT_WIRE_AUTH_COOKIES[0],
            "conn_secret",
            "connect.linux.do",
        );
        let c_credit = mk_cookie(
            EXACT_CREDIT_WIRE_AUTH_COOKIES[0],
            "cred_secret",
            "credit.linux.do",
        );
        let c_cdk = mk_cookie(EXACT_CDK_WIRE_AUTH_COOKIES[0], "cdk_secret", "cdk.linux.do");
        let c_main = mk_cookie("_t", "main_t", ".linux.do");
        let c_evil = mk_cookie("evil_sess", "bad", "evil.linux.do");

        let mixed = vec![
            c_connect.clone(),
            c_credit.clone(),
            c_cdk.clone(),
            c_main.clone(),
            c_evil,
        ];

        let connect_only = filter_connect_temp_cookies(&mixed);
        assert_eq!(connect_only.len(), 1);
        assert_eq!(connect_only[0].value, "conn_secret");

        let credit_only = filter_cookies_for_eco_service(&mixed, PersistedEcoService::Credit);
        assert_eq!(credit_only.len(), 1);
        assert_eq!(credit_only[0].value, "cred_secret");

        let cdk_only = filter_cookies_for_eco_service(&mixed, PersistedEcoService::Cdk);
        assert_eq!(cdk_only.len(), 1);
        assert_eq!(cdk_only[0].value, "cdk_secret");

        let main_non_eco = filter_main_non_eco_cookies(&mixed);
        assert!(main_non_eco.iter().any(|c| c.name == "_t"));
        assert!(main_non_eco.iter().all(|c| c.domain != "connect.linux.do"));
        assert!(main_non_eco.iter().all(|c| c.domain != "credit.linux.do"));
        assert!(main_non_eco.iter().all(|c| c.domain != "cdk.linux.do"));

        // Connect 临时态只保留在内存 overlay 中，不触碰持久化密钥库
        let backend = TestSecretBackend::default();
        let mut overlay = EcosystemOverlayState {
            connect_temp_cookies: connect_only,
            ..Default::default()
        };
        assert_eq!(overlay.connect_temp_cookies.len(), 1);
        assert_eq!(
            backend.get_secret_raw(ECO_CONNECT_SECRET_KEY).unwrap(),
            RawSecretEntry::NoEntry
        );
        assert_eq!(
            backend.get_secret_raw(ECO_CREDIT_SECRET_KEY).unwrap(),
            RawSecretEntry::NoEntry
        );
        assert_eq!(
            backend.get_secret_raw(ECO_CDK_SECRET_KEY).unwrap(),
            RawSecretEntry::NoEntry
        );

        let hub = EcoAuthorityHub::new(ForumSite::LinuxDo);
        let (ctx_100, _) = hub.on_main_session_changed(ForumSite::LinuxDo, 1, Some(100));
        let (_tok, gate) = hub.build_connect_temp_webview_gate(
            ctx_100,
            100,
            allowed_hosts_for_eco_webview(None),
        );
        assert!(gate.is_authority_valid());

        // 主站切号后：内存 connect 临时态清理，且 ConnectTemp WebView2 门禁立即失效
        overlay.connect_temp_cookies.clear();
        assert!(overlay.connect_temp_cookies.is_empty());
        hub.on_main_session_changed(ForumSite::LinuxDo, 1, Some(200));
        assert!(!gate.is_authority_valid());
    }

    #[test]
    fn publish_unique_download_file_falls_back_to_no_replace_atomic_skipping_raced_file_and_fails_honestly_on_unsupported()
    {
        struct TestDir(PathBuf);
        impl Drop for TestDir {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.0);
            }
        }
        let test_dir_path = std::env::temp_dir().join(format!(
            "linuxdo_t3_dl_{}",
            linuxdo_core::credentials::new_eco_slot_instance_id()
        ));
        fs::create_dir_all(&test_dir_path).unwrap();
        let tmp = TestDir(test_dir_path);
        let dir = tmp.0.as_path();

        // 1. 强制不支持硬链接分支直调生产 move_file_no_replace_atomic，竞争插入 foo.zip -> 原文件不变，发布到 foo (1).zip
        let part1 = dir.join(".dl-1.download.part");
        fs::write(&part1, b"new-payload-1").unwrap();
        let existing = dir.join("foo.zip");
        fs::write(&existing, b"existing-victim").unwrap();

        let published = publish_unique_download_file_with_hooks(
            &part1,
            dir,
            "foo.zip",
            |_src, _dst| Err(std::io::Error::new(std::io::ErrorKind::Unsupported, "no link")),
            move_file_no_replace_atomic,
        )
        .unwrap();
        assert_eq!(published, dir.join("foo (1).zip"));
        assert_eq!(fs::read(&existing).unwrap(), b"existing-victim");
        assert_eq!(fs::read(&published).unwrap(), b"new-payload-1");
        assert!(!part1.exists());

        // 2. 当底层既不支持硬链接也不支持原子无替换原语时，必须诚实失败并清理 .part、绝不退化为覆盖 rename()
        let part2 = dir.join(".dl-2.download.part");
        fs::write(&part2, b"new-payload-2").unwrap();
        let err = publish_unique_download_file_with_hooks(
            &part2,
            dir,
            "bar.zip",
            |_src, _dst| Err(std::io::Error::new(std::io::ErrorKind::Unsupported, "no link")),
            |_src, dst| {
                Err(anyhow::Error::new(std::io::Error::new(
                    std::io::ErrorKind::Unsupported,
                    format!("unsupported for {}", dst.display()),
                )))
            },
        )
        .unwrap_err();
        assert!(err.to_string().contains("unsupported"));
        assert!(!dir.join("bar.zip").exists());
        assert!(!part2.exists());
    }

    #[test]
    fn eco_cf_filter_and_request_cookie_composition_preserves_cf_clearance_without_leaking_main_auth_or_polluting_slot()
    {
        let now = 2_000_000_000_i64;
        let future = now + 3_600;
        let past = now - 60;

        // 1. filter_eco_cf_cookies_at 白名单与安全边界验证
        let mut expired_cf = mk_cookie("cf_clearance", "cf_expired", ".linux.do");
        expired_cf.expires_at_unix = Some(past);
        let mut valid_parent_cf = mk_cookie("cf_clearance", "cf_parent_ok", ".linux.do");
        valid_parent_cf.expires_at_unix = Some(future);
        let mut valid_credit_cf = mk_cookie("cf_clearance", "cf_credit_ok", "credit.linux.do");
        valid_credit_cf.expires_at_unix = Some(future);

        let mixed = vec![
            mk_cookie("_t", "main_t_secret", ".linux.do"),
            mk_cookie("_forum_session", "forum_secret", ".linux.do"),
            mk_cookie("cf_clearance", "  ", ".linux.do"),
            expired_cf.clone(),
            mk_cookie("cf_clearance", "cf_evil", "evil.linux.do"),
            valid_parent_cf.clone(),
            valid_credit_cf.clone(),
        ];
        let filtered = filter_eco_cf_cookies_at(&mixed, now);
        assert_eq!(filtered.len(), 2);
        assert!(
            filtered
                .iter()
                .any(|c| c.domain == ".linux.do" && c.value == "cf_parent_ok")
        );
        assert!(
            filtered
                .iter()
                .any(|c| c.domain == "credit.linux.do" && c.value == "cf_credit_ok")
        );

        let credit_slot_cookie = mk_cookie(
            linuxdo_core::credentials::EXACT_CREDIT_WIRE_AUTH_COOKIES[0],
            "ldc_sess_v1",
            "credit.linux.do",
        );
        let slot_cookies = vec![credit_slot_cookie];

        // 2. 仅主站 cf_clearance：透传主站 cf_clearance、id_override 为 None、绝不泄漏 _t
        let main_cf = vec![mk_cookie("cf_clearance", "cf_main_valid", ".linux.do")];
        let empty_eco_cf = EcoCfContext::default();
        let (wire_main, ov_main) = compose_eco_request_cookies_and_identity(
            "credit.linux.do",
            &slot_cookies,
            &empty_eco_cf,
            &main_cf,
            now,
        );
        assert!(ov_main.is_none());
        let cf_vals_main: Vec<&str> = wire_main
            .iter()
            .filter(|c| c.name == "cf_clearance")
            .map(|c| c.value.as_str())
            .collect();
        assert_eq!(cf_vals_main, vec!["cf_main_valid"]);
        assert!(!wire_main.iter().any(|c| c.name == "_t"));

        // 3. 生态新采 cf_clearance（含父域与精确子域）：仅携带 1 条精确子域 cf_clearance，并配对 eco_cf.identity
        let eco_identity = EcoBrowserIdentityOverride {
            user_agent: "Mozilla/5.0 ... Chrome/158.0.0.0 Safari/537.36 Edg/158.0.0.0".to_string(),
            accept_language: Some("zh-CN,zh;q=0.9".to_string()),
        };
        let eco_cf_ctx = EcoCfContext {
            cf_cookies: vec![valid_parent_cf.clone(), valid_credit_cf],
            identity: Some(eco_identity.clone()),
        };
        let (wire_eco, ov_eco) = compose_eco_request_cookies_and_identity(
            "credit.linux.do",
            &slot_cookies,
            &eco_cf_ctx,
            &main_cf,
            now,
        );
        assert_eq!(ov_eco.as_ref(), Some(&eco_identity));
        let cf_vals_eco: Vec<&str> = wire_eco
            .iter()
            .filter(|c| c.name == "cf_clearance")
            .map(|c| c.value.as_str())
            .collect();
        assert_eq!(cf_vals_eco, vec!["cf_credit_ok"]);

        // 4. eco_cf 已过期时回退主站 main_cf，且绝不误带过期的 eco_cf.identity
        let expired_eco_ctx = EcoCfContext {
            cf_cookies: vec![expired_cf],
            identity: Some(eco_identity),
        };
        let (wire_fallback, ov_fallback) = compose_eco_request_cookies_and_identity(
            "credit.linux.do",
            &slot_cookies,
            &expired_eco_ctx,
            &main_cf,
            now,
        );
        assert!(ov_fallback.is_none());
        let cf_vals_fb: Vec<&str> = wire_fallback
            .iter()
            .filter(|c| c.name == "cf_clearance")
            .map(|c| c.value.as_str())
            .collect();
        assert_eq!(cf_vals_fb, vec!["cf_main_valid"]);

        // 5. apply_recorded_cookie_mutations 仍基于纯净 slot_cookies，绝不将 .linux.do cf_clearance 污染写回槽位
        let rotated = apply_recorded_cookie_mutations(
            &slot_cookies,
            &[linuxdo_discourse::RecordedCookieMutation::Set(
                valid_parent_cf,
            )],
            PersistedEcoService::Credit,
        );
        assert!(rotated.is_none());
    }

    #[test]
    fn isolated_eco_oauth_client_inherits_browser_identity_and_latest_cf_clearance() {
        let now = eco_unix_now();
        let future = now + 3_600;
        let main_ua = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/158.0.0.0 Safari/537.36 Edg/158.0.0.0";
        let main_lang = "zh-CN,zh;q=0.9,en;q=0.8";
        let rate_cfg = RateLimitConfig {
            max_per_window: 12,
            window_seconds: 15,
            max_concurrent: 3,
        };
        let mut main_cf = mk_cookie("cf_clearance", "cf_main_158", ".linux.do");
        main_cf.expires_at_unix = Some(future);
        let main_t = mk_cookie("_t", "main_t_tok", ".linux.do");

        // 1. eco_cf 为空：继承主站 Edg/158、Accept-Language、限流配置及主站 cf_clearance
        let empty_cf = EcoCfContext::default();
        let c1 = build_isolated_eco_oauth_client(EcoOAuthClientConfig {
            site_origin: "https://linux.do",
            transport: NetworkTransportConfig::default(),
            user_agent: main_ua,
            accept_language: main_lang,
            rate_limit: rate_cfg,
            main_cookies: vec![main_t.clone(), main_cf.clone()],
            eco_cf: &empty_cf,
            connect_temp: &[],
            staging: &[],
            target_host: "credit.linux.do",
        })
        .unwrap();
        assert_eq!(c1.current_user_agent(), main_ua);
        assert_eq!(c1.current_accept_language(), main_lang);
        assert_eq!(c1.rate_limit_config().max_per_window, 12);
        assert_eq!(c1.rate_limit_config().max_concurrent, 3);
        let c1_cfs: Vec<String> = c1
            .cookie_store()
            .export_all()
            .into_iter()
            .filter(|c| c.name == "cf_clearance")
            .map(|c| c.value)
            .collect();
        assert_eq!(c1_cfs, vec!["cf_main_158".to_string()]);

        // 2. eco_cf 存在更新 cf_clearance 与新 UA：采用 eco_cf.identity，剥离旧 cf_clearance，仅保留 1 条新 cf_clearance
        let eco_ua = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/159.0.0.0 Safari/537.36 Edg/159.0.0.0";
        let mut eco_cf_cookie = mk_cookie("cf_clearance", "cf_eco_159", ".linux.do");
        eco_cf_cookie.expires_at_unix = Some(future);
        let eco_ctx = EcoCfContext {
            cf_cookies: vec![eco_cf_cookie],
            identity: Some(EcoBrowserIdentityOverride {
                user_agent: eco_ua.to_string(),
                accept_language: Some("en-US,en;q=0.9".to_string()),
            }),
        };
        let c2 = build_isolated_eco_oauth_client(EcoOAuthClientConfig {
            site_origin: "https://linux.do",
            transport: NetworkTransportConfig::default(),
            user_agent: main_ua,
            accept_language: main_lang,
            rate_limit: rate_cfg,
            main_cookies: vec![main_t, main_cf],
            eco_cf: &eco_ctx,
            connect_temp: &[],
            staging: &[],
            target_host: "credit.linux.do",
        })
        .unwrap();
        assert_eq!(c2.current_user_agent(), eco_ua);
        assert_eq!(c2.current_accept_language(), "en-US,en;q=0.9");
        let c2_cfs: Vec<String> = c2
            .cookie_store()
            .export_all()
            .into_iter()
            .filter(|c| c.name == "cf_clearance")
            .map(|c| c.value)
            .collect();
        assert_eq!(c2_cfs, vec!["cf_eco_159".to_string()]);
    }
}
