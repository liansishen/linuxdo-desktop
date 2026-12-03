//! 桌面主工作区各视图子模块（对齐 CFluxDo 三栏 + ReadingRail + 按需浮层结构）。

pub mod chat;
pub mod components;
pub mod composer;
pub mod detail;
pub mod fa_icons;
pub mod lightbox;
pub mod notifications;
pub mod overlays;
pub mod profile;
pub mod rail;
pub mod search_overlay;
pub mod settings;
pub mod tier2_overlays;
pub mod tier3_tools;
pub mod topic_list;

use gpui_kit::{
    Context, InteractiveElement as _, IntoElement, MouseButton, ObjectFit, ParentElement as _,
    StatefulInteractiveElement as _, Styled, StyledImage as _, div, img,
    prelude::FluentBuilder as _, px, rgba,
    assets::IconName as LucideIcon,
    component::{
        Disableable as _, Icon, IconName, Sizable as _, StyledExt as _, TitleBar,
        button::{Button, ButtonVariants as _},
        h_flex,
    },
};

use self::components::{build_text_tooltip, render_site_favicon, site_favicon_image};
use crate::{
    theme::ClaudePalette,
    workspace::{
        CfVerifyPhase, DailyScoreDeltaKind, WorkspaceView, format_signed_delta,
        format_signed_delta_compact, format_signed_f64_delta, format_signed_score_compact,
        format_signed_score_full,
    },
};

impl WorkspaceView {
    /// 极简窗口标题栏（34px）：左侧品牌与轻量全局状态胶囊，右侧保留快速刷新并防拖拽穿透。
    pub(crate) fn render_title_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = *cx.global::<ClaudePalette>();

        let state_badge: Option<(String, bool)> = match self.cf_verify_phase {
            CfVerifyPhase::AutoVerifying => Some(("自动过盾中...".to_string(), false)),
            CfVerifyPhase::ManualRequired => Some(("需手动过 CF 盾".to_string(), true)),
            CfVerifyPhase::Idle => {
                if self.cf_challenge_url.is_some() {
                    Some(("需过 CF 盾".to_string(), true))
                } else if self.oauth_waiting {
                    Some(("等待浏览器 OAuth 授权...".to_string(), false))
                } else if self.auth_in_flight {
                    Some(("WebView2 认证中...".to_string(), false))
                } else if self.topics_loading {
                    Some(("正在同步列表...".to_string(), false))
                } else {
                    None
                }
            }
        };

        let show_score_pill = self.app_settings.show_titlebar_score_pill
            && self.last_viewport_width >= 760.0;
        let score_summary = show_score_pill
            .then(|| self.current_user_score_summary())
            .flatten();
        let show_delta_badge = self.last_viewport_width >= 900.0;

