//! 通知中心面板：支持全部/未读筛选、按通知类型展示及一键已读并跳转原帖楼层。

use gpui_kit::{
    AnyElement, Context, InteractiveElement as _, IntoElement, MouseButton, ParentElement as _,
    StatefulInteractiveElement as _, Styled, WeakEntity,
    assets::IconName as LucideIcon,
    component::{
        Disableable as _, Icon, IconName, Sizable as _, StyledExt as _,
        button::{Button, ButtonVariants as _},
        h_flex, v_flex,
    },
    div, prelude::FluentBuilder as _, px, rgba,
};
use linuxdo_core::time::format_relative_cn;
use linuxdo_discourse::NotificationItem;

use super::components::render_round_avatar;
use crate::{
    theme::ClaudePalette,
    workspace::{NotificationTypeFilter, WorkspaceView},
};

fn notification_meta(kind: u32) -> (&'static str, LucideIcon) {
    match kind {
        1 => ("@ 提及了你", LucideIcon::User),
        2 => ("回复了你的楼层", LucideIcon::Reply),
        3 => ("引用了你的发言", LucideIcon::MessageSquare),
        4 => ("编辑了内容", LucideIcon::Pencil),
        5 => ("赞了你的帖子", LucideIcon::Heart),
        6 | 7 => ("收到私信", LucideIcon::MessageSquare),
        9 => ("发布了新回复", LucideIcon::MessageSquare),
        12 => ("获得了新徽章", LucideIcon::Check),
        25 => ("回应了你的楼层", LucideIcon::HeartPlus),
        _ => ("社区动态", LucideIcon::Bell),
    }
}

