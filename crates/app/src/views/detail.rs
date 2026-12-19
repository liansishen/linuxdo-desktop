//! 右栏帖子阅读面板（对齐图 2 通透无框画布 + 发丝线楼层 + 自适应三段式 `TopicReadingRail`）。

use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    rc::Rc,
};

use gpui_kit::{
    Anchor, AnyElement, App, Bounds, ClickEvent, Context, Entity, Hsla,
    InteractiveElement as _, IntoElement, MouseButton, MouseDownEvent, ObjectFit,
    ParentElement as _, Pixels, Refineable as _, RenderOnce, SharedString,
    StatefulInteractiveElement as _, Styled, StyledImage as _, WeakEntity, Window,
    assets::IconName as LucideIcon,
    component::{
        Disableable as _, Icon, IconName, Sizable as _, StyledExt as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        input::{Input, InputState},
        popover::Popover,
        scroll::ScrollableElement as _,
        text::TextView,
        v_flex,
    },
    div, img, prelude::FluentBuilder as _, px, relative, rgb, rgba,
};
use linuxdo_core::time::{format_relative_cn, parse_utc_to_local};
use linuxdo_discourse::{
    PendingPost, PostPoll, TopicDetailData, TopicListItem, TopicPost, TopicTimerInfo,
};
use linuxdo_richtext::{
    CodeBlock, DetailsBlock, MathBlock, MediaBlock, MediaBlockKind, MermaidBlock, PollBlock,
    PostContentBlock, PostImage, QuoteCardBlock, SpoilerBlock, apply_pangu_spacing,
    apply_pangu_spacing_html, extract_internal_topic_id,
};

use super::{
    components::{
        CODE_BLOCK_MAX_HEIGHT_PX, build_text_tooltip, code_block_line_count,
        code_block_may_overflow_max_height, format_compact_count, quote_shell_style,
        render_category_icon, render_round_avatar, style_rich_text_view,
        style_rich_text_view_with_code_max_height,
    },
    tier3_tools::{
        build_latex_viewer_html, build_media_player_html, build_mermaid_viewer_html,
        build_nested_rendered_rows,
    },
};
use crate::{
    theme::{ClaudePalette, resolve_category_color},
    workspace::{
        ActiveTopicDetail, RenderedPost, SITE_ORIGIN, TopicFailureKind, TopicFailureScope,
        TopicTabErrorState, TopicTabLoadState, WorkspaceTabKind, WorkspaceView,
        check_can_create_post_in_topic, infer_current_post_number_from_snapshot,
        strip_html_plain_text,
    },
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PostLinkClickMode {
    Primary,
    MiddleBackground,
    Ignore,
}

pub(crate) fn classify_post_link_button_flags(
    is_middle: bool,
    is_secondary_or_right: bool,
) -> PostLinkClickMode {
    if is_middle {
        PostLinkClickMode::MiddleBackground
    } else if is_secondary_or_right {
        PostLinkClickMode::Ignore
    } else {
        PostLinkClickMode::Primary
    }
}

pub(crate) fn classify_post_link_click(event: &ClickEvent) -> PostLinkClickMode {
    classify_post_link_button_flags(
        event.is_middle_click(),
        event.is_secondary() || event.is_right_click(),
    )
}

#[derive(Clone, Copy, Default)]
pub(crate) struct NestedDisplayMeta {
    pub active: bool,
    pub depth: usize,
    pub direct_children: usize,
    pub is_collapsed: bool,
    pub hidden_descendants: usize,
}

/// 2×5 悬浮表情面板常用表情列表（id, 中文说明）。
pub(crate) const QUICK_REACTIONS: [(&str, &str); 10] = [
    ("heart", "喜欢"),
    ("+1", "赞同"),
    ("laughing", "好笑"),
    ("open_mouth", "惊讶"),
    ("hugs", "抱抱"),
    ("clap", "鼓掌"),
    ("tada", "庆祝"),
    ("thinking", "思考"),
    ("cry", "难过"),
    ("eyes", "围观"),
];

pub(crate) const READING_RAIL_WIDE_WIDTH: u32 = 272;
pub(crate) const READING_RAIL_COMPACT_MID_WIDTH: u32 = 248;
pub(crate) const READING_RAIL_COMPACT_NARROW_WIDTH: u32 = 232;
pub(crate) const READING_RAIL_NARROW_COLLAPSE_BREAKPOINT: f32 = 680.0;
pub(crate) const READING_RAIL_SINGLE_SCROLL_HEIGHT_BREAKPOINT: f32 = 526.0;
const TIMELINE_MIN_TRACK_HEIGHT: f32 = 112.0;
pub(crate) const TIMELINE_THUMB_HEIGHT: f32 = 24.0;
const READING_RAIL_PANEL_CHROME_RESERVE: f32 = 414.0;

type PopoverDismissFn = Rc<dyn Fn(&mut Window, &mut App)>;

/// 右侧阅读栏响应式布局档位。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ReadingRailLayoutMode {
    /// 宽面板默认宽度（272px）。
    Wide(u32),
    /// 中窄面板收窄宽度（232~248px）。
    Compact(u32),
    /// 极窄面板自动折叠为阅读顶栏紧凑入口 + 临时浮层。
    AutoCollapsed,
}

/// 依据详情面板可用宽度计算右侧阅读栏响应档位：
/// - `>= 900px`：`272px`
/// - `780..900px`：`248px`
/// - `680..780px`：`232px`
/// - `< 680px`：自动折叠为顶栏紧凑入口（不覆写用户持久化显隐开关）
pub(crate) fn resolve_reading_rail_layout_mode(avail_detail_width: f32) -> ReadingRailLayoutMode {
    if avail_detail_width >= 900.0 {
        ReadingRailLayoutMode::Wide(READING_RAIL_WIDE_WIDTH)
    } else if avail_detail_width >= 780.0 {
        ReadingRailLayoutMode::Compact(READING_RAIL_COMPACT_MID_WIDTH)
    } else if avail_detail_width >= READING_RAIL_NARROW_COLLAPSE_BREAKPOINT {
        ReadingRailLayoutMode::Compact(READING_RAIL_COMPACT_NARROW_WIDTH)
    } else {
        ReadingRailLayoutMode::AutoCollapsed
    }
}

/// 极矮视口自动切换为单层整栏滚动，防止底部操作按钮被挤出裁剪或不可达。
pub(crate) fn should_use_single_scroll_reading_rail(avail_height: f32) -> bool {
    avail_height < READING_RAIL_SINGLE_SCROLL_HEIGHT_BREAKPOINT
}

/// 根据面板内层可用高度与总楼层数收紧进度轨道高度，避免长视口下拉出过高空白轨道。
pub(crate) fn compute_timeline_track_height(panel_avail_h: f32, total_stream: usize) -> f32 {
    let raw = (panel_avail_h - READING_RAIL_PANEL_CHROME_RESERVE).max(TIMELINE_MIN_TRACK_HEIGHT);
    let tier_cap = if total_stream <= 2 {
        TIMELINE_MIN_TRACK_HEIGHT
    } else if total_stream <= 10 {
        168.0
    } else if total_stream <= 50 {
        220.0
    } else {
        272.0
    };
    raw.min(tier_cap).clamp(TIMELINE_MIN_TRACK_HEIGHT, 272.0)
}

/// 极窄窗口浮层面板高度计算：进度模式按紧凑轨道估算，大纲模式同样预留头部与底部操作区高度防裁切。
pub(crate) fn compute_narrow_popover_height(
    viewport_h: f32,
    rail_toc_tab: bool,
    total_stream: usize,
    toc_count: usize,
) -> f32 {
    let cap_h = (viewport_h - 110.0).clamp(240.0, 560.0);
    if rail_toc_tab {
        (READING_RAIL_PANEL_CHROME_RESERVE
            + (toc_count as f32 * 30.0).clamp(112.0, 220.0)
            + 20.0)
            .min(cap_h)
            .max(240.0)
    } else {
        let track_h = compute_timeline_track_height((cap_h - 20.0).max(200.0), total_stream);
        (READING_RAIL_PANEL_CHROME_RESERVE + track_h + 24.0)
            .min(cap_h)
            .max(240.0)
    }
}

/// 统一依据轨道实际布局高度计算滑块 `top` 偏移。
pub(crate) fn compute_timeline_thumb_top(
    track_height: f32,
    thumb_height: f32,
    ratio: f32,
) -> f32 {
    let travel = (track_height - thumb_height).max(0.0);
    travel * ratio.clamp(0.0, 1.0)
}

/// 进度轨首楼时间标签：优先使用 `detail.created_at`，其次确切 `#1` 楼，禁止用任意首元素冒充。
pub(crate) fn resolve_rail_top_date_label(
    detail_created_at: &str,
    rendered_posts: &[RenderedPost],
) -> String {
    let trimmed = detail_created_at.trim();
    if !trimmed.is_empty() {
        format_relative_cn(trimmed)
    } else if let Some(first_post) = rendered_posts.iter().find(|rp| rp.post.post_number == 1) {
        format_relative_cn(&first_post.post.created_at)
    } else {
        "开头".to_string()
    }
}

/// 推断当前话题真实题主用户名：
/// 1. 优先取 `detail.created_by_username`
/// 2. 其次由 `detail.created_by_user_id` 从已加载楼层或话题参与者中反查用户名
/// 3. 再次取已加载楼层（或 `detail.posts`）中确切 `#1` 楼作者
/// 4. 再次取当前话题列表对应项 `author_username`
/// 5. 均不可得时返回 `None`（绝不使用 `rendered_posts.first()` 冒充题主）
pub(crate) fn resolve_topic_op_username(
    detail: &TopicDetailData,
    rendered_posts: &[RenderedPost],
    topics: &[TopicListItem],
) -> Option<String> {
    if let Some(created_by) = detail
        .created_by_username
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Some(created_by.to_string());
    }

    if let Some(op_uid) = detail.created_by_user_id {
        if let Some(username) = rendered_posts
            .iter()
            .find(|rp| rp.post.user_id == Some(op_uid))
            .map(|rp| rp.post.username.trim())
            .filter(|s| !s.is_empty())
        {
            return Some(username.to_string());
        }
        if let Some(username) = detail
            .posts
            .iter()
            .find(|p| p.user_id == Some(op_uid))
            .map(|p| p.username.trim())
            .filter(|s| !s.is_empty())
        {
            return Some(username.to_string());
        }
        if let Some(username) = detail
            .participants
            .iter()
            .find(|p| p.id >= 0 && (p.id as u64) == op_uid)
            .map(|p| p.username.trim())
            .filter(|s| !s.is_empty())
        {
            return Some(username.to_string());
        }
    }

    rendered_posts
        .iter()
        .find(|rp| rp.post.post_number == 1)
        .map(|rp| rp.post.username.trim())
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| {
            detail
                .posts
                .iter()
                .find(|p| p.post_number == 1)
                .map(|p| p.username.trim())
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        })
        .or_else(|| {
            topics
                .iter()
                .find(|t| t.id == detail.id)
                .and_then(|t| t.op_username.as_deref())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        })
}

/// 仅当已明确识别题主且当前为回帖（`post_number > 1`）时展示「主」徽章；主楼 `#1` 本身不贴「主」。
pub(crate) fn should_show_op_badge(
    post_number: u32,
    post_username: &str,
    op_username: Option<&str>,
) -> bool {
    post_number > 1
        && op_username.is_some_and(|op| {
            let op = op.trim();
            let pu = post_username.trim();
            !op.is_empty() && !pu.is_empty() && pu.eq_ignore_ascii_case(op)
        })
}

/// 严格依据 `self.current_user` 判断是否显示「我」徽章（严禁使用 `can_edit` 推断）。
pub(crate) fn should_show_self_badge(
    post_username: &str,
    current_username: Option<&str>,
) -> bool {
    current_username.is_some_and(|cur| {
        let cur = cur.trim();
        let pu = post_username.trim();
        !cur.is_empty() && !pu.is_empty() && pu.eq_ignore_ascii_case(cur)
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PostIdentityBadgeKind {
    TopicOp,
    CurrentUser,
}

/// 为「主」「我」静态身份徽章解析适配亮色 / 暗色 / 纯黑（OLED）的高对比色 token `(bg, border, text)`。
pub(crate) fn resolve_identity_badge_colors(
    kind: PostIdentityBadgeKind,
    palette: &ClaudePalette,
) -> (Hsla, Hsla, Hsla) {
    let is_pure_black = palette.dark && palette.background == rgb(0x000000).into();
    match kind {
        PostIdentityBadgeKind::TopicOp => {
            if !palette.dark {
                (
                    palette.accent.opacity(0.13),
                    palette.accent.opacity(0.34),
                    palette.accent_active,
                )
            } else {
                (
                    palette.accent.opacity(if is_pure_black { 0.24 } else { 0.18 }),
                    palette.accent.opacity(if is_pure_black { 0.56 } else { 0.40 }),
                    palette.accent_hover,
                )
            }
        }
        PostIdentityBadgeKind::CurrentUser => {
            let accent_is_blue = palette.accent.s > 0.12 && (0.50..=0.72).contains(&palette.accent.h);
            if accent_is_blue {
                if !palette.dark {
                    (
                        rgba(0x7C3AED1F).into(),
                        rgba(0x7C3AED4D).into(),
                        rgb(0x6D28D9).into(),
                    )
                } else {
                    (
                        rgba(if is_pure_black { 0xA78BFA3D } else { 0xA78BFA2E }).into(),
                        rgba(if is_pure_black { 0xA78BFA88 } else { 0xA78BFA66 }).into(),
                        rgb(0xC4B5FD).into(),
                    )
                }
            } else if !palette.dark {
                (
                    rgba(0x0284C71F).into(),
                    rgba(0x0284C74D).into(),
                    rgb(0x0369A1).into(),
                )
            } else {
                (
                    rgba(if is_pure_black { 0x38BDF83D } else { 0x38BDF82E }).into(),
                    rgba(if is_pure_black { 0x38BDF888 } else { 0x38BDF866 }).into(),
                    rgb(0x7DD3FC).into(),
                )
            }
        }
    }
}

fn render_post_role_badge(
    id: (&'static str, usize),
    label: &'static str,
    tooltip_text: &'static str,
    kind: PostIdentityBadgeKind,
    palette: &ClaudePalette,
) -> impl IntoElement {
    let (bg, border, fg) = resolve_identity_badge_colors(kind, palette);
    div()
        .id(id)
        .flex_shrink_0()
        .px_1p5()
        .py(px(1.))
        .rounded(px(4.))
        .bg(bg)
        .border_1()
        .border_color(border)
        .text_size(px(11.))
        .font_semibold()
        .text_color(fg)
        .tooltip(build_text_tooltip(tooltip_text))
        .child(label)
}

/// 严格依据服务端下发的 `TopicPost.can_edit` 决定单楼层是否展示「编辑」操作，绝不按用户名伪造权限。
pub(crate) fn can_edit_topic_post(post: &TopicPost) -> bool {
    post.can_edit
}

/// 解析当前话题全入口回复门禁，返回 `(是否可回复, 紧凑原因标签, 完整说明)`。
pub(crate) fn resolve_topic_reply_gate(
    data: &TopicDetailData,
) -> (bool, &'static str, &'static str) {
    let (allowed, full_reason) = check_can_create_post_in_topic(data);
    if allowed {
        return (true, "写下你的回复…", "");
    }
    let short_label = if data.closed {
        "话题已关闭"
    } else if data.archived {
        "话题已归档"
    } else {
        "无回复权限"
    };
    (false, short_label, full_reason)
}

/// 将 UTC RFC3339 时间戳转为面向未来/绝对节点展示的本地时间文本（避免未来时间被相对格式误判为“刚刚”）。
pub(crate) fn format_local_datetime_cn(rfc3339_utc: &str) -> String {
    let trimmed = rfc3339_utc.trim();
    if trimmed.is_empty() {
        return "未知时间".to_string();
    }
    let Some(local_dt) = parse_utc_to_local(trimmed) else {
        return trimmed.to_string();
    };
    let now_local = chrono::Local::now();
    if local_dt.date_naive() == now_local.date_naive() {
        local_dt.format("今天 %H:%M").to_string()
    } else if local_dt.format("%Y").to_string() == now_local.format("%Y").to_string() {
        local_dt.format("%m-%d %H:%M").to_string()
    } else {
        local_dt.format("%Y-%m-%d %H:%M").to_string()
    }
}

/// 格式化慢速模式提示文案（例如“慢速模式：每 30 秒可回复 1 次”）。
pub(crate) fn format_slow_mode_banner_text(
    seconds: u32,
    enabled_until: Option<&str>,
) -> String {
    if seconds == 0 {
        return String::new();
    }
    let interval = if seconds < 60 {
        format!("{seconds} 秒")
    } else if seconds.is_multiple_of(3600) {
        format!("{} 小时（{seconds} 秒）", seconds / 3600)
    } else if seconds.is_multiple_of(60) {
        format!("{} 分钟（{seconds} 秒）", seconds / 60)
    } else {
        format!("{} 分 {} 秒（{seconds} 秒）", seconds / 60, seconds % 60)
    };
    let mut text = format!("慢速模式：每 {interval}可回复 1 次");
    if let Some(until) = enabled_until.map(str::trim).filter(|s| !s.is_empty()) {
        text.push_str(&format!("（持续至 {}）", format_local_datetime_cn(until)));
    }
    text
}

/// 格式化话题定时任务提示说明。
pub(crate) fn format_topic_timer_banner_text(
    timer: &TopicTimerInfo,
    category_name: Option<&str>,
) -> String {
    let action = match timer.status_type.trim().to_ascii_lowercase().as_str() {
        "close" => "定时自动关闭".to_string(),
        "silent_close" => "定时静默关闭".to_string(),
        "open" => "定时重新开放".to_string(),
        "publish_to_category" => match category_name.map(str::trim).filter(|s| !s.is_empty()) {
            Some(cat) => format!("定时发布到「{cat}」"),
            None => "定时发布到指定分类".to_string(),
        },
        "delete" => "定时自动删除".to_string(),
        "bump" => "定时自动顶帖".to_string(),
        "delete_replies" => "定时清理回复".to_string(),
        "" => "话题定时任务".to_string(),
        other => format!("定时任务（{other}）"),
    };
    let timing = if let Some(exec_at) = timer
        .execute_at
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(format!("预计 {}", format_local_datetime_cn(exec_at)))
    } else if timer.duration_minutes > 0 {
        if timer.duration_minutes.is_multiple_of(1440) {
            Some(format!("{} 天后执行", timer.duration_minutes / 1440))
        } else if timer.duration_minutes.is_multiple_of(60) {
            Some(format!("{} 小时后执行", timer.duration_minutes / 60))
        } else {
            Some(format!("{} 分钟后执行", timer.duration_minutes))
        }
    } else {
        None
    };
    let mut summary = match timing {
        Some(t) => format!("{action} · {t}"),
        None => action,
    };
    if timer.based_on_last_post {
        summary.push_str("（基于最后回复）");
    }
    summary
}

/// 生成待审核回复正文的安全字符截断预览。
pub(crate) fn format_pending_post_preview(raw: &str, max_chars: usize) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return "（无正文内容）".to_string();
    }
    let mut chars = trimmed.chars();
    let preview: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{preview}…")
    } else {
        preview
    }
}

