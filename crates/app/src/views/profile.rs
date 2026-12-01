//! 个人中心、他人的公开档案卡片与站内私信/书签/历史管理浮层。

use gpui_kit::{
    AnyElement, Context, InteractiveElement as _, IntoElement, MouseButton, ParentElement as _,
    StatefulInteractiveElement as _, Styled,
    assets::IconName as LucideIcon,
    component::{
        Disableable as _, Icon, IconName, Sizable as _, StyledExt as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        input::{Input, Textarea},
        v_flex,
    },
    div, prelude::FluentBuilder as _, px, rgba,
};
use linuxdo_core::time::format_relative_cn;
use linuxdo_discourse::TopicListItem;

use super::components::{format_compact_count, render_round_avatar};
use crate::{
    theme::{ClaudePalette, resolve_category_color},
    workspace::{ProfileTab, WorkspaceView},
};

impl WorkspaceView {
    /// 渲染个人中心 / 用户主页 / 私信中心模态面板。
    pub(crate) fn render_profile_overlay(
        &self,
        palette: &ClaudePalette,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if !self.profile_panel.open {
            return None;
        }
        let st = &self.profile_panel;
        let is_self = self
            .current_user
            .as_ref()
            .is_some_and(|u| u.username.eq_ignore_ascii_case(&st.target_username));

        let display_name = st
            .profile
            .as_ref()
            .and_then(|p| p.name.as_deref())
            .filter(|n| !n.trim().is_empty())
            .unwrap_or(&st.target_username);
        let avatar_url = st
            .profile
            .as_ref()
            .and_then(|p| p.avatar_url.as_deref());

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

        Some(
            div()
                .id("profile-backdrop")
                .absolute()
                .inset_0()
                .bg(rgba(0x0000006E))
                .flex()
                .items_center()
                .justify_center()
                .p_6()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|view, _, _, cx| {
                        view.close_profile_panel(cx);
                    }),
                )
                .child(
                    v_flex()
                        .id("profile-card")
                        .w(px(780.))
                        .max_w_full()
                        .max_h(px(660.))
                        .rounded(px(14.))
                        .bg(palette.surface1)
                        .border_1()
                        .border_color(palette.border_strong)
                        .overflow_hidden()
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        // 1. 顶部档案概览卡片
                        .child(
                            v_flex()
                                .p_4()
                                .gap_3()
                                .border_b_1()
                                .border_color(palette.border)
                                .child(
                                    h_flex()
                                        .items_start()
                                        .justify_between()
                                        .gap_3()
                                        .child(
                                            h_flex()
                                                .items_center()
                                                .gap_3()
                                                .min_w_0()
                                                .flex_1()
                                                .child(render_round_avatar(
                                                    avatar_url,
                                                    display_name,
                                                    px(54.),
                                                    palette,
                                                    Some(palette.accent.opacity(0.6)),
                                                    true,
                                                ))
                                                .child(
                                                    v_flex()
                                                        .min_w_0()
                                                        .flex_1()
                                                        .gap(px(3.))
                                                        .child(
                                                            h_flex()
                                                                .items_center()
                                                                .gap_2()
                                                                .flex_wrap()
                                                                .child(
                                                                    div()
                                                                        .text_size(px(17.5))
                                                                        .font_bold()
                                                                        .text_color(palette.text_primary)
                                                                        .child(display_name.to_string()),
                                                                )
                                                                .when_some(st.profile.as_ref(), |row, prof| {
                                                                    row.child(
                                                                        div()
                                                                            .px_2()
                                                                            .py(px(1.))
                                                                            .rounded_full()
                                                                            .bg(palette.accent_soft)
                                                                            .text_size(px(11.5))
                                                                            .text_color(palette.accent)
                                                                            .child(format!("TL{}", prof.trust_level)),
                                                                    )
                                                                    .when_some(prof.title.as_ref(), |r, t| {
                                                                        r.child(
                                                                            div()
                                                                                .px_2()
                                                                                .py(px(1.))
                                                                                .rounded_full()
                                                                                .bg(palette.surface2)
                                                                                .text_size(px(11.5))
                                                                                .text_color(palette.text_secondary)
                                                                                .child(t.clone()),
                                                                        )
                                                                    })
                                                                }),
                                                        )
                                                        .child(
                                                            div()
                                                                .text_size(px(12.5))
                                                                .text_color(palette.text_muted)
                                                                .child(format!("@{}", st.target_username)),
                                                        )
                                                        .when_some(
                                                            st.profile.as_ref().and_then(|p| p.bio_excerpt.as_ref()),
                                                            |col, bio| {
                                                                col.child(
                                                                    div()
                                                                        .text_size(px(13.))
                                                                        .text_color(palette.text_secondary)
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
                                                .gap_1p5()
                                                .child(
                                                    Button::new("profile-new-pm-btn")
                                                        .ghost()
                                                        .small()
                                                        .icon(LucideIcon::MessageSquare)
                                                        .label(if is_self { "发私信" } else { "联系 TA" })
                                                        .on_click(cx.listener(|view, _, window, cx| {
                                                            view.toggle_pm_composer(window, cx);
                                                        })),
                                                )
                                                .child(
                                                    Button::new("profile-close-btn")
                                                        .ghost()
                                                        .small()
                                                        .icon(IconName::Close)
                                                        .on_click(cx.listener(|view, _, _, cx| {
                                                            view.close_profile_panel(cx);
                                                        })),
                                                ),
                                        ),
                                )
                                .when_some(st.summary.as_ref(), |col, sum| {
                                    let read_hours = sum.time_read_secs / 3600;
                                    let stats = [
                                        ("已读帖子", format_compact_count(sum.posts_read_count)),
                                        ("主题 / 回帖", format!("{} / {}", sum.topic_count, sum.post_count)),
                                        ("获赞", format_compact_count(sum.likes_received)),
                                        ("活跃天数", format!("{} 天", sum.days_visited)),
                                        ("阅读时长", format!("{read_hours} 小时")),
                                    ];
                                    col.child(
                                        h_flex()
                                            .gap_2()
                                            .flex_wrap()
                                            .children(stats.into_iter().map(|(label, val)| {
                                                v_flex()
                                                    .flex_1()
                                                    .min_w(px(108.))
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
                                                            .text_size(px(14.5))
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
                                    .p_3p5()
                                    .gap_2()
                                    .bg(palette.background)
                                    .border_b_1()
                                    .border_color(palette.border)
                                    .child(
                                        div()
                                            .text_size(px(13.))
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
                        // 3. 页签条
                        .child(
                            h_flex()
                                .px_4()
                                .py_2()
                                .gap_1()
                                .flex_wrap()
                                .bg(palette.background)
                                .border_b_1()
                                .border_color(palette.border.opacity(0.65))
                                .children(tabs.into_iter().enumerate().map(|(idx, (tab, label))| {
                                    let active = st.active_tab == tab;
                                    div()
                                        .id(("profile-tab-btn", idx))
                                        .px_2p5()
                                        .py(px(4.))
                                        .rounded(px(7.))
                                        .cursor_pointer()
                                        .text_size(px(12.5))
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
                                        .on_click(cx.listener(move |view, _, _, cx| {
                                            view.switch_profile_tab(tab, cx);
                                        }))
                                        .child(label)
                                })),
                        )
                        // 4. 内容列表区
                        .child(
                            div()
                                .id("profile-list-scroll")
                                .flex_1()
                                .min_h(px(220.))
                                .max_h(px(360.))
                                .overflow_y_scroll()
                                .p_3p5()
                                .child(self.render_profile_tab_body(palette, cx)),
                        ),
                )
                .into_any_element(),
        )
    }

    fn render_profile_tab_body(
        &self,
        palette: &ClaudePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let st = &self.profile_panel;
        if st.loading_list {
            return v_flex()
                .py_8()
                .items_center()
                .gap_2()
                .text_size(px(13.5))
                .text_color(palette.text_muted)
                .child(Icon::new(IconName::LoaderCircle))
                .child("正在加载列表数据...")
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
                        .child("暂无书签记录")
                        .into_any_element();
                }
                v_flex()
                    .w_full()
                    .gap_2()
                    .children(st.bookmarks.iter().map(|bm| {
                        let tid = bm.topic_id.unwrap_or(bm.bookmarkable_id);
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
                                view.close_profile_panel(cx);
                                view.select_topic(tid, pno, cx);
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
                                view.close_profile_panel(cx);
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
                        .child("暂无本地浏览记录")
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
                                view.close_profile_panel(cx);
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
                        view.close_profile_panel(cx);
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
                        h_flex()
                            .items_center()
                            .gap_2()
                            .flex_shrink_0()
                            .text_size(px(12.))
                            .text_color(palette.text_muted)
                            .child(format!("{} 回", t.posts_count.saturating_sub(1)))
                            .child(format_relative_cn(&t.last_posted_at)),
                    )
            }))
            .into_any_element()
    }
}
