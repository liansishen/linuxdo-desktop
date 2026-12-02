//! 统一个人中心与账号工作台标签页：合并账号登录、多账号快切、资料看板、7 个内容页签与私信。

use gpui_kit::{
    AnyElement, Context, InteractiveElement as _, IntoElement, ParentElement as _,
    StatefulInteractiveElement as _, Styled,
    assets::IconName as LucideIcon,
    component::{
        Disableable as _, Icon, IconName, Sizable as _, StyledExt as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        input::{Input, Textarea},
        v_flex,
    },
    div, prelude::FluentBuilder as _, px,
};
use linuxdo_auth_webview::AuthMode;
use linuxdo_core::time::format_relative_cn;
use linuxdo_discourse::{TopicListItem, resolve_avatar_url};

use super::components::{format_compact_count, render_round_avatar};
use crate::{
    theme::{ClaudePalette, resolve_category_color},
    workspace::{ProfileTab, SITE_ORIGIN, WorkspaceView},
};

impl WorkspaceView {
    /// 渲染右侧工作区内的个人中心 / 登录工作台 / 他人主页标签页视图。
    pub(crate) fn render_profile_tab_view(
        &self,
        target_username: Option<&str>,
        palette: &ClaudePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let viewing_self_tab = target_username.is_none();

        if viewing_self_tab && self.current_user.is_none() {
            return self.render_guest_account_tab(palette, cx);
        }

        let st = &self.profile_panel;
        let is_self = viewing_self_tab
            || self
                .current_user
                .as_ref()
                .is_some_and(|u| u.username.eq_ignore_ascii_case(&st.target_username));

        let active_uname = target_username
            .map(str::to_string)
            .or_else(|| self.current_user.as_ref().map(|u| u.username.clone()))
            .unwrap_or_else(|| st.target_username.clone());

        let display_name = st
            .profile
            .as_ref()
            .and_then(|p| p.name.as_deref())
            .filter(|n| !n.trim().is_empty())
            .map(str::to_string)
            .or_else(|| {
                if is_self {
                    self.current_user
                        .as_ref()
                        .and_then(|u| u.name.clone())
                        .filter(|n| !n.trim().is_empty())
                } else {
                    None
                }
            })
            .unwrap_or_else(|| active_uname.clone());

        let avatar_url = st
            .profile
            .as_ref()
            .and_then(|p| p.avatar_url.clone())
            .or_else(|| {
                if is_self {
                    self.current_user
                        .as_ref()
                        .and_then(|u| resolve_avatar_url(&u.avatar_template, SITE_ORIGIN, 96))
                } else {
                    None
                }
            });

        let trust_level = st
            .profile
            .as_ref()
            .map(|p| p.trust_level)
            .or_else(|| {
                if is_self {
                    self.current_user.as_ref().map(|u| u.trust_level)
                } else {
                    None
                }
            });

        let tabs: Vec<(ProfileTab, &'static str)> = if is_self {
            vec![
                (ProfileTab::CreatedTopics, "发帖记录"),
                (ProfileTab::Bookmarks, "我的书签"),
                (ProfileTab::PmInbox, "私信收件箱"),
                (ProfileTab::PmSent, "已发私信"),
                (ProfileTab::CloudHistory, "云端已读"),
                (ProfileTab::ReadLater, "稍后阅读"),
                (ProfileTab::LocalHistory, "本地历史"),
            ]
        } else {
            vec![
                (ProfileTab::CreatedTopics, "TA 的发布"),
                (ProfileTab::Bookmarks, "TA 的公开书签"),
            ]
        };

        div()
            .id("profile-tab-root")
            .flex_1()
            .size_full()
            .min_h_0()
            .bg(palette.background)
            .overflow_y_scroll()
            .child(
                v_flex()
                    .w_full()
                    .max_w(px(900.))
                    .mx_auto()
                    .p_6()
                    .gap_4()
                    // 1. 资料头卡与快捷账户管理
                    .child(
                        v_flex()
                            .p_5()
                            .gap_4()
                            .rounded(px(14.))
                            .bg(palette.surface1)
                            .border_1()
                            .border_color(palette.border.opacity(0.8))
                            .child(
                                h_flex()
                                    .items_start()
                                    .justify_between()
                                    .gap_4()
                                    .flex_wrap()
                                    .child(
                                        h_flex()
                                            .items_center()
                                            .gap_3p5()
                                            .min_w_0()
                                            .flex_1()
                                            .child(render_round_avatar(
                                                avatar_url.as_deref(),
                                                &display_name,
                                                px(62.),
                                                palette,
                                                Some(palette.accent.opacity(0.65)),
                                                false,
                                            ))
                                            .child(
                                                v_flex()
                                                    .min_w_0()
                                                    .flex_1()
                                                    .gap_1()
                                                    .child(
                                                        h_flex()
                                                            .items_center()
                                                            .gap_2()
                                                            .flex_wrap()
                                                            .child(
                                                                div()
                                                                    .text_size(px(19.))
                                                                    .font_bold()
                                                                    .text_color(palette.text_primary)
                                                                    .child(display_name),
                                                            )
                                                            .when_some(trust_level, |row, tl| {
                                                                row.child(
                                                                    div()
                                                                        .px_2()
                                                                        .py(px(2.))
                                                                        .rounded_full()
                                                                        .bg(palette.accent_soft)
                                                                        .text_size(px(12.))
                                                                        .font_semibold()
                                                                        .text_color(palette.accent)
                                                                        .child(format!("TL{tl}")),
                                                                )
                                                            }),
                                                    )
                                                    .child(
                                                        div()
                                                            .text_size(px(13.))
                                                            .text_color(palette.text_muted)
                                                            .child(format!("@{active_uname}")),
                                                    )
                                                    .when_some(
                                                        st.profile
                                                            .as_ref()
                                                            .and_then(|p| p.bio_excerpt.as_ref()),
                                                        |col, bio| {
                                                            col.child(
                                                                div()
                                                                    .text_size(px(13.5))
                                                                    .text_color(
                                                                        palette.text_secondary,
                                                                    )
                                                                    .child(bio.clone()),
                                                            )
                                                        },
                                                    ),
                                            ),
                                    )
                                    .child(
                                        h_flex()
                                            .items_center()
                                            .gap_1p5()
                                            .flex_wrap()
                                            .flex_shrink_0()
                                            .child(
                                                Button::new("profile-new-pm-btn")
                                                    .primary()
                                                    .small()
                                                    .icon(LucideIcon::MessageSquare)
                                                    .label(if is_self { "发私信" } else { "联系 TA" })
                                                    .on_click(cx.listener(|view, _, window, cx| {
                                                        view.toggle_pm_composer(window, cx);
                                                    })),
                                            )
                                            .when(is_self, |row| {
                                                row.child(
                                                    Button::new("profile-oauth-reauth-btn")
                                                        .ghost()
                                                        .small()
                                                        .disabled(
                                                            self.oauth_waiting
                                                                || self.auth_in_flight,
                                                        )
                                                        .icon(IconName::ExternalLink)
                                                        .label("OAuth 续授")
                                                        .on_click(cx.listener(|view, _, _, cx| {
                                                            view.start_browser_oauth(cx);
                                                        })),
                                                )
                                                .child(
                                                    Button::new("profile-webview-switch-btn")
                                                        .ghost()
                                                        .small()
                                                        .disabled(self.auth_in_flight)
                                                        .icon(IconName::CircleUser)
                                                        .label("WebView2 切号")
                                                        .on_click(cx.listener(|view, _, _, cx| {
                                                            view.start_webview_auth(
                                                                AuthMode::Login,
                                                                cx,
                                                            );
                                                        })),
                                                )
                                                .child(
                                                    Button::new("profile-cf-shield-btn")
                                                        .ghost()
                                                        .small()
                                                        .disabled(self.auth_in_flight)
                                                        .icon(LucideIcon::Shield)
                                                        .label("过 CF 盾")
                                                        .on_click(cx.listener(|view, _, _, cx| {
                                                            view.start_webview_auth(
                                                                AuthMode::CfChallenge {
                                                                    target_url: format!(
                                                                        "{SITE_ORIGIN}/challenge"
                                                                    ),
                                                                },
                                                                cx,
                                                            );
                                                        })),
                                                )
                                                .child(
                                                    Button::new("profile-logout-btn")
                                                        .ghost()
                                                        .small()
                                                        .icon(IconName::Delete)
                                                        .label("退出登录")
                                                        .on_click(cx.listener(|view, _, _, cx| {
                                                            view.logout(cx);
                                                        })),
                                                )
                                            }),
                                    ),
                            )
                            // 多账号一键快速切换条（仅查看自己且存在归档账号时出现）
                            .when(is_self && !self.local_state.accounts.is_empty(), |col| {
                                col.child(
                                    v_flex()
                                        .pt_3()
                                        .gap_2()
                                        .border_t_1()
                                        .border_color(palette.border.opacity(0.65))
                                        .child(
                                            div()
                                                .text_size(px(12.5))
                                                .font_semibold()
                                                .text_color(palette.text_secondary)
                                                .child("已保存多账号快捷切换"),
                                        )
                                        .child(self.render_saved_accounts_row(palette, cx)),
                                )
                            })
                            .when_some(st.summary.as_ref(), |col, sum| {
                                let read_hours = sum.time_read_secs / 3600;
                                let tl_str = trust_level
                                    .map(|tl| format!("TL{tl}"))
                                    .unwrap_or_else(|| "—".to_string());
                                let stats = [
                                    ("主题 / 回帖", format!("{} / {}", sum.topic_count, sum.post_count)),
                                    ("已读帖子", format_compact_count(sum.posts_read_count)),
                                    ("累计获赞", format_compact_count(sum.likes_received)),
                                    ("活跃天数", format!("{} 天", sum.days_visited)),
                                    ("阅读时长", format!("{read_hours} 小时")),
                                    ("信任等级", tl_str),
                                ];
                                col.child(
                                    h_flex()
                                        .gap_2()
                                        .flex_wrap()
                                        .children(stats.into_iter().map(|(label, val)| {
                                            v_flex()
                                                .flex_1()
                                                .min_w(px(120.))
                                                .px_3()
                                                .py_2()
                                                .rounded(px(9.))
                                                .bg(palette.background)
                                                .border_1()
                                                .border_color(palette.border.opacity(0.65))
                                                .child(
                                                    div()
                                                        .text_size(px(11.5))
                                                        .text_color(palette.text_muted)
                                                        .child(label),
                                                )
                                                .child(
                                                    div()
                                                        .text_size(px(15.))
                                                        .font_semibold()
                                                        .text_color(palette.text_primary)
                                                        .child(val),
                                                )
                                        })),
                                )
                            }),
                    )
                    // 2. 内嵌发私信表单（点击发私信/联系TA后展开）
                    .when(st.pm_composer_open, |col| {
                        col.child(
                            v_flex()
                                .p_4()
                                .gap_2p5()
                                .rounded(px(12.))
                                .bg(palette.surface1)
                                .border_1()
                                .border_color(palette.border)
                                .child(
                                    div()
                                        .text_size(px(13.5))
                                        .font_semibold()
                                        .text_color(palette.text_primary)
                                        .child("新建站内私信（Direct / Private Message）"),
                                )
                                .child(Input::new(&self.pm_recipients_input).small())
                                .child(Input::new(&self.pm_title_input).small())
                                .child(Textarea::new(&self.pm_body_input))
                                .child(
                                    h_flex()
                                        .justify_end()
                                        .gap_2()
                                        .child(
                                            Button::new("pm-cancel-btn")
                                                .ghost()
                                                .small()
                                                .label("收起")
                                                .on_click(cx.listener(|view, _, _, cx| {
                                                    view.profile_panel.pm_composer_open = false;
                                                    cx.notify();
                                                })),
                                        )
                                        .child(
                                            Button::new("pm-send-btn")
                                                .primary()
                                                .small()
                                                .disabled(st.pm_submitting)
                                                .icon(IconName::Check)
                                                .label(if st.pm_submitting {
                                                    "发送中..."
                                                } else {
                                                    "发送私信"
                                                })
                                                .on_click(cx.listener(|view, _, window, cx| {
                                                    view.submit_private_message(window, cx);
                                                })),
                                        ),
                                ),
                        )
                    })
                    // 3. 页签条 + 内容区卡片
                    .child(
                        v_flex()
                            .rounded(px(14.))
                            .bg(palette.surface1)
                            .border_1()
                            .border_color(palette.border.opacity(0.8))
                            .overflow_hidden()
                            .child(
                                h_flex()
                                    .px_4()
                                    .py_2p5()
                                    .gap_1p5()
                                    .flex_wrap()
                                    .bg(palette.background)
                                    .border_b_1()
                                    .border_color(palette.border.opacity(0.65))
                                    .children(tabs.into_iter().enumerate().map(
                                        |(idx, (tab, label))| {
                                            let active = st.active_tab == tab;
                                            div()
                                                .id(("profile-tab-btn", idx))
                                                .px_3()
                                                .py(px(5.))
                                                .rounded(px(7.))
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
                                                .when(active, |el| el.font_semibold())
                                                .on_click(cx.listener(move |view, _, _, cx| {
                                                    view.switch_profile_tab(tab, cx);
                                                }))
                                                .child(label)
                                        },
                                    )),
                            )
                            .child(div().p_4().child(self.render_profile_tab_body(palette, cx))),
                    ),
            )
            .into_any_element()
    }