fn render_topic_status_pill(
    id: (&'static str, usize),
    icon: Option<LucideIcon>,
    label: impl Into<SharedString>,
    tooltip_text: impl Into<SharedString>,
    bg: Hsla,
    border: Option<Hsla>,
    fg: Hsla,
) -> impl IntoElement {
    h_flex()
        .id(id)
        .flex_shrink_0()
        .items_center()
        .gap_1()
        .px_2p5()
        .py(px(3.))
        .rounded_full()
        .bg(bg)
        .when_some(border, |el, b| el.border_1().border_color(b))
        .text_size(px(12.5))
        .font_medium()
        .text_color(fg)
        .tooltip(build_text_tooltip(tooltip_text))
        .when_some(icon, |row, ic| {
            row.child(Icon::new(ic).size(px(12.5)).flex_shrink_0())
        })
        .child(label.into())
}

fn render_post_state_badge(
    id: (&'static str, usize),
    icon: LucideIcon,
    label: &'static str,
    tooltip_text: &'static str,
    bg: Hsla,
    border: Hsla,
    fg: Hsla,
) -> impl IntoElement {
    h_flex()
        .id(id)
        .flex_shrink_0()
        .items_center()
        .gap_1()
        .px_1p5()
        .py(px(1.))
        .rounded(px(4.))
        .bg(bg)
        .border_1()
        .border_color(border)
        .text_size(px(11.5))
        .font_medium()
        .text_color(fg)
        .tooltip(build_text_tooltip(tooltip_text))
        .child(Icon::new(icon).size(px(11.)).flex_shrink_0())
        .child(label)
}

fn render_topic_notice_row(
    icon: LucideIcon,
    text: String,
    bg: Hsla,
    border: Hsla,
    fg: Hsla,
) -> impl IntoElement {
    h_flex()
        .w_full()
        .items_center()
        .gap_2()
        .px_3()
        .py_1p5()
        .rounded(px(8.))
        .bg(bg)
        .border_1()
        .border_color(border)
        .text_size(px(12.5))
        .text_color(fg)
        .child(Icon::new(icon).size(px(13.5)).flex_shrink_0())
        .child(div().flex_1().min_w_0().child(text))
}

#[derive(Clone)]
struct TocEntryItem {
    post_id: u64,
    toc_idx: usize,
    post_number: u32,
    level: u8,
    title: String,
}

#[derive(Clone)]
struct ReadingRailPanelModel {
    topic_id: u64,
    topic_title: String,
    topic_slug: String,
    topic_web_url: String,
    total_stream: usize,
    current_post_no: u32,
    current_date_label: String,
    top_date_label: String,
    bottom_date_label: String,
    effective_ratio: f32,
    scrubbing: bool,
    toc_items: Vec<TocEntryItem>,
    rail_toc_tab: bool,
    only_op_filter: bool,
    op_username_known: bool,
    nested_view_enabled: bool,
    focus_reading_mode: bool,
    bookmarked: bool,
    read_later_active: bool,
    detail_loading: bool,
    ai_session_loading: bool,
    ai_drawer_open: bool,
    notif_label: &'static str,
    notif_active: bool,
    can_create_post: bool,
    reply_short_label: &'static str,
    reply_deny_reason: &'static str,
    jump_floor_input: Entity<InputState>,
    timeline_track_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    weak_view: WeakEntity<WorkspaceView>,
}

/// 详情阅读栏与正文区域响应式布局容器：
/// 在 `RenderOnce::render` 内读取真实视口及 `on_children_prepainted` 容器测量尺寸，
/// 自动切换 `272px` 宽栏 / `232~248px` 紧凑栏 / 极窄顶栏临时浮层模式，
/// 且不覆写用户持久化的 `reading_rail_visible` 开关。
#[derive(IntoElement)]
struct ResponsiveReadingRailRegion {
    main_column: AnyElement,
    rail_model: Option<ReadingRailPanelModel>,
    rail_feature_enabled: bool,
    est_detail_width: f32,
    measured_detail_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    palette: ClaudePalette,
}

impl RenderOnce for ResponsiveReadingRailRegion {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let viewport_size = window.viewport_size();
        let viewport_h = f32::from(viewport_size.height).max(200.0);
        let measured_bounds =
            window.use_keyed_state("detail-split-region-bounds", cx, |_, _| {
                Option::<Bounds<Pixels>>::None
            });
        let track_height_state =
            window.use_keyed_state("reading-rail-track-height", cx, |_, _| Option::<f32>::None);

        let cached_bounds = self
            .measured_detail_bounds
            .get()
            .or_else(|| *measured_bounds.read(cx));
        let est_w = self.est_detail_width.max(320.0);
        let avail_w = cached_bounds
            .map(|b| f32::from(b.size.width))
            .filter(|&w| w > 120.0)
            .unwrap_or(est_w);
        let avail_h = cached_bounds
            .map(|b| f32::from(b.size.height))
            .filter(|&h| h > 80.0)
            .unwrap_or_else(|| (viewport_h - 74.0).max(200.0));

        let layout_mode = resolve_reading_rail_layout_mode(avail_w);
        let palette = self.palette;
        let track_bounds_cell_for_resize = self
            .rail_model
            .as_ref()
            .map(|m| m.timeline_track_bounds.clone());
        let weak_view_for_resize = self.rail_model.as_ref().map(|m| m.weak_view.clone());
        let last_mode_cell = window
            .use_keyed_state("reading-rail-last-mode", cx, |_, _| {
                Rc::new(Cell::new(Option::<ReadingRailLayoutMode>::None))
            })
            .read(cx)
            .clone();
        if last_mode_cell.get() != Some(layout_mode) {
            last_mode_cell.set(Some(layout_mode));
            if let Some(cell) = &track_bounds_cell_for_resize {
                cell.set(None);
            }
            if let Some(weak_view) = &weak_view_for_resize {
                let weak_cancel = weak_view.clone();
                cx.defer(move |cx| {
                    let _ = weak_cancel.update(cx, |view, cx| {
                        view.cancel_timeline_scrub(cx);
                    });
                });
            }
        }

        let content: AnyElement = match (self.rail_feature_enabled, self.rail_model, layout_mode) {
            (
                true,
                Some(model),
                ReadingRailLayoutMode::Wide(rail_w) | ReadingRailLayoutMode::Compact(rail_w),
            ) => {
                // 扣除右侧栏 `py_3`（上下各 12px），避免外层边框内高度误判单滚动阈值。
                let rail_inner_h = (avail_h - 24.0).max(200.0);
                let single_scroll = should_use_single_scroll_reading_rail(rail_inner_h);
                let sidebar = render_reading_rail_sidebar(
                    &model,
                    rail_w as f32,
                    rail_inner_h,
                    single_scroll,
                    &track_height_state,
                    &palette,
                    cx,
                );
                h_flex()
                    .size_full()
                    .min_w_0()
                    .min_h_0()
                    .overflow_hidden()
                    .child(
                        div()
                            .flex_1()
                            .h_full()
                            .min_w_0()
                            .min_h_0()
                            .overflow_hidden()
                            .child(self.main_column),
                    )
                    .child(sidebar)
                    .into_any_element()
            }
            (true, Some(model), ReadingRailLayoutMode::AutoCollapsed) => {
                let narrow_bar = render_narrow_reading_bar(
                    &model,
                    viewport_h,
                    &track_height_state,
                    &palette,
                );
                v_flex()
                    .size_full()
                    .min_w_0()
                    .min_h_0()
                    .overflow_hidden()
                    .child(narrow_bar)
                    .child(
                        div()
                            .flex_1()
                            .w_full()
                            .min_w_0()
                            .min_h_0()
                            .overflow_hidden()
                            .child(self.main_column),
                    )
                    .into_any_element()
            }
            _ => div()
                .size_full()
                .min_w_0()
                .min_h_0()
                .overflow_hidden()
                .child(self.main_column)
                .into_any_element(),
        };

        let bounds_state_for_paint = measured_bounds.clone();
        let workspace_bounds_cell = self.measured_detail_bounds.clone();
        let track_bounds_for_paint = track_bounds_cell_for_resize;
        let track_h_state_for_resize = track_height_state.clone();
        let weak_cancel_for_resize = weak_view_for_resize;
        div()
            .flex_1()
            .w_full()
            .min_w_0()
            .min_h_0()
            .overflow_hidden()
            .on_children_prepainted(move |children_bounds, _, app| {
                if let Some(new_bounds) = children_bounds.first().copied() {
                    workspace_bounds_cell.set(Some(new_bounds));
                    let changed = cached_bounds.is_none_or(|prev| {
                        (f32::from(prev.size.width) - f32::from(new_bounds.size.width)).abs() > 1.5
                            || (f32::from(prev.size.height) - f32::from(new_bounds.size.height))
                                .abs()
                                > 1.5
                    });
                    if changed {
                        if let Some(cell) = &track_bounds_for_paint {
                            cell.set(None);
                        }
                        let state = bounds_state_for_paint.clone();
                        let track_state = track_h_state_for_resize.clone();
                        let weak_cancel = weak_cancel_for_resize.clone();
                        app.defer(move |cx| {
                            if let Some(weak) = &weak_cancel {
                                let _ = weak.update(cx, |view, cx| {
                                    view.cancel_timeline_scrub(cx);
                                });
                            }
                            track_state.update(cx, |slot, _| {
                                *slot = None;
                            });
                            state.update(cx, |slot, cx| {
                                let still_changed = slot.is_none_or(|prev| {
                                    (f32::from(prev.size.width) - f32::from(new_bounds.size.width))
                                        .abs()
                                        > 1.5
                                        || (f32::from(prev.size.height)
                                            - f32::from(new_bounds.size.height))
                                        .abs()
                                            > 1.5
                                });
                                if still_changed {
                                    *slot = Some(new_bounds);
                                    cx.notify();
                                }
                            });
                        });
                    }
                }
            })
            .child(content)
    }
}

impl WorkspaceView {
    /// 渲染右栏详情工作区：左侧 `800px` 居中通透阅读画布，右侧透明悬浮 `TopicReadingRail`。
    pub(crate) fn render_detail_panel(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let palette = *cx.global::<ClaudePalette>();
        let weak_view = cx.weak_entity();

        self.sync_detail_layout_render_state();
        let offset_y = f32::from(self.detail_scroll_handle.offset().y);
        let max_offset_y = f32::from(self.detail_scroll_handle.max_offset().y).max(0.0);
        if (offset_y - self.last_detail_scroll_y).abs() > 2.0 {
            self.last_detail_scroll_y = offset_y;
            self.record_detail_scroll_activity();
            if self.hover_reaction_picker.is_some() || self.post_more_menu.is_some() {
                let weak_scroll = cx.weak_entity();
                cx.defer(move |cx| {
                    let _ = weak_scroll.update(cx, |view, cx| {
                        view.close_hover_reaction_picker(cx);
                        view.close_post_more_menu(cx);
                    });
                });
            }
        }
        let body_font_px = 15.5
            * (f32::from(self.app_settings.font_scale_percent.clamp(80, 150)) / 100.0)
            * (f32::from(self.app_settings.body_font_scale_percent.clamp(80, 150)) / 100.0);
        let scrolled_y = (-offset_y).max(0.0);
        let scroll_ratio = if max_offset_y > 1.0 {
            (scrolled_y / max_offset_y).clamp(0.0, 1.0)
        } else {
            0.0
        };

        let is_topic_tab = matches!(self.active_tab, None | Some(WorkspaceTabKind::Topic(_)));
        let active_tab_info = if is_topic_tab {
            self.active_tab.as_ref().and_then(|kind| {
                self.open_tabs
                    .iter()
                    .find(|t| &t.kind == kind)
                    .map(|t| (t.title.clone(), t.load_state.clone()))
            })
        } else {
            None
        };
        let active_topic_title_hint = active_tab_info
            .as_ref()
            .map(|(title, _)| title.clone())
            .filter(|t| !t.trim().is_empty());
        let active_tab_load_state = active_tab_info.map(|(_, state)| state);
        let active_topic_is_loading = self.detail_loading
            || matches!(active_tab_load_state, Some(TopicTabLoadState::Loading { .. }));
        let active_topic_error = match active_tab_load_state {
            Some(TopicTabLoadState::Failed(err)) => Some(err),
            _ => None,
        };
        let remaining_count = if is_topic_tab {
            self.detail
                .as_ref()
                .map(|active| active.later_remaining_count())
                .unwrap_or(0)
        } else {
            0
        };

        let active_topic_id = self.detail.as_ref().map(|d| d.data.id);
        let snapshot_matches_topic = active_topic_id.is_some_and(|tid| {
            let snap = self.rendered_post_layout.borrow();
            snap.topic_id == Some(tid) && snap.measured
        });
        if is_topic_tab
            && !self.detail_loading
            && snapshot_matches_topic
            && (self.pending_scroll_post.is_some() || self.pending_scroll_y.is_some())
            && !self.post_scroll_queued
        {
            self.post_scroll_queued = true;
            let weak = cx.weak_entity();
            cx.defer(move |cx| {
                let _ = weak.update(cx, |view, cx| {
                    view.post_scroll_queued = false;
                    if view.detail_loading {
                        return;
                    }
                    let max_y = f32::from(view.detail_scroll_handle.max_offset().y).max(0.0);
                    if view.apply_pending_post_scroll(max_y) {
                        if let Some(tid) = view.detail.as_ref().map(|d| d.data.id) {
                            view.settle_visible_deeplink_displays(tid, cx);
                        }
                        cx.notify();
                    }
                });
            });
        }

        if is_topic_tab
            && !self.detail_loading
            && !self.loading_more_posts
            && !self.posts_auto_load_queued
            && !self.timeline_scrub_drag
        {
            if (max_offset_y - scrolled_y) <= 560.0
                && remaining_count > 0
                && !self.posts_load_more_failed
            {
                self.posts_auto_load_queued = true;
                let weak = cx.weak_entity();
                cx.defer(move |cx| {
                    let _ = weak.update(cx, |view, cx| {
                        view.posts_auto_load_queued = false;
                        view.load_more_posts(cx);
                    });
                });
            } else if remaining_count == 0
                && (max_offset_y <= 1.0 || (max_offset_y - scrolled_y) <= 220.0)
                && self.has_unsynced_loaded_read_progress()
            {
                self.posts_auto_load_queued = true;
                let weak = cx.weak_entity();
                cx.defer(move |cx| {
                    let _ = weak.update(cx, |view, cx| {
                        view.posts_auto_load_queued = false;
                        view.sync_loaded_bottom_read_progress(cx);
                    });
                });
            }
        }

        v_flex()
            .size_full()
            .min_w_0()
            .min_h_0()
            .overflow_hidden()
            .bg(palette.background)
            .when(self.focus_reading_mode && is_topic_tab, |col| {
                col.child(self.render_focus_reading_bar(&palette, cx))
            })
            .when(!self.focus_reading_mode && !self.open_tabs.is_empty(), |col| {
                col.child(self.render_workspace_tabs_bar(&palette, cx))
            })
            .child(match &self.active_tab {
                Some(WorkspaceTabKind::Profile(target_opt)) => {
                    self.render_profile_tab_view(target_opt.as_deref(), &palette, cx)
                }
                Some(WorkspaceTabKind::Settings) => {
                    self.render_settings_tab_view(&palette, cx)
                }
                Some(WorkspaceTabKind::LdStore) => {
                    self.render_ld_store_tab_view(&palette, cx)
                }
                Some(WorkspaceTabKind::NewTopic) => {
                    self.render_new_topic_tab_view(&palette, cx)
                }
                None | Some(WorkspaceTabKind::Topic(_)) => {
                    let ai_auto_hidden = self.ai_assistant_overlay.open
                        && self.app_settings.ai_drawer_auto_hide_reading_rail;
                    let rail_feature_enabled = self.reading_rail_visible && !ai_auto_hidden;
                    let ai_w = if self.ai_assistant_overlay.open {
                        self.ai_assistant_overlay.width
                    } else {
                        0.0
                    };
                    let focus_only = self.focus_reading_mode;
                    let est_detail_w = if focus_only {
                        (self.last_viewport_width - ai_w).max(320.0)
                    } else {
                        self.master_detail_split
                            .read(cx)
                            .sizes()
                            .get(1)
                            .copied()
                            .map(f32::from)
                            .filter(|&w| w > 120.0)
                            .unwrap_or_else(|| {
                                (self.last_viewport_width
                                    - f32::from(self.rail_width())
                                    - self.topic_list_width
                                    - ai_w)
                                    .max(320.0)
                            })
                    };

                    let rail_model = if rail_feature_enabled && !active_topic_is_loading {
                        self.detail.as_ref().map(|active| {
                            self.build_reading_rail_model(
                                active,
                                scroll_ratio,
                                scrolled_y,
                                max_offset_y,
                                cx,
                            )
                        })
                    } else {
                        None
                    };

                    let main_column = v_flex()
                        .size_full()
                        .min_w_0()
                        .min_h_0()
                        .overflow_hidden()
                        .child(
                            div()
                                .relative()
                                .flex_1()
                                .w_full()
                                .min_w_0()
                                .min_h_0()
                                .overflow_hidden()
                                .child(if active_topic_is_loading {
                                    v_flex()
                                        .size_full()
                                        .items_center()
                                        .justify_center()
                                        .gap_2p5()
                                        .px_6()
                                        .text_size(px(14.5))
                                        .text_color(palette.text_muted)
                                        .child(
                                            crate::views::components::render_loading_spinner(
                                                "topic-detail-loading",
                                                px(22.),
                                                Some(palette.accent),
                                            ),
                                        )
                                        .when_some(active_topic_title_hint.clone(), |col, title| {
                                            col.child(
                                                div()
                                                    .max_w(px(520.))
                                                    .truncate()
                                                    .text_size(px(14.))
                                                    .font_medium()
                                                    .text_color(palette.text_secondary)
                                                    .child(title),
                                            )
                                        })
                                        .child("正在加载话题正文与楼层...")
                                        .into_any_element()
                                } else if let Some(err_state) = active_topic_error {
                                    self.render_topic_error_state(
                                        &err_state,
                                        active_topic_title_hint.as_deref(),
                                        &palette,
                                        cx,
                                    )
                                } else if let Some(active) = &self.detail {
                                    let detail = &active.data;
                                    let total_stream = detail
                                        .stream_post_ids
                                        .len()
                                        .max(active.rendered_posts.len());
                                    let earlier_remaining = active.earlier_remaining_count();
                                    let op_username = resolve_topic_op_username(
                                        detail,
                                        &active.rendered_posts,
                                        &self.topics,
                                    );
                                    let op_label = match op_username.as_deref() {
                                        Some(op) => active
                                            .rendered_posts
                                            .iter()
                                            .find(|rp| rp.post.username.eq_ignore_ascii_case(op))
                                            .and_then(|rp| rp.post.name.as_deref())
                                            .map(str::trim)
                                            .filter(|n| !n.is_empty())
                                            .map(|n| n.to_string())
                                            .unwrap_or_else(|| format!("@{op}")),
                                        None => "楼主未知".to_string(),
                                    };
                                    let visible_posts: Vec<&RenderedPost> = active
                                        .rendered_posts
                                        .iter()
                                        .filter(|rp| {
                                            !self.only_op_filter
                                                || op_username.as_deref().is_some_and(|op| {
                                                    rp.post.username.eq_ignore_ascii_case(op)
                                                })
                                        })
                                        .collect();
                                    let loaded_count = active.rendered_posts.len();
                                    let visible_count = visible_posts.len();
                                    let post_author_map: HashMap<u32, (Option<String>, String)> =
                                        detail
                                            .posts
                                            .iter()
                                            .map(|p| {
                                                let label = p
                                                    .name
                                                    .as_deref()
                                                    .map(str::trim)
                                                    .filter(|s| !s.is_empty())
                                                    .unwrap_or(&p.username)
                                                    .to_string();
                                                (p.post_number, (p.avatar_url.clone(), label))
                                            })
                                            .collect();
                                    let target_divider_no =
                                        active.last_read_divider_post.filter(|&n| n > 1);
                                    let mut divider_inserted = false;
                                    let pangu_on = self.app_settings.display_pangu_spacing;
                                    let current_uname =
                                        self.current_user.as_ref().map(|u| u.username.as_str());
                                    let display_rows: Vec<(NestedDisplayMeta, &RenderedPost)> =
                                        if self.nested_view_enabled {
                                            build_nested_rendered_rows(
                                                &visible_posts,
                                                4,
                                                &self.collapsed_nested_posts,
                                            )
                                            .into_iter()
                                            .map(|r| {
                                                (
                                                    NestedDisplayMeta {
                                                        active: true,
                                                        depth: r.depth,
                                                        direct_children: r.direct_children,
                                                        is_collapsed: r.is_collapsed,
                                                        hidden_descendants: r.hidden_descendants,
                                                    },
                                                    r.rendered,
                                                )
                                            })
                                            .collect()
                                        } else {
                                            visible_posts
                                                .into_iter()
                                                .map(|rp| (NestedDisplayMeta::default(), rp))
                                                .collect()
                                        };
                                    let reply_gate = resolve_topic_reply_gate(detail);
                                    let mut rendered_post_numbers: Vec<u32> =
                                        Vec::with_capacity(display_rows.len());
                                    let mut rendered_items: Vec<AnyElement> =
                                        Vec::with_capacity(display_rows.len());
                                    for (nested_meta, rp) in display_rows {
                                        rendered_post_numbers.push(rp.post.post_number);
                                        let can_edit_post = can_edit_topic_post(&rp.post);
                                        let show_op_badge = should_show_op_badge(
                                            rp.post.post_number,
                                            &rp.post.username,
                                            op_username.as_deref(),
                                        );
                                        let show_self_badge = should_show_self_badge(
                                            &rp.post.username,
                                            current_uname,
                                        );
                                        let show_divider = !self.nested_view_enabled
                                            && !divider_inserted
                                            && target_divider_no
                                                .is_some_and(|t| rp.post.post_number >= t);
                                        if show_divider {
                                            divider_inserted = true;
                                        }
                                        let images_expanded =
                                            self.expanded_post_images.contains(&rp.post.id);
                                        let expanded_replies =
                                            self.expanded_post_replies.get(&rp.post.id);
                                        let replies_loading =
                                            self.loading_post_replies.contains(&rp.post.id);
                                        let reply_fallback = rp
                                            .post
                                            .reply_to_post_number
                                            .and_then(|n| post_author_map.get(&n));
                                        rendered_items.push(
                                            self.render_post_item(
                                                detail.id,
                                                rp,
                                                nested_meta,
                                                can_edit_post,
                                                reply_gate,
                                                show_op_badge,
                                                show_self_badge,
                                                show_divider,
                                                images_expanded,
                                                expanded_replies,
                                                replies_loading,
                                                reply_fallback,
                                                self.reaction_btn_bounds.clone(),
                                                body_font_px,
                                                pangu_on,
                                                &palette,
                                                weak_view.clone(),
                                            )
                                            .into_any_element(),
                                        );
                                    }

                                    let topic_id_for_posts = detail.id;
                                    let layout_for_posts = self.rendered_post_layout.clone();
                                    let topic_id_for_root = detail.id;
                                    let layout_for_root = self.rendered_post_layout.clone();
                                    let weak_for_root = weak_view.clone();

                                    div()
                                        .relative()
                                        .size_full()
                                        .overflow_hidden()
                                        .child(
                                            div()
                                                .id("real-topic-detail-scroll")
                                                .size_full()
                                                .overflow_y_scroll()
                                                .track_scroll(&self.detail_scroll_handle)
                                                .on_scroll(cx.listener(|view, _, _, _| {
                                                    view.clear_scroll_anchor();
                                                }))
                                                .on_mouse_down(
                                                    MouseButton::Left,
                                                    cx.listener(|view, _, window, cx| {
                                                        view.clear_scroll_anchor();
                                                        view.focus_workspace_root(window, cx);
                                                    }),
                                                )
                                                .child(
                                                    v_flex()
                                                        .w_full()
                                                        .min_h_full()
                                                        .on_children_prepainted(move |children_bounds, _, app| {
                                                            if let Some(canvas_bounds) =
                                                                children_bounds.first().copied()
                                                            {
                                                                let origin_y = f32::from(
                                                                    canvas_bounds.origin.y,
                                                                );
                                                                let should_flush = {
                                                                    let mut snap =
                                                                        layout_for_root
                                                                            .borrow_mut();
                                                                    snap.finalize_frame(
                                                                        topic_id_for_root,
                                                                        origin_y,
                                                                    );
                                                                    snap.has_pending_scroll
                                                                        || snap.anchor_drifted(
                                                                            topic_id_for_root,
                                                                        )
                                                                };
                                                                if should_flush {
                                                                    let weak =
                                                                        weak_for_root.clone();
                                                                    app.defer(move |cx| {
                                                                        let _ = weak.update(
                                                                            cx,
                                                                            |view, cx| {
                                                                                view.handle_detail_layout_prepainted(
                                                                                    topic_id_for_root,
                                                                                    cx,
                                                                                );
                                                                            },
                                                                        );
                                                                    });
                                                                }
                                                            }
                                                        })
                                                        .child(
                                                            // 居中限宽 800px，通透统一暖色画布
                                                            div()
                                                                .w_full()
                                                                .flex_1()
                                                                .flex()
                                                                .justify_center()
                                                                .px_6()
                                                                .py_5()
                                                                .child(
                                                                    v_flex()
                                                                        .w_full()
                                                                        .max_w(px(if self.nested_view_enabled {
                                                                            920.
                                                                        } else {
                                                                            800.
                                                                        }))
                                                                        .min_w_0()
                                                                        .child(self.render_topic_header(
                                                                            detail,
                                                                            &palette,
                                                                            cx,
                                                                        ))
                                                                        .when(
                                                                            earlier_remaining > 0,
                                                                            |col| {
                                                                                col.child(self.render_earlier_posts_banner(
                                                                                    earlier_remaining,
                                                                                    &palette,
                                                                                    cx,
                                                                                ))
                                                                            },
                                                                        )
                                                                        .when(self.only_op_filter, |col| {
                                                                            col.child(
                                                                                h_flex()
                                                                                    .w_full()
                                                                                    .mt_3()
                                                                                    .px_3()
                                                                                    .py_2()
                                                                                    .rounded(px(10.))
                                                                                    .bg(palette.accent_soft)
                                                                                    .items_center()
                                                                                    .justify_between()
                                                                                    .gap_2()
                                                                                    .child(
                                                                                        div()
                                                                                            .text_size(px(12.5))
                                                                                            .text_color(palette.accent)
                                                                                            .child(format!(
                                                                                                "正在「只看楼主」({op_label}) · 已加载区匹配 {visible_count} / {loaded_count} 楼"
                                                                                            )),
                                                                                    )
                                                                                    .child(
                                                                                        Button::new("clear-op-filter-banner-btn")
                                                                                            .ghost()
                                                                                            .small()
                                                                                            .label("显示全部")
                                                                                            .on_click(cx.listener(|view, _, _, cx| {
                                                                                                view.toggle_only_op(cx);
                                                                                            })),
                                                                                    ),
                                                                            )
                                                                        })
                                                                        .child(
                                                                            v_flex()
                                                                                .w_full()
                                                                                .min_w_0()
                                                                                .on_children_prepainted(move |children_bounds, _, _| {
                                                                                    let raw_tops: Vec<(u32, f32)> =
                                                                                        rendered_post_numbers
                                                                                            .iter()
                                                                                            .copied()
                                                                                            .zip(children_bounds.iter())
                                                                                            .map(|(no, b)| {
                                                                                                (no, f32::from(b.origin.y))
                                                                                            })
                                                                                            .collect();
                                                                                    layout_for_posts
                                                                                        .borrow_mut()
                                                                                        .record_raw_posts(
                                                                                            topic_id_for_posts,
                                                                                            raw_tops,
                                                                                        );
                                                                                })
                                                                                .children(rendered_items),
                                                                        )
                                                                        .when(
                                                                            !detail.pending_posts.is_empty(),
                                                                            |col| {
                                                                                col.child(
                                                                                    self.render_topic_pending_posts_section(
                                                                                        &detail.pending_posts,
                                                                                        &palette,
                                                                                        cx,
                                                                                    ),
                                                                                )
                                                                            },
                                                                        )
                                                                        .child(self.render_detail_footer(
                                                                            total_stream,
                                                                            remaining_count,
                                                                            max_offset_y,
                                                                            &palette,
                                                                            cx,
                                                                        )),
                                                                ),
                                                        ),
                                                ),
                                        )
                                        .vertical_scrollbar(&self.detail_scroll_handle)
                                        .into_any_element()
                                } else {
                                    v_flex()
                                        .size_full()
                                        .items_center()
                                        .justify_center()
                                        .gap_2()
                                        .text_size(px(14.5))
                                        .text_color(palette.text_muted)
                                        .child(Icon::new(IconName::BookOpen).size(px(30.)))
                                        .child("从左侧话题列表选择一个帖子开始阅读")
                                        .into_any_element()
                                }),
                        )
                        .when(self.app_settings.docked_composer, |col| {
                            if let Some(docked) = self.render_docked_composer(&palette, cx) {
                                col.child(docked)
                            } else {
                                col
                            }
                        })
                        .into_any_element();

                    ResponsiveReadingRailRegion {
                        main_column,
                        rail_model,
                        rail_feature_enabled,
                        est_detail_width: est_detail_w,
                        measured_detail_bounds: self.detail_panel_bounds.clone(),
                        palette,
                    }
                    .into_any_element()
                }
            })
            .into_any_element()
    }

    fn render_topic_error_state(
        &self,
        err_state: &TopicTabErrorState,
        topic_title_hint: Option<&str>,
        palette: &ClaudePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let icon_color = match err_state.kind {
            TopicFailureKind::CfChallenge | TopicFailureKind::RateLimited => palette.warning,
            TopicFailureKind::Unauthorized => palette.accent,
            TopicFailureKind::NotFound | TopicFailureKind::Forbidden => palette.error,
            TopicFailureKind::Network | TopicFailureKind::Other => palette.text_muted,
        };
        let show_root_fallback = err_state.scope != TopicFailureScope::TopicRoot
            && matches!(
                err_state.kind,
                TopicFailureKind::NotFound | TopicFailureKind::Forbidden
            );
        let active_tab_for_close = self.active_tab.clone();
        v_flex()
            .size_full()
            .items_center()
            .justify_center()
            .px_6()
            .child(
                v_flex()
                    .w_full()
                    .max_w(px(500.))
                    .p_6()
                    .gap_3()
                    .items_center()
                    .rounded(px(12.))
                    .bg(palette.surface1)
                    .border_1()
                    .border_color(palette.border)
                    .child(
                        Icon::new(IconName::TriangleAlert)
                            .size(px(28.))
                            .text_color(icon_color),
                    )
                    .child(
                        h_flex()
                            .items_center()
                            .justify_center()
                            .gap_2()
                            .child(
                                div()
                                    .text_size(px(16.))
                                    .font_semibold()
                                    .text_color(palette.text_primary)
                                    .child(err_state.title.clone()),
                            )
                            .when_some(err_state.status_code, |row, code| {
                                row.child(
                                    div()
                                        .px_1p5()
                                        .py(px(1.))
                                        .rounded(px(5.))
                                        .bg(palette.surface2)
                                        .border_1()
                                        .border_color(palette.border)
                                        .text_size(px(11.5))
                                        .text_color(palette.text_muted)
                                        .child(format!("HTTP {code}")),
                                )
                            }),
                    )
                    .when_some(topic_title_hint, |col, title| {
                        col.child(
                            div()
                                .max_w_full()
                                .truncate()
                                .text_size(px(12.5))
                                .text_color(palette.text_muted)
                                .child(format!("目标话题：{title}")),
                        )
                    })
                    .child(
                        div()
                            .w_full()
                            .max_w(px(440.))
                            .text_center()
                            .text_size(px(13.5))
                            .line_height(px(20.))
                            .text_color(palette.text_secondary)
                            .child(err_state.message.clone()),
                    )
                    .child(
                        h_flex()
                            .pt_1()
                            .flex_wrap()
                            .justify_center()
                            .gap_2()
                            .child(
                                Button::new("topic-error-retry-btn")
                                    .primary()
                                    .small()
                                    .label("重试")
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        view.retry_active_topic_tab_load(false, cx);
                                    })),
                            )
                            .when(show_root_fallback, |row| {
                                row.child(
                                    Button::new("topic-error-root-btn")
                                        .ghost()
                                        .small()
                                        .label("查看话题首楼")
                                        .on_click(cx.listener(|view, _, _, cx| {
                                            view.retry_active_topic_tab_load(true, cx);
                                        })),
                                )
                            })
                            .when(
                                err_state.kind == TopicFailureKind::CfChallenge
                                    || err_state.offer_manual_cf,
                                |row| {
                                    row.child(
                                        Button::new("topic-error-cf-btn")
                                        .ghost()
                                        .small()
                                        .disabled(self.auth_in_flight)
                                        .label("打开 WebView2 过盾")
                                        .on_click(cx.listener(|view, _, _, cx| {
                                            view.trigger_cf_shield_click(cx);
                                        })),
                                )
                            })
                            .when(self.can_navigate_back(), |row| {
                                row.child(
                                    Button::new("topic-error-back-btn")
                                        .ghost()
                                        .small()
                                        .label("返回上一页")
                                        .on_click(cx.listener(|view, _, _, cx| {
                                            let _ = view.navigate_back(cx);
                                        })),
                                )
                            })
                            .when_some(active_tab_for_close, |row, tab_kind| {
                                row.child(
                                    Button::new("topic-error-close-btn")
                                        .ghost()
                                        .small()
                                        .label("关闭标签页")
                                        .on_click(cx.listener(move |view, _, _, cx| {
                                            view.close_workspace_tab(tab_kind.clone(), cx);
                                        })),
                                )
                            })
                            .when(self.focus_reading_mode, |row| {
                                row.child(
                                    Button::new("topic-error-exit-focus-btn")
                                        .ghost()
                                        .small()
                                        .label("退出纯净阅读")
                                        .on_click(cx.listener(|view, _, _, cx| {
                                            view.toggle_focus_reading_mode(cx);
                                        })),
                                )
                            }),
                    ),
            )
            .into_any_element()
    }

    fn render_workspace_tabs_bar(
        &self,
        palette: &ClaudePalette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        div()
            .id("workspace-tabs-bar")
            .w_full()
            .h(px(38.))
            .flex_shrink_0()
            .px_3()
            .bg(palette.surface1)
            .border_b_1()
            .border_color(palette.border)
            .overflow_x_scroll()
            .child(
                h_flex()
                    .h_full()
                    .gap_1p5()
                    .items_center()
                    .children(self.open_tabs.iter().map(|tab| {
                        let kind_switch = tab.kind.clone();
                        let kind_double = tab.kind.clone();
                        let kind_middle = tab.kind.clone();
                        let kind_right = tab.kind.clone();
                        let kind_close = tab.kind.clone();
                        let dom_key = tab.kind.dom_key();
                        let active = self.active_tab.as_ref() == Some(&tab.kind);
                        let is_topic = matches!(tab.kind, WorkspaceTabKind::Topic(_));
                        let is_pinned = tab.pinned;
                        let is_topic_loading =
                            is_topic && matches!(tab.load_state, TopicTabLoadState::Loading { .. });
                        let is_topic_failed =
                            is_topic && matches!(tab.load_state, TopicTabLoadState::Failed(_));
                        let type_icon_color = if is_topic_failed {
                            palette.error
                        } else if is_topic_loading || is_pinned || active {
                            palette.accent
                        } else {
                            palette.text_muted
                        };
                        let type_icon: AnyElement = match &tab.kind {
                            WorkspaceTabKind::Topic(_) => {
                                if is_topic_loading {
                                    crate::views::components::render_loading_spinner(
                                        gpui_kit::SharedString::from(format!(
                                            "ws-tab-loading-{dom_key}"
                                        )),
                                        px(12.5),
                                        Some(type_icon_color),
                                    )
                                } else if is_topic_failed {
                                    Icon::new(IconName::TriangleAlert)
                                        .size(px(12.5))
                                        .text_color(type_icon_color)
                                        .into_any_element()
                                } else if is_pinned {
                                    Icon::new(LucideIcon::Pin)
                                        .size(px(12.5))
                                        .text_color(type_icon_color)
                                        .into_any_element()
                                } else {
                                    Icon::new(LucideIcon::FileText)
                                        .size(px(12.5))
                                        .text_color(type_icon_color)
                                        .into_any_element()
                                }
                            }
                            WorkspaceTabKind::Profile(_) => Icon::new(LucideIcon::User)
                                .size(px(12.5))
                                .text_color(type_icon_color)
                                .into_any_element(),
                            WorkspaceTabKind::Settings => Icon::new(IconName::Settings)
                                .size(px(12.5))
                                .text_color(type_icon_color)
                                .into_any_element(),
                            WorkspaceTabKind::LdStore => Icon::new(LucideIcon::ShoppingBag)
                                .size(px(12.5))
                                .text_color(type_icon_color)
                                .into_any_element(),
                            WorkspaceTabKind::NewTopic => Icon::new(LucideIcon::SquarePen)
                                .size(px(12.5))
                                .text_color(type_icon_color)
                                .into_any_element(),
                        };
                        h_flex()
                            .id(SharedString::from(format!("ws-tab-{dom_key}")))
                            .flex_shrink_0()
                            .min_w(px(120.))
                            .max_w(px(210.))
                            .h(px(28.))
                            .px_2p5()
                            .gap_1p5()
                            .items_center()
                            .rounded(px(7.))
                            .cursor_pointer()
                            .bg(if active {
                                palette.background
                            } else {
                                rgba(0x00000000).into()
                            })
                            .border_1()
                            .border_color(if active {
                                palette.border_strong
                            } else if is_pinned {
                                palette.accent.opacity(0.35)
                            } else {
                                rgba(0x00000000).into()
                            })
                            .hover(|s| s.bg(palette.surface2))
                            .on_mouse_down(
                                MouseButton::Middle,
                                cx.listener(move |view, _, window, cx| {
                                    cx.stop_propagation();
                                    view.close_tab_context_menu(cx);
                                    view.close_workspace_tab(kind_middle.clone(), cx);
                                    view.focus_workspace_root(window, cx);
                                }),
                            )
                            .on_mouse_down(
                                MouseButton::Right,
                                cx.listener(move |view, ev: &MouseDownEvent, _, cx| {
                                    cx.stop_propagation();
                                    view.open_tab_context_menu(
                                        kind_right.clone(),
                                        ev.position,
                                        cx,
                                    );
                                }),
                            )
                            .on_click(cx.listener(move |view, ev: &ClickEvent, window, cx| {
                                view.focus_workspace_root(window, cx);
                                view.close_tab_context_menu(cx);
                                if ev.click_count() >= 2 && is_topic {
                                    view.toggle_pin_workspace_tab(&kind_double, cx);
                                } else {
                                    view.switch_workspace_tab(kind_switch.clone(), cx);
                                }
                            }))
                            .child(type_icon)
                            .child(
                                div()
                                    .flex_auto()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(px(12.5))
                                    .text_color(if active {
                                        palette.text_primary
                                    } else {
                                        palette.text_secondary
                                    })
                                    .when(active, |d| d.font_semibold())
                                    .child(tab.title.clone()),
                            )
                            .child(
                                div()
                                    .id(SharedString::from(format!("ws-tab-close-{dom_key}")))
                                    .flex_shrink_0()
                                    .p(px(2.))
                                    .rounded(px(4.))
                                    .tooltip(build_text_tooltip("关闭标签页"))
                                    .text_color(palette.text_muted)
                                    .hover(|s| s.bg(palette.surface3).text_color(palette.text_primary))
                                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                        cx.stop_propagation();
                                    })
                                    .on_click(cx.listener(move |view, _, _, cx| {
                                        cx.stop_propagation();
                                        view.close_tab_context_menu(cx);
                                        view.close_workspace_tab(kind_close.clone(), cx);
                                    }))
                                    .child(Icon::new(IconName::Close).size(px(11.))),
                            )
                    })),
            )
    }

    fn render_earlier_posts_banner(
        &self,
        earlier_remaining: usize,
        palette: &ClaudePalette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        h_flex()
            .w_full()
            .mt_3()
            .px_3()
            .py_2()
            .rounded(px(10.))
            .bg(palette.surface1)
            .border_1()
            .border_color(palette.border.opacity(0.75))
            .items_center()
            .justify_between()
            .gap_2()
            .child(
                div()
                    .text_size(px(12.5))
                    .text_color(palette.text_secondary)
                    .child(format!(
                        "前方尚有 {earlier_remaining} 条更早楼层未加载（已自动直达上次阅读进度）"
                    )),
            )
            .child(
                h_flex()
                    .items_center()
                    .gap_1p5()
                    .flex_shrink_0()
                    .child(
                        Button::new("load-earlier-posts-btn")
                            .ghost()
                            .small()
                            .disabled(self.loading_earlier_posts)
                            .icon(IconName::ChevronUp)
                            .loading(self.loading_earlier_posts)
                            .loading_icon(IconName::LoaderCircle)
                            .label(if self.loading_earlier_posts {
                                "加载中..."
                            } else {
                                "向上加载前 20 楼"
                            })
                            .on_click(cx.listener(|view, _, _, cx| {
                                view.load_earlier_posts(cx);
                            })),
                    )
                    .child(
                        Button::new("jump-first-post-btn")
                            .ghost()
                            .small()
                            .label("回 #1 楼")
                            .on_click(cx.listener(|view, _, _, cx| {
                                view.jump_to_post_number(1, cx);
                            })),
                    ),
            )
    }

    fn render_focus_reading_bar(
        &self,
        palette: &ClaudePalette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let current_scale = self.app_settings.font_scale_percent.clamp(80, 140);
        h_flex()
            .w_full()
            .h(px(38.))
            .flex_shrink_0()
            .px_4()
            .items_center()
            .justify_between()
            .bg(palette.surface1)
            .border_b_1()
            .border_color(palette.border)
            .child(
                h_flex()
                    .items_center()
                    .gap_2()
                    .child(
                        Icon::new(LucideIcon::BookOpen)
                            .size(px(14.5))
                            .text_color(palette.accent),
                    )
                    .child(
                        div()
                            .text_size(px(13.))
                            .font_semibold()
                            .text_color(palette.text_primary)
                            .child("纯净阅读模式"),
                    )
                    .child(
                        div()
                            .text_size(px(12.))
                            .text_color(palette.text_muted)
                            .child("隐藏导航与话题流 · 按 Esc 可快速退出"),
                    ),
            )
            .child(
                h_flex()
                    .items_center()
                    .gap_1p5()
                    .child(
                        Button::new("focus-font-dec")
                            .ghost()
                            .small()
                            .disabled(current_scale <= 80)
                            .label("A-")
                            .on_click(cx.listener(move |view, _, _, cx| {
                                view.update_font_scale(current_scale.saturating_sub(10), cx);
                            })),
                    )
                    .child(
                        div()
                            .px_1p5()
                            .text_size(px(12.))
                            .text_color(palette.text_secondary)
                            .child(format!("{current_scale}%")),
                    )
                    .child(
                        Button::new("focus-font-inc")
                            .ghost()
                            .small()
                            .disabled(current_scale >= 140)
                            .label("A+")
                            .on_click(cx.listener(move |view, _, _, cx| {
                                view.update_font_scale(current_scale.saturating_add(10), cx);
                            })),
                    )
                    .child(
                        Button::new("focus-exit-btn")
                            .ghost()
                            .small()
                            .icon(IconName::Close)
                            .label("退出纯净阅读")
                            .on_click(cx.listener(|view, _, _, cx| {
                                view.toggle_focus_reading_mode(cx);
                            })),
                    ),
            )
    }

    fn render_topic_header(
        &self,
        detail: &TopicDetailData,
        palette: &ClaudePalette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let category = self.category_map.get(&detail.category_id);
        let category_name = category
            .map(|c| c.name.clone())
            .unwrap_or_else(|| "默认".to_string());
        let category_color = category
            .map(|c| resolve_category_color(&c.color, palette.dark))
            .unwrap_or(palette.accent);
        let header_time = if !detail.created_at.trim().is_empty() {
            format_relative_cn(&detail.created_at)
        } else {
            format_relative_cn(&detail.last_posted_at)
        };
        let replies_count = detail.posts_count.saturating_sub(1);

        let display_detail_title = if self.app_settings.display_pangu_spacing {
            apply_pangu_spacing(&detail.title)
        } else {
            detail.title.clone()
        };

        let is_pm = detail.is_private_message();
        let show_category_pill = !is_pm || category.is_some();
        let has_notice_bar = detail.slow_mode_seconds > 0
            || detail.topic_timer.is_some()
            || detail.queued_posts_count > 0;

        v_flex()
            .pb_4()
            .gap_2p5()
            .border_b_1()
            .border_color(palette.border.opacity(0.75))
            // 1. 大号粗体主标题 + 编辑话题入口 + 阅读菜单收起态展开按钮
            .child(
                h_flex()
                    .items_start()
                    .justify_between()
                    .gap_3()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(px(22.))
                            .line_height(px(30.))
                            .font_bold()
                            .text_color(palette.text_primary)
                            .child(display_detail_title),
                    )
                    .when(detail.can_edit || !self.reading_rail_visible, |row| {
                        row.child(
                            h_flex()
                                .flex_shrink_0()
                                .items_center()
                                .gap_1p5()
                                .when(detail.can_edit, |actions| {
                                    actions.child(
                                        Button::new("topic-edit-meta-btn")
                                            .ghost()
                                            .small()
                                            .icon(LucideIcon::Pencil)
                                            .label("编辑话题")
                                            .tooltip("编辑话题标题、分类或标签")
                                            .on_click(cx.listener(|view, _, window, cx| {
                                                view.open_edit_topic_composer(window, cx);
                                            })),
                                    )
                                })
                                .when(!self.reading_rail_visible, |actions| {
                                    actions.child(
                                        Button::new("toggle-reading-rail-btn")
                                            .ghost()
                                            .small()
                                            .icon(IconName::PanelRightOpen)
                                            .tooltip("展开右侧阅读菜单")
                                            .on_click(cx.listener(|view, _, _, cx| {
                                                view.toggle_reading_rail(cx);
                                            })),
                                    )
                                }),
                        )
                    }),
            )
            // 2. 私信/分类软胶囊 + 状态徽章 + 标签软胶囊
            .child(
                h_flex()
                    .items_center()
                    .gap_2()
                    .flex_wrap()
                    .when(is_pm, |this| {
                        let pm_tip = if detail.pm_with_non_human_user {
                            "站内私信话题（包含系统/机器人参与者）"
                        } else {
                            "站内私信话题"
                        };
                        this.child(render_topic_status_pill(
                            ("topic-header-pm-badge", detail.id as usize),
                            Some(LucideIcon::MessagesSquare),
                            "私信",
                            pm_tip,
                            palette.accent_soft,
                            Some(palette.accent.opacity(0.35)),
                            palette.accent,
                        ))
                    })
                    .when(show_category_pill, |this| {
                        this.child(
                            h_flex()
                                .items_center()
                                .gap_1p5()
                                .px_2p5()
                                .py(px(3.))
                                .rounded_full()
                                .bg(category_color.opacity(0.14))
                                .child(match category {
                                    Some(cat) => render_category_icon(cat, category_color, px(14.)),
                                    None => div()
                                        .w(px(8.))
                                        .h(px(8.))
                                        .rounded_full()
                                        .bg(category_color)
                                        .into_any_element(),
                                })
                                .child(
                                    div()
                                        .text_size(px(13.))
                                        .font_medium()
                                        .text_color(palette.text_primary)
                                        .child(category_name),
                                ),
                        )
                    })
                    .when(detail.is_warning, |this| {
                        this.child(render_topic_status_pill(
                            ("topic-header-warning-badge", detail.id as usize),
                            Some(LucideIcon::ShieldAlert),
                            "官方警告",
                            "该私信为站点官方警告通知",
                            palette.error.opacity(0.14),
                            Some(palette.error.opacity(0.35)),
                            palette.error,
                        ))
                    })
                    .when(detail.has_accepted_answer, |this| {
                        this.child(render_topic_status_pill(
                            ("topic-header-solved-badge", detail.id as usize),
                            None,
                            "已有解决方案",
                            "该话题已标记解决方案",
                            palette.success.opacity(0.14),
                            None,
                            palette.success,
                        ))
                    })
                    .when(detail.closed, |this| {
                        this.child(render_topic_status_pill(
                            ("topic-header-closed-badge", detail.id as usize),
                            Some(LucideIcon::Lock),
                            "已关闭",
                            "该话题已关闭，不再接受新回复",
                            palette.surface2,
                            Some(palette.border),
                            palette.text_muted,
                        ))
                    })
                    .when(detail.archived, |this| {
                        this.child(render_topic_status_pill(
                            ("topic-header-archived-badge", detail.id as usize),
                            Some(LucideIcon::Folder),
                            "已归档",
                            "该话题已归档，仅供浏览阅读",
                            palette.warning.opacity(0.14),
                            Some(palette.warning.opacity(0.35)),
                            palette.warning,
                        ))
                    })
                    .children(detail.resolved_tag_items().into_iter().enumerate().map(|(idx, tag_item)| {
                        let label = tag_item.display_name().to_string();
                        let active = self
                            .selected_tag
                            .as_ref()
                            .is_some_and(|sel| sel.matches_tag(&tag_item));
                        let tag_for_click = tag_item.clone();
                        h_flex()
                            .id(("detail-topic-tag", idx))
                            .items_center()
                            .gap_1p5()
                            .px_2p5()
                            .py(px(3.))
                            .rounded_full()
                            .border_1()
                            .cursor_pointer()
                            .bg(if active {
                                palette.accent_soft
                            } else {
                                palette.surface1
                            })
                            .border_color(if active {
                                palette.accent.opacity(0.5)
                            } else {
                                palette.border.opacity(0.45)
                            })
                            .when(!active, |el| {
                                el.hover(|s| {
                                    s.bg(palette.surface2)
                                        .border_color(palette.accent.opacity(0.45))
                                })
                            })
                            .tooltip(build_text_tooltip(format!(
                                "点击在帖子列表中筛选 #{label} 标签"
                            )))
                            .on_click(cx.listener(move |view, _, _, cx| {
                                view.select_tag_item(tag_for_click.clone(), cx);
                            }))
                            .child(
                                div()
                                    .w(px(5.))
                                    .h(px(5.))
                                    .rounded_full()
                                    .bg(if active {
                                        palette.accent
                                    } else {
                                        palette.text_muted.opacity(0.65)
                                    }),
                            )
                            .child(
                                div()
                                    .text_size(px(13.))
                                    .when(active, |el| el.font_medium())
                                    .text_color(if active {
                                        palette.accent
                                    } else {
                                        palette.text_secondary
                                    })
                                    .child(label),
                            )
                    })),
            )
            // 3. 极简统计行（回复 · 浏览 · 时间）
            .child(
                h_flex()
                    .items_center()
                    .gap_2()
                    .text_size(px(13.))
                    .text_color(palette.text_muted)
                    .child(
                        h_flex()
                            .items_center()
                            .gap_1()
                            .child(Icon::new(LucideIcon::MessageSquare).size(px(13.5)))
                            .child(format!("{replies_count} 回复")),
                    )
                    .child("·")
                    .child(
                        h_flex()
                            .items_center()
                            .gap_1()
                            .child(Icon::new(LucideIcon::Eye).size(px(13.5)))
                            .child(format!("{} 浏览", format_compact_count(detail.views))),
                    )
                    .child("·")
                    .child(
                        h_flex()
                            .items_center()
                            .gap_1()
                            .child(Icon::new(LucideIcon::Clock).size(px(13.5)))
                            .child(header_time),
                    ),
            )
            // 4. 重叠参与者小圆头像 + 参与者与赞数
            .when(
                detail.participant_count > 0 || !detail.participants.is_empty() || detail.like_count > 0,
                |this| {
                    this.child(
                        h_flex()
                            .items_center()
                            .gap_2()
                            .pt(px(2.))
                            .when(!detail.participants.is_empty(), |row| {
                                row.child(
                                    h_flex().items_center().children(
                                        detail.participants.iter().take(5).enumerate().map(
                                            |(idx, participant)| {
                                                let name = participant
                                                    .name
                                                    .as_deref()
                                                    .map(str::trim)
                                                    .filter(|s| !s.is_empty())
                                                    .unwrap_or(&participant.username);
                                                div()
                                                    .when(idx > 0, |el| el.ml(px(-6.)))
                                                    .child(render_round_avatar(
                                                        participant.avatar_url.as_deref(),
                                                        name,
                                                        px(22.),
                                                        palette,
                                                        Some(palette.background),
                                                        true,
                                                    ))
                                            },
                                        ),
                                    ),
                                )
                            })
                            .when(detail.participant_count > 0, |row| {
                                row.child(
                                    div()
                                        .text_size(px(13.))
                                        .text_color(palette.text_secondary)
                                        .child(format!("{} 参与者", detail.participant_count)),
                                )
                            })
                            .when(detail.participant_count > 0 && detail.like_count > 0, |row| {
                                row.child(
                                    div()
                                        .text_size(px(13.))
                                        .text_color(palette.text_muted)
                                        .child("·"),
                                )
                            })
                            .when(detail.like_count > 0, |row| {
                                row.child(
                                    h_flex()
                                        .items_center()
                                        .gap_1()
                                        .text_size(px(13.))
                                        .text_color(palette.text_secondary)
                                        .child(Icon::new(LucideIcon::Heart).size(px(13.)))
                                        .child(format!(
                                            "{} 赞",
                                            format_compact_count(detail.like_count)
                                        )),
                                )
                            }),
                    )
                },
            )
            // 5. 慢速模式、定时任务与话题待审提示条
            .when(has_notice_bar, |this| {
                this.child(
                    v_flex()
                        .w_full()
                        .pt_1()
                        .gap_1p5()
                        .when(detail.slow_mode_seconds > 0, |col| {
                            col.child(render_topic_notice_row(
                                LucideIcon::Clock,
                                format_slow_mode_banner_text(
                                    detail.slow_mode_seconds,
                                    detail.slow_mode_enabled_until.as_deref(),
                                ),
                                palette.warning.opacity(0.10),
                                palette.warning.opacity(0.32),
                                palette.warning,
                            ))
                        })
                        .when_some(detail.topic_timer.as_ref(), |col, timer| {
                            let timer_cat_name = timer
                                .category_id
                                .and_then(|cid| self.category_map.get(&cid))
                                .map(|c| c.name.as_str());
                            col.child(render_topic_notice_row(
                                LucideIcon::Clock,
                                format_topic_timer_banner_text(timer, timer_cat_name),
                                palette.surface1,
                                palette.border.opacity(0.85),
                                palette.text_secondary,
                            ))
                        })
                        .when(detail.queued_posts_count > 0, |col| {
                            col.child(render_topic_notice_row(
                                LucideIcon::ShieldAlert,
                                format!(
                                    "待版主审核回复：当前有 {} 条待审内容等待处理",
                                    detail.queued_posts_count
                                ),
                                palette.accent_soft,
                                palette.accent.opacity(0.32),
                                palette.accent,
                            ))
                        }),
                )
            })
    }

    #[allow(clippy::too_many_arguments)]
    fn render_post_item(
        &self,
        topic_id: u64,
        rendered: &RenderedPost,
        nested: NestedDisplayMeta,
        can_edit_post: bool,
        reply_gate: (bool, &'static str, &'static str),
        show_op_badge: bool,
        show_self_badge: bool,
        show_last_read_divider: bool,
        images_expanded: bool,
        expanded_replies: Option<&Vec<TopicPost>>,
        replies_loading: bool,
        reply_fallback: Option<&(Option<String>, String)>,
        reaction_btn_bounds: Rc<RefCell<HashMap<u64, Bounds<Pixels>>>>,
        body_font_px: f32,
        pangu_spacing: bool,
        palette: &ClaudePalette,
        weak_view: WeakEntity<Self>,
    ) -> impl IntoElement {
        let post = &rendered.post;
        let (can_reply_in_topic, _, reply_full_reason) = reply_gate;
        let is_whisper = post.post_type == 4;
        let is_user_deleted = post.user_deleted;
        let is_first_post = post.post_number == 1;
        let is_nested_child = nested.active && nested.depth > 0 && !is_first_post;
        let effective_depth = if is_nested_child {
            nested.depth.min(4)
        } else {
            0
        };
        let avatar_px = if !nested.active || is_first_post {
            38.0
        } else if effective_depth == 0 {
            34.0
        } else {
            26.0
        };
        let time_label = format_relative_cn(&post.created_at);
        let author_display_name = post
            .name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&post.username);
        let trimmed_username = post.username.trim().to_string();
        let ios_device_name = post
            .ios_device_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);

        let weak_profile = weak_view.clone();
        let weak_like = weak_view.clone();
        let weak_hover = weak_view.clone();
        let weak_bm = weak_view.clone();
        let weak_reply = weak_view.clone();
        let weak_edit = weak_view.clone();
        let weak_boost = weak_view.clone();
        let weak_boost_del = weak_view.clone();
        let weak_more = weak_view.clone();
        let weak_replies = weak_view.clone();
        let weak_collapse_top = weak_view.clone();
        let weak_collapse_pill = weak_view.clone();
        let post_id = post.id;
        let post_id_usize = post.id as usize;
        let post_no = post.post_number;
        let reply_author_name = author_display_name.to_string();
        let boost_author_name = reply_author_name.clone();
        let bounds_for_paint = reaction_btn_bounds.clone();
        let bounds_for_hover = reaction_btn_bounds;

        v_flex()
            .w_full()
            .min_w_0()
            .when(show_last_read_divider, |col| {
                col.child(
                    h_flex()
                        .w_full()
                        .items_center()
                        .gap_3()
                        .pt_3()
                        .pb_1()
                        .child(div().flex_1().h(px(1.)).bg(palette.accent.opacity(0.45)))
                        .child(
                            div()
                                .px_2p5()
                                .py(px(2.))
                                .rounded_full()
                                .bg(palette.accent.opacity(0.1))
                                .text_size(px(11.5))
                                .font_medium()
                                .text_color(palette.accent)
                                .child("上次读到这里"),
                        )
                        .child(div().flex_1().h(px(1.)).bg(palette.accent.opacity(0.45))),
                )
            })
            .child(
                h_flex()
                    .w_full()
                    .min_w_0()
                    .items_stretch()
                    .when(effective_depth > 0, |row| {
                        row.children((0..effective_depth).map(|lvl| {
                            let is_innermost = lvl + 1 == effective_depth;
                            div()
                                .w(px(18.))
                                .flex_shrink_0()
                                .flex()
                                .justify_center()
                                .child(div().w(px(1.5)).h_full().bg(if is_innermost {
                                    palette.accent.opacity(0.35)
                                } else {
                                    palette.border.opacity(0.65)
                                }))
                        }))
                    })
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .when(effective_depth == 0, |c| {
                                c.py_5()
                                    .gap_3()
                                    .border_b_1()
                                    .border_color(palette.border.opacity(0.65))
                            })
                            .when(effective_depth > 0, |c| {
                                c.pl_2()
                                    .py_3()
                                    .gap_2()
                                    .border_t_1()
                                    .border_color(palette.border.opacity(0.35))
                            })
                    // 1. 头部：左（静态圆形头像 + 昵称/机型/静态身份徽章 + 仅 @username 可点击），右（回复胶囊与时间同一行 + 独立右对齐 #楼号）
                    .child(
                        h_flex()
                            .w_full()
                            .min_w_0()
                            .items_start()
                            .justify_between()
                            .gap_3()
                            .child(
                                h_flex()
                                    .items_center()
                                    .gap_2p5()
                                    .min_w_0()
                                    .flex_1()
                                    .child(render_round_avatar(
                                        post.avatar_url.as_deref(),
                                        author_display_name,
                                        px(avatar_px),
                                        palette,
                                        None,
                                        false,
                                    ))
                                    .child(
                                        v_flex()
                                            .flex_1()
                                            .min_w_0()
                                            .gap(px(2.))
                                            .child(
                                                h_flex()
                                                    .w_full()
                                                    .min_w_0()
                                                    .items_center()
                                                    .gap_1p5()
                                                    .flex_wrap()
                                                    .child(
                                                        div()
                                                            .min_w_0()
                                                            .max_w(px(180.))
                                                            .truncate()
                                                            .text_size(px(if is_nested_child {
                                                                13.5
                                                            } else {
                                                                15.
                                                            }))
                                                            .font_semibold()
                                                            .text_color(palette.text_primary)
                                                            .child(author_display_name.to_string()),
                                                    )
                                                    .when_some(ios_device_name, |row, dev| {
                                                        let dev_tip = dev.clone();
                                                        row.child(
                                                            h_flex()
                                                                .id(("post-ios-dev", post_id_usize))
                                                                .min_w_0()
                                                                .max_w(px(136.))
                                                                .items_center()
                                                                .gap_1()
                                                                .px_1p5()
                                                                .py(px(1.))
                                                                .rounded(px(4.))
                                                                .bg(palette.surface1)
                                                                .text_size(px(11.))
                                                                .text_color(palette.text_muted)
                                                                .tooltip(build_text_tooltip(dev_tip))
                                                                .child(
                                                                    Icon::new(LucideIcon::Smartphone)
                                                                        .size(px(11.))
                                                                        .flex_shrink_0(),
                                                                )
                                                                .child(
                                                                    div()
                                                                        .min_w_0()
                                                                        .truncate()
                                                                        .child(dev),
                                                                ),
                                                        )
                                                    })
                                                    .when(show_op_badge, |row| {
                                                        row.child(render_post_role_badge(
                                                            ("post-op-badge", post_id_usize),
                                                            "主",
                                                            "本话题题主",
                                                            PostIdentityBadgeKind::TopicOp,
                                                            palette,
                                                        ))
                                                    })
                                                    .when(show_self_badge, |row| {
                                                        row.child(render_post_role_badge(
                                                            ("post-self-badge", post_id_usize),
                                                            "我",
                                                            "当前登录账号",
                                                            PostIdentityBadgeKind::CurrentUser,
                                                            palette,
                                                        ))
                                                    })
                                                    .when(post.admin || post.moderator, |row| {
                                                        row.child(
                                                            div()
                                                                .flex_shrink_0()
                                                                .px_1p5()
                                                                .py(px(1.))
                                                                .rounded(px(4.))
                                                                .bg(palette.accent_soft)
                                                                .text_size(px(11.5))
                                                                .text_color(palette.accent)
                                                                .child(if post.admin {
                                                                    "管理员"
                                                                } else {
                                                                    "版主"
                                                                }),
                                                        )
                                                    })
                                                    .when(post.accepted_answer, |row| {
                                                        row.child(
                                                            div()
                                                                .flex_shrink_0()
                                                                .px_1p5()
                                                                .py(px(1.))
                                                                .rounded(px(4.))
                                                                .bg(palette.success.opacity(0.14))
                                                                .text_size(px(11.5))
                                                                .text_color(palette.success)
                                                                .child("解决方案"),
                                                        )
                                                    })
                                                    .when(is_whisper, |row| {
                                                        row.child(render_post_state_badge(
                                                            ("post-whisper-badge", post_id_usize),
                                                            LucideIcon::EyeOff,
                                                            "悄悄话",
                                                            "悄悄话（仅版主与管理员可见）",
                                                            palette.warning.opacity(0.14),
                                                            palette.warning.opacity(0.35),
                                                            palette.warning,
                                                        ))
                                                    })
                                                    .when(is_user_deleted, |row| {
                                                        row.child(render_post_state_badge(
                                                            ("post-deleted-badge", post_id_usize),
                                                            LucideIcon::Trash,
                                                            "作者已删除",
                                                            "该楼层已被作者删除",
                                                            palette.error.opacity(0.12),
                                                            palette.error.opacity(0.32),
                                                            palette.error,
                                                        ))
                                                    }),
                                            )
                                            .when(!trimmed_username.is_empty(), |col| {
                                                let click_uname = trimmed_username.clone();
                                                let tip_uname = trimmed_username.clone();
                                                let display_uname = trimmed_username.clone();
                                                let weak_prof = weak_profile.clone();
                                                col.child(
                                                    h_flex().w_full().min_w_0().items_center().child(
                                                        div()
                                                            .id(("post-username-link", post_id_usize))
                                                            .min_w_0()
                                                            .max_w_full()
                                                            .truncate()
                                                            .px_1()
                                                            .ml(px(-4.))
                                                            .py(px(0.5))
                                                            .rounded(px(4.))
                                                            .cursor_pointer()
                                                            .text_size(px(12.5))
                                                            .text_color(palette.text_muted)
                                                            .hover(|s| {
                                                                s.bg(palette.surface2.opacity(0.75))
                                                                    .text_color(palette.accent)
                                                            })
                                                            .tooltip(build_text_tooltip(format!(
                                                                "查看 @{tip_uname} 的用户资料"
                                                            )))
                                                            .on_click(move |_, _, cx| {
                                                                let uname = click_uname.clone();
                                                                let _ = weak_prof.update(cx, |view, cx| {
                                                                    view.open_user_card(
                                                                        uname,
                                                                        Some(topic_id),
                                                                        cx,
                                                                    );
                                                                });
                                                            })
                                                            .child(format!("@{display_uname}")),
                                                    ),
                                                )
                                            }),
                                    ),
                            )
                            .child({
                                let post_ver = post.version;
                                let weak_rev = weak_view.clone();
                                v_flex()
                                    .flex_shrink_0()
                                    .max_w(px(248.))
                                    .items_end()
                                    .gap(px(2.))
                                    .child(
                                        h_flex()
                                            .items_center()
                                            .justify_end()
                                            .gap_1p5()
                                            .flex_wrap()
                                            .when(nested.active && nested.direct_children > 0, |row| {
                                                row.child(
                                                    div()
                                                        .id(("post-nested-toggle", post_id_usize))
                                                        .flex_shrink_0()
                                                        .px_1p5()
                                                        .py(px(1.))
                                                        .rounded(px(5.))
                                                        .cursor_pointer()
                                                        .bg(palette.surface2.opacity(0.75))
                                                        .text_size(px(11.))
                                                        .text_color(palette.text_secondary)
                                                        .hover(|s| {
                                                            s.bg(palette.accent_soft)
                                                                .text_color(palette.accent)
                                                        })
                                                        .on_click(move |_, _, cx| {
                                                            let _ = weak_collapse_top.update(
                                                                cx,
                                                                |view, cx| {
                                                                    view.toggle_nested_branch_collapse(
                                                                        post_id, cx,
                                                                    );
                                                                },
                                                            );
                                                        })
                                                        .child(if nested.is_collapsed {
                                                            "展开回复"
                                                        } else {
                                                            "收起回复"
                                                        }),
                                                )
                                            })
                                            .when(post_ver > 1, |row| {
                                                row.child(
                                                    div()
                                                        .id(("post-rev-chip", post_id_usize))
                                                        .flex_shrink_0()
                                                        .px_1p5()
                                                        .py(px(1.))
                                                        .rounded(px(5.))
                                                        .cursor_pointer()
                                                        .bg(palette.surface2.opacity(0.75))
                                                        .text_size(px(11.))
                                                        .text_color(palette.text_muted)
                                                        .hover(|s| {
                                                            s.bg(palette.accent_soft)
                                                                .text_color(palette.accent)
                                                        })
                                                        .tooltip(build_text_tooltip(format!(
                                                            "查看此楼层编辑历史（共 {post_ver} 版）"
                                                        )))
                                                        .on_click(move |_, _, cx| {
                                                            let _ = weak_rev.update(cx, |view, cx| {
                                                                view.open_post_revision_dialog(
                                                                    post_id,
                                                                    post_no,
                                                                    post_ver,
                                                                    cx,
                                                                );
                                                            });
                                                        })
                                                        .child(format!("已编辑 v{post_ver}")),
                                                )
                                            })
                                            .when_some(post.reply_to_post_number, |row, target_no| {
                                                let weak_ref = weak_view.clone();
                                                let reply_avatar = post
                                                    .reply_to_user
                                                    .as_ref()
                                                    .and_then(|u| u.avatar_url.as_deref())
                                                    .or_else(|| {
                                                        reply_fallback.and_then(|(av, _)| av.as_deref())
                                                    });
                                                let reply_name = post
                                                    .reply_to_user
                                                    .as_ref()
                                                    .map(|u| {
                                                        u.name
                                                            .as_deref()
                                                            .map(str::trim)
                                                            .filter(|s| !s.is_empty())
                                                            .unwrap_or(&u.username)
                                                    })
                                                    .or_else(|| {
                                                        reply_fallback.map(|(_, n)| n.as_str())
                                                    })
                                                    .unwrap_or("");
                                                row.child(
                                                    h_flex()
                                                        .id(("post-reply-ref", post_id_usize))
                                                        .min_w_0()
                                                        .max_w(px(116.))
                                                        .flex_shrink_0()
                                                        .items_center()
                                                        .gap_1()
                                                        .px_1p5()
                                                        .py(px(2.))
                                                        .rounded_full()
                                                        .cursor_pointer()
                                                        .bg(palette.accent.opacity(0.08))
                                                        .border_1()
                                                        .border_color(palette.accent.opacity(0.16))
                                                        .hover(|s| {
                                                            s.bg(palette.accent_soft)
                                                                .border_color(palette.accent.opacity(0.35))
                                                        })
                                                        .tooltip(build_text_tooltip(if reply_name.is_empty() {
                                                            format!("查看所回复的 #{target_no} 楼层")
                                                        } else {
                                                            format!("回复 {reply_name} (#{target_no})")
                                                        }))
                                                        .on_click(move |_, _, cx| {
                                                            let _ = weak_ref.update(cx, |view, cx| {
                                                                view.open_quoted_post_preview(
                                                                    target_no, cx,
                                                                );
                                                            });
                                                        })
                                                        .child(
                                                            Icon::new(LucideIcon::Reply)
                                                                .size(px(12.))
                                                                .flex_shrink_0()
                                                                .text_color(palette.accent),
                                                        )
                                                        .when(
                                                            reply_avatar.is_some() || !reply_name.is_empty(),
                                                            |pill| {
                                                                pill.child(render_round_avatar(
                                                                    reply_avatar,
                                                                    if reply_name.is_empty() {
                                                                        "回复"
                                                                    } else {
                                                                        reply_name
                                                                    },
                                                                    px(16.),
                                                                    palette,
                                                                    None,
                                                                    false,
                                                                ))
                                                            },
                                                        )
                                                        .child(
                                                            div()
                                                                .min_w_0()
                                                                .truncate()
                                                                .text_size(px(11.5))
                                                                .font_medium()
                                                                .text_color(palette.accent)
                                                                .child(format!("#{target_no}")),
                                                        ),
                                                )
                                            })
                                            .child(
                                                div()
                                                    .flex_shrink_0()
                                                    .text_size(px(12.5))
                                                    .text_color(palette.text_muted)
                                                    .child(time_label),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .flex_shrink_0()
                                            .text_size(px(12.))
                                            .text_color(palette.text_muted.opacity(0.75))
                                            .child(format!("#{post_no}")),
                                    )
                            }),
                    )
                    // 2. 通透舒适的正文区（支持行内 Emoji、交互富文本块、选中文本右键菜单及原生引用卡片）
                    .child({
                        let weak_ctx = weak_view.clone();
                        let ctx_username = post.username.clone();
                        div()
                            .id(("post-body-wrap", post_id_usize))
                            .w_full()
                            .when(is_whisper, |el| {
                                el.p_2p5()
                                    .rounded(px(8.))
                                    .bg(palette.warning.opacity(0.06))
                                    .border_1()
                                    .border_color(palette.warning.opacity(0.24))
                            })
                            .when(is_user_deleted, |el| el.opacity(0.68))
                            .on_mouse_down(MouseButton::Right, move |ev: &MouseDownEvent, window, cx| {
                                let selected =
                                    gpui_kit::base::TextSelection::selected_text(window, cx);
                                let pos = ev.position;
                                let uname = ctx_username.clone();
                                cx.stop_propagation();
                                let _ = weak_ctx.update(cx, |view, cx| {
                                    view.open_post_context_menu(
                                        post_id, post_no, uname, selected, pos, cx,
                                    );
                                });
                            })
                            .child(self.render_post_content_blocks(
                                "post-body",
                                post,
                                &rendered.content_blocks,
                                &rendered.images,
                                topic_id,
                                body_font_px,
                                pangu_spacing,
                                palette,
                                &weak_view,
                            ))
                    })
                    // 2b. 附图缩略预览条（默认隐藏，仅经三个点更多菜单切换展开）
                    .when(images_expanded && !rendered.images.is_empty(), |post_col| {
                        let all_imgs = rendered.images.clone();
                        let count = all_imgs.len();
                        let weak_hide_imgs = weak_view.clone();
                        post_col.child(
                            v_flex()
                                .gap_1p5()
                                .pt_1()
                                .child(
                                    h_flex()
                                        .items_center()
                                        .justify_between()
                                        .gap_2()
                                        .child(
                                            h_flex()
                                                .items_center()
                                                .gap_1()
                                                .text_size(px(12.))
                                                .text_color(palette.text_muted)
                                                .child(
                                                    Icon::new(LucideIcon::Images).size(px(13.)),
                                                )
                                                .child(format!(
                                                    "附图预览（{count} 张 · 点击可灯箱放大）"
                                                )),
                                        )
                                        .child(
                                            Button::new(("post-hide-imgs", post_id_usize))
                                                .ghost()
                                                .small()
                                                .label("收起")
                                                .on_click(move |_, _, cx| {
                                                    let _ = weak_hide_imgs.update(cx, |view, cx| {
                                                        view.toggle_post_images(post_id, cx);
                                                    });
                                                }),
                                        ),
                                )
                                .child(
                                    h_flex()
                                        .flex_wrap()
                                        .gap_2()
                                        .children(all_imgs.iter().enumerate().map(|(idx, item)| {
                                            let click_imgs = all_imgs.clone();
                                            let weak_lb = weak_view.clone();
                                            div()
                                                .id(("post-img-thumb", post_id_usize * 100 + idx))
                                                .w(px(124.))
                                                .h(px(84.))
                                                .rounded(px(8.))
                                                .overflow_hidden()
                                                .cursor_pointer()
                                                .bg(palette.surface1)
                                                .border_1()
                                                .border_color(palette.border)
                                                .hover(|s| s.border_color(palette.accent))
                                                .on_click(move |_, _, cx| {
                                                    let imgs = click_imgs.clone();
                                                    let _ = weak_lb.update(cx, |view, cx| {
                                                        view.open_lightbox(imgs, idx, cx);
                                                    });
                                                })
                                                .child(
                                                    img(item.src.clone())
                                                        .size_full()
                                                        .object_fit(ObjectFit::Cover),
                                                )
                                        })),
                                ),
                        )
                    })
                    // 2c. 兜底代码块复制条（仅在未拆分原生 Code 块时展示，避免重复）
                    .when(
                        !rendered.code_blocks.is_empty()
                            && !rendered
                                .content_blocks
                                .iter()
                                .any(|b| matches!(b, PostContentBlock::Code(_))),
                        |post_col| {
                        let code_blocks = rendered.code_blocks.clone();
                        post_col.child(Self::render_post_code_copy_bar(
                            post.id,
                            &code_blocks,
                            palette,
                            &weak_view,
                        ))
                    })
                    // 3. 底部操作栏：左（回复计数胶囊 + 汇总表情回应），右（悬停呼出 2×5 的点赞按钮 + 书签 + 回复 + 编辑 + 更多操作）
                    .child({
                        let has_current_reaction = post
                            .current_user_reaction
                            .as_deref()
                            .is_some_and(|s| !s.is_empty());
                        let user_reacted = post.liked || has_current_reaction;
                        let fallback_reactions: Vec<(&str, u32, bool)> =
                            if post.reactions.is_empty() && (post.like_count > 0 || post.liked) {
                                vec![("heart", post.like_count.max(1), post.liked)]
                            } else {
                                Vec::new()
                            };
                        let replies_is_open = expanded_replies.is_some();

                        h_flex()
                            .w_full()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .pt_1()
                            .child(
                                h_flex()
                                    .items_center()
                                    .flex_wrap()
                                    .gap_1p5()
                                    .when(post.reply_count > 0, |row| {
                                        let count = post.reply_count;
                                        row.child(
                                            h_flex()
                                                .id(("post-replies-toggle", post_id_usize))
                                                .items_center()
                                                .gap_1p5()
                                                .px_2p5()
                                                .py(px(3.))
                                                .rounded_full()
                                                .cursor_pointer()
                                                .bg(if replies_is_open {
                                                    palette.accent_soft
                                                } else {
                                                    palette.surface1
                                                })
                                                .border_1()
                                                .border_color(if replies_is_open {
                                                    palette.accent.opacity(0.45)
                                                } else {
                                                    palette.border.opacity(0.6)
                                                })
                                                .text_size(px(12.))
                                                .font_semibold()
                                                .text_color(if replies_is_open {
                                                    palette.accent
                                                } else {
                                                    palette.text_secondary
                                                })
                                                .hover(|s| s.bg(palette.surface2))
                                                .on_click(move |_, _, cx| {
                                                    let _ = weak_replies.update(cx, |view, cx| {
                                                        view.toggle_post_replies(
                                                            post_id, post_no, cx,
                                                        );
                                                    });
                                                })
                                                .child(if replies_loading {
                                                    crate::views::components::render_loading_spinner(
                                                        gpui_kit::SharedString::from(format!(
                                                            "post-replies-loading-{post_id}"
                                                        )),
                                                        px(13.),
                                                        None,
                                                    )
                                                } else {
                                                    Icon::new(LucideIcon::MessageSquare)
                                                        .size(px(13.))
                                                        .into_any_element()
                                                })
                                                .child(format!("{count} 条回复"))
                                                .child(
                                                    Icon::new(if replies_is_open {
                                                        IconName::ChevronUp
                                                    } else {
                                                        IconName::ChevronDown
                                                    })
                                                    .size(px(13.)),
                                                ),
                                        )
                                    })
                                    .children(post.reactions.iter().enumerate().map(|(r_idx, r)| {
                                        let rid = r.id.clone();
                                        let active = post.current_user_reaction.as_deref()
                                            == Some(rid.as_str());
                                        let weak_r = weak_view.clone();
                                        div()
                                            .id(("post-reaction-chip", post_id_usize * 100 + r_idx))
                                            .px_2p5()
                                            .py(px(3.))
                                            .rounded_full()
                                            .cursor_pointer()
                                            .flex()
                                            .items_center()
                                            .gap_1()
                                            .bg(if active {
                                                palette.accent_soft
                                            } else {
                                                palette.surface1
                                            })
                                            .border_1()
                                            .border_color(if active {
                                                palette.accent.opacity(0.45)
                                            } else {
                                                palette.border.opacity(0.55)
                                            })
                                            .text_size(px(12.))
                                            .text_color(if active {
                                                palette.accent
                                            } else {
                                                palette.text_secondary
                                            })
                                            .hover(|s| s.bg(palette.surface2))
                                            .on_click(move |_, _, cx| {
                                                let id_clone = rid.clone();
                                                let _ = weak_r.update(cx, |view, cx| {
                                                    view.toggle_post_reaction(
                                                        post_id, id_clone, cx,
                                                    );
                                                });
                                            })
                                            .child(render_reaction_glyph(
                                                &r.id,
                                                px(15.),
                                                self.site_origin(),
                                            ))
                                            .child(format_compact_count(r.count))
                                    }))
                                    .children(fallback_reactions.into_iter().enumerate().map(
                                        |(idx, (rid, cnt, active))| {
                                            let rid_owned = rid.to_string();
                                            let weak_r = weak_view.clone();
                                            div()
                                                .id((
                                                    "post-reaction-fallback",
                                                    post_id_usize * 10 + idx,
                                                ))
                                                .px_2p5()
                                                .py(px(3.))
                                                .rounded_full()
                                                .cursor_pointer()
                                                .flex()
                                                .items_center()
                                                .gap_1()
                                                .bg(if active {
                                                    palette.accent_soft
                                                } else {
                                                    palette.surface1
                                                })
                                                .border_1()
                                                .border_color(if active {
                                                    palette.accent.opacity(0.45)
                                                } else {
                                                    palette.border.opacity(0.55)
                                                })
                                                .text_size(px(12.))
                                                .text_color(if active {
                                                    palette.accent
                                                } else {
                                                    palette.text_secondary
                                                })
                                                .on_click(move |_, _, cx| {
                                                    let id_clone = rid_owned.clone();
                                                    let _ = weak_r.update(cx, |view, cx| {
                                                        view.toggle_post_reaction(
                                                            post_id, id_clone, cx,
                                                        );
                                                    });
                                                })
                                                .child(render_reaction_glyph(
                                                    rid,
                                                    px(15.),
                                                    self.site_origin(),
                                                ))
                                                .child(format_compact_count(cnt))
                                        },
                                    )),
                            )
                            .child(
                                h_flex()
                                    .items_center()
                                    .gap_1()
                                    .flex_shrink_0()
                                    // 单一点赞/表情触发钮：直接点切换默认爱心（或取消当前回应），鼠标悬停弹出 2×5 悬浮选择框
                                    .child(
                                        div()
                                            .on_children_prepainted(move |bounds, _, _| {
                                                if let Some(b) = bounds.first().copied() {
                                                    bounds_for_paint.borrow_mut().insert(post_id, b);
                                                }
                                            })
                                            .child(
                                                div()
                                                    .id(("post-like-btn", post_id_usize))
                                                    .px_2()
                                                    .py_1()
                                                    .rounded(px(8.))
                                                    .cursor_pointer()
                                                    .tooltip(build_text_tooltip(
                                                        "点赞/喜欢（悬停选择更多表情）",
                                                    ))
                                                    .flex()
                                                    .items_center()
                                                    .justify_center()
                                                    .bg(if user_reacted {
                                                        palette.accent_soft
                                                    } else {
                                                        rgba(0x00000000).into()
                                                    })
                                                    .text_color(if user_reacted {
                                                        palette.accent
                                                    } else {
                                                        palette.text_muted
                                                    })
                                                    .hover(|s| {
                                                        s.bg(palette.surface1)
                                                            .text_color(palette.text_primary)
                                                    })
                                                    .on_hover(move |hovered, _, cx| {
                                                        let btn_bounds = bounds_for_hover
                                                            .borrow()
                                                            .get(&post_id)
                                                            .copied()
                                                            .unwrap_or_default();
                                                        let _ = weak_hover.update(cx, |view, cx| {
                                                            view.on_reaction_btn_hover(
                                                                post_id,
                                                                btn_bounds,
                                                                *hovered,
                                                                cx,
                                                            );
                                                        });
                                                    })
                                                    .on_click(move |_, _, cx| {
                                                        let _ = weak_like.update(cx, |view, cx| {
                                                            view.toggle_post_like(post_id, cx);
                                                        });
                                                    })
                                                    .child(
                                                        match post.current_user_reaction.as_deref()
                                                        {
                                                            Some(rid)
                                                                if rid != "heart"
                                                                    && !rid.is_empty() =>
                                                            {
                                                                render_reaction_glyph(
                                                                    rid,
                                                                    px(15.),
                                                                    self.site_origin(),
                                                                )
                                                            }
                                                            _ => Icon::new(LucideIcon::Heart)
                                                                .size(px(15.))
                                                                .into_any_element(),
                                                        },
                                                    ),
                                            ),
                                    )
                                    .child(Self::render_post_icon_action(
                                        ("post-bookmark-btn", post_id_usize),
                                        Icon::new(LucideIcon::Bookmark).size(px(15.)),
                                        post.bookmarked,
                                        false,
                                        if post.bookmarked {
                                            "取消收藏该楼层"
                                        } else {
                                            "收藏该楼层"
                                        },
                                        palette,
                                        move |_, _, cx| {
                                            let _ = weak_bm.update(cx, |view, cx| {
                                                view.toggle_post_bookmark(post_id, cx);
                                            });
                                        },
                                    ))
                                    .child(Self::render_post_icon_action(
                                        ("post-reply-btn", post_id_usize),
                                        Icon::new(LucideIcon::Reply).size(px(15.)),
                                        false,
                                        !can_reply_in_topic,
                                        if can_reply_in_topic {
                                            "回复该楼层"
                                        } else {
                                            reply_full_reason
                                        },
                                        palette,
                                        move |_, window, cx| {
                                            let uname = reply_author_name.clone();
                                            let _ = weak_reply.update(cx, |view, cx| {
                                                view.open_reply_composer(
                                                    Some(post_no),
                                                    Some(uname),
                                                    window,
                                                    cx,
                                                );
                                            });
                                        },
                                    ))
                                    .when(can_edit_post, |row| {
                                        row.child(Self::render_post_icon_action(
                                            ("post-edit-btn", post_id_usize),
                                            Icon::new(LucideIcon::Pencil).size(px(14.5)),
                                            false,
                                            false,
                                            "编辑该楼层",
                                            palette,
                                            move |_, window, cx| {
                                                let _ = weak_edit.update(cx, |view, cx| {
                                                    view.open_edit_post_composer(
                                                        post_id, post_no, window, cx,
                                                    );
                                                });
                                            },
                                        ))
                                    })
                                    .when(post.can_boost, |row| {
                                        let b_author = boost_author_name.clone();
                                        let wb = weak_boost.clone();
                                        row.child(Self::render_post_icon_action(
                                            ("post-boost-btn", post_id_usize),
                                            Icon::new(LucideIcon::Sparkles).size(px(14.5)),
                                            false,
                                            false,
                                            "发送 Boost 评价气泡",
                                            palette,
                                            move |_, window, cx| {
                                                let author = b_author.clone();
                                                let _ = wb.update(cx, |view, cx| {
                                                    view.open_boost_dialog(
                                                        post_id, post_no, author, window, cx,
                                                    );
                                                });
                                            },
                                        ))
                                    })
                                    .child(
                                        div()
                                            .id(("post-more-btn", post_id_usize))
                                            .px_2()
                                            .py_1()
                                            .rounded(px(8.))
                                            .cursor_pointer()
                                            .tooltip(build_text_tooltip(
                                                "更多操作（复制链接/Markdown/附图/引用/举报）",
                                            ))
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .text_color(palette.text_muted)
                                            .hover(|s| {
                                                s.bg(palette.surface1)
                                                    .text_color(palette.text_primary)
                                            })
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                move |ev: &MouseDownEvent, _, cx| {
                                                    cx.stop_propagation();
                                                    let pos = ev.position;
                                                    let _ = weak_more.update(cx, |view, cx| {
                                                        view.open_post_more_menu(
                                                            post_id, post_no, pos, cx,
                                                        );
                                                    });
                                                },
                                            )
                                            .child(Icon::new(IconName::Ellipsis).size(px(15.))),
                                    ),
                            )
                    })
                    // 3.5 Boost 微反应气泡列表（仅显示头像 + 反应文本，悬停 400ms 弹出用户资料卡片）
                    .when(!post.boosts.is_empty(), |post_col| {
                        let weak_del_base = weak_boost_del.clone();
                        let weak_hover_base = weak_view.clone();
                        let weak_click_base = weak_view.clone();
                        let boost_bounds_base = self.boost_chip_bounds.clone();
                        post_col.child(
                            h_flex()
                                .flex_wrap()
                                .gap_1p5()
                                .pt_0p5()
                                .children(post.boosts.iter().enumerate().map(|(b_idx, boost)| {
                                    let boost_id = boost.id;
                                    let boost_display = boost
                                        .name
                                        .as_deref()
                                        .map(str::trim)
                                        .filter(|s| !s.is_empty())
                                        .unwrap_or(&boost.username)
                                        .to_string();
                                    let text = {
                                        let plain = strip_html_plain_text(&boost.cooked);
                                        if plain.trim().is_empty() {
                                            boost.raw.trim().to_string()
                                        } else {
                                            plain.trim().to_string()
                                        }
                                    };
                                    let boost_uname_hover = boost.username.clone();
                                    let boost_uname_click = boost.username.clone();
                                    let boost_display_hover = boost_display.clone();
                                    let boost_avatar_hover = boost.avatar_url.clone();
                                    let bounds_for_paint = boost_bounds_base.clone();
                                    let bounds_for_hover = boost_bounds_base.clone();
                                    let weak_hover_chip = weak_hover_base.clone();
                                    let weak_click_chip = weak_click_base.clone();
                                    let weak_del = weak_del_base.clone();

                                    div()
                                        .on_children_prepainted(move |bounds, _, _| {
                                            if let Some(b) = bounds.first().copied() {
                                                bounds_for_paint.borrow_mut().insert(boost_id, b);
                                            }
                                        })
                                        .child(
                                            h_flex()
                                                .id((
                                                    "post-boost-chip",
                                                    post_id_usize * 100 + b_idx,
                                                ))
                                                .items_center()
                                                .gap_1p5()
                                                .px_2p5()
                                                .py(px(3.))
                                                .rounded_full()
                                                .cursor_pointer()
                                                .bg(palette.surface1)
                                                .border_1()
                                                .border_color(palette.border.opacity(0.85))
                                                .hover(|s| {
                                                    s.bg(palette.surface2)
                                                        .border_color(palette.border_strong)
                                                })
                                                .on_hover(move |hovered, _, cx| {
                                                    let anchor_bounds = bounds_for_hover
                                                        .borrow()
                                                        .get(&boost_id)
                                                        .copied()
                                                        .unwrap_or_default();
                                                    let uname = boost_uname_hover.clone();
                                                    let disp = boost_display_hover.clone();
                                                    let avatar = boost_avatar_hover.clone();
                                                    let _ = weak_hover_chip.update(cx, |view, cx| {
                                                        view.on_boost_chip_hover(
                                                            boost_id,
                                                            topic_id,
                                                            uname,
                                                            disp,
                                                            avatar,
                                                            anchor_bounds,
                                                            *hovered,
                                                            cx,
                                                        );
                                                    });
                                                })
                                                .on_click(move |_, _, cx| {
                                                    let uname = boost_uname_click.clone();
                                                    let _ = weak_click_chip.update(cx, |view, cx| {
                                                        view.close_boost_hover_card(cx);
                                                        view.open_user_card(
                                                            uname,
                                                            Some(topic_id),
                                                            cx,
                                                        );
                                                    });
                                                })
                                                .child(render_round_avatar(
                                                    boost.avatar_url.as_deref(),
                                                    &boost_display,
                                                    px(16.),
                                                    palette,
                                                    None,
                                                    false,
                                                ))
                                                .child(
                                                    div()
                                                        .text_size(px(12.))
                                                        .text_color(palette.text_primary)
                                                        .child(text),
                                                )
                                                .when(boost.can_delete, |chip| {
                                                    chip.child(
                                                        div()
                                                            .id((
                                                                "post-boost-del",
                                                                post_id_usize * 100 + b_idx,
                                                            ))
                                                            .pl_1()
                                                            .cursor_pointer()
                                                            .tooltip(build_text_tooltip(
                                                                "删除此 Boost",
                                                            ))
                                                            .text_color(palette.text_muted)
                                                            .hover(|s| s.text_color(palette.error))
                                                            .on_mouse_down(
                                                                MouseButton::Left,
                                                                |_, _, cx| cx.stop_propagation(),
                                                            )
                                                            .on_click(move |_, _, cx| {
                                                                cx.stop_propagation();
                                                                let _ = weak_del.update(
                                                                    cx,
                                                                    |view, cx| {
                                                                        view.delete_post_boost(
                                                                            post_id, boost_id, cx,
                                                                        );
                                                                    },
                                                                );
                                                            })
                                                            .child(
                                                                Icon::new(LucideIcon::Trash)
                                                                    .size(px(12.)),
                                                            ),
                                                    )
                                                }),
                                        )
                                })),
                        )
                    })
                    // 4. 展开的回复本楼子回复摘要列表
                    .when_some(expanded_replies, |post_col, replies| {
                        let weak_replies_inner = weak_view.clone();
                        post_col.child(
                            v_flex()
                                .mt_1()
                                .ml_4()
                                .pl_3()
                                .gap_2()
                                .border_l_2()
                                .border_color(palette.accent.opacity(0.35))
                                .children(replies.iter().map(|child_post| {
                                    let child_no = child_post.post_number;
                                    let child_id = child_post.id as usize;
                                    let child_name = child_post
                                        .name
                                        .as_deref()
                                        .map(str::trim)
                                        .filter(|s| !s.is_empty())
                                        .unwrap_or(&child_post.username);
                                    let summary: String = strip_html_plain_text(&child_post.cooked)
                                        .chars()
                                        .take(180)
                                        .collect();
                                    let child_time = format_relative_cn(&child_post.created_at);
                                    let weak_jump = weak_replies_inner.clone();
                                    v_flex()
                                        .id(("post-sub-reply", post_id_usize * 1000 + child_id))
                                        .p_2p5()
                                        .gap_1()
                                        .rounded(px(8.))
                                        .cursor_pointer()
                                        .bg(palette.surface1.opacity(0.75))
                                        .border_1()
                                        .border_color(palette.border.opacity(0.5))
                                        .hover(|s| {
                                            s.bg(palette.surface1)
                                                .border_color(palette.accent.opacity(0.4))
                                        })
                                        .on_click(move |_, _, cx| {
                                            let _ = weak_jump.update(cx, |view, cx| {
                                                view.jump_to_post_number(child_no, cx);
                                            });
                                        })
                                        .child(
                                            h_flex()
                                                .items_center()
                                                .justify_between()
                                                .gap_2()
                                                .child(
                                                    h_flex()
                                                        .items_center()
                                                        .gap_1p5()
                                                        .child(render_round_avatar(
                                                            child_post.avatar_url.as_deref(),
                                                            child_name,
                                                            px(20.),
                                                            palette,
                                                            None,
                                                            false,
                                                        ))
                                                        .child(
                                                            div()
                                                                .text_size(px(12.5))
                                                                .font_semibold()
                                                                .text_color(palette.text_primary)
                                                                .child(child_name.to_string()),
                                                        )
                                                        .child(
                                                            div()
                                                                .text_size(px(11.5))
                                                                .text_color(palette.text_muted)
                                                                .child(format!(
                                                                    "@{}",
                                                                    child_post.username
                                                                )),
                                                        ),
                                                )
                                                .child(
                                                    div()
                                                        .text_size(px(11.5))
                                                        .text_color(palette.text_muted)
                                                        .child(format!("#{child_no} · {child_time}")),
                                                ),
                                        )
                                        .child(
                                            div()
                                                .text_size(px(12.5))
                                                .text_color(palette.text_secondary)
                                                .child(if summary.is_empty() {
                                                    "（点击定位至该楼层查看完整内容）".to_string()
                                                } else {
                                                    summary
                                                }),
                                        )
                                })),
                        )
                    })
                    .when(
                        nested.active && nested.is_collapsed && nested.hidden_descendants > 0,
                        |post_col| {
                            let hidden = nested.hidden_descendants;
                            post_col.child(
                                h_flex().mt_1().child(
                                    h_flex()
                                        .id(("post-nested-collapsed-pill", post_id_usize))
                                        .px_2p5()
                                        .py_1()
                                        .rounded_full()
                                        .cursor_pointer()
                                        .items_center()
                                        .gap_1p5()
                                        .bg(palette.accent_soft)
                                        .border_1()
                                        .border_color(palette.accent.opacity(0.28))
                                        .text_size(px(11.5))
                                        .font_medium()
                                        .text_color(palette.accent)
                                        .hover(|s| s.bg(palette.accent.opacity(0.18)))
                                        .on_click(move |_, _, cx| {
                                            let _ = weak_collapse_pill.update(cx, |view, cx| {
                                                view.toggle_nested_branch_collapse(post_id, cx);
                                            });
                                        })
                                        .child(Icon::new(IconName::ChevronDown).size(px(12.)))
                                        .child(format!("已折叠 {hidden} 条子回复 · 点击展开")),
                                ),
                            )
                        },
                    ),
                ),
            )
    }

    fn render_post_icon_action(
        id: (&'static str, usize),
        icon: Icon,
        active: bool,
        disabled: bool,
        tooltip: &'static str,
        palette: &ClaudePalette,
        on_click: impl Fn(&gpui_kit::ClickEvent, &mut gpui_kit::Window, &mut App) + 'static,
    ) -> impl IntoElement {
        div()
            .id(id)
            .px_2()
            .py_1()
            .rounded(px(8.))
            .tooltip(build_text_tooltip(tooltip))
            .flex()
            .items_center()
            .justify_center()
            .bg(if !disabled && active {
                palette.accent_soft
            } else {
                rgba(0x00000000).into()
            })
            .text_color(if disabled {
                palette.text_muted.opacity(0.42)
            } else if active {
                palette.accent
            } else {
                palette.text_muted
            })
            .when(!disabled, |el| {
                el.cursor_pointer()
                    .hover(|s| s.bg(palette.surface1).text_color(palette.text_primary))
                    .on_click(on_click)
            })
            .child(icon)
    }

    fn render_topic_pending_posts_section(
        &self,
        pending_posts: &[PendingPost],
        palette: &ClaudePalette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let count = pending_posts.len();
        v_flex()
            .id("topic-pending-posts-section")
            .w_full()
            .mt_4()
            .p_4()
            .gap_3()
            .rounded(px(12.))
            .bg(palette.surface1.opacity(0.8))
            .border_1()
            .border_color(palette.warning.opacity(0.35))
            .child(
                h_flex()
                    .w_full()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .flex_wrap()
                    .child(
                        h_flex()
                            .items_center()
                            .gap_2()
                            .child(
                                Icon::new(LucideIcon::Clock)
                                    .size(px(15.))
                                    .text_color(palette.warning),
                            )
                            .child(
                                div()
                                    .text_size(px(14.))
                                    .font_semibold()
                                    .text_color(palette.text_primary)
                                    .child("等待审核的回复"),
                            )
                            .child(
                                div()
                                    .px_2()
                                    .py(px(1.5))
                                    .rounded_full()
                                    .bg(palette.warning.opacity(0.14))
                                    .text_size(px(11.5))
                                    .font_medium()
                                    .text_color(palette.warning)
                                    .child(format!("{count} 条")),
                            ),
                    )
                    .child(
                        div()
                            .text_size(px(12.))
                            .text_color(palette.text_muted)
                            .child("通过审核前仅自己可见，可撤回或撤回重编"),
                    ),
            )
            .child(
                v_flex()
                    .w_full()
                    .gap_2p5()
                    .children(pending_posts.iter().enumerate().map(|(idx, pending)| {
                        let pending_id = pending.id;
                        let reply_target =
                            self.pending_reply_targets.get(&pending_id).copied().flatten();
                        let created_raw = pending
                            .created_at
                            .as_deref()
                            .map(str::trim)
                            .filter(|s| !s.is_empty());
                        let time_rel = created_raw
                            .map(format_relative_cn)
                            .unwrap_or_else(|| "刚刚提交".to_string());
                        let time_abs = created_raw.map(format_local_datetime_cn);
                        let preview = format_pending_post_preview(&pending.raw, 420);
                        let pending_for_edit = pending.clone();
                        let card_id = SharedString::from(format!(
                            "topic-pending-card-{idx}-{pending_id}"
                        ));
                        let withdraw_id = SharedString::from(format!(
                            "topic-pending-withdraw-{idx}-{pending_id}"
                        ));
                        let edit_id = SharedString::from(format!(
                            "topic-pending-withdraw-edit-{idx}-{pending_id}"
                        ));
                        let badge_id = SharedString::from(format!(
                            "topic-pending-badge-{idx}-{pending_id}"
                        ));
                        let time_id = SharedString::from(format!(
                            "topic-pending-time-{idx}-{pending_id}"
                        ));

                        v_flex()
                            .id(card_id)
                            .w_full()
                            .p_3()
                            .gap_2()
                            .rounded(px(10.))
                            .bg(palette.background)
                            .border_1()
                            .border_color(palette.border.opacity(0.85))
                            .child(
                                h_flex()
                                    .w_full()
                                    .items_center()
                                    .justify_between()
                                    .gap_2()
                                    .flex_wrap()
                                    .child(
                                        h_flex()
                                            .items_center()
                                            .gap_1p5()
                                            .child(
                                                h_flex()
                                                    .id(badge_id)
                                                    .items_center()
                                                    .gap_1()
                                                    .px_2()
                                                    .py(px(1.5))
                                                    .rounded_full()
                                                    .bg(palette.warning.opacity(0.14))
                                                    .border_1()
                                                    .border_color(palette.warning.opacity(0.32))
                                                    .text_size(px(11.5))
                                                    .font_medium()
                                                    .text_color(palette.warning)
                                                    .child(
                                                        Icon::new(LucideIcon::Clock)
                                                            .size(px(11.))
                                                            .flex_shrink_0(),
                                                    )
                                                    .child("等待审核"),
                                            )
                                            .when_some(reply_target, |row, target_no| {
                                                row.child(
                                                    div()
                                                        .px_2()
                                                        .py(px(1.5))
                                                        .rounded_full()
                                                        .bg(palette.accent_soft)
                                                        .text_size(px(11.5))
                                                        .font_medium()
                                                        .text_color(palette.accent)
                                                        .child(format!("回复 #{target_no}")),
                                                )
                                            }),
                                    )
                                    .child(
                                        div()
                                            .id(time_id)
                                            .text_size(px(12.))
                                            .text_color(palette.text_muted)
                                            .when_some(time_abs, |el, abs| {
                                                el.tooltip(build_text_tooltip(format!(
                                                    "提交时间：{abs}"
                                                )))
                                            })
                                            .child(time_rel),
                                    ),
                            )
                            .child(
                                div()
                                    .w_full()
                                    .p_2p5()
                                    .rounded(px(8.))
                                    .bg(palette.surface1.opacity(0.65))
                                    .border_1()
                                    .border_color(palette.border.opacity(0.5))
                                    .text_size(px(13.))
                                    .line_height(px(19.))
                                    .text_color(palette.text_primary)
                                    .child(preview),
                            )
                            .child(
                                h_flex()
                                    .w_full()
                                    .items_center()
                                    .justify_end()
                                    .gap_2()
                                    .child(
                                        Button::new(withdraw_id)
                                            .ghost()
                                            .small()
                                            .icon(LucideIcon::Trash)
                                            .label("撤回")
                                            .tooltip("撤回并删除该条待审核回复")
                                            .on_click(cx.listener(move |view, _, _, cx| {
                                                view.withdraw_pending_post(pending_id, cx);
                                            })),
                                    )
                                    .child(
                                        Button::new(edit_id)
                                            .outline()
                                            .small()
                                            .icon(LucideIcon::Pencil)
                                            .label("撤回并重新编辑")
                                            .tooltip("撤回该条待审核回复并将内容恢复到编辑器")
                                            .on_click(cx.listener(move |view, _, window, cx| {
                                                view.request_withdraw_and_edit_pending_post(
                                                    pending_for_edit.clone(),
                                                    window,
                                                    cx,
                                                );
                                            })),
                                    ),
                            )
                    })),
            )
    }

    fn render_detail_footer(
        &self,
        total_stream: usize,
        remaining_count: usize,
        max_offset_y: f32,
        palette: &ClaudePalette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        div().w_full().py_5().flex().justify_center().child(
            if self.loading_more_posts {
                h_flex()
                    .items_center()
                    .gap_2()
                    .text_size(px(13.))
                    .text_color(palette.text_muted)
                    .child(crate::views::components::render_loading_spinner(
                        "detail-loading-more-posts",
                        px(15.),
                        Some(palette.text_muted),
                    ))
                    .child("正在自动加载后续楼层...")
                    .into_any_element()
            } else if self.posts_load_more_failed && remaining_count > 0 {
                h_flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .text_size(px(13.))
                            .text_color(palette.error)
                            .child("自动加载后续楼层失败"),
                    )
                    .child(
                        Button::new("retry-more-posts-btn")
                            .ghost()
                            .small()
                            .icon(IconName::RefreshCw)
                            .label("点击重试")
                            .on_click(cx.listener(|view, _, _, cx| {
                                view.load_more_posts(cx);
                            })),
                    )
                    .into_any_element()
            } else if remaining_count > 0 && max_offset_y <= 1.0 {
                Button::new("fallback-more-posts-btn")
                    .ghost()
                    .small()
                    .icon(IconName::ChevronDown)
                    .label(format!("继续加载剩余 {remaining_count} 楼"))
                    .on_click(cx.listener(|view, _, _, cx| {
                        view.load_more_posts(cx);
                    }))
                    .into_any_element()
            } else if remaining_count == 0 {
                let (has_internal_gap, earlier_remaining) = self
                    .detail
                    .as_ref()
                    .map(|d| (d.has_internal_stream_gap(), d.earlier_remaining_count()))
                    .unwrap_or((false, 0));
                let text = if has_internal_gap {
                    format!("— 已加载至第 {total_stream} 层（中段尚有部分楼层未加载） —")
                } else if earlier_remaining > 0 {
                    format!("— 已加载至第 {total_stream} 层（上方尚有 {earlier_remaining} 层可向上加载） —")
                } else {
                    format!("— 已加载全部 {total_stream} 层 —")
                };
                div()
                    .text_size(px(13.))
                    .text_color(palette.text_muted)
                    .child(text)
                    .into_any_element()
            } else {
                div().into_any_element()
            },
        )
    }

    /// 构建右侧阅读菜单共享模型：用于宽栏/紧凑栏侧边栏与极窄屏临时浮层复用。
    fn build_reading_rail_model(
        &self,
        active: &ActiveTopicDetail,
        scroll_ratio: f32,
        scrolled_y: f32,
        max_offset_y: f32,
        cx: &Context<Self>,
    ) -> ReadingRailPanelModel {
        let total_stream = active
            .data
            .stream_post_ids
            .len()
            .max(active.rendered_posts.len())
            .max(1);
        let loaded_posts = &active.rendered_posts;
        let max_loaded_idx = loaded_posts.len().saturating_sub(1);
        let effective_ratio = self.timeline_scrub_ratio.unwrap_or(scroll_ratio).clamp(0.0, 1.0);
        let scrubbing = self.timeline_scrub_drag;

        let (current_post_no, current_date_label) = if scrubbing {
            let est_idx =
                ((total_stream.saturating_sub(1) as f32) * effective_ratio).round() as usize;
            let pid_post = active
                .data
                .stream_post_ids
                .get(est_idx)
                .and_then(|pid| loaded_posts.iter().find(|rp| rp.post.id == *pid));
            let post_no = pid_post
                .map(|rp| rp.post.post_number)
                .unwrap_or((est_idx + 1) as u32);
            let date_label = pid_post
                .map(|rp| format_relative_cn(&rp.post.created_at))
                .unwrap_or_else(|| "松手跳转".to_string());
            (post_no, date_label)
        } else {
            let post_no = {
                let snap = self.rendered_post_layout.borrow();
                infer_current_post_number_from_snapshot(
                    loaded_posts,
                    &snap,
                    active.data.id,
                    scrolled_y,
                    max_offset_y,
                )
            }
            .unwrap_or_else(|| {
                let est_idx = ((max_loaded_idx as f32) * effective_ratio).round() as usize;
                loaded_posts
                    .get(est_idx.min(max_loaded_idx))
                    .map(|rp| rp.post.post_number)
                    .unwrap_or(1)
            });
            let current_post = loaded_posts
                .iter()
                .find(|rp| rp.post.post_number == post_no)
                .or_else(|| loaded_posts.first());
            let date_label = current_post
                .map(|rp| format_relative_cn(&rp.post.created_at))
                .unwrap_or_else(|| "今天".to_string());
            (post_no, date_label)
        };

        let top_date_label = resolve_rail_top_date_label(&active.data.created_at, loaded_posts);
        let bottom_date_label = if !active.data.last_posted_at.trim().is_empty() {
            format_relative_cn(&active.data.last_posted_at)
        } else {
            loaded_posts
                .last()
                .map(|rp| format_relative_cn(&rp.post.created_at))
                .unwrap_or_else(|| "最新".to_string())
        };

        let toc_items: Vec<TocEntryItem> = active
            .rendered_posts
            .iter()
            .flat_map(|rp| {
                let post_id = rp.post.id;
                let post_number = rp.post.post_number;
                rp.toc_entries
                    .iter()
                    .enumerate()
                    .map(move |(toc_idx, entry)| TocEntryItem {
                        post_id,
                        toc_idx,
                        post_number,
                        level: entry.level,
                        title: entry.title.clone(),
                    })
            })
            .collect();

        let topic_id = active.data.id;
        let topic_title = active.data.title.clone();
        let topic_slug = active.data.slug.clone();
        let topic_web_url = format!("{}/t/{}/{}", self.site_origin(), topic_slug, topic_id);
        let read_later_active = self.local_state.has_read_later(topic_id);
        let ai_session_loading = self
            .ai_assistant_overlay
            .sessions
            .get(&topic_id)
            .is_some_and(|s| s.loading);
        let (notif_label, notif_active) = match active.data.notification_level {
            0 => ("免打扰", false),
            2 => ("追踪中", true),
            3 => ("特别关注", true),
            _ => ("常规提醒", false),
        };

        let op_username_known = resolve_topic_op_username(
            &active.data,
            &active.rendered_posts,
            &self.topics,
        )
        .is_some();

        let (can_create_post, reply_deny_reason) = self.can_create_post_in_active_topic();
        let (_, reply_short_label, _) = resolve_topic_reply_gate(&active.data);

        ReadingRailPanelModel {
            topic_id,
            topic_title,
            topic_slug,
            topic_web_url,
            total_stream,
            current_post_no,
            current_date_label,
            top_date_label,
            bottom_date_label,
            effective_ratio,
            scrubbing,
            toc_items,
            rail_toc_tab: self.rail_toc_tab,
            only_op_filter: self.only_op_filter,
            op_username_known,
            nested_view_enabled: self.nested_view_enabled,
            focus_reading_mode: self.focus_reading_mode,
            bookmarked: active.data.bookmarked,
            read_later_active,
            detail_loading: self.detail_loading,
            ai_session_loading,
            ai_drawer_open: self.ai_assistant_overlay.open,
            notif_label,
            notif_active,
            can_create_post,
            reply_short_label,
            reply_deny_reason,
            jump_floor_input: self.jump_floor_input.clone(),
            timeline_track_bounds: self.timeline_track_bounds.clone(),
            weak_view: cx.weak_entity(),
        }
    }

    fn render_post_code_copy_bar(
        post_id: u64,
        blocks: &[CodeBlock],
        palette: &ClaudePalette,
        weak_view: &WeakEntity<Self>,
    ) -> impl IntoElement {
        let post_id_usize = post_id as usize;
        h_flex()
            .flex_wrap()
            .items_center()
            .gap_1p5()
            .pt_1()
            .children(blocks.iter().enumerate().map(|(idx, blk)| {
                let code = blk.code.clone();
                let lang = blk.language.clone();
                let label = match &blk.language {
                    Some(l) if !l.is_empty() => format!("复制代码 #{} ({l})", idx + 1),
                    _ => format!("复制代码 #{}", idx + 1),
                };
                let weak_copy = weak_view.clone();
                h_flex()
                    .id(("post-copy-code", post_id_usize * 100 + idx))
                    .px_2p5()
                    .py(px(3.))
                    .rounded(px(7.))
                    .cursor_pointer()
                    .items_center()
                    .gap_1()
                    .bg(palette.surface1)
                    .border_1()
                    .border_color(palette.border)
                    .text_size(px(12.))
                    .text_color(palette.text_secondary)
                    .hover(|s| s.border_color(palette.accent).text_color(palette.accent))
                    .on_click(move |_, _, cx| {
                        let c = code.clone();
                        let l = lang.clone();
                        let _ = weak_copy.update(cx, |view, cx| {
                            view.copy_code_block(c, l, idx, cx);
                        });
                    })
                    .child(Icon::new(LucideIcon::Copy).size(px(12.)))
                    .child(label)
            }))
    }

    /// 按结构化内容块渲染楼层正文：普通 HTML 段落、原生引用卡片、`<details>` 折叠块、`.spoiler` 防剧透与行内 Poll 投票。
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn render_post_content_blocks(
        &self,
        scope_prefix: &'static str,
        post: &TopicPost,
        blocks: &[PostContentBlock],
        post_images: &[PostImage],
        current_topic_id: u64,
        body_font_px: f32,
        pangu_spacing: bool,
        palette: &ClaudePalette,
        weak_view: &WeakEntity<Self>,
    ) -> AnyElement {
        if blocks.is_empty() {
            return div().into_any_element();
        }
        let post_id_usize = post.id as usize;

        v_flex()
            .w_full()
            .gap_2()
            .children(blocks.iter().enumerate().map(|(block_idx, block)| match block {
                PostContentBlock::Html(raw_html) => {
                    let display_html: SharedString = if pangu_spacing {
                        apply_pangu_spacing_html(raw_html).into()
                    } else {
                        raw_html.clone().into()
                    };
                    let elem_idx =
                        post_id_usize * 200 + block_idx * 2 + usize::from(pangu_spacing);
                    let imgs = post_images.to_vec();
                    let weak = weak_view.clone();
                    style_rich_text_view(
                        TextView::html((scope_prefix, elem_idx), display_html),
                        palette,
                        false,
                    )
                    .w_full()
                    .text_size(px(body_font_px))
                    .line_height(px(body_font_px * 1.65))
                    .selectable(true)
                    .on_link_click(move |url, event, _window, cx| {
                        let mode = classify_post_link_click(event);
                        tracing::debug!(current_topic_id, url = %url, ?mode, "点击楼层正文链接");
                        Self::handle_post_link_click_with_images_and_mode(
                            url.as_ref(),
                            &imgs,
                            &weak,
                            mode,
                            cx,
                        );
                    })
                    .into_any_element()
                }
                PostContentBlock::QuoteCard(quote) => Self::render_quote_card_block(
                    scope_prefix,
                    post_id_usize,
                    block_idx,
                    quote,
                    post_images,
                    current_topic_id,
                    body_font_px,
                    pangu_spacing,
                    self.site_origin(),
                    palette,
                    weak_view,
                ),
                PostContentBlock::Details(details) => self.render_details_block(
                    scope_prefix,
                    post.id,
                    block_idx,
                    details,
                    post_images,
                    current_topic_id,
                    body_font_px,
                    pangu_spacing,
                    palette,
                    weak_view,
                ),
                PostContentBlock::Spoiler(spoiler) => self.render_spoiler_block(
                    scope_prefix,
                    post.id,
                    block_idx,
                    spoiler,
                    post_images,
                    body_font_px,
                    pangu_spacing,
                    palette,
                    weak_view,
                ),
                PostContentBlock::Poll(poll_block) => {
                    self.render_poll_block(scope_prefix, post, block_idx, poll_block, palette, weak_view)
                }
                PostContentBlock::Code(code_blk) => self.render_code_block(
                    scope_prefix,
                    post.id,
                    block_idx,
                    code_blk,
                    palette,
                    weak_view,
                ),
                PostContentBlock::Mermaid(mermaid_blk) => Self::render_mermaid_block(
                    scope_prefix,
                    post_id_usize,
                    block_idx,
                    mermaid_blk,
                    palette,
                    weak_view,
                ),
                PostContentBlock::Math(math_blk) => Self::render_math_block(
                    scope_prefix,
                    post_id_usize,
                    block_idx,
                    math_blk,
                    palette,
                    weak_view,
                ),
                PostContentBlock::Media(media_blk) => Self::render_media_block(
                    scope_prefix,
                    post_id_usize,
                    block_idx,
                    media_blk,
                    palette,
                    weak_view,
                ),
            }))
            .into_any_element()
    }

    fn content_scope_offset(scope_prefix: &str) -> usize {
        if scope_prefix.starts_with("quoted") || scope_prefix.starts_with('q') {
            10_000_000
        } else {
            0
        }
    }

    fn render_code_block(
        &self,
        scope_prefix: &'static str,
        post_id: u64,
        block_idx: usize,
        code_blk: &CodeBlock,
        palette: &ClaudePalette,
        weak_view: &WeakEntity<Self>,
    ) -> AnyElement {
        let lang_label = code_blk
            .language
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("text");
        let fence = if code_blk.code.contains("```") {
            "````"
        } else {
            "```"
        };
        let fenced_md = format!("{fence}{lang_label}\n{}\n{fence}", code_blk.code);
        let post_id_usize = post_id as usize;
        let is_quoted_scope = scope_prefix.starts_with("quoted") || scope_prefix.starts_with('q');
        let is_expanded = self.is_code_block_expanded(is_quoted_scope, post_id, block_idx);
        let line_count = code_block_line_count(&code_blk.code);
        let may_overflow = code_block_may_overflow_max_height(&code_blk.code);
        let show_expand_toggle = is_expanded || may_overflow;
        let uid = Self::content_scope_offset(scope_prefix) + post_id_usize * 200 + block_idx;

        let code_copy = code_blk.code.clone();
        let lang_copy = code_blk.language.clone();
        let weak_copy = weak_view.clone();

        v_flex()
            .w_full()
            .rounded(px(8.))
            .bg(palette.surface1)
            .border_1()
            .border_color(palette.border)
            .overflow_hidden()
            .child(
                h_flex()
                    .px_3()
                    .py_1p5()
                    .items_center()
                    .justify_between()
                    .border_b_1()
                    .border_color(palette.border.opacity(0.65))
                    .bg(palette.surface2.opacity(0.5))
                    .child(
                        h_flex()
                            .items_center()
                            .gap_1p5()
                            .child(
                                Icon::new(LucideIcon::Code)
                                    .size(px(13.))
                                    .text_color(palette.accent),
                            )
                            .child(
                                div()
                                    .text_size(px(12.))
                                    .font_semibold()
                                    .text_color(palette.text_secondary)
                                    .child(lang_label.to_string()),
                            )
                            .when(show_expand_toggle && line_count > 0, |row| {
                                row.child(
                                    div()
                                        .text_size(px(11.5))
                                        .text_color(palette.text_muted)
                                        .child(format!("· {line_count} 行")),
                                )
                            }),
                    )
                    .child(
                        h_flex()
                            .items_center()
                            .gap_1()
                            .when(show_expand_toggle, |actions| {
                                let weak_toggle = weak_view.clone();
                                actions.child(
                                    Button::new(("post-code-expand", uid))
                                        .ghost()
                                        .small()
                                        .icon(if is_expanded {
                                            IconName::ChevronUp
                                        } else {
                                            IconName::ChevronDown
                                        })
                                        .label(if is_expanded { "收起" } else { "展开全文" })
                                        .tooltip(if is_expanded {
                                            "恢复 400px 默认高度上限并启用内部滚动"
                                        } else {
                                            "取消 400px 高度上限，完整展开代码"
                                        })
                                        .on_click(move |_, _, cx| {
                                            let _ = weak_toggle.update(cx, |view, cx| {
                                                view.toggle_code_block_expanded(
                                                    is_quoted_scope,
                                                    post_id,
                                                    block_idx,
                                                    cx,
                                                );
                                            });
                                        }),
                                )
                            })
                            .child(
                                Button::new(("post-code-copy", uid))
                                    .ghost()
                                    .small()
                                    .icon(LucideIcon::Copy)
                                    .label("复制代码")
                                    .tooltip("复制完整代码片段到剪贴板")
                                    .on_click(move |_, _, cx| {
                                        let c = code_copy.clone();
                                        let l = lang_copy.clone();
                                        let _ = weak_copy.update(cx, |view, cx| {
                                            view.copy_code_block(c, l, block_idx, cx);
                                        });
                                    }),
                            ),
                    ),
            )
            .child(
                div().p_2().child(
                    style_rich_text_view_with_code_max_height(
                        TextView::markdown(("post-code-tv", uid), fenced_md),
                        palette,
                        true,
                        (!is_expanded).then_some(px(CODE_BLOCK_MAX_HEIGHT_PX)),
                    )
                    .w_full()
                    .text_size(px(13.5))
                    .selectable(true),
                ),
            )
            .when(is_expanded, |col| {
                let weak_collapse_bottom = weak_view.clone();
                let bottom_label = if line_count > 0 {
                    format!("收起代码（{line_count} 行）")
                } else {
                    "收起代码".to_string()
                };
                col.child(
                    h_flex()
                        .w_full()
                        .px_3()
                        .py_1()
                        .justify_center()
                        .border_t_1()
                        .border_color(palette.border.opacity(0.65))
                        .bg(palette.surface2.opacity(0.35))
                        .child(
                            Button::new(("post-code-collapse-bottom", uid))
                                .ghost()
                                .small()
                                .icon(IconName::ChevronUp)
                                .label(bottom_label)
                                .tooltip("恢复 400px 默认高度上限并启用内部滚动")
                                .on_click(move |_, _, cx| {
                                    let _ = weak_collapse_bottom.update(cx, |view, cx| {
                                        view.toggle_code_block_expanded(
                                            is_quoted_scope,
                                            post_id,
                                            block_idx,
                                            cx,
                                        );
                                    });
                                }),
                        ),
                )
            })
            .into_any_element()
    }

    fn render_mermaid_block(
        scope_prefix: &'static str,
        post_id_usize: usize,
        block_idx: usize,
        mermaid_blk: &MermaidBlock,
        palette: &ClaudePalette,
        weak_view: &WeakEntity<Self>,
    ) -> AnyElement {
        let uid = Self::content_scope_offset(scope_prefix) + post_id_usize * 200 + block_idx;
        let diagram_type = if mermaid_blk.diagram_type.trim().is_empty() {
            "diagram"
        } else {
            mermaid_blk.diagram_type.trim()
        };
        let preview_lines: String = mermaid_blk
            .source
            .lines()
            .take(12)
            .collect::<Vec<_>>()
            .join("\n");
        let copy_src = mermaid_blk.source.clone();
        let view_src = mermaid_blk.source.clone();
        let view_type = diagram_type.to_string();
        let palette_dark = palette.dark;
        let weak_copy = weak_view.clone();
        let weak_open = weak_view.clone();

        v_flex()
            .w_full()
            .rounded(px(8.))
            .bg(palette.surface1)
            .border_1()
            .border_color(palette.border)
            .overflow_hidden()
            .child(
                h_flex()
                    .px_3()
                    .py_1p5()
                    .items_center()
                    .justify_between()
                    .border_b_1()
                    .border_color(palette.border.opacity(0.65))
                    .child(
                        h_flex()
                            .items_center()
                            .gap_1p5()
                            .child(Icon::new(LucideIcon::Layers).size(px(13.)).text_color(palette.accent))
                            .child(
                                div()
                                    .text_size(px(12.))
                                    .font_semibold()
                                    .text_color(palette.text_secondary)
                                    .child(format!("Mermaid 图表 · {diagram_type}")),
                            ),
                    )
                    .child(
                        h_flex()
                            .gap_1()
                            .child(
                                Button::new(("post-mermaid-copy", uid))
                                    .ghost()
                                    .small()
                                    .icon(LucideIcon::Copy)
                                    .label("复制源码")
                                    .tooltip("复制 Mermaid 源码到剪贴板")
                                    .on_click(move |_, _, cx| {
                                        let src = copy_src.clone();
                                        let _ = weak_copy.update(cx, |view, cx| {
                                            cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string(src));
                                            view.show_notice("已复制 Mermaid 图表源码", cx);
                                        });
                                    }),
                            )
                            .child(
                                Button::new(("post-mermaid-render", uid))
                                    .primary()
                                    .small()
                                    .icon(LucideIcon::Sparkles)
                                    .label("WebView2 渲染图表")
                                    .tooltip("在独立交互预览窗口中使用 Mermaid.js 渲染 SVG 图表")
                                    .on_click(move |_, _, cx| {
                                        let html = build_mermaid_viewer_html(&view_type, &view_src, palette_dark);
                                        let title = format!("Mermaid 图表预览 · {view_type}");
                                        let _ = weak_open.update(cx, |view, cx| {
                                            view.open_html_viewer_window(title, html, cx);
                                        });
                                    }),
                            ),
                    ),
            )
            .child(
                div()
                    .p_3()
                    .font_family("Cascadia Mono")
                    .text_size(px(12.5))
                    .text_color(palette.text_secondary)
                    .child(preview_lines),
            )
            .into_any_element()
    }

    fn render_math_block(
        scope_prefix: &'static str,
        post_id_usize: usize,
        block_idx: usize,
        math_blk: &MathBlock,
        palette: &ClaudePalette,
        weak_view: &WeakEntity<Self>,
    ) -> AnyElement {
        let uid = Self::content_scope_offset(scope_prefix) + post_id_usize * 200 + block_idx;
        let copy_tex = math_blk.latex.clone();
        let view_tex = math_blk.latex.clone();
        let view_uni = math_blk.unicode_preview.clone();
        let palette_dark = palette.dark;
        let weak_copy = weak_view.clone();
        let weak_open = weak_view.clone();

        v_flex()
            .w_full()
            .rounded(px(8.))
            .bg(palette.surface1)
            .border_1()
            .border_color(palette.border)
            .overflow_hidden()
            .child(
                h_flex()
                    .px_3()
                    .py_1p5()
                    .items_center()
                    .justify_between()
                    .border_b_1()
                    .border_color(palette.border.opacity(0.65))
                    .child(
                        h_flex()
                            .items_center()
                            .gap_1p5()
                            .child(Icon::new(LucideIcon::BookOpen).size(px(13.)).text_color(palette.accent))
                            .child(
                                div()
                                    .text_size(px(12.))
                                    .font_semibold()
                                    .text_color(palette.text_secondary)
                                    .child("LaTeX 数学公式"),
                            ),
                    )
                    .child(
                        h_flex()
                            .gap_1()
                            .child(
                                Button::new(("post-math-copy", uid))
                                    .ghost()
                                    .small()
                                    .icon(LucideIcon::Copy)
                                    .label("复制 LaTeX")
                                    .tooltip("复制原始 LaTeX 公式源码")
                                    .on_click(move |_, _, cx| {
                                        let tex = copy_tex.clone();
                                        let _ = weak_copy.update(cx, |view, cx| {
                                            cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string(tex));
                                            view.show_notice("已复制 LaTeX 公式源码", cx);
                                        });
                                    }),
                            )
                            .child(
                                Button::new(("post-math-katex", uid))
                                    .ghost()
                                    .small()
                                    .icon(LucideIcon::Sparkles)
                                    .label("KaTeX 渲染")
                                    .tooltip("在独立窗口中使用 KaTeX 渲染高清数学排版")
                                    .on_click(move |_, _, cx| {
                                        let html = build_latex_viewer_html(&view_tex, &view_uni, palette_dark);
                                        let _ = weak_open.update(cx, |view, cx| {
                                            view.open_html_viewer_window("LaTeX 公式预览".to_string(), html, cx);
                                        });
                                    }),
                            ),
                    ),
            )
            .child(
                div()
                    .px_4()
                    .py_3()
                    .text_size(px(15.5))
                    .font_semibold()
                    .text_color(palette.text_primary)
                    .child(math_blk.unicode_preview.clone()),
            )
            .into_any_element()
    }

    fn render_media_block(
        scope_prefix: &'static str,
        post_id_usize: usize,
        block_idx: usize,
        media_blk: &MediaBlock,
        palette: &ClaudePalette,
        weak_view: &WeakEntity<Self>,
    ) -> AnyElement {
        let uid = Self::content_scope_offset(scope_prefix) + post_id_usize * 200 + block_idx;
        let (icon, kind_label, is_playable, is_video) = match media_blk.kind {
            MediaBlockKind::Video => (LucideIcon::Film, "视频媒体", true, true),
            MediaBlockKind::Audio => (LucideIcon::Music, "音频媒体", true, false),
            MediaBlockKind::Attachment => (LucideIcon::Paperclip, "附件文件", false, false),
        };
        let title_display = if media_blk.title.trim().is_empty() {
            kind_label.to_string()
        } else {
            media_blk.title.clone()
        };
        let sub_desc = match &media_blk.size_label {
            Some(sz) if !sz.trim().is_empty() => format!("{kind_label} · {sz}"),
            _ => kind_label.to_string(),
        };

        let url_play = media_blk.url.clone();
        let title_play = title_display.clone();
        let poster_play = media_blk.poster_url.clone();
        let palette_dark = palette.dark;

        let url_dl = media_blk.url.clone();
        let name_dl = if media_blk.title.trim().is_empty() {
            None
        } else {
            Some(media_blk.title.clone())
        };
        let url_ext = media_blk.url.clone();
        let title_ext = title_display.clone();
        let url_copy = media_blk.url.clone();

        let weak_play = weak_view.clone();
        let weak_dl = weak_view.clone();
        let weak_ext = weak_view.clone();
        let weak_copy = weak_view.clone();

        h_flex()
            .w_full()
            .p_3()
            .items_center()
            .justify_between()
            .gap_3()
            .rounded(px(8.))
            .bg(palette.surface1)
            .border_1()
            .border_color(palette.border)
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .items_center()
                    .gap_2p5()
                    .child(
                        div()
                            .w(px(34.))
                            .h(px(34.))
                            .rounded(px(8.))
                            .bg(palette.accent_soft)
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(Icon::new(icon).size(px(16.)).text_color(palette.accent)),
                    )
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .truncate()
                                    .text_size(px(13.5))
                                    .font_semibold()
                                    .text_color(palette.text_primary)
                                    .child(title_display),
                            )
                            .child(
                                div()
                                    .truncate()
                                    .text_size(px(12.))
                                    .text_color(palette.text_muted)
                                    .child(sub_desc),
                            ),
                    ),
            )
            .child(
                h_flex()
                    .flex_shrink_0()
                    .gap_1p5()
                    .when(is_playable, |row| {
                        let u = url_play.clone();
                        let t = title_play.clone();
                        let p = poster_play.clone();
                        let wp = weak_play.clone();
                        row.child(
                            Button::new(("post-media-play", uid))
                                .primary()
                                .small()
                                .icon(LucideIcon::Eye)
                                .label("内置播放")
                                .tooltip("使用 WebView2 内置 HTML5 播放器打开")
                                .on_click(move |_, _, cx| {
                                    let html = build_media_player_html(
                                        &u,
                                        &t,
                                        is_video,
                                        p.as_deref(),
                                        palette_dark,
                                    );
                                    let _ = wp.update(cx, |view, cx| {
                                        view.open_html_viewer_window(t.clone(), html, cx);
                                    });
                                }),
                        )
                    })
                    .child(
                        Button::new(("post-media-dl", uid))
                            .ghost()
                            .small()
                            .icon(LucideIcon::Download)
                            .label(if is_playable { "下载" } else { "下载附件" })
                            .tooltip("加入桌面端下载管理器")
                            .on_click(move |_, _, cx| {
                                let u = url_dl.clone();
                                let n = name_dl.clone();
                                let _ = weak_dl.update(cx, |view, cx| {
                                    view.start_file_download(u, n, cx);
                                });
                            }),
                    )
                    .child(if is_playable {
                        Button::new(("post-media-open", uid))
                            .ghost()
                            .small()
                            .icon(LucideIcon::Globe)
                            .tooltip("在浏览器中打开原媒体链接")
                            .on_click(move |_, _, cx| {
                                let u = url_ext.clone();
                                let t = title_ext.clone();
                                let _ = weak_ext.update(cx, |view, cx| {
                                    view.open_external_link(&u, t, cx);
                                });
                            })
                    } else {
                        Button::new(("post-media-copy", uid))
                            .ghost()
                            .small()
                            .icon(LucideIcon::Copy)
                            .tooltip("复制附件下载地址")
                            .on_click(move |_, _, cx| {
                                let u = url_copy.clone();
                                let _ = weak_copy.update(cx, |view, cx| {
                                    cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string(u));
                                    view.show_notice("已复制附件下载链接", cx);
                                });
                            })
                    }),
            )
            .into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    fn render_details_block(
        &self,
        scope_prefix: &'static str,
        post_id: u64,
        block_idx: usize,
        details: &DetailsBlock,
        post_images: &[PostImage],
        _current_topic_id: u64,
        body_font_px: f32,
        pangu_spacing: bool,
        palette: &ClaudePalette,
        weak_view: &WeakEntity<Self>,
    ) -> AnyElement {
        let post_id_usize = post_id as usize;
        let is_open = self.is_details_block_open(post_id, block_idx, details.default_open);
        let raw_summary = if details.summary.trim().is_empty() {
            "详细信息"
        } else {
            details.summary.trim()
        };
        let summary_text = if pangu_spacing {
            apply_pangu_spacing(raw_summary)
        } else {
            raw_summary.to_string()
        };
        let weak_toggle = weak_view.clone();
        let hdr_id = format!("{scope_prefix}-details-hdr");

        v_flex()
            .w_full()
            .my_1()
            .rounded(px(8.))
            .border_1()
            .border_color(palette.border)
            .bg(palette.surface1.opacity(0.65))
            .overflow_hidden()
            .child(
                h_flex()
                    .id((SharedString::from(hdr_id), post_id_usize * 100 + block_idx))
                    .w_full()
                    .px_3()
                    .py_2()
                    .items_center()
                    .gap_2()
                    .cursor_pointer()
                    .hover(|s| s.bg(palette.surface2.opacity(0.6)))
                    .on_click(move |_, _, cx| {
                        let _ = weak_toggle.update(cx, |view, cx| {
                            view.toggle_details_block(post_id, block_idx, cx);
                        });
                    })
                    .child(
                        Icon::new(if is_open {
                            IconName::ChevronDown
                        } else {
                            IconName::ChevronRight
                        })
                        .size(px(14.))
                        .text_color(palette.accent),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(px((body_font_px * 0.92).max(13.)))
                            .font_medium()
                            .text_color(palette.text_primary)
                            .child(summary_text),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_size(px(11.5))
                            .text_color(palette.text_muted)
                            .child(if is_open { "点击收起" } else { "点击展开" }),
                    ),
            )
            .when(is_open && !details.body_html.trim().is_empty(), |box_el| {
                let display_html: SharedString = if pangu_spacing {
                    apply_pangu_spacing_html(&details.body_html).into()
                } else {
                    details.body_html.clone().into()
                };
                let elem_idx =
                    post_id_usize * 300 + block_idx * 2 + usize::from(pangu_spacing);
                let imgs = post_images.to_vec();
                let weak = weak_view.clone();
                let body_id = format!("{scope_prefix}-details-body");
                let font_px = (body_font_px * 0.94).max(13.);
                box_el.child(
                    div()
                        .w_full()
                        .px_3()
                        .pb_2p5()
                        .pt_1p5()
                        .border_t_1()
                        .border_color(palette.border.opacity(0.55))
                        .child(
                            style_rich_text_view(
                                TextView::html((SharedString::from(body_id), elem_idx), display_html),
                                palette,
                                true,
                            )
                            .w_full()
                            .text_size(px(font_px))
                            .line_height(px((font_px * 1.55).max(20.)))
                            .selectable(true)
                            .on_link_click(move |url, event, _window, cx| {
                                let mode = classify_post_link_click(event);
                                Self::handle_post_link_click_with_images_and_mode(
                                    url.as_ref(),
                                    &imgs,
                                    &weak,
                                    mode,
                                    cx,
                                );
                            }),
                        ),
                )
            })
            .into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    fn render_spoiler_block(
        &self,
        scope_prefix: &'static str,
        post_id: u64,
        block_idx: usize,
        spoiler: &SpoilerBlock,
        post_images: &[PostImage],
        body_font_px: f32,
        pangu_spacing: bool,
        palette: &ClaudePalette,
        weak_view: &WeakEntity<Self>,
    ) -> AnyElement {
        let post_id_usize = post_id as usize;
        let revealed = self.revealed_spoiler_blocks.contains(&(post_id, block_idx));
        let weak_toggle = weak_view.clone();

        if !revealed {
            let cover_id = format!("{scope_prefix}-spoiler-cover");
            return h_flex()
                .id((SharedString::from(cover_id), post_id_usize * 100 + block_idx))
                .w_full()
                .my_1()
                .px_3p5()
                .py_3()
                .rounded(px(8.))
                .border_1()
                .border_color(palette.border_strong.opacity(0.8))
                .bg(palette.surface2.opacity(0.85))
                .items_center()
                .justify_between()
                .gap_2()
                .cursor_pointer()
                .hover(|s| s.bg(palette.surface2).border_color(palette.accent.opacity(0.6)))
                .on_click(move |_, _, cx| {
                    let _ = weak_toggle.update(cx, |view, cx| {
                        view.toggle_spoiler_block(post_id, block_idx, cx);
                    });
                })
                .child(
                    h_flex()
                        .items_center()
                        .gap_2()
                        .child(
                            Icon::new(LucideIcon::EyeOff)
                                .size(px(14.))
                                .text_color(palette.text_muted),
                        )
                        .child(
                            div()
                                .text_size(px(13.))
                                .font_medium()
                                .text_color(palette.text_secondary)
                                .child("包含剧透或折叠保护内容"),
                        ),
                )
                .child(
                    div()
                        .px_2()
                        .py(px(2.))
                        .rounded(px(5.))
                        .bg(palette.background.opacity(0.75))
                        .text_size(px(11.5))
                        .text_color(palette.accent)
                        .child("点击揭晓"),
                )
                .into_any_element();
        }

        let display_html: SharedString = if pangu_spacing {
            apply_pangu_spacing_html(&spoiler.body_html).into()
        } else {
            spoiler.body_html.clone().into()
        };
        let elem_idx = post_id_usize * 400 + block_idx * 2 + usize::from(pangu_spacing);
        let imgs = post_images.to_vec();
        let weak_link = weak_view.clone();
        let body_id = format!("{scope_prefix}-spoiler-body");
        let hide_id = format!("{scope_prefix}-spoiler-hide");
        let font_px = (body_font_px * 0.96).max(13.);

        v_flex()
            .w_full()
            .my_1()
            .px_3()
            .py_2p5()
            .gap_1p5()
            .rounded(px(8.))
            .border_1()
            .border_color(palette.accent.opacity(0.35))
            .bg(palette.surface1)
            .child(
                h_flex()
                    .w_full()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        h_flex()
                            .items_center()
                            .gap_1()
                            .text_size(px(11.5))
                            .text_color(palette.text_muted)
                            .child(Icon::new(LucideIcon::Eye).size(px(12.)))
                            .child("剧透内容（已展开）"),
                    )
                    .child(
                        Button::new((SharedString::from(hide_id), post_id_usize * 100 + block_idx))
                            .ghost()
                            .xsmall()
                            .label("重新隐藏")
                            .on_click(move |_, _, cx| {
                                let _ = weak_toggle.update(cx, |view, cx| {
                                    view.toggle_spoiler_block(post_id, block_idx, cx);
                                });
                            }),
                    ),
            )
            .child(
                style_rich_text_view(
                    TextView::html((SharedString::from(body_id), elem_idx), display_html),
                    palette,
                    false,
                )
                .w_full()
                .text_size(px(font_px))
                .line_height(px((font_px * 1.6).max(21.)))
                .selectable(true)
                .on_link_click(move |url, event, _window, cx| {
                    let mode = classify_post_link_click(event);
                    Self::handle_post_link_click_with_images_and_mode(
                        url.as_ref(),
                        &imgs,
                        &weak_link,
                        mode,
                        cx,
                    );
                }),
            )
            .into_any_element()
    }

    fn render_poll_block(
        &self,
        scope_prefix: &'static str,
        post: &TopicPost,
        block_idx: usize,
        poll_block: &PollBlock,
        palette: &ClaudePalette,
        weak_view: &WeakEntity<Self>,
    ) -> AnyElement {
        let post_id = post.id;
        let post_id_usize = post_id as usize;
        let matched_poll: Option<&PostPoll> = post
            .polls
            .iter()
            .find(|p| p.name == poll_block.poll_name)
            .or_else(|| {
                (post.polls.len() == 1 || poll_block.poll_name == "poll")
                    .then(|| post.polls.first())
                    .flatten()
            });

        let Some(poll) = matched_poll else {
            let fallback_title = poll_block
                .title
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("站内投票");
            return v_flex()
                .w_full()
                .my_1()
                .p_3()
                .gap_2()
                .rounded(px(10.))
                .border_1()
                .border_color(palette.border)
                .bg(palette.surface1)
                .child(
                    h_flex()
                        .items_center()
                        .justify_between()
                        .child(
                            h_flex()
                                .items_center()
                                .gap_1p5()
                                .child(
                                    Icon::new(LucideIcon::Vote)
                                        .size(px(14.))
                                        .text_color(palette.accent),
                                )
                                .child(
                                    div()
                                        .text_size(px(13.5))
                                        .font_semibold()
                                        .text_color(palette.text_primary)
                                        .child(fallback_title.to_string()),
                                ),
                        )
                        .child(
                            div()
                                .text_size(px(11.5))
                                .text_color(palette.text_muted)
                                .child("静态预览"),
                        ),
                )
                .children(poll_block.fallback_options.iter().enumerate().map(|(idx, opt)| {
                    div()
                        .px_2p5()
                        .py_1p5()
                        .rounded(px(6.))
                        .bg(palette.background)
                        .border_1()
                        .border_color(palette.border.opacity(0.65))
                        .text_size(px(12.5))
                        .text_color(palette.text_secondary)
                        .child(format!("{}. {opt}", idx + 1))
                }))
                .into_any_element();
        };

        let poll_name = poll.name.clone();
        let my_votes: Vec<String> = post.polls_votes.get(&poll_name).cloned().unwrap_or_default();
        let my_vote_count = my_votes.len();
        let has_voted = my_vote_count > 0;
        let is_closed = poll.status.eq_ignore_ascii_case("closed");
        let is_multiple = poll.poll_type.eq_ignore_ascii_case("multiple");
        let pending_votes: Vec<String> = self
            .poll_pending_selections
            .get(&(post_id, poll_name.clone()))
            .cloned()
            .unwrap_or_default();
        let is_busy = self
            .poll_voting_keys
            .contains(&(post_id, poll_name.clone()));

        let show_results = !poll.results.eq_ignore_ascii_case("staff_only")
            && (poll.results.eq_ignore_ascii_case("always") || is_closed || has_voted);
        let total_option_votes: u32 = poll.options.iter().map(|o| o.votes).sum();
        let total_denom = total_option_votes.max(poll.voters).max(1) as f32;

        let title = poll_block
            .title
            .as_deref()
            .or(poll.title.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(if is_multiple {
                "多选投票"
            } else {
                "单选投票"
            })
            .to_string();
        let meta_label = match (is_multiple, poll.min, poll.max) {
            (true, Some(min_v), Some(max_v)) => format!("多选 {min_v}~{max_v} 项 · {} 人参与", poll.voters),
            (true, _, Some(max_v)) => format!("最多可选 {max_v} 项 · {} 人参与", poll.voters),
            (true, _, _) => format!("多选 · {} 人参与", poll.voters),
            (false, _, _) => format!("单选 · {} 人参与", poll.voters),
        };

        let submit_id = format!("{scope_prefix}-poll-submit");
        let remove_id = format!("{scope_prefix}-poll-remove");
        let weak_submit = weak_view.clone();
        let weak_remove = weak_view.clone();
        let poll_name_submit = poll_name.clone();
        let poll_name_remove = poll_name.clone();
        let pending_for_submit = pending_votes.clone();

        v_flex()
            .w_full()
            .my_1()
            .p_3p5()
            .gap_2p5()
            .rounded(px(10.))
            .border_1()
            .border_color(palette.border_strong.opacity(0.75))
            .bg(palette.surface1.opacity(0.85))
            .child(
                h_flex()
                    .w_full()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        h_flex()
                            .items_center()
                            .gap_2()
                            .min_w_0()
                            .flex_1()
                            .child(
                                Icon::new(LucideIcon::Vote)
                                    .size(px(15.))
                                    .text_color(palette.accent),
                            )
                            .child(
                                div()
                                    .truncate()
                                    .text_size(px(14.))
                                    .font_semibold()
                                    .text_color(palette.text_primary)
                                    .child(title),
                            ),
                    )
                    .child(
                        h_flex()
                            .items_center()
                            .gap_2()
                            .flex_shrink_0()
                            .child(
                                div()
                                    .px_2()
                                    .py(px(2.))
                                    .rounded_full()
                                    .bg(if is_closed {
                                        palette.surface2
                                    } else {
                                        palette.accent_soft
                                    })
                                    .text_size(px(11.))
                                    .text_color(if is_closed {
                                        palette.text_muted
                                    } else {
                                        palette.accent
                                    })
                                    .child(if is_closed { "已截止" } else { "进行中" }),
                            )
                            .child(
                                div()
                                    .text_size(px(12.))
                                    .text_color(palette.text_muted)
                                    .child(meta_label),
                            ),
                    ),
            )
            .child(
                v_flex()
                    .w_full()
                    .gap_1p5()
                    .children(poll.options.iter().enumerate().map(|(opt_idx, opt)| {
                        let opt_id = opt.id.clone();
                        let voted_this = my_votes.iter().any(|v| v == &opt_id);
                        let pending_this = pending_votes.iter().any(|v| v == &opt_id);
                        let highlighted = voted_this || pending_this;
                        let ratio = if show_results && total_option_votes > 0 {
                            (opt.votes as f32 / total_denom).clamp(0.0, 1.0)
                        } else {
                            0.0
                        };
                        let pct = (ratio * 100.0).round() as u32;
                        let opt_text = {
                            let plain = strip_html_plain_text(&opt.html);
                            if plain.is_empty() {
                                format!("选项 {}", opt_idx + 1)
                            } else {
                                plain
                            }
                        };
                        let can_click = !is_closed && !is_busy && (!is_multiple || !has_voted);
                        let weak_opt = weak_view.clone();
                        let pname_opt = poll_name.clone();
                        let opt_id_click = opt_id.clone();
                        let max_choices = poll.max;
                        let opt_dom = format!("{scope_prefix}-poll-opt");
                        let key_seed = post_id_usize * 1000 + block_idx * 50 + opt_idx;

                        div()
                            .id((SharedString::from(opt_dom), key_seed))
                            .relative()
                            .w_full()
                            .rounded(px(8.))
                            .overflow_hidden()
                            .bg(palette.background)
                            .border_1()
                            .border_color(if highlighted {
                                palette.accent
                            } else {
                                palette.border.opacity(0.85)
                            })
                            .when(can_click, |row| {
                                row.cursor_pointer()
                                    .hover(|s| s.border_color(palette.accent.opacity(0.8)))
                                    .on_click(move |_, _, cx| {
                                        let oid = opt_id_click.clone();
                                        let pn = pname_opt.clone();
                                        let _ = weak_opt.update(cx, |view, cx| {
                                            if is_multiple {
                                                view.toggle_poll_option_selection(
                                                    post_id,
                                                    pn,
                                                    oid,
                                                    max_choices,
                                                    cx,
                                                );
                                            } else if voted_this && my_vote_count == 1 {
                                                view.remove_post_poll_vote(post_id, pn, cx);
                                            } else {
                                                view.submit_poll_vote(post_id, pn, vec![oid], cx);
                                            }
                                        });
                                    })
                            })
                            .when(show_results && ratio > 0.0, |row| {
                                row.child(
                                    div()
                                        .absolute()
                                        .top_0()
                                        .bottom_0()
                                        .left_0()
                                        .w(relative(ratio))
                                        .bg(if voted_this {
                                            palette.accent.opacity(0.18)
                                        } else {
                                            palette.surface2.opacity(0.85)
                                        }),
                                )
                            })
                            .child(
                                h_flex()
                                    .relative()
                                    .w_full()
                                    .px_3()
                                    .py_2()
                                    .items_center()
                                    .justify_between()
                                    .gap_2()
                                    .child(
                                        h_flex()
                                            .items_center()
                                            .gap_2()
                                            .min_w_0()
                                            .flex_1()
                                            .child(
                                                div()
                                                    .w(px(16.))
                                                    .h(px(16.))
                                                    .flex_shrink_0()
                                                    .rounded(px(if is_multiple { 4. } else { 8. }))
                                                    .border_1()
                                                    .border_color(if highlighted {
                                                        palette.accent
                                                    } else {
                                                        palette.border_strong
                                                    })
                                                    .bg(if highlighted {
                                                        palette.accent
                                                    } else {
                                                        rgba(0x00000000).into()
                                                    })
                                                    .flex()
                                                    .items_center()
                                                    .justify_center()
                                                    .when(highlighted, |ind| {
                                                        ind.child(
                                                            Icon::new(IconName::Check)
                                                                .size(px(11.))
                                                                .text_color(palette.on_accent),
                                                        )
                                                    }),
                                            )
                                            .child(
                                                div()
                                                    .min_w_0()
                                                    .flex_1()
                                                    .text_size(px(13.))
                                                    .when(highlighted, |el| el.font_medium())
                                                    .text_color(palette.text_primary)
                                                    .child(opt_text),
                                            ),
                                    )
                                    .when(show_results, |row| {
                                        row.child(
                                            div()
                                                .flex_shrink_0()
                                                .text_size(px(12.))
                                                .font_medium()
                                                .text_color(if voted_this {
                                                    palette.accent
                                                } else {
                                                    palette.text_muted
                                                })
                                                .child(format!("{} 票 · {pct}%", opt.votes)),
                                        )
                                    }),
                            )
                    })),
            )
            .when(
                (is_multiple && !has_voted && !is_closed) || (has_voted && !is_closed),
                |card| {
                    card.child(
                        h_flex()
                            .w_full()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .pt_1()
                            .child(
                                div()
                                    .text_size(px(11.5))
                                    .text_color(palette.text_muted)
                                    .child(if is_busy {
                                        "正在同步投票结果...".to_string()
                                    } else if has_voted {
                                        "您已完成投票，可点击撤销重新选择".to_string()
                                    } else {
                                        format!("已选 {} 项", pending_votes.len())
                                    }),
                            )
                            .child(
                                h_flex()
                                    .items_center()
                                    .gap_2()
                                    .when(is_multiple && !has_voted && !is_closed, |row| {
                                        let opts_for_click = pending_for_submit.clone();
                                        let pn = poll_name_submit.clone();
                                        let wk = weak_submit.clone();
                                        row.child(
                                            Button::new((
                                                SharedString::from(submit_id),
                                                post_id_usize * 100 + block_idx,
                                            ))
                                            .primary()
                                            .small()
                                            .disabled(is_busy || opts_for_click.is_empty())
                                            .label("提交投票")
                                            .on_click(move |_, _, cx| {
                                                let opts = opts_for_click.clone();
                                                let p = pn.clone();
                                                let _ = wk.update(cx, |view, cx| {
                                                    view.submit_poll_vote(post_id, p, opts, cx);
                                                });
                                            }),
                                        )
                                    })
                                    .when(has_voted && !is_closed, |row| {
                                        let pn = poll_name_remove.clone();
                                        let wk = weak_remove.clone();
                                        row.child(
                                            Button::new((
                                                SharedString::from(remove_id),
                                                post_id_usize * 100 + block_idx,
                                            ))
                                            .ghost()
                                            .small()
                                            .disabled(is_busy)
                                            .label("撤销投票")
                                            .on_click(move |_, _, cx| {
                                                let p = pn.clone();
                                                let _ = wk.update(cx, |view, cx| {
                                                    view.remove_post_poll_vote(post_id, p, cx);
                                                });
                                            }),
                                        )
                                    }),
                            ),
                    )
                },
            )
            .into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    fn render_quote_card_block(
        scope_prefix: &'static str,
        post_id_usize: usize,
        block_idx: usize,
        quote: &QuoteCardBlock,
        post_images: &[PostImage],
        current_topic_id: u64,
        body_font_px: f32,
        pangu_spacing: bool,
        site_origin: &str,
        palette: &ClaudePalette,
        weak_view: &WeakEntity<Self>,
    ) -> AnyElement {
        let display_user = quote
            .display_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(quote.username.as_str());
        let has_header = quote.avatar_url.is_some()
            || !display_user.is_empty()
            || quote.title_text.is_some()
            || quote.category_name.is_some()
            || quote.topic_id.is_some()
            || quote.post_number.is_some();

        let target_url = quote.title_href.clone().or_else(|| {
            quote.topic_id.map(|tid| match quote.post_number {
                Some(pno) => format!("{site_origin}/t/{tid}/{pno}"),
                None => format!("{site_origin}/t/{tid}"),
            })
        });

        let quote_box_style = quote_shell_style(palette, false);
        v_flex()
            .w_full()
            .my_1()
            .gap_1p5()
            .map(|mut box_div| {
                box_div.style().refine(&quote_box_style);
                box_div
            })
            .when(has_header, |card| {
                card.child(
                    h_flex()
                        .items_center()
                        .gap_1p5()
                        .min_w_0()
                        .when(quote.avatar_url.is_some() || !display_user.is_empty(), |row| {
                            let avatar_label = if display_user.is_empty() {
                                "?"
                            } else {
                                display_user
                            };
                            row.child(render_round_avatar(
                                quote.avatar_url.as_deref(),
                                avatar_label,
                                px(22.),
                                palette,
                                None,
                                false,
                            ))
                        })
                        .when(!display_user.is_empty(), |row| {
                            row.child(
                                div()
                                    .flex_shrink_0()
                                    .text_size(px(13.))
                                    .font_medium()
                                    .text_color(palette.text_secondary)
                                    .child(format!("{display_user}:")),
                            )
                        })
                        .when_some(quote.title_text.as_ref(), |row, title_text| {
                            let title_str = title_text.clone();
                            let weak_title = weak_view.clone();
                            let href_opt = target_url.clone();
                            let imgs = post_images.to_vec();
                            let tid_opt = quote.topic_id;
                            let pno_opt = quote.post_number;
                            let weak_title_mid = weak_title.clone();
                            let href_opt_mid = href_opt.clone();
                            let imgs_mid = imgs.clone();
                            let title_id = format!("{scope_prefix}-qt-title");
                            row.child(
                                div()
                                    .id((SharedString::from(title_id), post_id_usize * 100 + block_idx))
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(px(13.))
                                    .font_medium()
                                    .text_color(palette.accent)
                                    .cursor_pointer()
                                    .hover(|s| s.underline())
                                    .tooltip(build_text_tooltip("点击跳转（中键后台新标签打开）"))
                                    .on_mouse_down(MouseButton::Middle, move |_, _, cx| {
                                        cx.stop_propagation();
                                        if let Some(href) = &href_opt_mid {
                                            Self::handle_post_link_click_with_images_and_mode(
                                                href,
                                                &imgs_mid,
                                                &weak_title_mid,
                                                PostLinkClickMode::MiddleBackground,
                                                cx,
                                            );
                                        } else if let Some(tid) = tid_opt {
                                            let _ = weak_title_mid.update(cx, |view, cx| {
                                                view.open_topic_silently_in_background_tab(
                                                    tid, pno_opt, cx,
                                                );
                                            });
                                        }
                                    })
                                    .on_click(move |_, _, cx| {
                                        if let Some(href) = &href_opt {
                                            Self::handle_post_link_click_with_images(
                                                href,
                                                &imgs,
                                                &weak_title,
                                                cx,
                                            );
                                        } else if let Some(tid) = tid_opt {
                                            let _ = weak_title.update(cx, |view, cx| {
                                                view.select_topic(tid, pno_opt, cx);
                                            });
                                        }
                                    })
                                    .child(title_str),
                            )
                        })
                        .when_some(quote.category_name.as_ref(), |row, cat_name| {
                            let hex = quote
                                .category_color
                                .as_deref()
                                .unwrap_or("8C827A")
                                .trim_start_matches('#');
                            let cat_color = resolve_category_color(hex, palette.dark);
                            row.child(
                                h_flex()
                                    .flex_shrink_0()
                                    .items_center()
                                    .gap_1()
                                    .px_1p5()
                                    .py(px(1.))
                                    .rounded(px(4.))
                                    .bg(palette.background.opacity(0.65))
                                    .border_1()
                                    .border_color(palette.border.opacity(0.65))
                                    .child(div().w(px(6.)).h(px(6.)).rounded(px(2.)).bg(cat_color))
                                    .child(
                                        div()
                                            .text_size(px(11.5))
                                            .text_color(palette.text_secondary)
                                            .child(cat_name.clone()),
                                    ),
                            )
                        })
                        .when(
                            quote.title_text.is_none()
                                && (quote.topic_id.is_some() || quote.post_number.is_some()),
                            |row| {
                                let weak_jump = weak_view.clone();
                                let weak_jump_mid = weak_view.clone();
                                let tid_opt = quote.topic_id;
                                let pno_opt = quote.post_number;
                                let label = match pno_opt {
                                    Some(pno) => format!("查看 #{pno}"),
                                    None => "查看原帖".to_string(),
                                };
                                let jump_id = format!("{scope_prefix}-qt-jump");
                                row.child(div().flex_1()).child(
                                    h_flex()
                                        .id((SharedString::from(jump_id), post_id_usize * 100 + block_idx))
                                        .flex_shrink_0()
                                        .items_center()
                                        .gap_1()
                                        .px_1p5()
                                        .py(px(2.))
                                        .rounded(px(6.))
                                        .cursor_pointer()
                                        .text_size(px(11.5))
                                        .text_color(palette.text_muted)
                                        .hover(|s| {
                                            s.bg(palette.surface2).text_color(palette.accent)
                                        })
                                        .tooltip(build_text_tooltip("查看或跳转至被引用楼层（中键后台新标签打开）"))
                                        .on_mouse_down(MouseButton::Middle, move |_, _, cx| {
                                            cx.stop_propagation();
                                            let _ = weak_jump_mid.update(cx, |view, cx| {
                                                let target_tid = tid_opt.unwrap_or(current_topic_id);
                                                if target_tid > 0 {
                                                    view.open_topic_silently_in_background_tab(
                                                        target_tid, pno_opt, cx,
                                                    );
                                                }
                                            });
                                        })
                                        .on_click(move |_, _, cx| {
                                            let _ = weak_jump.update(cx, |view, cx| {
                                                let target_tid = tid_opt.unwrap_or(current_topic_id);
                                                if target_tid == current_topic_id
                                                    && let Some(pno) = pno_opt
                                                {
                                                    view.open_quoted_post_preview(pno, cx);
                                                } else if target_tid > 0 {
                                                    view.select_topic(target_tid, pno_opt, cx);
                                                }
                                            });
                                        })
                                        .child(label)
                                        .child(Icon::new(IconName::ChevronRight).size(px(11.))),
                                )
                            },
                        ),
                )
            })
            .when(!quote.body_html.trim().is_empty(), |card| {
                let display_html: SharedString = if pangu_spacing {
                    apply_pangu_spacing_html(&quote.body_html).into()
                } else {
                    quote.body_html.clone().into()
                };
                let elem_idx =
                    post_id_usize * 200 + block_idx * 2 + usize::from(pangu_spacing) + 1;
                let imgs = post_images.to_vec();
                let weak = weak_view.clone();
                let body_id = format!("{scope_prefix}-qt-body");
                let quote_font = (body_font_px * 0.94).max(13.);
                card.child(
                    style_rich_text_view(
                        TextView::html((SharedString::from(body_id), elem_idx), display_html),
                        palette,
                        true,
                    )
                    .w_full()
                    .text_size(px(quote_font))
                    .line_height(px((quote_font * 1.55).max(20.)))
                    .text_color(palette.text_secondary)
                    .selectable(true)
                    .on_link_click(move |url, event, _window, cx| {
                        let mode = classify_post_link_click(event);
                        Self::handle_post_link_click_with_images_and_mode(
                            url.as_ref(),
                            &imgs,
                            &weak,
                            mode,
                            cx,
                        );
                    }),
                )
            })
            .into_any_element()
    }

    /// 按点击方式分发正文超链接（主要供给编辑预览区的左/中/右键区分）。
    pub(crate) fn handle_post_link_click_with_mode(
        raw_url: &str,
        weak_view: &WeakEntity<Self>,
        mode: PostLinkClickMode,
        cx: &mut App,
    ) {
        Self::handle_post_link_click_with_images_and_mode(raw_url, &[], weak_view, mode, cx);
    }

    /// 处理楼层正文超链接，支持将图片链接直接分发给原生放大灯箱。
    pub(crate) fn handle_post_link_click_with_images(
        raw_url: &str,
        post_images: &[PostImage],
        weak_view: &WeakEntity<Self>,
        cx: &mut App,
    ) {
        Self::handle_post_link_click_with_images_and_mode(
            raw_url,
            post_images,
            weak_view,
            PostLinkClickMode::Primary,
            cx,
        );
    }

    /// 按点击方式（左键前台 / 中键静默后台 / 右键忽略）分发帖子内超链接。
    pub(crate) fn handle_post_link_click_with_images_and_mode(
        raw_url: &str,
        post_images: &[PostImage],
        weak_view: &WeakEntity<Self>,
        mode: PostLinkClickMode,
        cx: &mut App,
    ) {
        match mode {
            PostLinkClickMode::Ignore => return,
            PostLinkClickMode::MiddleBackground => {
                let origin = weak_view
                    .read_with(cx, |v, _| v.site_origin())
                    .unwrap_or(SITE_ORIGIN);
                if let Some((target_topic_id, target_post_number)) =
                    extract_internal_topic_id(raw_url, origin)
                {
                    let _ = weak_view.update(cx, |view, cx| {
                        view.open_topic_silently_in_background_tab(
                            target_topic_id,
                            target_post_number,
                            cx,
                        );
                    });
                }
                return;
            }
            PostLinkClickMode::Primary => {}
        }
        let (origin, site_name) = weak_view
            .read_with(cx, |v, _| (v.site_origin(), v.active_site_name()))
            .unwrap_or((SITE_ORIGIN, "LINUX DO"));
        if let Some((target_topic_id, target_post_number)) =
            extract_internal_topic_id(raw_url, origin)
        {
            let _ = weak_view.update(cx, |view, cx| {
                view.select_topic(target_topic_id, target_post_number, cx);
            });
            return;
        }

        let resolved = resolve_post_link_url(raw_url, origin);
        if let Some(matched_idx) = match_post_image_index(&resolved, post_images, origin) {
            let imgs = post_images.to_vec();
            let _ = weak_view.update(cx, |view, cx| {
                view.open_lightbox(imgs, matched_idx, cx);
            });
            return;
        }

        if is_probable_image_url(&resolved) {
            let single = PostImage {
                src: resolved.clone(),
                full_url: resolved,
                alt: String::new(),
            };
            let _ = weak_view.update(cx, |view, cx| {
                view.open_lightbox(vec![single], 0, cx);
            });
            return;
        }

        let _ = weak_view.update(cx, |view, cx| {
            view.open_external_link(&resolved, format!("外链浏览 - {site_name}"), cx);
        });
    }
}

