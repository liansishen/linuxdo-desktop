//! 统一个人中心与账号工作台标签页：双层结构（顶部个人信息 + LD 生态横幅，下部左侧分组导航 + 右侧主内容区）。

use gpui_kit::{
    AnyElement, Context, InteractiveElement as _, IntoElement, MouseButton, ObjectFit,
    ParentElement as _, StatefulInteractiveElement as _, Styled, StyledImage as _,
    assets::IconName as LucideIcon,
    component::{
        Disableable as _, Icon, IconName, Sizable as _, StyledExt as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        input::Input,
        v_flex,
    },
    Hsla, Bounds, PathBuilder, Pixels, SharedString, canvas, div, img, point,
    prelude::FluentBuilder as _, px, rgb,
};
use linuxdo_auth_webview::AuthMode;
use linuxdo_core::time::format_relative_cn;
use linuxdo_discourse::{
    EcoServiceKind, GroupItem, TopicListItem, TrustLevelProgress, UserActionItem, UserBadgeItem,
};

use super::components::{
    build_text_tooltip, format_compact_count, render_fa_glyph, render_round_avatar,
    resolve_fa_icon,
};
use crate::{
    theme::{ClaudePalette, resolve_category_color},
    workspace::{
        DailyScoreDeltaKind, ProfileTab, WorkspaceView, compute_ldc_unsettled_gain,
        format_signed_delta, format_signed_delta_compact, format_signed_f64_delta,
        format_signed_score_full, recent_local_date_strings,
    },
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
        let pending_posts_count = if is_self {
            self.current_user
                .as_ref()
                .map_or(0, |u| u.pending_posts_count)
        } else {
            0
        };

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
                        .and_then(|u| self.resolve_current_user_avatar_url(u, 96))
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

        let gamification_score = st
            .profile
            .as_ref()
            .and_then(|p| p.gamification_score)
            .or_else(|| {
                if is_self {
                    self.current_user
                        .as_ref()
                        .and_then(|u| u.gamification_score)
                } else {
                    None
                }
            });
        let user_title = st
            .profile
            .as_ref()
            .and_then(|p| p.title.as_deref())
            .filter(|t| !t.trim().is_empty())
            .map(str::to_string);

        type ProfileNavItem = (ProfileTab, &'static str, LucideIcon);
        type ProfileNavGroup = (&'static str, Vec<ProfileNavItem>);
        let nav_groups: Vec<ProfileNavGroup> = if is_self {
                vec![
                    (
                        "内容与互动",
                        vec![
                            (ProfileTab::CreatedTopics, "发帖记录", LucideIcon::FileText),
                            (ProfileTab::Replies, "我的回复", LucideIcon::MessageSquare),
                            (ProfileTab::Likes, "我的点赞", LucideIcon::Heart),
                            (ProfileTab::Bookmarks, "我的书签", LucideIcon::Bookmark),
                            (ProfileTab::PrivateMessages, "站内私信", LucideIcon::MessagesSquare),
                        ],
                    ),
                    (
                        "成就与社区",
                        vec![
                            (ProfileTab::Badges, "我的徽章", LucideIcon::Trophy),
                            (ProfileTab::TrustLevel, "升级进度", LucideIcon::ShieldCheck),
                            (ProfileTab::Groups, "群组目录", LucideIcon::Users),
                        ],
                    ),
                    (
                        "阅读与记录",
                        vec![
                            (ProfileTab::CloudHistory, "云端已读", LucideIcon::Globe),
                            (ProfileTab::ReadLater, "稍后阅读", LucideIcon::Clock),
                            (ProfileTab::LocalHistory, "本地历史", LucideIcon::BookOpen),
                        ],
                    ),
                    (
                        "个人设定",
                        vec![(ProfileTab::AccountSecurity, "账号与安全", LucideIcon::Shield)],
                    ),
                ]
            } else {
                vec![
                    (
                        "TA 的动态",
                        vec![
                            (ProfileTab::CreatedTopics, "TA 的发布", LucideIcon::FileText),
                            (ProfileTab::Replies, "TA 的回复", LucideIcon::MessageSquare),
                            (ProfileTab::Likes, "TA 的点赞", LucideIcon::Heart),
                            (ProfileTab::Bookmarks, "公开书签", LucideIcon::Bookmark),
                        ],
                    ),
                    (
                        "成就与等级",
                        vec![
                            (ProfileTab::Badges, "TA 的徽章", LucideIcon::Trophy),
                            (ProfileTab::TrustLevel, "等级估算", LucideIcon::ShieldCheck),
                        ],
                    ),
                ]
            };

        let active_section_title = match st.active_tab {
            ProfileTab::CreatedTopics => {
                if is_self {
                    "发帖记录"
                } else {
                    "TA 的发布"
                }
            }
            ProfileTab::Replies => {
                if is_self {
                    "我的回复"
                } else {
                    "TA 的回复"
                }
            }
            ProfileTab::Likes => {
                if is_self {
                    "我的点赞"
                } else {
                    "TA 的点赞"
                }
            }
            ProfileTab::Bookmarks => {
                if is_self {
                    "我的书签"
                } else {
                    "公开书签"
                }
            }
            ProfileTab::PrivateMessages => "站内私信",
            ProfileTab::Badges => {
                if is_self {
                    "我的徽章"
                } else {
                    "TA 的徽章"
                }
            }
            ProfileTab::TrustLevel => {
                if is_self {
                    "信任等级与升级进度"
                } else {
                    "信任等级估算"
                }
            }
            ProfileTab::Groups => "群组目录",
            ProfileTab::CloudHistory => "云端已读记录",
            ProfileTab::ReadLater => "稍后阅读队列",
            ProfileTab::LocalHistory => "本地浏览历史",
            ProfileTab::AccountSecurity => "账号与安全",
            ProfileTab::EcoLdc => "LDC 信用账户明细",
            ProfileTab::EcoCdk => "CDK 分发站详情",
        };

        let gamification_score_text = gamification_score
            .map(format_signed_score_full)
            .unwrap_or_else(|| "—".to_string());

        let self_score_summary = is_self.then(|| self.current_user_score_summary()).flatten();
        let score_delta_badge = self_score_summary
            .as_ref()
            .and_then(|s| s.daily_delta.as_ref())
            .map(|d| {
                let color = if d.delta > 0 {
                    palette.success
                } else if d.delta < 0 {
                    palette.error
                } else {
                    palette.text_muted
                };
                let (badge, tip) = match d.kind {
                    DailyScoreDeltaKind::SincePreviousRecordedDay { days_gap } => {
                        if days_gap == 1 {
                            (
                                format!("较昨日 {}", format_signed_delta_compact(d.delta)),
                                format!(
                                    "对比昨日（{}）：{}",
                                    d.reference_date.as_deref().unwrap_or("—"),
                                    format_signed_delta(d.delta)
                                ),
                            )
                        } else {
                            (
                                format!("自上次观测 {}", format_signed_delta_compact(d.delta)),
                                format!(
                                    "对比上次观测（{}，间隔 {} 天）：{}",
                                    d.reference_date.as_deref().unwrap_or("—"),
                                    days_gap,
                                    format_signed_delta(d.delta)
                                ),
                            )
                        }
                    }
                    DailyScoreDeltaKind::SinceTodayFirstObservation => (
                        format!("自今日首次 {}", format_signed_delta_compact(d.delta)),
                        format!("对比今日首次观测：{}", format_signed_delta(d.delta)),
                    ),
                };
                (badge, color, tip)
            });

        let weekly_score_entries = if is_self {
            self.current_user.as_ref().and_then(|u| {
                let key = linuxdo_core::local_state::score_history_key_for_uid(u.id);
                let has_any = self
                    .local_state
                    .daily_score_history
                    .get(&key)
                    .is_some_and(|list| !list.is_empty());
                has_any.then(|| {
                    self.local_state
                        .recent_daily_score_entries(u.id, &recent_local_date_strings(7))
                })
            })
        } else {
            None
        };

        let stat_items: [(&'static str, String); 5] = match st.summary.as_ref() {
            Some(sum) => [
                ("社区积分", gamification_score_text),
                ("活跃天数", format!("{} 天", sum.days_visited)),
                ("已读帖子", format_compact_count(sum.posts_read_count)),
                (
                    "获赞 / 发帖",
                    format!(
                        "{} / {}",
                        format_compact_count(sum.likes_received),
                        sum.topic_count + sum.post_count
                    ),
                ),
                ("阅读时长", format!("{} 小时", sum.time_read_secs / 3600)),
            ],
            None => [
                ("社区积分", gamification_score_text),
                ("活跃天数", "—".to_string()),
                ("已读帖子", "—".to_string()),
                ("获赞 / 发帖", "—".to_string()),
                ("阅读时长", "—".to_string()),
            ],
        };

        v_flex()
            .id("profile-tab-root")
            .flex_1()
            .size_full()
            .min_h_0()
            .bg(palette.background)
            .child(
                v_flex()
                    .w_full()
                    .max_w(px(1100.))
                    .mx_auto()
                    .flex_1()
                    .min_h_0()
                    .px_6()
                    .pt_5()
                    .pb_5()
                    .gap_4()
                    // 1. 顶部个人信息与生态总览横幅
                    .child(
                        v_flex()
                            .flex_shrink_0()
                            .p_4()
                            .gap_3p5()
                            .rounded(px(14.))
                            .bg(palette.surface1)
                            .border_1()
                            .border_color(palette.border.opacity(0.8))
                            // Row 1: 左个人信息 + 右5项统计（他人主页附加“联系 TA”按钮）
                            .child(
                                h_flex()
                                    .w_full()
                                    .items_center()
                                    .justify_between()
                                    .gap_4()
                                    .flex_wrap()
                                    .child(
                                        h_flex()
                                            .items_center()
                                            .gap_3p5()
                                            .min_w(px(240.))
                                            .flex_1()
                                            .child(render_round_avatar(
                                                avatar_url.as_deref(),
                                                &display_name,
                                                px(64.),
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
                                                                    .text_size(px(18.))
                                                                    .font_bold()
                                                                    .text_color(palette.text_primary)
                                                                    .child(display_name.clone()),
                                                            )
                                                            .when_some(trust_level, |row, tl| {
                                                                row.child(
                                                                    div()
                                                                        .px_2()
                                                                        .py(px(1.5))
                                                                        .rounded_full()
                                                                        .bg(palette.accent_soft)
                                                                        .text_size(px(11.5))
                                                                        .font_semibold()
                                                                        .text_color(palette.accent)
                                                                        .child(format!("TL{tl}")),
                                                                )
                                                            })
                                                            .when_some(user_title, |row, title| {
                                                                row.child(
                                                                    div()
                                                                        .px_2()
                                                                        .py(px(1.5))
                                                                        .rounded_full()
                                                                        .bg(palette.surface2)
                                                                        .text_size(px(11.5))
                                                                        .text_color(
                                                                            palette.text_secondary,
                                                                        )
                                                                        .child(title),
                                                                )
                                                            }),
                                                    )
                                                    .child(
                                                        h_flex()
                                                            .items_center()
                                                            .gap_2p5()
                                                            .flex_wrap()
                                                            .child(
                                                                div()
                                                                    .text_size(px(12.5))
                                                                    .text_color(palette.text_muted)
                                                                    .child(format!(
                                                                        "@{active_uname}"
                                                                    )),
                                                            )
                                                            .when(!is_self, |row| {
                                                                let recipient = active_uname.clone();
                                                                row.child(
                                                                    Button::new("profile-contact-ta-btn")
                                                                        .primary()
                                                                        .small()
                                                                        .icon(LucideIcon::MessageSquare)
                                                                        .label("联系 TA")
                                                                        .on_click(cx.listener(
                                                                            move |view, _, window, cx| {
                                                                                view.open_private_message_composer(
                                                                                    vec![recipient.clone()],
                                                                                    None,
                                                                                    None,
                                                                                    window,
                                                                                    cx,
                                                                                );
                                                                            },
                                                                        )),
                                                                )
                                                            })
                                                            .when(is_self, |row| {
                                                                row.child(
                                                                    Button::new("profile-header-pending-posts-btn")
                                                                        .when(pending_posts_count > 0, |b| b.primary())
                                                                        .when(pending_posts_count == 0, |b| b.outline())
                                                                        .small()
                                                                        .icon(LucideIcon::Clock)
                                                                        .label(if pending_posts_count > 0 {
                                                                            format!("我的待审核 ({pending_posts_count})")
                                                                        } else {
                                                                            "我的待审核".to_string()
                                                                        })
                                                                        .tooltip("查看正在等待版主审核的话题与回复")
                                                                        .on_click(cx.listener(|view, _, _, cx| {
                                                                            view.open_pending_posts_panel(cx);
                                                                        })),
                                                                )
                                                                .child(
                                                                    Button::new("profile-header-drafts-btn")
                                                                        .outline()
                                                                        .small()
                                                                        .icon(LucideIcon::SquarePen)
                                                                        .label("我的草稿箱")
                                                                        .tooltip("管理本地离线与云端同步草稿")
                                                                        .on_click(cx.listener(|view, _, _, cx| {
                                                                            view.open_drafts_panel(cx);
                                                                        })),
                                                                )
                                                            }),
                                                    )
                                                    .when_some(
                                                        st.profile
                                                            .as_ref()
                                                            .and_then(|p| p.bio_excerpt.as_ref())
                                                            .filter(|b| !b.trim().is_empty()),
                                                        |col, bio| {
                                                            col.child(
                                                                div()
                                                                    .text_size(px(12.5))
                                                                    .text_color(
                                                                        palette.text_secondary,
                                                                    )
                                                                    .truncate()
                                                                    .child(bio.clone()),
                                                            )
                                                        },
                                                    ),
                                            ),
                                    )
                                    .child(
                                        h_flex()
                                            .items_center()
                                            .gap_2()
                                            .flex_wrap()
                                            .children(stat_items.into_iter().enumerate().map(
                                                |(idx, (label, val))| {
                                                    let badge_opt = (idx == 0)
                                                        .then(|| score_delta_badge.clone())
                                                        .flatten();
                                                    v_flex()
                                                        .min_w(px(90.))
                                                        .px_2p5()
                                                        .py_1p5()
                                                        .rounded(px(9.))
                                                        .bg(palette.background)
                                                        .border_1()
                                                        .border_color(palette.border.opacity(0.65))
                                                        .child(
                                                            h_flex()
                                                                .items_center()
                                                                .justify_between()
                                                                .gap_1p5()
                                                                .child(
                                                                    div()
                                                                        .text_size(px(11.))
                                                                        .text_color(
                                                                            palette.text_muted,
                                                                        )
                                                                        .child(label),
                                                                )
                                                                .when_some(
                                                                    badge_opt,
                                                                    |row,
                                                                     (
                                                                        badge_text,
                                                                        badge_color,
                                                                        badge_tip,
                                                                    )| {
                                                                        row.child(
                                                                            div()
                                                                                .id("profile-score-delta-badge")
                                                                                .px_1p5()
                                                                                .rounded_full()
                                                                                .bg(badge_color
                                                                                    .opacity(0.12))
                                                                                .text_size(px(10.5))
                                                                                .font_semibold()
                                                                                .text_color(
                                                                                    badge_color,
                                                                                )
                                                                                .tooltip(
                                                                                    build_text_tooltip(
                                                                                        badge_tip,
                                                                                    ),
                                                                                )
                                                                                .child(badge_text),
                                                                        )
                                                                    },
                                                                ),
                                                        )
                                                        .child(
                                                            div()
                                                                .text_size(px(14.))
                                                                .font_semibold()
                                                                .text_color(palette.text_primary)
                                                                .child(val),
                                                        )
                                                },
                                            ))
                                            .child(
                                                Button::new("profile-score-leaderboard-btn")
                                                    .ghost()
                                                    .small()
                                                    .icon(IconName::ExternalLink)
                                                    .label("排行榜")
                                                    .tooltip("打开社区积分排行榜")
                                                    .on_click(cx.listener(|view, _, _, cx| {
                                                        let url = format!(
                                                            "{}/leaderboard",
                                                            view.active_site.base_url()
                                                        );
                                                        view.open_external_link(
                                                            &url,
                                                            "社区积分排行榜",
                                                            cx,
                                                        );
                                                    })),
                                            )
                                            .child(
                                                Button::new("profile-center-refresh-all-btn")
                                                    .ghost()
                                                    .small()
                                                    .disabled(st.loading_header && st.loading_list)
                                                    .icon(IconName::RefreshCw)
                                                    .loading(st.loading_header && st.loading_list)
                                                    .loading_icon(IconName::RefreshCw)
                                                    .label("刷新")
                                                    .tooltip("刷新个人资料、积分及当前页签数据")
                                                    .on_click(cx.listener(|view, _, _, cx| {
                                                        view.refresh_profile_center(cx);
                                                    })),
                                            ),
                                    ),
                            )
                            // 近 7 天社区积分变化条（个人视角且已有本地快照时显示）
                            .when_some(weekly_score_entries, |col, entries| {
                                col.child(
                                    h_flex()
                                        .w_full()
                                        .items_center()
                                        .justify_between()
                                        .gap_3()
                                        .px_3()
                                        .py_2()
                                        .rounded(px(9.))
                                        .bg(palette.background)
                                        .border_1()
                                        .border_color(palette.border.opacity(0.65))
                                        .flex_wrap()
                                        .child(
                                            v_flex()
                                                .gap_0p5()
                                                .child(
                                                    div()
                                                        .text_size(px(12.))
                                                        .font_semibold()
                                                        .text_color(palette.text_primary)
                                                        .child("近 7 天社区积分变化"),
                                                )
                                                .child(
                                                    div()
                                                        .text_size(px(11.))
                                                        .text_color(palette.text_muted)
                                                        .child("本地观测口径 · 缺样本显示 —"),
                                                ),
                                        )
                                        .child(
                                            h_flex()
                                                .items_center()
                                                .gap_1p5()
                                                .flex_wrap()
                                                .children(entries.into_iter().map(
                                                    |(date, delta_opt)| {
                                                        let short_date = date
                                                            .get(5..)
                                                            .unwrap_or(date.as_str())
                                                            .to_string();
                                                        let (val_text, val_color, box_bg, tip) =
                                                            match delta_opt {
                                                                Some(d) if d > 0 => (
                                                                    format_signed_delta_compact(d),
                                                                    palette.success,
                                                                    palette.success.opacity(0.12),
                                                                    format!(
                                                                        "{date}：{}",
                                                                        format_signed_delta(d)
                                                                    ),
                                                                ),
                                                                Some(d) if d < 0 => (
                                                                    format_signed_delta_compact(d),
                                                                    palette.error,
                                                                    palette.error.opacity(0.12),
                                                                    format!(
                                                                        "{date}：{}",
                                                                        format_signed_delta(d)
                                                                    ),
                                                                ),
                                                                Some(_) => (
                                                                    "0".to_string(),
                                                                    palette.text_secondary,
                                                                    palette.surface2.opacity(0.65),
                                                                    format!("{date}：0（无变化）"),
                                                                ),
                                                                None => (
                                                                    "—".to_string(),
                                                                    palette.text_muted,
                                                                    palette.surface1,
                                                                    format!(
                                                                        "{date}：当日无观测或无前期基准"
                                                                    ),
                                                                ),
                                                            };
                                                        v_flex()
                                                            .id(SharedString::from(format!(
                                                                "profile-score-day-{date}"
                                                            )))
                                                            .min_w(px(54.))
                                                            .px_2()
                                                            .py_1()
                                                            .items_center()
                                                            .rounded(px(7.))
                                                            .bg(box_bg)
                                                            .border_1()
                                                            .border_color(
                                                                palette.border.opacity(0.5),
                                                            )
                                                            .tooltip(build_text_tooltip(tip))
                                                            .child(
                                                                div()
                                                                    .text_size(px(10.5))
                                                                    .text_color(palette.text_muted)
                                                                    .child(short_date),
                                                            )
                                                            .child(
                                                                div()
                                                                    .text_size(px(12.))
                                                                    .font_semibold()
                                                                    .text_color(val_color)
                                                                    .child(val_text),
                                                            )
                                                    },
                                                )),
                                        ),
                                )
                            })
                            // Row 2: 个人视角且仅 Linux.do 站点下的 LD 生态快捷卡栏（LDC / CDK / LD 士多）
                            .when(is_self && self.active_site.supports_ld_ecosystem(), |col| {
                                col.child(self.render_profile_eco_banner(palette, cx))
                            }),
                    )
                    // 2. 下部双栏结构：左侧分组栏 + 右侧主内容区
                    .child(
                        h_flex()
                            .flex_1()
                            .min_h_0()
                            .gap_4()
                            .items_stretch()
                            .child(
                                div()
                                    .id("profile-left-nav-scroll")
                                    .w(px(216.))
                                    .flex_shrink_0()
                                    .h_full()
                                    .min_h_0()
                                    .overflow_y_scroll()
                                    .rounded(px(14.))
                                    .bg(palette.surface1)
                                    .border_1()
                                    .border_color(palette.border.opacity(0.8))
                                    .p_2p5()
                                    .child(
                                        v_flex()
                                            .w_full()
                                            .gap_1p5()
                                            .children(nav_groups.into_iter().enumerate().map(
                                                |(g_idx, (group_title, items))| {
                                                    v_flex()
                                                        .w_full()
                                                        .gap_0p5()
                                                        .when(g_idx > 0, |col| {
                                                            col.pt_2()
                                                                .mt_1()
                                                                .border_t_1()
                                                                .border_color(
                                                                    palette.border.opacity(0.45),
                                                                )
                                                        })
                                                        .child(
                                                            div()
                                                                .px_2()
                                                                .py_0p5()
                                                                .text_size(px(10.5))
                                                                .font_semibold()
                                                                .text_color(
                                                                    palette.text_muted.opacity(0.8),
                                                                )
                                                                .child(group_title),
                                                        )
                                                        .children(items.into_iter().enumerate().map(
                                                            |(i_idx, (tab, label, icon))| {
                                                                let active = st.active_tab == tab;
                                                                h_flex()
                                                                    .id((
                                                                        "profile-nav-item",
                                                                        g_idx * 32 + i_idx,
                                                                    ))
                                                                    .w_full()
                                                                    .pl_2()
                                                                    .pr_2p5()
                                                                    .py_1p5()
                                                                    .gap_2()
                                                                    .rounded(px(8.))
                                                                    .cursor_pointer()
                                                                    .items_center()
                                                                    .bg(if active {
                                                                        palette.accent_soft
                                                                    } else {
                                                                        palette.surface1
                                                                    })
                                                                    .hover(|s| {
                                                                        s.bg(if active {
                                                                            palette.accent_soft
                                                                        } else {
                                                                            palette.surface2
                                                                        })
                                                                    })
                                                                    .text_size(px(13.))
                                                                    .text_color(if active {
                                                                        palette.accent
                                                                    } else {
                                                                        palette.text_secondary
                                                                    })
                                                                    .when(active, |el| {
                                                                        el.font_semibold()
                                                                    })
                                                                    .on_click(cx.listener(
                                                                        move |view, _, _, cx| {
                                                                            view.switch_profile_tab(
                                                                                tab, cx,
                                                                            );
                                                                        },
                                                                    ))
                                                                    .child(
                                                                        div()
                                                                            .w(px(3.))
                                                                            .h(px(14.))
                                                                            .rounded_full()
                                                                            .when(active, |bar| {
                                                                                bar.bg(
                                                                                    palette.accent,
                                                                                )
                                                                            }),
                                                                    )
                                                                    .child(
                                                                        Icon::new(icon)
                                                                            .size(px(13.5))
                                                                            .text_color(if active {
                                                                                palette.accent
                                                                            } else {
                                                                                palette.text_muted
                                                                            }),
                                                                    )
                                                                    .child(label)
                                                            },
                                                        ))
                                                },
                                            ))
                                            .when(is_self, |col| {
                                                col.child(
                                                    v_flex()
                                                        .w_full()
                                                        .gap_0p5()
                                                        .pt_2()
                                                        .mt_1()
                                                        .border_t_1()
                                                        .border_color(palette.border.opacity(0.45))
                                                        .child(
                                                            div()
                                                                .px_2()
                                                                .py_0p5()
                                                                .text_size(px(10.5))
                                                                .font_semibold()
                                                                .text_color(
                                                                    palette.text_muted.opacity(0.8),
                                                                )
                                                                .child("创作与队列"),
                                                        )
                                                        .child(
                                                            h_flex()
                                                                .id("profile-nav-pending-posts")
                                                                .w_full()
                                                                .pl_2()
                                                                .pr_2p5()
                                                                .py_1p5()
                                                                .gap_2()
                                                                .rounded(px(8.))
                                                                .cursor_pointer()
                                                                .items_center()
                                                                .justify_between()
                                                                .bg(palette.surface1)
                                                                .hover(|s| s.bg(palette.surface2))
                                                                .on_click(cx.listener(|view, _, _, cx| {
                                                                    view.open_pending_posts_panel(cx);
                                                                }))
                                                                .child(
                                                                    h_flex()
                                                                        .items_center()
                                                                        .gap_2()
                                                                        .child(div().w(px(3.)).h(px(14.)))
                                                                        .child(
                                                                            Icon::new(LucideIcon::Clock)
                                                                                .size(px(13.5))
                                                                                .text_color(palette.text_muted),
                                                                        )
                                                                        .child(
                                                                            div()
                                                                                .text_size(px(13.))
                                                                                .text_color(palette.text_secondary)
                                                                                .child("我的待审核"),
                                                                        ),
                                                                )
                                                                .child(
                                                                    div()
                                                                        .px_1p5()
                                                                        .py(px(1.))
                                                                        .rounded_full()
                                                                        .bg(if pending_posts_count > 0 {
                                                                            palette.warning.opacity(0.18)
                                                                        } else {
                                                                            palette.surface2
                                                                        })
                                                                        .text_size(px(10.5))
                                                                        .font_semibold()
                                                                        .text_color(if pending_posts_count > 0 {
                                                                            palette.warning
                                                                        } else {
                                                                            palette.text_muted
                                                                        })
                                                                        .child(pending_posts_count.to_string()),
                                                                ),
                                                        )
                                                        .child(
                                                            h_flex()
                                                                .id("profile-nav-drafts")
                                                                .w_full()
                                                                .pl_2()
                                                                .pr_2p5()
                                                                .py_1p5()
                                                                .gap_2()
                                                                .rounded(px(8.))
                                                                .cursor_pointer()
                                                                .items_center()
                                                                .bg(palette.surface1)
                                                                .hover(|s| s.bg(palette.surface2))
                                                                .on_click(cx.listener(|view, _, _, cx| {
                                                                    view.open_drafts_panel(cx);
                                                                }))
                                                                .child(div().w(px(3.)).h(px(14.)))
                                                                .child(
                                                                    Icon::new(LucideIcon::SquarePen)
                                                                        .size(px(13.5))
                                                                        .text_color(palette.text_muted),
                                                                )
                                                                .child(
                                                                    div()
                                                                        .text_size(px(13.))
                                                                        .text_color(palette.text_secondary)
                                                                        .child("我的草稿箱"),
                                                                ),
                                                        ),
                                                )
                                            }),
                                    ),
                            )
                            .child(
                                v_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .h_full()
                                    .min_h_0()
                                    .rounded(px(14.))
                                    .bg(palette.surface1)
                                    .border_1()
                                    .border_color(palette.border.opacity(0.8))
                                    .overflow_hidden()
                                    .child(
                                        h_flex()
                                            .flex_shrink_0()
                                            .px_4()
                                            .py_2p5()
                                            .items_center()
                                            .justify_between()
                                            .bg(palette.background)
                                            .border_b_1()
                                            .border_color(palette.border.opacity(0.65))
                                            .child(
                                                div()
                                                    .text_size(px(14.))
                                                    .font_semibold()
                                                    .text_color(palette.text_primary)
                                                    .child(active_section_title),
                                            )
                                            .child(
                                                h_flex()
                                                    .items_center()
                                                    .gap_1p5()
                                                    .when(
                                                        !matches!(
                                                            st.active_tab,
                                                            ProfileTab::ReadLater
                                                                | ProfileTab::LocalHistory
                                                                | ProfileTab::AccountSecurity
                                                        ),
                                                        |row| {
                                                            let is_refreshing = match st.active_tab {
                                                                ProfileTab::EcoLdc => {
                                                                    self.ecosystem_overlay.ldc_loading
                                                                }
                                                                ProfileTab::EcoCdk => {
                                                                    self.ecosystem_overlay.cdk_loading
                                                                }
                                                                _ => st.loading_list,
                                                            };
                                                            row.child(
                                                                Button::new(
                                                                    "profile-section-refresh-btn",
                                                                )
                                                                .ghost()
                                                                .small()
                                                                .disabled(is_refreshing)
                                                                .icon(IconName::RefreshCw)
                                                                .loading(is_refreshing)
                                                                .loading_icon(IconName::RefreshCw)
                                                                .tooltip("刷新当前页签数据")
                                                                .on_click(cx.listener(
                                                                    |view, _, _, cx| {
                                                                        view.refresh_active_profile_tab(
                                                                            cx,
                                                                        );
                                                                    },
                                                                )),
                                                            )
                                                        },
                                                    )
                                                    .when(
                                                        matches!(
                                                            st.active_tab,
                                                            ProfileTab::EcoLdc | ProfileTab::EcoCdk
                                                        ),
                                                        |row| {
                                                            row.child(
                                                                Button::new("profile-eco-back-btn")
                                                                    .ghost()
                                                                    .small()
                                                                    .icon(IconName::ChevronLeft)
                                                                    .label("返回发帖记录")
                                                                    .on_click(cx.listener(
                                                                        |view, _, _, cx| {
                                                                            view.switch_profile_tab(
                                                                                ProfileTab::CreatedTopics,
                                                                                cx,
                                                                            );
                                                                        },
                                                                    )),
                                                            )
                                                        },
                                                    ),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .id("profile-main-body-scroll")
                                            .flex_1()
                                            .min_h_0()
                                            .p_4()
                                            .overflow_y_scroll()
                                            .child(self.render_profile_tab_body(palette, cx)),
                                    ),
                            ),
                    ),
            )
            .into_any_element()
    }

    /// 顶部横幅 Row 2：LD 生态三连卡片（LDC 积分 / CDK 社区 / LD 士多新标签入口，三栏等宽等高）。
    fn render_profile_eco_banner(
        &self,
        palette: &ClaudePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let eco = &self.ecosystem_overlay;
        let verified_ldc = self.verified_ldc_info_for_current_user();

        let ldc_card = v_flex()
            .flex_1()
            .min_w_0()
            .min_h(px(108.))
            .justify_between()
            .p_3()
            .gap_2()
            .rounded(px(10.))
            .bg(palette.background)
            .border_1()
            .border_color(if self.profile_panel.active_tab == ProfileTab::EcoLdc {
                palette.accent.opacity(0.65)
            } else {
                palette.border.opacity(0.75)
            })
            .child(
                h_flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(px(12.5))
                            .font_semibold()
                            .text_color(palette.text_primary)
                            .child("Linux.do Credit (LDC)"),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .px_1p5()
                            .py(px(1.))
                            .rounded_full()
                            .bg(if verified_ldc.is_some() {
                                palette.success.opacity(0.15)
                            } else {
                                palette.surface2
                            })
                            .text_size(px(11.))
                            .text_color(if verified_ldc.is_some() {
                                palette.success
                            } else {
                                palette.text_muted
                            })
                            .child(if eco.ldc_loading {
                                "读取中"
                            } else if verified_ldc.is_some() {
                                "已连接"
                            } else {
                                "未连接"
                            }),
                    ),
            )
            .child(if let Some(info) = verified_ldc {
                let extra_line = self
                    .current_user
                    .as_ref()
                    .and_then(|u| u.gamification_score)
                    .and_then(|score| compute_ldc_unsettled_gain(score, info))
                    .map(|(cb, diff)| {
                        format!(
                            "已结算 {cb:.2} · 未结算 {}",
                            format_signed_f64_delta(diff)
                        )
                    });
                h_flex()
                    .items_end()
                    .justify_between()
                    .gap_2()
                    .child(
                        v_flex()
                            .min_w_0()
                            .flex_1()
                            .gap_0p5()
                            .child(
                                div()
                                    .truncate()
                                    .text_size(px(16.))
                                    .font_bold()
                                    .text_color(palette.accent)
                                    .child(format!("{} LDC", info.available_balance)),
                            )
                            .child(
                                div()
                                    .truncate()
                                    .text_size(px(11.5))
                                    .text_color(palette.text_muted)
                                    .child(format!(
                                        "信用分 {} · 收 {} / 支 {}",
                                        info.pay_score, info.total_receive, info.total_payment
                                    )),
                            )
                            .when_some(extra_line, |col, line| {
                                col.child(
                                    div()
                                        .truncate()
                                        .text_size(px(11.))
                                        .text_color(palette.text_secondary)
                                        .child(line),
                                )
                            }),
                    )
                    .child(
                        h_flex()
                            .flex_shrink_0()
                            .items_center()
                            .gap_1()
                            .child(
                                Button::new("profile-eco-ldc-refresh-btn")
                                    .ghost()
                                    .small()
                                    .disabled(eco.ldc_loading)
                                    .icon(IconName::RefreshCw)
                                    .loading(eco.ldc_loading)
                                    .loading_icon(IconName::RefreshCw)
                                    .tooltip("刷新 LDC 余额")
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        view.refresh_ldc_account(cx);
                                    })),
                            )
                            .child(
                                Button::new("profile-eco-ldc-detail-btn")
                                    .ghost()
                                    .small()
                                    .label("详情")
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        view.switch_profile_tab(ProfileTab::EcoLdc, cx);
                                    })),
                            ),
                    )
                    .into_any_element()
            } else {
                h_flex()
                    .items_end()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(px(11.5))
                            .text_color(if eco.ldc_error.is_some() {
                                palette.warning
                            } else {
                                palette.text_muted
                            })
                            .truncate()
                            .child(
                                eco.ldc_error
                                    .clone()
                                    .unwrap_or_else(|| "授权后显示余额与账单详情".to_string()),
                            ),
                    )
                    .child(
                        Button::new("profile-eco-ldc-connect-btn")
                            .primary()
                            .small()
                            .icon(LucideIcon::Link2)
                            .label("连接 LDC")
                            .on_click(cx.listener(|view, _, _, cx| {
                                view.start_eco_oauth_connect(EcoServiceKind::Ldc, cx);
                            })),
                    )
                    .into_any_element()
            });

        let cdk_card = v_flex()
            .flex_1()
            .min_w_0()
            .min_h(px(108.))
            .justify_between()
            .p_3()
            .gap_2()
            .rounded(px(10.))
            .bg(palette.background)
            .border_1()
            .border_color(if self.profile_panel.active_tab == ProfileTab::EcoCdk {
                palette.accent.opacity(0.65)
            } else {
                palette.border.opacity(0.75)
            })
            .child(
                h_flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(px(12.5))
                            .font_semibold()
                            .text_color(palette.text_primary)
                            .child("CDK 分发站"),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .px_1p5()
                            .py(px(1.))
                            .rounded_full()
                            .bg(if eco.cdk_info.is_some() {
                                palette.success.opacity(0.15)
                            } else {
                                palette.surface2
                            })
                            .text_size(px(11.))
                            .text_color(if eco.cdk_info.is_some() {
                                palette.success
                            } else {
                                palette.text_muted
                            })
                            .child(if eco.cdk_loading {
                                "读取中"
                            } else if eco.cdk_info.is_some() {
                                "已连接"
                            } else {
                                "未连接"
                            }),
                    ),
            )
            .child(if let Some(info) = eco.cdk_info.as_ref() {
                h_flex()
                    .items_end()
                    .justify_between()
                    .gap_2()
                    .child(
                        v_flex()
                            .min_w_0()
                            .flex_1()
                            .gap_0p5()
                            .child(
                                div()
                                    .truncate()
                                    .text_size(px(16.))
                                    .font_bold()
                                    .text_color(palette.accent)
                                    .child(format!("{} 分", info.score)),
                            )
                            .child(
                                div()
                                    .truncate()
                                    .text_size(px(11.5))
                                    .text_color(palette.text_muted)
                                    .child(format!(
                                        "TL{} · 已领取 {} 条",
                                        info.trust_level,
                                        eco.cdk_received.len()
                                    )),
                            ),
                    )
                    .child(
                        h_flex()
                            .flex_shrink_0()
                            .items_center()
                            .gap_1()
                            .child(
                                Button::new("profile-eco-cdk-refresh-btn")
                                    .ghost()
                                    .small()
                                    .disabled(eco.cdk_loading)
                                    .icon(IconName::RefreshCw)
                                    .loading(eco.cdk_loading)
                                    .loading_icon(IconName::RefreshCw)
                                    .tooltip("刷新 CDK 分数与领取记录")
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        view.refresh_cdk_data(cx);
                                    })),
                            )
                            .child(
                                Button::new("profile-eco-cdk-detail-btn")
                                    .ghost()
                                    .small()
                                    .label("详情")
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        view.switch_profile_tab(ProfileTab::EcoCdk, cx);
                                    })),
                            ),
                    )
                    .into_any_element()
            } else {
                h_flex()
                    .items_end()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(px(11.5))
                            .text_color(if eco.cdk_error.is_some() {
                                palette.warning
                            } else {
                                palette.text_muted
                            })
                            .truncate()
                            .child(
                                eco.cdk_error
                                    .clone()
                                    .unwrap_or_else(|| "授权后显示社区分与项目领取".to_string()),
                            ),
                    )
                    .child(
                        Button::new("profile-eco-cdk-connect-btn")
                            .primary()
                            .small()
                            .icon(LucideIcon::Link2)
                            .label("连接 CDK")
                            .on_click(cx.listener(|view, _, _, cx| {
                                view.start_eco_oauth_connect(EcoServiceKind::Cdk, cx);
                            })),
                    )
                    .into_any_element()
            });

        let store_card = v_flex()
            .flex_1()
            .min_w_0()
            .min_h(px(108.))
            .justify_between()
            .p_3()
            .gap_2()
            .rounded(px(10.))
            .bg(palette.background)
            .border_1()
            .border_color(palette.border.opacity(0.75))
            .child(
                h_flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(px(12.5))
                            .font_semibold()
                            .text_color(palette.text_primary)
                            .child("LD 士多 (Store)"),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .px_1p5()
                            .py(px(1.))
                            .rounded_full()
                            .bg(palette.accent_soft)
                            .text_size(px(11.))
                            .text_color(palette.accent)
                            .child("独立标签页"),
                    ),
            )
            .child(
                h_flex()
                    .items_end()
                    .justify_between()
                    .gap_2()
                    .child(
                        v_flex()
                            .min_w_0()
                            .flex_1()
                            .gap_0p5()
                            .child(
                                div()
                                    .truncate()
                                    .text_size(px(15.))
                                    .font_bold()
                                    .text_color(palette.text_primary)
                                    .child(if eco.store_total > 0 {
                                        format!("{} 件商品", eco.store_total)
                                    } else {
                                        "积分兑换商城".to_string()
                                    }),
                            )
                            .child(
                                div()
                                    .truncate()
                                    .text_size(px(11.5))
                                    .text_color(palette.text_muted)
                                    .child("浏览全部服务与虚拟商品目录"),
                            ),
                    )
                    .child(
                        Button::new("profile-open-ld-store-btn")
                            .primary()
                            .small()
                            .icon(LucideIcon::ShoppingBag)
                            .label("打开 LD 士多")
                            .on_click(cx.listener(|view, _, _, cx| {
                                view.open_ld_store_tab(cx);
                            })),
                    ),
            );

        h_flex()
            .w_full()
            .pt_3()
            .border_t_1()
            .border_color(palette.border.opacity(0.6))
            .gap_3()
            .items_stretch()
            .child(ldc_card)
            .child(cdk_card)
            .child(store_card)
            .into_any_element()
    }

    /// 合并后的站内私信面板：支持收件箱 / 已发送切换与唤起主编辑器撰写私信。
    fn render_profile_private_messages_tab(
        &self,
        palette: &ClaudePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let st = &self.profile_panel;
        let sent_mode = st.pm_sent_mode;
        v_flex()
            .w_full()
            .gap_3()
            .child(
                h_flex()
                    .w_full()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .flex_wrap()
                    .child(
                        h_flex()
                            .items_center()
                            .gap_1p5()
                            .child(
                                Button::new("profile-pm-inbox-btn")
                                    .small()
                                    .when(!sent_mode, |b| b.primary())
                                    .when(sent_mode, |b| b.ghost())
                                    .label("收件箱")
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        view.toggle_pm_box_mode(false, cx);
                                    })),
                            )
                            .child(
                                Button::new("profile-pm-sent-btn")
                                    .small()
                                    .when(sent_mode, |b| b.primary())
                                    .when(!sent_mode, |b| b.ghost())
                                    .label("已发送")
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        view.toggle_pm_box_mode(true, cx);
                                    })),
                            ),
                    )
                    .child(
                        Button::new("profile-pm-compose-btn")
                            .primary()
                            .small()
                            .icon(IconName::Plus)
                            .label("写私信")
                            .on_click(cx.listener(|view, _, window, cx| {
                                view.open_private_message_composer(
                                    Vec::new(),
                                    None,
                                    None,
                                    window,
                                    cx,
                                );
                            })),
                    ),
            )
            .child(if st.topics.is_empty() {
                div()
                    .py_8()
                    .text_center()
                    .text_size(px(13.5))
                    .text_color(palette.text_muted)
                    .child(if sent_mode {
                        "已发送私信为空"
                    } else {
                        "收件箱暂无站内私信"
                    })
                    .into_any_element()
            } else {
                self.render_profile_topic_list(&st.topics, palette, cx)
            })
            .into_any_element()
    }

    /// 个人设定 -> 账号与安全（收纳原顶部的 OAuth/WebView2/CF/多账号快切/退出操作）。
    fn render_profile_account_security_tab(
        &self,
        palette: &ClaudePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let user_summary = self
            .current_user
            .as_ref()
            .map(|u| {
                let name = u
                    .name
                    .as_deref()
                    .filter(|n| !n.trim().is_empty())
                    .unwrap_or(&u.username);
                format!("{name} (@{}) · TL{}", u.username, u.trust_level)
            })
            .unwrap_or_else(|| "当前未登录论坛账号".to_string());

        v_flex()
            .w_full()
            .gap_4()
            .child(
                v_flex()
                    .p_4()
                    .gap_3()
                    .rounded(px(12.))
                    .bg(palette.background)
                    .border_1()
                    .border_color(palette.border.opacity(0.75))
                    .child(
                        v_flex()
                            .gap_1()
                            .child(
                                div()
                                    .text_size(px(14.5))
                                    .font_semibold()
                                    .text_color(palette.text_primary)
                                    .child("当前登录会话与安全工具"),
                            )
                            .child(
                                div()
                                    .text_size(px(12.5))
                                    .text_color(palette.text_muted)
                                    .child(user_summary),
                            ),
                    )
                    .child(
                        h_flex()
                            .items_center()
                            .gap_2()
                            .flex_wrap()
                            .child(
                                Button::new("profile-oauth-reauth-btn")
                                    .ghost()
                                    .small()
                                    .disabled(self.oauth_waiting || self.auth_in_flight)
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
                                        view.start_webview_auth(AuthMode::Login, cx);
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
                                        view.trigger_cf_shield_click(cx);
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
                            ),
                    ),
            )
            .child(
                v_flex()
                    .p_4()
                    .gap_3()
                    .rounded(px(12.))
                    .bg(palette.background)
                    .border_1()
                    .border_color(palette.border.opacity(0.75))
                    .child(
                        div()
                            .text_size(px(14.5))
                            .font_semibold()
                            .text_color(palette.text_primary)
                            .child("已保存多账号快捷切换"),
                    )
                    .child(if self.local_state.accounts.is_empty() {
                        div()
                            .py_2()
                            .text_size(px(12.5))
                            .text_color(palette.text_muted)
                            .child("暂无其他已归档本地账号，登录后将自动归档以便随时切换")
                            .into_any_element()
                    } else {
                        self.render_saved_accounts_row(palette, cx)
                    }),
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
                                                view.trigger_cf_shield_click(cx);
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
                            .when(self.has_pending_oauth_otp(), |c| {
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
                                                            view.trigger_cf_shield_click(cx);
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
        let read_only = self.storage_write_mode.is_read_only_degraded();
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
                            .disabled(read_only)
                            .icon(IconName::Close)
                            .tooltip(if read_only {
                                "只读降级模式已禁用移除共享账号"
                            } else {
                                "移除该账号"
                            })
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
                .child(crate::views::components::render_loading_spinner(
                    "profile-tab-loading",
                    px(16.),
                    Some(palette.text_muted),
                ))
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
                let can_edit_bm = self.current_user.is_some();
                v_flex()
                    .w_full()
                    .gap_2()
                    .children(st.bookmarks.iter().map(|bm| {
                        let tid = bm.topic_id;
                        let pno = bm.post_number;
                        let bm_clone = bm.clone();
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
                                    })
                                    .when_some(bm.reminder_at.as_ref(), |col, rem| {
                                        col.child(
                                            div()
                                                .text_size(px(11.5))
                                                .text_color(palette.warning)
                                                .child(format!(
                                                    "定时提醒: {}",
                                                    format_relative_cn(rem)
                                                )),
                                        )
                                    }),
                            )
                            .child(
                                h_flex()
                                    .flex_shrink_0()
                                    .items_center()
                                    .gap_2()
                                    .child(
                                        div()
                                            .text_size(px(12.))
                                            .text_color(palette.text_muted)
                                            .child(format_relative_cn(&bm.created_at)),
                                    )
                                    .when(can_edit_bm, |row| {
                                        row.child(
                                            div()
                                                .id(("profile-bm-edit-stop", bm.id as usize))
                                                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                                    cx.stop_propagation();
                                                })
                                                .child(
                                                    Button::new(("profile-bm-edit-btn", bm.id as usize))
                                                        .ghost()
                                                        .small()
                                                        .icon(LucideIcon::Pencil)
                                                        .tooltip("修改书签备注与提醒时间")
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
                                    }),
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
                                    .tooltip("从稍后阅读中移除")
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
            ProfileTab::Replies => {
                self.render_profile_actions_list(&st.user_actions, false, palette, cx)
            }
            ProfileTab::Likes => {
                self.render_profile_actions_list(&st.user_actions, true, palette, cx)
            }
            ProfileTab::Badges => {
                let is_self = self
                    .current_user
                    .as_ref()
                    .is_some_and(|u| u.username.eq_ignore_ascii_case(&st.target_username));
                self.render_profile_badges_list(&st.badges, is_self, palette, cx)
            }
            ProfileTab::Groups => self.render_profile_groups_tab(palette, cx),
            ProfileTab::TrustLevel => self.render_profile_trust_level_tab(palette, cx),
            ProfileTab::PrivateMessages => self.render_profile_private_messages_tab(palette, cx),
            ProfileTab::AccountSecurity => self.render_profile_account_security_tab(palette, cx),
            ProfileTab::EcoLdc => self.render_profile_eco_ldc_panel(palette, cx),
            ProfileTab::EcoCdk => self.render_profile_eco_cdk_panel(palette, cx),
            ProfileTab::CreatedTopics | ProfileTab::CloudHistory => {
                self.render_profile_topic_list(&st.topics, palette, cx)
            }
        }
    }

    fn render_profile_actions_list(
        &self,
        actions: &[UserActionItem],
        is_likes: bool,
        palette: &ClaudePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if actions.is_empty() {
            return div()
                .py_8()
                .text_center()
                .text_size(px(13.5))
                .text_color(palette.text_muted)
                .child(if is_likes {
                    "暂无公开点赞记录"
                } else {
                    "暂无公开回复记录"
                })
                .into_any_element();
        }
        v_flex()
            .w_full()
            .gap_2()
            .children(actions.iter().enumerate().map(|(idx, item)| {
                let tid = item.topic_id;
                let pno = item.post_number;
                let badge_label = if is_likes { "点赞" } else { "回复" };
                h_flex()
                    .id(("profile-action-row", idx))
                    .w_full()
                    .p_2p5()
                    .rounded(px(9.))
                    .cursor_pointer()
                    .items_start()
                    .justify_between()
                    .gap_2p5()
                    .bg(palette.background)
                    .border_1()
                    .border_color(palette.border.opacity(0.65))
                    .hover(|s| s.border_color(palette.accent))
                    .on_click(cx.listener(move |view, _, _, cx| {
                        if tid > 0 {
                            view.select_topic(tid, pno, cx);
                        }
                    }))
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap_1()
                            .child(
                                h_flex()
                                    .items_center()
                                    .gap_2()
                                    .child(
                                        div()
                                            .px_1p5()
                                            .py(px(1.))
                                            .rounded(px(5.))
                                            .bg(palette.accent_soft)
                                            .text_size(px(11.))
                                            .font_semibold()
                                            .text_color(palette.accent)
                                            .child(badge_label),
                                    )
                                    .when_some(pno, |row, p| {
                                        row.child(
                                            div()
                                                .text_size(px(11.5))
                                                .text_color(palette.text_muted)
                                                .child(format!("#{p}")),
                                        )
                                    })
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .truncate()
                                            .text_size(px(14.))
                                            .font_semibold()
                                            .text_color(palette.text_primary)
                                            .child(item.title.clone()),
                                    ),
                            )
                            .when_some(
                                item.excerpt.as_deref().map(str::trim).filter(|s| !s.is_empty()),
                                |col, excerpt| {
                                    col.child(
                                        div()
                                            .truncate()
                                            .text_size(px(12.5))
                                            .text_color(palette.text_secondary)
                                            .child(excerpt.to_string()),
                                    )
                                },
                            ),
                    )
                    .child(
                        v_flex()
                            .flex_shrink_0()
                            .items_end()
                            .gap(px(2.))
                            .child(
                                div()
                                    .text_size(px(12.))
                                    .text_color(palette.text_muted)
                                    .child(format_relative_cn(&item.acting_at)),
                            )
                            .when_some(item.username.as_ref(), |col, uname| {
                                col.child(
                                    div()
                                        .text_size(px(11.5))
                                        .text_color(palette.text_muted)
                                        .child(format!("@{uname}")),
                                )
                            }),
                    )
            }))
            .into_any_element()
    }

    fn render_profile_badges_list(
        &self,
        badges: &[UserBadgeItem],
        is_self: bool,
        palette: &ClaudePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if badges.is_empty() {
            return div()
                .py_8()
                .text_center()
                .text_size(px(13.5))
                .text_color(palette.text_muted)
                .child("暂无已获社区徽章")
                .into_any_element();
        }

        let origin = self.site_origin();
        let normalize_badge_image_url = |raw: &str| -> String {
            let trimmed = raw.trim();
            if trimmed.starts_with("//") {
                format!("https:{trimmed}")
            } else if trimmed.starts_with('/') {
                format!("{origin}{trimmed}")
            } else {
                trimmed.to_string()
            }
        };

        let tier_defs = [
            ("金徽章", 1u32, Hsla::from(rgb(0xD9A404))),
            ("银徽章", 2u32, Hsla::from(rgb(0x94A0AD))),
            ("铜徽章", 3u32, Hsla::from(rgb(0xC47F3E))),
        ];

        v_flex()
            .w_full()
            .gap_4()
            .children(tier_defs.into_iter().filter_map(|(tier_name, tier_id, tier_accent)| {
                let tier_badges: Vec<&UserBadgeItem> = badges
                    .iter()
                    .filter(|b| match tier_id {
                        1 => b.badge_type_id == 1,
                        2 => b.badge_type_id == 2,
                        _ => b.badge_type_id != 1 && b.badge_type_id != 2,
                    })
                    .collect();
                if tier_badges.is_empty() {
                    return None;
                }
                Some(
                    v_flex()
                        .w_full()
                        .gap_2p5()
                        .child(
                            h_flex()
                                .items_center()
                                .gap_2()
                                .child(
                                    div()
                                        .w(px(8.))
                                        .h(px(8.))
                                        .rounded_full()
                                        .bg(tier_accent),
                                )
                                .child(
                                    div()
                                        .text_size(px(13.))
                                        .font_semibold()
                                        .text_color(palette.text_primary)
                                        .child(tier_name),
                                )
                                .child(
                                    div()
                                        .px_1p5()
                                        .py(px(1.))
                                        .rounded_full()
                                        .bg(palette.surface2)
                                        .text_size(px(11.))
                                        .text_color(palette.text_muted)
                                        .child(format!("{} 枚", tier_badges.len())),
                                ),
                        )
                        .child(
                            v_flex()
                                .w_full()
                                .gap_2p5()
                                .children(tier_badges.chunks(3).map(|row_items| {
                                    let empty_slots = 3usize.saturating_sub(row_items.len());
                                    h_flex()
                                        .w_full()
                                        .gap_3()
                                        .items_stretch()
                                        .children(row_items.iter().copied().map(|b| {
                                            let ub_id = b.user_badge_id;
                                            let image_url = b
                                                .image_url
                                                .as_deref()
                                                .map(str::trim)
                                                .filter(|s| !s.is_empty())
                                                .map(&normalize_badge_image_url);
                                            let icon_visual = if let Some(url) = image_url {
                                                img(url)
                                                    .w(px(26.))
                                                    .h(px(26.))
                                                    .object_fit(ObjectFit::Contain)
                                                    .into_any_element()
                                            } else if let Some(glyph) = render_fa_glyph(
                                                b.icon.as_deref(),
                                                px(18.),
                                                tier_accent,
                                            ) {
                                                glyph
                                            } else {
                                                let lucide = resolve_fa_icon(b.icon.as_deref())
                                                    .unwrap_or(LucideIcon::Star);
                                                Icon::new(lucide)
                                                    .size(px(17.))
                                                    .text_color(tier_accent)
                                                    .into_any_element()
                                            };

                                            v_flex()
                                                .id(("profile-badge-card", ub_id as usize))
                                                .flex_1()
                                                .min_w_0()
                                                .min_h(px(116.))
                                                .justify_between()
                                                .p_3()
                                                .gap_2()
                                                .rounded(px(10.))
                                                .bg(palette.background)
                                                .border_1()
                                                .border_color(if b.is_favorite {
                                                    palette.accent.opacity(0.6)
                                                } else {
                                                    palette.border.opacity(0.7)
                                                })
                                                .child(
                                                    v_flex()
                                                        .gap_1p5()
                                                        .child(
                                                            h_flex()
                                                                .items_center()
                                                                .justify_between()
                                                                .gap_2()
                                                                .child(
                                                                    h_flex()
                                                                        .items_center()
                                                                        .gap_2p5()
                                                                        .min_w_0()
                                                                        .flex_1()
                                                                        .child(
                                                                            div()
                                                                                .w(px(34.))
                                                                                .h(px(34.))
                                                                                .flex_shrink_0()
                                                                                .rounded(px(8.))
                                                                                .bg(tier_accent.opacity(0.14))
                                                                                .border_1()
                                                                                .border_color(
                                                                                    tier_accent.opacity(0.32),
                                                                                )
                                                                                .flex()
                                                                                .items_center()
                                                                                .justify_center()
                                                                                .child(icon_visual),
                                                                        )
                                                                        .child(
                                                                            div()
                                                                                .truncate()
                                                                                .text_size(px(13.5))
                                                                                .font_semibold()
                                                                                .text_color(palette.text_primary)
                                                                                .child(b.name.clone()),
                                                                        )
                                                                        .when(b.count > 1, |row| {
                                                                            row.child(
                                                                                div()
                                                                                    .flex_shrink_0()
                                                                                    .px_1p5()
                                                                                    .py(px(1.))
                                                                                    .rounded(px(5.))
                                                                                    .bg(palette.surface2)
                                                                                    .text_size(px(11.))
                                                                                    .text_color(
                                                                                        palette.text_secondary,
                                                                                    )
                                                                                    .child(format!("×{}", b.count)),
                                                                            )
                                                                        }),
                                                                )
                                                                .when(is_self && b.can_favorite, |row| {
                                                                    row.child(
                                                                        Button::new((
                                                                            "profile-badge-fav-btn",
                                                                            ub_id as usize,
                                                                        ))
                                                                        .ghost()
                                                                        .small()
                                                                        .icon(LucideIcon::Star)
                                                                        .label(if b.is_favorite {
                                                                            "已展示"
                                                                        } else {
                                                                            "展示"
                                                                        })
                                                                        .tooltip("切换是否在资料卡片置顶展示该徽章")
                                                                        .on_click(cx.listener(move |view, _, _, cx| {
                                                                            view.toggle_badge_favorite(ub_id, cx);
                                                                        })),
                                                                    )
                                                                }),
                                                        )
                                                        .when(!b.description.trim().is_empty(), |col| {
                                                            col.child(
                                                                div()
                                                                    .text_size(px(12.))
                                                                    .line_height(px(17.))
                                                                    .text_color(palette.text_secondary)
                                                                    .child(b.description.clone()),
                                                            )
                                                        }),
                                                )
                                                .child(
                                                    div()
                                                        .text_size(px(11.5))
                                                        .text_color(palette.text_muted)
                                                        .child(format!(
                                                            "获得于 {} · 全站 {} 人拥有",
                                                            format_relative_cn(&b.granted_at),
                                                            format_compact_count(b.grant_count)
                                                        )),
                                                )
                                                .into_any_element()
                                        }))
                                        .children(
                                            (0..empty_slots)
                                                .map(|_| div().flex_1().min_w_0().into_any_element()),
                                        )
                                })),
                        ),
                )
            }))
            .into_any_element()
    }

    fn render_profile_groups_tab(
        &self,
        palette: &ClaudePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let st = &self.profile_panel;
        let logged_in = self.current_user.is_some();

        v_flex()
            .w_full()
            .gap_3()
            .child(
                h_flex()
                    .w_full()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .flex_wrap()
                    .child(
                        h_flex()
                            .flex_1()
                            .min_w(px(220.))
                            .items_center()
                            .gap_1p5()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .child(Input::new(&self.profile_group_search_input).small()),
                            )
                            .child(
                                Button::new("profile-group-search-btn")
                                    .ghost()
                                    .small()
                                    .icon(IconName::Search)
                                    .label("查找")
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        view.profile_panel.group_search_query = view
                                            .profile_group_search_input
                                            .read(cx)
                                            .value()
                                            .trim()
                                            .to_string();
                                        view.load_profile_tab_data(cx);
                                    })),
                            ),
                    )
                    .child(
                        h_flex()
                            .items_center()
                            .gap_1p5()
                            .child(
                                Button::new("profile-group-filter-all")
                                    .ghost()
                                    .small()
                                    .label("全部公开群组")
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        if view.profile_panel.group_filter_mine {
                                            view.toggle_profile_groups_mine_filter(cx);
                                        }
                                    })),
                            )
                            .child(
                                Button::new("profile-group-filter-mine")
                                    .ghost()
                                    .small()
                                    .disabled(!logged_in)
                                    .icon(LucideIcon::Users)
                                    .label(if st.group_filter_mine {
                                        "仅我已加入 ✓"
                                    } else {
                                        "我已加入"
                                    })
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        view.toggle_profile_groups_mine_filter(cx);
                                    })),
                            ),
                    ),
            )
            .child(if st.groups.is_empty() {
                div()
                    .py_8()
                    .text_center()
                    .text_size(px(13.5))
                    .text_color(palette.text_muted)
                    .child("未找到匹配的社区群组")
                    .into_any_element()
            } else {
                v_flex()
                    .w_full()
                    .gap_2()
                    .children(st.groups.iter().map(|g: &GroupItem| {
                        let gid = g.id;
                        let is_member = g.is_member;
                        let in_flight = st.group_action_in_flight.contains(&gid);
                        let can_toggle = !g.automatic
                            && ((is_member && g.public_exit) || (!is_member && g.public_admission));
                        h_flex()
                            .id(("profile-group-row", gid as usize))
                            .w_full()
                            .p_3()
                            .rounded(px(10.))
                            .items_center()
                            .justify_between()
                            .gap_3()
                            .bg(palette.background)
                            .border_1()
                            .border_color(if is_member {
                                palette.accent.opacity(0.45)
                            } else {
                                palette.border.opacity(0.65)
                            })
                            .child(
                                v_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .gap_1()
                                    .child(
                                        h_flex()
                                            .items_center()
                                            .gap_2()
                                            .flex_wrap()
                                            .child(
                                                div()
                                                    .text_size(px(14.))
                                                    .font_semibold()
                                                    .text_color(palette.text_primary)
                                                    .child(g.display_name.clone()),
                                            )
                                            .child(
                                                div()
                                                    .text_size(px(12.))
                                                    .text_color(palette.text_muted)
                                                    .child(format!("@{}", g.name)),
                                            )
                                            .child(
                                                div()
                                                    .px_1p5()
                                                    .py(px(1.))
                                                    .rounded(px(5.))
                                                    .bg(palette.surface2)
                                                    .text_size(px(11.))
                                                    .text_color(palette.text_secondary)
                                                    .child(format!(
                                                        "{} 名成员",
                                                        format_compact_count(g.user_count)
                                                    )),
                                            )
                                            .when(is_member, |row| {
                                                row.child(
                                                    div()
                                                        .px_1p5()
                                                        .py(px(1.))
                                                        .rounded(px(5.))
                                                        .bg(palette.accent_soft)
                                                        .text_size(px(11.))
                                                        .font_semibold()
                                                        .text_color(palette.accent)
                                                        .child("已加入"),
                                                )
                                            }),
                                    )
                                    .when_some(
                                        g.bio_excerpt.as_deref().map(str::trim).filter(|s| !s.is_empty()),
                                        |col, bio| {
                                            col.child(
                                                div()
                                                    .truncate()
                                                    .text_size(px(12.5))
                                                    .text_color(palette.text_secondary)
                                                    .child(bio.to_string()),
                                            )
                                        },
                                    ),
                            )
                            .child(
                                div().flex_shrink_0().child(if can_toggle {
                                    Button::new(("profile-group-toggle-btn", gid as usize))
                                        .ghost()
                                        .small()
                                        .disabled(!logged_in || in_flight)
                                        .label(if in_flight {
                                            "处理中..."
                                        } else if is_member {
                                            "退出群组"
                                        } else {
                                            "加入群组"
                                        })
                                        .on_click(cx.listener(move |view, _, _, cx| {
                                            view.toggle_group_membership(gid, is_member, cx);
                                        }))
                                        .into_any_element()
                                } else {
                                    div()
                                        .text_size(px(11.5))
                                        .text_color(palette.text_muted)
                                        .child(if g.automatic { "系统群组" } else { "需申请/受限" })
                                        .into_any_element()
                                }),
                            )
                    }))
                    .into_any_element()
            })
            .into_any_element()
    }

    fn render_profile_trust_level_tab(
        &self,
        palette: &ClaudePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(tp): Option<&TrustLevelProgress> = self.profile_panel.trust_progress.as_ref()
        else {
            return div()
                .py_8()
                .text_center()
                .text_size(px(13.5))
                .text_color(palette.text_muted)
                .child("暂无信任等级进度数据")
                .into_any_element();
        };

        let active_uname = if !self.profile_panel.target_username.trim().is_empty() {
            self.profile_panel.target_username.clone()
        } else {
            self.current_user
                .as_ref()
                .map(|u| u.username.clone())
                .unwrap_or_default()
        };
        let is_self = self
            .current_user
            .as_ref()
            .is_some_and(|u| u.username.eq_ignore_ascii_case(&active_uname));

        let card_title = tp
            .title
            .clone()
            .unwrap_or_else(|| format!("信任级别 {} 的要求", tp.target_level));
        let card_subtitle = tp.subtitle.clone().unwrap_or_else(|| {
            match (active_uname.is_empty(), tp.period_days) {
                (false, Some(days)) => format!("@{active_uname} · 过去 {days} 天内的数据"),
                (false, None) => format!("@{active_uname} · {}", tp.source_label),
                (true, Some(days)) => format!("{}（最近 {days} 天）", tp.source_label),
                (true, None) => tp.source_label.clone(),
            }
        });
        let badge_label = tp
            .badge_text
            .clone()
            .unwrap_or_else(|| if tp.all_met { "已达到" } else { "未达到" }.to_string());

        let (rings_slice, bars_slice): (
            Vec<linuxdo_discourse::TrustLevelMetric>,
            Vec<linuxdo_discourse::TrustLevelMetric>,
        ) = if !tp.rings.is_empty() || !tp.bars.is_empty() {
            (tp.rings.clone(), tp.bars.clone())
        } else {
            let split_idx = tp.metrics.len().min(3);
            (
                tp.metrics[..split_idx].to_vec(),
                tp.metrics[split_idx..].to_vec(),
            )
        };

        let footer_hint_text = tp.footer_hint.clone().or_else(|| {
            (!tp.is_fallback)
                .then(|| "以上\"话题\"指主帖，\"帖子\"即传统意义的回复。".to_string())
        });
        let status_summary_text = tp.status_text.clone().unwrap_or_else(|| {
            if tp.all_met {
                format!("已达到信任级别 {} 要求，请保持。", tp.target_level)
            } else {
                format!("尚未达到信任级别 {} 全部要求，请继续保持活跃。", tp.target_level)
            }
        });
        let show_connect_btn = is_self
            && self.active_site.supports_ld_ecosystem()
            && (tp.is_fallback || self.profile_panel.trust_error.is_some());

        v_flex()
            .w_full()
            .p_6()
            .gap_5()
            .rounded(px(14.))
            .bg(palette.background)
            .border_1()
            .border_color(palette.border.opacity(0.75))
            // 顶部：标题、副标题 + 右侧（必要时展示 登录 Connect 按钮 + 已达到/未达到 胶囊徽章）
            .child(
                h_flex()
                    .w_full()
                    .items_start()
                    .justify_between()
                    .gap_3()
                    .flex_wrap()
                    .child(
                        v_flex()
                            .gap_1()
                            .child(
                                div()
                                    .text_size(px(17.))
                                    .font_bold()
                                    .text_color(palette.text_primary)
                                    .child(card_title),
                            )
                            .child(
                                div()
                                    .text_size(px(12.5))
                                    .text_color(palette.text_muted)
                                    .child(card_subtitle),
                            ),
                    )
                    .child(
                        h_flex()
                            .items_center()
                            .gap_2()
                            .when(show_connect_btn, |row| {
                                row.child(
                                    Button::new("profile-tl-connect-webview-btn")
                                        .ghost()
                                        .small()
                                        .icon(IconName::ExternalLink)
                                        .label("登录 Connect")
                                        .tooltip("打开内置浏览器完成 connect.linux.do 授权，关窗后自动更新精确统计")
                                        .on_click(cx.listener(|view, _, _, cx| {
                                            view.open_connect_webview_auth(cx);
                                        })),
                                )
                            })
                            .child(
                                div()
                                    .px_3()
                                    .py(px(3.))
                                    .rounded_full()
                                    .bg(if tp.all_met {
                                        palette.success.opacity(0.14)
                                    } else {
                                        palette.error.opacity(0.14)
                                    })
                                    .text_size(px(12.))
                                    .font_semibold()
                                    .text_color(if tp.all_met {
                                        palette.success
                                    } else {
                                        palette.error
                                    })
                                    .child(badge_label),
                            ),
                    ),
            )
            // 区块一：活跃程度（3 个圆环指标）
            .when(!rings_slice.is_empty(), |col| {
                col.child(
                    v_flex()
                        .w_full()
                        .gap_3()
                        .child(
                            div()
                                .text_size(px(13.))
                                .font_semibold()
                                .text_color(palette.text_secondary)
                                .child("活跃程度"),
                        )
                        .child(
                            h_flex()
                                .w_full()
                                .justify_around()
                                .items_start()
                                .gap_4()
                                .py_1()
                                .flex_wrap()
                                .children(rings_slice.iter().enumerate().map(|(idx, m)| {
                                    let ratio = if m.required == 0 {
                                        1.0
                                    } else {
                                        (m.current as f32 / m.required as f32).clamp(0.0, 1.0)
                                    };
                                    let ring_color = if m.met {
                                        palette.success
                                    } else {
                                        palette.accent
                                    };
                                    let track_color = palette.surface2;
                                    v_flex()
                                        .id(("profile-tl-ring", idx))
                                        .flex_1()
                                        .min_w(px(120.))
                                        .items_center()
                                        .gap_2()
                                        .child(
                                            div()
                                                .relative()
                                                .w(px(96.))
                                                .h(px(96.))
                                                .child(render_tl_ring_canvas(
                                                    ratio,
                                                    ring_color,
                                                    track_color,
                                                ))
                                                .child(
                                                    v_flex()
                                                        .absolute()
                                                        .inset_0()
                                                        .items_center()
                                                        .justify_center()
                                                        .child(
                                                            div()
                                                                .text_size(px(14.5))
                                                                .font_bold()
                                                                .text_color(ring_color)
                                                                .child(m.current.to_string()),
                                                        )
                                                        .child(
                                                            div()
                                                                .text_size(px(11.))
                                                                .text_color(palette.text_muted)
                                                                .child(format!("/ {}", m.required)),
                                                        ),
                                                ),
                                        )
                                        .child(
                                            div()
                                                .text_size(px(12.5))
                                                .text_color(palette.text_secondary)
                                                .child(m.label.clone()),
                                        )
                                })),
                        ),
                )
            })
            // 区块二：互动参与（全宽横向进度条 + 千分位数字）
            .when(!bars_slice.is_empty(), |col| {
                col.child(
                    v_flex()
                        .w_full()
                        .gap_3()
                        .child(
                            div()
                                .text_size(px(13.))
                                .font_semibold()
                                .text_color(palette.text_secondary)
                                .child("互动参与"),
                        )
                        .child(
                            v_flex()
                                .w_full()
                                .gap_3()
                                .children(bars_slice.iter().enumerate().map(|(idx, m)| {
                                    let ratio = if m.required == 0 {
                                        1.0
                                    } else {
                                        (m.current as f32 / m.required as f32).clamp(0.0, 1.0)
                                    };
                                    let bar_color = if m.met {
                                        palette.success
                                    } else {
                                        palette.accent
                                    };
                                    v_flex()
                                        .id(("profile-tl-bar", idx))
                                        .w_full()
                                        .gap_1p5()
                                        .child(
                                            h_flex()
                                                .w_full()
                                                .items_center()
                                                .justify_between()
                                                .gap_2()
                                                .child(
                                                    div()
                                                        .text_size(px(13.))
                                                        .text_color(palette.text_primary)
                                                        .child(m.label.clone()),
                                                )
                                                .child(
                                                    div()
                                                        .text_size(px(13.))
                                                        .font_semibold()
                                                        .text_color(bar_color)
                                                        .child(format!(
                                                            "{}/{}",
                                                            format_with_commas(m.current),
                                                            format_with_commas(m.required)
                                                        )),
                                                ),
                                        )
                                        .child(
                                            div()
                                                .w_full()
                                                .h(px(7.))
                                                .rounded_full()
                                                .bg(palette.surface2)
                                                .overflow_hidden()
                                                .child(
                                                    div()
                                                        .h_full()
                                                        .rounded_full()
                                                        .w(gpui_kit::relative(ratio))
                                                        .bg(bar_color),
                                                ),
                                        )
                                })),
                        ),
                )
            })
            // 区块三：合规记录（2 列配额分段槽 + 2 列禁言/封禁状态卡）
            .when(!tp.quotas.is_empty() || !tp.vetos.is_empty(), |col| {
                col.child(
                    v_flex()
                        .w_full()
                        .gap_3()
                        .child(
                            div()
                                .text_size(px(13.))
                                .font_semibold()
                                .text_color(palette.text_secondary)
                                .child("合规记录"),
                        )
                        .when(!tp.quotas.is_empty(), |sec| {
                            sec.child(
                                h_flex()
                                    .w_full()
                                    .gap_3()
                                    .flex_wrap()
                                    .children(tp.quotas.iter().enumerate().map(|(idx, q)| {
                                        let slot_total = q.total_slots.clamp(1, 10) as usize;
                                        let used_count = q.used_slots.min(slot_total as u32) as usize;
                                        v_flex()
                                            .id(("profile-tl-quota", idx))
                                            .flex_1()
                                            .min_w(px(240.))
                                            .p_3p5()
                                            .gap_2p5()
                                            .rounded(px(10.))
                                            .bg(palette.surface1)
                                            .border_1()
                                            .border_color(if q.met {
                                                palette.border.opacity(0.65)
                                            } else {
                                                palette.error.opacity(0.45)
                                            })
                                            .child(
                                                h_flex()
                                                    .w_full()
                                                    .items_center()
                                                    .justify_between()
                                                    .child(
                                                        div()
                                                            .text_size(px(13.))
                                                            .text_color(palette.text_primary)
                                                            .child(q.label.clone()),
                                                    )
                                                    .child(
                                                        div()
                                                            .text_size(px(13.))
                                                            .text_color(palette.text_secondary)
                                                            .child(format!("{} / {}", q.current, q.limit)),
                                                    ),
                                            )
                                            .child(
                                                h_flex().w_full().gap_1p5().children(
                                                    (0..slot_total).map(|slot_idx| {
                                                        let is_used =
                                                            !q.met || slot_idx < used_count;
                                                        div()
                                                            .flex_1()
                                                            .h(px(6.))
                                                            .rounded_full()
                                                            .bg(if is_used {
                                                                palette.error.opacity(0.85)
                                                            } else {
                                                                palette.success.opacity(0.32)
                                                            })
                                                    }),
                                                ),
                                            )
                                    })),
                            )
                        })
                        .when(!tp.vetos.is_empty(), |sec| {
                            sec.child(
                                h_flex()
                                    .w_full()
                                    .gap_3()
                                    .flex_wrap()
                                    .children(tp.vetos.iter().enumerate().map(|(idx, v)| {
                                        let tone = if v.met {
                                            palette.success
                                        } else {
                                            palette.error
                                        };
                                        h_flex()
                                            .id(("profile-tl-veto", idx))
                                            .flex_1()
                                            .min_w(px(240.))
                                            .px_3p5()
                                            .py_3()
                                            .items_center()
                                            .justify_between()
                                            .gap_3()
                                            .rounded(px(10.))
                                            .bg(tone.opacity(0.08))
                                            .border_1()
                                            .border_color(tone.opacity(0.28))
                                            .child(
                                                h_flex()
                                                    .items_center()
                                                    .gap_2p5()
                                                    .child(
                                                        div()
                                                            .w(px(28.))
                                                            .h(px(28.))
                                                            .flex_shrink_0()
                                                            .rounded_full()
                                                            .bg(tone.opacity(0.18))
                                                            .flex()
                                                            .items_center()
                                                            .justify_center()
                                                            .child(
                                                                Icon::new(if v.met {
                                                                    IconName::Check
                                                                } else {
                                                                    IconName::TriangleAlert
                                                                })
                                                                .size(px(14.))
                                                                .text_color(tone),
                                                            ),
                                                    )
                                                    .child(
                                                        v_flex()
                                                            .gap(px(1.))
                                                            .child(
                                                                div()
                                                                    .text_size(px(13.))
                                                                    .font_semibold()
                                                                    .text_color(palette.text_primary)
                                                                    .child(v.label.clone()),
                                                            )
                                                            .child(
                                                                div()
                                                                    .text_size(px(11.5))
                                                                    .text_color(palette.text_muted)
                                                                    .child(v.desc.clone()),
                                                            ),
                                                    ),
                                            )
                                            .child(
                                                div()
                                                    .text_size(px(16.))
                                                    .font_bold()
                                                    .text_color(tone)
                                                    .child(v.value.clone()),
                                            )
                                    })),
                            )
                        }),
                )
            })
            // 底部说明与达标总结页脚
            .child(
                v_flex()
                    .w_full()
                    .pt_3p5()
                    .gap_1p5()
                    .border_t_1()
                    .border_color(palette.border.opacity(0.6))
                    .when_some(footer_hint_text, |col, hint| {
                        col.child(
                            div()
                                .text_size(px(12.))
                                .text_color(palette.text_muted)
                                .child(hint),
                        )
                    })
                    .child(
                        div()
                            .text_size(px(13.5))
                            .font_bold()
                            .text_color(if tp.all_met {
                                palette.success
                            } else {
                                palette.error
                            })
                            .child(status_summary_text),
                    )
                    .when(tp.is_fallback, |col| {
                        col.child(
                            div()
                                .text_size(px(11.5))
                                .text_color(palette.text_muted)
                                .child(
                                    if let Some(err) = self.profile_panel.trust_error.as_ref() {
                                        format!("连接站直连提示：{err}")
                                    } else {
                                        "说明：当前基于论坛公开统计推算；登录 Connect 后可查看精确 100 天考核指标。"
                                            .to_string()
                                    },
                                ),
                        )
                    }),
            )
            .into_any_element()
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

/// 将无符号整数格式化为带英文千分位逗号的字符串（如 `1570` -> `"1,570"`）。
fn format_with_commas(v: u32) -> String {
    let s = v.to_string();
    let bytes = s.as_bytes();
    let len = bytes.len();
    if len <= 3 {
        return s;
    }
    let mut out = String::with_capacity(len + len / 3);
    for (idx, &b) in bytes.iter().enumerate() {
        if idx > 0 && (len - idx).is_multiple_of(3) {
            out.push(',');
        }
        out.push(b as char);
    }
    out
}

/// 绘制信任等级活跃度矢量圆环（`96x96` px，从正上方 `-PI/2` 起顺时针绘制）。
fn render_tl_ring_canvas(ratio: f32, ring_color: Hsla, track_color: Hsla) -> AnyElement {
    let clamped = ratio.clamp(0.0, 1.0);
    canvas(
        |_, _, _| (),
        move |bounds: Bounds<Pixels>, _, window, _| {
            let bw = f32::from(bounds.size.width);
            let bh = f32::from(bounds.size.height);
            let r = (bw.min(bh) * 0.5 - 5.5).max(8.0);
            let cx_f = f32::from(bounds.origin.x) + bw * 0.5;
            let cy_f = f32::from(bounds.origin.y) + bh * 0.5;
            let stroke_w = px(7.5);
            let top = point(px(cx_f), px(cy_f - r));
            let bottom = point(px(cx_f), px(cy_f + r));
            let radii = point(px(r), px(r));

            // 背景轨道必须拆分为两段 180° 半圆弧，防止起终点重合导致路径退化
            let mut track_pb = PathBuilder::stroke(stroke_w);
            track_pb.move_to(top);
            track_pb.arc_to(radii, px(0.), false, true, bottom);
            track_pb.arc_to(radii, px(0.), false, true, top);
            if let Ok(path) = track_pb.build() {
                window.paint_path(path, track_color);
            }

            if clamped >= 0.999 {
                let mut ring_pb = PathBuilder::stroke(stroke_w);
                ring_pb.move_to(top);
                ring_pb.arc_to(radii, px(0.), false, true, bottom);
                ring_pb.arc_to(radii, px(0.), false, true, top);
                if let Ok(path) = ring_pb.build() {
                    window.paint_path(path, ring_color);
                }
            } else if clamped > 0.001 {
                let end_angle = -std::f32::consts::FRAC_PI_2
                    + clamped * std::f32::consts::TAU;
                let end_pt = point(
                    px(cx_f + r * end_angle.cos()),
                    px(cy_f + r * end_angle.sin()),
                );
                let mut ring_pb = PathBuilder::stroke(stroke_w);
                ring_pb.move_to(top);
                ring_pb.arc_to(radii, px(0.), clamped > 0.5, true, end_pt);
                if let Ok(path) = ring_pb.build() {
                    window.paint_path(path, ring_color);
                }
            }
        },
    )
    .size_full()
    .into_any_element()
}