    /// 未登录时渲染右侧个人中心页内的完整授权与历史账号恢复工作台。
    fn render_guest_account_tab(
        &self,
        palette: &ClaudePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        div()
            .id("profile-guest-tab-root")
            .flex_1()
            .size_full()
            .min_h_0()
            .bg(palette.background)
            .overflow_y_scroll()
            .child(
                v_flex()
                    .w_full()
                    .max_w(px(680.))
                    .mx_auto()
                    .p_8()
                    .gap_5()
                    .child(
                        v_flex()
                            .p_6()
                            .gap_4()
                            .rounded(px(14.))
                            .bg(palette.surface1)
                            .border_1()
                            .border_color(palette.border_strong)
                            .child(
                                h_flex()
                                    .items_center()
                                    .gap_3()
                                    .child(
                                        div()
                                            .w(px(46.))
                                            .h(px(46.))
                                            .rounded_full()
                                            .bg(palette.accent_soft)
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .child(
                                                Icon::new(IconName::User)
                                                    .size(px(22.))
                                                    .text_color(palette.accent),
                                            ),
                                    )
                                    .child(
                                        v_flex()
                                            .gap_1()
                                            .child(
                                                div()
                                                    .text_size(px(18.))
                                                    .font_bold()
                                                    .text_color(palette.text_primary)
                                                    .child("登录 Linux.do 账号"),
                                            )
                                            .child(
                                                div()
                                                    .text_size(px(13.))
                                                    .text_color(palette.text_secondary)
                                                    .child("推荐通过系统默认浏览器 OAuth 授权，可直接复用已有登录态或 Google / GitHub / Passkey。"),
                                            ),
                                    ),
                            )
                            .child(
                                h_flex()
                                    .gap_2p5()
                                    .flex_wrap()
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
                                    .child(
                                        Button::new("login-webview-fallback-btn")
                                            .ghost()
                                            .small()
                                            .disabled(self.auth_in_flight)
                                            .icon(IconName::CircleUser)
                                            .label(if self.auth_in_flight {
                                                "WebView2 认证运行中..."
                                            } else {
                                                "WebView2 网页弹窗登录（备用）"
                                            })
                                            .on_click(cx.listener(|view, _, _, cx| {
                                                view.start_webview_auth(AuthMode::Login, cx);
                                            })),
                                    )
                                    .child(
                                        Button::new("guest-cf-btn")
                                            .ghost()
                                            .small()
                                            .disabled(self.auth_in_flight)
                                            .icon(LucideIcon::Shield)
                                            .label("手动过 CF 盾")
                                            .on_click(cx.listener(|view, _, _, cx| {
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
                            )
                            .when(self.oauth_waiting, |c| {
                                c.child(
                                    h_flex()
                                        .p_3()
                                        .rounded(px(9.))
                                        .bg(palette.accent_soft)
                                        .items_center()
                                        .justify_between()
                                        .gap_2()
                                        .child(
                                            div()
                                                .text_size(px(13.))
                                                .text_color(palette.text_primary)
                                                .child("请在弹出的浏览器中点击「授权」完成登录回调"),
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
                                        .p_3()
                                        .gap_2()
                                        .rounded(px(9.))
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
                                                .gap_2()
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
                            }),
                    )
                    .when(!self.local_state.accounts.is_empty(), |col| {
                        col.child(
                            v_flex()
                                .p_5()
                                .gap_3()
                                .rounded(px(14.))
                                .bg(palette.surface1)
                                .border_1()
                                .border_color(palette.border.opacity(0.8))
                                .child(
                                    div()
                                        .text_size(px(14.5))
                                        .font_semibold()
                                        .text_color(palette.text_primary)
                                        .child("已保存本地账号（一键恢复）"),
                                )
                                .child(self.render_saved_accounts_row(palette, cx)),
                        )
                    }),
            )
            .into_any_element()
    }

    fn render_saved_accounts_row(
        &self,
        palette: &ClaudePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        h_flex()
            .w_full()
            .gap_2()
            .flex_wrap()
            .children(self.local_state.accounts.iter().enumerate().map(|(idx, slot)| {
                let is_active = self
                    .current_user
                    .as_ref()
                    .is_some_and(|u| u.username.eq_ignore_ascii_case(&slot.username));
                let display = slot
                    .name
                    .as_deref()
                    .filter(|n| !n.trim().is_empty())
                    .unwrap_or(&slot.username);
                let uname_switch = slot.username.clone();
                let uname_remove = slot.username.clone();
                h_flex()
                    .id(("prof-acc-slot", idx))
                    .px_2p5()
                    .py_1p5()
                    .rounded(px(9.))
                    .items_center()
                    .gap_2()
                    .bg(if is_active {
                        palette.accent_soft.opacity(0.65)
                    } else {
                        palette.background
                    })
                    .border_1()
                    .border_color(if is_active {
                        palette.accent.opacity(0.55)
                    } else {
                        palette.border
                    })
                    .child(render_round_avatar(
                        slot.avatar_url.as_deref(),
                        display,
                        px(24.),
                        palette,
                        None,
                        false,
                    ))
                    .child(
                        div()
                            .text_size(px(12.5))
                            .font_semibold()
                            .text_color(palette.text_primary)
                            .child(format!("{display} (@{})", slot.username)),
                    )
                    .when(!is_active, |row| {
                        row.child(
                            Button::new(("prof-acc-switch", idx))
                                .primary()
                                .small()
                                .label("切换")
                                .on_click(cx.listener(move |view, _, _, cx| {
                                    view.switch_account(uname_switch.clone(), cx);
                                })),
                        )
                    })
                    .when(is_active, |row| {
                        row.child(
                            div()
                                .text_size(px(11.5))
                                .text_color(palette.accent)
                                .child("当前"),
                        )
                    })
                    .child(
                        Button::new(("prof-acc-del", idx))
                            .ghost()
                            .small()
                            .icon(IconName::Close)
                            .on_click(cx.listener(move |view, _, _, cx| {
                                view.remove_saved_account(uname_remove.clone(), cx);
                            })),
                    )
            }))
            .into_any_element()
    }

    fn render_profile_tab_body(
        &self,
        palette: &ClaudePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let st = &self.profile_panel;
        if st.loading_list {
            return v_flex()
                .py_10()
                .items_center()
                .gap_2()
                .text_size(px(13.5))
                .text_color(palette.text_muted)
                .child(Icon::new(IconName::LoaderCircle))
                .child("正在加载对应板块记录...")
                .into_any_element();
        }

        match st.active_tab {
            ProfileTab::Bookmarks => {
                if st.bookmarks.is_empty() {
                    return div()
                        .py_8()
                        .text_center()
                        .text_size(px(13.5))
                        .text_color(palette.text_muted)
                        .child("暂无公开或个人书签记录")
                        .into_any_element();
                }
                v_flex()
                    .w_full()
                    .gap_2()
                    .children(st.bookmarks.iter().map(|bm| {
                        let tid = bm.topic_id;
                        let pno = bm.post_number;
                        h_flex()
                            .id(("profile-bm-row", bm.id as usize))
                            .w_full()
                            .p_2p5()
                            .rounded(px(9.))
                            .cursor_pointer()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .bg(palette.background)
                            .border_1()
                            .border_color(palette.border.opacity(0.65))
                            .hover(|s| s.border_color(palette.accent))
                            .on_click(cx.listener(move |view, _, _, cx| {
                                if let Some(target_tid) = tid {
                                    view.select_topic(target_tid, pno, cx);
                                } else {
                                    view.show_notice("该书签未关联可跳转话题", cx);
                                }
                            }))
                            .child(
                                v_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .gap(px(2.))
                                    .child(
                                        div()
                                            .truncate()
                                            .text_size(px(14.))
                                            .font_semibold()
                                            .text_color(palette.text_primary)
                                            .child(bm.title.clone()),
                                    )
                                    .when_some(bm.name.as_ref(), |col, note| {
                                        col.child(
                                            div()
                                                .truncate()
                                                .text_size(px(12.))
                                                .text_color(palette.accent)
                                                .child(format!("备注: {note}")),
                                        )
                                    }),
                            )
                            .child(
                                div()
                                    .text_size(px(12.))
                                    .text_color(palette.text_muted)
                                    .child(format_relative_cn(&bm.created_at)),
                            )
                    }))
                    .into_any_element()
            }
            ProfileTab::ReadLater => {
                if self.local_state.read_later.is_empty() {
                    return div()
                        .py_8()
                        .text_center()
                        .text_size(px(13.5))
                        .text_color(palette.text_muted)
                        .child("稍后阅读队列为空，可在任意帖子顶部点时钟图标加入")
                        .into_any_element();
                }
                v_flex()
                    .w_full()
                    .gap_2()
                    .children(self.local_state.read_later.iter().map(|item| {
                        let tid = item.topic_id;
                        let title = item.title.clone();
                        let slug = item.slug.clone();
                        h_flex()
                            .id(("profile-rl-row", tid as usize))
                            .w_full()
                            .p_2p5()
                            .rounded(px(9.))
                            .cursor_pointer()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .bg(palette.background)
                            .border_1()
                            .border_color(palette.border.opacity(0.65))
                            .hover(|s| s.border_color(palette.accent))
                            .on_click(cx.listener(move |view, _, _, cx| {
                                view.select_topic(tid, None, cx);
                            }))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(px(14.))
                                    .font_semibold()
                                    .text_color(palette.text_primary)
                                    .child(item.title.clone()),
                            )
                            .child(
                                Button::new(("rl-remove-btn", tid as usize))
                                    .ghost()
                                    .small()
                                    .icon(IconName::Close)
                                    .on_click(cx.listener(move |view, _, _, cx| {
                                        view.toggle_read_later_topic(tid, &title, &slug, cx);
                                    })),
                            )
                    }))
                    .into_any_element()
            }
            ProfileTab::LocalHistory => {
                if self.local_state.history.is_empty() {
                    return div()
                        .py_8()
                        .text_center()
                        .text_size(px(13.5))
                        .text_color(palette.text_muted)
                        .child("本地浏览历史暂无记录")
                        .into_any_element();
                }
                v_flex()
                    .w_full()
                    .gap_2()
                    .children(self.local_state.history.iter().map(|h| {
                        let tid = h.topic_id;
                        let cat_color = self
                            .category_map
                            .get(&h.category_id)
                            .map(|c| resolve_category_color(&c.color, palette.dark))
                            .unwrap_or(palette.accent);
                        h_flex()
                            .id(("profile-lh-row", tid as usize))
                            .w_full()
                            .p_2p5()
                            .rounded(px(9.))
                            .cursor_pointer()
                            .items_center()
                            .gap_2()
                            .bg(palette.background)
                            .border_1()
                            .border_color(palette.border.opacity(0.65))
                            .hover(|s| s.border_color(palette.accent))
                            .on_click(cx.listener(move |view, _, _, cx| {
                                view.select_topic(tid, None, cx);
                            }))
                            .child(
                                div()
                                    .w(px(7.))
                                    .h(px(7.))
                                    .flex_shrink_0()
                                    .rounded_full()
                                    .bg(cat_color),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(px(14.))
                                    .text_color(palette.text_primary)
                                    .child(h.title.clone()),
                            )
                    }))
                    .into_any_element()
            }
            ProfileTab::CreatedTopics
            | ProfileTab::PmInbox
            | ProfileTab::PmSent
            | ProfileTab::CloudHistory => self.render_profile_topic_list(&st.topics, palette, cx),
        }
    }

    fn render_profile_topic_list(
        &self,
        topics: &[TopicListItem],
        palette: &ClaudePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if topics.is_empty() {
            return div()
                .py_8()
                .text_center()
                .text_size(px(13.5))
                .text_color(palette.text_muted)
                .child("当前页签暂无可展示的话题记录")
                .into_any_element();
        }
        v_flex()
            .w_full()
            .gap_2()
            .children(topics.iter().map(|t| {
                let tid = t.id;
                let cat_color = self
                    .category_map
                    .get(&t.category_id)
                    .map(|c| resolve_category_color(&c.color, palette.dark))
                    .unwrap_or(palette.accent);
                h_flex()
                    .id(("profile-topic-row", tid as usize))
                    .w_full()
                    .p_2p5()
                    .rounded(px(9.))
                    .cursor_pointer()
                    .items_center()
                    .justify_between()
                    .gap_2p5()
                    .bg(palette.background)
                    .border_1()
                    .border_color(palette.border.opacity(0.65))
                    .hover(|s| s.border_color(palette.accent))
                    .on_click(cx.listener(move |view, _, _, cx| {
                        view.select_topic(tid, None, cx);
                    }))
                    .child(
                        h_flex()
                            .items_center()
                            .gap_2()
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .w(px(7.))
                                    .h(px(7.))
                                    .flex_shrink_0()
                                    .rounded_full()
                                    .bg(cat_color),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(px(14.))
                                    .font_semibold()
                                    .text_color(palette.text_primary)
                                    .child(t.title.clone()),
                            ),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_size(px(12.))
                            .text_color(palette.text_muted)
                            .child(format!(
                                "{} 回复 · {}",
                                t.reply_count,
                                format_relative_cn(&t.last_posted_at)
                            )),
                    )
            }))
            .into_any_element()
    }
}