fn render_reading_rail_sidebar(
    model: &ReadingRailPanelModel,
    rail_width: f32,
    rail_inner_h: f32,
    single_scroll: bool,
    track_height_state: &Entity<Option<f32>>,
    palette: &ClaudePalette,
    cx: &App,
) -> AnyElement {
    v_flex()
        .w(px(rail_width))
        .flex_shrink_0()
        .h_full()
        .min_h_0()
        .bg(palette.background)
        .border_l_1()
        .border_color(palette.border.opacity(0.6))
        .px_3()
        .py_3()
        .child(render_reading_rail_panel_body(
            model,
            ReadingRailPanelOptions {
                panel_avail_h: rail_inner_h,
                single_scroll,
                is_popover: false,
                state_track_h: *track_height_state.read(cx),
            },
            None,
            track_height_state,
            palette,
        ))
        .into_any_element()
}

fn render_narrow_reading_bar(
    model: &ReadingRailPanelModel,
    viewport_h: f32,
    track_height_state: &Entity<Option<f32>>,
    palette: &ClaudePalette,
) -> AnyElement {
    let palette_copy = *palette;
    let model_for_popover = model.clone();
    let track_state_for_popover = track_height_state.clone();
    let popover_max_h = (viewport_h - 110.0).clamp(240.0, 560.0);
    let popover_h = compute_narrow_popover_height(
        viewport_h,
        model.rail_toc_tab,
        model.total_stream,
        model.toc_items.len(),
    );
    let pop_inner_h = (popover_h - 20.0).max(200.0);
    let pop_single_scroll = should_use_single_scroll_reading_rail(pop_inner_h);
    let use_fixed_popover_h = pop_single_scroll || model.rail_toc_tab;
    let weak_top = model.weak_view.clone();
    let weak_bottom = model.weak_view.clone();
    let weak_op = model.weak_view.clone();
    let trigger_label = if model.toc_items.is_empty() {
        "大纲 · 进度".to_string()
    } else {
        format!("大纲({}) · 进度", model.toc_items.len())
    };

    h_flex()
        .id("narrow-reading-bar")
        .w_full()
        .h(px(36.))
        .flex_shrink_0()
        .px_3()
        .items_center()
        .justify_between()
        .gap_2()
        .bg(palette.surface1.opacity(0.65))
        .border_b_1()
        .border_color(palette.border.opacity(0.65))
        .child(
            h_flex()
                .min_w_0()
                .flex_1()
                .items_center()
                .gap_1p5()
                .child(
                    div()
                        .flex_shrink_0()
                        .px_1p5()
                        .py(px(1.))
                        .rounded(px(5.))
                        .bg(palette.surface2.opacity(0.85))
                        .text_size(px(11.5))
                        .font_semibold()
                        .text_color(palette.text_primary)
                        .child(format!("{} / {}", model.current_post_no, model.total_stream)),
                )
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_size(px(11.5))
                        .text_color(palette.text_muted)
                        .child(model.current_date_label.clone()),
                )
                .when(model.only_op_filter, |row| {
                    row.child(
                        div()
                            .id("narrow-bar-only-op-chip")
                            .flex_shrink_0()
                            .px_1p5()
                            .py(px(1.))
                            .rounded(px(5.))
                            .cursor_pointer()
                            .bg(palette.accent_soft)
                            .text_size(px(11.))
                            .font_medium()
                            .text_color(palette.accent)
                            .tooltip(build_text_tooltip("点击恢复显示全部楼层"))
                            .on_click(move |_, _, cx| {
                                let _ = weak_op.update(cx, |view, cx| {
                                    view.toggle_only_op(cx);
                                });
                            })
                            .child("只看楼主"),
                    )
                }),
        )
        .child(
            h_flex()
                .flex_shrink_0()
                .items_center()
                .gap_1()
                .child(
                    Button::new("narrow-bar-top-btn")
                        .ghost()
                        .small()
                        .icon(IconName::ArrowUp)
                        .tooltip("回到顶部")
                        .on_click(move |_, _, cx| {
                            let _ = weak_top.update(cx, |view, cx| {
                                view.scroll_detail_to_top(cx);
                            });
                        }),
                )
                .child(
                    Button::new("narrow-bar-bottom-btn")
                        .ghost()
                        .small()
                        .icon(IconName::ArrowDown)
                        .tooltip("直达底部")
                        .on_click(move |_, _, cx| {
                            let _ = weak_bottom.update(cx, |view, cx| {
                                view.scroll_detail_to_bottom(cx);
                            });
                        }),
                )
                .child(
                    Popover::new("narrow-reading-rail-popover")
                        .anchor(Anchor::TopRight)
                        .offset(px(6.))
                        .overlay_closable(true)
                        .bg(palette.background)
                        .border_1()
                        .border_color(palette.border_strong)
                        .rounded(px(12.))
                        .p_2p5()
                        .w(px(272.))
                        .when(use_fixed_popover_h, |pop| {
                            pop.h(px(if pop_single_scroll { popover_max_h } else { popover_h }))
                        })
                        .max_h(px(popover_max_h))
                        .trigger(
                            Button::new("narrow-rail-popover-btn")
                                .outline()
                                .small()
                                .icon(LucideIcon::SlidersHorizontal)
                                .label(trigger_label),
                        )
                        .content(move |_pop_state, _window, cx| {
                            let pop_entity = cx.entity();
                            let state_track_h = *track_state_for_popover.read(cx);
                            let weak_dismiss = model_for_popover.weak_view.clone();
                            let dismiss_fn: PopoverDismissFn = Rc::new(move |window, cx| {
                                let _ = weak_dismiss.update(cx, |view, cx| {
                                    view.cancel_timeline_scrub(cx);
                                });
                                pop_entity.update(cx, |st, cx| st.dismiss(window, cx));
                            });
                            render_reading_rail_panel_body(
                                &model_for_popover,
                                ReadingRailPanelOptions {
                                    panel_avail_h: pop_inner_h,
                                    single_scroll: pop_single_scroll,
                                    is_popover: true,
                                    state_track_h,
                                },
                                Some(dismiss_fn),
                                &track_state_for_popover,
                                &palette_copy,
                            )
                        }),
                ),
        )
        .into_any_element()
}

