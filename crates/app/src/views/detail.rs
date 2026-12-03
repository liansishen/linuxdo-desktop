//! 右栏帖子阅读面板（对齐图 2 通透无框画布 + 发丝线楼层 + 右侧悬浮时间轴 `TopicReadingRail`）。

use std::{
    cell::RefCell,
    collections::HashMap,
    rc::Rc,
};

use gpui_kit::{
    AnyElement, App, Bounds, ClickEvent, Context, InteractiveElement as _, IntoElement, MouseButton,
    MouseDownEvent, ObjectFit, ParentElement as _, Pixels, Refineable as _,
    SharedString, StatefulInteractiveElement as _, Styled, StyledImage as _, WeakEntity,
    assets::IconName as LucideIcon,
    component::{
        Disableable as _, Icon, IconName, Sizable as _, StyledExt as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        input::Input,
        scroll::ScrollableElement as _,
        text::TextView,
        v_flex,
    },
    div, img, prelude::FluentBuilder as _, px, relative, rgba,
};
use linuxdo_core::time::format_relative_cn;
use linuxdo_discourse::{PostPoll, TopicDetailData, TopicPost};
use linuxdo_richtext::{
    CodeBlock, DetailsBlock, MathBlock, MediaBlock, MediaBlockKind, MermaidBlock, PollBlock,
    PostContentBlock, PostImage, QuoteCardBlock, SpoilerBlock, apply_pangu_spacing,
    apply_pangu_spacing_html, extract_internal_topic_id,
};

