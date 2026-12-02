//! 按需浮层组件：分类/标签侧滑抽屉、频道下拉浮层、登录/账户卡片与右下角轻量 Toast。

use gpui_kit::{
    AnyElement, Context, InteractiveElement as _, IntoElement, MouseButton, ParentElement as _,
    Point, Pixels, StatefulInteractiveElement as _, Styled,
    assets::IconName as LucideIcon,
    component::{
        Disableable as _, Icon, IconName, Sizable as _, StyledExt as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        scroll::ScrollableElement as _,
        v_flex,
    },
    div, prelude::FluentBuilder as _, px, rgba,
};
use linuxdo_discourse::TopicFeedFilter;

use super::components::render_category_mark_or_square;
use crate::{
    theme::{ClaudePalette, resolve_category_color},
    workspace::{OrderedCategory, ToastLevel, WorkspaceTabKind, WorkspaceView},
};

impl WorkspaceView {
    /// 按需叠加在主工作区容器内的所有浮层。
    pub(crate) fn render_overlays(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let palette = *cx.global::<ClaudePalette>();
        let mut layers: Vec<AnyElement> = Vec::new();

        if self.feed_menu_open {
            layers.push(self.render_feed_menu_overlay(&palette, cx));
        }

        if self.drawer_open {
            layers.push(self.render_category_drawer_overlay(&palette, cx));
        }

        if let Some(notifs) = self.render_notifications_overlay(&palette, cx) {
            layers.push(notifs);
        }

        if let Some(chat) = self.render_chat_overlay(&palette, cx) {
            layers.push(chat);
        }

        if let Some(search) = self.render_search_overlay(&palette, cx) {
            layers.push(search);
        }

        if let Some(composer) = self.render_composer_overlay(&palette, cx) {
            layers.push(composer);
        }

        if let Some(cmd) = self.render_command_palette_overlay(&palette, cx) {
            layers.push(cmd);
        }

        if let Some(quoted) = self.render_quoted_post_preview_overlay(&palette, cx) {
            layers.push(quoted);
        }

        if let Some(lightbox) = self.render_lightbox_overlay(&palette, cx) {
            layers.push(lightbox);
        }

        if let Some((tab_kind, pos)) = &self.tab_context_menu {
            layers.push(self.render_tab_context_menu_overlay(tab_kind, *pos, &palette, cx));
        }

        if let Some((cat_id, pos)) = self.rail_cat_context_menu {
            layers.push(self.render_rail_cat_context_menu_overlay(cat_id, pos, &palette, cx));
        }

        if let Some(toast) = self.render_floating_toast(&palette, cx) {
            layers.push(toast);
        }

        layers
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
        ];

        div()
            .id("feed-menu-backdrop")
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
                                                                                        view.toggle_tag(tag, cx);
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
                                                                    let active = self.selected_tag.as_deref() == Some(tag.as_str());
                                                                    let tag_owned = tag.clone();
                                                                    div()
                                                                        .id(("drawer-tag", idx))
                                                                        .px_2p5()
                                                                        .py_1()
                                                                        .rounded_full()
                                                                        .cursor_pointer()
                                                                        .text_size(px(13.))
                                                                        .bg(if active {
                                                                            palette.accent_soft
                                                                        } else {
                                                                            palette.surface2
                                                                        })
                                                                        .text_color(if active {
                                                                            palette.accent
                                                                        } else {
                                                                            palette.text_secondary
                                                                        })
                                                                        .when(active, |el| {
                                                                            el.border_1().border_color(palette.accent)
                                                                        })
                                                                        .on_click(cx.listener(move |view, _, _, cx| {
                                                                            view.drawer_open = false;
                                                                            view.toggle_tag(tag_owned.clone(), cx);
                                                                        }))
                                                                        .child(format!("#{tag}"))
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
        label: impl Into<gpui_kit::SharedString>,
        danger: bool,
        palette: &ClaudePalette,
        on_click: impl Fn(&gpui_kit::ClickEvent, &mut gpui_kit::Window, &mut gpui_kit::App) + 'static,
    ) -> AnyElement {
        let text_col = if danger {
            palette.error
        } else {
            palette.text_primary
        };
        div()
            .id(id)
            .w_full()
            .px_2p5()
            .py_1p5()
            .rounded(px(6.))
            .cursor_pointer()
            .flex()
            .items_center()
            .gap_2()
            .hover(|s| s.bg(palette.surface2))
            .on_click(on_click)
            .child(icon.size(px(13.5)).text_color(text_col))
            .child(
                div()
                    .text_size(px(13.))
                    .text_color(text_col)
                    .child(label.into()),
            )
            .into_any_element()
    }

    fn render_tab_context_menu_overlay(
        &self,
        kind: &WorkspaceTabKind,
        pos: Point<Pixels>,
        palette: &ClaudePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let is_topic = matches!(kind, WorkspaceTabKind::Topic(_));
        let is_pinned = self
            .open_tabs
            .iter()
            .find(|t| &t.kind == kind)
            .is_some_and(|t| t.pinned);
        let left = px(f32::from(pos.x).max(8.0));
        let top = px((f32::from(pos.y) - 34.0).max(6.0));
        let kind_pin = kind.clone();
        let kind_close = kind.clone();
        let kind_others = kind.clone();

        div()
            .id("tab-ctx-backdrop")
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
        palette: &ClaudePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let left = px(f32::from(pos.x).max(8.0));
        let top = px((f32::from(pos.y) - 34.0).max(6.0));
        let cat_pos = self
            .top_level_quick_categories
            .iter()
            .position(|c| c.id == cat_id);
        let can_up = cat_pos.is_some_and(|i| i > 0);
        let can_down = cat_pos
            .is_some_and(|i| i + 1 < self.top_level_quick_categories.len());

        div()
            .id("rail-cat-ctx-backdrop")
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
                        .max_w(px(560.))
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
                            row.child(
                                Button::new("toast-open-topic-btn")
                                    .primary()
                                    .small()
                                    .label("打开话题")
                                    .on_click(cx.listener(move |view, _, _, cx| {
                                        view.select_topic(tid, post_no, cx);
                                        view.clear_toast(cx);
                                    })),
                            )
                        })
                        .child(
                            Button::new("toast-close-btn")
                                .ghost()
                                .small()
                                .icon(IconName::Close)
                                .on_click(cx.listener(|view, _, _, cx| {
                                    view.clear_toast(cx);
                                })),
                        ),
                )
                .into_any_element(),
        )
    }
}