#[derive(Clone, Copy)]
struct ReadingRailPanelOptions {
    panel_avail_h: f32,
    single_scroll: bool,
    is_popover: bool,
    state_track_h: Option<f32>,
}

fn render_reading_rail_panel_body(
    model: &ReadingRailPanelModel,
    opts: ReadingRailPanelOptions,
    on_dismiss_popover: Option<PopoverDismissFn>,
    track_height_state: &Entity<Option<f32>>,
    palette: &ClaudePalette,
) -> AnyElement {
    let ReadingRailPanelOptions {
        panel_avail_h,
        single_scroll,
        is_popover,
        state_track_h,
    } = opts;
    let weak_tab_progress = model.weak_view.clone();
    let weak_tab_toc = model.weak_view.clone();
    let weak_collapse = model.weak_view.clone();
    let dismiss_for_header = on_dismiss_popover.clone();

    let header_bar = h_flex()
        .w_full()
        .flex_shrink_0()
        .items_center()
        .gap_1p5()
        .child(
            h_flex()
                .flex_1()
                .min_w_0()
                .p(px(2.5))
                .rounded(px(8.))
                .bg(palette.surface1)
                .border_1()
                .border_color(palette.border)
                .gap(px(2.))
                .child(
                    div()
                        .id("rail-tab-progress")
                        .flex_1()
                        .py(px(4.))
                        .rounded(px(6.))
                        .cursor_pointer()
                        .text_center()
                        .text_size(px(12.))
                        .bg(if !model.rail_toc_tab {
                            palette.surface2
                        } else {
                            rgba(0x00000000).into()
                        })
                        .text_color(if !model.rail_toc_tab {
                            palette.text_primary
                        } else {
                            palette.text_muted
                        })
                        .when(!model.rail_toc_tab, |d| d.font_semibold())
                        .on_click(move |_, _, cx| {
                            let _ = weak_tab_progress.update(cx, |view, cx| {
                                view.set_rail_toc_mode(false, cx);
                            });
                        })
                        .child("进度"),
                )
                .child(
                    div()
                        .id("rail-tab-toc")
                        .flex_1()
                        .py(px(4.))
                        .rounded(px(6.))
                        .cursor_pointer()
                        .text_center()
                        .text_size(px(12.))
                        .bg(if model.rail_toc_tab {
                            palette.surface2
                        } else {
                            rgba(0x00000000).into()
                        })
                        .text_color(if model.rail_toc_tab {
                            palette.text_primary
                        } else {
                            palette.text_muted
                        })
                        .when(model.rail_toc_tab, |d| d.font_semibold())
                        .on_click(move |_, _, cx| {
                            let _ = weak_tab_toc.update(cx, |view, cx| {
                                view.set_rail_toc_mode(true, cx);
                            });
                        })
                        .child(if model.toc_items.is_empty() {
                            "大纲".to_string()
                        } else {
                            format!("大纲({})", model.toc_items.len())
                        }),
                ),
        )
        .child(if is_popover {
            Button::new("rail-popover-close-btn")
                .ghost()
                .small()
                .icon(IconName::Close)
                .tooltip("关闭临时阅读菜单（不影响自动展开设置）")
                .on_click(move |_, window, cx| {
                    if let Some(dismiss) = &dismiss_for_header {
                        dismiss(window, cx);
                    }
                })
        } else {
            Button::new("rail-collapse-btn")
                .ghost()
                .small()
                .icon(IconName::PanelRightClose)
                .tooltip("收起右侧阅读菜单")
                .on_click(move |_, _, cx| {
                    let _ = weak_collapse.update(cx, |view, cx| {
                        view.toggle_reading_rail(cx);
                    });
                })
        });

    let center_content: AnyElement = if !model.rail_toc_tab {
        let track_h = if single_scroll {
            TIMELINE_MIN_TRACK_HEIGHT
        } else {
            compute_timeline_track_height(panel_avail_h, model.total_stream)
        };
        let measured_track_h = model
            .timeline_track_bounds
            .get()
            .map(|b| f32::from(b.size.height))
            .filter(|&h| h >= TIMELINE_THUMB_HEIGHT + 4.0 && (h - track_h).abs() <= 4.0);
        let active_track_h = measured_track_h
            .or_else(|| {
                state_track_h.filter(|&h| h >= TIMELINE_THUMB_HEIGHT + 4.0 && (h - track_h).abs() <= 4.0)
            })
            .unwrap_or(track_h);
        let thumb_top = compute_timeline_thumb_top(
            active_track_h,
            TIMELINE_THUMB_HEIGHT,
            model.effective_ratio,
        );
        let bounds_cell = model.timeline_track_bounds.clone();
        let track_h_state_for_paint = track_height_state.clone();
        let weak_scrub = model.weak_view.clone();
        let weak_jump = model.weak_view.clone();
        let scrub_start_ratio = model.effective_ratio;

        let track_row = h_flex()
            .w_full()
            .h(px(track_h))
            .flex_shrink_0()
            .items_stretch()
            .gap_2p5()
            .on_children_prepainted(move |children_bounds, _, app| {
                if let Some(b) = children_bounds.first().copied() {
                    bounds_cell.set(Some(b));
                    let new_h = f32::from(b.size.height);
                    if new_h >= TIMELINE_THUMB_HEIGHT + 4.0
                        && (new_h - active_track_h).abs() > 1.0
                    {
                        let state = track_h_state_for_paint.clone();
                        app.defer(move |cx| {
                            state.update(cx, |slot, cx| {
                                if slot.is_none_or(|prev| (prev - new_h).abs() > 1.0) {
                                    *slot = Some(new_h);
                                    cx.notify();
                                }
                            });
                        });
                    }
                }
            })
            .child(
                div()
                    .id("reading-rail-timeline-track")
                    .w(px(20.))
                    .h_full()
                    .min_h(px(TIMELINE_MIN_TRACK_HEIGHT))
                    .flex_shrink_0()
                    .cursor_pointer()
                    .flex()
                    .justify_center()
                    .on_mouse_down(MouseButton::Left, move |ev: &MouseDownEvent, _, cx| {
                        cx.stop_propagation();
                        let y = f32::from(ev.position.y);
                        let _ = weak_scrub.update(cx, |view, cx| {
                            view.begin_timeline_scrub(y, scrub_start_ratio, cx);
                        });
                    })
                    .on_mouse_up(MouseButton::Left, {
                        let weak_end = model.weak_view.clone();
                        move |_, _, cx| {
                            let _ = weak_end.update(cx, |view, cx| {
                                view.end_timeline_scrub(cx);
                            });
                        }
                    })
                    .on_mouse_up_out(MouseButton::Left, {
                        let weak_end_out = model.weak_view.clone();
                        move |_, _, cx| {
                            let _ = weak_end_out.update(cx, |view, cx| {
                                view.end_timeline_scrub(cx);
                            });
                        }
                    })
                    .child(
                        div()
                            .relative()
                            .w(px(6.))
                            .h_full()
                            .flex()
                            .justify_center()
                            .child(
                                div()
                                    .w(px(2.))
                                    .h_full()
                                    .rounded_full()
                                    .bg(palette.border),
                            )
                            .child(
                                div()
                                    .absolute()
                                    .top(px(thumb_top))
                                    .left(px(if model.scrubbing { 0. } else { 1. }))
                                    .w(px(if model.scrubbing { 6. } else { 4. }))
                                    .h(px(TIMELINE_THUMB_HEIGHT))
                                    .rounded_full()
                                    .bg(if model.scrubbing {
                                        palette.accent_hover
                                    } else {
                                        palette.accent
                                    }),
                            ),
                    ),
            )
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .justify_between()
                    .py(px(2.))
                    .child(
                        div()
                            .text_size(px(11.5))
                            .text_color(palette.text_muted)
                            .truncate()
                            .child(model.top_date_label.clone()),
                    )
                    .child(
                        v_flex()
                            .gap_0p5()
                            .child(
                                div()
                                    .text_size(px(16.))
                                    .font_bold()
                                    .text_color(palette.text_primary)
                                    .child(format!("{} / {}", model.current_post_no, model.total_stream)),
                            )
                            .child(
                                div()
                                    .text_size(px(12.))
                                    .text_color(palette.text_secondary)
                                    .truncate()
                                    .child(model.current_date_label.clone()),
                            ),
                    )
                    .child(
                        div()
                            .text_size(px(11.5))
                            .text_color(palette.text_muted)
                            .truncate()
                            .child(model.bottom_date_label.clone()),
                    ),
            );

        v_flex()
            .w_full()
            .gap_2()
            .child(track_row)
            .child(
                h_flex()
                    .w_full()
                    .flex_shrink_0()
                    .items_center()
                    .gap_1()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(Input::new(&model.jump_floor_input).small()),
                    )
                    .child(
                        Button::new("rail-jump-go-btn")
                            .ghost()
                            .small()
                            .label("跳楼")
                            .on_click(move |_, window, cx| {
                                let _ = weak_jump.update(cx, |view, cx| {
                                    view.submit_jump_floor_input(window, cx);
                                });
                            }),
                    ),
            )
            .into_any_element()
    } else if model.toc_items.is_empty() {
        div()
            .id("reading-rail-toc-list")
            .w_full()
            .when(!single_scroll, |el| el.flex_1().min_h_0().overflow_y_scroll())
            .py_4()
            .px_1()
            .text_size(px(12.))
            .text_color(palette.text_muted)
            .child("当前已加载楼层暂未含 H1~H6 标题大纲，可切回进度使用跳楼。")
            .into_any_element()
    } else {
        let toc_items = model.toc_items.clone();
        let weak_toc = model.weak_view.clone();
        let dismiss_toc = on_dismiss_popover.clone();
        div()
            .id("reading-rail-toc-list")
            .w_full()
            .when(!single_scroll, |el| {
                el.flex_1().min_h_0().overflow_y_scroll().pr_1()
            })
            .child(
                v_flex()
                    .w_full()
                    .gap_1()
                    .children(toc_items.into_iter().map(|item| {
                        let post_no = item.post_number;
                        let indent = f32::from(item.level.saturating_sub(1).min(4)) * 8.0;
                        let item_id = SharedString::from(format!(
                            "rail-toc-{}-{}",
                            item.post_id, item.toc_idx
                        ));
                        let tip_title = item.title.clone();
                        let weak_item = weak_toc.clone();
                        let dismiss_item = dismiss_toc.clone();

                        h_flex()
                            .id(item_id)
                            .w_full()
                            .pl(px(5.0 + indent))
                            .pr_1p5()
                            .py_1p5()
                            .rounded(px(6.))
                            .cursor_pointer()
                            .items_start()
                            .justify_between()
                            .gap_1p5()
                            .hover(|s| s.bg(palette.surface2))
                            .tooltip(build_text_tooltip(tip_title))
                            .on_click(move |_, window, cx| {
                                let _ = weak_item.update(cx, |view, cx| {
                                    view.jump_to_post_number(post_no, cx);
                                });
                                if let Some(dismiss) = &dismiss_item {
                                    dismiss(window, cx);
                                }
                            })
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_size(px(12.))
                                    .line_height(px(16.))
                                    .max_h(px(32.))
                                    .line_clamp(2)
                                    .text_ellipsis()
                                    .text_color(palette.text_secondary)
                                    .child(item.title),
                            )
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .mt(px(1.))
                                    .px_1()
                                    .py(px(0.5))
                                    .rounded(px(4.))
                                    .bg(palette.surface2.opacity(0.8))
                                    .text_size(px(10.5))
                                    .text_color(palette.text_muted)
                                    .child(format!("#{post_no}")),
                            )
                    })),
            )
            .into_any_element()
    };

    let center_card = v_flex()
        .w_full()
        .when(!single_scroll && model.rail_toc_tab, |el| el.flex_1().min_h_0())
        .p_2p5()
        .gap_2()
        .rounded(px(10.))
        .bg(palette.surface1.opacity(0.65))
        .border_1()
        .border_color(palette.border.opacity(0.7))
        .child(center_content);

    let weak_top = model.weak_view.clone();
    let weak_bottom = model.weak_view.clone();
    let weak_reply = model.weak_view.clone();
    let weak_ai_sum = model.weak_view.clone();
    let weak_ai_chat = model.weak_view.clone();
    let weak_only_op = model.weak_view.clone();
    let weak_nested = model.weak_view.clone();
    let weak_focus = model.weak_view.clone();
    let weak_notif = model.weak_view.clone();
    let weak_bm = model.weak_view.clone();
    let weak_rl = model.weak_view.clone();
    let weak_refresh = model.weak_view.clone();
    let weak_copy = model.weak_view.clone();
    let weak_export = model.weak_view.clone();
    let weak_browser = model.weak_view.clone();

    let dismiss_top = on_dismiss_popover.clone();
    let dismiss_bottom = on_dismiss_popover.clone();
    let dismiss_reply = on_dismiss_popover.clone();
    let dismiss_ai_sum = on_dismiss_popover.clone();
    let dismiss_ai_chat = on_dismiss_popover;

    let topic_id = model.topic_id;
    let topic_title = model.topic_title.clone();
    let topic_slug = model.topic_slug.clone();
    let topic_web_url = model.topic_web_url.clone();

    let bottom_dock = v_flex()
        .w_full()
        .flex_shrink_0()
        .gap_1p5()
        // 顶/底快捷跳转
        .child(
            h_flex()
                .w_full()
                .items_center()
                .gap_1p5()
                .child(render_rail_toggle_tile(
                    "rail-action-top",
                    LucideIcon::ArrowUp,
                    "回到顶部",
                    false,
                    "快速滚动至话题顶部",
                    palette,
                    move |_, window, cx| {
                        let _ = weak_top.update(cx, |view, cx| {
                            view.scroll_detail_to_top(cx);
                        });
                        if let Some(dismiss) = &dismiss_top {
                            dismiss(window, cx);
                        }
                    },
                ))
                .child(render_rail_toggle_tile(
                    "rail-action-bottom",
                    LucideIcon::ArrowDown,
                    "直达底部",
                    false,
                    "快速滚动至已加载底部",
                    palette,
                    move |_, window, cx| {
                        let _ = weak_bottom.update(cx, |view, cx| {
                            view.scroll_detail_to_bottom(cx);
                        });
                        if let Some(dismiss) = &dismiss_bottom {
                            dismiss(window, cx);
                        }
                    },
                )),
        )
        // 高频主操作：写回复（受全入口回复门禁控制） + AI 总结 / AI 助手
        .child({
            let can_reply = model.can_create_post;
            let pill_label = if can_reply {
                "写下你的回复…"
            } else {
                model.reply_short_label
            };
            let pill_tooltip = if can_reply {
                "打开回复编辑器"
            } else {
                model.reply_deny_reason
            };
            h_flex()
                .id("rail-quick-reply-pill")
                .w_full()
                .px_3()
                .py_2()
                .rounded_full()
                .border_1()
                .items_center()
                .justify_center()
                .gap_1p5()
                .tooltip(build_text_tooltip(pill_tooltip))
                .bg(if can_reply {
                    palette.surface2
                } else {
                    palette.surface1
                })
                .border_color(if can_reply {
                    palette.border.opacity(0.85)
                } else {
                    palette.border.opacity(0.5)
                })
                .when(!can_reply, |el| el.opacity(0.62))
                .when(can_reply, |el| {
                    el.cursor_pointer()
                        .hover(|s| {
                            s.bg(palette.surface3)
                                .border_color(palette.accent.opacity(0.6))
                        })
                        .on_click(move |_, window, cx| {
                            if let Some(dismiss) = &dismiss_reply {
                                dismiss(window, cx);
                            }
                            let _ = weak_reply.update(cx, |view, cx| {
                                view.open_reply_composer(None, None, window, cx);
                            });
                        })
                })
                .child(
                    Icon::new(if can_reply {
                        LucideIcon::Pencil
                    } else {
                        LucideIcon::Lock
                    })
                    .size(px(13.5))
                    .text_color(if can_reply {
                        palette.text_secondary
                    } else {
                        palette.text_muted
                    }),
                )
                .child(
                    div()
                        .text_size(px(12.5))
                        .font_medium()
                        .text_color(if can_reply {
                            palette.text_primary
                        } else {
                            palette.text_muted
                        })
                        .truncate()
                        .child(pill_label),
                )
        })
        .child(
            h_flex()
                .w_full()
                .items_center()
                .gap_1p5()
                .child(render_rail_toggle_tile(
                    "rail-ai-summarize-btn",
                    LucideIcon::Sparkles,
                    if model.ai_session_loading {
                        "总结中..."
                    } else {
                        "AI 总结"
                    },
                    model.ai_session_loading,
                    "打开 AI 助手并直接总结本帖核心内容",
                    palette,
                    move |_, window, cx| {
                        if let Some(dismiss) = &dismiss_ai_sum {
                            dismiss(window, cx);
                        }
                        let _ = weak_ai_sum.update(cx, |view, cx| {
                            view.open_ai_assistant_and_summarize(Some(window), cx);
                        });
                    },
                ))
                .child(render_rail_toggle_tile(
                    "rail-ai-assistant-btn",
                    LucideIcon::Bot,
                    "AI 助手",
                    model.ai_drawer_open,
                    "打开 AI 助手抽屉自由对话",
                    palette,
                    move |_, window, cx| {
                        if let Some(dismiss) = &dismiss_ai_chat {
                            dismiss(window, cx);
                        }
                        let _ = weak_ai_chat.update(cx, |view, cx| {
                            view.open_ai_assistant_overlay(true, Some(window), cx);
                        });
                    },
                )),
        )
        // 2×2 状态开关网格
        .child(
            h_flex()
                .w_full()
                .items_center()
                .gap_1p5()
                .child(render_rail_toggle_tile(
                    "rail-action-only-op",
                    LucideIcon::User,
                    "只看楼主",
                    model.only_op_filter,
                    if model.only_op_filter {
                        "点击恢复显示全部楼层"
                    } else if model.op_username_known {
                        "仅查看楼主发布的楼层"
                    } else {
                        "当前话题暂未获取到题主信息，不可筛选"
                    },
                    palette,
                    move |_, _, cx| {
                        let _ = weak_only_op.update(cx, |view, cx| {
                            view.toggle_only_op(cx);
                        });
                    },
                ))
                .child(render_rail_toggle_tile(
                    "rail-action-nested-view",
                    LucideIcon::Layers,
                    if model.nested_view_enabled {
                        "树形视图"
                    } else {
                        "平铺视图"
                    },
                    model.nested_view_enabled,
                    "切换树形嵌套回复视图与时间序平铺视图",
                    palette,
                    move |_, _, cx| {
                        let _ = weak_nested.update(cx, |view, cx| {
                            view.toggle_nested_view(cx);
                        });
                    },
                )),
        )
        .child(
            h_flex()
                .w_full()
                .items_center()
                .gap_1p5()
                .child(render_rail_toggle_tile(
                    "rail-action-focus-reading",
                    LucideIcon::BookOpen,
                    "纯净阅读",
                    model.focus_reading_mode,
                    if model.focus_reading_mode {
                        "点击退出纯净阅读模式"
                    } else {
                        "开启纯净专注阅读模式"
                    },
                    palette,
                    move |_, _, cx| {
                        let _ = weak_focus.update(cx, |view, cx| {
                            view.toggle_focus_reading_mode(cx);
                        });
                    },
                ))
                .child(render_rail_toggle_tile(
                    "rail-action-notif-level",
                    LucideIcon::Bell,
                    model.notif_label,
                    model.notif_active,
                    "点击循环切换话题通知级别（免打扰/常规/追踪中/特别关注）",
                    palette,
                    move |_, _, cx| {
                        let _ = weak_notif.update(cx, |view, cx| {
                            view.cycle_topic_notification_level(cx);
                        });
                    },
                )),
        )
        // 底部 5 图标工具栏
        .child(
            h_flex()
                .w_full()
                .pt_2()
                .border_t_1()
                .border_color(palette.border.opacity(0.65))
                .items_center()
                .justify_between()
                .gap_1()
                .child(render_rail_bottom_icon(
                    "rail-bookmark-btn",
                    Icon::new(LucideIcon::Bookmark).size(px(15.)),
                    if model.bookmarked {
                        "取消话题书签"
                    } else {
                        "收藏该话题"
                    },
                    model.bookmarked,
                    false,
                    palette,
                    move |_, _, cx| {
                        let _ = weak_bm.update(cx, |view, cx| {
                            view.toggle_topic_bookmark(cx);
                        });
                    },
                ))
                .child(render_rail_bottom_icon(
                    "rail-read-later-btn",
                    Icon::new(LucideIcon::Clock).size(px(15.)),
                    if model.read_later_active {
                        "移出稍后阅读"
                    } else {
                        "加入稍后阅读"
                    },
                    model.read_later_active,
                    false,
                    palette,
                    move |_, _, cx| {
                        let title = topic_title.clone();
                        let slug = topic_slug.clone();
                        let _ = weak_rl.update(cx, |view, cx| {
                            view.toggle_read_later_topic(topic_id, &title, &slug, cx);
                        });
                    },
                ))
                .child(render_rail_bottom_icon(
                    "rail-action-refresh",
                    Icon::new(IconName::RefreshCw).size(px(15.)),
                    "刷新当前话题内容",
                    false,
                    model.detail_loading,
                    palette,
                    move |_, _, cx| {
                        let _ = weak_refresh.update(cx, |view, cx| {
                            if !view.detail_loading {
                                view.refresh_current_topic(cx);
                            }
                        });
                    },
                ))
                .child(render_rail_bottom_icon(
                    "rail-copy-btn",
                    Icon::new(LucideIcon::Link2).size(px(15.)),
                    "复制话题链接",
                    false,
                    false,
                    palette,
                    move |_, _, cx| {
                        let _ = weak_copy.update(cx, |view, cx| {
                            view.copy_current_topic_url(cx);
                        });
                    },
                ))
                .child(render_rail_bottom_icon(
                    "rail-export-btn",
                    Icon::new(LucideIcon::Download).size(px(15.)),
                    "导出文章 (Markdown / HTML / PDF)",
                    false,
                    false,
                    palette,
                    {
                        move |_, _, cx| {
                            let _ = weak_export.update(cx, |view, cx| {
                                view.open_export_overlay(cx);
                            });
                        }
                    },
                ))
                .child(render_rail_bottom_icon(
                    "rail-browser-btn",
                    Icon::new(IconName::ExternalLink).size(px(15.)),
                    "在浏览器中打开话题原文",
                    false,
                    false,
                    palette,
                    move |_, _, cx| {
                        let url = topic_web_url.clone();
                        let _ = weak_browser.update(cx, |view, cx| {
                            view.open_external_link(&url, "话题原文 - Linux.do", cx);
                        });
                    },
                )),
        );

    if single_scroll {
        div()
            .id("reading-rail-scroll")
            .w_full()
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .child(
                v_flex()
                    .w_full()
                    .gap_2p5()
                    .child(header_bar)
                    .child(center_card)
                    .child(bottom_dock),
            )
            .into_any_element()
    } else {
        v_flex()
            .w_full()
            .when(model.rail_toc_tab, |el| el.flex_1().min_h_0())
            .gap_2p5()
            .child(header_bar)
            .child(center_card)
            .child(bottom_dock)
            .into_any_element()
    }
}