use super::{
    components::{
        build_text_tooltip, format_compact_count, quote_shell_style, render_category_icon,
        render_round_avatar, style_rich_text_view,
    },
    tier3_tools::{
        build_latex_viewer_html, build_media_player_html, build_mermaid_viewer_html,
        build_nested_rendered_rows,
    },
};
use crate::{
    theme::{ClaudePalette, resolve_category_color},
    workspace::{
        ActiveTopicDetail, RenderedPost, SITE_ORIGIN, WorkspaceTabKind, WorkspaceView,
        infer_current_post_number_from_snapshot, strip_html_plain_text,
    },
};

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
            if max_offset_y > 1.0
                && (max_offset_y - scrolled_y) <= 560.0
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
            .when(self.focus_reading_mode && self.detail.is_some() && is_topic_tab, |col| {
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
                None | Some(WorkspaceTabKind::Topic(_)) => h_flex()
                    .flex_1()
                    .w_full()
                    .min_w_0()
                    .min_h_0()
                    .overflow_hidden()
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .h_full()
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
                                    .child(if self.detail_loading {
                                        v_flex()
                                            .size_full()
                                            .items_center()
                                            .justify_center()
                                            .gap_2()
                                            .text_size(px(14.5))
                                            .text_color(palette.text_muted)
                                            .child(Icon::new(IconName::LoaderCircle))
                                            .child("正在拉取话题正文与楼层...")
                                            .into_any_element()
                                    } else if let Some(active) = &self.detail {
                                        let detail = &active.data;
                                        let total_stream = detail
                                            .stream_post_ids
                                            .len()
                                            .max(active.rendered_posts.len());
                                        let earlier_remaining = active.earlier_remaining_count();
                                        let op_username = active
                                            .rendered_posts
                                            .iter()
                                            .find(|rp| rp.post.post_number == 1)
                                            .map(|rp| rp.post.username.clone())
                                            .or_else(|| {
                                                self.topics
                                                    .iter()
                                                    .find(|t| t.id == detail.id)
                                                    .map(|t| t.author_username.clone())
                                            })
                                            .or_else(|| {
                                                active
                                                    .rendered_posts
                                                    .first()
                                                    .map(|rp| rp.post.username.clone())
                                            })
                                            .unwrap_or_default();
                                        let op_label = active
                                            .rendered_posts
                                            .iter()
                                            .find(|rp| rp.post.username == op_username)
                                            .and_then(|rp| rp.post.name.as_deref())
                                            .filter(|n| !n.trim().is_empty())
                                            .map(|n| n.to_string())
                                            .unwrap_or_else(|| format!("@{op_username}"));
                                        let visible_posts: Vec<&RenderedPost> = active
                                            .rendered_posts
                                            .iter()
                                            .filter(|rp| {
                                                !self.only_op_filter || rp.post.username == op_username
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
                                        let mut rendered_post_numbers: Vec<u32> =
                                            Vec::with_capacity(display_rows.len());
                                        let mut rendered_items: Vec<AnyElement> =
                                            Vec::with_capacity(display_rows.len());
                                        for (nested_meta, rp) in display_rows {
                                            rendered_post_numbers.push(rp.post.post_number);
                                            let can_edit_post = rp.post.can_edit
                                                || current_uname
                                                    .is_some_and(|u| u == rp.post.username);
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
                                                    .on_scroll(cx.listener(
                                                        |view, _, _, _| {
                                                            view.clear_scroll_anchor();
                                                        },
                                                    ))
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
                            }),
                    )
                    // 右侧透明悬浮阅读时间轴（受 AI 抽屉自动隐藏开关控制）
                    .when(
                        self.reading_rail_visible
                            && !(self.ai_assistant_overlay.open
                                && self.app_settings.ai_drawer_auto_hide_reading_rail)
                            && self.detail.is_some()
                            && !self.detail_loading,
                        |flex| {
                            if let Some(active) = &self.detail {
                                flex.child(self.render_reading_rail(
                                    active,
                                    scroll_ratio,
                                    scrolled_y,
                                    max_offset_y,
                                    &palette,
                                    cx,
                                ))
                            } else {
                                flex
                            }
                        },
                    )
                    .into_any_element(),
            })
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
                        let type_icon: Icon = match &tab.kind {
                            WorkspaceTabKind::Topic(_) => {
                                if is_pinned {
                                    Icon::new(LucideIcon::Pin).size(px(12.5))
                                } else {
                                    Icon::new(LucideIcon::FileText).size(px(12.5))
                                }
                            }
                            WorkspaceTabKind::Profile(_) => {
                                Icon::new(LucideIcon::User).size(px(12.5))
                            }
                            WorkspaceTabKind::Settings => {
                                Icon::new(IconName::Settings).size(px(12.5))
                            }
                            WorkspaceTabKind::LdStore => {
                                Icon::new(LucideIcon::ShoppingBag).size(px(12.5))
                            }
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
                            .child(type_icon.text_color(if is_pinned || active {
                                palette.accent
                            } else {
                                palette.text_muted
                            }))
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
                            .icon(if self.loading_earlier_posts {
                                IconName::LoaderCircle
                            } else {
                                IconName::ChevronUp
                            })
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

        v_flex()
            .pb_4()
            .gap_2p5()
            .border_b_1()
            .border_color(palette.border.opacity(0.75))
            // 1. 大号粗体主标题 + 阅读菜单收起态展开按钮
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
                    .when(!self.reading_rail_visible, |row| {
                        row.child(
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
            // 2. 分类软胶囊 + 标签软胶囊
            .child(
                h_flex()
                    .items_center()
                    .gap_2()
                    .flex_wrap()
                    .child(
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
                    .when(detail.has_accepted_answer, |this| {
                        this.child(
                            div()
                                .px_2p5()
                                .py(px(3.))
                                .rounded_full()
                                .bg(palette.success.opacity(0.14))
                                .text_size(px(13.))
                                .text_color(palette.success)
                                .child("已有解决方案"),
                        )
                    })
                    .when(detail.closed, |this| {
                        this.child(
                            div()
                                .px_2p5()
                                .py(px(3.))
                                .rounded_full()
                                .bg(palette.surface2)
                                .text_size(px(13.))
                                .text_color(palette.text_muted)
                                .child("已关闭"),
                        )
                    })
                    .children(detail.tags.iter().map(|tag| {
                        h_flex()
                            .items_center()
                            .gap_1p5()
                            .px_2p5()
                            .py(px(3.))
                            .rounded_full()
                            .bg(palette.surface1)
                            .child(
                                div()
                                    .w(px(5.))
                                    .h(px(5.))
                                    .rounded_full()
                                    .bg(palette.text_muted.opacity(0.65)),
                            )
                            .child(
                                div()
                                    .text_size(px(13.))
                                    .text_color(palette.text_secondary)
                                    .child(tag.clone()),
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
    }

    #[allow(clippy::too_many_arguments)]
    fn render_post_item(
        &self,
        topic_id: u64,
        rendered: &RenderedPost,
        nested: NestedDisplayMeta,
        can_edit_post: bool,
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
        let is_op = post.post_number == 1;
        let is_nested_child = nested.active && nested.depth > 0 && !is_op;
        let effective_depth = if is_nested_child {
            nested.depth.min(4)
        } else {
            0
        };
        let avatar_px = if !nested.active || is_op {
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

        let weak_profile = weak_view.clone();
        let profile_uname = post.username.clone();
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
                    // 1. 头部：左（紧包裹的圆形头像 + 昵称/@username + 身份/方案/设备徽章），右（CFluxDo 风格被回复指示胶囊 + 时间 + #楼号）
                    .child(
                        h_flex()
                            .items_start()
                            .justify_between()
                            .gap_3()
                            .child(
                                h_flex()
                                    .items_center()
                                    .gap_2p5()
                                    .min_w_0()
                                    .flex_1()
                                    .flex_wrap()
                                    .child(
                                        h_flex()
                                            .id(("post-author-link", post_id_usize))
                                            .items_center()
                                            .gap_2p5()
                                            .flex_shrink_0()
                                            .cursor_pointer()
                                            .rounded(px(8.))
                                            .px(px(2.))
                                            .py(px(1.))
                                            .hover(|s| s.bg(palette.surface2.opacity(0.65)))
                                            .on_click(move |_, _, cx| {
                                                let uname = profile_uname.clone();
                                                let _ = weak_profile.update(cx, |view, cx| {
                                                    view.open_user_card(uname, Some(topic_id), cx);
                                                });
                                            })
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
                                                    .gap(px(2.))
                                                    .child(
                                                        div()
                                                            .text_size(px(if is_nested_child {
                                                                13.5
                                                            } else {
                                                                15.
                                                            }))
                                                            .font_semibold()
                                                            .text_color(palette.text_primary)
                                                            .child(author_display_name.to_string()),
                                                    )
                                                    .child(
                                                        h_flex()
                                                            .items_center()
                                                            .gap_1p5()
                                                            .flex_wrap()
                                                            .child(
                                                                div()
                                                                    .text_size(px(12.5))
                                                                    .text_color(palette.text_muted)
                                                                    .child(format!(
                                                                        "@{}",
                                                                        post.username
                                                                    )),
                                                            )
                                                            .when_some(
                                                                post.ios_device_name.as_ref(),
                                                                |row, dev| {
                                                                    row.child(
                                                                        h_flex()
                                                                            .items_center()
                                                                            .gap_1()
                                                                            .px_1p5()
                                                                            .py(px(1.))
                                                                            .rounded(px(4.))
                                                                            .bg(palette.surface1)
                                                                            .text_size(px(11.))
                                                                            .text_color(
                                                                                palette.text_muted,
                                                                            )
                                                                            .child(
                                                                                Icon::new(
                                                                                    LucideIcon::Smartphone,
                                                                                )
                                                                                .size(px(11.)),
                                                                            )
                                                                            .child(dev.clone()),
                                                                    )
                                                                },
                                                            ),
                                                    ),
                                            ),
                                    )
                                    .when(post.admin || post.moderator, |this| {
                                        this.child(
                                            div()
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
                                    .when(post.accepted_answer, |this| {
                                        this.child(
                                            div()
                                                .px_1p5()
                                                .py(px(1.))
                                                .rounded(px(4.))
                                                .bg(palette.success.opacity(0.14))
                                                .text_size(px(11.5))
                                                .text_color(palette.success)
                                                .child("解决方案"),
                                        )
                                    }),
                            )
                            .child(
                                h_flex()
                                    .items_center()
                                    .gap_2p5()
                                    .flex_shrink_0()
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
                                                .items_center()
                                                .gap_1p5()
                                                .px_2()
                                                .py(px(3.))
                                                .rounded_full()
                                                .cursor_pointer()
                                                .bg(palette.accent.opacity(0.08))
                                                .border_1()
                                                .border_color(palette.accent.opacity(0.16))
                                                .hover(|s| {
                                                    s.bg(palette.accent_soft)
                                                        .border_color(palette.accent.opacity(0.35))
                                                })
                                                .on_click(move |_, _, cx| {
                                                    let _ = weak_ref.update(cx, |view, cx| {
                                                        view.open_quoted_post_preview(
                                                            target_no, cx,
                                                        );
                                                    });
                                                })
                                                .child(
                                                    Icon::new(LucideIcon::Reply)
                                                        .size(px(12.5))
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
                                                            px(18.),
                                                            palette,
                                                            None,
                                                            false,
                                                        ))
                                                    },
                                                )
                                                .child(
                                                    div()
                                                        .text_size(px(11.5))
                                                        .font_medium()
                                                        .text_color(palette.accent)
                                                        .child(format!("#{target_no}")),
                                                ),
                                        )
                                    })
                                    .child({
                                        let post_ver = post.version;
                                        let weak_rev = weak_view.clone();
                                        v_flex()
                                            .items_end()
                                            .gap(px(2.))
                                            .child(
                                                h_flex()
                                                    .items_center()
                                                    .gap_1p5()
                                                    .when(nested.active && nested.direct_children > 0, |row| {
                                                        row.child(
                                                            div()
                                                                .id(("post-nested-toggle", post_id_usize))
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
                                                    .child(
                                                        div()
                                                            .text_size(px(12.5))
                                                            .text_color(palette.text_muted)
                                                            .child(time_label),
                                                    ),
                                            )
                                            .child(
                                                div()
                                                    .text_size(px(12.))
                                                    .text_color(palette.text_muted.opacity(0.75))
                                                    .child(format!("#{post_no}")),
                                            )
                                    }),
                            ),
                    )
                    // 2. 通透舒适的正文区（支持行内 Emoji、交互富文本块、选中文本右键菜单及原生引用卡片）
                    .child({
                        let weak_ctx = weak_view.clone();
                        let ctx_username = post.username.clone();
                        div()
                            .id(("post-body-wrap", post_id_usize))
                            .w_full()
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
                                                    Icon::new(IconName::LoaderCircle).size(px(13.))
                                                } else {
                                                    Icon::new(LucideIcon::MessageSquare)
                                                        .size(px(13.))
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
                                                    .px_2p5()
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
                                                    .border_1()
                                                    .border_color(if user_reacted {
                                                        palette.accent.opacity(0.4)
                                                    } else {
                                                        palette.border.opacity(0.5)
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
                                        "回复该楼层",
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
                                                "更多操作（复制链接/附图/引用/举报）",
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
        tooltip: &'static str,
        palette: &ClaudePalette,
        on_click: impl Fn(&gpui_kit::ClickEvent, &mut gpui_kit::Window, &mut App) + 'static,
    ) -> impl IntoElement {
        div()
            .id(id)
            .px_2()
            .py_1()
            .rounded(px(8.))
            .cursor_pointer()
            .tooltip(build_text_tooltip(tooltip))
            .flex()
            .items_center()
            .justify_center()
            .bg(if active {
                palette.accent_soft
            } else {
                rgba(0x00000000).into()
            })
            .text_color(if active {
                palette.accent
            } else {
                palette.text_muted
            })
            .hover(|s| s.bg(palette.surface1).text_color(palette.text_primary))
            .on_click(on_click)
            .child(icon)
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
                    .child(Icon::new(IconName::LoaderCircle).size(px(15.)))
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
                div()
                    .text_size(px(13.))
                    .text_color(palette.text_muted)
                    .child(format!("— 已加载全部 {total_stream} 层 —"))
                    .into_any_element()
            } else {
                div().into_any_element()
            },
        )
    }

    /// 渲染右侧阅读控制菜单：1.顶栏切换+收起 / 2.进度轴或目录大纲 / 3.回复与AI主操作 / 4.2×2状态网格 / 5.底部5图标栏。
    fn render_reading_rail(
        &self,
        active: &ActiveTopicDetail,
        scroll_ratio: f32,
        scrolled_y: f32,
        max_offset_y: f32,
        palette: &ClaudePalette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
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
        let top_date_label = loaded_posts
            .first()
            .map(|rp| format_relative_cn(&rp.post.created_at))
            .unwrap_or_else(|| "开头".to_string());

        let toc_items: Vec<(u32, u8, String)> = active
            .rendered_posts
            .iter()
            .flat_map(|rp| {
                let pno = rp.post.post_number;
                rp.toc_entries
                    .iter()
                    .map(move |entry| (pno, entry.level, entry.title.clone()))
            })
            .collect();

        let track_height: f32 = 124.0;
        let thumb_height: f32 = 24.0;
        let thumb_top = (track_height - thumb_height) * effective_ratio;
        let topic_id = active.data.id;
        let topic_title = active.data.title.clone();
        let topic_slug = active.data.slug.clone();
        let topic_web_url = format!("{}/t/{}/{}", self.site_origin(), topic_slug, topic_id);
        let bounds_cell = self.timeline_track_bounds.clone();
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

        v_flex()
            .w(px(220.))
            .flex_shrink_0()
            .h_full()
            .min_h_0()
            .bg(palette.background)
            .border_l_1()
            .border_color(palette.border.opacity(0.6))
            .child(
                div()
                    .id("reading-rail-scroll")
                    .size_full()
                    .min_h_0()
                    .overflow_y_scroll()
                    .px_3()
                    .py_3()
                    .child(
                        v_flex()
                            .w_full()
                            .gap_2p5()
                            // 1. 顶栏：左侧「进度 / 大纲」分段切换，右侧紧凑收起按钮
                            .child(
                                h_flex()
                                    .w_full()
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
                                                    .bg(if !self.rail_toc_tab {
                                                        palette.surface2
                                                    } else {
                                                        rgba(0x00000000).into()
                                                    })
                                                    .text_color(if !self.rail_toc_tab {
                                                        palette.text_primary
                                                    } else {
                                                        palette.text_muted
                                                    })
                                                    .when(!self.rail_toc_tab, |d| d.font_semibold())
                                                    .on_click(cx.listener(|view, _, _, cx| {
                                                        view.set_rail_toc_mode(false, cx);
                                                    }))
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
                                                    .bg(if self.rail_toc_tab {
                                                        palette.surface2
                                                    } else {
                                                        rgba(0x00000000).into()
                                                    })
                                                    .text_color(if self.rail_toc_tab {
                                                        palette.text_primary
                                                    } else {
                                                        palette.text_muted
                                                    })
                                                    .when(self.rail_toc_tab, |d| d.font_semibold())
                                                    .on_click(cx.listener(|view, _, _, cx| {
                                                        view.set_rail_toc_mode(true, cx);
                                                    }))
                                                    .child(if toc_items.is_empty() {
                                                        "大纲".to_string()
                                                    } else {
                                                        format!("大纲({})", toc_items.len())
                                                    }),
                                            ),
                                    )
                                    .child(
                                        Button::new("rail-collapse-btn")
                                            .ghost()
                                            .small()
                                            .icon(IconName::PanelRightClose)
                                            .tooltip("收起右侧阅读菜单")
                                            .on_click(cx.listener(|view, _, _, cx| {
                                                view.toggle_reading_rail(cx);
                                            })),
                                    ),
                            )
                            // 2. 导航区：进度模式（轨道 + 楼层/时间 + 回到顶部 + 跳楼）OR 大纲目录模式
                            .child(
                                v_flex()
                                    .w_full()
                                    .p_2p5()
                                    .gap_2()
                                    .rounded(px(10.))
                                    .bg(palette.surface1.opacity(0.65))
                                    .border_1()
                                    .border_color(palette.border.opacity(0.7))
                                    .child(if !self.rail_toc_tab {
                                        v_flex()
                                            .w_full()
                                            .gap_2()
                                            .child(
                                                h_flex()
                                                    .w_full()
                                                    .items_stretch()
                                                    .gap_2p5()
                                                    .on_children_prepainted(move |children_bounds, _, _| {
                                                        if let Some(b) = children_bounds.first().copied() {
                                                            bounds_cell.set(Some(b));
                                                        }
                                                    })
                                                    .child(
                                                        div()
                                                            .id("reading-rail-timeline-track")
                                                            .w(px(20.))
                                                            .h(px(track_height))
                                                            .flex_shrink_0()
                                                            .cursor_pointer()
                                                            .flex()
                                                            .justify_center()
                                                            .on_mouse_down(
                                                                MouseButton::Left,
                                                                cx.listener(|view, ev: &MouseDownEvent, _, cx| {
                                                                    cx.stop_propagation();
                                                                    view.begin_timeline_scrub(
                                                                        f32::from(ev.position.y),
                                                                        cx,
                                                                    );
                                                                }),
                                                            )
                                                            .child(
                                                                div()
                                                                    .relative()
                                                                    .w(px(6.))
                                                                    .h(px(track_height))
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
                                                                            .left(px(if scrubbing { 0. } else { 1. }))
                                                                            .w(px(if scrubbing { 6. } else { 4. }))
                                                                            .h(px(thumb_height))
                                                                            .rounded_full()
                                                                            .bg(if scrubbing {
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
                                                            .justify_between()
                                                            .py(px(2.))
                                                            .child(
                                                                div()
                                                                    .text_size(px(11.5))
                                                                    .text_color(palette.text_muted)
                                                                    .truncate()
                                                                    .child(top_date_label),
                                                            )
                                                            .child(
                                                                v_flex()
                                                                    .gap_0p5()
                                                                    .child(
                                                                        div()
                                                                            .text_size(px(16.))
                                                                            .font_bold()
                                                                            .text_color(palette.text_primary)
                                                                            .child(format!("{current_post_no} / {total_stream}")),
                                                                    )
                                                                    .child(
                                                                        div()
                                                                            .text_size(px(12.))
                                                                            .text_color(palette.text_secondary)
                                                                            .truncate()
                                                                            .child(current_date_label),
                                                                    ),
                                                            )
                                                            .child(
                                                                h_flex()
                                                                    .id("rail-action-top")
                                                                    .px_2()
                                                                    .py(px(3.))
                                                                    .rounded(px(6.))
                                                                    .cursor_pointer()
                                                                    .bg(palette.surface2.opacity(0.75))
                                                                    .hover(|s| {
                                                                        s.bg(palette.surface3)
                                                                            .text_color(palette.text_primary)
                                                                    })
                                                                    .items_center()
                                                                    .gap_1()
                                                                    .text_size(px(11.5))
                                                                    .text_color(palette.text_secondary)
                                                                    .on_click(cx.listener(|view, _, _, cx| {
                                                                        view.scroll_detail_to_top(cx);
                                                                    }))
                                                                    .child(Icon::new(IconName::ArrowUp).size(px(12.)))
                                                                    .child("回到顶部"),
                                                            ),
                                                    ),
                                            )
                                            .child(
                                                h_flex()
                                                    .w_full()
                                                    .items_center()
                                                    .gap_1()
                                                    .child(
                                                        div()
                                                            .flex_1()
                                                            .min_w_0()
                                                            .child(Input::new(&self.jump_floor_input).small()),
                                                    )
                                                    .child(
                                                        Button::new("rail-jump-go-btn")
                                                            .ghost()
                                                            .small()
                                                            .label("跳楼")
                                                            .on_click(cx.listener(|view, _, window, cx| {
                                                                view.submit_jump_floor_input(window, cx);
                                                            })),
                                                    ),
                                            )
                                            .into_any_element()
                                    } else {
                                        div()
                                            .id("reading-rail-toc-list")
                                            .w_full()
                                            .max_h(px(210.))
                                            .overflow_y_scroll()
                                            .child(if toc_items.is_empty() {
                                                div()
                                                    .py_4()
                                                    .px_1()
                                                    .text_size(px(12.))
                                                    .text_color(palette.text_muted)
                                                    .child("当前已加载楼层暂未含 H1~H6 标题大纲，可切回进度使用跳楼。")
                                                    .into_any_element()
                                            } else {
                                                v_flex()
                                                    .w_full()
                                                    .gap_0p5()
                                                    .children(toc_items.into_iter().enumerate().map(
                                                        |(idx, (post_no, level, title))| {
                                                            let indent =
                                                                f32::from(level.saturating_sub(1).min(4)) * 8.0;
                                                            h_flex()
                                                                .id(("rail-toc-item", idx))
                                                                .w_full()
                                                                .pl(px(5.0 + indent))
                                                                .pr_1p5()
                                                                .py_1()
                                                                .rounded(px(6.))
                                                                .cursor_pointer()
                                                                .items_center()
                                                                .justify_between()
                                                                .gap_1()
                                                                .hover(|s| s.bg(palette.surface2))
                                                                .on_click(cx.listener(move |view, _, _, cx| {
                                                                    view.jump_to_post_number(post_no, cx);
                                                                }))
                                                                .child(
                                                                    div()
                                                                        .flex_1()
                                                                        .min_w_0()
                                                                        .truncate()
                                                                        .text_size(px(12.))
                                                                        .text_color(palette.text_secondary)
                                                                        .child(title),
                                                                )
                                                                .child(
                                                                    div()
                                                                        .flex_shrink_0()
                                                                        .text_size(px(11.))
                                                                        .text_color(palette.text_muted)
                                                                        .child(format!("#{post_no}")),
                                                                )
                                                        },
                                                    ))
                                                    .into_any_element()
                                            })
                                            .into_any_element()
                                    }),
                            )
                            // 3. 高频主操作区：回复胶囊按钮 + 并排「AI 总结 / AI 助手」
                            .child(
                                v_flex()
                                    .w_full()
                                    .gap_1p5()
                                    .child(
                                        h_flex()
                                            .id("rail-quick-reply-pill")
                                            .w_full()
                                            .px_3()
                                            .py_2()
                                            .rounded_full()
                                            .cursor_pointer()
                                            .bg(palette.surface2)
                                            .border_1()
                                            .border_color(palette.border.opacity(0.85))
                                            .hover(|s| {
                                                s.bg(palette.surface3)
                                                    .border_color(palette.accent.opacity(0.6))
                                            })
                                            .items_center()
                                            .justify_center()
                                            .gap_1p5()
                                            .on_click(cx.listener(|view, _, window, cx| {
                                                view.open_reply_composer(None, None, window, cx);
                                            }))
                                            .child(
                                                Icon::new(LucideIcon::Pencil)
                                                    .size(px(13.5))
                                                    .text_color(palette.text_secondary),
                                            )
                                            .child(
                                                div()
                                                    .text_size(px(12.5))
                                                    .font_medium()
                                                    .text_color(palette.text_primary)
                                                    .truncate()
                                                    .child("写下你的回复…"),
                                            ),
                                    )
                                    .child(
                                        h_flex()
                                            .w_full()
                                            .items_center()
                                            .gap_1p5()
                                            .child(Self::render_rail_toggle_tile(
                                                "rail-ai-summarize-btn",
                                                LucideIcon::Sparkles,
                                                if ai_session_loading {
                                                    "总结中..."
                                                } else {
                                                    "AI 总结"
                                                },
                                                ai_session_loading,
                                                "打开 AI 助手并直接总结本帖核心内容",
                                                palette,
                                                cx.listener(|view, _, window, cx| {
                                                    view.open_ai_assistant_and_summarize(
                                                        Some(window),
                                                        cx,
                                                    );
                                                }),
                                            ))
                                            .child(Self::render_rail_toggle_tile(
                                                "rail-ai-assistant-btn",
                                                LucideIcon::Bot,
                                                "AI 助手",
                                                self.ai_assistant_overlay.open,
                                                "打开 AI 助手抽屉自由对话",
                                                palette,
                                                cx.listener(|view, _, window, cx| {
                                                    view.open_ai_assistant_overlay(
                                                        true,
                                                        Some(window),
                                                        cx,
                                                    );
                                                }),
                                            )),
                                    ),
                            )
                            // 4. 2×2 状态开关网格：只看楼主 / 树形平铺 / 纯净阅读 / 通知级别
                            .child(
                                v_flex()
                                    .w_full()
                                    .gap_1p5()
                                    .child(
                                        h_flex()
                                            .w_full()
                                            .items_center()
                                            .gap_1p5()
                                            .child(Self::render_rail_toggle_tile(
                                                "rail-action-only-op",
                                                LucideIcon::User,
                                                "只看楼主",
                                                self.only_op_filter,
                                                if self.only_op_filter {
                                                    "点击恢复显示全部楼层"
                                                } else {
                                                    "仅查看楼主发布的楼层"
                                                },
                                                palette,
                                                cx.listener(|view, _, _, cx| {
                                                    view.toggle_only_op(cx);
                                                }),
                                            ))
                                            .child(Self::render_rail_toggle_tile(
                                                "rail-action-nested-view",
                                                LucideIcon::Layers,
                                                if self.nested_view_enabled {
                                                    "树形视图"
                                                } else {
                                                    "平铺视图"
                                                },
                                                self.nested_view_enabled,
                                                "切换树形嵌套回复视图与时间序平铺视图",
                                                palette,
                                                cx.listener(|view, _, _, cx| {
                                                    view.toggle_nested_view(cx);
                                                }),
                                            )),
                                    )
                                    .child(
                                        h_flex()
                                            .w_full()
                                            .items_center()
                                            .gap_1p5()
                                            .child(Self::render_rail_toggle_tile(
                                                "rail-action-focus-reading",
                                                LucideIcon::BookOpen,
                                                "纯净阅读",
                                                self.focus_reading_mode,
                                                if self.focus_reading_mode {
                                                    "点击退出纯净阅读模式"
                                                } else {
                                                    "开启纯净专注阅读模式"
                                                },
                                                palette,
                                                cx.listener(|view, _, _, cx| {
                                                    view.toggle_focus_reading_mode(cx);
                                                }),
                                            ))
                                            .child(Self::render_rail_toggle_tile(
                                                "rail-action-notif-level",
                                                LucideIcon::Bell,
                                                notif_label,
                                                notif_active,
                                                "点击循环切换话题通知级别（免打扰/常规/追踪中/特别关注）",
                                                palette,
                                                cx.listener(|view, _, _, cx| {
                                                    view.cycle_topic_notification_level(cx);
                                                }),
                                            )),
                                    ),
                            )
                            // 5. 底部 5 图标工具栏：书签 / 稍后阅读 / 刷新当前帖 / 复制链接 / 浏览器打开
                            .child(
                                h_flex()
                                    .w_full()
                                    .pt_2()
                                    .border_t_1()
                                    .border_color(palette.border.opacity(0.65))
                                    .items_center()
                                    .justify_between()
                                    .gap_1()
                                    .child(Self::render_rail_bottom_icon(
                                        "rail-bookmark-btn",
                                        Icon::new(LucideIcon::Bookmark).size(px(15.)),
                                        if active.data.bookmarked {
                                            "取消话题书签"
                                        } else {
                                            "收藏该话题"
                                        },
                                        active.data.bookmarked,
                                        false,
                                        palette,
                                        cx.listener(|view, _, _, cx| {
                                            view.toggle_topic_bookmark(cx);
                                        }),
                                    ))
                                    .child(Self::render_rail_bottom_icon(
                                        "rail-read-later-btn",
                                        Icon::new(LucideIcon::Clock).size(px(15.)),
                                        if read_later_active {
                                            "移出稍后阅读"
                                        } else {
                                            "加入稍后阅读"
                                        },
                                        read_later_active,
                                        false,
                                        palette,
                                        cx.listener(move |view, _, _, cx| {
                                            view.toggle_read_later_topic(
                                                topic_id,
                                                &topic_title,
                                                &topic_slug,
                                                cx,
                                            );
                                        }),
                                    ))
                                    .child(Self::render_rail_bottom_icon(
                                        "rail-action-refresh",
                                        Icon::new(IconName::RefreshCw).size(px(15.)),
                                        "刷新当前话题内容",
                                        false,
                                        self.detail_loading,
                                        palette,
                                        cx.listener(|view, _, _, cx| {
                                            if !view.detail_loading {
                                                view.refresh_current_topic(cx);
                                            }
                                        }),
                                    ))
                                    .child(Self::render_rail_bottom_icon(
                                        "rail-copy-btn",
                                        Icon::new(LucideIcon::Link2).size(px(15.)),
                                        "复制话题链接",
                                        false,
                                        false,
                                        palette,
                                        cx.listener(|view, _, _, cx| {
                                            view.copy_current_topic_url(cx);
                                        }),
                                    ))
                                    .child(Self::render_rail_bottom_icon(
                                        "rail-browser-btn",
                                        Icon::new(IconName::ExternalLink).size(px(15.)),
                                        "在浏览器中打开话题原文",
                                        false,
                                        false,
                                        palette,
                                        cx.listener(move |view, _, _, cx| {
                                            view.open_external_link(
                                                &topic_web_url,
                                                "话题原文 - Linux.do",
                                                cx,
                                            );
                                        }),
                                    )),
                            ),
                    ),
            )
    }

    fn render_rail_toggle_tile(
        id: &'static str,
        icon: LucideIcon,
        label: &'static str,
        active: bool,
        tooltip: &'static str,
        palette: &ClaudePalette,
        on_click: impl Fn(&gpui_kit::ClickEvent, &mut gpui_kit::Window, &mut App) + 'static,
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

    fn render_rail_bottom_icon(
        id: &'static str,
        icon: Icon,
        tooltip: &'static str,
        active: bool,
        disabled: bool,
        palette: &ClaudePalette,
        on_click: impl Fn(&gpui_kit::ClickEvent, &mut gpui_kit::Window, &mut App) + 'static,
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
                    .on_link_click(move |url, _event, _window, cx| {
                        tracing::debug!(current_topic_id, url = %url, "点击楼层正文链接");
                        Self::handle_post_link_click_with_images(url.as_ref(), &imgs, &weak, cx);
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
                PostContentBlock::Code(code_blk) => Self::render_code_block(
                    scope_prefix,
                    post_id_usize,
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
        scope_prefix: &'static str,
        post_id_usize: usize,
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
                            .child(Icon::new(LucideIcon::Code).size(px(13.)).text_color(palette.accent))
                            .child(
                                div()
                                    .text_size(px(12.))
                                    .font_semibold()
                                    .text_color(palette.text_secondary)
                                    .child(lang_label.to_string()),
                            ),
                    )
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
            )
            .child(
                div().p_2().child(
                    style_rich_text_view(
                        TextView::markdown(("post-code-tv", uid), fenced_md),
                        palette,
                        true,
                    )
                    .w_full()
                    .text_size(px(13.5))
                    .selectable(true),
                ),
            )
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
                            .on_link_click(move |url, _event, _window, cx| {
                                Self::handle_post_link_click_with_images(
                                    url.as_ref(),
                                    &imgs,
                                    &weak,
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
                .on_link_click(move |url, _event, _window, cx| {
                    Self::handle_post_link_click_with_images(url.as_ref(), &imgs, &weak_link, cx);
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
                                    .tooltip(build_text_tooltip("点击跳转至被引用话题/楼层"))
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
                                        .tooltip(build_text_tooltip("查看或跳转至被引用楼层"))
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
                    .on_link_click(move |url, _event, _window, cx| {
                        Self::handle_post_link_click_with_images(url.as_ref(), &imgs, &weak, cx);
                    }),
                )
            })
            .into_any_element()
    }

    /// 处理正文内超链接：优先跳转站内话题，其次命中本楼或常见图片直链打开原生灯箱，其余走外部链接。
    pub(crate) fn handle_post_link_click(
        raw_url: &str,
        weak_view: &WeakEntity<Self>,
        cx: &mut App,
    ) {
        Self::handle_post_link_click_with_images(raw_url, &[], weak_view, cx);
    }

    /// 处理楼层正文超链接，支持将图片链接直接分发给原生放大灯箱。
    pub(crate) fn handle_post_link_click_with_images(
        raw_url: &str,
        post_images: &[PostImage],
        weak_view: &WeakEntity<Self>,
        cx: &mut App,
    ) {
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
}
