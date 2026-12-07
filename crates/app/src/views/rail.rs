//! 最左侧固定/可展开 `NavigationRail`（对齐 CFluxDo `AdaptiveNavigationRail`）。

use gpui_kit::{
    AnyElement, Context, InteractiveElement as _, IntoElement, MouseButton, MouseDownEvent,
    ParentElement as _, StatefulInteractiveElement as _, Styled,
    assets::IconName as LucideIcon,
    component::{Icon, IconName, StyledExt as _, h_flex, scroll::ScrollableElement as _, v_flex},
    div, prelude::FluentBuilder as _, px, rgba,
};

use super::components::{
    build_text_tooltip, render_category_icon, render_round_avatar, render_tag_initial_badge,
};
use crate::{
    rail_registry::{RailFeatureAction, resolve_rail_features},
    theme::{ClaudePalette, resolve_category_color},
    workspace::{CfVerifyPhase, WorkspaceTabKind, WorkspaceView},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RailBadge {
    None,
    Count(u32),
}

impl WorkspaceView {
    /// 渲染左侧 `NavigationRail`：默认 72px 窄图标栏，可一键切换 180px 图文宽栏。
    pub(crate) fn render_navigation_rail(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = *cx.global::<ClaudePalette>();
        let expanded = self.rail_expanded;
        let width = self.rail_width();
        let home_active =
            self.selected_category_id.is_none() && self.selected_tag.is_none() && !self.drawer_open;
        let is_auto_verifying = matches!(self.cf_verify_phase, CfVerifyPhase::AutoVerifying);
        let has_cf_alert = matches!(self.cf_verify_phase, CfVerifyPhase::ManualRequired)
            || self.cf_challenge_url.is_some();
        let has_pending_auth_attention =
            self.oauth_waiting || self.has_pending_oauth_otp();

        let visible_features: Vec<_> = resolve_rail_features(&self.app_settings.rail.feature_shortcuts)
            .into_iter()
            .filter(|f| f.visible)
            .collect();
        let visible_cats = self.visible_rail_quick_categories();
        let visible_tags = self.visible_rail_quick_tags();
        let show_drawer_btn = self.app_settings.rail.show_all_drawer_button;
        let has_middle_content =
            !visible_cats.is_empty() || !visible_tags.is_empty() || show_drawer_btn;

        v_flex()
            .w(width)
            .flex_shrink_0()
            .h_full()
            .bg(palette.surface1)
            .border_r_1()
            .border_color(palette.border)
            .py_2p5()
            .gap_1p5()
            // 顶部：固定骨架（展开切换 + 首页）与自定义功能快捷入口
            .child(
                v_flex()
                    .px_2()
                    .gap_1()
                    .child(self.render_rail_action_button(
                        "rail-toggle-expand",
                        if expanded {
                            IconName::PanelLeftClose
                        } else {
                            IconName::PanelLeftOpen
                        },
                        "收起导航栏",
                        false,
                        RailBadge::None,
                        palette,
                        cx.listener(|view, _, _, cx| {
                            view.toggle_rail_expanded(cx);
                        }),
                    ))
                    .child(self.render_rail_action_button(
                        "rail-home-btn",
                        IconName::LayoutDashboard,
                        "首页话题流",
                        home_active,
                        RailBadge::None,
                        palette,
                        cx.listener(|view, _, _, cx| {
                            view.drawer_open = false;
                            view.select_category(None, cx);
                        }),
                    ))
                    .children(visible_features.into_iter().map(|entry| {
                        let desc = entry.descriptor;
                        let action = desc.action;
                        let (id, icon, active, badge) = match action {
                            RailFeatureAction::NewTopic => (
                                "rail-new-topic-btn",
                                Icon::new(LucideIcon::SquarePen),
                                matches!(self.active_tab, Some(WorkspaceTabKind::NewTopic)),
                                RailBadge::None,
                            ),
                            RailFeatureAction::Downloads => {
                                let n = self.active_downloads_count();
                                (
                                    "rail-downloads-btn",
                                    Icon::new(LucideIcon::Download),
                                    self.downloads_overlay.open,
                                    if n > 0 {
                                        RailBadge::Count(n)
                                    } else {
                                        RailBadge::None
                                    },
                                )
                            }
                            RailFeatureAction::Chat => (
                                "rail-chat-btn",
                                Icon::new(LucideIcon::MessagesSquare),
                                self.chat_overlay.open,
                                if self.chat_unread_total > 0 {
                                    RailBadge::Count(self.chat_unread_total)
                                } else {
                                    RailBadge::None
                                },
                            ),
                            RailFeatureAction::Bookmarks => (
                                "rail-bookmarks-btn",
                                Icon::new(LucideIcon::Bookmark),
                                self.bookmarks_panel.open,
                                RailBadge::None,
                            ),
                            RailFeatureAction::ReadLater => {
                                let n = u32::try_from(self.local_state.read_later.len())
                                    .unwrap_or(u32::MAX);
                                (
                                    "rail-read-later-btn",
                                    Icon::new(LucideIcon::Clock),
                                    self.read_later_panel.open,
                                    if n > 0 {
                                        RailBadge::Count(n)
                                    } else {
                                        RailBadge::None
                                    },
                                )
                            }
                        };
                        self.render_rail_action_button(
                            id,
                            icon,
                            desc.label,
                            active,
                            badge,
                            palette,
                            cx.listener(move |view, _, window, cx| {
                                view.trigger_rail_feature_action(action, window, cx);
                            }),
                        )
                    })),
            )
            // 仅在中部存在可见快捷内容时展示顶部分割线
            .when(has_middle_content, |rail| {
                rail.child(div().mx_3().my_1().h(px(1.)).bg(palette.border))
            })
            // 中部可滚动板块 + 快捷标签 + 全部板块与标签入口（空时仅作弹性留白）
            .child(if has_middle_content {
                let show_cat_tag_sep = !visible_cats.is_empty() && !visible_tags.is_empty();
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .overflow_hidden()
                    .child(
                        div()
                            .id("rail-shortcuts-scroll")
                            .size_full()
                            .overflow_y_scroll()
                            .track_scroll(&self.rail_cat_scroll_handle)
                            .child(
                                v_flex()
                                    .px_2()
                                    .gap_1()
                                    .children(
                                        visible_cats
                                            .iter()
                                            .map(|cat| self.render_rail_category_item(cat, palette, cx)),
                                    )
                                    .when(show_cat_tag_sep, |col| {
                                        col.child(
                                            div()
                                                .mx_2()
                                                .my_0p5()
                                                .h(px(1.))
                                                .bg(palette.border.opacity(0.65)),
                                        )
                                    })
                                    .children(visible_tags.into_iter().enumerate().map(
                                        |(idx, tag)| self.render_rail_tag_item(idx, tag, palette, cx),
                                    ))
                                    .when(show_drawer_btn, |col| {
                                        col.child(self.render_rail_action_button(
                                            "rail-open-drawer-btn",
                                            IconName::Plus,
                                            "全部板块与标签",
                                            self.drawer_open,
                                            RailBadge::None,
                                            palette,
                                            cx.listener(|view, _, _, cx| {
                                                view.toggle_drawer(cx);
                                            }),
                                        ))
                                    }),
                            ),
                    )
                    .vertical_scrollbar(&self.rail_cat_scroll_handle)
                    .into_any_element()
            } else {
                div().flex_1().min_h_0().into_any_element()
            })
            // 细分割线
            .child(
                div()
                    .mx_3()
                    .my_1()
                    .h(px(1.))
                    .bg(palette.border),
            )
            // 底部固定操作区：从上到下依次为 盾 / 通知 / 设置 / 头像（即从下到上：头像 / 设置 / 通知 / 盾）
            .child(
                v_flex()
                    .px_2()
                    .gap_1()
                    .child(self.render_rail_cf_button(
                        is_auto_verifying,
                        has_cf_alert,
                        palette,
                        cx,
                    ))
                    .child(self.render_rail_action_button(
                        "rail-notifications-btn",
                        LucideIcon::Bell,
                        "通知中心",
                        self.notifications_panel.open,
                        if self.unread_notifications_count > 0 {
                            RailBadge::Count(self.unread_notifications_count)
                        } else {
                            RailBadge::None
                        },
                        palette,
                        cx.listener(|view, _, _, cx| {
                            view.open_notifications_panel(cx);
                        }),
                    ))
                    .child(self.render_rail_action_button(
                        "rail-settings-btn",
                        IconName::Settings,
                        "设置中心",
                        matches!(self.active_tab, Some(WorkspaceTabKind::Settings)),
                        RailBadge::None,
                        palette,
                        cx.listener(|view, _, _, cx| {
                            view.open_settings_panel(cx);
                        }),
                    ))
                    .child(self.render_rail_account_button(
                        has_pending_auth_attention,
                        palette,
                        cx,
                    )),
            )
    }

    #[allow(clippy::too_many_arguments)]
    fn render_rail_action_button(
        &self,
        id: &'static str,
        icon: impl Into<Icon>,
        label: &'static str,
        active: bool,
        badge: RailBadge,
        palette: ClaudePalette,
        on_click: impl Fn(&gpui_kit::ClickEvent, &mut gpui_kit::Window, &mut gpui_kit::App) + 'static,
    ) -> AnyElement {
        let icon_el: Icon = icon.into();
        let expanded = self.rail_expanded;
        let icon_color = if active {
            palette.accent
        } else {
            palette.text_secondary
        };

        div()
            .relative()
            .w_full()
            .when(active, |wrap| {
                wrap.child(
                    div()
                        .absolute()
                        .left(px(-6.))
                        .top(px(10.))
                        .bottom(px(10.))
                        .w(px(3.))
                        .rounded_full()
                        .bg(palette.accent),
                )
            })
            .child(
                div()
                    .id(id)
                    .w_full()
                    .h(px(42.))
                    .px_2p5()
                    .rounded(px(10.))
                    .cursor_pointer()
                    .flex()
                    .items_center()
                    .when(!expanded, |btn| btn.justify_center())
                    .tooltip(build_text_tooltip(label))
                    .bg(if active {
                        palette.surface2
                    } else {
                        gpui_kit::rgba(0x00000000).into()
                    })
                    .hover(|s| s.bg(palette.surface2))
                    .on_click(on_click)
                    .child(
                        h_flex()
                            .items_center()
                            .gap_2p5()
                            .min_w_0()
                            .child(
                                div()
                                    .relative()
                                    .flex_shrink_0()
                                    .child(icon_el.size(px(20.)).text_color(icon_color))
                                    .map(|icon_wrap| match badge {
                                        RailBadge::None => icon_wrap,
                                        RailBadge::Count(n) if n > 0 => {
                                            let badge_text = if n > 99 {
                                                "99+".to_string()
                                            } else {
                                                n.to_string()
                                            };
                                            icon_wrap.child(
                                                div()
                                                    .absolute()
                                                    .top(px(-6.))
                                                    .right(px(-9.))
                                                    .min_w(px(16.))
                                                    .h(px(15.))
                                                    .px_1()
                                                    .rounded_full()
                                                    .bg(palette.accent)
                                                    .flex()
                                                    .items_center()
                                                    .justify_center()
                                                    .text_size(px(9.5))
                                                    .font_semibold()
                                                    .text_color(palette.on_accent)
                                                    .child(badge_text),
                                            )
                                        }
                                        RailBadge::Count(_) => icon_wrap,
                                    }),
                            )
                            .when(expanded, |row| {
                                row.child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .text_size(px(13.5))
                                        .truncate()
                                        .text_color(if active {
                                            palette.text_primary
                                        } else {
                                            palette.text_secondary
                                        })
                                        .when(active, |el| el.font_semibold())
                                        .child(label),
                                )
                            }),
                    ),
            )
            .into_any_element()
    }

    /// 渲染左侧过盾盾牌按钮：自动过盾阶段呈现呼吸脉冲光环与流光角标特效。
    fn render_rail_cf_button(
        &self,
        is_auto_verifying: bool,
        has_cf_alert: bool,
        palette: ClaudePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let expanded = self.rail_expanded;
        let phase_step = (self.cf_anim_phase % 16) as i32;
        let pulse = 1.0_f32 - ((phase_step - 8).abs() as f32 / 8.0);
        let ring_alpha = 0.14 + pulse * 0.34;
        let outer_alpha = 0.25 + pulse * 0.65;

        let icon_el = Icon::new(if has_cf_alert && !is_auto_verifying {
            LucideIcon::ShieldAlert
        } else if is_auto_verifying {
            LucideIcon::ShieldCheck
        } else {
            LucideIcon::Shield
        });
        let icon_color = if is_auto_verifying {
            palette.accent
        } else if has_cf_alert {
            palette.warning
        } else {
            palette.text_secondary
        };
        let label = if is_auto_verifying {
            "自动过盾中..."
        } else if has_cf_alert {
            "需手动过盾"
        } else {
            "过 CF 盾验证"
        };

        div()
            .relative()
            .w_full()
            .when(is_auto_verifying || has_cf_alert, |wrap| {
                wrap.child(
                    div()
                        .absolute()
                        .left(px(-6.))
                        .top(px(10.))
                        .bottom(px(10.))
                        .w(px(3.))
                        .rounded_full()
                        .bg(if is_auto_verifying {
                            palette.accent.opacity(outer_alpha)
                        } else {
                            palette.warning
                        }),
                )
            })
            .child(
                div()
                    .id("rail-cf-btn")
                    .w_full()
                    .h(px(42.))
                    .px_2p5()
                    .rounded(px(10.))
                    .cursor_pointer()
                    .flex()
                    .items_center()
                    .when(!expanded, |btn| btn.justify_center())
                    .tooltip(build_text_tooltip(label))
                    .bg(if is_auto_verifying {
                        palette.accent.opacity(ring_alpha)
                    } else if has_cf_alert {
                        palette.warning.opacity(0.14)
                    } else {
                        rgba(0x00000000).into()
                    })
                    .when(is_auto_verifying, |btn| {
                        btn.border_1().border_color(palette.accent.opacity(outer_alpha))
                    })
                    .hover(|s| s.bg(palette.surface2))
                    .on_click(cx.listener(|view, _, _, cx| {
                        view.trigger_cf_shield_click(cx);
                    }))
                    .child(
                        h_flex()
                            .items_center()
                            .gap_2p5()
                            .min_w_0()
                            .child(
                                div()
                                    .relative()
                                    .flex_shrink_0()
                                    .child(icon_el.size(px(20.)).text_color(icon_color))
                                    .when(is_auto_verifying, |wrap| {
                                        wrap.child(
                                            div()
                                                .absolute()
                                                .top(px(-3.))
                                                .right(px(-3.))
                                                .w(px(8.))
                                                .h(px(8.))
                                                .rounded_full()
                                                .bg(palette.accent.opacity(outer_alpha)),
                                        )
                                    })
                                    .when(has_cf_alert && !is_auto_verifying, |wrap| {
                                        wrap.child(
                                            div()
                                                .absolute()
                                                .top(px(-2.))
                                                .right(px(-3.))
                                                .w(px(7.))
                                                .h(px(7.))
                                                .rounded_full()
                                                .bg(palette.warning),
                                        )
                                    }),
                            )
                            .when(expanded, |row| {
                                row.child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .text_size(px(13.5))
                                        .truncate()
                                        .text_color(if is_auto_verifying {
                                            palette.accent
                                        } else if has_cf_alert {
                                            palette.warning
                                        } else {
                                            palette.text_secondary
                                        })
                                        .when(is_auto_verifying || has_cf_alert, |el| el.font_semibold())
                                        .child(label),
                                )
                            }),
                    ),
            )
            .into_any_element()
    }

    fn render_rail_category_item(
        &self,
        cat: &linuxdo_discourse::SiteCategory,
        palette: ClaudePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let cat_id = cat.id;
        let expanded = self.rail_expanded;
        let active = self.selected_category_id == Some(cat_id);
        let dot_color = resolve_category_color(&cat.color, palette.dark);

        div()
            .relative()
            .w_full()
            .when(active, |wrap| {
                wrap.child(
                    div()
                        .absolute()
                        .left(px(-6.))
                        .top(px(10.))
                        .bottom(px(10.))
                        .w(px(3.))
                        .rounded_full()
                        .bg(palette.accent),
                )
            })
            .child(
                div()
                    .id(("rail-cat", cat_id as usize))
                    .w_full()
                    .h(px(if expanded { 40. } else { 44. }))
                    .px_2p5()
                    .rounded(px(10.))
                    .cursor_pointer()
                    .flex()
                    .items_center()
                    .when(!expanded, |btn| btn.justify_center())
                    .bg(if active {
                        palette.surface2
                    } else {
                        rgba(0x00000000).into()
                    })
                    .hover(|s| s.bg(palette.surface2))
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(move |view, ev: &MouseDownEvent, _, cx| {
                            cx.stop_propagation();
                            view.open_rail_cat_context_menu(cat_id, ev.position, cx);
                        }),
                    )
                    .on_click(cx.listener(move |view, _, _, cx| {
                        view.drawer_open = false;
                        view.rail_cat_context_menu = None;
                        view.select_category(Some(cat_id), cx);
                    }))
                    .child(if expanded {
                        h_flex()
                            .items_center()
                            .gap_2p5()
                            .min_w_0()
                            .w_full()
                            .child(
                                div()
                                    .w(px(20.))
                                    .h(px(20.))
                                    .flex_shrink_0()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .child(render_category_icon(cat, dot_color, px(18.))),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_size(px(13.5))
                                    .truncate()
                                    .text_color(if active {
                                        palette.text_primary
                                    } else {
                                        palette.text_secondary
                                    })
                                    .when(active, |el| el.font_semibold())
                                    .child(cat.name.clone()),
                            )
                            .child(
                                div()
                                    .id(("rail-cat-remove", cat_id as usize))
                                    .p(px(2.))
                                    .rounded(px(4.))
                                    .text_color(palette.text_muted)
                                    .hover(|s| s.bg(palette.surface3).text_color(palette.text_primary))
                                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                        cx.stop_propagation();
                                    })
                                    .on_click(cx.listener(move |view, _, _, cx| {
                                        cx.stop_propagation();
                                        view.toggle_pin_quick_category(cat_id, cx);
                                    }))
                                    .child(Icon::new(IconName::Close).size(px(11.))),
                            )
                            .into_any_element()
                    } else {
                        div()
                            .w(px(34.))
                            .h(px(34.))
                            .rounded(px(10.))
                            .bg(dot_color.opacity(if active { 0.24 } else { 0.12 }))
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(render_category_icon(cat, dot_color, px(20.)))
                            .into_any_element()
                    }),
            )
            .into_any_element()
    }

    fn render_rail_tag_item(
        &self,
        idx: usize,
        tag: String,
        palette: ClaudePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let expanded = self.rail_expanded;
        let resolved = self.resolve_quick_tag(&tag);
        let active = self
            .selected_tag
            .as_ref()
            .is_some_and(|sel| sel.matches_tag(&resolved));
        let display = resolved.display_name().to_string();
        let tag_for_ctx = tag.clone();
        let tag_for_click = resolved;
        let tag_for_remove = tag.clone();
        let tag_tooltip = format!("#{display}");

        div()
            .relative()
            .w_full()
            .when(active, |wrap| {
                wrap.child(
                    div()
                        .absolute()
                        .left(px(-6.))
                        .top(px(10.))
                        .bottom(px(10.))
                        .w(px(3.))
                        .rounded_full()
                        .bg(palette.accent),
                )
            })
            .child(
                div()
                    .id(("rail-tag", idx))
                    .w_full()
                    .h(px(if expanded { 40. } else { 44. }))
                    .px_2p5()
                    .rounded(px(10.))
                    .cursor_pointer()
                    .flex()
                    .items_center()
                    .when(!expanded, |btn| btn.justify_center())
                    .tooltip(build_text_tooltip(tag_tooltip.clone()))
                    .bg(if active {
                        palette.surface2
                    } else {
                        rgba(0x00000000).into()
                    })
                    .hover(|s| s.bg(palette.surface2))
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(move |view, ev: &MouseDownEvent, _, cx| {
                            cx.stop_propagation();
                            view.open_rail_tag_context_menu(tag_for_ctx.clone(), ev.position, cx);
                        }),
                    )
                    .on_click(cx.listener(move |view, _, _, cx| {
                        view.drawer_open = false;
                        view.rail_tag_context_menu = None;
                        view.toggle_tag_item(tag_for_click.clone(), cx);
                    }))
                    .child(if expanded {
                        h_flex()
                            .items_center()
                            .gap_2p5()
                            .min_w_0()
                            .w_full()
                            .child(render_tag_initial_badge(
                                &display,
                                px(20.),
                                px(6.),
                                px(11.5),
                                active,
                                &palette,
                            ))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_size(px(13.5))
                                    .truncate()
                                    .text_color(if active {
                                        palette.text_primary
                                    } else {
                                        palette.text_secondary
                                    })
                                    .when(active, |el| el.font_semibold())
                                    .child(tag_tooltip),
                            )
                            .child(
                                div()
                                    .id(("rail-tag-remove", idx))
                                    .p(px(2.))
                                    .rounded(px(4.))
                                    .text_color(palette.text_muted)
                                    .hover(|s| s.bg(palette.surface3).text_color(palette.text_primary))
                                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                        cx.stop_propagation();
                                    })
                                    .on_click(cx.listener(move |view, _, _, cx| {
                                        cx.stop_propagation();
                                        view.toggle_pin_quick_tag(&tag_for_remove, cx);
                                    }))
                                    .child(Icon::new(IconName::Close).size(px(11.))),
                            )
                            .into_any_element()
                    } else {
                        render_tag_initial_badge(
                            &display,
                            px(34.),
                            px(10.),
                            px(15.),
                            active,
                            &palette,
                        )
                    }),
            )
            .into_any_element()
    }

    fn render_rail_account_button(
        &self,
        attention: bool,
        palette: ClaudePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let expanded = self.rail_expanded;
        let open = matches!(self.active_tab, Some(WorkspaceTabKind::Profile(None)));

        div()
            .id("rail-account-btn")
            .w_full()
            .h(px(46.))
            .px_2p5()
            .rounded(px(10.))
            .cursor_pointer()
            .flex()
            .items_center()
            .when(!expanded, |btn| btn.justify_center())
            .bg(if open {
                palette.accent_soft
            } else {
                gpui_kit::rgba(0x00000000).into()
            })
            .hover(|s| s.bg(palette.surface2))
            .on_click(cx.listener(|view, _, _, cx| {
                view.open_profile_panel(None, cx);
            }))
            .child(match &self.current_user {
                Some(user) => {
                    let avatar_url = self.resolve_current_user_avatar_url(user, 96);
                    let display_name = user
                        .name
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .unwrap_or(&user.username);

                    h_flex()
                        .items_center()
                        .gap_2p5()
                        .min_w_0()
                        .child(render_round_avatar(
                            avatar_url.as_deref(),
                            display_name,
                            px(32.),
                            &palette,
                            Some(palette.accent.opacity(0.65)),
                            false,
                        ))
                        .when(expanded, |row| {
                            row.child(
                                v_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .child(
                                        div()
                                            .text_size(px(13.5))
                                            .font_semibold()
                                            .truncate()
                                            .text_color(palette.text_primary)
                                            .child(display_name.to_string()),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(12.5))
                                            .text_color(palette.text_muted)
                                            .child(format!("TL{}", user.trust_level)),
                                    ),
                            )
                        })
                        .into_any_element()
                }
                None => h_flex()
                    .items_center()
                    .gap_2p5()
                    .min_w_0()
                    .child(
                        div()
                            .relative()
                            .w(px(32.))
                            .h(px(32.))
                            .flex_shrink_0()
                            .rounded_full()
                            .bg(palette.accent_soft)
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(
                                Icon::new(IconName::User)
                                    .size(px(17.))
                                    .text_color(palette.accent),
                            )
                            .when(attention, |w| {
                                w.child(
                                    div()
                                        .absolute()
                                        .top(px(0.))
                                        .right(px(0.))
                                        .w(px(8.))
                                        .h(px(8.))
                                        .rounded_full()
                                        .bg(palette.warning),
                                )
                            }),
                    )
                    .when(expanded, |row| {
                        row.child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_size(px(13.5))
                                .font_semibold()
                                .truncate()
                                .text_color(palette.accent)
                                .child("登录 / 授权"),
                        )
                    })
                    .into_any_element(),
            })
            .into_any_element()
    }
}