fn render_rail_toggle_tile(
    id: &'static str,
    icon: LucideIcon,
    label: &'static str,
    active: bool,
    tooltip: &'static str,
    palette: &ClaudePalette,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    h_flex()
        .id(id)
        .flex_1()
        .min_w_0()
        .px_2()
        .py_1p5()
        .rounded(px(8.))
        .cursor_pointer()
        .tooltip(build_text_tooltip(tooltip))
        .border_1()
        .items_center()
        .justify_center()
        .gap_1()
        .bg(if active {
            palette.accent_soft
        } else {
            palette.surface1
        })
        .border_color(if active {
            palette.accent.opacity(0.6)
        } else {
            palette.border
        })
        .text_size(px(12.))
        .text_color(if active {
            palette.accent
        } else {
            palette.text_secondary
        })
        .when(active, |el| el.font_medium())
        .hover(|s| s.bg(palette.surface2).border_color(palette.accent.opacity(0.5)))
        .on_click(on_click)
        .child(Icon::new(icon).size(px(13.)).flex_shrink_0())
        .child(div().truncate().child(label))
}

fn render_rail_bottom_icon(
    id: &'static str,
    icon: Icon,
    tooltip: &'static str,
    active: bool,
    disabled: bool,
    palette: &ClaudePalette,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    div()
        .id(id)
        .flex_1()
        .py_1p5()
        .rounded(px(8.))
        .tooltip(build_text_tooltip(tooltip))
        .flex()
        .items_center()
        .justify_center()
        .bg(if active {
            palette.accent_soft
        } else {
            rgba(0x00000000).into()
        })
        .text_color(if disabled {
            palette.text_muted.opacity(0.45)
        } else if active {
            palette.accent
        } else {
            palette.text_muted
        })
        .when(!disabled, |el| {
            el.cursor_pointer()
                .hover(|s| s.bg(palette.surface1).text_color(palette.text_primary))
                .on_click(on_click)
        })
        .child(icon)
}