impl WorkspaceView {
    /// 渲染通知中心浮层面板（紧邻左侧 NavigationRail 展开）。
    pub(crate) fn render_notifications_overlay(
        &self,
        palette: &ClaudePalette,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if !self.notifications_panel.open {
            return None;
        }
        let state = &self.notifications_panel;
        let left_offset = self.rail_width() + px(12.);

        Some(
            div()
                .id("notifications-backdrop")
                .occlude()
                .absolute()
                .inset_0()
                .bg(rgba(0x00000038))
                .on_scroll(|_, _, cx| cx.stop_propagation())
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|view, _, _, cx| {
                        view.close_notifications_panel(cx);
                    }),
                )
                .child(
                    v_flex()
                        .id("notifications-panel-card")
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
                                            Icon::new(LucideIcon::Bell)
                                                .size(px(16.))
                                                .text_color(palette.accent),
                                        )
                                        .child(
                                            div()
                                                .text_size(px(15.5))
                                                .font_semibold()
                                                .text_color(palette.text_primary)
                                                .child(format!(
                                                    "通知中心 ({})",
                                                    self.unread_notifications_count
                                                )),
                                        ),
                                )
                                .child(
                                    h_flex()
                                        .items_center()
                                        .gap_1()
                                         .child(
                                            Button::new("notif-open-history-browser-btn")
                                                .ghost()
                                                .small()
                                                .icon(IconName::ExternalLink)
                                                .tooltip("在外部浏览器查看全部历史通知")
                                                .on_click(cx.listener(|view, _, _, cx| {
                                                    view.open_notifications_history_in_browser(cx);
                                                })),
                                        )
                                        .child(
                                            Button::new("notif-mark-all-btn")
                                                .ghost()
                                                .small()
                                                .icon(IconName::Check)
                                                .label("全部已读")
                                                .tooltip("将全部通知标为已读")
                                                .on_click(cx.listener(|view, _, _, cx| {
                                                    view.mark_all_notifications_read(cx);
                                                })),
                                        )
                                        .child(
                                            Button::new("notif-refresh-btn")
                                                .ghost()
                                                .small()
                                                .disabled(
                                                    state.loading
                                                        || (state.unread_only
                                                            && state.unread_loading),
                                                )
                                                .icon(IconName::RefreshCw)
                                                .loading(
                                                    state.loading
                                                        || (state.unread_only
                                                            && state.unread_loading),
                                                )
                                                .loading_icon(IconName::RefreshCw)
                                                .tooltip("刷新通知列表")
                                                .on_click(cx.listener(|view, _, _, cx| {
                                                    view.load_notifications(cx);
                                                })),
                                        )
                                        .child(
                                            Button::new("notif-close-btn")
                                                .ghost()
                                                .small()
                                                .icon(IconName::Close)
                                                .tooltip("关闭通知中心")
                                                .on_click(cx.listener(|view, _, _, cx| {
                                                    view.close_notifications_panel(cx);
                                                })),
                                        ),
                                ),
                        )
                        // 2. 全部 / 未读 + 类型筛选条
                        .child(
                            v_flex()
                                .px_4()
                                .py_2()
                                .gap_1p5()
                                .bg(palette.background)
                                .border_b_1()
                                .border_color(palette.border.opacity(0.6))
                                .child(
                                    h_flex()
                                        .gap_1p5()
                                        .child(
                                            div()
                                                .id("notif-filter-all")
                                                .px_2p5()
                                                .py(px(3.))
                                                .rounded(px(6.))
                                                .cursor_pointer()
                                                .text_size(px(12.5))
                                                .bg(if !state.unread_only {
                                                    palette.accent_soft
                                                } else {
                                                    palette.surface2
                                                })
                                                .text_color(if !state.unread_only {
                                                    palette.accent
                                                } else {
                                                    palette.text_secondary
                                                })
                                                .on_click(cx.listener(|view, _, _, cx| {
                                                    view.set_notifications_unread_only(false, cx);
                                                }))
                                                .child("全部消息"),
                                        )
                                        .child(
                                            div()
                                                .id("notif-filter-unread")
                                                .px_2p5()
                                                .py(px(3.))
                                                .rounded(px(6.))
                                                .cursor_pointer()
                                                .text_size(px(12.5))
                                                .bg(if state.unread_only {
                                                    palette.accent_soft
                                                } else {
                                                    palette.surface2
                                                })
                                                .text_color(if state.unread_only {
                                                    palette.accent
                                                } else {
                                                    palette.text_secondary
                                                })
                                                .on_click(cx.listener(|view, _, _, cx| {
                                                    view.set_notifications_unread_only(true, cx);
                                                }))
                                                .child("仅看未读"),
                                        ),
                                )
                                .child(
                                    h_flex()
                                        .gap_1()
                                        .flex_wrap()
                                        .children(
                                            [
                                                (NotificationTypeFilter::All, "全部类型"),
                                                (NotificationTypeFilter::Replies, "回复"),
                                                (NotificationTypeFilter::Mentions, "提及"),
                                                (NotificationTypeFilter::Likes, "赞与回应"),
                                                (NotificationTypeFilter::Messages, "私信"),
                                            ]
                                            .into_iter()
                                            .enumerate()
                                            .map(|(idx, (kind, label))| {
                                                let active = state.type_filter == kind;
                                                div()
                                                    .id(("notif-type-chip", idx))
                                                    .px_2()
                                                    .py(px(2.))
                                                    .rounded(px(6.))
                                                    .cursor_pointer()
                                                    .text_size(px(11.5))
                                                    .bg(if active {
                                                        palette.accent_soft
                                                    } else {
                                                        palette.surface1
                                                    })
                                                    .border_1()
                                                    .border_color(if active {
                                                        palette.accent.opacity(0.45)
                                                    } else {
                                                        palette.border.opacity(0.6)
                                                    })
                                                    .text_color(if active {
                                                        palette.accent
                                                    } else {
                                                        palette.text_muted
                                                    })
                                                    .on_click(cx.listener(move |view, _, _, cx| {
                                                        view.set_notifications_type_filter(kind, cx);
                                                    }))
                                                    .child(label)
                                            }),
                                        ),
                                ),
                        )
                        // 3. 通知列表（强制校验同身份且支持后台更新时无遮罩瞬时呈现缓存）
                        .child({
                            let cur_identity = self.current_identity_key();
                            let show_loading_placeholder =
                                state.should_show_loading_placeholder(cur_identity);
                            let filtered_items = if show_loading_placeholder {
                                Vec::new()
                            } else {
                                state.visible_items_for_identity(
                                    cur_identity,
                                    self.unread_notifications_count,
                                )
                            };
                            div()
                                .id("notifications-list-scroll")
                                .flex_1()
                                .min_h_0()
                                .w_full()
                                .overflow_y_scroll()
                                .p_3()
                                .child(if show_loading_placeholder {
                                    v_flex()
                                        .py_10()
                                        .items_center()
                                        .gap_2()
                                        .text_size(px(13.5))
                                        .text_color(palette.text_muted)
                                        .child(crate::views::components::render_loading_spinner(
                                            "notif-loading-spinner",
                                            px(16.),
                                            Some(palette.text_muted),
                                        ))
                                        .child("正在拉取通知记录...")
                                        .into_any_element()
                                } else if filtered_items.is_empty() {
                                    v_flex()
                                        .py_10()
                                        .items_center()
                                        .gap_2()
                                        .text_size(px(13.5))
                                        .text_color(palette.text_muted)
                                        .child(Icon::new(LucideIcon::Bell).size(px(26.)))
                                        .child(if state.unread_only {
                                            "当前筛选下暂无未读通知"
                                        } else {
                                            "当前筛选下暂无通知记录"
                                        })
                                        .into_any_element()
                                } else {
                                    let weak_view = cx.weak_entity();
                                    let total_rows_hint = (state.total_rows > state.items.len())
                                        .then(|| {
                                            format!(
                                                "当前展示最近 {} 条，共 {} 条历史记录",
                                                state.items.len(),
                                                state.total_rows
                                            )
                                        });
                                    v_flex()
                                        .w_full()
                                        .gap_1p5()
                                        .children(filtered_items.into_iter().map(|item| {
                                            Self::render_notif_row(item, palette, weak_view.clone())
                                        }))
                                        .when_some(total_rows_hint, |col, hint| {
                                            col.child(
                                                h_flex()
                                                    .pt_2()
                                                    .px_2()
                                                    .items_center()
                                                    .justify_between()
                                                    .text_size(px(11.5))
                                                    .text_color(palette.text_muted)
                                                    .child(hint)
                                                    .child(
                                                        Button::new("notif-footer-history-browser-btn")
                                                            .ghost()
                                                            .xsmall()
                                                            .icon(IconName::ExternalLink)
                                                            .label("查看全部历史")
                                                            .on_click(cx.listener(|view, _, _, cx| {
                                                                view.open_notifications_history_in_browser(cx);
                                                            })),
                                                    ),
                                            )
                                        })
                                        .into_any_element()
                                })
                        }),
                )
                .into_any_element(),
        )
    }

    fn render_notif_row(
        item: &NotificationItem,
        palette: &ClaudePalette,
        weak_view: WeakEntity<Self>,
    ) -> impl IntoElement {
        let (action_text, action_icon) = notification_meta(item.notification_type);
        let actor = item.acting_username.as_deref().unwrap_or("系统");
        let title_line = item
            .topic_title
            .as_deref()
            .or(item.excerpt.as_deref())
            .unwrap_or(action_text);
        let cloned = item.clone();
        let unread = !item.read;

        h_flex()
            .id(("notif-row", item.id as usize))
            .w_full()
            .p_2p5()
            .gap_2p5()
            .items_start()
            .rounded(px(10.))
            .cursor_pointer()
            .bg(if unread {
                palette.accent_soft.opacity(0.6)
            } else {
                palette.background
            })
            .border_1()
            .border_color(if unread {
                palette.accent.opacity(0.4)
            } else {
                palette.border.opacity(0.6)
            })
            .hover(|s| s.border_color(palette.accent))
            .on_click(move |_, _, cx| {
                let next_item = cloned.clone();
                let _ = weak_view.update(cx, |view, cx| {
                    view.click_notification_item(next_item, cx);
                });
            })
            .child(render_round_avatar(
                item.avatar_url.as_deref(),
                actor,
                px(32.),
                palette,
                None,
                false,
            ))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(px(3.))
                    .child(
                        h_flex()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .child(
                                h_flex()
                                    .items_center()
                                    .gap_1()
                                    .min_w_0()
                                    .child(
                                        Icon::new(action_icon)
                                            .size(px(12.5))
                                            .text_color(if unread {
                                                palette.accent
                                            } else {
                                                palette.text_muted
                                            }),
                                    )
                                    .child(
                                        div()
                                            .truncate()
                                            .text_size(px(12.5))
                                            .font_semibold()
                                            .text_color(palette.text_primary)
                                            .child(format!("{actor} · {action_text}")),
                                    ),
                            )
                            .child(
                                h_flex()
                                    .items_center()
                                    .gap_1()
                                    .flex_shrink_0()
                                    .when(unread, |row| {
                                        row.child(
                                            div()
                                                .w(px(7.))
                                                .h(px(7.))
                                                .rounded_full()
                                                .bg(palette.accent),
                                        )
                                    })
                                    .child(
                                        div()
                                            .text_size(px(11.5))
                                            .text_color(palette.text_muted)
                                            .child(format_relative_cn(&item.created_at)),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .text_size(px(13.))
                            .text_color(palette.text_secondary)
                            .child(title_line.to_string()),
                    ),
            )
    }
}