        TitleBar::new().child(
            h_flex()
                .flex_1()
                .items_center()
                .justify_between()
                .pr_2()
                .gap_2()
                .child(
                    h_flex()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .w(px(18.))
                                .h(px(18.))
                                .flex_shrink_0()
                                .rounded_full()
                                .overflow_hidden()
                                .child(
                                    img(site_favicon_image(self.active_site))
                                        .size_full()
                                        .rounded_full()
                                        .object_fit(ObjectFit::Cover),
                                ),
                        )
                        .child(
                            div()
                                .text_size(px(13.5))
                                .font_semibold()
                                .text_color(palette.text_primary)
                                .child(format!("{} Desktop", self.active_site.display_name())),
                        )
                        .child(
                            div()
                                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                    cx.stop_propagation();
                                })
                                .child(
                                    h_flex()
                                        .id("titlebar-site-switch-btn")
                                        .h(px(24.))
                                        .px_1p5()
                                        .gap_1()
                                        .items_center()
                                        .rounded(px(6.))
                                        .cursor_pointer()
                                        .bg(if self.site_menu_open {
                                            palette.accent_soft
                                        } else {
                                            rgba(0x00000000).into()
                                        })
                                        .hover(|s| s.bg(palette.surface2))
                                        .tooltip(build_text_tooltip(format!(
                                            "当前站点：{} ({})，点击切换站点",
                                            self.active_site.display_name(),
                                            self.active_site.host()
                                        )))
                                        .on_click(cx.listener(|view, _, _, cx| {
                                            let next = !view.site_menu_open;
                                            view.close_floating_overlays_only();
                                            view.site_menu_open = next;
                                            view.maybe_resume_pending_cf_retry_topic(cx);
                                            cx.notify();
                                        }))
                                        .child(render_site_favicon(self.active_site, px(16.)))
                                        .child(
                                            Icon::new(IconName::ChevronDown)
                                                .size(px(11.))
                                                .text_color(palette.text_muted),
                                        ),
                                ),
                        )
                        .when_some(state_badge, |row, (label, is_alert)| {
                            row.child(
                                div()
                                    .px_2()
                                    .py(px(1.))
                                    .rounded(px(4.))
                                    .bg(if is_alert {
                                        palette.error.opacity(0.14)
                                    } else {
                                        palette.accent_soft
                                    })
                                    .text_size(px(12.5))
                                    .text_color(if is_alert {
                                        palette.error
                                    } else {
                                        palette.accent
                                    })
                                    .child(label),
                            )
                        }),
                )
                .child(
                    h_flex()
                        .items_center()
                        .gap_1()
                        // 阻止标题栏右侧与导航按钮点击向上冒泡到 TitleBar Drag 区域（防止 Win32 HTCAPTION 吞松开事件）
                        .on_mouse_down(MouseButton::Left, |_, _, cx| {
                            cx.stop_propagation();
                        })
                        .when_some(score_summary, |row, summary| {
                            let score_text = format_signed_score_compact(summary.score);
                            let delta_badge = show_delta_badge
                                .then_some(summary.daily_delta.as_ref())
                                .flatten()
                                .map(|d| {
                                    let color = if d.delta > 0 {
                                        palette.success
                                    } else if d.delta < 0 {
                                        palette.error
                                    } else {
                                        palette.text_muted
                                    };
                                    (format_signed_delta_compact(d.delta), color)
                                });
                            let mut tooltip_lines = vec![format!(
                                "当前社区积分：{}",
                                format_signed_score_full(summary.score)
                            )];
                            if let Some(delta) = summary.daily_delta.as_ref() {
                                let d_line = match delta.kind {
                                    DailyScoreDeltaKind::SincePreviousRecordedDay { days_gap } => {
                                        let prefix = if days_gap == 1 {
                                            "较昨日变化".to_string()
                                        } else if let Some(ref ref_date) = delta.reference_date {
                                            format!("自上次观测（{ref_date}，间隔 {days_gap} 天）")
                                        } else {
                                            format!("自上次观测（间隔 {days_gap} 天）")
                                        };
                                        format!("{prefix}：{}", format_signed_delta(delta.delta))
                                    }
                                    DailyScoreDeltaKind::SinceTodayFirstObservation => {
                                        format!(
                                            "自今日首次观测：{}",
                                            format_signed_delta(delta.delta)
                                        )
                                    }
                                };
                                tooltip_lines.push(d_line);
                            } else {
                                tooltip_lines
                                    .push("今日首次本地观测，尚无前期对比基准".to_string());
                            }
                            if let (Some(cb), Some(gain)) = (
                                summary.ldc_community_balance,
                                summary.ldc_unsettled_gain,
                            ) {
                                tooltip_lines.push(format!(
                                    "LDC 社区已结算余额：{cb:.2} · 未结算参考收益：{}",
                                    format_signed_f64_delta(gain)
                                ));
                            }
                            tooltip_lines.push("点击查看个人主页与近 7 日积分变化".to_string());
                            let tooltip_text = tooltip_lines.join("\n");

                            row.child(
                                h_flex()
                                    .id("titlebar-score-pill-btn")
                                    .flex_shrink_0()
                                    .items_center()
                                    .gap_1()
                                    .h(px(22.))
                                    .px_2()
                                    .rounded_full()
                                    .bg(palette.surface2.opacity(0.75))
                                    .border_1()
                                    .border_color(palette.border.opacity(0.65))
                                    .cursor_pointer()
                                    .hover(|s| {
                                        s.bg(palette.surface2)
                                            .border_color(palette.accent.opacity(0.5))
                                    })
                                    .tooltip(build_text_tooltip(tooltip_text))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.open_profile_panel(None, cx);
                                    }))
                                    .child(
                                        Icon::new(LucideIcon::Trophy)
                                            .size(px(11.5))
                                            .text_color(palette.accent),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(11.5))
                                            .font_semibold()
                                            .text_color(palette.text_primary)
                                            .child(score_text),
                                    )
                                    .when_some(delta_badge, |pill, (badge_text, badge_color)| {
                                        pill.child(
                                            div()
                                                .text_size(px(10.5))
                                                .font_semibold()
                                                .text_color(badge_color)
                                                .child(badge_text),
                                        )
                                    }),
                            )
                        })
                        .child(
                            Button::new("titlebar-ai-drawer-btn")
                                .small()
                                .when(self.ai_assistant_overlay.open, |b| b.primary())
                                .when(!self.ai_assistant_overlay.open, |b| b.ghost())
                                .icon(LucideIcon::Bot)
                                .tooltip("AI 助手（右侧抽屉）")
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.toggle_ai_assistant_drawer(Some(window), cx);
                                })),
                        )
                        .child(
                            Button::new("titlebar-nav-back-btn")
                                .ghost()
                                .small()
                                .disabled(!self.can_navigate_back())
                                .icon(IconName::ChevronLeft)
                                .tooltip("后退 (Alt+← / 鼠标侧键)")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.navigate_back(cx);
                                })),
                        )
                        .child(
                            Button::new("titlebar-nav-forward-btn")
                                .ghost()
                                .small()
                                .disabled(!self.can_navigate_forward())
                                .icon(IconName::ChevronRight)
                                .tooltip("前进 (Alt+→ / 鼠标侧键)")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.navigate_forward(cx);
                                })),
                        )
                        .child(
                            Button::new("titlebar-refresh-btn")
                                .ghost()
                                .small()
                                .disabled(self.is_active_tab_loading())
                                .icon(IconName::RefreshCw)
                                .tooltip("刷新当前激活标签页")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.refresh_active_tab(cx);
                                })),
                        )
                        .child(
                            Button::new("titlebar-theme-btn")
                                .ghost()
                                .small()
                                .icon(if self.dark_mode {
                                    IconName::Sun
                                } else {
                                    IconName::Moon
                                })
                                .tooltip(if self.dark_mode {
                                    "切换为浅色主题"
                                } else {
                                    "切换为深色主题"
                                })
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.toggle_theme(cx);
                                })),
                        ),
                ),
        )
    }
}