fn resolve_post_link_url(raw_url: &str, site_origin: &str) -> String {
    let trimmed = raw_url.trim();
    if trimmed.starts_with("//") {
        let scheme = site_origin.split("://").next().unwrap_or("https");
        format!("{scheme}:{trimmed}")
    } else if trimmed.starts_with('/') {
        format!("{site_origin}{trimmed}")
    } else {
        trimmed.to_string()
    }
}

fn normalize_url_for_image_match(raw: &str, strip_query: bool, site_origin: &str) -> String {
    let resolved = resolve_post_link_url(raw, site_origin);
    let no_frag = resolved.split('#').next().unwrap_or(&resolved);
    let core = if strip_query {
        no_frag.split('?').next().unwrap_or(no_frag)
    } else {
        no_frag
    };
    core.trim_end_matches('/').to_string()
}

fn match_post_image_index(
    resolved_url: &str,
    post_images: &[PostImage],
    site_origin: &str,
) -> Option<usize> {
    if post_images.is_empty() {
        return None;
    }
    let exact_target = normalize_url_for_image_match(resolved_url, false, site_origin);
    if let Some(idx) = post_images.iter().position(|item| {
        normalize_url_for_image_match(&item.full_url, false, site_origin)
            .eq_ignore_ascii_case(&exact_target)
            || normalize_url_for_image_match(&item.src, false, site_origin)
                .eq_ignore_ascii_case(&exact_target)
    }) {
        return Some(idx);
    }
    let path_target = normalize_url_for_image_match(resolved_url, true, site_origin);
    if path_target.is_empty() {
        return None;
    }
    post_images.iter().position(|item| {
        normalize_url_for_image_match(&item.full_url, true, site_origin)
            .eq_ignore_ascii_case(&path_target)
            || normalize_url_for_image_match(&item.src, true, site_origin)
                .eq_ignore_ascii_case(&path_target)
    })
}

