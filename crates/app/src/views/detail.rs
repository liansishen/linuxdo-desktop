//! 右栏帖子阅读面板（对齐图 2 通透无框画布 + 发丝线楼层 + 右侧悬浮时间轴 `TopicReadingRail`）。

use gpui_kit::{
    AnyElement, App, ClickEvent, Context, InteractiveElement as _, IntoElement, MouseButton,
    MouseDownEvent, ObjectFit, ParentElement as _, SharedString, StatefulInteractiveElement as _,
    Styled, StyledImage as _, WeakEntity,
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
    div, img, prelude::FluentBuilder as _, px, rgba,
};
use linuxdo_core::time::format_relative_cn;
use linuxdo_discourse::TopicDetailData;
use linuxdo_richtext::{
    CodeBlock, apply_pangu_spacing, apply_pangu_spacing_html, extract_internal_topic_id,
};

use super::components::{format_compact_count, render_category_icon, render_round_avatar};
use crate::{
    theme::{ClaudePalette, resolve_category_color},
    workspace::{ActiveTopicDetail, RenderedPost, SITE_ORIGIN, WorkspaceTabKind, WorkspaceView},
};

impl WorkspaceView {
    /// 渲染右栏详情工作区：左侧 `800px` 居中通透阅读画布，右侧透明悬浮 `TopicReadingRail`。
    pub(crate) fn render_detail_panel(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let palette = *cx.global::<ClaudePalette>();
        let weak_view = cx.weak_entity();

        let offset_y = f32::from(self.detail_scroll_handle.offset().y);
        let max_offset_y = f32::from(self.detail_scroll_handle.max_offset().y);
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

        if is_topic_tab
            && max_offset_y > 1.0
            && (self.pending_scroll_post.is_some() || self.pending_scroll_y.is_some())
            && !self.post_scroll_queued
        {
            self.post_scroll_queued = true;
            let weak = cx.weak_entity();
            cx.defer(move |cx| {
                let _ = weak.update(cx, |view, cx| {
                    view.post_scroll_queued = false;
                    let max_y = f32::from(view.detail_scroll_handle.max_offset().y);
                    if view.apply_pending_post_scroll(max_y) {
                        cx.notify();
                    }
                });
            });
        }

        if is_topic_tab
            && max_offset_y > 1.0
            && (max_offset_y - scrolled_y) <= 560.0
            && remaining_count > 0
            && !self.detail_loading
            && !self.loading_more_posts
            && !self.posts_load_more_failed
            && !self.posts_auto_load_queued
        {
            self.posts_auto_load_queued = true;
            let weak = cx.weak_entity();
            cx.defer(move |cx| {
                let _ = weak.update(cx, |view, cx| {
                    view.posts_auto_load_queued = false;
                    view.load_more_posts(cx);
                });
            });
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
                None | Some(WorkspaceTabKind::Topic(_)) => v_flex()
                    .flex_1()
                    .w_full()
                    .min_w_0()
                    .min_h_0()
                    .overflow_hidden()
                    .child(
                        h_flex()
                            .flex_1()
                            .w_full()
                            .min_w_0()
                            .min_h_0()
                            .overflow_hidden()
                            .child(
                                div()
                                    .relative()
                                    .flex_1()
                                    .min_w_0()
                                    .h_full()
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
                                                    .on_mouse_down(
                                                        MouseButton::Left,
                                                        cx.listener(|view, _, window, cx| {
                                                            view.focus_workspace_root(window, cx);
                                                        }),
                                                    )
                                                    .child(
                                                        // 居中限宽 800px，通透统一暖色画布
                                                        div()
                                                            .w_full()
                                                            .flex()
                                                            .justify_center()
                                                            .px_6()
                                                            .py_5()
                                                            .child(
                                                                v_flex()
                                                                    .w_full()
                                                                    .max_w(px(800.))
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
                                                                    .when(
                                                                        self.ai_summary_expanded,
                                                                        |col| {
                                                                            col.child(
                                                                                self.render_topic_ai_summary_card(
                                                                                    detail.id,
                                                                                    &palette,
                                                                                    cx,
                                                                                ),
                                                                            )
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
                                                                    .children(visible_posts.into_iter().map(
                                                                        |rp| {
                                                                            let can_edit_post = rp.post.can_edit
                                                                                || self
                                                                                    .current_user
                                                                                    .as_ref()
                                                                                    .is_some_and(|u| {
                                                                                        u.username == rp.post.username
                                                                                    });
                                                                            let picker_open = self
                                                                                .reaction_picker_post_id
                                                                                == Some(rp.post.id);
                                                                            let highlighted = self
                                                                                .highlighted_post_number
                                                                                == Some(rp.post.post_number);
                                                                            let pangu_on = self
                                                                                .app_settings
                                                                                .display_pangu_spacing;
                                                                            Self::render_post_item(
                                                                                detail.id,
                                                                                rp,
                                                                                can_edit_post,
                                                                                picker_open,
                                                                                highlighted,
                                                                                body_font_px,
                                                                                pangu_on,
                                                                                &palette,
                                                                                weak_view.clone(),
                                                                            )
                                                                        },
                                                                    ))
                                                                    .child(self.render_detail_footer(
                                                                        total_stream,
                                                                        remaining_count,
                                                                        max_offset_y,
                                                                        &palette,
                                                                        cx,
                                                                    )),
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
                            // 右侧透明悬浮阅读时间轴（无背景条、无左竖边框）
                            .when(
                                self.reading_rail_visible && self.detail.is_some() && !self.detail_loading,
                                |flex| {
                                    if let Some(active) = &self.detail {
                                        flex.child(self.render_reading_rail(
                                            active,
                                            scroll_ratio,
                                            &palette,
                                            cx,
                                        ))
                                    } else {
                                        flex
                                    }
                                },
                            ),
                    )
                    .when(self.app_settings.docked_composer, |col| {
                        if let Some(docked) = self.render_docked_composer(&palette, cx) {
                            col.child(docked)
                        } else {
                            col
                        }
                    })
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

    fn render_topic_ai_summary_card(
        &self,
        topic_id: u64,
        palette: &ClaudePalette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let is_current = self.ai_summary_topic_id == Some(topic_id);
        let summary = if is_current {
            self.topic_ai_summary.as_ref()
        } else {
            None
        };
        let loading = is_current && self.ai_summary_loading;
        let error = if is_current {
            self.ai_summary_error.as_deref()
        } else {
            None
        };

        v_flex()
            .w_full()
            .mt_3()
            .p_3p5()
            .gap_2()
            .rounded(px(12.))
            .bg(palette.surface1)
            .border_1()
            .border_color(palette.accent.opacity(0.35))
            .child(
                h_flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        h_flex()
                            .items_center()
                            .gap_2()
                            .child(
                                Icon::new(LucideIcon::Sparkles)
                                    .size(px(15.))
                                    .text_color(palette.accent),
                            )
                            .child(
                                div()
                                    .text_size(px(13.5))
                                    .font_semibold()
                                    .text_color(palette.text_primary)
                                    .child("Discourse AI 话题摘要"),
                            )
                            .when_some(summary.and_then(|s| s.algorithm.as_ref()), |row, algo| {
                                row.child(
                                    div()
                                        .px_1p5()
                                        .py(px(1.))
                                        .rounded(px(4.))
                                        .bg(palette.surface2)
                                        .text_size(px(11.))
                                        .text_color(palette.text_muted)
                                        .child(algo.clone()),
                                )
                            })
                            .when(summary.is_some_and(|s| s.outdated), |row| {
                                row.child(
                                    div()
                                        .px_1p5()
                                        .py(px(1.))
                                        .rounded(px(4.))
                                        .bg(palette.accent_soft)
                                        .text_size(px(11.))
                                        .text_color(palette.accent)
                                        .child("已有新回复 · 可刷新"),
                                )
                            }),
                    )
                    .child(
                        h_flex()
                            .items_center()
                            .gap_1()
                            .when(
                                !loading && summary.is_none_or(|s| s.can_regenerate || s.outdated),
                                |row| {
                                    row.child(
                                        Button::new("ai-summary-regen-btn")
                                            .ghost()
                                            .small()
                                            .icon(IconName::RefreshCw)
                                            .label("重新生成")
                                            .on_click(cx.listener(|view, _, _, cx| {
                                                view.request_topic_ai_summary(true, cx);
                                            })),
                                    )
                                },
                            )
                            .child(
                                Button::new("ai-summary-collapse-btn")
                                    .ghost()
                                    .small()
                                    .icon(IconName::Close)
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        view.toggle_ai_summary_expanded(cx);
                                    })),
                            ),
                    ),
            )
            .when_some(error, |col, err_msg| {
                col.child(
                    div()
                        .p_2()
                        .rounded(px(8.))
                        .bg(palette.error.opacity(0.1))
                        .text_size(px(12.5))
                        .text_color(palette.error)
                        .child(err_msg.to_string()),
                )
            })
            .when_some(
                summary.filter(|s| !s.summarized_text.trim().is_empty()),
                |col, sum| {
                    col.child(
                        TextView::markdown(
                            ("topic-ai-summary-md", topic_id as usize),
                            sum.summarized_text.clone(),
                        )
                        .text_size(px(13.5))
                        .line_height(px(21.))
                        .selectable(true),
                    )
                },
            )
            .when(loading, |col| {
                col.child(
                    h_flex()
                        .items_center()
                        .gap_1p5()
                        .text_size(px(12.5))
                        .text_color(palette.text_muted)
                        .child(Icon::new(IconName::LoaderCircle).size(px(13.)))
                        .child(if summary.is_some() {
                            "正在接收流式增量内容..."
                        } else {
                            "正在请求 Discourse AI 生成话题总结..."
                        }),
                )
            })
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
        let topic_web_url = format!("{SITE_ORIGIN}/t/{}/{}", detail.slug, detail.id);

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
            // 1. 大号粗体主标题 + 阅读轨显隐开关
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
                    .child(
                        h_flex()
                            .items_center()
                            .gap_1()
                            .flex_shrink_0()
                            .child({
                                let level_label = match detail.notification_level {
                                    0 => "免打扰",
                                    2 => "追踪中",
                                    3 => "特别关注",
                                    _ => "常规",
                                };
                                let highlighted = detail.notification_level >= 2;
                                div()
                                    .id("hdr-topic-notif-level")
                                    .px_2p5()
                                    .py(px(3.))
                                    .rounded(px(8.))
                                    .cursor_pointer()
                                    .flex()
                                    .items_center()
                                    .gap_1()
                                    .bg(if highlighted {
                                        palette.accent_soft
                                    } else {
                                        palette.surface1
                                    })
                                    .border_1()
                                    .border_color(if highlighted {
                                        palette.accent.opacity(0.45)
                                    } else {
                                        palette.border
                                    })
                                    .text_size(px(12.5))
                                    .text_color(if highlighted {
                                        palette.accent
                                    } else {
                                        palette.text_secondary
                                    })
                                    .hover(|s| s.border_color(palette.accent))
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        view.cycle_topic_notification_level(cx);
                                    }))
                                    .child(Icon::new(LucideIcon::Bell).size(px(12.5)))
                                    .child(level_label)
                            })
                            .child({
                                let active_ai = self.ai_summary_expanded
                                    || (self.ai_summary_topic_id == Some(detail.id)
                                        && self.topic_ai_summary.is_some());
                                h_flex()
                                    .id("hdr-ai-summary-btn")
                                    .px_2p5()
                                    .py(px(3.))
                                    .rounded(px(8.))
                                    .cursor_pointer()
                                    .items_center()
                                    .gap_1()
                                    .bg(if active_ai {
                                        palette.accent_soft
                                    } else {
                                        palette.surface1
                                    })
                                    .border_1()
                                    .border_color(if active_ai {
                                        palette.accent.opacity(0.45)
                                    } else {
                                        palette.border
                                    })
                                    .text_size(px(12.5))
                                    .text_color(if active_ai {
                                        palette.accent
                                    } else {
                                        palette.text_secondary
                                    })
                                    .hover(|s| s.border_color(palette.accent))
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        view.request_topic_ai_summary(false, cx);
                                    }))
                                    .child(Icon::new(LucideIcon::Sparkles).size(px(12.5)))
                                    .child(if self.ai_summary_loading
                                        && self.ai_summary_topic_id == Some(detail.id)
                                    {
                                        "生成中..."
                                    } else {
                                        "AI 摘要"
                                    })
                            })
                            .child(
                                Button::new("hdr-topic-read-later-btn")
                                    .ghost()
                                    .small()
                                    .icon(
                                        Icon::new(LucideIcon::Clock).when(
                                            self.local_state.has_read_later(detail.id),
                                            |ic| ic.text_color(palette.accent),
                                        ),
                                    )
                                    .on_click({
                                        let tid = detail.id;
                                        let ttitle = detail.title.clone();
                                        let tslug = detail.slug.clone();
                                        cx.listener(move |view, _, _, cx| {
                                            view.toggle_read_later_topic(
                                                tid, &ttitle, &tslug, cx,
                                            );
                                        })
                                    }),
                            )
                            .child(
                                Button::new("hdr-topic-bookmark-btn")
                                    .ghost()
                                    .small()
                                    .icon(
                                        Icon::new(LucideIcon::Bookmark).when(detail.bookmarked, |ic| {
                                            ic.text_color(palette.accent)
                                        }),
                                    )
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        view.toggle_topic_bookmark(cx);
                                    })),
                            )
                            .when(!self.reading_rail_visible, |row| {
                                row.child(
                                    Button::new("hdr-refresh-topic-btn")
                                        .ghost()
                                        .small()
                                        .disabled(self.detail_loading)
                                        .icon(IconName::RefreshCw)
                                        .on_click(cx.listener(|view, _, _, cx| {
                                            view.refresh_current_topic(cx);
                                        })),
                                )
                                .child(
                                    Button::new("hdr-open-browser-btn")
                                        .ghost()
                                        .small()
                                        .icon(IconName::ExternalLink)
                                        .on_click(cx.listener(move |view, _, _, cx| {
                                            view.open_external_link(
                                                &topic_web_url,
                                                "话题原文 - Linux.do",
                                                cx,
                                            );
                                        })),
                                )
                            })
                            .child(
                                Button::new("toggle-reading-rail-btn")
                                    .ghost()
                                    .small()
                                    .icon(if self.reading_rail_visible {
                                        IconName::PanelRightClose
                                    } else {
                                        IconName::PanelRightOpen
                                    })
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        view.toggle_reading_rail(cx);
                                    })),
                            ),
                    ),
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
        topic_id: u64,
        rendered: &RenderedPost,
        can_edit_post: bool,
        reaction_picker_open: bool,
        highlighted: bool,
        body_font_px: f32,
        pangu_spacing: bool,
        palette: &ClaudePalette,
        weak_view: WeakEntity<Self>,
    ) -> impl IntoElement {
        let post = &rendered.post;
        let time_label = format_relative_cn(&post.created_at);
        let author_display_name = post
            .name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&post.username);

        let weak_profile = weak_view.clone();
        let profile_uname = post.username.clone();
        let weak_like_pill = weak_view.clone();
        let weak_like = weak_view.clone();
        let weak_react = weak_view.clone();
        let weak_bm = weak_view.clone();
        let weak_reply = weak_view.clone();
        let weak_edit = weak_view.clone();
        let weak_copy = weak_view.clone();
        let post_id = post.id;
        let post_id_usize = post.id as usize;
        let post_no = post.post_number;
        let reply_author_name = author_display_name.to_string();

        v_flex()
            .w_full()
            .min_w_0()
            .py_5()
            .gap_3()
            .border_b_1()
            .border_color(palette.border.opacity(0.65))
            .when(highlighted, |card| {
                card.my_1()
                    .px_3p5()
                    .rounded(px(12.))
                    .bg(palette.accent_soft.opacity(0.35))
                    .border_1()
                    .border_color(palette.accent.opacity(0.55))
            })
            // 1. 头部：左（紧包裹的圆形头像 + 昵称/@username 可点击跳转资料，右侧徽章与空白均不误触），右（时间 + #楼号）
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
                                            view.open_profile_panel(Some(uname), cx);
                                        });
                                    })
                                    .child(render_round_avatar(
                                        post.avatar_url.as_deref(),
                                        author_display_name,
                                        px(38.),
                                        palette,
                                        None,
                                        false,
                                    ))
                                    .child(
                                        v_flex()
                                            .gap(px(2.))
                                            .child(
                                                div()
                                                    .text_size(px(15.))
                                                    .font_semibold()
                                                    .text_color(palette.text_primary)
                                                    .child(author_display_name.to_string()),
                                            )
                                            .child(
                                                div()
                                                    .text_size(px(12.5))
                                                    .text_color(palette.text_muted)
                                                    .child(format!("@{}", post.username)),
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
                            })
                            .when_some(post.reply_to_post_number, |this, target_no| {
                                let weak_ref = weak_view.clone();
                                this.child(
                                    div()
                                        .id(("post-reply-ref", post_id_usize))
                                        .px_1p5()
                                        .py(px(1.))
                                        .rounded(px(4.))
                                        .cursor_pointer()
                                        .bg(palette.surface1)
                                        .hover(|s| {
                                            s.bg(palette.accent_soft)
                                                .text_color(palette.accent)
                                        })
                                        .text_size(px(11.5))
                                        .text_color(palette.text_muted)
                                        .on_click(move |_, _, cx| {
                                            let _ = weak_ref.update(cx, |view, cx| {
                                                view.open_quoted_post_preview(
                                                    target_no, cx,
                                                );
                                            });
                                        })
                                        .child(format!("回复 #{target_no}")),
                                )
                            })
                            .when_some(post.ios_device_name.as_ref(), |row, dev| {
                                row.child(
                                    h_flex()
                                        .items_center()
                                        .gap_1()
                                        .px_1p5()
                                        .py(px(1.))
                                        .rounded(px(4.))
                                        .bg(palette.surface1)
                                        .text_size(px(11.5))
                                        .text_color(palette.text_muted)
                                        .child(
                                            Icon::new(LucideIcon::Smartphone)
                                                .size(px(11.5)),
                                        )
                                        .child(dev.clone()),
                                )
                            }),
                    )
                    .child(
                        v_flex()
                            .items_end()
                            .flex_shrink_0()
                            .gap(px(2.))
                            .when(highlighted, |col| {
                                col.child(
                                    div()
                                        .px_1p5()
                                        .py(px(1.))
                                        .rounded(px(4.))
                                        .bg(palette.accent)
                                        .text_size(px(10.5))
                                        .font_semibold()
                                        .text_color(palette.on_accent)
                                        .child("上次读到这里"),
                                )
                            })
                            .child(
                                div()
                                    .text_size(px(12.5))
                                    .text_color(palette.text_muted)
                                    .child(time_label),
                            )
                            .child(
                                div()
                                    .text_size(px(12.))
                                    .text_color(palette.text_muted.opacity(0.75))
                                    .child(format!("#{post_no}")),
                            ),
                    ),
            )
            // 2. 通透舒适的正文区
            .child({
                let display_html: SharedString = if pangu_spacing {
                    apply_pangu_spacing_html(rendered.clean_html.as_ref()).into()
                } else {
                    rendered.clean_html.clone()
                };
                TextView::html(
                    ("post-body", post_id_usize * 2 + usize::from(pangu_spacing)),
                    display_html,
                )
                    .w_full()
                    .text_size(px(body_font_px))
                    .line_height(px(body_font_px * 1.65))
                    .selectable(true)
                    .on_link_click({
                        let weak_view = weak_view.clone();
                        move |url, _event, _window, cx| {
                            tracing::debug!(topic_id, url = %url, "点击楼层正文链接");
                            Self::handle_post_link_click(url.as_ref(), &weak_view, cx);
                        }
                    })
            })
            // 2b. 附图缩略预览条（点击任意图打开原生放大灯箱）
            .when(!rendered.images.is_empty(), |post_col| {
                let all_imgs = rendered.images.clone();
                let count = all_imgs.len();
                post_col.child(
                    v_flex()
                        .gap_1p5()
                        .pt_1()
                        .child(
                            h_flex()
                                .items_center()
                                .gap_1()
                                .text_size(px(12.))
                                .text_color(palette.text_muted)
                                .child(Icon::new(LucideIcon::Images).size(px(13.)))
                                .child(format!("附图预览（{count} 张 · 点击可灯箱放大）")),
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
            // 2c. 楼层代码块一键复制条
            .when(!rendered.code_blocks.is_empty(), |post_col| {
                let code_blocks = rendered.code_blocks.clone();
                post_col.child(Self::render_post_code_copy_bar(
                    post.id,
                    &code_blocks,
                    palette,
                    &weak_view,
                ))
            })
            // 3. 表情精选展开条（点击「回应」后按需出现）
            .when(reaction_picker_open, |col| {
                const QUICK_REACTIONS: [(&str, &str); 6] = [
                    ("heart", "❤️"),
                    ("+1", "👍"),
                    ("laughing", "😄"),
                    ("tada", "🎉"),
                    ("thinking", "🤔"),
                    ("eyes", "👀"),
                ];
                let current_react = post.current_user_reaction.clone();
                col.child(
                    h_flex()
                        .items_center()
                        .gap_1p5()
                        .px_2p5()
                        .py_1p5()
                        .rounded(px(10.))
                        .bg(palette.surface1)
                        .border_1()
                        .border_color(palette.border_strong)
                        .children(QUICK_REACTIONS.into_iter().map(|(rid, emoji)| {
                            let active = current_react.as_deref() == Some(rid);
                            let weak_pick = weak_view.clone();
                            div()
                                .id(("post-react-pick", post_id_usize * 10 + rid.len()))
                                .px_2()
                                .py(px(2.))
                                .rounded(px(6.))
                                .cursor_pointer()
                                .text_size(px(14.))
                                .bg(if active {
                                    palette.accent_soft
                                } else {
                                    rgba(0x00000000).into()
                                })
                                .hover(|s| s.bg(palette.surface2))
                                .on_click(move |_, _, cx| {
                                    let _ = weak_pick.update(cx, |view, cx| {
                                        view.toggle_post_reaction(post_id, rid.to_string(), cx);
                                    });
                                })
                                .child(emoji)
                        })),
                )
            })
            // 4. 底部操作栏：左置点赞 + 已聚合表情胶囊，右置点赞/回应/书签/回复/编辑/复制
            .child(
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
                            .when(post.like_count > 0 || post.liked, |row| {
                                row.child(
                                    h_flex()
                                        .id(("post-like-pill", post_id_usize))
                                        .items_center()
                                        .gap_1()
                                        .px_2p5()
                                        .py(px(3.))
                                        .rounded_full()
                                        .cursor_pointer()
                                        .bg(if post.liked {
                                            palette.accent_soft
                                        } else {
                                            palette.surface1
                                        })
                                        .text_size(px(12.5))
                                        .text_color(if post.liked {
                                            palette.accent
                                        } else {
                                            palette.text_secondary
                                        })
                                        .on_click(move |_, _, cx| {
                                            let _ = weak_like_pill.update(cx, |view, cx| {
                                                view.toggle_post_like(post_id, cx);
                                            });
                                        })
                                        .child(Icon::new(LucideIcon::Heart).size(px(13.)))
                                        .child(format_compact_count(post.like_count)),
                                )
                            })
                            .children(post.reactions.iter().enumerate().map(|(r_idx, r)| {
                                let rid = r.id.clone();
                                let active = post.current_user_reaction.as_deref() == Some(rid.as_str());
                                let emoji_text = reaction_emoji_label(&rid);
                                let weak_r = weak_view.clone();
                                div()
                                    .id(("post-reaction-chip", post_id_usize * 100 + r_idx))
                                    .px_2()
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
                                        palette.border.opacity(0.5)
                                    })
                                    .text_size(px(12.))
                                    .text_color(if active {
                                        palette.accent
                                    } else {
                                        palette.text_secondary
                                    })
                                    .on_click(move |_, _, cx| {
                                        let id_clone = rid.clone();
                                        let _ = weak_r.update(cx, |view, cx| {
                                            view.toggle_post_reaction(post_id, id_clone, cx);
                                        });
                                    })
                                    .child(format!("{emoji_text} {}", r.count))
                            })),
                    )
                    .child(
                        h_flex()
                            .items_center()
                            .gap_1()
                            .flex_shrink_0()
                            .child(Self::render_post_icon_action(
                                ("post-like-btn", post_id_usize),
                                Icon::new(LucideIcon::Heart).size(px(15.)),
                                post.liked,
                                palette,
                                move |_, _, cx| {
                                    let _ = weak_like.update(cx, |view, cx| {
                                        view.toggle_post_like(post_id, cx);
                                    });
                                },
                            ))
                            .child(Self::render_post_icon_action(
                                ("post-react-btn", post_id_usize),
                                Icon::new(LucideIcon::HeartPlus).size(px(15.)),
                                reaction_picker_open,
                                palette,
                                move |_, _, cx| {
                                    let _ = weak_react.update(cx, |view, cx| {
                                        view.toggle_reaction_picker(post_id, cx);
                                    });
                                },
                            ))
                            .child(Self::render_post_icon_action(
                                ("post-bookmark-btn", post_id_usize),
                                Icon::new(LucideIcon::Bookmark).size(px(15.)),
                                post.bookmarked,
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
                            .child(Self::render_post_icon_action(
                                ("post-more-btn", post_id_usize),
                                Icon::new(IconName::Ellipsis).size(px(15.)),
                                false,
                                palette,
                                move |_, _, cx| {
                                    let _ = weak_copy.update(cx, |view, cx| {
                                        view.copy_post_url(post_no, cx);
                                    });
                                },
                            )),
                    ),
            )
    }

    fn render_post_icon_action(
        id: (&'static str, usize),
        icon: Icon,
        active: bool,
        palette: &ClaudePalette,
        on_click: impl Fn(&gpui_kit::ClickEvent, &mut gpui_kit::Window, &mut App) + 'static,
    ) -> impl IntoElement {
        div()
            .id(id)
            .px_2()
            .py_1()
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

    /// 渲染右侧透明悬浮 `TopicReadingRail`：进度轴 / 目录大纲双模式、只看楼主、跳楼与快捷工具。
    fn render_reading_rail(
        &self,
        active: &ActiveTopicDetail,
        scroll_ratio: f32,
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
        let est_idx = ((max_loaded_idx as f32) * scroll_ratio).round() as usize;
        let current_post = loaded_posts.get(est_idx.min(max_loaded_idx));
        let current_post_no = current_post.map(|rp| rp.post.post_number).unwrap_or(1);
        let current_date_label = current_post
            .map(|rp| format_relative_cn(&rp.post.created_at))
            .unwrap_or_else(|| "今天".to_string());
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

        let track_height: f32 = 148.0;
        let thumb_height: f32 = 26.0;
        let thumb_top = (track_height - thumb_height) * scroll_ratio;
        let topic_web_url = format!("{SITE_ORIGIN}/t/{}/{}", active.data.slug, active.data.id);

        v_flex()
            .w(px(206.))
            .flex_shrink_0()
            .h_full()
            .bg(palette.background)
            .px_4()
            .py_4()
            .gap_3()
            // 0. 进度 / 大纲 双态切换
            .child(
                h_flex()
                    .w_full()
                    .p(px(3.))
                    .rounded(px(9.))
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
                            .text_size(px(12.5))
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
                            .text_size(px(12.5))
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
            // 1. 进度轴模式 OR 大纲目录模式
            .child(if !self.rail_toc_tab {
                v_flex()
                    .gap_3()
                    .child(
                        h_flex()
                            .id("reading-rail-timeline")
                            .cursor_pointer()
                            .items_start()
                            .gap_2p5()
                            .on_click(cx.listener(|view, _, _, cx| {
                                view.scroll_detail_to_top(cx);
                            }))
                            .child(
                                div()
                                    .relative()
                                    .w(px(4.))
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
                                            .left(px(0.))
                                            .w(px(4.))
                                            .h(px(thumb_height))
                                            .rounded_full()
                                            .bg(palette.accent),
                                    ),
                            )
                            .child(
                                div()
                                    .text_size(px(12.))
                                    .text_color(palette.text_muted)
                                    .child(top_date_label),
                            ),
                    )
                    .child(
                        v_flex()
                            .gap_0p5()
                            .child(
                                div()
                                    .text_size(px(15.5))
                                    .font_semibold()
                                    .text_color(palette.text_primary)
                                    .child(format!("{current_post_no} / {total_stream}")),
                            )
                            .child(
                                div()
                                    .text_size(px(12.5))
                                    .text_color(palette.text_muted)
                                    .child(current_date_label),
                            ),
                    )
                    .into_any_element()
            } else {
                div()
                    .id("reading-rail-toc-list")
                    .w_full()
                    .max_h(px(220.))
                    .overflow_y_scroll()
                    .child(if toc_items.is_empty() {
                        div()
                            .py_4()
                            .px_1()
                            .text_size(px(12.5))
                            .text_color(palette.text_muted)
                            .child("当前已加载楼层暂未含 H1~H6 标题大纲，可用下方功能筛选或跳楼。")
                            .into_any_element()
                    } else {
                        v_flex()
                            .w_full()
                            .gap_1()
                            .children(toc_items.into_iter().enumerate().map(
                                |(idx, (post_no, level, title))| {
                                    let indent = f32::from(level.saturating_sub(1).min(4)) * 8.0;
                                    h_flex()
                                        .id(("rail-toc-item", idx))
                                        .w_full()
                                        .pl(px(6.0 + indent))
                                        .pr_1p5()
                                        .py_1()
                                        .rounded(px(6.))
                                        .cursor_pointer()
                                        .items_center()
                                        .justify_between()
                                        .gap_1()
                                        .hover(|s| s.bg(palette.surface1))
                                        .on_click(cx.listener(move |view, _, _, cx| {
                                            view.jump_to_post_number(post_no, cx);
                                        }))
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w_0()
                                                .truncate()
                                                .text_size(px(12.5))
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
            })
            // 3. 柔和灰胶囊回复入口
            .child(
                h_flex()
                    .id("rail-quick-reply-pill")
                    .w_full()
                    .px_3()
                    .py_2()
                    .rounded_full()
                    .cursor_pointer()
                    .bg(palette.surface2)
                    .hover(|s| s.bg(palette.surface3))
                    .items_center()
                    .gap_2()
                    .on_click(cx.listener(|view, _, window, cx| {
                        view.open_reply_composer(None, None, window, cx);
                    }))
                    .child(
                        Icon::new(LucideIcon::Pencil)
                            .size(px(14.))
                            .text_color(palette.text_secondary),
                    )
                    .child(
                        div()
                            .text_size(px(13.))
                            .text_color(palette.text_secondary)
                            .truncate()
                            .child("写下你的回复…"),
                    ),
            )
            // 4. 筛选、跳楼与常规导航动作
            .child(
                v_flex()
                    .gap_1()
                    .child(
                        h_flex()
                            .id("rail-action-only-op")
                            .px_2()
                            .py_1()
                            .rounded(px(8.))
                            .cursor_pointer()
                            .items_center()
                            .gap_2()
                            .text_size(px(13.))
                            .bg(if self.only_op_filter {
                                palette.accent_soft
                            } else {
                                rgba(0x00000000).into()
                            })
                            .text_color(if self.only_op_filter {
                                palette.accent
                            } else {
                                palette.text_secondary
                            })
                            .hover(|s| s.bg(palette.surface1).text_color(palette.text_primary))
                            .on_click(cx.listener(|view, _, _, cx| {
                                view.toggle_only_op(cx);
                            }))
                            .child(Icon::new(LucideIcon::User).size(px(14.)))
                            .child(if self.only_op_filter {
                                "显示全部楼层"
                            } else {
                                "只看楼主"
                            }),
                    )
                    .child(
                        h_flex()
                            .id("rail-action-focus-reading")
                            .px_2()
                            .py_1()
                            .rounded(px(8.))
                            .cursor_pointer()
                            .items_center()
                            .gap_2()
                            .text_size(px(13.))
                            .bg(if self.focus_reading_mode {
                                palette.accent_soft
                            } else {
                                rgba(0x00000000).into()
                            })
                            .text_color(if self.focus_reading_mode {
                                palette.accent
                            } else {
                                palette.text_secondary
                            })
                            .hover(|s| s.bg(palette.surface1).text_color(palette.text_primary))
                            .on_click(cx.listener(|view, _, _, cx| {
                                view.toggle_focus_reading_mode(cx);
                            }))
                            .child(Icon::new(LucideIcon::BookOpen).size(px(14.)))
                            .child(if self.focus_reading_mode {
                                "退出纯净阅读"
                            } else {
                                "纯净阅读"
                            }),
                    )
                    .child(
                        h_flex()
                            .id("rail-action-top")
                            .px_2()
                            .py_1()
                            .rounded(px(8.))
                            .cursor_pointer()
                            .items_center()
                            .gap_2()
                            .text_size(px(13.))
                            .text_color(palette.text_secondary)
                            .hover(|s| s.bg(palette.surface1).text_color(palette.text_primary))
                            .on_click(cx.listener(|view, _, _, cx| {
                                view.scroll_detail_to_top(cx);
                            }))
                            .child(Icon::new(IconName::ArrowUp).size(px(14.)))
                            .child("回到顶部"),
                    )
                    .child(
                        h_flex()
                            .id("rail-action-refresh")
                            .px_2()
                            .py_1()
                            .rounded(px(8.))
                            .cursor_pointer()
                            .items_center()
                            .gap_2()
                            .text_size(px(13.))
                            .text_color(palette.text_secondary)
                            .hover(|s| s.bg(palette.surface1).text_color(palette.text_primary))
                            .on_click(cx.listener(|view, _, _, cx| {
                                view.refresh_current_topic(cx);
                            }))
                            .child(Icon::new(IconName::RefreshCw).size(px(14.)))
                            .child("刷新当前帖"),
                    ),
            )
            // 4b. 输入楼层直达跳转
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
            // 5. 底排快捷小图标行（书签 / 复制链接 / 浏览器打开 / 收起阅读轨）
            .child(
                h_flex()
                    .items_center()
                    .gap_1()
                    .child(Self::render_rail_bottom_icon(
                        "rail-bookmark-btn",
                        Icon::new(LucideIcon::Bookmark)
                            .size(px(15.))
                            .when(active.data.bookmarked, |ic| ic.text_color(palette.accent)),
                        palette,
                        cx.listener(|view, _, _, cx| {
                            view.toggle_topic_bookmark(cx);
                        }),
                    ))
                    .child(Self::render_rail_bottom_icon(
                        "rail-copy-btn",
                        Icon::new(LucideIcon::Link2).size(px(15.)),
                        palette,
                        cx.listener(|view, _, _, cx| {
                            view.copy_current_topic_url(cx);
                        }),
                    ))
                    .child(Self::render_rail_bottom_icon(
                        "rail-browser-btn",
                        Icon::new(IconName::ExternalLink).size(px(15.)),
                        palette,
                        cx.listener(move |view, _, _, cx| {
                            view.open_external_link(&topic_web_url, "话题原文 - Linux.do", cx);
                        }),
                    ))
                    .child(Self::render_rail_bottom_icon(
                        "rail-collapse-btn",
                        Icon::new(IconName::PanelRightClose).size(px(15.)),
                        palette,
                        cx.listener(|view, _, _, cx| {
                            view.toggle_reading_rail(cx);
                        }),
                    )),
            )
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
        palette: &ClaudePalette,
        on_click: impl Fn(&gpui_kit::ClickEvent, &mut gpui_kit::Window, &mut App) + 'static,
    ) -> impl IntoElement {
        div()
            .id(id)
            .p_1p5()
            .rounded(px(8.))
            .cursor_pointer()
            .flex()
            .items_center()
            .justify_center()
            .text_color(palette.text_muted)
            .hover(|s| s.bg(palette.surface1).text_color(palette.text_primary))
            .on_click(on_click)
            .child(icon)
    }

    /// 处理正文内超链接：站内 `/t/...` 切帖跳转，外部 URL 经协议校验交由默认浏览器。
    pub(crate) fn handle_post_link_click(
        raw_url: &str,
        weak_view: &WeakEntity<Self>,
        cx: &mut App,
    ) {
        if let Some((target_topic_id, target_post_number)) =
            extract_internal_topic_id(raw_url, SITE_ORIGIN)
        {
            let _ = weak_view.update(cx, |view, cx| {
                view.select_topic(target_topic_id, target_post_number, cx);
            });
            return;
        }

        let resolved = if raw_url.starts_with('/') {
            format!("{SITE_ORIGIN}{raw_url}")
        } else {
            raw_url.to_string()
        };

        let _ = weak_view.update(cx, |view, cx| {
            view.open_external_link(&resolved, "外链浏览 - Linux.do", cx);
        });
    }
}

fn reaction_emoji_label(id: &str) -> String {
    match id {
        "heart" => "❤️".to_string(),
        "+1" => "👍".to_string(),
        "laughing" => "😄".to_string(),
        "tada" => "🎉".to_string(),
        "thinking" => "🤔".to_string(),
        "eyes" => "👀".to_string(),
        "clap" => "👏".to_string(),
        "rocket" => "🚀".to_string(),
        other => format!(":{other}:"),
    }
}
