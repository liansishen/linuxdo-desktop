//! 按需浮层组件：分类/标签侧滑抽屉、频道下拉浮层、登录/账户卡片与右下角轻量 Toast。

use gpui_kit::{
    AnyElement, Context, InteractiveElement as _, IntoElement, MouseButton, ParentElement as _,
    StatefulInteractiveElement as _, Styled, div, prelude::FluentBuilder as _, px, rgba,
    component::{
        Disableable as _, Icon, IconName, Sizable as _, StyledExt as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        scroll::ScrollableElement as _,
        v_flex,
    },
};
use linuxdo_auth_webview::AuthMode;
use linuxdo_discourse::TopicFeedFilter;

use super::components::{render_category_mark_or_square, render_round_avatar};
use crate::{
    theme::{ClaudePalette, resolve_category_color},
    workspace::{OrderedCategory, SITE_ORIGIN, WorkspaceView},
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

        if self.account_panel_open {
            layers.push(self.render_account_panel_overlay(&palette, cx));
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

        if let Some(profile) = self.render_profile_overlay(&palette, cx) {
            layers.push(profile);
        }

        if let Some(settings) = self.render_settings_overlay(&palette, cx) {
            layers.push(settings);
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
                    .w(px(304.))
                    .bg(palette.surface1)
                    .border_r_1()
                    .border_color(palette.border_strong)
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
            .into_any_element()
    }

    fn render_account_panel_overlay(
        &self,
        palette: &ClaudePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let left_offset = self.rail_width() + px(10.);

        div()
            .id("account-backdrop")
            .absolute()
            .inset_0()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|view, _, _, cx| {
                    view.account_panel_open = false;
                    cx.notify();
                }),
            )
            .child(
                v_flex()
                    .id("account-popover-card")
                    .absolute()
                    .left(left_offset)
                    .bottom(px(14.))
                    .w(px(336.))
                    .p_4()
                    .gap_3()
                    .rounded(px(12.))
                    .bg(palette.surface1)
                    .border_1()
                    .border_color(palette.border_strong)
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .map(|card| match &self.current_user {
                        Some(user) => {
                            let avatar_url = linuxdo_discourse::resolve_avatar_url(
                                &user.avatar_template,
                                SITE_ORIGIN,
                                96,
                            );
                            let display_name = user
                                .name
                                .as_deref()
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                                .unwrap_or(&user.username);

                            card.child(
                                h_flex()
                                    .items_center()
                                    .gap_3()
                                    .pb_2p5()
                                    .border_b_1()
                                    .border_color(palette.border)
                                    .child(render_round_avatar(
                                        avatar_url.as_deref(),
                                        display_name,
                                        px(42.),
                                        palette,
                                        Some(palette.accent.opacity(0.55)),
                                        false,
                                    ))
                                    .child(
                                        v_flex()
                                            .flex_1()
                                            .min_w_0()
                                            .gap_0p5()
                                            .child(
                                                div()
                                                    .text_size(px(15.))
                                                    .font_semibold()
                                                    .truncate()
                                                    .text_color(palette.text_primary)
                                                    .child(display_name.to_string()),
                                            )
                                            .child(
                                                div()
                                                    .text_size(px(13.))
                                                    .text_color(palette.text_muted)
                                                    .child(format!(
                                                        "@{} · 信任等级 TL{}",
                                                        user.username, user.trust_level
                                                    )),
                                            ),
                                    ),
                            )
                            .child(
                                Button::new("acc-reauth-browser-btn")
                                    .ghost()
                                    .small()
                                    .disabled(self.oauth_waiting || self.auth_in_flight)
                                    .icon(IconName::ExternalLink)
                                    .label("使用系统浏览器 OAuth 重新授权")
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        view.start_browser_oauth(cx);
                                    })),
                            )
                            .child(
                                Button::new("acc-switch-webview-btn")
                                    .ghost()
                                    .small()
                                    .disabled(self.auth_in_flight)
                                    .icon(IconName::CircleUser)
                                    .label("打开 WebView2 切换账号")
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        view.account_panel_open = false;
                                        view.start_webview_auth(AuthMode::Login, cx);
                                    })),
                            )
                            .child(
                                Button::new("acc-cf-btn")
                                    .ghost()
                                    .small()
                                    .disabled(self.auth_in_flight)
                                    .icon(IconName::Globe)
                                    .label("手动打开 WebView2 过 CF 盾")
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        view.account_panel_open = false;
                                        view.start_webview_auth(
                                            AuthMode::CfChallenge {
                                                target_url: format!("{SITE_ORIGIN}/challenge"),
                                            },
                                            cx,
                                        );
                                    })),
                            )
                            .child(
                                div()
                                    .pt_1p5()
                                    .border_t_1()
                                    .border_color(palette.border)
                                    .child(
                                        Button::new("acc-logout-btn")
                                            .ghost()
                                            .small()
                                            .icon(IconName::Delete)
                                            .label("退出登录（清除系统凭据）")
                                            .on_click(cx.listener(|view, _, _, cx| {
                                                view.account_panel_open = false;
                                                view.logout(cx);
                                            })),
                                    ),
                            )
                        }
                        None => card
                            .child(
                                v_flex()
                                    .gap_1()
                                    .child(
                                        div()
                                            .text_size(px(15.))
                                            .font_semibold()
                                            .text_color(palette.text_primary)
                                            .child("登录 Linux.do 账号"),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(13.))
                                            .text_color(palette.text_secondary)
                                            .child("推荐通过系统默认浏览器授权，可直接复用已有登录态或 Google / GitHub / Passkey OAuth。"),
                                    ),
                            )
                            .child(
                                Button::new("login-browser-oauth-btn")
                                    .primary()
                                    .small()
                                    .disabled(self.auth_in_flight)
                                    .icon(IconName::ExternalLink)
                                    .label(if self.oauth_waiting {
                                        "等待浏览器回调（点此重开）"
                                    } else {
                                        "系统浏览器 OAuth 一键授权（推荐）"
                                    })
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        view.start_browser_oauth(cx);
                                    })),
                            )
                            .when(self.oauth_waiting, |c| {
                                c.child(
                                    h_flex()
                                        .p_2p5()
                                        .rounded(px(8.))
                                        .bg(palette.accent_soft)
                                        .items_center()
                                        .justify_between()
                                        .gap_2()
                                        .child(
                                            div()
                                                .text_size(px(13.))
                                                .text_color(palette.text_primary)
                                                .child("请在浏览器中点击「授权」完成回调"),
                                        )
                                        .child(
                                            Button::new("cancel-oauth-wait-btn")
                                                .ghost()
                                                .small()
                                                .label("取消等待")
                                                .on_click(cx.listener(|view, _, _, cx| {
                                                    view.cancel_browser_oauth(cx);
                                                })),
                                        ),
                                )
                            })
                            .when(self.pending_oauth_otp.is_some(), |c| {
                                c.child(
                                    v_flex()
                                        .p_2p5()
                                        .gap_2()
                                        .rounded(px(8.))
                                        .bg(palette.warning.opacity(0.14))
                                        .border_1()
                                        .border_color(palette.warning.opacity(0.4))
                                        .child(
                                            div()
                                                .text_size(px(13.))
                                                .text_color(palette.text_primary)
                                                .child("已取得授权一次性口令，过盾后可直接续兑登录会话。"),
                                        )
                                        .child(
                                            h_flex()
                                                .gap_1p5()
                                                .child(
                                                    Button::new("retry-otp-redeem-btn")
                                                        .primary()
                                                        .small()
                                                        .label("继续完成登录")
                                                        .on_click(cx.listener(|view, _, _, cx| {
                                                            view.retry_pending_oauth_otp(cx);
                                                        })),
                                                )
                                                .child(
                                                    Button::new("otp-cf-help-btn")
                                                        .ghost()
                                                        .small()
                                                        .label("先过 CF 盾")
                                                        .on_click(cx.listener(|view, _, _, cx| {
                                                            view.account_panel_open = false;
                                                            view.start_webview_auth(
                                                                AuthMode::CfChallenge {
                                                                    target_url: format!(
                                                                        "{SITE_ORIGIN}/challenge"
                                                                    ),
                                                                },
                                                                cx,
                                                            );
                                                        })),
                                                ),
                                        ),
                                )
                            })
                            .child(
                                Button::new("login-webview-fallback-btn")
                                    .ghost()
                                    .small()
                                    .disabled(self.auth_in_flight)
                                    .icon(IconName::User)
                                    .label(if self.auth_in_flight {
                                        "WebView2 认证窗口运行中..."
                                    } else {
                                        "WebView2 网页弹窗登录（备用）"
                                    })
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        view.account_panel_open = false;
                                        view.start_webview_auth(AuthMode::Login, cx);
                                    })),
                            ),
                    }),
            )
            .into_any_element()
    }

    fn render_floating_toast(
        &self,
        palette: &ClaudePalette,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let (is_error, message) = if let Some(err) = &self.error_banner {
            (true, err.clone())
        } else if let Some(notice) = &self.status_notice {
            (false, notice.clone())
        } else {
            return None;
        };

        let show_quick_cf = is_error && self.cf_challenge_url.is_some();

        Some(
            h_flex()
                .id("floating-toast-card")
                .absolute()
                .right(px(20.))
                .bottom(px(20.))
                .max_w(px(440.))
                .px_3()
                .py_2()
                .gap_2p5()
                .items_center()
                .rounded(px(10.))
                .bg(palette.surface1)
                .border_1()
                .border_color(if is_error {
                    palette.error.opacity(0.55)
                } else {
                    palette.border_strong
                })
                .child(
                    Icon::new(if is_error {
                        IconName::CircleAlert
                    } else {
                        IconName::Info
                    })
                    .size(px(16.))
                    .text_color(if is_error {
                        palette.error
                    } else {
                        palette.accent
                    }),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(px(13.5))
                        .text_color(palette.text_primary)
                        .child(message),
                )
                .when(show_quick_cf, |toast| {
                    toast.child(
                        Button::new("toast-cf-btn")
                            .primary()
                            .small()
                            .disabled(self.auth_in_flight)
                            .label("立即过盾")
                            .on_click(cx.listener(|view, _, _, cx| {
                                view.start_webview_auth(
                                    AuthMode::CfChallenge {
                                        target_url: format!("{SITE_ORIGIN}/challenge"),
                                    },
                                    cx,
                                );
                            })),
                    )
                })
                .child(
                    Button::new("toast-close-btn")
                        .ghost()
                        .small()
                        .icon(IconName::Close)
                        .on_click(cx.listener(move |view, _, _, cx| {
                            view.clear_toast(is_error, cx);
                        })),
                )
                .into_any_element(),
        )
    }
}