/// 判断点击的正文链接是否指向可直接打开原生灯箱查看的图片地址。
pub(crate) fn is_probable_image_url(raw_url: &str) -> bool {
    let resolved = resolve_post_link_url(raw_url, SITE_ORIGIN);
    let lower = resolved.to_ascii_lowercase();
    if !(lower.starts_with("https://") || lower.starts_with("http://")) {
        return false;
    }
    let no_frag = lower.split('#').next().unwrap_or(&lower);
    let path = no_frag.split('?').next().unwrap_or(no_frag);
    if path.contains("/images/emoji/")
        || path.contains("/emoji/")
        || path.contains("/user_avatar/")
        || path.contains("/letter_avatar")
        || path.ends_with("transparent.png")
    {
        return false;
    }
    let has_img_ext = [
        ".png", ".jpg", ".jpeg", ".gif", ".webp", ".avif", ".bmp", ".svg", ".ico",
    ]
    .iter()
    .any(|ext| path.ends_with(ext));
    let is_discourse_upload_img = path.contains("/uploads/default/original/")
        || path.contains("/uploads/default/optimized/")
        || path.contains("ldstatic.com/original/")
        || path.contains("ldstatic.com/optimized/");
    has_img_ext || is_discourse_upload_img
}

fn reaction_unicode_emoji(id: &str) -> Option<&'static str> {
    let key = id.trim().trim_matches(':').to_ascii_lowercase();
    match key.as_str() {
        "heart" | "red_heart" => Some("❤️"),
        "+1" | "thumbsup" | "thumbs_up" => Some("👍"),
        "-1" | "thumbsdown" | "thumbs_down" => Some("👎"),
        "laughing" | "satisfied" => Some("😄"),
        "joy" | "face_with_tears_of_joy" => Some("😂"),
        "rofl" | "rolling_on_the_floor_laughing" => Some("🤣"),
        "tada" | "party_popper" => Some("🎉"),
        "thinking" | "thinking_face" => Some("🤔"),
        "eyes" => Some("👀"),
        "clap" | "clapping_hands" => Some("👏"),
        "rocket" => Some("🚀"),
        "hugs" | "hugging_face" => Some("🤗"),
        "open_mouth" | "face_with_open_mouth" => Some("😮"),
        "cry" | "crying_face" => Some("😢"),
        "sob" | "loudly_crying_face" => Some("😭"),
        "angry" | "rage" => Some("😠"),
        "100" => Some("💯"),
        "fire" => Some("🔥"),
        "pray" | "folded_hands" => Some("🙏"),
        "exploding_head" | "mind_blown" => Some("🤯"),
        "poop" | "hankey" => Some("💩"),
        "saluting_face" => Some("🫡"),
        "melting_face" => Some("🫠"),
        "woozy_face" | "distorted_face" => Some("🥴"),
        "sunglasses" => Some("😎"),
        "heart_eyes" => Some("😍"),
        "star_struck" => Some("🤩"),
        "partying_face" => Some("🥳"),
        "sweat_smile" => Some("😅"),
        "wink" => Some("😉"),
        "blush" => Some("😊"),
        "slightly_smiling_face" => Some("🙂"),
        "smile" | "grinning" | "grin" => Some("😁"),
        "upside_down_face" => Some("🙃"),
        "skull" => Some("💀"),
        "ghost" => Some("👻"),
        "sparkles" => Some("✨"),
        "ok_hand" => Some("👌"),
        "muscle" => Some("💪"),
        "handshake" => Some("🤝"),
        "1st_place_medal" | "trophy" => Some("🏆"),
        "question" => Some("❓"),
        "exclamation" | "heavy_exclamation_mark" => Some("❗"),
        "white_check_mark" | "check" => Some("✅"),
        "x" => Some("❌"),
        "warning" => Some("⚠️"),
        "bulb" => Some("💡"),
        "coffee" => Some("☕"),
        "beer" => Some("🍺"),
        "dog" => Some("🐶"),
        "cat" => Some("🐱"),
        "man_shrugging" | "woman_shrugging" | "shrug" => Some("🤷"),
        "relieved" => Some("😌"),
        "sleepy" | "sleeping" => Some("😴"),
        "stuck_out_tongue" | "stuck_out_tongue_winking_eye" => Some("😜"),
        _ => None,
    }
}

