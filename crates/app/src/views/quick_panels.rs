//! 左侧快捷栏触发的独立弹出面板：我的书签（`bookmarks_panel`）与稍后阅读（`read_later_panel`）。

use gpui_kit::{
    AnyElement, Context, InteractiveElement as _, IntoElement, MouseButton, ParentElement as _,
    StatefulInteractiveElement as _, Styled,
    assets::IconName as LucideIcon,
    component::{
        Disableable as _, Icon, IconName, Sizable as _, StyledExt as _,
        button::{Button, ButtonVariants as _},
        h_flex, scroll::ScrollableElement as _, v_flex,
    },
    div, prelude::FluentBuilder as _, px, rgba,
};
use linuxdo_core::time::{format_relative_cn, timestamp_to_rfc3339_utc};

use crate::{theme::ClaudePalette, workspace::WorkspaceView};

impl WorkspaceView {
    /// 渲染独立的「我的书签」弹出面板（紧邻左侧 NavigationRail 展开）。
    pub(crate) fn render_bookmarks_overlay(
        &self,
        palette: &ClaudePalette,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if !self.bookmarks_panel.open {
            return None;
        }
        let state = &self.bookmarks_panel;
        let left_offset = self.rail_width() + px(12.);
        let logged_in = self.current_user.is_some();

        Some(
            div()
                .id("bookmarks-panel-backdrop")
                .occlude()
                .absolute()
                .inset_0()
                .bg(rgba(0x00000038))
                .on_scroll(|_, _, cx| cx.stop_propagation())
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|view, _, _, cx| {
                        view.close_bookmarks_panel(cx);
                    }),
                )
                .child(
                    v_flex()
                        .id("bookmarks-panel-card")
                        .absolute()
                        .left(left_offset)
                        .top(px(14.))
                        .bottom(px(14.))
                        .w(px(430.))
                        .max_w_full()
                        .rounded(px(14.))
                        .bg(palette.surface1)
                        .border_1()
                        .border_color(palette.border_strong)
                        .overflow_hidden()
                        .on_scroll(|_, _, cx| cx.stop_propagation())
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        // 1. 头部
                        .child(
                            h_flex()
                                .px_4()
                                .py_3()
                                .items_center()
                                .justify_between()
                                .border_b_1()
                                .border_color(palette.border)
                                .child(
                                    h_flex()
                                        .items_center()
                                        .gap_2()
                                        .child(
                                            Icon::new(LucideIcon::Bookmark)
                                                .size(px(16.))
                                                .text_color(palette.accent),
                                        )
                                        .child(
                                            div()
                                                .text_size(px(15.5))
                                                .font_semibold()
                                                .text_color(palette.text_primary)
                                                .child(if logged_in {
                                                    format!("我的书签 ({})", state.items.len())
                                                } else {
                                                    "我的书签".to_string()
                                                }),
                                        ),
                                )
                                .child(
                                    h_flex()
                                        .items_center()
                                        .gap_1()
                                        .when(logged_in, |row| {
                                            row.child(
                                                Button::new("bm-panel-refresh-btn")
                                                    .ghost()
                                                    .small()
                                                    .disabled(state.loading)
                                                    .icon(IconName::RefreshCw)
                                                    .loading(state.loading)
                                                    .loading_icon(IconName::RefreshCw)
                                                    .tooltip("刷新书签列表")
                                                    .on_click(cx.listener(|view, _, _, cx| {
                                                        view.load_bookmarks_panel(cx);
                                                    })),
                                            )
                                        })
                                        .child(
                                            Button::new("bm-panel-close-btn")
                                                .ghost()
                                                .small()
                                                .icon(IconName::Close)
                                                .tooltip("关闭书签面板 (Esc)")
                                                .on_click(cx.listener(|view, _, _, cx| {
                                                    view.close_bookmarks_panel(cx);
                                                })),
                                        ),
                                ),
                        )
                        // 2. 主体列表
                        .child(
                            div()
                                .relative()
                                .flex_1()
                                .min_h_0()
                                .w_full()
                                .overflow_hidden()
                                .child(
                                    div()
                                        .id("bookmarks-panel-scroll")
                                        .size_full()
                                        .overflow_y_scroll()
                                        .track_scroll(&self.bookmarks_panel.scroll_handle)
                                        .p_3()
                                        .child(if !logged_in {
                                            v_flex()
                                                .py_10()
                                                .items_center()
                                                .gap_3()
                                                .text_size(px(13.5))
                                                .text_color(palette.text_muted)
                                                .child(
                                                    Icon::new(LucideIcon::Bookmark)
                                                        .size(px(28.))
                                                        .text_color(palette.text_muted),
                                                )
                                                .child("请先登录当前站点账号后查看同步书签")
                                                .child(
                                                    Button::new("bm-panel-login-btn")
                                                        .primary()
                                                        .small()
                                                        .icon(IconName::User)
                                                        .label("前往登录 / 授权")
                                                        .on_click(cx.listener(|view, _, _, cx| {
                                                            view.close_bookmarks_panel(cx);
                                                            view.open_profile_panel(None, cx);
                                                        })),
                                                )
                                                .into_any_element()
                                        } else if state.loading && state.items.is_empty() {
                                            v_flex()
                                                .py_10()
                                                .items_center()
                                                .gap_2()
                                                .text_size(px(13.5))
                                                .text_color(palette.text_muted)
                                                .child(
                                                    crate::views::components::render_loading_spinner(
                                                        "bm-panel-loading-spinner",
                                                        px(16.),
                                                        Some(palette.text_muted),
                                                    ),
                                                )
                                                .child("正在拉取我的书签...")
                                                .into_any_element()
                                        } else if let Some(err) = state.error.as_ref()
                                            && state.items.is_empty()
                                        {
                                            v_flex()
                                                .py_10()
                                                .px_3()
                                                .items_center()
                                                .gap_2()
                                                .text_size(px(13.))
                                                .text_color(palette.error)
                                                .child(format!("加载书签失败：{err}"))
                                                .child(
                                                    Button::new("bm-panel-retry-btn")
                                                        .ghost()
                                                        .small()
                                                        .icon(IconName::RefreshCw)
                                                        .label("重试")
                                                        .on_click(cx.listener(|view, _, _, cx| {
                                                            view.load_bookmarks_panel(cx);
                                                        })),
                                                )
                                                .into_any_element()
                                        } else if state.items.is_empty() {
                                            v_flex()
                                                .py_10()
                                                .items_center()
                                                .gap_2()
                                                .text_size(px(13.5))
                                                .text_color(palette.text_muted)
                                                .child(Icon::new(LucideIcon::Bookmark).size(px(26.)))
                                                .child("暂无书签记录，可在帖子详情页点击书签图标收藏")
                                                .into_any_element()
                                        } else {
                                            v_flex()
                                                .w_full()
                                                .gap_1p5()
                                                .children(state.items.iter().map(|bm| {
                                                    let bm_id = bm.id;
                                                    let tid = bm.topic_id;
                                                    let pno = bm.post_number;
                                                    let bm_clone = bm.clone();
                                                    h_flex()
                                                        .id(("bm-panel-row", bm_id as usize))
                                                        .w_full()
                                                        .p_2p5()
                                                        .gap_2()
                                                        .items_center()
                                                        .justify_between()
                                                        .rounded(px(10.))
                                                        .cursor_pointer()
                                                        .bg(palette.background)
                                                        .border_1()
                                                        .border_color(palette.border.opacity(0.6))
                                                        .hover(|s| s.border_color(palette.accent))
                                                        .on_click(cx.listener(move |view, _, _, cx| {
                                                            if let Some(target_tid) = tid {
                                                                view.close_bookmarks_panel(cx);
                                                                view.select_topic(target_tid, pno, cx);
                                                            } else {
                                                                view.show_notice(
                                                                    "该书签未关联可跳转话题",
                                                                    cx,
                                                                );
                                                            }
                                                        }))
                                                        .child(
                                                            v_flex()
                                                                .flex_1()
                                                                .min_w_0()
                                                                .gap(px(3.))
                                                                .child(
                                                                    div()
                                                                        .truncate()
                                                                        .text_size(px(13.5))
                                                                        .font_semibold()
                                                                        .text_color(
                                                                            palette.text_primary,
                                                                        )
                                                                        .child(bm.title.clone()),
                                                                )
                                                                .when_some(
                                                                    bm.name.as_ref(),
                                                                    |col, note| {
                                                                        col.child(
                                                                            div()
                                                                                .truncate()
                                                                                .text_size(px(12.))
                                                                                .text_color(
                                                                                    palette.accent,
                                                                                )
                                                                                .child(format!(
                                                                                    "备注：{note}"
                                                                                )),
                                                                        )
                                                                    },
                                                                )
                                                                .child(
                                                                    h_flex()
                                                                        .items_center()
                                                                        .gap_2()
                                                                        .text_size(px(11.5))
                                                                        .text_color(
                                                                            palette.text_muted,
                                                                        )
                                                                        .child(format_relative_cn(
                                                                            &bm.created_at,
                                                                        ))
                                                                        .when_some(pno, |row, n| {
                                                                            row.child(format!(
                                                                                "#{n} 楼"
                                                                            ))
                                                                        })
                                                                        .when_some(
                                                                            bm.reminder_at.as_ref(),
                                                                            |row, rem| {
                                                                                row.child(
                                                                                    div()
                                                                                        .text_color(
                                                                                            palette
                                                                                                .warning,
                                                                                        )
                                                                                        .child(format!(
                                                                                            "提醒：{}",
                                                                                            format_relative_cn(rem)
                                                                                        )),
                                                                                )
                                                                            },
                                                                        ),
                                                                ),
                                                        )
                                                        .child(
                                                            h_flex()
                                                                .flex_shrink_0()
                                                                .items_center()
                                                                .gap_0p5()
                                                                .child(
                                                                    div()
                                                                        .id((
                                                                            "bm-panel-edit-stop",
                                                                            bm_id as usize,
                                                                        ))
                                                                        .on_mouse_down(
                                                                            MouseButton::Left,
                                                                            |_, _, cx| {
                                                                                cx.stop_propagation();
                                                                            },
                                                                        )
                                                                        .child(
                                                                            Button::new((
                                                                                "bm-panel-edit-btn",
                                                                                bm_id as usize,
                                                                            ))
                                                                            .ghost()
                                                                            .xsmall()
                                                                            .icon(LucideIcon::Pencil)
                                                                            .tooltip(
                                                                                "编辑备注与提醒时间",
                                                                            )
                                                                            .on_click(cx.listener(
                                                                                move |view, _, window, cx| {
                                                                                    cx.stop_propagation();
                                                                                    view.open_bookmark_dialog_from_entry(
                                                                                        &bm_clone,
                                                                                        window,
                                                                                        cx,
                                                                                    );
                                                                                },
                                                                            )),
                                                                        ),
                                                                )
                                                                .child(
                                                                    div()
                                                                        .id((
                                                                            "bm-panel-del-stop",
                                                                            bm_id as usize,
                                                                        ))
                                                                        .on_mouse_down(
                                                                            MouseButton::Left,
                                                                            |_, _, cx| {
                                                                                cx.stop_propagation();
                                                                            },
                                                                        )
                                                                        .child(
                                                                            Button::new((
                                                                                "bm-panel-del-btn",
                                                                                bm_id as usize,
                                                                            ))
                                                                            .ghost()
                                                                            .xsmall()
                                                                            .icon(LucideIcon::Trash)
                                                                            .tooltip("移除书签")
                                                                            .on_click(cx.listener(
                                                                                move |view, _, _, cx| {
                                                                                    cx.stop_propagation();
                                                                                    view.delete_bookmark_from_panel(
                                                                                        bm_id, tid, cx,
                                                                                    );
                                                                                },
                                                                            )),
                                                                        ),
                                                                ),
                                                        )
                                                }))
                                                .into_any_element()
                                        }),
                                )
                                .vertical_scrollbar(&self.bookmarks_panel.scroll_handle),
                        ),
                )
                .into_any_element(),
        )
    }

    /// 渲染独立的「稍后阅读」弹出面板（紧邻左侧 NavigationRail 展开）。
    pub(crate) fn render_read_later_overlay(
        &self,
        palette: &ClaudePalette,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if !self.read_later_panel.open {
            return None;
        }
        let local_ready = self.is_local_state_ready_for_active_site();
        let load_err = self.local_state_load_error.clone();
        let persist_err = self.read_later_panel.persist_error.clone();
        let is_clearing = self.read_later_panel.clearing;
        let items: &[linuxdo_core::local_state::ReadLaterItem] = if local_ready {
            &self.local_state.read_later
        } else {
            &[]
        };
        let left_offset = self.rail_width() + px(12.);

        Some(
            div()
                .id("read-later-panel-backdrop")
                .occlude()
                .absolute()
                .inset_0()
                .bg(rgba(0x00000038))
                .on_scroll(|_, _, cx| cx.stop_propagation())
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|view, _, _, cx| {
                        view.close_read_later_panel(cx);
                    }),
                )
                .child(
                    v_flex()
                        .id("read-later-panel-card")
                        .absolute()
                        .left(left_offset)
                        .top(px(14.))
                        .bottom(px(14.))
                        .w(px(430.))
                        .max_w_full()
                        .rounded(px(14.))
                        .bg(palette.surface1)
                        .border_1()
                        .border_color(palette.border_strong)
                        .overflow_hidden()
                        .on_scroll(|_, _, cx| cx.stop_propagation())
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        // 1. 头部
                        .child(
                            h_flex()
                                .px_4()
                                .py_3()
                                .items_center()
                                .justify_between()
                                .border_b_1()
                                .border_color(palette.border)
                                .child(
                                    h_flex()
                                        .items_center()
                                        .gap_2()
                                        .child(
                                            Icon::new(LucideIcon::Clock)
                                                .size(px(16.))
                                                .text_color(palette.accent),
                                        )
                                        .child(
                                            div()
                                                .text_size(px(15.5))
                                                .font_semibold()
                                                .text_color(palette.text_primary)
                                                .child(if local_ready {
                                                    format!("稍后阅读 ({})", items.len())
                                                } else {
                                                    "稍后阅读".to_string()
                                                }),
                                        ),
                                )
                                .child(
                                    h_flex()
                                        .items_center()
                                        .gap_1()
                                        .when(local_ready && !items.is_empty(), |row| {
                                            row.child(
                                                Button::new("rl-panel-clear-btn")
                                                    .ghost()
                                                    .small()
                                                    .disabled(is_clearing)
                                                    .icon(LucideIcon::Trash)
                                                    .label(if is_clearing { "清空中..." } else { "清空" })
                                                    .tooltip("清空全部稍后阅读队列")
                                                    .on_click(cx.listener(|view, _, _, cx| {
                                                        view.clear_read_later_topics(cx);
                                                    })),
                                            )
                                        })
                                        .child(
                                            Button::new("rl-panel-close-btn")
                                                .ghost()
                                                .small()
                                                .icon(IconName::Close)
                                                .tooltip("关闭稍后阅读面板 (Esc)")
                                                .on_click(cx.listener(|view, _, _, cx| {
                                                    view.close_read_later_panel(cx);
                                                })),
                                        ),
                                ),
                        )
                        // 2. 队列主体
                        .child(
                            div()
                                .relative()
                                .flex_1()
                                .min_h_0()
                                .w_full()
                                .overflow_hidden()
                                .child(
                                    div()
                                        .id("read-later-panel-scroll")
                                        .size_full()
                                        .overflow_y_scroll()
                                        .track_scroll(&self.read_later_panel.scroll_handle)
                                        .p_3()
                                        .when_some(
                                            local_ready.then_some(persist_err).flatten(),
                                            |col, err_msg| {
                                                col.child(
                                                    h_flex()
                                                        .mb_2()
                                                        .px_3()
                                                        .py_2()
                                                        .gap_2()
                                                        .items_center()
                                                        .justify_between()
                                                        .rounded(px(8.))
                                                        .bg(palette.background)
                                                        .border_1()
                                                        .border_color(palette.error.opacity(0.6))
                                                        .child(
                                                            div()
                                                                .flex_1()
                                                                .min_w_0()
                                                                .text_size(px(12.))
                                                                .text_color(palette.error)
                                                                .child(err_msg),
                                                        )
                                                        .child(
                                                            Button::new("rl-panel-retry-persist-btn")
                                                                .ghost()
                                                                .xsmall()
                                                                .disabled(is_clearing)
                                                                .icon(IconName::RefreshCw)
                                                                .label("重试保存")
                                                                .on_click(cx.listener(|view, _, _, cx| {
                                                                    view.retry_persist_read_later(cx);
                                                                })),
                                                        ),
                                                )
                                            },
                                        )
                                        .child(if !local_ready {
                                            if let Some(err) = load_err {
                                                v_flex()
                                                    .py_10()
                                                    .px_3()
                                                    .items_center()
                                                    .gap_2()
                                                    .text_size(px(13.))
                                                    .text_color(palette.error)
                                                    .child(err)
                                                    .child(
                                                        Button::new("rl-panel-retry-load-btn")
                                                            .ghost()
                                                            .small()
                                                            .icon(IconName::RefreshCw)
                                                            .label("重试加载")
                                                            .on_click(cx.listener(|view, _, _, cx| {
                                                                view.spawn_load_local_state_for_active_site(false, cx);
                                                            })),
                                                    )
                                                    .into_any_element()
                                            } else {
                                                v_flex()
                                                    .py_10()
                                                    .items_center()
                                                    .gap_2()
                                                    .text_size(px(13.5))
                                                    .text_color(palette.text_muted)
                                                    .child(
                                                        crate::views::components::render_loading_spinner(
                                                            "rl-panel-loading-spinner",
                                                            px(16.),
                                                            Some(palette.text_muted),
                                                        ),
                                                    )
                                                    .child("正在加载当前站点本地队列...")
                                                    .into_any_element()
                                            }
                                        } else if items.is_empty() {
                                            v_flex()
                                                .py_10()
                                                .items_center()
                                                .gap_2()
                                                .text_size(px(13.5))
                                                .text_color(palette.text_muted)
                                                .child(Icon::new(LucideIcon::Clock).size(px(26.)))
                                                .child(
                                                    "稍后阅读队列为空，可在任意帖子阅读轨点击时钟图标加入",
                                                )
                                                .into_any_element()
                                        } else {
                                            v_flex()
                                                .w_full()
                                                .gap_1p5()
                                                .children(items.iter().map(|item| {
                                                    let tid = item.topic_id;
                                                    let title = item.title.clone();
                                                    let slug = item.slug.clone();
                                                    let added_rel = format_relative_cn(
                                                        &timestamp_to_rfc3339_utc(
                                                            item.added_at_epoch,
                                                        ),
                                                    );
                                                    h_flex()
                                                        .id(("rl-panel-row", tid as usize))
                                                        .w_full()
                                                        .p_2p5()
                                                        .gap_2()
                                                        .items_center()
                                                        .justify_between()
                                                        .rounded(px(10.))
                                                        .cursor_pointer()
                                                        .bg(palette.background)
                                                        .border_1()
                                                        .border_color(palette.border.opacity(0.6))
                                                        .hover(|s| s.border_color(palette.accent))
                                                        .on_click(cx.listener(
                                                            move |view, _, _, cx| {
                                                                view.close_read_later_panel(cx);
                                                                view.select_topic(tid, None, cx);
                                                            },
                                                        ))
                                                        .child(
                                                            v_flex()
                                                                .flex_1()
                                                                .min_w_0()
                                                                .gap(px(3.))
                                                                .child(
                                                                    div()
                                                                        .truncate()
                                                                        .text_size(px(13.5))
                                                                        .font_semibold()
                                                                        .text_color(
                                                                            palette.text_primary,
                                                                        )
                                                                        .child(title.clone()),
                                                                )
                                                                .child(
                                                                    div()
                                                                        .text_size(px(11.5))
                                                                        .text_color(
                                                                            palette.text_muted,
                                                                        )
                                                                        .child(format!(
                                                                            "加入于 {added_rel}"
                                                                        )),
                                                                ),
                                                        )
                                                        .child(
                                                            div()
                                                                .id((
                                                                    "rl-panel-remove-stop",
                                                                    tid as usize,
                                                                ))
                                                                .on_mouse_down(
                                                                    MouseButton::Left,
                                                                    |_, _, cx| {
                                                                        cx.stop_propagation();
                                                                    },
                                                                )
                                                                .child(
                                                                    Button::new((
                                                                        "rl-panel-remove-btn",
                                                                        tid as usize,
                                                                    ))
                                                                    .ghost()
                                                                    .xsmall()
                                                                    .disabled(is_clearing)
                                                                    .icon(IconName::Close)
                                                                    .tooltip("从稍后阅读中移除")
                                                                    .on_click(cx.listener(
                                                                        move |view, _, _, cx| {
                                                                            cx.stop_propagation();
                                                                            view.toggle_read_later_topic(
                                                                                tid,
                                                                                &title,
                                                                                &slug,
                                                                                cx,
                                                                            );
                                                                        },
                                                                    )),
                                                                ),
                                                        )
                                                }))
                                                .into_any_element()
                                        }),
                                )
                                .vertical_scrollbar(&self.read_later_panel.scroll_handle),
                        ),
                )
                .into_any_element(),
        )
    }
}
