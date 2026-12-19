//! 按需浮层组件：分类/标签侧滑抽屉、频道下拉浮层、登录/账户卡片与右下角轻量 Toast。

use gpui_kit::{
    AnyElement, Bounds, ClipboardItem, Context, InteractiveElement as _, IntoElement, MouseButton,
    ParentElement as _, Pixels, Point, SharedString, StatefulInteractiveElement as _, Styled, Window,
    assets::IconName as LucideIcon,
    component::{
        Disableable as _, Icon, IconName, Sizable as _, StyledExt as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        input::{Input, Textarea},
        scroll::ScrollableElement as _,
        v_flex,
    },
    div, prelude::FluentBuilder as _, px, rgba,
};
use linuxdo_core::{
    ForumSite,
    time::{format_relative_cn, timestamp_to_rfc3339_utc},
};
use linuxdo_discourse::{DEFAULT_FLAG_REASONS, TopicFeedFilter};

use super::{
    components::{
        build_text_tooltip, render_category_mark_or_square, render_loading_spinner,
        render_round_avatar, render_site_favicon, render_tag_initial_badge,
    },
    detail::{QUICK_REACTIONS, render_reaction_glyph},
};
use crate::{
    crypto_toolbox::CryptoAlgorithmKind,
    theme::{ClaudePalette, resolve_category_color},
    workspace::{
        BoostHoverCardState, ComposerMode, MergedDraftListItem, OrderedCategory,
        PendingComposerSwitchAction, PostContextMenuState, ToastLevel, WorkspaceTabKind,
        WorkspaceView,
    },
};

/// 截断长文本用于弹窗与队列卡片预览，按字符数安全切片避免 UTF-8 边界截断。
fn truncate_chars_preview(text: &str, max_chars: usize) -> String {
    let trimmed = text.trim();
    let mut out = String::new();
    for (idx, ch) in trimmed.chars().enumerate() {
        if idx >= max_chars {
            out.push('…');
            return out;
        }
        out.push(ch);
    }
    out
}

/// 基于当前视口宽高动态计算右键菜单/浮层的位置：
/// 默认锚定鼠标右下侧，仅当右侧或底侧超出可视边缘时才向左侧或上方翻转。
pub(crate) fn compute_popup_position(
    anchor_x: f32,
    anchor_y: f32,
    menu_w: f32,
    menu_h: f32,
    viewport_w: f32,
    viewport_h: f32,
    margin: f32,
) -> (f32, f32) {
    const CURSOR_OFFSET: f32 = 4.0;
    let safe_w = viewport_w.max(menu_w + margin * 2.0);
    let safe_h = viewport_h.max(menu_h + margin * 2.0);

    let mut x = anchor_x + CURSOR_OFFSET;
    if x + menu_w > safe_w - margin {
        x = anchor_x - menu_w - CURSOR_OFFSET;
    }

    let mut y = anchor_y + CURSOR_OFFSET;
    if y + menu_h > safe_h - margin {
        y = anchor_y - menu_h - CURSOR_OFFSET;
    }

    let max_x = (safe_w - menu_w - margin).max(margin);
    let max_y = (safe_h - menu_h - margin).max(margin);
    (x.clamp(margin, max_x), y.clamp(margin, max_y))
}

/// 计算站点切换菜单浮层在主内容区（34px 标题栏下方）的对齐位置：
/// 水平方向固定对齐 `titlebar-site-switch-btn` 左缘附近（不随左侧导航栏展开/收起偏移），
/// 垂直方向紧贴标题栏下沿并钳位到当前视口安全范围内。
pub(crate) fn compute_site_menu_popover_position(
    overlay_w: f32,
    overlay_h: f32,
    is_macos: bool,
) -> (f32, f32) {
    const POPOVER_W: f32 = 248.0;
    const POPOVER_EST_H: f32 = 176.0;
    const MARGIN: f32 = 8.0;
    const TOP_OFFSET: f32 = 4.0;
    // `views/mod.rs` 中 `titlebar-site-switch-btn` 位于标题栏左侧：
    // TitleBar 左内边距（非 macOS 12px / macOS 80px）+ 18px 图标 + 8px 间距 + ~118px 标题 + 8px 间距 ≈ 164px（macOS ≈ 232px）
    let anchor_x: f32 = if is_macos { 226.0 } else { 158.0 };
    let max_x = (overlay_w - POPOVER_W - MARGIN).max(MARGIN);
    let max_y = (overlay_h - POPOVER_EST_H - MARGIN).max(TOP_OFFSET);
    (
        anchor_x.clamp(MARGIN, max_x),
        TOP_OFFSET.clamp(TOP_OFFSET, max_y),
    )
}

impl WorkspaceView {
    /// 按需叠加在主工作区容器内的所有浮层。
    pub(crate) fn render_overlays(&self, window: &mut Window, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let palette = *cx.global::<ClaudePalette>();
        let viewport = window.viewport_size();
        let overlay_w = f32::from(viewport.width).max(320.0);
        let overlay_h = (f32::from(viewport.height) - 34.0).max(240.0);
        let mut layers: Vec<AnyElement> = Vec::new();

        if self.feed_menu_open {
            layers.push(self.render_feed_menu_overlay(&palette, cx));
        }

        if self.site_menu_open {
            layers.push(self.render_site_menu_overlay(&palette, overlay_w, overlay_h, cx));
        }

        if self.drawer_open {
            layers.push(self.render_category_drawer_overlay(&palette, cx));
        }

        if let Some(notifs) = self.render_notifications_overlay(&palette, cx) {
            layers.push(notifs);
        }

        if let Some(bookmarks) = self.render_bookmarks_overlay(&palette, cx) {
            layers.push(bookmarks);
        }

        if let Some(read_later) = self.render_read_later_overlay(&palette, cx) {
            layers.push(read_later);
        }

        if let Some(chat) = self.render_chat_overlay(&palette, cx) {
            layers.push(chat);
        }

        if let Some(composer) = self.render_composer_overlay(&palette, cx) {
            layers.push(composer);
        }

        if let Some(quoted) = self.render_quoted_post_preview_overlay(&palette, cx) {
            layers.push(quoted);
        }

        if let Some(lightbox) = self.render_lightbox_overlay(&palette, cx) {
            layers.push(lightbox);
        }

        if let Some((tab_kind, pos)) = &self.tab_context_menu {
            layers.push(self.render_tab_context_menu_overlay(
                tab_kind,
                *pos,
                overlay_w,
                overlay_h,
                &palette,
                cx,
            ));
        }

        if let Some((cat_id, pos)) = self.rail_cat_context_menu {
            layers.push(self.render_rail_cat_context_menu_overlay(
                cat_id,
                pos,
                overlay_w,
                overlay_h,
                &palette,
                cx,
            ));
        }

        if let Some((tag_name, pos)) = self.rail_tag_context_menu.clone() {
            layers.push(self.render_rail_tag_context_menu_overlay(
                tag_name,
                pos,
                overlay_w,
                overlay_h,
                &palette,
                cx,
            ));
        }

        if let Some((post_id, btn_bounds)) = self.hover_reaction_picker {
            layers.push(self.render_hover_reaction_picker_overlay(
                post_id,
                btn_bounds,
                overlay_w,
                overlay_h,
                &palette,
                cx,
            ));
        }

        if let Some(boost_hover) = self.boost_hover_card.as_ref() {
            layers.push(self.render_boost_hover_card_overlay(
                boost_hover,
                overlay_w,
                overlay_h,
                &palette,
                cx,
            ));
        }

        if let Some((post_id, post_no, pos)) = self.post_more_menu {
            layers.push(self.render_post_more_menu_overlay(
                post_id,
                post_no,
                pos,
                overlay_w,
                overlay_h,
                &palette,
                cx,
            ));
        }

        if let Some(ctx_menu) = self.post_context_menu.clone() {
            layers.push(self.render_post_context_menu_overlay(
                ctx_menu,
                overlay_w,
                overlay_h,
                &palette,
                cx,
            ));
        }

        if let Some(flag_dialog) = self.render_flag_post_dialog_overlay(&palette, cx) {
            layers.push(flag_dialog);
        }

        if let Some(boost_dialog) = self.render_boost_dialog_overlay(&palette, cx) {
            layers.push(boost_dialog);
        }

        if let Some(poll_dialog) = self.render_poll_builder_overlay(&palette, cx) {
            layers.push(poll_dialog);
        }

        if let Some(crypto_dialog) = self.render_crypto_dialog_overlay(&palette, cx) {
            layers.push(crypto_dialog);
        }

        if let Some(user_card) = self.render_user_card_overlay(&palette, cx) {
            layers.push(user_card);
        }

        if let Some(bm_dialog) = self.render_bookmark_dialog_overlay(&palette, cx) {
            layers.push(bm_dialog);
        }

        if let Some(rev_dialog) = self.render_post_revision_dialog_overlay(&palette, cx) {
            layers.push(rev_dialog);
        }

        if let Some(eco_oauth) = self.render_eco_oauth_dialog_overlay(&palette, cx) {
            layers.push(eco_oauth);
        }

        if let Some(dl_overlay) = self.render_downloads_overlay(&palette, cx) {
            layers.push(dl_overlay);
        }

        if let Some(export_overlay) = self.render_export_overlay(&palette, cx) {
            layers.push(export_overlay);
        }

        if let Some(pending_panel) = self.render_pending_posts_panel_overlay(&palette, cx) {
            layers.push(pending_panel);
        }

        if let Some(drafts_panel) = self.render_drafts_panel_overlay(&palette, cx) {
            layers.push(drafts_panel);
        }

        if let Some(confirm) = self.render_pending_delete_post_confirm_overlay(&palette, cx) {
            layers.push(confirm);
        }

        if let Some(confirm) = self.render_pending_withdraw_edit_confirm_overlay(&palette, cx) {
            layers.push(confirm);
        }

        if let Some(confirm) = self.render_pending_uncertain_resend_confirm_overlay(&palette, cx) {
            layers.push(confirm);
        }

        if let Some(confirm) = self.render_pending_draft_restore_confirm_overlay(&palette, cx) {
            layers.push(confirm);
        }

        if let Some(confirm) = self.render_pending_draft_conflict_submit_confirm_overlay(&palette, cx)
        {
            layers.push(confirm);
        }

        if let Some(confirm) = self.render_pending_composer_switch_confirm_overlay(&palette, cx) {
            layers.push(confirm);
        }

        if let Some(confirm) = self.render_pending_reply_cost_confirm_overlay(&palette, cx) {
            layers.push(confirm);
        }

        if let Some(confirm) = self.render_pending_unmodified_template_confirm_overlay(&palette, cx)
        {
            layers.push(confirm);
        }

        if let Some(confirm) = self.render_pending_close_composer_confirm_overlay(&palette, cx) {
            layers.push(confirm);
        }

        if let Some(toast) = self.render_floating_toast(&palette, cx) {
            layers.push(toast);
        }

        layers
    }