/// 渲染表情回应图形：标准常用 ID 用高精度 Unicode 图标展示，其余表情回退加载站点 Noto Emoji 图像。
pub(crate) fn render_reaction_glyph(id: &str, glyph_size: Pixels, site_origin: &str) -> AnyElement {
    if let Some(ch) = reaction_unicode_emoji(id) {
        return div()
            .text_size(glyph_size)
            .line_height(glyph_size)
            .child(ch)
            .into_any_element();
    }
    let clean = id.trim().trim_matches(':');
    let path_name = if let Some((base, tone)) = clean.split_once(":t")
        && matches!(tone, "1" | "2" | "3" | "4" | "5" | "6")
    {
        format!("{base}/{tone}")
    } else {
        clean.to_string()
    };
    let url = format!("{site_origin}/images/emoji/noto/{path_name}.png?v=16");
    img(url)
        .w(glyph_size)
        .h(glyph_size)
        .object_fit(ObjectFit::Contain)
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognizes_post_image_urls_and_matches_lightbox_index() {
        assert!(is_probable_image_url(
            "https://cdn3.ldstatic.com/original/4X/3/b/2/3b2451c3ae2148204969f12da746773f70ec313c.jpeg"
        ));
        assert!(is_probable_image_url("/uploads/default/original/1X/a.png?v=1"));
        assert!(!is_probable_image_url("https://linux.do/images/emoji/noto/heart.png"));
        assert!(!is_probable_image_url("https://linux.do/user_avatar/linux.do/alice/48/1.png"));
        assert!(!is_probable_image_url("https://linux.do/t/topic/12345"));

        let imgs = vec![
            PostImage {
                src: "https://linux.do/uploads/default/optimized/1X/a_thumb.png".into(),
                full_url: "https://linux.do/uploads/default/original/1X/a.png".into(),
                alt: "first".into(),
            },
            PostImage {
                src: "https://cdn3.ldstatic.com/optimized/4X/b_thumb.jpeg".into(),
                full_url: "https://cdn3.ldstatic.com/original/4X/b.jpeg".into(),
                alt: "second".into(),
            },
        ];
        assert_eq!(
            match_post_image_index(
                "https://cdn3.ldstatic.com/original/4X/b.jpeg",
                &imgs,
                SITE_ORIGIN,
            ),
            Some(1)
        );
        assert_eq!(
            match_post_image_index(
                "https://linux.do/uploads/default/optimized/1X/a_thumb.png?w=800",
                &imgs,
                SITE_ORIGIN,
            ),
            Some(0)
        );
        assert_eq!(
            match_post_image_index("https://example.com/other.png", &imgs, SITE_ORIGIN),
            None
        );
    }

    fn make_test_rendered_post(
        id: u64,
        post_number: u32,
        username: &str,
        created_at: &str,
    ) -> RenderedPost {
        RenderedPost {
            post: TopicPost {
                id,
                post_number,
                post_type: 1,
                user_id: None,
                username: username.to_string(),
                name: None,
                avatar_url: None,
                cooked: "<p>body</p>".to_string(),
                created_at: created_at.to_string(),
                updated_at: created_at.to_string(),
                like_count: 0,
                liked: false,
                bookmarked: false,
                bookmark_id: None,
                reactions: vec![],
                current_user_reaction: None,
                can_edit: false,
                raw: None,
                reply_count: 0,
                reply_to_post_number: None,
                reply_to_user: None,
                moderator: false,
                admin: false,
                accepted_answer: false,
                read: true,
                ios_device_name: None,
                boosts: vec![],
                boosts_loaded: false,
                can_boost: false,
                can_boost_loaded: false,
                deleted_at: None,
                hidden: false,
                polls: vec![],
                polls_votes: HashMap::new(),
                version: 1,
                ..Default::default()
            },
            clean_html: SharedString::from("<p>body</p>"),
            content_blocks: vec![],
            toc_entries: vec![],
            images: vec![],
            code_blocks: vec![],
        }
    }

    fn make_test_topic_detail(id: u64, created_at: &str) -> TopicDetailData {
        TopicDetailData {
            id,
            title: "Test Topic".to_string(),
            slug: "test-topic".to_string(),
            category_id: 1,
            posts_count: 10,
            last_read_post_number: None,
            highest_post_number: 10,
            views: 100,
            like_count: 5,
            participant_count: 2,
            participants: vec![],
            created_by_user_id: None,
            created_by_username: None,
            created_by_name: None,
            notification_level: 1,
            bookmarked: false,
            bookmark_id: None,
            draft_sequence: 0,
            created_at: created_at.to_string(),
            last_posted_at: created_at.to_string(),
            closed: false,
            archived: false,
            has_accepted_answer: false,
            tags: vec![],
            tag_items: vec![],
            stream_post_ids: vec![],
            is_mega_topic: false,
            stream_last_id: None,
            posts: vec![],
            ..Default::default()
        }
    }

    fn make_test_topic_item(id: u64, author_username: &str) -> TopicListItem {
        TopicListItem {
            id,
            title: "Test Topic".to_string(),
            slug: "test-topic".to_string(),
            category_id: 1,
            posts_count: 10,
            reply_count: 9,
            views: 100,
            like_count: 5,
            excerpt: None,
            created_at: "2026-01-01T00:00:00Z".to_string(),
            last_posted_at: "2026-01-01T00:00:00Z".to_string(),
            bumped_at: None,
            author_username: author_username.to_string(),
            author_name: None,
            author_avatar_url: None,
            op_username: None,
            last_poster_username: None,
            pinned: false,
            closed: false,
            archived: false,
            unseen: false,
            unread_posts: 0,
            new_posts: 0,
            last_read_post_number: None,
            highest_post_number: 10,
            notification_level: None,
            has_accepted_answer: false,
            tags: vec![],
            jump_post_number: None,
        }
    }

    #[test]
    fn reading_rail_responsive_width_and_single_scroll_breakpoints() {
        assert_eq!(
            resolve_reading_rail_layout_mode(1024.0),
            ReadingRailLayoutMode::Wide(272)
        );
        assert_eq!(
            resolve_reading_rail_layout_mode(840.0),
            ReadingRailLayoutMode::Compact(248)
        );
        assert_eq!(
            resolve_reading_rail_layout_mode(720.0),
            ReadingRailLayoutMode::Compact(232)
        );
        assert_eq!(
            resolve_reading_rail_layout_mode(558.0),
            ReadingRailLayoutMode::AutoCollapsed
        );

        assert!(should_use_single_scroll_reading_rail(500.0));
        assert!(!should_use_single_scroll_reading_rail(560.0));

        assert!((compute_timeline_thumb_top(324.0, 24.0, 0.0) - 0.0).abs() < 0.01);
        assert!((compute_timeline_thumb_top(324.0, 24.0, 0.5) - 150.0).abs() < 0.01);
        assert!((compute_timeline_thumb_top(324.0, 24.0, 1.0) - 300.0).abs() < 0.01);

        // 验证长视口下轨道高度按楼层数阶梯封顶且短帖严格收紧为 112px
        assert!((compute_timeline_track_height(900.0, 1) - 112.0).abs() < 0.01);
        assert!((compute_timeline_track_height(900.0, 2) - 112.0).abs() < 0.01);
        assert!((compute_timeline_track_height(900.0, 8) - 168.0).abs() < 0.01);
        assert!((compute_timeline_track_height(900.0, 32) - 220.0).abs() < 0.01);
        assert!((compute_timeline_track_height(900.0, 200) - 272.0).abs() < 0.01);
        assert!((compute_timeline_track_height(500.0, 200) - 112.0).abs() < 0.01);

        // 验证窄窗浮层高度契约
        let pop_prog_h = compute_narrow_popover_height(900.0, false, 1, 0);
        assert!((520.0..=560.0).contains(&pop_prog_h));
        let pop_toc_small = compute_narrow_popover_height(900.0, true, 10, 1);
        assert!((526.0..=560.0).contains(&pop_toc_small));
        let pop_short_h = compute_narrow_popover_height(460.0, false, 10, 0);
        assert!(pop_short_h <= 350.0);
        assert!(should_use_single_scroll_reading_rail(pop_short_h - 20.0));
    }

    #[test]
    fn rail_top_date_prefers_detail_created_at_then_exact_first_post() {
        let mid_post = make_test_rendered_post(200, 15, "bob", "2026-12-01T00:00:00Z");
        let first_post = make_test_rendered_post(100, 1, "alice", "2026-01-01T00:00:00Z");

        assert_eq!(
            resolve_rail_top_date_label("2025-05-01T00:00:00Z", std::slice::from_ref(&mid_post)),
            format_relative_cn("2025-05-01T00:00:00Z")
        );
        assert_eq!(
            resolve_rail_top_date_label("", &[mid_post.clone(), first_post]),
            format_relative_cn("2026-01-01T00:00:00Z")
        );
        // 没有 #1 楼且 detail.created_at 为空时，不得拿第 15 楼的时间冒充首楼
        assert_eq!(resolve_rail_top_date_label("   ", &[mid_post]), "开头");
    }

    #[test]
    fn resolves_op_without_falling_back_to_arbitrary_first_rendered_post() {
        let detail = make_test_topic_detail(42, "2026-01-01T00:00:00Z");
        let post_50 = make_test_rendered_post(500, 50, "random_replier", "2026-02-01T00:00:00Z");
        let post_1 = make_test_rendered_post(100, 1, "real_op", "2026-01-01T00:00:00Z");

        // 既无 #1 也无匹配列表条目时返回 None，绝不拿 rendered_posts.first() 冒充题主
        assert_eq!(
            resolve_topic_op_username(&detail, std::slice::from_ref(&post_50), &[]),
            None
        );

        // 列表仅有展示作者 author_username（如关注流回帖作者/末次回复者）而 op_username 为空时，绝不冒充题主
        let untrusted_list = vec![make_test_topic_item(42, "list_replier")];
        assert_eq!(
            resolve_topic_op_username(&detail, std::slice::from_ref(&post_50), &untrusted_list),
            None
        );

        // 仅当列表显式给出可信 op_username 时才可作为题主回退
        let mut trusted_item = make_test_topic_item(42, "last_replier");
        trusted_item.op_username = Some("list_op".to_string());
        let list = vec![trusted_item];
        assert_eq!(
            resolve_topic_op_username(&detail, std::slice::from_ref(&post_50), &list),
            Some("list_op".to_string())
        );

        // 存在确切 #1 时以 #1 作者为准
        assert_eq!(
            resolve_topic_op_username(&detail, &[post_50.clone(), post_1.clone()], &list),
            Some("real_op".to_string())
        );

        // created_by_user_id 兜底：通过已加载楼层或参与者反查真实题主
        let mut detail_uid = make_test_topic_detail(42, "2026-01-01T00:00:00Z");
        detail_uid.created_by_user_id = Some(777);
        let mut post_by_uid = make_test_rendered_post(501, 51, "uid_op", "2026-02-01T00:00:00Z");
        post_by_uid.post.user_id = Some(777);
        assert_eq!(
            resolve_topic_op_username(&detail_uid, &[post_50.clone(), post_by_uid], &[]),
            Some("uid_op".to_string())
        );

        // 首位接入 detail.created_by_username（即使未加载 #1 且列表存在旧值，也优先采用）
        detail_uid.created_by_username = Some("api_created_by_op".to_string());
        assert_eq!(
            resolve_topic_op_username(&detail_uid, &[post_50, post_1], &list),
            Some("api_created_by_op".to_string())
        );
    }

    #[test]
    fn op_and_self_badges_follow_strict_rules_and_support_pure_black_theme() {
        // #1 主楼不贴「主」，#2+ 真实题主贴「主」
        assert!(!should_show_op_badge(1, "alice", Some("alice")));
        assert!(should_show_op_badge(2, "Alice", Some("alice")));
        assert!(!should_show_op_badge(2, "bob", Some("alice")));
        assert!(!should_show_op_badge(2, "alice", None));

        // 「我」严格依据 current_user 匹配（不依赖 can_edit），自己回自己帖两枚并存
        assert!(should_show_self_badge("Alice", Some("alice")));
        assert!(!should_show_self_badge("bob", Some("alice")));
        assert!(!should_show_self_badge("alice", None));

        // 自己作为题主在 #3 回复自己主题：同时满足「主」与「我」
        assert!(should_show_op_badge(3, "alice", Some("alice")));
        assert!(should_show_self_badge("alice", Some("alice")));

        for palette in [
            ClaudePalette::resolve_with_options(false, false),
            ClaudePalette::resolve_with_options(true, false),
            ClaudePalette::resolve_with_options(true, true),
        ] {
            let op_c = resolve_identity_badge_colors(PostIdentityBadgeKind::TopicOp, &palette);
            let self_c = resolve_identity_badge_colors(PostIdentityBadgeKind::CurrentUser, &palette);
            assert_ne!(op_c.2, palette.background);
            assert_ne!(self_c.2, palette.background);
            assert_ne!(op_c.2, self_c.2);
        }
    }

    #[test]
    fn post_link_click_mode_classifies_primary_middle_and_ignores_secondary() {
        assert_eq!(
            super::classify_post_link_button_flags(false, false),
            super::PostLinkClickMode::Primary
        );
        assert_eq!(
            super::classify_post_link_button_flags(true, false),
            super::PostLinkClickMode::MiddleBackground
        );
        assert_eq!(
            super::classify_post_link_button_flags(true, true),
            super::PostLinkClickMode::MiddleBackground
        );
        assert_eq!(
            super::classify_post_link_button_flags(false, true),
            super::PostLinkClickMode::Ignore
        );
    }

    #[test]
    fn post_edit_button_strictly_follows_can_edit_flag() {
        let mut own_uneditable = make_test_rendered_post(10, 2, "alice", "2026-01-01T00:00:00Z");
        own_uneditable.post.can_edit = false;
        assert!(!can_edit_topic_post(&own_uneditable.post));

        let mut editable = make_test_rendered_post(11, 3, "bob", "2026-01-01T00:00:00Z");
        editable.post.can_edit = true;
        assert!(can_edit_topic_post(&editable.post));
    }

    #[test]
    fn topic_reply_gate_enforces_closed_archived_and_permission_with_clear_labels() {
        let mut detail = make_test_topic_detail(100, "2026-01-01T00:00:00Z");
        detail.can_create_post = true;
        detail.closed = false;
        detail.archived = false;
        assert_eq!(resolve_topic_reply_gate(&detail), (true, "写下你的回复…", ""));

        detail.closed = true;
        detail.archived = true;
        let (allowed_closed, short_closed, full_closed) = resolve_topic_reply_gate(&detail);
        assert!(!allowed_closed);
        assert_eq!(short_closed, "话题已关闭");
        assert!(full_closed.contains("已关闭"));

        detail.closed = false;
        let (allowed_arch, short_arch, full_arch) = resolve_topic_reply_gate(&detail);
        assert!(!allowed_arch);
        assert_eq!(short_arch, "话题已归档");
        assert!(full_arch.contains("已归档"));

        detail.archived = false;
        detail.can_create_post = false;
        let (allowed_perm, short_perm, full_perm) = resolve_topic_reply_gate(&detail);
        assert!(!allowed_perm);
        assert_eq!(short_perm, "无回复权限");
        assert!(full_perm.contains("无权"));
    }

    #[test]
    fn slow_mode_and_topic_timer_formatters_produce_clear_chinese_summaries() {
        assert_eq!(format_slow_mode_banner_text(0, None), "");
        assert_eq!(
            format_slow_mode_banner_text(45, None),
            "慢速模式：每 45 秒可回复 1 次"
        );
        let slow_with_until =
            format_slow_mode_banner_text(300, Some("2026-12-10T00:00:00Z"));
        assert!(slow_with_until.contains("慢速模式：每 5 分钟（300 秒）可回复 1 次"));
        assert!(slow_with_until.contains("持续至"));

        let close_timer = TopicTimerInfo {
            status_type: "close".to_string(),
            duration_minutes: 1440,
            execute_at: Some("2026-12-09T12:00:00Z".to_string()),
            based_on_last_post: true,
            category_id: None,
        };
        let close_text = format_topic_timer_banner_text(&close_timer, None);
        assert!(close_text.contains("定时自动关闭"));
        assert!(close_text.contains("预计"));
        assert!(close_text.contains("基于最后回复"));

        let publish_timer = TopicTimerInfo {
            status_type: "publish_to_category".to_string(),
            duration_minutes: 120,
            execute_at: None,
            based_on_last_post: false,
            category_id: Some(8),
        };
        let publish_text = format_topic_timer_banner_text(&publish_timer, Some("开发调优"));
        assert_eq!(publish_text, "定时发布到「开发调优」 · 2 小时后执行");
    }

    #[test]
    fn pending_post_preview_handles_empty_short_and_multibyte_truncation() {
        assert_eq!(format_pending_post_preview("   \n ", 10), "（无正文内容）");
        assert_eq!(format_pending_post_preview("  正常回复正文  ", 20), "正常回复正文");
        assert_eq!(format_pending_post_preview("你好世界和平", 4), "你好世界…");
    }
}
