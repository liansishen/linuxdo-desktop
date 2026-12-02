//! 最左侧固定/可展开 `NavigationRail`（对齐 CFluxDo `AdaptiveNavigationRail`）。

use gpui_kit::{
    AnyElement, Context, InteractiveElement as _, IntoElement, MouseButton, MouseDownEvent,
    ParentElement as _, StatefulInteractiveElement as _, Styled,
    assets::IconName as LucideIcon,
    component::{Icon, IconName, StyledExt as _, h_flex, scroll::ScrollableElement as _, v_flex},
    div, prelude::FluentBuilder as _, px, rgba,
};

use super::components::{build_text_tooltip, render_category_icon, render_round_avatar};
use crate::{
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
            self.oauth_waiting || self.pending_oauth_otp.is_some();

        v_flex()
            .w(width)
            .flex_shrink_0()
            .h_full()
            .bg(palette.surface1)
            .border_r_1()
            .border_color(palette.border)
            .py_2p5()
            .gap_1p5()
            // 顶部：宽窄切换 + 首页入口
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
                    .child(
                        div()
                            .id("rail-site-switch-btn")
                            .w_full()
                            .h(px(36.))
                            .px_2p5()
                            .rounded(px(9.))
                            .cursor_pointer()
                            .flex()
                            .items_center()
                            .when(!expanded, |btn| btn.justify_center())
                            .when(expanded, |btn| btn.justify_between())
                            .gap_2()
                            .bg(if self.site_menu_open {
                                palette.accent_soft
                            } else {
                                palette.background
                            })
                            .border_1()
                            .border_color(if self.site_menu_open {
                                palette.accent.opacity(0.6)
                            } else {
                                palette.border.opacity(0.75)
                            })
                            .hover(|s| s.border_color(palette.accent))
                            .tooltip(build_text_tooltip(if self.active_site.is_linux_do() {
                                "当前站点：LINUX DO (linux.do)，点击切换站点"
                            } else {
                                "当前站点：IDC Flare (idcflare.com)，点击切换站点"
                            }))
                            .on_click(cx.listener(|view, _, _, cx| {
                                let next = !view.site_menu_open;
                                view.close_floating_overlays_only();
                                view.site_menu_open = next;
                                cx.notify();
                            }))
                            .child(
                                h_flex()
                                    .items_center()
                                    .gap_2()
                                    .min_w_0()
                                    .child(
                                        div()
                                            .px_1p5()
                                            .py(px(2.))
                                            .rounded(px(5.))
                                            .bg(palette.accent_soft)
                                            .text_size(px(11.))
                                            .font_bold()
                                            .text_color(palette.accent)
                                            .child(self.active_site.short_badge()),
                                    )
                                    .when(expanded, |row| {
                                        row.child(
                                            div()
                                                .flex_1()
                                                .min_w_0()
                                                .truncate()
                                                .text_size(px(12.5))
                                                .font_semibold()
                                                .text_color(palette.text_primary)
                                                .child(self.active_site.display_name()),
                                        )
                                    }),
                            )
                            .when(expanded, |btn| {
                                btn.child(
                                    Icon::new(IconName::ChevronDown)
                                        .size(px(12.))
                                        .text_color(palette.text_muted),
                                )
                            }),
                    )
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
                    .child(self.render_rail_action_button(
                        "rail-new-topic-btn",
                        LucideIcon::SquarePen,
                        "发布新帖",
                        self.composer.is_some(),
                        RailBadge::None,
                        palette,
                        cx.listener(|view, _, window, cx| {
                            view.open_new_topic_composer(window, cx);
                        }),
                    ))
                    .child(self.render_rail_action_button(
                        "rail-downloads-btn",
                        LucideIcon::Download,
                        "下载管理",
                        self.downloads_overlay.open,
                        {
                            let n = self.active_downloads_count();
                            if n > 0 {
                                RailBadge::Count(n)
                            } else {
                                RailBadge::None
                            }
                        },
                        palette,
                        cx.listener(|view, _, _, cx| {
                            view.open_downloads_overlay(cx);
                        }),
                    ))
                    .child(self.render_rail_action_button(
                        "rail-chat-btn",
                        LucideIcon::MessagesSquare,
                        "聊天室",
                        self.chat_overlay.open,
                        if self.chat_unread_total > 0 {
                            RailBadge::Count(self.chat_unread_total)
                        } else {
                            RailBadge::None
                        },
                        palette,
                        cx.listener(|view, _, window, cx| {
                            view.open_chat_panel(window, cx);
                        }),
                    )),
            )
            // 细分割线
            .child(
                div()
                    .mx_3()
                    .my_1()
                    .h(px(1.))
                    .bg(palette.border),
            )
            // 中部可滚动分类快捷入口 + 全部分类按钮
            .child(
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
                                        self.top_level_quick_categories
                                            .iter()
                                            .map(|cat| self.render_rail_category_item(cat, palette, cx)),
                                    )
                                    .child(self.render_rail_action_button(
                                        "rail-open-drawer-btn",
                                        IconName::Plus,
                                        "全部板块与标签",
                                        self.drawer_open,
                                        RailBadge::None,
                                        palette,
                                        cx.listener(|view, _, _, cx| {
                                            view.toggle_drawer(cx);
                                        }),
                                    )),
                            ),
                    )
                    .vertical_scrollbar(&self.rail_cat_scroll_handle),
            )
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
                    let avatar_url = linuxdo_discourse::resolve_avatar_url(
                        &user.avatar_template,
                        self.site_origin(),
                        96,
                    );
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