    fn render_site_menu_overlay(
        &self,
        palette: &ClaudePalette,
        overlay_w: f32,
        overlay_h: f32,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let (left_px, top_px) =
            compute_site_menu_popover_position(overlay_w, overlay_h, cfg!(target_os = "macos"));
        div()
            .id("site-menu-backdrop")
            .occlude()
            .absolute()
            .inset_0()
            .on_scroll(|_, _, cx| cx.stop_propagation())
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|view, _, _, cx| {
                    view.site_menu_open = false;
                    cx.notify();
                }),
            )
            .child(
                v_flex()
                    .id("site-menu-popover")
                    .occlude()
                    .absolute()
                    .left(px(left_px))
                    .top(px(top_px))
                    .w(px(248.))
                    .p_1p5()
                    .gap_1()
                    .rounded(px(10.))
                    .bg(palette.surface1)
                    .border_1()
                    .border_color(palette.border_strong)
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(
                        div()
                            .px_2()
                            .py_1()
                            .text_size(px(11.5))
                            .font_semibold()
                            .text_color(palette.text_muted)
                            .child("切换活跃社区站点（会话与数据相互独立）"),
                    )
                    .children(ForumSite::ALL.into_iter().enumerate().map(|(idx, site)| {
                        let active = self.active_site == site;
                        h_flex()
                            .id(("site-menu-item", idx))
                            .w_full()
                            .px_2p5()
                            .py_2()
                            .rounded(px(8.))
                            .cursor_pointer()
                            .items_center()
                            .justify_between()
                            .gap_2p5()
                            .bg(if active {
                                palette.accent_soft
                            } else {
                                rgba(0x00000000).into()
                            })
                            .hover(|s| s.bg(palette.surface2))
                            .on_click(cx.listener(move |view, _, _, cx| {
                                view.switch_site(site, cx);
                            }))
                            .child(
                                h_flex()
                                    .items_center()
                                    .gap_2p5()
                                    .min_w_0()
                                    .child(
                                        div()
                                            .p(px(1.5))
                                            .rounded_full()
                                            .border_1()
                                            .border_color(if active {
                                                palette.accent.opacity(0.65)
                                            } else {
                                                rgba(0x00000000).into()
                                            })
                                            .child(render_site_favicon(site, px(26.))),
                                    )
                                    .child(
                                        v_flex()
                                            .min_w_0()
                                            .gap(px(1.))
                                            .child(
                                                div()
                                                    .text_size(px(13.))
                                                    .font_semibold()
                                                    .text_color(if active {
                                                        palette.accent
                                                    } else {
                                                        palette.text_primary
                                                    })
                                                    .child(site.display_name()),
                                            )
                                            .child(
                                                div()
                                                    .text_size(px(11.))
                                                    .text_color(palette.text_muted)
                                                    .child(if site.supports_ld_ecosystem() {
                                                        format!("{} · 含 LD 生态", site.host())
                                                    } else {
                                                        format!("{} · Discourse 论坛", site.host())
                                                    }),
                                            ),
                                    ),
                            )
                            .when(active, |row| {
                                row.child(
                                    Icon::new(IconName::Check)
                                        .size(px(14.))
                                        .text_color(palette.accent),
                                )
                            })
                    })),
            )
            .into_any_element()
    }

    fn render_feed_menu_overlay(
        &self,
        palette: &ClaudePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let left_offset = self.rail_width() + px(42.);
        let feeds = [
            TopicFeedFilter::Latest,
            TopicFeedFilter::Top,
            TopicFeedFilter::New,
            TopicFeedFilter::Unread,
            TopicFeedFilter::Following,
        ];

        div()
            .id("feed-menu-backdrop")
            .occlude()
            .absolute()
            .inset_0()
            .on_scroll(|_, _, cx| cx.stop_propagation())
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|view, _, _, cx| {
                    view.feed_menu_open = false;
                    cx.notify();
                }),
            )
            .child(
                v_flex()
                    .id("feed-menu-popover")
                    .occlude()
                    .absolute()
                    .left(left_offset)
                    .top(px(44.))
                    .w(px(164.))
                    .p_1p5()
                    .gap_1()
                    .rounded(px(10.))
                    .bg(palette.surface1)
                    .border_1()
                    .border_color(palette.border_strong)
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .children(feeds.into_iter().map(|feed| {
                        let active = self.feed_filter == feed;
                        div()
                            .id(("feed-menu-item", feed as usize))
                            .w_full()
                            .px_2p5()
                            .py_1p5()
                            .rounded(px(6.))
                            .cursor_pointer()
                            .flex()
                            .items_center()
                            .justify_between()
                            .bg(if active {
                                palette.accent_soft
                            } else {
                                rgba(0x00000000).into()
                            })
                            .hover(|s| s.bg(palette.surface2))
                            .on_click(cx.listener(move |view, _, _, cx| {
                                view.feed_menu_open = false;
                                view.select_feed_filter(feed, cx);
                            }))
                            .child(
                                div()
                                    .text_size(px(13.5))
                                    .text_color(if active {
                                        palette.accent
                                    } else {
                                        palette.text_primary
                                    })
                                    .when(active, |el| el.font_semibold())
                                    .child(feed.display_name()),
                            )
                            .when(active, |row| {
                                row.child(
                                    Icon::new(IconName::Check)
                                        .size(px(14.))
                                        .text_color(palette.accent),
                                )
                            })
                    })),
            )
            .into_any_element()
    }

    fn render_category_drawer_overlay(
        &self,
        palette: &ClaudePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let rail_w = self.rail_width();

        div()
            .id("drawer-backdrop")
            .occlude()
            .absolute()
            .inset_0()
            .left(rail_w)
            .bg(rgba(0x00000044))
            .on_scroll(|_, _, cx| cx.stop_propagation())
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|view, _, _, cx| {
                    view.drawer_open = false;
                    cx.notify();
                }),
            )
            .child(
                v_flex()
                    .id("category-drawer-sheet")
                    .occlude()
                    .absolute()
                    .left(px(0.))
                    .top(px(0.))
                    .bottom(px(0.))
                    .w(px(312.))
                    .bg(palette.surface1)
                    .border_r_1()
                    .border_color(palette.border_strong)
                    .on_scroll(|_, _, cx| cx.stop_propagation())
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(
                        h_flex()
                            .px_3p5()
                            .py_2p5()
                            .items_center()
                            .justify_between()
                            .border_b_1()
                            .border_color(palette.border)
                            .child(
                                div()
                                    .text_size(px(15.5))
                                    .font_semibold()
                                    .text_color(palette.text_primary)
                                    .child("全部板块与热门标签"),
                            )
                            .child(
                                Button::new("close-drawer-btn")
                                    .ghost()
                                    .small()
                                    .icon(IconName::Close)
                                    .tooltip("关闭分类与标签抽屉 (Esc)")
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        view.drawer_open = false;
                                        cx.notify();
                                    })),
                            ),
                    )
                    .child(
                        div()
                            .relative()
                            .flex_1()
                            .min_h_0()
                            .w_full()
                            .overflow_hidden()
                            .child(
                                div()
                                    .id("drawer-content-scroll")
                                    .size_full()
                                    .overflow_y_scroll()
                                    .track_scroll(&self.drawer_scroll_handle)
                                    .child(
                                        v_flex()
                                            .p_3()
                                            .gap_4()
                                            .child(
                                                v_flex()
                                                    .gap_1()
                                                    .child(
                                                        div()
                                                            .px_2()
                                                            .text_size(px(13.))
                                                            .font_semibold()
                                                            .text_color(palette.text_muted)
                                                            .child("全部板块分类"),
                                                    )
                                                    .child(self.render_drawer_category_row(
                                                        None,
                                                        palette,
                                                        cx,
                                                    ))
                                                    .when(
                                                        self.ordered_categories.is_empty(),
                                                        |col| {
                                                            col.child(
                                                                div()
                                                                    .px_2p5()
                                                                    .py_1()
                                                                    .text_size(px(13.))
                                                                    .text_color(palette.text_muted)
                                                                    .child(if self.topics_loading {
                                                                        "正在加载分类..."
                                                                    } else {
                                                                        "暂无分类数据"
                                                                    }),
                                                            )
                                                        },
                                                    )
                                                    .children(
                                                        self.ordered_categories.iter().map(
                                                            |entry| {
                                                                self.render_drawer_category_row(
                                                                    Some(entry),
                                                                    palette,
                                                                    cx,
                                                                )
                                                            },
                                                        ),
                                                    ),
                                            )
                                            .when(!self.top_tags.is_empty(), |col| {
                                                col.child(
                                                    v_flex()
                                                        .gap_2()
                                                        .child(
                                                            h_flex()
                                                                .px_2()
                                                                .items_center()
                                                                .justify_between()
                                                                .child(
                                                                    div()
                                                                        .text_size(px(13.))
                                                                        .font_semibold()
                                                                        .text_color(
                                                                            palette.text_muted,
                                                                        )
                                                                        .child("热门标签"),
                                                                )
                                                                .when(
                                                                    self.selected_tag.is_some(),
                                                                    |hdr| {
                                                                        hdr.child(
                                                                            div()
                                                                                .id("drawer-clear-tag")
                                                                                .cursor_pointer()
                                                                                .text_size(px(13.))
                                                                                .text_color(palette.accent)
                                                                                .on_click(cx.listener(|view, _, _, cx| {
                                                                                    if let Some(tag) = view.selected_tag.clone() {
                                                                                        view.drawer_open = false;
                                                                                        view.toggle_tag_item(tag, cx);
                                                                                    }
                                                                                }))
                                                                                .child("清除"),
                                                                        )
                                                                    },
                                                                ),
                                                        )
                                                        .child(
                                                            h_flex().flex_wrap().gap_1p5().px_1().children(
                                                                self.top_tags.iter().enumerate().map(|(idx, tag)| {
                                                                    let active = self
                                                                        .selected_tag
                                                                        .as_ref()
                                                                        .is_some_and(|sel| sel.matches_tag(tag));
                                                                    let display = tag.display_name().to_string();
                                                                    let pinned = self.is_tag_pinned_in_rail(tag.storage_key())
                                                                        || self.is_tag_pinned_in_rail(&display);
                                                                    let tag_for_filter = tag.clone();
                                                                    let tag_for_pin = tag.clone();
                                                                    h_flex()
                                                                        .id(("drawer-tag-wrap", idx))
                                                                        .items_center()
                                                                        .gap_1()
                                                                        .pl_2p5()
                                                                        .pr_1p5()
                                                                        .py_1()
                                                                        .rounded_full()
                                                                        .bg(if active {
                                                                            palette.accent_soft
                                                                        } else {
                                                                            palette.surface2
                                                                        })
                                                                        .when(active, |el| {
                                                                            el.border_1().border_color(palette.accent)
                                                                        })
                                                                        .child(
                                                                            h_flex()
                                                                                .id(("drawer-tag", idx))
                                                                                .items_center()
                                                                                .gap_1()
                                                                                .cursor_pointer()
                                                                                .text_size(px(13.))
                                                                                .text_color(if active {
                                                                                    palette.accent
                                                                                } else {
                                                                                    palette.text_secondary
                                                                                })
                                                                                .on_click(cx.listener(move |view, _, _, cx| {
                                                                                    view.drawer_open = false;
                                                                                    view.toggle_tag_item(tag_for_filter.clone(), cx);
                                                                                }))
                                                                                .child(render_tag_initial_badge(
                                                                                    &display,
                                                                                    px(16.),
                                                                                    px(4.),
                                                                                    px(10.),
                                                                                    active,
                                                                                    palette,
                                                                                ))
                                                                                .child(format!("#{display}")),
                                                                        )
                                                                        .child(
                                                                            div()
                                                                                .id(("drawer-tag-pin", idx))
                                                                                .p(px(2.))
                                                                                .rounded_full()
                                                                                .cursor_pointer()
                                                                                .tooltip(build_text_tooltip(if pinned {
                                                                                    "取消固定到左侧快捷标签"
                                                                                } else {
                                                                                    "固定到左侧快捷标签"
                                                                                }))
                                                                                .bg(if pinned {
                                                                                    palette.accent_soft
                                                                                } else {
                                                                                    rgba(0x00000000).into()
                                                                                })
                                                                                .text_color(if pinned {
                                                                                    palette.accent
                                                                                } else {
                                                                                    palette.text_muted
                                                                                })
                                                                                .hover(|s| s.bg(palette.surface3).text_color(palette.text_primary))
                                                                                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                                                                    cx.stop_propagation();
                                                                                })
                                                                                .on_click(cx.listener(move |view, _, _, cx| {
                                                                                    cx.stop_propagation();
                                                                                    view.toggle_pin_quick_tag_item(&tag_for_pin, cx);
                                                                                }))
                                                                                .child(
                                                                                    Icon::new(if pinned {
                                                                                        LucideIcon::Pin
                                                                                    } else {
                                                                                        LucideIcon::PinOff
                                                                                    })
                                                                                    .size(px(11.5)),
                                                                                ),
                                                                        )
                                                                }),
                                                            ),
                                                        ),
                                                )
                                            }),
                                    ),
                            )
                            .vertical_scrollbar(&self.drawer_scroll_handle),
                    ),
            )
            .into_any_element()
    }

    fn render_drawer_category_row(
        &self,
        entry: Option<&OrderedCategory>,
        palette: &ClaudePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let (id_str, id_num, label, count, dot_color, target_category, is_child) = match entry {
            Some(item) => {
                let cat = &item.category;
                (
                    "drawer-cat-item",
                    cat.id as usize,
                    cat.name.clone(),
                    Some(cat.topic_count),
                    resolve_category_color(&cat.color, palette.dark),
                    Some(cat.id),
                    item.is_child,
                )
            }
            None => (
                "drawer-cat-all",
                0_usize,
                "全部分类".to_string(),
                None,
                palette.accent,
                None,
                false,
            ),
        };
        let active = self.selected_category_id == target_category;

        div()
            .id((id_str, id_num))
            .w_full()
            .py_1p5()
            .pr_2p5()
            .pl(if is_child { px(24.) } else { px(10.) })
            .rounded(px(8.))
            .cursor_pointer()
            .flex()
            .items_center()
            .justify_between()
            .gap_2()
            .bg(if active {
                palette.accent_soft
            } else {
                rgba(0x00000000).into()
            })
            .when(!active, |el| el.hover(|s| s.bg(palette.surface2)))
            .on_click(cx.listener(move |view, _, _, cx| {
                view.drawer_open = false;
                view.select_category(target_category, cx);
            }))
            .child(
                h_flex()
                    .items_center()
                    .gap_2()
                    .min_w_0()
                    .flex_1()
                    .child(
                        div()
                            .w(px(18.))
                            .h(px(18.))
                            .flex_shrink_0()
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(match entry {
                                Some(item) => {
                                    render_category_mark_or_square(&item.category, dot_color, px(16.))
                                }
                                None => div()
                                    .w(px(8.))
                                    .h(px(8.))
                                    .rounded_full()
                                    .bg(dot_color)
                                    .into_any_element(),
                            }),
                    )
                    .child(
                        div()
                            .text_size(px(13.5))
                            .truncate()
                            .text_color(if active {
                                palette.text_primary
                            } else {
                                palette.text_secondary
                            })
                            .when(active, |el| el.font_semibold())
                            .child(label),
                    ),
            )
            .when_some(count.filter(|&c| c > 0), |row, total| {
                row.child(
                    div()
                        .text_size(px(12.5))
                        .flex_shrink_0()
                        .text_color(if active {
                            palette.accent
                        } else {
                            palette.text_muted
                        })
                        .child(total.to_string()),
                )
            })
            .when_some(entry.map(|e| e.category.id), |row, cat_id| {
                let pinned = self.is_category_pinned_in_rail(cat_id);
                row.child(
                    div()
                        .id(("drawer-cat-pin", cat_id as usize))
                        .flex_shrink_0()
                        .p(px(4.))
                        .rounded(px(6.))
                        .cursor_pointer()
                        .tooltip(build_text_tooltip(if pinned {
                            "取消固定常用分类"
                        } else {
                            "固定到侧边快捷分类"
                        }))
                        .bg(if pinned {
                            palette.accent_soft
                        } else {
                            rgba(0x00000000).into()
                        })
                        .text_color(if pinned {
                            palette.accent
                        } else {
                            palette.text_muted
                        })
                        .hover(|s| s.bg(palette.surface3).text_color(palette.text_primary))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| {
                            cx.stop_propagation();
                        })
                        .on_click(cx.listener(move |view, _, _, cx| {
                            cx.stop_propagation();
                            view.toggle_pin_quick_category(cat_id, cx);
                        }))
                        .child(
                            Icon::new(if pinned {
                                LucideIcon::Pin
                            } else {
                                LucideIcon::PinOff
                            })
                            .size(px(13.)),
                        ),
                )
            })
            .into_any_element()
    }

    fn render_context_menu_item(
        id: &'static str,
        icon: Icon,
        label: impl Into<SharedString>,
        danger: bool,
        palette: &ClaudePalette,
        on_click: impl Fn(&gpui_kit::ClickEvent, &mut gpui_kit::Window, &mut gpui_kit::App) + 'static,
    ) -> AnyElement {
        Self::render_context_menu_item_with_state(id, icon, label, danger, None, palette, on_click)
    }

    fn render_context_menu_item_with_state(
        id: &'static str,
        icon: Icon,
        label: impl Into<SharedString>,
        danger: bool,
        disabled_reason: Option<&'static str>,
        palette: &ClaudePalette,
        on_click: impl Fn(&gpui_kit::ClickEvent, &mut gpui_kit::Window, &mut gpui_kit::App) + 'static,
    ) -> AnyElement {
        let is_disabled = disabled_reason.is_some();
        let text_col = if is_disabled {
            palette.text_muted.opacity(0.6)
        } else if danger {
            palette.error
        } else {
            palette.text_primary
        };
        let mut item = div()
            .id(id)
            .w_full()
            .px_2p5()
            .py_1p5()
            .rounded(px(6.))
            .flex()
            .items_center()
            .gap_2()
            .child(icon.size(px(13.5)).text_color(text_col))
            .child(
                div()
                    .text_size(px(13.))
                    .text_color(text_col)
                    .child(label.into()),
            );
        if let Some(reason) = disabled_reason {
            item = item.tooltip(build_text_tooltip(reason));
        } else {
            item = item
                .cursor_pointer()
                .hover(|s| s.bg(palette.surface2))
                .on_click(on_click);
        }
        item.into_any_element()
    }

    fn render_tab_context_menu_overlay(
        &self,
        kind: &WorkspaceTabKind,
        pos: Point<Pixels>,
        overlay_w: f32,
        overlay_h: f32,
        palette: &ClaudePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let is_topic = matches!(kind, WorkspaceTabKind::Topic(_));
        let is_pinned = self
            .open_tabs
            .iter()
            .find(|t| &t.kind == kind)
            .is_some_and(|t| t.pinned);
        let est_h = if is_topic { 126.0 } else { 88.0 };
        let (x, y) = compute_popup_position(
            f32::from(pos.x),
            f32::from(pos.y) - 34.0,
            188.0,
            est_h,
            overlay_w,
            overlay_h,
            8.0,
        );
        let left = px(x);
        let top = px(y);
        let kind_pin = kind.clone();
        let kind_close = kind.clone();
        let kind_others = kind.clone();

        div()
            .id("tab-ctx-backdrop")
            .occlude()
            .absolute()
            .inset_0()
            .on_scroll(|_, _, cx| cx.stop_propagation())
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|view, _, _, cx| {
                    view.close_tab_context_menu(cx);
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|view, _, _, cx| {
                    view.close_tab_context_menu(cx);
                }),
            )
            .child(
                v_flex()
                    .id("tab-ctx-popover")
                    .occlude()
                    .absolute()
                    .left(left)
                    .top(top)
                    .w(px(188.))
                    .p_1p5()
                    .gap_0p5()
                    .rounded(px(10.))
                    .bg(palette.surface1)
                    .border_1()
                    .border_color(palette.border_strong)
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .when(is_topic, |menu| {
                        let k = kind_pin.clone();
                        menu.child(Self::render_context_menu_item(
                            "tab-ctx-pin",
                            Icon::new(if is_pinned {
                                LucideIcon::PinOff
                            } else {
                                LucideIcon::Pin
                            }),
                            if is_pinned {
                                "取消固定标签页"
                            } else {
                                "固定标签页（切帖保留）"
                            },
                            false,
                            palette,
                            cx.listener(move |view, _, _, cx| {
                                view.close_tab_context_menu(cx);
                                view.toggle_pin_workspace_tab(&k, cx);
                            }),
                        ))
                    })
                    .child(Self::render_context_menu_item(
                        "tab-ctx-close",
                        Icon::new(IconName::Close),
                        "关闭当前标签页",
                        false,
                        palette,
                        cx.listener(move |view, _, _, cx| {
                            view.close_tab_context_menu(cx);
                            view.close_workspace_tab(kind_close.clone(), cx);
                        }),
                    ))
                    .child(Self::render_context_menu_item(
                        "tab-ctx-close-others",
                        Icon::new(LucideIcon::Trash),
                        "关闭其他未固定帖",
                        false,
                        palette,
                        cx.listener(move |view, _, _, cx| {
                            view.close_tab_context_menu(cx);
                            view.close_other_unpinned_tabs(&kind_others, cx);
                        }),
                    ))
                    .child(Self::render_context_menu_item(
                        "tab-ctx-close-all",
                        Icon::new(IconName::Delete),
                        "关闭全部标签页",
                        true,
                        palette,
                        cx.listener(|view, _, _, cx| {
                            view.close_tab_context_menu(cx);
                            view.close_all_tabs(cx);
                        }),
                    )),
            )
            .into_any_element()
    }

    fn render_rail_cat_context_menu_overlay(
        &self,
        cat_id: u32,
        pos: Point<Pixels>,
        overlay_w: f32,
        overlay_h: f32,
        palette: &ClaudePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let visible_cats = self.visible_rail_quick_categories();
        let cat_pos = visible_cats.iter().position(|c| c.id == cat_id);
        let can_up = cat_pos.is_some_and(|i| i > 0);
        let can_down = cat_pos.is_some_and(|i| i + 1 < visible_cats.len());
        let item_count = 2 + usize::from(can_up) + usize::from(can_down);
        let est_h = (item_count as f32) * 32.0 + 18.0;
        let (x, y) = compute_popup_position(
            f32::from(pos.x),
            f32::from(pos.y) - 34.0,
            176.0,
            est_h,
            overlay_w,
            overlay_h,
            8.0,
        );
        let left = px(x);
        let top = px(y);

        div()
            .id("rail-cat-ctx-backdrop")
            .occlude()
            .absolute()
            .inset_0()
            .on_scroll(|_, _, cx| cx.stop_propagation())
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|view, _, _, cx| {
                    view.close_rail_cat_context_menu(cx);
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|view, _, _, cx| {
                    view.close_rail_cat_context_menu(cx);
                }),
            )
            .child(
                v_flex()
                    .id("rail-cat-ctx-popover")
                    .occlude()
                    .absolute()
                    .left(left)
                    .top(top)
                    .w(px(176.))
                    .p_1p5()
                    .gap_0p5()
                    .rounded(px(10.))
                    .bg(palette.surface1)
                    .border_1()
                    .border_color(palette.border_strong)
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .when(can_up, |menu| {
                        menu.child(Self::render_context_menu_item(
                            "rail-cat-ctx-up",
                            Icon::new(LucideIcon::ArrowUp),
                            "上移一位",
                            false,
                            palette,
                            cx.listener(move |view, _, _, cx| {
                                view.close_rail_cat_context_menu(cx);
                                view.move_quick_category(cat_id, -1, cx);
                            }),
                        ))
                    })
                    .when(can_down, |menu| {
                        menu.child(Self::render_context_menu_item(
                            "rail-cat-ctx-down",
                            Icon::new(LucideIcon::ArrowDown),
                            "下移一位",
                            false,
                            palette,
                            cx.listener(move |view, _, _, cx| {
                                view.close_rail_cat_context_menu(cx);
                                view.move_quick_category(cat_id, 1, cx);
                            }),
                        ))
                    })
                    .child(Self::render_context_menu_item(
                        "rail-cat-ctx-remove",
                        Icon::new(IconName::Close),
                        "从快捷栏移除",
                        true,
                        palette,
                        cx.listener(move |view, _, _, cx| {
                            view.close_rail_cat_context_menu(cx);
                            view.toggle_pin_quick_category(cat_id, cx);
                        }),
                    ))
                    .child(Self::render_context_menu_item(
                        "rail-cat-ctx-reset",
                        Icon::new(IconName::RefreshCw),
                        "恢复默认板块",
                        false,
                        palette,
                        cx.listener(|view, _, _, cx| {
                            view.close_rail_cat_context_menu(cx);
                            view.reset_quick_categories(cx);
                        }),
                    )),
            )
            .into_any_element()
    }

    fn render_rail_tag_context_menu_overlay(
        &self,
        tag: String,
        pos: Point<Pixels>,
        overlay_w: f32,
        overlay_h: f32,
        palette: &ClaudePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let visible_tags = self.visible_rail_quick_tags();
        let tag_pos = visible_tags
            .iter()
            .position(|t| t.eq_ignore_ascii_case(&tag));
        let can_up = tag_pos.is_some_and(|i| i > 0);
        let can_down = tag_pos.is_some_and(|i| i + 1 < visible_tags.len());
        let item_count = 1 + usize::from(can_up) + usize::from(can_down);
        let est_h = (item_count as f32) * 32.0 + 18.0;
        let (x, y) = compute_popup_position(
            f32::from(pos.x),
            f32::from(pos.y) - 34.0,
            176.0,
            est_h,
            overlay_w,
            overlay_h,
            8.0,
        );
        let left = px(x);
        let top = px(y);
        let tag_up = tag.clone();
        let tag_down = tag.clone();
        let tag_remove = tag;

        div()
            .id("rail-tag-ctx-backdrop")
            .occlude()
            .absolute()
            .inset_0()
            .on_scroll(|_, _, cx| cx.stop_propagation())
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|view, _, _, cx| {
                    view.close_rail_tag_context_menu(cx);
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|view, _, _, cx| {
                    view.close_rail_tag_context_menu(cx);
                }),
            )
            .child(
                v_flex()
                    .id("rail-tag-ctx-popover")
                    .occlude()
                    .absolute()
                    .left(left)
                    .top(top)
                    .w(px(176.))
                    .p_1p5()
                    .gap_0p5()
                    .rounded(px(10.))
                    .bg(palette.surface1)
                    .border_1()
                    .border_color(palette.border_strong)
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .when(can_up, |menu| {
                        menu.child(Self::render_context_menu_item(
                            "rail-tag-ctx-up",
                            Icon::new(LucideIcon::ArrowUp),
                            "上移一位",
                            false,
                            palette,
                            cx.listener(move |view, _, _, cx| {
                                view.close_rail_tag_context_menu(cx);
                                view.move_quick_tag(&tag_up, -1, cx);
                            }),
                        ))
                    })
                    .when(can_down, |menu| {
                        menu.child(Self::render_context_menu_item(
                            "rail-tag-ctx-down",
                            Icon::new(LucideIcon::ArrowDown),
                            "下移一位",
                            false,
                            palette,
                            cx.listener(move |view, _, _, cx| {
                                view.close_rail_tag_context_menu(cx);
                                view.move_quick_tag(&tag_down, 1, cx);
                            }),
                        ))
                    })
                    .child(Self::render_context_menu_item(
                        "rail-tag-ctx-remove",
                        Icon::new(IconName::Close),
                        "从快捷栏移除",
                        true,
                        palette,
                        cx.listener(move |view, _, _, cx| {
                            view.close_rail_tag_context_menu(cx);
                            view.toggle_pin_quick_tag(&tag_remove, cx);
                        }),
                    )),
            )
            .into_any_element()
    }

    /// 2×5 悬浮表情面板：鼠标悬停点赞按钮后在按钮正上方弹出，带无断触透明桥接热区，不遮挡下方交互。
    fn render_hover_reaction_picker_overlay(
        &self,
        post_id: u64,
        btn_bounds: Bounds<Pixels>,
        overlay_w: f32,
        overlay_h: f32,
        palette: &ClaudePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        const TITLE_BAR_OFFSET: f32 = 34.0;
        const PANEL_W: f32 = 212.0;
        const PANEL_H: f32 = 90.0;
        const BRIDGE_H: f32 = 10.0;

        let current_react = self
            .detail
            .as_ref()
            .and_then(|d| d.rendered_posts.iter().find(|r| r.post.id == post_id))
            .and_then(|r| r.post.current_user_reaction.clone());

        let btn_top = f32::from(btn_bounds.origin.y) - TITLE_BAR_OFFSET;
        let btn_bottom = f32::from(btn_bounds.bottom()) - TITLE_BAR_OFFSET;
        let btn_right = f32::from(btn_bounds.right());
        let place_above = btn_top >= (PANEL_H + 14.0);
        let max_left = (overlay_w - PANEL_W - 12.0).max(12.0);
        let max_top = (overlay_h - PANEL_H - BRIDGE_H - 8.0).max(6.0);
        let left = px((btn_right - PANEL_W).clamp(12.0, max_left));
        let top = if place_above {
            px((btn_top - PANEL_H - BRIDGE_H + 2.0).clamp(6.0, max_top))
        } else {
            px((btn_bottom - 2.0).clamp(6.0, max_top))
        };

        let render_row = |items: &[(&'static str, &'static str)], row_offset: usize| {
            h_flex()
                .gap_1()
                .items_center()
                .children(items.iter().enumerate().map(|(col_idx, &(rid, _label))| {
                    let active = current_react.as_deref() == Some(rid);
                    let cell_idx = (post_id as usize) * 20 + row_offset + col_idx;
                    div()
                        .id(("hover-react-cell", cell_idx))
                        .w(px(36.))
                        .h(px(36.))
                        .rounded(px(8.))
                        .cursor_pointer()
                        .flex()
                        .items_center()
                        .justify_center()
                        .bg(if active {
                            palette.accent_soft
                        } else {
                            rgba(0x00000000).into()
                        })
                        .border_1()
                        .border_color(if active {
                            palette.accent.opacity(0.6)
                        } else {
                            rgba(0x00000000).into()
                        })
                        .hover(|s| s.bg(palette.surface2))
                        .on_click(cx.listener(move |view, _, _, cx| {
                            view.toggle_post_reaction(post_id, rid.to_string(), cx);
                        }))
                        .child(render_reaction_glyph(rid, px(20.), self.site_origin()))
                }))
        };

        let card = v_flex()
            .id("hover-reaction-picker-card")
            .w(px(PANEL_W))
            .p_2()
            .gap_1()
            .rounded(px(12.))
            .bg(palette.surface1)
            .border_1()
            .border_color(palette.border_strong)
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(render_row(&QUICK_REACTIONS[..5], 0))
            .child(render_row(&QUICK_REACTIONS[5..10], 5));

        let base_wrap = div()
            .id("hover-reaction-picker-host")
            .occlude()
            .absolute()
            .left(left)
            .top(top)
            .on_hover(cx.listener(|view, hovered: &bool, _, cx| {
                view.on_reaction_popup_hover(*hovered, cx);
            }));
        if place_above {
            base_wrap.pb(px(BRIDGE_H)).child(card).into_any_element()
        } else {
            base_wrap.pt(px(BRIDGE_H)).child(card).into_any_element()
        }
    }

    /// Boost 胶囊悬停 400ms 后弹出的轻量用户信息卡片浮层（带防断触热区，移入保持显示）。
    fn render_boost_hover_card_overlay(
        &self,
        state: &BoostHoverCardState,
        overlay_w: f32,
        overlay_h: f32,
        palette: &ClaudePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        const TITLE_BAR_OFFSET: f32 = 34.0;
        const CARD_W: f32 = 304.0;
        const EST_CARD_H: f32 = 176.0;
        const BRIDGE_H: f32 = 10.0;

        let anchor_top = f32::from(state.anchor_bounds.origin.y) - TITLE_BAR_OFFSET;
        let anchor_bottom = f32::from(state.anchor_bounds.bottom()) - TITLE_BAR_OFFSET;
        let anchor_left = f32::from(state.anchor_bounds.origin.x);
        let place_above = anchor_top >= (EST_CARD_H + 14.0)
            && (overlay_h - anchor_bottom) < (EST_CARD_H + 14.0);
        let max_left = (overlay_w - CARD_W - 12.0).max(12.0);
        let max_top = (overlay_h - EST_CARD_H - BRIDGE_H - 8.0).max(6.0);
        let left = px(anchor_left.clamp(12.0, max_left));
        let top = if place_above {
            px((anchor_top - EST_CARD_H - BRIDGE_H + 2.0).clamp(6.0, max_top))
        } else {
            px((anchor_bottom - 2.0).clamp(6.0, max_top))
        };

        let card_info = state.card.as_ref();
        let display_name = card_info
            .and_then(|c| c.name.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| state.fallback_display_name.clone());
        let avatar_url = card_info
            .and_then(|c| c.avatar_url.clone())
            .or_else(|| state.fallback_avatar_url.clone());
        let uname = state.username.clone();
        let topic_id = state.topic_id;

        let body = if state.loading && card_info.is_none() {
            h_flex()
                .py_2()
                .items_center()
                .gap_2()
                .text_size(px(12.))
                .text_color(palette.text_muted)
                .child(crate::views::components::render_loading_spinner(
                    "hover-user-card-loading",
                    px(14.),
                    Some(palette.text_muted),
                ))
                .child("正在加载用户卡片...")
                .into_any_element()
        } else if let Some(info) = card_info {
            let read_hours = info.time_read / 3600;
            let read_mins = (info.time_read % 3600) / 60;
            let read_text = if read_hours > 0 {
                format!("{read_hours}h")
            } else {
                format!("{read_mins}m")
            };
            v_flex()
                .gap_2()
                .when_some(
                    info.bio_excerpt
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty()),
                    |col, bio| {
                        col.child(
                            div()
                                .px_2()
                                .py_1p5()
                                .rounded(px(8.))
                                .bg(palette.background)
                                .border_1()
                                .border_color(palette.border.opacity(0.6))
                                .text_size(px(12.))
                                .line_height(px(17.))
                                .text_color(palette.text_secondary)
                                .child(bio.to_string()),
                        )
                    },
                )
                .child(
                    h_flex()
                        .items_center()
                        .gap_2()
                        .flex_wrap()
                        .text_size(px(11.5))
                        .text_color(palette.text_muted)
                        .child(format!("徽章 {}", info.badge_count))
                        .child("·")
                        .child(format!("阅读 {read_text}"))
                        .when_some(info.topic_post_count, |row, cnt| {
                            row.child("·").child(format!("本帖 {cnt} 层"))
                        })
                        .when(info.is_followed, |row| {
                            row.child("·").child(
                                div()
                                    .text_color(palette.accent)
                                    .font_medium()
                                    .child("已关注"),
                            )
                        }),
                )
                .into_any_element()
        } else {
            div()
                .text_size(px(12.))
                .text_color(palette.text_muted)
                .child(
                    state
                        .error
                        .clone()
                        .unwrap_or_else(|| "点击打开完整用户资料".to_string()),
                )
                .into_any_element()
        };

        let card = v_flex()
            .id("boost-hover-card-body")
            .w(px(CARD_W))
            .p_3()
            .gap_2p5()
            .rounded(px(12.))
            .bg(palette.surface1)
            .border_1()
            .border_color(palette.border_strong)
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                h_flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        h_flex()
                            .items_center()
                            .gap_2p5()
                            .min_w_0()
                            .flex_1()
                            .child(render_round_avatar(
                                avatar_url.as_deref(),
                                &display_name,
                                px(38.),
                                palette,
                                Some(palette.accent.opacity(0.45)),
                                false,
                            ))
                            .child(
                                v_flex()
                                    .min_w_0()
                                    .flex_1()
                                    .gap(px(2.))
                                    .child(
                                        h_flex()
                                            .items_center()
                                            .gap_1p5()
                                            .child(
                                                div()
                                                    .truncate()
                                                    .text_size(px(13.5))
                                                    .font_semibold()
                                                    .text_color(palette.text_primary)
                                                    .child(display_name),
                                            )
                                            .when_some(card_info.map(|c| c.trust_level), |row, tl| {
                                                row.child(
                                                    div()
                                                        .flex_shrink_0()
                                                        .px_1p5()
                                                        .py(px(0.5))
                                                        .rounded_full()
                                                        .bg(palette.accent_soft)
                                                        .text_size(px(10.5))
                                                        .font_semibold()
                                                        .text_color(palette.accent)
                                                        .child(format!("TL{tl}")),
                                                )
                                            }),
                                    )
                                    .child(
                                        div()
                                            .truncate()
                                            .text_size(px(11.5))
                                            .text_color(palette.text_muted)
                                            .child(format!("@{}", state.username)),
                                    )
                                    .when_some(
                                        card_info
                                            .and_then(|c| c.title.as_deref())
                                            .filter(|s| !s.trim().is_empty()),
                                        |col, title| {
                                            col.child(
                                                div()
                                                    .truncate()
                                                    .text_size(px(11.))
                                                    .text_color(palette.accent)
                                                    .child(title.to_string()),
                                            )
                                        },
                                    ),
                            ),
                    )
                    .child(
                        Button::new("boost-hover-open-profile-btn")
                            .ghost()
                            .small()
                            .label("详情")
                            .on_click(cx.listener(move |view, _, _, cx| {
                                view.close_boost_hover_card(cx);
                                view.open_user_card(uname.clone(), Some(topic_id), cx);
                            })),
                    ),
            )
            .child(body);

        let base_wrap = div()
            .id("boost-hover-card-host")
            .occlude()
            .absolute()
            .left(left)
            .top(top)
            .on_hover(cx.listener(|view, hovered: &bool, _, cx| {
                view.on_boost_popup_hover(*hovered, cx);
            }));
        if place_above {
            base_wrap.pb(px(BRIDGE_H)).child(card).into_any_element()
        } else {
            base_wrap.pt(px(BRIDGE_H)).child(card).into_any_element()
        }
    }

    /// 楼层右下角三个点（⋯）弹出的更多操作菜单（引用、复制、附图开关、外链与举报）。
    #[allow(clippy::too_many_arguments)]
    fn render_post_more_menu_overlay(
        &self,
        post_id: u64,
        post_no: u32,
        pos: Point<Pixels>,
        overlay_w: f32,
        overlay_h: f32,
        palette: &ClaudePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let post_meta = self.detail.as_ref().and_then(|d| {
            d.rendered_posts.iter().find(|rp| rp.post.id == post_id).map(|rp| {
                (
                    rp.post.username.clone(),
                    rp.images.len(),
                    rp.post.bookmark_id,
                    rp.post.version,
                    rp.post.can_delete,
                    rp.post.can_recover,
                    rp.post.user_deleted,
                    rp.post.can_view_edit_history,
                    d.data.title.clone(),
                )
            })
        });
        let (
            post_username,
            img_count,
            post_bm_id,
            post_version,
            can_delete,
            can_recover,
            user_deleted,
            can_view_edit_history,
            topic_title,
        ) = post_meta.unwrap_or_default();
        let is_logged_in = self.current_user.is_some();
        let is_own_post = self
            .current_user
            .as_ref()
            .is_some_and(|u| u.username == post_username);
        let (can_reply, reply_deny_reason) = self.can_create_post_in_active_topic();
        let show_edit_history = can_view_edit_history && post_version > 1;
        let show_delete = can_delete && !user_deleted;
        let show_recover = can_recover;
        let can_flag = is_logged_in && !is_own_post;
        let imgs_expanded = self.expanded_post_images.contains(&post_id);
        let bm_existing_note = post_bm_id
            .and_then(|bid| {
                self.profile_panel
                    .bookmarks
                    .iter()
                    .find(|b| b.id == bid)
                    .or_else(|| self.bookmarks_panel.items.iter().find(|b| b.id == bid))
            })
            .map(|b| (b.name.clone(), b.reminder_at.clone()));
        let bm_label = if post_bm_id.is_some() {
            "编辑书签备注 / 提醒"
        } else {
            "收藏书签并设提醒"
        };
        let bm_target_label = if topic_title.is_empty() {
            format!("帖子 #{post_no} 楼 (@{post_username})")
        } else {
            format!("{topic_title} (#{post_no} 楼)")
        };

        let visible_items = 5
            + usize::from(img_count > 0)
            + usize::from(is_logged_in)
            + usize::from(show_edit_history)
            + usize::from(show_recover)
            + usize::from(show_delete)
            + usize::from(can_flag);
        let est_h = (visible_items as f32) * 32.0 + 28.0;
        let (x, y) = compute_popup_position(
            f32::from(pos.x),
            f32::from(pos.y) - 34.0,
            204.0,
            est_h,
            overlay_w,
            overlay_h,
            8.0,
        );
        let left = px(x);
        let top = px(y);

        let uname_for_quote = post_username.clone();
        let uname_for_flag = post_username;

        div()
            .id("post-more-ctx-backdrop")
            .occlude()
            .absolute()
            .inset_0()
            .on_scroll(|_, _, cx| cx.stop_propagation())
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|view, _, _, cx| {
                    view.close_post_more_menu(cx);
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|view, _, _, cx| {
                    view.close_post_more_menu(cx);
                }),
            )
            .child(
                v_flex()
                    .id("post-more-ctx-popover")
                    .occlude()
                    .absolute()
                    .left(left)
                    .top(top)
                    .w(px(204.))
                    .p_1p5()
                    .gap_0p5()
                    .rounded(px(10.))
                    .bg(palette.surface1)
                    .border_1()
                    .border_color(palette.border_strong)
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(Self::render_context_menu_item_with_state(
                        "post-more-quote",
                        Icon::new(LucideIcon::Reply),
                        format!("引用回复 #{post_no}"),
                        false,
                        (!can_reply).then_some(reply_deny_reason),
                        palette,
                        cx.listener(move |view, _, window, cx| {
                            let uname = uname_for_quote.clone();
                            view.close_post_more_menu(cx);
                            view.quote_reply_post(post_id, post_no, uname, window, cx);
                        }),
                    ))
                    .child(Self::render_context_menu_item(
                        "post-more-copy-link",
                        Icon::new(LucideIcon::Link2),
                        "复制楼层链接",
                        false,
                        palette,
                        cx.listener(move |view, _, _, cx| {
                            view.close_post_more_menu(cx);
                            view.copy_post_url(post_no, cx);
                        }),
                    ))
                    .child(Self::render_context_menu_item(
                        "post-more-copy-body",
                        Icon::new(LucideIcon::Copy),
                        "复制正文内容",
                        false,
                        palette,
                        cx.listener(move |view, _, _, cx| {
                            view.close_post_more_menu(cx);
                            view.copy_post_content(post_id, cx);
                        }),
                    ))
                    .child(Self::render_context_menu_item(
                        "post-more-copy-markdown",
                        Icon::new(LucideIcon::Code),
                        "复制为 Markdown",
                        false,
                        palette,
                        cx.listener(move |view, _, _, cx| {
                            view.close_post_more_menu(cx);
                            view.copy_single_post_markdown(post_id, cx);
                        }),
                    ))
                    .when(img_count > 0, |menu| {
                        let label = if imgs_expanded {
                            format!("隐藏附图列表 ({img_count} 张)")
                        } else {
                            format!("显示附图列表 ({img_count} 张)")
                        };
                        menu.child(Self::render_context_menu_item(
                            "post-more-toggle-imgs",
                            Icon::new(LucideIcon::Images),
                            label,
                            false,
                            palette,
                            cx.listener(move |view, _, _, cx| {
                                view.close_post_more_menu(cx);
                                view.toggle_post_images(post_id, cx);
                            }),
                        ))
                    })
                    .child(Self::render_context_menu_item(
                        "post-more-open-browser",
                        Icon::new(IconName::ExternalLink),
                        "浏览器中打开",
                        false,
                        palette,
                        cx.listener(move |view, _, _, cx| {
                            view.close_post_more_menu(cx);
                            view.open_post_in_browser(post_no, cx);
                        }),
                    ))
                    .when(is_logged_in, |menu| {
                        let bm_note_init = bm_existing_note
                            .as_ref()
                            .and_then(|(n, _)| n.clone());
                        let bm_rem_init = bm_existing_note.clone().and_then(|(_, r)| r);
                        let bm_title_move = bm_target_label.clone();
                        menu.child(Self::render_context_menu_item(
                            "post-more-bookmark-opt",
                            Icon::new(LucideIcon::Bookmark),
                            bm_label,
                            false,
                            palette,
                            cx.listener(move |view, _, window, cx| {
                                view.close_post_more_menu(cx);
                                let tid = view.detail.as_ref().map(|d| d.data.id);
                                view.open_bookmark_dialog(
                                    "Post",
                                    post_id,
                                    tid,
                                    post_bm_id,
                                    bm_note_init.clone(),
                                    bm_rem_init.clone(),
                                    bm_title_move.clone(),
                                    window,
                                    cx,
                                );
                            }),
                        ))
                    })
                    .when(show_edit_history, |menu| {
                        menu.child(Self::render_context_menu_item(
                            "post-more-revisions",
                            Icon::new(LucideIcon::Pencil),
                            format!("查看编辑历史 (v{post_version})"),
                            false,
                            palette,
                            cx.listener(move |view, _, _, cx| {
                                view.close_post_more_menu(cx);
                                view.open_post_revision_dialog(
                                    post_id,
                                    post_no,
                                    post_version,
                                    cx,
                                );
                            }),
                        ))
                    })
                    .when(show_recover || show_delete || can_flag, |menu| {
                        menu.child(
                            div()
                                .w_full()
                                .h(px(1.))
                                .my(px(2.))
                                .bg(palette.border.opacity(0.6)),
                        )
                        .when(show_recover, |m| {
                            m.child(Self::render_context_menu_item(
                                "post-more-recover",
                                Icon::new(LucideIcon::RotateCcw),
                                "恢复帖子",
                                false,
                                palette,
                                cx.listener(move |view, _, _, cx| {
                                    view.close_post_more_menu(cx);
                                    view.recover_post(post_id, cx);
                                }),
                            ))
                        })
                        .when(show_delete, |m| {
                            m.child(Self::render_context_menu_item(
                                "post-more-delete",
                                Icon::new(LucideIcon::Trash),
                                "删除帖子",
                                true,
                                palette,
                                cx.listener(move |view, _, _, cx| {
                                    view.close_post_more_menu(cx);
                                    view.request_delete_post(post_id, post_no, cx);
                                }),
                            ))
                        })
                        .when(can_flag, |m| {
                            m.child(Self::render_context_menu_item(
                                "post-more-flag",
                                Icon::new(LucideIcon::Flag),
                                "举报该楼层",
                                true,
                                palette,
                                cx.listener(move |view, _, window, cx| {
                                    let uname = uname_for_flag.clone();
                                    view.close_post_more_menu(cx);
                                    view.open_flag_post_dialog(post_id, post_no, uname, window, cx);
                                }),
                            ))
                        })
                    }),
            )
            .into_any_element()
    }

    fn render_post_context_menu_overlay(
        &self,
        menu: PostContextMenuState,
        overlay_w: f32,
        overlay_h: f32,
        palette: &ClaudePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let post_id = menu.post_id;
        let post_no = menu.post_number;
        let topic_id = menu.topic_id;
        let username = menu.username;
        let selected_opt = menu.selected_text;
        let (can_reply, reply_deny_reason) = self.can_create_post_in_active_topic();

        let est_h = if selected_opt.is_some() { 268.0 } else { 152.0 };
        let (x, y) = compute_popup_position(
            f32::from(menu.position.x),
            f32::from(menu.position.y) - 34.0,
            222.0,
            est_h,
            overlay_w,
            overlay_h,
            8.0,
        );
        let left = px(x);
        let top = px(y);

        let uname_full = username.clone();
        let selected_for_quote = selected_opt.clone();
        let selected_for_copy = selected_opt.clone();

        div()
            .id("post-body-ctx-backdrop")
            .occlude()
            .absolute()
            .inset_0()
            .on_scroll(|_, _, cx| cx.stop_propagation())
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|view, _, _, cx| {
                    view.close_post_context_menu(cx);
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|view, _, _, cx| {
                    view.close_post_context_menu(cx);
                }),
            )
            .child(
                v_flex()
                    .id("post-body-ctx-popover")
                    .occlude()
                    .absolute()
                    .left(left)
                    .top(top)
                    .w(px(222.))
                    .p_1p5()
                    .gap_0p5()
                    .rounded(px(10.))
                    .bg(palette.surface1)
                    .border_1()
                    .border_color(palette.border_strong)
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .when_some(selected_for_quote, |card, sel_txt| {
                        let uname_sel = username.clone();
                        let sel_copy = selected_for_copy.clone().unwrap_or_default();
                        let preview_snippet: String = {
                            let chars: String = sel_txt.chars().take(16).collect();
                            if sel_txt.chars().count() > 16 {
                                format!("引用「{chars}…」回复")
                            } else {
                                format!("引用「{chars}」回复")
                            }
                        };
                        card.child(Self::render_context_menu_item_with_state(
                            "post-ctx-quote-sel",
                            Icon::new(LucideIcon::Quote),
                            preview_snippet,
                            false,
                            (!can_reply).then_some(reply_deny_reason),
                            palette,
                            cx.listener(move |view, _, window, cx| {
                                let uname = uname_sel.clone();
                                let snippet = sel_txt.clone();
                                view.close_post_context_menu(cx);
                                view.quote_selected_text_reply(
                                    topic_id, post_no, uname, snippet, window, cx,
                                );
                            }),
                        ))
                        .child(Self::render_context_menu_item(
                            "post-ctx-copy-sel",
                            Icon::new(LucideIcon::Copy),
                            "复制选中文本",
                            false,
                            palette,
                            cx.listener(move |view, _, _, cx| {
                                let txt = sel_copy.clone();
                                view.close_post_context_menu(cx);
                                cx.write_to_clipboard(ClipboardItem::new_string(txt));
                                view.show_notice("已复制选中文本到剪贴板", cx);
                            }),
                        ))
                        .child({
                            let sel_explain = selected_for_copy.clone().unwrap_or_default();
                            Self::render_context_menu_item(
                                "post-ctx-ai-explain",
                                Icon::new(LucideIcon::Sparkles),
                                "发给 AI 解释",
                                false,
                                palette,
                                cx.listener(move |view, _, window, cx| {
                                    let prompt = format!(
                                        "请结合当前帖子上下文，用通俗易懂的语言解释以下选中内容：\n\n> {}",
                                        sel_explain.trim()
                                    );
                                    view.close_post_context_menu(cx);
                                    view.open_ai_assistant_overlay(true, Some(window), cx);
                                    view.send_ai_assistant_prompt(
                                        Some(prompt),
                                        true,
                                        Some(window),
                                        cx,
                                    );
                                }),
                            )
                        })
                        .child({
                            let sel_translate = selected_for_copy.clone().unwrap_or_default();
                            Self::render_context_menu_item(
                                "post-ctx-ai-translate",
                                Icon::new(LucideIcon::Globe),
                                "发给 AI 翻译",
                                false,
                                palette,
                                cx.listener(move |view, _, window, cx| {
                                    let prompt = format!(
                                        "请将以下内容翻译为准确、自然的简体中文（若原文已是中文则翻译为地道英文）：\n\n{}",
                                        sel_translate.trim()
                                    );
                                    view.close_post_context_menu(cx);
                                    view.open_ai_assistant_overlay(true, Some(window), cx);
                                    view.send_ai_assistant_prompt(
                                        Some(prompt),
                                        false,
                                        Some(window),
                                        cx,
                                    );
                                }),
                            )
                        })
                        .child(
                            div()
                                .w_full()
                                .h(px(1.))
                                .my(px(2.))
                                .bg(palette.border.opacity(0.6)),
                        )
                    })
                    .child(Self::render_context_menu_item_with_state(
                        "post-ctx-quote-full",
                        Icon::new(LucideIcon::Reply),
                        format!("引用回复 #{post_no}"),
                        false,
                        (!can_reply).then_some(reply_deny_reason),
                        palette,
                        cx.listener(move |view, _, window, cx| {
                            let uname = uname_full.clone();
                            view.close_post_context_menu(cx);
                            view.quote_reply_post(post_id, post_no, uname, window, cx);
                        }),
                    ))
                    .child(Self::render_context_menu_item(
                        "post-ctx-copy-body",
                        Icon::new(LucideIcon::Copy),
                        "复制楼层正文",
                        false,
                        palette,
                        cx.listener(move |view, _, _, cx| {
                            view.close_post_context_menu(cx);
                            view.copy_post_content(post_id, cx);
                        }),
                    ))
                    .child(Self::render_context_menu_item(
                        "post-ctx-copy-link",
                        Icon::new(LucideIcon::Link2),
                        "复制楼层链接",
                        false,
                        palette,
                        cx.listener(move |view, _, _, cx| {
                            view.close_post_context_menu(cx);
                            view.copy_post_url(post_no, cx);
                        }),
                    ))
                    .child(Self::render_context_menu_item(
                        "post-ctx-open-browser",
                        Icon::new(IconName::ExternalLink),
                        "浏览器中打开",
                        false,
                        palette,
                        cx.listener(move |view, _, _, cx| {
                            view.close_post_context_menu(cx);
                            view.open_post_in_browser(post_no, cx);
                        }),
                    )),
            )
            .into_any_element()
    }

    /// 楼层举报对话框（对齐 Discourse / CFluxDo 常见 4 类举报理由与补充说明）。
    fn render_flag_post_dialog_overlay(
        &self,
        palette: &ClaudePalette,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let dialog = self.flag_post_dialog.as_ref()?;
        let selected_id = dialog.selected_reason_id;
        let submitting = dialog.submitting;
        let header_title = format!("举报 #{} 楼 (@{})", dialog.post_number, dialog.username);

        Some(
            div()
                .id("flag-post-backdrop")
                .occlude()
                .absolute()
                .inset_0()
                .bg(rgba(0x00000072))
                .flex()
                .items_center()
                .justify_center()
                .p_6()
                .on_scroll(|_, _, cx| cx.stop_propagation())
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|view, _, _, cx| {
                        view.close_flag_post_dialog(cx);
                    }),
                )
                .child(
                    v_flex()
                        .id("flag-post-dialog-card")
                        .w(px(480.))
                        .max_w_full()
                        .p_5()
                        .gap_3p5()
                        .rounded(px(14.))
                        .bg(palette.surface1)
                        .border_1()
                        .border_color(palette.border_strong)
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .child(
                            h_flex()
                                .items_center()
                                .justify_between()
                                .gap_3()
                                .child(
                                    h_flex()
                                        .items_center()
                                        .gap_2()
                                        .child(
                                            Icon::new(LucideIcon::Flag)
                                                .size(px(16.))
                                                .text_color(palette.error),
                                        )
                                        .child(
                                            div()
                                                .text_size(px(15.5))
                                                .font_bold()
                                                .text_color(palette.text_primary)
                                                .child(header_title),
                                        ),
                                )
                                .child(
                                    Button::new("flag-close-btn")
                                        .ghost()
                                        .small()
                                        .icon(IconName::Close)
                                        .tooltip("关闭举报窗口")
                                        .on_click(cx.listener(|view, _, _, cx| {
                                            view.close_flag_post_dialog(cx);
                                        })),
                                ),
                        )
                        .child(
                            v_flex()
                                .gap_2()
                                .children(DEFAULT_FLAG_REASONS.iter().map(|reason| {
                                    let active = reason.id == selected_id;
                                    let rid = reason.id;
                                    v_flex()
                                        .id(("flag-reason-opt", rid as usize))
                                        .w_full()
                                        .p_3()
                                        .gap_1()
                                        .rounded(px(10.))
                                        .cursor_pointer()
                                        .bg(if active {
                                            palette.accent_soft
                                        } else {
                                            palette.background
                                        })
                                        .border_1()
                                        .border_color(if active {
                                            palette.accent
                                        } else {
                                            palette.border
                                        })
                                        .hover(|s| s.border_color(palette.accent.opacity(0.6)))
                                        .on_click(cx.listener(move |view, _, _, cx| {
                                            view.select_flag_reason(rid, cx);
                                        }))
                                        .child(
                                            h_flex()
                                                .items_center()
                                                .justify_between()
                                                .gap_2()
                                                .child(
                                                    div()
                                                        .text_size(px(13.5))
                                                        .font_semibold()
                                                        .text_color(if active {
                                                            palette.accent
                                                        } else {
                                                            palette.text_primary
                                                        })
                                                        .child(reason.label),
                                                )
                                                .when(active, |row| {
                                                    row.child(
                                                        Icon::new(IconName::Check)
                                                            .size(px(14.))
                                                            .text_color(palette.accent),
                                                    )
                                                }),
                                        )
                                        .child(
                                            div()
                                                .text_size(px(12.))
                                                .text_color(palette.text_muted)
                                                .child(reason.description),
                                        )
                                })),
                        )
                        .child(
                            v_flex()
                                .gap_1()
                                .child(
                                    div()
                                        .text_size(px(12.5))
                                        .font_medium()
                                        .text_color(palette.text_secondary)
                                        .child("补充说明（可选；若选择「其他问题」则需填写具体原因）"),
                                )
                                .child(Input::new(&self.flag_reason_input)),
                        )
                        .child(
                            h_flex()
                                .items_center()
                                .justify_end()
                                .gap_2()
                                .child(
                                    Button::new("flag-cancel-btn")
                                        .ghost()
                                        .small()
                                        .disabled(submitting)
                                        .label("取消")
                                        .on_click(cx.listener(|view, _, _, cx| {
                                            view.close_flag_post_dialog(cx);
                                        })),
                                )
                                .child(
                                    Button::new("flag-submit-btn")
                                        .danger()
                                        .small()
                                        .disabled(submitting)
                                        .icon(Icon::new(LucideIcon::Flag))
                                        .loading(submitting)
                                        .loading_icon(IconName::LoaderCircle)
                                        .label(if submitting {
                                            "正在提交..."
                                        } else {
                                            "提交举报"
                                        })
                                        .on_click(cx.listener(|view, _, _, cx| {
                                            view.submit_flag_post(cx);
                                        })),
                                ),
                        ),
                )
                .into_any_element(),
        )
    }

    fn render_boost_dialog_overlay(
        &self,
        palette: &ClaudePalette,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let dialog = self.boost_dialog.as_ref()?;
        let submitting = dialog.submitting;
        let current_len = self.boost_input.read(cx).value().trim().chars().count();
        let over_limit = current_len > 16;

        Some(
            div()
                .id("boost-post-backdrop")
                .occlude()
                .absolute()
                .inset_0()
                .bg(rgba(0x00000072))
                .flex()
                .items_center()
                .justify_center()
                .p_6()
                .on_scroll(|_, _, cx| cx.stop_propagation())
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|view, _, _, cx| {
                        view.close_boost_dialog(cx);
                    }),
                )
                .child(
                    v_flex()
                        .id("boost-dialog-card")
                        .w(px(420.))
                        .max_w_full()
                        .p_5()
                        .gap_3()
                        .rounded(px(14.))
                        .bg(palette.surface1)
                        .border_1()
                        .border_color(palette.border_strong)
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .child(
                            h_flex()
                                .items_center()
                                .justify_between()
                                .child(
                                    h_flex()
                                        .items_center()
                                        .gap_2()
                                        .child(
                                            Icon::new(LucideIcon::Sparkles)
                                                .size(px(16.))
                                                .text_color(palette.accent),
                                        )
                                        .child(
                                            div()
                                                .text_size(px(15.5))
                                                .font_bold()
                                                .text_color(palette.text_primary)
                                                .child(format!(
                                                    "发送 Boost 给 #{} 楼 (@{})",
                                                    dialog.post_number, dialog.username
                                                )),
                                        ),
                                )
                                .child(
                                    Button::new("boost-close-btn")
                                        .ghost()
                                        .small()
                                        .icon(IconName::Close)
                                        .tooltip("关闭 Boost 窗口")
                                        .on_click(cx.listener(|view, _, _, cx| {
                                            view.close_boost_dialog(cx);
                                        })),
                                ),
                        )
                        .child(Input::new(&self.boost_input))
                        .child(
                            h_flex()
                                .items_center()
                                .justify_between()
                                .child(
                                    div()
                                        .text_size(px(12.))
                                        .text_color(if over_limit {
                                            palette.error
                                        } else {
                                            palette.text_muted
                                        })
                                        .child(format!("字符数：{current_len} / 16（限短评气泡）")),
                                )
                                .child(
                                    h_flex()
                                        .items_center()
                                        .gap_2()
                                        .child(
                                            Button::new("boost-cancel-btn")
                                                .ghost()
                                                .small()
                                                .disabled(submitting)
                                                .label("取消")
                                                .on_click(cx.listener(|view, _, _, cx| {
                                                    view.close_boost_dialog(cx);
                                                })),
                                        )
                                        .child(
                                            Button::new("boost-submit-btn")
                                                .primary()
                                                .small()
                                                .disabled(submitting || current_len == 0 || over_limit)
                                                .icon(Icon::new(LucideIcon::Sparkles))
                                                .loading(submitting)
                                                .loading_icon(IconName::LoaderCircle)
                                                .label(if submitting {
                                                    "正在发送..."
                                                } else {
                                                    "发送 Boost"
                                                })
                                                .on_click(cx.listener(|view, _, _, cx| {
                                                    view.submit_post_boost(cx);
                                                })),
                                        ),
                                ),
                        ),
                )
                .into_any_element(),
        )
    }

    fn render_poll_builder_overlay(
        &self,
        palette: &ClaudePalette,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let dialog = self.poll_dialog.as_ref()?;
        let poll_type_label = match dialog.poll_type {
            "multiple" => "多选投票 (multiple)",
            "number" => "数字评分 1~10 (number)",
            _ => "单选投票 (regular)",
        };
        let results_label = match dialog.results_mode {
            "on_vote" => "结果可见：投票后可见",
            "on_close" => "结果可见：结束后公开",
            _ => "结果可见：始终公开",
        };
        let is_number = dialog.poll_type == "number";

        Some(
            div()
                .id("poll-builder-backdrop")
                .occlude()
                .absolute()
                .inset_0()
                .bg(rgba(0x00000072))
                .flex()
                .items_center()
                .justify_center()
                .p_6()
                .on_scroll(|_, _, cx| cx.stop_propagation())
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|view, _, _, cx| {
                        view.close_poll_dialog(cx);
                    }),
                )
                .child(
                    v_flex()
                        .id("poll-builder-card")
                        .w(px(500.))
                        .max_w_full()
                        .p_5()
                        .gap_3p5()
                        .rounded(px(14.))
                        .bg(palette.surface1)
                        .border_1()
                        .border_color(palette.border_strong)
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .child(
                            h_flex()
                                .items_center()
                                .justify_between()
                                .child(
                                    h_flex()
                                        .items_center()
                                        .gap_2()
                                        .child(
                                            Icon::new(LucideIcon::Vote)
                                                .size(px(16.))
                                                .text_color(palette.accent),
                                        )
                                        .child(
                                            div()
                                                .text_size(px(15.5))
                                                .font_bold()
                                                .text_color(palette.text_primary)
                                                .child("构建 Discourse 投票 [poll]"),
                                        ),
                                )
                                .child(
                                    Button::new("poll-close-btn")
                                        .ghost()
                                        .small()
                                        .icon(IconName::Close)
                                        .tooltip("关闭投票构建器")
                                        .on_click(cx.listener(|view, _, _, cx| {
                                            view.close_poll_dialog(cx);
                                        })),
                                ),
                        )
                        .child(
                            h_flex()
                                .gap_2()
                                .flex_wrap()
                                .child(
                                    Button::new("poll-type-btn")
                                        .outline()
                                        .small()
                                        .label(poll_type_label)
                                        .tooltip("点击切换单选 / 多选 / 数字评分模式")
                                        .on_click(cx.listener(|view, _, _, cx| {
                                            view.cycle_poll_type(cx);
                                        })),
                                )
                                .child(
                                    Button::new("poll-results-btn")
                                        .outline()
                                        .small()
                                        .label(results_label)
                                        .tooltip("点击切换投票结果公开策略")
                                        .on_click(cx.listener(|view, _, _, cx| {
                                            view.cycle_poll_results_mode(cx);
                                        })),
                                ),
                        )
                        .child(Input::new(&self.poll_title_input))
                        .when(!is_number, |col| {
                            col.child(
                                v_flex()
                                    .gap_1()
                                    .child(
                                        div()
                                            .text_size(px(12.))
                                            .text_color(palette.text_muted)
                                            .child("投票选项（每行一个，至少 2 个）："),
                                    )
                                    .child(Textarea::new(&self.poll_options_input).h(px(130.))),
                            )
                        })
                        .when(is_number, |col| {
                            col.child(
                                div()
                                    .p_2p5()
                                    .rounded(px(8.))
                                    .bg(palette.background)
                                    .text_size(px(12.5))
                                    .text_color(palette.text_secondary)
                                    .child("数字评分模式将自动生成 1 ~ 10 分（步长 1）评分表，无需填写选项。"),
                            )
                        })
                        .child(
                            h_flex()
                                .items_center()
                                .justify_end()
                                .gap_2()
                                .child(
                                    Button::new("poll-cancel-btn")
                                        .ghost()
                                        .small()
                                        .label("取消")
                                        .on_click(cx.listener(|view, _, _, cx| {
                                            view.close_poll_dialog(cx);
                                        })),
                                )
                                .child(
                                    Button::new("poll-insert-btn")
                                        .primary()
                                        .small()
                                        .icon(IconName::Check)
                                        .label("插入投票语法")
                                        .on_click(cx.listener(|view, _, window, cx| {
                                            view.submit_poll_dialog(window, cx);
                                        })),
                                ),
                        ),
                )
                .into_any_element(),
        )
    }

    fn render_crypto_dialog_overlay(
        &self,
        palette: &ClaudePalette,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let dialog = self.crypto_dialog.as_ref()?;
        let needs_pw = dialog.algorithm.requires_password();
        let preview = &dialog.output_preview;

        Some(
            div()
                .id("crypto-toolbox-backdrop")
                .occlude()
                .absolute()
                .inset_0()
                .bg(rgba(0x00000072))
                .flex()
                .items_center()
                .justify_center()
                .p_6()
                .on_scroll(|_, _, cx| cx.stop_propagation())
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|view, _, _, cx| {
                        view.close_crypto_dialog(cx);
                    }),
                )
                .child(
                    v_flex()
                        .id("crypto-toolbox-card")
                        .w(px(580.))
                        .max_w_full()
                        .p_5()
                        .gap_3()
                        .rounded(px(14.))
                        .bg(palette.surface1)
                        .border_1()
                        .border_color(palette.border_strong)
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .child(
                            h_flex()
                                .items_center()
                                .justify_between()
                                .child(
                                    h_flex()
                                        .items_center()
                                        .gap_2()
                                        .child(
                                            Icon::new(LucideIcon::Lock)
                                                .size(px(16.))
                                                .text_color(palette.accent),
                                        )
                                        .child(
                                            div()
                                                .text_size(px(15.5))
                                                .font_bold()
                                                .text_color(palette.text_primary)
                                                .child("加解密与编码工具箱"),
                                        ),
                                )
                                .child(
                                    Button::new("crypto-close-btn")
                                        .ghost()
                                        .small()
                                        .icon(IconName::Close)
                                        .tooltip("关闭加解密工具箱")
                                        .on_click(cx.listener(|view, _, _, cx| {
                                            view.close_crypto_dialog(cx);
                                        })),
                                ),
                        )
                        .child(
                            h_flex()
                                .flex_wrap()
                                .gap_1()
                                .children(CryptoAlgorithmKind::ALL.into_iter().enumerate().map(
                                    |(idx, algo)| {
                                        let active = dialog.algorithm == algo;
                                        Button::new(("crypto-algo-chip", idx))
                                            .small()
                                            .when(active, |b| b.primary())
                                            .when(!active, |b| b.ghost())
                                            .label(algo.label())
                                            .on_click(cx.listener(move |view, _, _, cx| {
                                                view.select_crypto_algorithm(algo, cx);
                                            }))
                                    },
                                )),
                        )
                        .when(needs_pw, |col| {
                            col.child(Input::new(&self.crypto_password_input))
                        })
                        .child(Textarea::new(&self.crypto_text_input).h(px(110.)))
                        .child(
                            h_flex()
                                .items_center()
                                .justify_between()
                                .gap_2()
                                .child(
                                    h_flex()
                                        .items_center()
                                        .gap_1p5()
                                        .child(
                                            Button::new("crypto-run-enc-btn")
                                                .outline()
                                                .small()
                                                .label("加密 / 编码")
                                                .on_click(cx.listener(|view, _, _, cx| {
                                                    view.preview_crypto_encrypt(cx);
                                                })),
                                        )
                                        .child(
                                            Button::new("crypto-run-dec-btn")
                                                .outline()
                                                .small()
                                                .label("解密 / 解码")
                                                .on_click(cx.listener(|view, _, _, cx| {
                                                    view.preview_crypto_decrypt(cx);
                                                })),
                                        ),
                                )
                                .child(
                                    Button::new("crypto-hint-toggle")
                                        .ghost()
                                        .small()
                                        .label(if dialog.include_hint {
                                            "附带算法说明：开"
                                        } else {
                                            "附带算法说明：关"
                                        })
                                        .on_click(cx.listener(|view, _, _, cx| {
                                            view.toggle_crypto_include_hint(cx);
                                        })),
                                ),
                        )
                        .when_some(dialog.error_msg.as_ref(), |col, msg| {
                            col.child(
                                div()
                                    .p_2()
                                    .rounded(px(8.))
                                    .bg(palette.error.opacity(0.1))
                                    .text_size(px(12.))
                                    .text_color(palette.error)
                                    .child(msg.clone()),
                            )
                        })
                        .when(!preview.is_empty(), |col| {
                            col.child(
                                v_flex()
                                    .p_2p5()
                                    .gap_1()
                                    .rounded(px(8.))
                                    .bg(palette.background)
                                    .border_1()
                                    .border_color(palette.border)
                                    .child(
                                        div()
                                            .text_size(px(11.5))
                                            .text_color(palette.text_muted)
                                            .child("输出结果预览："),
                                    )
                                    .child(
                                        div()
                                            .id("crypto-preview-scroll")
                                            .max_h(px(100.))
                                            .overflow_y_scroll()
                                            .text_size(px(12.5))
                                            .text_color(palette.text_primary)
                                            .child(preview.clone()),
                                    ),
                            )
                        })
                        .child(
                            h_flex()
                                .items_center()
                                .justify_end()
                                .gap_2()
                                .child(
                                    Button::new("crypto-cancel-btn")
                                        .ghost()
                                        .small()
                                        .label("关闭")
                                        .on_click(cx.listener(|view, _, _, cx| {
                                            view.close_crypto_dialog(cx);
                                        })),
                                )
                                .child(
                                    Button::new("crypto-insert-btn")
                                        .primary()
                                        .small()
                                        .icon(IconName::Check)
                                        .label("加密并插入正文")
                                        .on_click(cx.listener(|view, _, window, cx| {
                                            view.insert_crypto_into_composer(window, cx);
                                        })),
                                ),
                        ),
                )
                .into_any_element(),
        )
    }

    /// 「我的待审核」面板浮层：展示待审核新话题与待审核回复，支持跳转原话题、撤回与撤回重编。
    fn render_pending_posts_panel_overlay(
        &self,
        palette: &ClaudePalette,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if !self.pending_posts_panel_open {
            return None;
        }
        let items = &self.my_pending_posts;
        let loading = self.my_pending_posts_loading;
        let error = self.my_pending_posts_error.as_deref();

        Some(
            div()
                .id("pending-posts-panel-backdrop")
                .occlude()
                .absolute()
                .inset_0()
                .bg(rgba(0x00000072))
                .flex()
                .items_center()
                .justify_center()
                .p_6()
                .on_scroll(|_, _, cx| cx.stop_propagation())
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|view, _, _, cx| {
                        view.close_pending_posts_panel(cx);
                    }),
                )
                .child(
                    v_flex()
                        .id("pending-posts-panel-card")
                        .w(px(660.))
                        .max_w_full()
                        .max_h(px(620.))
                        .rounded(px(14.))
                        .bg(palette.surface1)
                        .border_1()
                        .border_color(palette.border_strong)
                        .overflow_hidden()
                        .on_scroll(|_, _, cx| cx.stop_propagation())
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .child(
                            h_flex()
                                .px_5()
                                .py_3p5()
                                .items_center()
                                .justify_between()
                                .gap_3()
                                .bg(palette.background)
                                .border_b_1()
                                .border_color(palette.border)
                                .child(
                                    h_flex()
                                        .items_center()
                                        .gap_2()
                                        .child(
                                            Icon::new(LucideIcon::Clock)
                                                .size(px(16.))
                                                .text_color(palette.warning),
                                        )
                                        .child(
                                            div()
                                                .text_size(px(15.5))
                                                .font_bold()
                                                .text_color(palette.text_primary)
                                                .child(format!(
                                                    "我的待审核 ({})",
                                                    items.len()
                                                )),
                                        ),
                                )
                                .child(
                                    h_flex()
                                        .items_center()
                                        .gap_1p5()
                                        .child(
                                            Button::new("pending-posts-refresh-btn")
                                                .ghost()
                                                .small()
                                                .disabled(loading)
                                                .icon(IconName::RefreshCw)
                                                .loading(loading)
                                                .loading_icon(IconName::RefreshCw)
                                                .label("刷新")
                                                .on_click(cx.listener(|view, _, _, cx| {
                                                    view.load_my_pending_posts(cx);
                                                })),
                                        )
                                        .child(
                                            Button::new("pending-posts-close-btn")
                                                .ghost()
                                                .small()
                                                .icon(IconName::Close)
                                                .tooltip("关闭待审核面板 (Esc)")
                                                .on_click(cx.listener(|view, _, _, cx| {
                                                    view.close_pending_posts_panel(cx);
                                                })),
                                        ),
                                ),
                        )
                        .child(
                            div()
                                .id("pending-posts-panel-scroll")
                                .flex_1()
                                .min_h_0()
                                .w_full()
                                .overflow_y_scroll()
                                .p_4()
                                .child(if loading && items.is_empty() {
                                    v_flex()
                                        .py_12()
                                        .items_center()
                                        .gap_2()
                                        .text_size(px(13.))
                                        .text_color(palette.text_muted)
                                        .child(render_loading_spinner(
                                            "pending-posts-loading-spinner",
                                            px(16.),
                                            Some(palette.text_muted),
                                        ))
                                        .child("正在拉取我的待审核队列...")
                                        .into_any_element()
                                } else if let Some(err_msg) = error
                                    && items.is_empty()
                                {
                                    v_flex()
                                        .py_12()
                                        .items_center()
                                        .gap_2p5()
                                        .text_size(px(13.))
                                        .text_color(palette.error)
                                        .child(format!("加载待审核列表失败：{err_msg}"))
                                        .child(
                                            Button::new("pending-posts-retry-btn")
                                                .outline()
                                                .small()
                                                .icon(IconName::RefreshCw)
                                                .label("重试")
                                                .on_click(cx.listener(|view, _, _, cx| {
                                                    view.load_my_pending_posts(cx);
                                                })),
                                        )
                                        .into_any_element()
                                } else if items.is_empty() {
                                    v_flex()
                                        .py_12()
                                        .items_center()
                                        .gap_2()
                                        .text_size(px(13.5))
                                        .text_color(palette.text_muted)
                                        .child(Icon::new(LucideIcon::Clock).size(px(26.)))
                                        .child("当前暂无等待审核的话题或回复")
                                        .into_any_element()
                                } else {
                                    v_flex()
                                        .w_full()
                                        .gap_2p5()
                                        .when_some(error, |col, err_msg| {
                                            col.child(
                                                h_flex()
                                                    .p_2p5()
                                                    .items_center()
                                                    .justify_between()
                                                    .gap_2()
                                                    .rounded(px(8.))
                                                    .bg(palette.error.opacity(0.1))
                                                    .child(
                                                        div()
                                                            .flex_1()
                                                            .min_w_0()
                                                            .text_size(px(12.))
                                                            .text_color(palette.error)
                                                            .child(format!(
                                                                "刷新列表失败：{err_msg}"
                                                            )),
                                                    )
                                                    .child(
                                                        Button::new("pending-posts-banner-retry")
                                                            .ghost()
                                                            .small()
                                                            .label("重试")
                                                            .on_click(cx.listener(
                                                                |view, _, _, cx| {
                                                                    view.load_my_pending_posts(cx);
                                                                },
                                                            )),
                                                    ),
                                            )
                                        })
                                        .children(items.iter().enumerate().map(|(idx, p)| {
                                            let is_new_topic = p.is_new_topic();
                                            let reviewable_id = p.id;
                                            let topic_id = p.topic_id;
                                            let cat_name = p
                                                .category_id
                                                .and_then(|cid| self.category_map.get(&cid))
                                                .map(|c| c.name.clone());
                                            let title_text = p
                                                .title
                                                .as_deref()
                                                .map(str::trim)
                                                .filter(|s| !s.is_empty())
                                                .map(str::to_string)
                                                .unwrap_or_else(|| match topic_id {
                                                    Some(tid) => format!("话题 #{tid} 的待审回复"),
                                                    None => "未命名待审新话题".to_string(),
                                                });
                                            let body_preview = truncate_chars_preview(&p.raw, 200);
                                            let time_label = p
                                                .created_at
                                                .as_deref()
                                                .filter(|s| !s.trim().is_empty())
                                                .map(format_relative_cn);
                                            let pending_for_edit = p.clone();

                                            v_flex()
                                                .id(("pending-post-card", idx))
                                                .w_full()
                                                .p_3p5()
                                                .gap_2()
                                                .rounded(px(10.))
                                                .bg(palette.background)
                                                .border_1()
                                                .border_color(palette.border.opacity(0.75))
                                                .child(
                                                    h_flex()
                                                        .items_center()
                                                        .justify_between()
                                                        .gap_2()
                                                        .flex_wrap()
                                                        .child(
                                                            h_flex()
                                                                .items_center()
                                                                .gap_1p5()
                                                                .flex_wrap()
                                                                .child(
                                                                    div()
                                                                        .px_2()
                                                                        .py(px(1.5))
                                                                        .rounded_full()
                                                                        .bg(if is_new_topic {
                                                                            palette.accent_soft
                                                                        } else {
                                                                            palette
                                                                                .warning
                                                                                .opacity(0.16)
                                                                        })
                                                                        .text_size(px(11.))
                                                                        .font_semibold()
                                                                        .text_color(if is_new_topic {
                                                                            palette.accent
                                                                        } else {
                                                                            palette.warning
                                                                        })
                                                                        .child(if is_new_topic {
                                                                            "待审新话题"
                                                                        } else {
                                                                            "待审回复"
                                                                        }),
                                                                )
                                                                .when_some(
                                                                    cat_name,
                                                                    |row, cname| {
                                                                        row.child(
                                                                            div()
                                                                                .px_2()
                                                                                .py(px(1.5))
                                                                                .rounded(px(5.))
                                                                                .bg(palette.surface2)
                                                                                .text_size(px(11.))
                                                                                .text_color(
                                                                                    palette
                                                                                        .text_secondary,
                                                                                )
                                                                                .child(cname),
                                                                        )
                                                                    },
                                                                ),
                                                        )
                                                        .when_some(time_label, |row, tm| {
                                                            row.child(
                                                                div()
                                                                    .text_size(px(11.5))
                                                                    .text_color(palette.text_muted)
                                                                    .child(format!("提交于 {tm}")),
                                                            )
                                                        }),
                                                )
                                                .child(
                                                    div()
                                                        .text_size(px(14.))
                                                        .font_semibold()
                                                        .text_color(palette.text_primary)
                                                        .child(title_text),
                                                )
                                                .when(!body_preview.is_empty(), |card| {
                                                    card.child(
                                                        div()
                                                            .text_size(px(12.5))
                                                            .line_height(px(18.))
                                                            .text_color(palette.text_secondary)
                                                            .child(body_preview),
                                                    )
                                                })
                                                .child(
                                                    h_flex()
                                                        .items_center()
                                                        .justify_end()
                                                        .gap_1p5()
                                                        .flex_wrap()
                                                        .pt_1()
                                                        .when_some(topic_id, |row, tid| {
                                                            row.child(
                                                                Button::new((
                                                                    "pending-post-topic-btn",
                                                                    idx,
                                                                ))
                                                                .ghost()
                                                                .small()
                                                                .icon(IconName::ExternalLink)
                                                                .label("跳转到原话题")
                                                                .on_click(cx.listener(
                                                                    move |view, _, _, cx| {
                                                                        view.close_pending_posts_panel(cx);
                                                                        view.select_topic(
                                                                            tid, None, cx,
                                                                        );
                                                                    },
                                                                )),
                                                            )
                                                        })
                                                        .child(
                                                            Button::new((
                                                                "pending-post-withdraw-edit-btn",
                                                                idx,
                                                            ))
                                                            .outline()
                                                            .small()
                                                            .icon(LucideIcon::SquarePen)
                                                            .label("撤回并重新编辑")
                                                            .on_click(cx.listener(
                                                                move |view, _, window, cx| {
                                                                    view.request_withdraw_and_edit_pending_post(
                                                                        pending_for_edit.clone(),
                                                                        window,
                                                                        cx,
                                                                    );
                                                                },
                                                            )),
                                                        )
                                                        .child(
                                                            Button::new((
                                                                "pending-post-withdraw-btn",
                                                                idx,
                                                            ))
                                                            .danger()
                                                            .small()
                                                            .icon(LucideIcon::Trash)
                                                            .label("撤回")
                                                            .on_click(cx.listener(
                                                                move |view, _, _, cx| {
                                                                    view.withdraw_pending_post(
                                                                        reviewable_id,
                                                                        cx,
                                                                    );
                                                                },
                                                            )),
                                                        ),
                                                )
                                        }))
                                        .into_any_element()
                                }),
                        ),
                )
                .into_any_element(),
        )
    }

    /// 「我的草稿箱」面板浮层：合并展示云端与本地离线草稿，支持一键续写与删除。
    fn render_drafts_panel_overlay(
        &self,
        palette: &ClaudePalette,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if !self.drafts_panel_open {
            return None;
        }
        let items: &[MergedDraftListItem] = &self.my_drafts;
        let loading = self.my_drafts_loading;
        let error = self.my_drafts_error.as_deref();

        Some(
            div()
                .id("drafts-panel-backdrop")
                .occlude()
                .absolute()
                .inset_0()
                .bg(rgba(0x00000072))
                .flex()
                .items_center()
                .justify_center()
                .p_6()
                .on_scroll(|_, _, cx| cx.stop_propagation())
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|view, _, _, cx| {
                        view.close_drafts_panel(cx);
                    }),
                )
                .child(
                    v_flex()
                        .id("drafts-panel-card")
                        .w(px(660.))
                        .max_w_full()
                        .max_h(px(620.))
                        .rounded(px(14.))
                        .bg(palette.surface1)
                        .border_1()
                        .border_color(palette.border_strong)
                        .overflow_hidden()
                        .on_scroll(|_, _, cx| cx.stop_propagation())
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .child(
                            h_flex()
                                .px_5()
                                .py_3p5()
                                .items_center()
                                .justify_between()
                                .gap_3()
                                .bg(palette.background)
                                .border_b_1()
                                .border_color(palette.border)
                                .child(
                                    h_flex()
                                        .items_center()
                                        .gap_2()
                                        .child(
                                            Icon::new(LucideIcon::FileText)
                                                .size(px(16.))
                                                .text_color(palette.accent),
                                        )
                                        .child(
                                            div()
                                                .text_size(px(15.5))
                                                .font_bold()
                                                .text_color(palette.text_primary)
                                                .child(format!(
                                                    "我的草稿箱 ({})",
                                                    items.len()
                                                )),
                                        ),
                                )
                                .child(
                                    h_flex()
                                        .items_center()
                                        .gap_1p5()
                                        .child(
                                            Button::new("drafts-panel-refresh-btn")
                                                .ghost()
                                                .small()
                                                .disabled(loading)
                                                .icon(IconName::RefreshCw)
                                                .loading(loading)
                                                .loading_icon(IconName::RefreshCw)
                                                .label("刷新")
                                                .on_click(cx.listener(|view, _, _, cx| {
                                                    view.load_my_drafts(cx);
                                                })),
                                        )
                                        .child(
                                            Button::new("drafts-panel-close-btn")
                                                .ghost()
                                                .small()
                                                .icon(IconName::Close)
                                                .tooltip("关闭草稿箱 (Esc)")
                                                .on_click(cx.listener(|view, _, _, cx| {
                                                    view.close_drafts_panel(cx);
                                                })),
                                        ),
                                ),
                        )
                        .child(
                            div()
                                .id("drafts-panel-scroll")
                                .flex_1()
                                .min_h_0()
                                .w_full()
                                .overflow_y_scroll()
                                .p_4()
                                .child(if loading && items.is_empty() {
                                    v_flex()
                                        .py_12()
                                        .items_center()
                                        .gap_2()
                                        .text_size(px(13.))
                                        .text_color(palette.text_muted)
                                        .child(render_loading_spinner(
                                            "drafts-loading-spinner",
                                            px(16.),
                                            Some(palette.text_muted),
                                        ))
                                        .child("正在同步云端与本地草稿...")
                                        .into_any_element()
                                } else if let Some(err_msg) = error
                                    && items.is_empty()
                                {
                                    v_flex()
                                        .py_12()
                                        .items_center()
                                        .gap_2p5()
                                        .text_size(px(13.))
                                        .text_color(palette.error)
                                        .child(format!("加载云端草稿失败：{err_msg}"))
                                        .child(
                                            Button::new("drafts-retry-btn")
                                                .outline()
                                                .small()
                                                .icon(IconName::RefreshCw)
                                                .label("重试")
                                                .on_click(cx.listener(|view, _, _, cx| {
                                                    view.load_my_drafts(cx);
                                                })),
                                        )
                                        .into_any_element()
                                } else if items.is_empty() {
                                    v_flex()
                                        .py_12()
                                        .items_center()
                                        .gap_2()
                                        .text_size(px(13.5))
                                        .text_color(palette.text_muted)
                                        .child(Icon::new(LucideIcon::FileText).size(px(26.)))
                                        .child("暂无云端或本地草稿")
                                        .into_any_element()
                                } else {
                                    v_flex()
                                        .w_full()
                                        .gap_2p5()
                                        .when_some(error, |col, err_msg| {
                                            col.child(
                                                h_flex()
                                                    .p_2p5()
                                                    .items_center()
                                                    .justify_between()
                                                    .gap_2()
                                                    .rounded(px(8.))
                                                    .bg(palette.warning.opacity(0.12))
                                                    .child(
                                                        div()
                                                            .flex_1()
                                                            .min_w_0()
                                                            .text_size(px(12.))
                                                            .text_color(palette.warning)
                                                            .child(format!(
                                                                "云端草稿拉取失败（仅展示本地离线草稿）：{err_msg}"
                                                            )),
                                                    )
                                                    .child(
                                                        Button::new("drafts-banner-retry")
                                                            .ghost()
                                                            .small()
                                                            .label("重试")
                                                            .on_click(cx.listener(
                                                                |view, _, _, cx| {
                                                                    view.load_my_drafts(cx);
                                                                },
                                                            )),
                                                    ),
                                            )
                                        })
                                        .children(items.iter().enumerate().map(|(idx, item)| {
                                            let mode_label = match item.mode.as_str() {
                                                "new_topic" => "新话题",
                                                "reply" => "回复",
                                                "private_message" => "站内私信",
                                                _ => "草稿",
                                            };
                                            let (sync_label, sync_color) =
                                                match (item.has_cloud, item.has_local) {
                                                    (true, true) => ("云端 + 本地", palette.success),
                                                    (true, false) => ("仅云端", palette.accent),
                                                    (false, true) => ("仅本地", palette.warning),
                                                    (false, false) => ("草稿", palette.text_muted),
                                                };
                                            let cat_name = item
                                                .category_id
                                                .and_then(|cid| self.category_map.get(&cid))
                                                .map(|c| c.name.clone());
                                            let title_text = if !item.title.trim().is_empty() {
                                                item.title.clone()
                                            } else if let Some(tid) = item.topic_id {
                                                match item.reply_to_post_number {
                                                    Some(pno) => {
                                                        format!("回复话题 #{tid} · #{pno} 楼")
                                                    }
                                                    None => format!("回复话题 #{tid}"),
                                                }
                                            } else if !item.recipients.is_empty() {
                                                format!("私信给 {}", item.recipients.join(", "))
                                            } else {
                                                format!("未命名{}草稿", mode_label)
                                            };
                                            let excerpt_src = if !item.excerpt.trim().is_empty() {
                                                &item.excerpt
                                            } else {
                                                &item.raw
                                            };
                                            let preview_text =
                                                truncate_chars_preview(excerpt_src, 180);
                                            let time_text = item
                                                .updated_at_text
                                                .as_deref()
                                                .map(str::trim)
                                                .filter(|s| !s.is_empty())
                                                .map(format_relative_cn)
                                                .or_else(|| {
                                                    (item.updated_at_epoch > 0).then(|| {
                                                        format_relative_cn(
                                                            &timestamp_to_rfc3339_utc(
                                                                item.updated_at_epoch,
                                                            ),
                                                        )
                                                    })
                                                });
                                            let item_for_resume = item.clone();
                                            let key_for_delete = item.draft_key.clone();
                                            let seq_for_delete = item.draft_sequence;

                                            v_flex()
                                                .id(("draft-item-card", idx))
                                                .w_full()
                                                .p_3p5()
                                                .gap_2()
                                                .rounded(px(10.))
                                                .bg(palette.background)
                                                .border_1()
                                                .border_color(palette.border.opacity(0.75))
                                                .child(
                                                    h_flex()
                                                        .items_center()
                                                        .justify_between()
                                                        .gap_2()
                                                        .flex_wrap()
                                                        .child(
                                                            h_flex()
                                                                .items_center()
                                                                .gap_1p5()
                                                                .flex_wrap()
                                                                .child(
                                                                    div()
                                                                        .px_2()
                                                                        .py(px(1.5))
                                                                        .rounded_full()
                                                                        .bg(palette.accent_soft)
                                                                        .text_size(px(11.))
                                                                        .font_semibold()
                                                                        .text_color(palette.accent)
                                                                        .child(mode_label),
                                                                )
                                                                .child(
                                                                    div()
                                                                        .px_2()
                                                                        .py(px(1.5))
                                                                        .rounded_full()
                                                                        .bg(sync_color.opacity(0.14))
                                                                        .text_size(px(11.))
                                                                        .font_semibold()
                                                                        .text_color(sync_color)
                                                                        .child(sync_label),
                                                                )
                                                                .when_some(
                                                                    cat_name,
                                                                    |row, cname| {
                                                                        row.child(
                                                                            div()
                                                                                .px_2()
                                                                                .py(px(1.5))
                                                                                .rounded(px(5.))
                                                                                .bg(palette.surface2)
                                                                                .text_size(px(11.))
                                                                                .text_color(
                                                                                    palette
                                                                                        .text_secondary,
                                                                                )
                                                                                .child(cname),
                                                                        )
                                                                    },
                                                                )
                                                                .when(
                                                                    !item.tags.is_empty(),
                                                                    |row| {
                                                                        row.child(
                                                                            div()
                                                                                .px_2()
                                                                                .py(px(1.5))
                                                                                .rounded(px(5.))
                                                                                .bg(palette.surface2)
                                                                                .text_size(px(11.))
                                                                                .text_color(
                                                                                    palette
                                                                                        .text_muted,
                                                                                )
                                                                                .child(
                                                                                    item.tags
                                                                                        .iter()
                                                                                        .take(3)
                                                                                        .map(|t| {
                                                                                            format!(
                                                                                                "#{t}"
                                                                                            )
                                                                                        })
                                                                                        .collect::<Vec<_>>()
                                                                                        .join(" "),
                                                                                ),
                                                                        )
                                                                    },
                                                                ),
                                                        )
                                                        .when_some(time_text, |row, tm| {
                                                            row.child(
                                                                div()
                                                                    .text_size(px(11.5))
                                                                    .text_color(palette.text_muted)
                                                                    .child(format!("更新于 {tm}")),
                                                            )
                                                        }),
                                                )
                                                .child(
                                                    div()
                                                        .text_size(px(14.))
                                                        .font_semibold()
                                                        .text_color(palette.text_primary)
                                                        .child(title_text),
                                                )
                                                .when(!preview_text.is_empty(), |card| {
                                                    card.child(
                                                        div()
                                                            .text_size(px(12.5))
                                                            .line_height(px(18.))
                                                            .text_color(palette.text_secondary)
                                                            .child(preview_text),
                                                    )
                                                })
                                                .child(
                                                    h_flex()
                                                        .items_center()
                                                        .justify_between()
                                                        .gap_2()
                                                        .pt_1()
                                                        .child(
                                                            div()
                                                                .text_size(px(11.))
                                                                .text_color(palette.text_muted)
                                                                .child(format!(
                                                                    "草稿键：{}",
                                                                    item.draft_key
                                                                )),
                                                        )
                                                        .child(
                                                            h_flex()
                                                                .items_center()
                                                                .gap_1p5()
                                                                .child(
                                                                    Button::new((
                                                                        "draft-delete-btn",
                                                                        idx,
                                                                    ))
                                                                    .danger()
                                                                    .small()
                                                                    .icon(LucideIcon::Trash)
                                                                    .label("删除")
                                                                    .on_click(cx.listener(
                                                                        move |view, _, _, cx| {
                                                                            view.delete_draft_item(
                                                                                key_for_delete
                                                                                    .clone(),
                                                                                seq_for_delete,
                                                                                cx,
                                                                            );
                                                                        },
                                                                    )),
                                                                )
                                                                .child(
                                                                    Button::new((
                                                                        "draft-resume-btn",
                                                                        idx,
                                                                    ))
                                                                    .primary()
                                                                    .small()
                                                                    .icon(LucideIcon::SquarePen)
                                                                    .label("续写")
                                                                    .on_click(cx.listener(
                                                                        move |view, _, window, cx| {
                                                                            view.resume_draft_item(
                                                                                item_for_resume
                                                                                    .clone(),
                                                                                window,
                                                                                cx,
                                                                            );
                                                                        },
                                                                    )),
                                                                ),
                                                        ),
                                                )
                                        }))
                                        .into_any_element()
                                }),
                        ),
                )
                .into_any_element(),
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn render_confirm_modal_shell(
        id_prefix: &'static str,
        icon: Icon,
        icon_color: gpui_kit::Hsla,
        title: impl Into<SharedString>,
        body: AnyElement,
        buttons: Vec<AnyElement>,
        allow_backdrop_close: bool,
        palette: &ClaudePalette,
        on_backdrop_close: impl Fn(&gpui_kit::MouseDownEvent, &mut Window, &mut gpui_kit::App)
        + 'static,
    ) -> AnyElement {
        div()
            .id(SharedString::from(format!("{id_prefix}-backdrop")))
            .occlude()
            .absolute()
            .inset_0()
            .bg(rgba(0x00000072))
            .flex()
            .items_center()
            .justify_center()
            .p_6()
            .on_scroll(|_, _, cx| cx.stop_propagation())
            .when(allow_backdrop_close, |backdrop| {
                backdrop.on_mouse_down(MouseButton::Left, on_backdrop_close)
            })
            .child(
                v_flex()
                    .id(SharedString::from(format!("{id_prefix}-card")))
                    .w(px(470.))
                    .max_w_full()
                    .p_5()
                    .gap_3p5()
                    .rounded(px(14.))
                    .bg(palette.surface1)
                    .border_1()
                    .border_color(palette.border_strong)
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(
                        h_flex()
                            .items_center()
                            .gap_2()
                            .child(icon.size(px(17.)).text_color(icon_color))
                            .child(
                                div()
                                    .text_size(px(15.5))
                                    .font_bold()
                                    .text_color(palette.text_primary)
                                    .child(title.into()),
                            ),
                    )
                    .child(body)
                    .child(
                        h_flex()
                            .items_center()
                            .justify_end()
                            .gap_2()
                            .flex_wrap()
                            .children(buttons),
                    ),
            )
            .into_any_element()
    }

    fn render_pending_delete_post_confirm_overlay(
        &self,
        palette: &ClaudePalette,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let confirm = self.pending_delete_post_confirm.as_ref()?;
        let submitting = confirm.submitting;
        let post_no = confirm.post_number;

        let body = div()
            .text_size(px(13.))
            .line_height(px(20.))
            .text_color(palette.text_secondary)
            .child(format!(
                "确定要删除 #{post_no} 楼吗？删除后帖子内容将被标记为已删除并隐藏（若有恢复权限后续可恢复）。"
            ))
            .into_any_element();

        let buttons = vec![
            Button::new("confirm-delete-post-cancel")
                .ghost()
                .small()
                .disabled(submitting)
                .label("取消")
                .on_click(cx.listener(|view, _, _, cx| {
                    view.cancel_delete_post(cx);
                }))
                .into_any_element(),
            Button::new("confirm-delete-post-ok")
                .danger()
                .small()
                .disabled(submitting)
                .icon(Icon::new(LucideIcon::Trash))
                .loading(submitting)
                .loading_icon(IconName::LoaderCircle)
                .label(if submitting {
                    "正在删除..."
                } else {
                    "确认删除"
                })
                .on_click(cx.listener(|view, _, _, cx| {
                    view.confirm_delete_post(cx);
                }))
                .into_any_element(),
        ];

        Some(Self::render_confirm_modal_shell(
            "confirm-delete-post",
            Icon::new(LucideIcon::Trash),
            palette.error,
            format!("确认删除 #{post_no} 楼"),
            body,
            buttons,
            !submitting,
            palette,
            cx.listener(|view, _, _, cx| {
                view.cancel_delete_post(cx);
            }),
        ))
    }

    fn render_pending_reply_cost_confirm_overlay(
        &self,
        palette: &ClaudePalette,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let confirm = self.pending_reply_cost_confirm.as_ref()?;
        let cost = confirm.cost;
        let topic_id = confirm.topic_id;

        let body = div()
            .text_size(px(13.))
            .line_height(px(20.))
            .text_color(palette.text_secondary)
            .child(format!(
                "话题 #{topic_id} 设置了付费回复门槛，本次发送预计消耗 {cost} 积分。确认扣除并发表回复吗？"
            ))
            .into_any_element();

        let buttons = vec![
            Button::new("confirm-reply-cost-cancel")
                .ghost()
                .small()
                .label("取消")
                .on_click(cx.listener(|view, _, _, cx| {
                    view.cancel_reply_cost_submit(cx);
                }))
                .into_any_element(),
            Button::new("confirm-reply-cost-ok")
                .primary()
                .small()
                .icon(IconName::Check)
                .label(format!("确认消耗 {cost} 积分并发送"))
                .on_click(cx.listener(|view, _, window, cx| {
                    view.confirm_reply_cost_submit(window, cx);
                }))
                .into_any_element(),
        ];

        Some(Self::render_confirm_modal_shell(
            "confirm-reply-cost",
            Icon::new(LucideIcon::ShieldAlert),
            palette.warning,
            "回复积分消耗确认",
            body,
            buttons,
            true,
            palette,
            cx.listener(|view, _, _, cx| {
                view.cancel_reply_cost_submit(cx);
            }),
        ))
    }

    fn render_pending_unmodified_template_confirm_overlay(
        &self,
        palette: &ClaudePalette,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let _confirm_inst = self.pending_unmodified_template_confirm?;

        let body = div()
            .text_size(px(13.))
            .line_height(px(20.))
            .text_color(palette.text_secondary)
            .child("当前正文与该板块的默认模板完全一致，尚未做任何内容修改。是否仍按原模板发布？")
            .into_any_element();

        let buttons = vec![
            Button::new("confirm-template-cancel")
                .ghost()
                .small()
                .label("返回修改")
                .on_click(cx.listener(|view, _, _, cx| {
                    view.cancel_unmodified_template_submit(cx);
                }))
                .into_any_element(),
            Button::new("confirm-template-ok")
                .primary()
                .small()
                .icon(IconName::Check)
                .label("仍要发布")
                .on_click(cx.listener(|view, _, window, cx| {
                    view.confirm_unmodified_template_submit(window, cx);
                }))
                .into_any_element(),
        ];

        Some(Self::render_confirm_modal_shell(
            "confirm-unmodified-template",
            Icon::new(IconName::Info),
            palette.warning,
            "正文与模板相同",
            body,
            buttons,
            true,
            palette,
            cx.listener(|view, _, _, cx| {
                view.cancel_unmodified_template_submit(cx);
            }),
        ))
    }

    fn render_pending_composer_switch_confirm_overlay(
        &self,
        palette: &ClaudePalette,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let confirm = self.pending_composer_switch_confirm.as_ref()?;
        let can_keep_body = confirm.can_keep_body;
        let target_desc = match &confirm.target_action {
            PendingComposerSwitchAction::NewTopic => "新建话题".to_string(),
            PendingComposerSwitchAction::Reply {
                topic_id,
                topic_title,
                reply_to_post_number,
                ..
            } => match reply_to_post_number {
                Some(no) => format!("回复 #{no} 楼 · {topic_title} (#{topic_id})"),
                None => format!("回复话题 · {topic_title} (#{topic_id})"),
            },
            PendingComposerSwitchAction::EditPost { post_number, .. } => {
                format!("编辑 #{post_number} 楼")
            }
            PendingComposerSwitchAction::EditTopic => "编辑话题信息".to_string(),
            PendingComposerSwitchAction::PrivateMessage { recipients, .. } => {
                if recipients.is_empty() {
                    "撰写站内私信".to_string()
                } else {
                    format!("发送私信给 {}", recipients.join(", "))
                }
            }
            PendingComposerSwitchAction::ResumeDraft(item) => {
                let title = if item.title.trim().is_empty() {
                    item.draft_key.clone()
                } else {
                    item.title.clone()
                };
                format!("恢复草稿：{title}")
            }
        };

        let body = v_flex()
            .gap_2()
            .child(
                div()
                    .text_size(px(13.))
                    .line_height(px(20.))
                    .text_color(palette.text_secondary)
                    .child(confirm.summary.clone()),
            )
            .child(
                div()
                    .p_2p5()
                    .rounded(px(8.))
                    .bg(palette.background)
                    .border_1()
                    .border_color(palette.border.opacity(0.65))
                    .text_size(px(12.))
                    .text_color(palette.text_primary)
                    .child(format!("切换目标：{target_desc}")),
            )
            .into_any_element();

        let mut buttons = vec![
            Button::new("confirm-switch-cancel")
                .ghost()
                .small()
                .label("取消")
                .on_click(cx.listener(|view, _, _, cx| {
                    view.cancel_composer_switch(cx);
                }))
                .into_any_element(),
            Button::new("confirm-switch-discard")
                .danger()
                .small()
                .label("放弃原内容并切换")
                .on_click(cx.listener(|view, _, window, cx| {
                    view.confirm_composer_switch_discard(window, cx);
                }))
                .into_any_element(),
        ];
        if can_keep_body {
            buttons.push(
                Button::new("confirm-switch-keep-body")
                    .primary()
                    .small()
                    .icon(IconName::Check)
                    .label("保留正文切换目标")
                    .on_click(cx.listener(|view, _, window, cx| {
                        view.confirm_composer_switch_keep_body(window, cx);
                    }))
                    .into_any_element(),
            );
        }

        Some(Self::render_confirm_modal_shell(
            "confirm-composer-switch",
            Icon::new(LucideIcon::SquarePen),
            palette.warning,
            "切换编辑器目标确认",
            body,
            buttons,
            true,
            palette,
            cx.listener(|view, _, _, cx| {
                view.cancel_composer_switch(cx);
            }),
        ))
    }

    fn render_pending_withdraw_edit_confirm_overlay(
        &self,
        palette: &ClaudePalette,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let confirm = self.pending_withdraw_edit_confirm.as_ref()?;
        let preview = truncate_chars_preview(&confirm.raw, 160);

        let body = v_flex()
            .gap_2()
            .child(
                div()
                    .text_size(px(13.))
                    .line_height(px(20.))
                    .text_color(palette.text_secondary)
                    .child(format!(
                        "待审回复 (#{}) 未记录原始回复目标楼层（通常发生在冷启动后从服务端同步待审队列）。撤回并重新编辑后，将转为直接回复该话题。确定继续吗？",
                        confirm.reviewable_id
                    )),
            )
            .when(!preview.is_empty(), |col| {
                col.child(
                    div()
                        .p_2p5()
                        .rounded(px(8.))
                        .bg(palette.background)
                        .border_1()
                        .border_color(palette.border.opacity(0.65))
                        .text_size(px(12.))
                        .text_color(palette.text_primary)
                        .child(preview),
                )
            })
            .into_any_element();

        let buttons = vec![
            Button::new("confirm-withdraw-edit-cancel")
                .ghost()
                .small()
                .label("取消")
                .on_click(cx.listener(|view, _, _, cx| {
                    view.cancel_withdraw_and_edit_pending_post(cx);
                }))
                .into_any_element(),
            Button::new("confirm-withdraw-edit-ok")
                .primary()
                .small()
                .icon(LucideIcon::SquarePen)
                .label("确认撤回并转为回复话题")
                .on_click(cx.listener(|view, _, window, cx| {
                    view.confirm_withdraw_and_edit_pending_post(window, cx);
                }))
                .into_any_element(),
        ];

        Some(Self::render_confirm_modal_shell(
            "confirm-withdraw-edit",
            Icon::new(LucideIcon::ShieldAlert),
            palette.warning,
            "缺少原回复目标楼层",
            body,
            buttons,
            true,
            palette,
            cx.listener(|view, _, _, cx| {
                view.cancel_withdraw_and_edit_pending_post(cx);
            }),
        ))
    }

    fn render_pending_draft_restore_confirm_overlay(
        &self,
        palette: &ClaudePalette,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let confirm = self.pending_draft_restore_confirm.as_ref()?;
        let raw_preview = truncate_chars_preview(&confirm.raw, 160);

        let body = v_flex()
            .gap_2()
            .child(
                div()
                    .text_size(px(13.))
                    .line_height(px(20.))
                    .text_color(palette.text_secondary)
                    .child(format!(
                        "发现来自{}的草稿（{} · 序号 v{}），而你在等待加载期间已修改了当前编辑器。是否恢复该草稿并覆盖当前输入？",
                        confirm.source_label, confirm.draft_key, confirm.draft_sequence
                    )),
            )
            .when(
                !confirm.title.trim().is_empty() || !raw_preview.is_empty(),
                |col| {
                    col.child(
                        v_flex()
                            .p_2p5()
                            .gap_1()
                            .rounded(px(8.))
                            .bg(palette.background)
                            .border_1()
                            .border_color(palette.border.opacity(0.65))
                            .when(!confirm.title.trim().is_empty(), |box_col| {
                                box_col.child(
                                    div()
                                        .text_size(px(12.5))
                                        .font_semibold()
                                        .text_color(palette.text_primary)
                                        .child(confirm.title.clone()),
                                )
                            })
                            .when(!raw_preview.is_empty(), |box_col| {
                                box_col.child(
                                    div()
                                        .text_size(px(12.))
                                        .text_color(palette.text_secondary)
                                        .child(raw_preview),
                                )
                            }),
                    )
                },
            )
            .into_any_element();

        let buttons = vec![
            Button::new("confirm-draft-restore-ignore")
                .ghost()
                .small()
                .label("忽略（保留当前内容）")
                .on_click(cx.listener(|view, _, _, cx| {
                    view.dismiss_pending_draft_restore(cx);
                }))
                .into_any_element(),
            Button::new("confirm-draft-restore-apply")
                .primary()
                .small()
                .icon(IconName::Check)
                .label("恢复并覆盖")
                .on_click(cx.listener(|view, _, window, cx| {
                    view.apply_pending_draft_restore(window, cx);
                }))
                .into_any_element(),
        ];

        Some(Self::render_confirm_modal_shell(
            "confirm-draft-restore",
            Icon::new(LucideIcon::FileText),
            palette.accent,
            "发现更新草稿",
            body,
            buttons,
            true,
            palette,
            cx.listener(|view, _, _, cx| {
                view.dismiss_pending_draft_restore(cx);
            }),
        ))
    }

    fn render_pending_draft_conflict_submit_confirm_overlay(
        &self,
        palette: &ClaudePalette,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let _confirm_inst = self.pending_draft_conflict_submit_confirm?;

        let body = div()
            .text_size(px(13.))
            .line_height(px(20.))
            .text_color(palette.text_secondary)
            .child("当前草稿存在未解决的 409 版本冲突（云端可能已在其他端更新）。建议先拉取云端草稿同步最新序号；若确认本地内容准确无误，也可强制继续发布。")
            .into_any_element();

        let buttons = vec![
            Button::new("confirm-draft-conflict-cancel")
                .ghost()
                .small()
                .label("取消")
                .on_click(cx.listener(|view, _, _, cx| {
                    view.cancel_draft_conflict_submit(cx);
                }))
                .into_any_element(),
            Button::new("confirm-draft-conflict-reload")
                .outline()
                .small()
                .icon(IconName::RefreshCw)
                .label("拉取云端覆盖")
                .on_click(cx.listener(|view, _, window, cx| {
                    view.cancel_draft_conflict_submit(cx);
                    view.reload_cloud_draft_for_composer(window, cx);
                }))
                .into_any_element(),
            Button::new("confirm-draft-conflict-force")
                .danger()
                .small()
                .icon(IconName::Check)
                .label("忽略冲突仍发布")
                .on_click(cx.listener(|view, _, window, cx| {
                    view.confirm_draft_conflict_submit(window, cx);
                }))
                .into_any_element(),
        ];

        Some(Self::render_confirm_modal_shell(
            "confirm-draft-conflict-submit",
            Icon::new(LucideIcon::ShieldAlert),
            palette.warning,
            "存在未解草稿版本冲突 (409)",
            body,
            buttons,
            true,
            palette,
            cx.listener(|view, _, _, cx| {
                view.cancel_draft_conflict_submit(cx);
            }),
        ))
    }

    fn render_pending_uncertain_resend_confirm_overlay(
        &self,
        palette: &ClaudePalette,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let key = self.pending_uncertain_resend_confirm.as_ref()?;
        let err_summary = self
            .uncertain_submissions
            .get(key)
            .map(|s| s.error_summary.clone());

        let body = v_flex()
            .gap_2()
            .child(
                div()
                    .text_size(px(13.))
                    .line_height(px(20.))
                    .text_color(palette.text_secondary)
                    .child("尚未通过只读核对确认上次提交结果。若服务端实际已经接收成功，直接按原快照重发可能导致重复发帖或重复回复。建议先取消并点击“只读核对状态”；仅在确认需要重发时继续。"),
            )
            .when_some(err_summary, |col, summary| {
                col.child(
                    div()
                        .p_2p5()
                        .rounded(px(8.))
                        .bg(palette.background)
                        .border_1()
                        .border_color(palette.border.opacity(0.65))
                        .text_size(px(12.))
                        .text_color(palette.text_muted)
                        .child(format!("上次异常原因：{summary}")),
                )
            })
            .into_any_element();

        let buttons = vec![
            Button::new("confirm-uncertain-resend-cancel")
                .ghost()
                .small()
                .label("取消（先去核对）")
                .on_click(cx.listener(|view, _, _, cx| {
                    view.cancel_resend_uncertain_submission(cx);
                }))
                .into_any_element(),
            Button::new("confirm-uncertain-resend-ok")
                .danger()
                .small()
                .icon(IconName::RefreshCw)
                .label("确认按原快照重发")
                .on_click(cx.listener(|view, _, _, cx| {
                    view.confirm_resend_uncertain_submission(cx);
                }))
                .into_any_element(),
        ];

        Some(Self::render_confirm_modal_shell(
            "confirm-uncertain-resend",
            Icon::new(LucideIcon::ShieldAlert),
            palette.error,
            "未核对结果直接重发确认",
            body,
            buttons,
            true,
            palette,
            cx.listener(|view, _, _, cx| {
                view.cancel_resend_uncertain_submission(cx);
            }),
        ))
    }

    fn render_pending_close_composer_confirm_overlay(
        &self,
        palette: &ClaudePalette,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let confirm_inst = self.pending_close_composer_confirm?;
        let comp = self
            .composer
            .as_ref()
            .filter(|c| c.instance_id == confirm_inst);
        let is_edit_mode = comp.is_some_and(|c| {
            matches!(
                c.mode,
                ComposerMode::EditPost { .. } | ComposerMode::EditTopic { .. }
            )
        });
        let is_busy = comp.is_some_and(|c| c.submitting || c.uploading_count > 0);

        let msg = if is_busy {
            "当前编辑器正在提交或上传附件，立即关闭可能中断当前界面上下文。你可以保留草稿或确认放弃后关闭。"
        } else if is_edit_mode {
            "当前楼层或话题的编辑尚未提交保存。关闭编辑器前可先保留本地快照或直接放弃修改。"
        } else {
            "当前编辑器尚有未发送的内容修改。是否将草稿保存到草稿箱后再关闭？"
        };

        let body = div()
            .text_size(px(13.))
            .line_height(px(20.))
            .text_color(palette.text_secondary)
            .child(msg)
            .into_any_element();

        let buttons = vec![
            Button::new("confirm-close-composer-cancel")
                .ghost()
                .small()
                .label("取消")
                .on_click(cx.listener(|view, _, _, cx| {
                    view.cancel_close_composer(cx);
                }))
                .into_any_element(),
            Button::new("confirm-close-composer-discard")
                .danger()
                .small()
                .icon(Icon::new(LucideIcon::Trash))
                .label("放弃草稿并关闭")
                .on_click(cx.listener(|view, _, window, cx| {
                    view.confirm_close_composer_discard(cx);
                    view.focus_workspace_root(window, cx);
                }))
                .into_any_element(),
            Button::new("confirm-close-composer-save")
                .primary()
                .small()
                .icon(IconName::Check)
                .label("保存草稿并关闭")
                .on_click(cx.listener(|view, _, window, cx| {
                    view.confirm_close_composer_save_and_close(cx);
                    view.focus_workspace_root(window, cx);
                }))
                .into_any_element(),
        ];

        Some(Self::render_confirm_modal_shell(
            "confirm-close-composer",
            Icon::new(LucideIcon::SquarePen),
            palette.warning,
            "关闭编辑器确认",
            body,
            buttons,
            true,
            palette,
            cx.listener(|view, _, _, cx| {
                view.cancel_close_composer(cx);
            }),
        ))
    }

    /// 窗口顶部居中 CFluxDo 语义胶囊提示：四态徽章、可选过盾直达、不阻断下方正文滚动与输入。
    fn render_floating_toast(
        &self,
        palette: &ClaudePalette,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let toast = self.toast.as_ref()?;
        let (accent_color, icon_el): (gpui_kit::Hsla, Icon) = match toast.level {
            ToastLevel::Info => (palette.accent, Icon::new(IconName::Info)),
            ToastLevel::Success => (palette.success, Icon::new(IconName::Check)),
            ToastLevel::Warning => (
                palette.warning,
                Icon::new(gpui_kit::assets::IconName::ShieldAlert),
            ),
            ToastLevel::Error => (palette.error, Icon::new(IconName::CircleAlert)),
        };

        Some(
            div()
                .id("top-toast-host")
                .absolute()
                .top(px(14.))
                .left_0()
                .right_0()
                .flex()
                .justify_center()
                .px_6()
                .child(
                    h_flex()
                        .id("top-toast-capsule")
                        .occlude()
                        .max_w(px(640.))
                        .px_3p5()
                        .py_2()
                        .gap_2p5()
                        .items_center()
                        .rounded_full()
                        .bg(palette.surface1)
                        .border_1()
                        .border_color(accent_color.opacity(0.55))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .child(
                            div()
                                .w(px(22.))
                                .h(px(22.))
                                .flex_shrink_0()
                                .rounded_full()
                                .bg(accent_color.opacity(0.16))
                                .flex()
                                .items_center()
                                .justify_center()
                                .child(icon_el.size(px(13.)).text_color(accent_color)),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_size(px(13.))
                                .font_medium()
                                .text_color(palette.text_primary)
                                .child(toast.message.clone()),
                        )
                        .when(toast.action_cf, |row| {
                            row.child(
                                Button::new("toast-cf-btn")
                                    .primary()
                                    .small()
                                    .disabled(self.auth_in_flight)
                                    .label("立即过盾")
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        view.trigger_cf_shield_click(cx);
                                    })),
                            )
                        })
                        .when_some(toast.action_topic, |row, (tid, post_no)| {
                            let label = if let Some(pno) = post_no {
                                format!("查看 #{pno} 楼")
                            } else {
                                "打开话题".to_string()
                            };
                            row.child(
                                Button::new("toast-open-topic-btn")
                                    .primary()
                                    .small()
                                    .label(label)
                                    .on_click(cx.listener(move |view, _, _, cx| {
                                        view.select_topic(tid, post_no, cx);
                                        view.clear_toast(cx);
                                    })),
                            )
                        })
                        .when(toast.action_pending_posts, |row| {
                            row.child(
                                Button::new("toast-open-pending-posts-btn")
                                    .primary()
                                    .small()
                                    .label("查看待审核")
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        view.clear_toast(cx);
                                        view.open_pending_posts_panel(cx);
                                    })),
                            )
                        })
                        .child(
                            Button::new("toast-close-btn")
                                .ghost()
                                .small()
                                .icon(IconName::Close)
                                .tooltip("关闭提示")
                                .on_click(cx.listener(|view, _, _, cx| {
                                    view.clear_toast(cx);
                                })),
                        ),
                )
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::{
        compute_popup_position, compute_site_menu_popover_position, truncate_chars_preview,
    };

    #[test]
    fn truncate_chars_preview_respects_utf8_boundaries() {
        assert_eq!(truncate_chars_preview("  你好世界abc  ", 10), "你好世界abc");
        assert_eq!(truncate_chars_preview("你好世界abc", 4), "你好世界…");
        assert_eq!(truncate_chars_preview("   ", 5), "");
    }

    #[test]
    fn computes_dynamic_popup_position_with_edge_flip_and_clamp() {
        // 中央区域：默认向右下方偏移 (+4, +4)
        assert_eq!(
            compute_popup_position(400.0, 300.0, 222.0, 180.0, 1280.0, 800.0, 8.0),
            (404.0, 304.0)
        );
        // 靠右边：右侧空间不足时向左翻转，依然贴近鼠标
        assert_eq!(
            compute_popup_position(1200.0, 300.0, 222.0, 180.0, 1280.0, 800.0, 8.0),
            (974.0, 304.0)
        );
        // 中下位置：下方不足时向上翻转，右侧保留在鼠标右方（不发生固定左侧或卡 560px）
        assert_eq!(
            compute_popup_position(500.0, 680.0, 222.0, 220.0, 1280.0, 800.0, 8.0),
            (504.0, 456.0)
        );
        // 超出极小视口：自动钳位到安全可视区域内
        assert_eq!(
            compute_popup_position(20.0, 10.0, 222.0, 180.0, 200.0, 160.0, 8.0),
            (8.0, 8.0)
        );
    }

    #[test]
    fn computes_site_menu_popover_position_under_titlebar_and_clamps_to_viewport() {
        // 常规窗口：始终锚定在标题栏站点切换按钮正下方，不随左侧栏宽度偏移
        assert_eq!(
            compute_site_menu_popover_position(1280.0, 766.0, false),
            (158.0, 4.0)
        );
        assert_eq!(
            compute_site_menu_popover_position(1280.0, 766.0, true),
            (226.0, 4.0)
        );
        // 窄窗口：向右钳位确保 248px 浮层不溢出右侧边界
        assert_eq!(
            compute_site_menu_popover_position(320.0, 400.0, false),
            (64.0, 4.0)
        );
        // 极小视口：安全退回最小边距
        assert_eq!(
            compute_site_menu_popover_position(200.0, 160.0, false),
            (8.0, 4.0)
        );
    }
}
