//! 中栏 Master 话题列表面板（对齐图 1 紧凑卡片 + 变高自适应行 + 已读/未读高对比度 + 触底无感自动翻页）。

use gpui_kit::{
    AnyElement, Context, Div, ElementId, Hsla, InteractiveElement as _, IntoElement, MouseButton,
    ParentElement as _, Stateful, StatefulInteractiveElement as _, Styled, Window,
    assets::IconName as LucideIcon,
    component::{
        Disableable as _, Icon, IconName, Sizable as _, StyledExt as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        input::Input,
        scroll::ScrollableElement as _,
        v_flex,
    },
    div, list, prelude::FluentBuilder as _, px,
};
use linuxdo_core::{
    settings::AppSettings,
    time::{TopicAgeBucket, format_relative_cn, format_topic_creation_time},
};
use linuxdo_discourse::{SiteCategory, TopPeriod, TopicFeedFilter, TopicListItem};
use linuxdo_richtext::apply_pangu_spacing;

use super::components::{build_text_tooltip, format_compact_count, render_round_avatar};
use crate::{
    theme::{ClaudePalette, resolve_category_color},
    workspace::{
        CfVerifyPhase, SettingsCategory, TopicInaccessibleKind, TopicTabLoadState,
        WorkspaceTabKind, WorkspaceView, format_topic_list_update_badge,
    },
};

/// 帖子列表卡片右上角未读提示形态。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TopicUnreadBadge {
    /// 追踪/关注话题或显式未读计数（强调色胶囊 `N`）。
    TrackedCount(u32),
    /// 普通已读话题产生的新增楼层计数（次级浅灰胶囊 `+N`）。
    RegularNewCount(u32),
    /// 尚未读过的全新话题（强调色小圆点）。
    UnseenDot,
}

/// 取话题在列表口径下的有效最高楼层号（兼容缺失 `highest_post_number` 的旧数据或回退构造）。
#[inline]
pub(crate) fn topic_effective_highest_post_number(topic: &TopicListItem) -> u32 {
    topic.highest_post_number.max(topic.posts_count)
}

/// 统一计算列表卡片右上角未读提示（静音帖返回 `None`，追踪未读显示 `N`，普通已读新增显示 `+N`，未看新帖显示蓝点）。
pub(crate) fn resolve_topic_unread_badge(topic: &TopicListItem) -> Option<TopicUnreadBadge> {
    if topic.notification_level == Some(0) {
        return None;
    }
    let tracked_unread = topic.unread_posts.max(topic.new_posts);
    if tracked_unread > 0 {
        return Some(TopicUnreadBadge::TrackedCount(tracked_unread));
    }
    if !topic.unseen
        && let Some(last_read) = topic.last_read_post_number.filter(|&n| n > 0)
    {
        let delta = topic_effective_highest_post_number(topic).saturating_sub(last_read);
        if delta > 0 {
            if topic.notification_level.is_some_and(|lvl| lvl >= 2) {
                return Some(TopicUnreadBadge::TrackedCount(delta));
            }
            return Some(TopicUnreadBadge::RegularNewCount(delta));
        }
    }
    if topic.unseen {
        Some(TopicUnreadBadge::UnseenDot)
    } else {
        None
    }
}

/// 判定帖子列表卡片是否应展示为“全楼层已读”次要灰色样式。
pub(crate) fn is_topic_fully_read(topic: &TopicListItem) -> bool {
    if topic.notification_level == Some(0) && topic.last_read_post_number.is_some() {
        return true;
    }
    !topic.unseen
        && topic.unread_posts == 0
        && topic.new_posts == 0
        && topic.last_read_post_number.unwrap_or(0)
            >= topic_effective_highest_post_number(topic).max(1)
}

/// 解析话题卡片的背景色、标题颜色与左侧选中指示条可见性。
/// 全楼层已读时即使当前仍选中，标题也立即使用灰色 `palette.text_muted`，
/// 同时保留 `palette.accent_soft` 背景和左侧 `palette.accent` 竖条区分选中态。
pub(crate) fn resolve_topic_card_chrome(
    palette: &ClaudePalette,
    is_selected: bool,
    dim_read: bool,
) -> (Hsla, Hsla, bool) {
    let card_bg = if is_selected {
        palette.accent_soft
    } else {
        palette.surface1
    };
    let title_color = if dim_read {
        palette.text_muted
    } else {
        palette.text_primary
    };
    (card_bg, title_color, is_selected)
}

/// 判定从话题列表点击卡片时，是否应优先切回已打开且缓存的标签页以保留阅读位置。
/// 仅当目标不是当前正显示的话题、已存在于 `open_tabs` 与 `topic_detail_cache`，
/// 且并非要跳转到缓存窗口之外的未读新楼层或指定目标楼层时返回 `true`。
#[allow(clippy::too_many_arguments)]
pub(crate) fn should_switch_to_cached_topic_tab(
    is_current_topic: bool,
    in_open_tabs: bool,
    cached_post_range: Option<(u32, u32)>,
    has_unread: bool,
    topic_posts_count: u32,
    last_read_post_number: Option<u32>,
    jump_post: Option<u32>,
) -> bool {
    if is_current_topic || !in_open_tabs {
        return false;
    }
    let Some((cached_first, cached_last)) = cached_post_range else {
        return false;
    };
    if let Some(target_post) = jump_post {
        return target_post >= cached_first && target_post <= cached_last;
    }
    if !has_unread {
        return true;
    }
    let required_unread_post = last_read_post_number
        .map(|lr| lr.saturating_add(1).min(topic_posts_count.max(1)))
        .unwrap_or(1);
    required_unread_post >= cached_first && required_unread_post <= cached_last
}

impl WorkspaceView {
    /// 渲染中栏 Master 话题流面板（全站搜索激活时切为内嵌全站搜索视图，退出零刷新恢复）。
    pub(crate) fn render_topic_list_panel(&self, cx: &mut Context<Self>) -> AnyElement {
        let palette = *cx.global::<ClaudePalette>();
        if self.search_overlay.open {
            return self.render_inline_global_search_panel(&palette, cx);
        }
        let filtered_len = self.filtered_indices.len();
        let show_search_bar = self.search_expanded || !self.search_query.trim().is_empty();

        let update_badge = format_topic_list_update_badge(self.pending_topic_list_update_count());

        v_flex()
            .size_full()
            .min_w_0()
            .min_h_0()
            .overflow_hidden()
            .bg(palette.background)
            .border_r_1()
            .border_color(palette.border)
            // 1. 常驻 46px 顶部工具栏（☰ + 聚合频道下拉 | 搜索切换 + 刷新/更新胶囊）
            .child(
                h_flex()
                    .h(px(46.))
                    .flex_shrink_0()
                    .px_2p5()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .bg(palette.background)
                    .border_b_1()
                    .border_color(palette.border)
                    .child(
                        h_flex()
                            .items_center()
                            .gap_1p5()
                            .flex_1()
                            .min_w_0()
                            .child(
                                Button::new("list-drawer-btn")
                                    .ghost()
                                    .small()
                                    .icon(IconName::Menu)
                                    .tooltip("展开全部分类与标签抽屉")
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        view.toggle_drawer(cx);
                                    })),
                            )
                            .child(
                                div()
                                    .id("feed-filter-trigger")
                                    .min_w_0()
                                    .px_2p5()
                                    .py_1()
                                    .rounded(px(8.))
                                    .cursor_pointer()
                                    .flex()
                                    .items_center()
                                    .gap_1()
                                    .bg(if self.feed_menu_open {
                                        palette.surface2
                                    } else {
                                        gpui_kit::rgba(0x00000000).into()
                                    })
                                    .hover(|s| s.bg(palette.surface2))
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        let next = !view.feed_menu_open;
                                        view.close_all_overlays(cx);
                                        view.feed_menu_open = next;
                                        cx.notify();
                                    }))
                                    .child(
                                        div()
                                            .min_w_0()
                                            .truncate()
                                            .text_size(px(15.))
                                            .font_semibold()
                                            .text_color(palette.text_primary)
                                            .child(self.feed_filter.display_name()),
                                    )
                                    .child(
                                        Icon::new(IconName::ChevronDown)
                                            .size(px(15.))
                                            .flex_shrink_0()
                                            .text_color(palette.text_secondary),
                                    ),
                            ),
                    )
                    .child(
                        h_flex()
                            .flex_shrink_0()
                            .items_center()
                            .gap_1()
                            .child(
                                Button::new("toggle-search-btn")
                                    .ghost()
                                    .small()
                                    .icon(IconName::Search)
                                    .tooltip("搜索本地列表或全站话题 (Ctrl+F)")
                                    .on_click(cx.listener(|view, _, window, cx| {
                                        view.toggle_search(window, cx);
                                    })),
                            )
                            .child(if let Some(badge_text) = update_badge {
                                h_flex()
                                    .id("list-refresh-btn")
                                    .flex_shrink_0()
                                    .h(px(24.))
                                    .px_2()
                                    .gap_1()
                                    .items_center()
                                    .rounded_full()
                                    .bg(palette.accent_soft)
                                    .border_1()
                                    .border_color(palette.accent.opacity(0.45))
                                    .cursor_pointer()
                                    .when(self.topics_loading, |el| el.opacity(0.55))
                                    .when(!self.topics_loading, |el| {
                                        el.hover(|s| {
                                            s.bg(palette.accent.opacity(0.18))
                                                .border_color(palette.accent.opacity(0.75))
                                        })
                                        .on_click(cx.listener(|view, _, _, cx| {
                                            view.refresh_topics_or_all_if_site_missing(cx);
                                        }))
                                    })
                                    .tooltip(build_text_tooltip(format!(
                                        "{badge_text}，点击刷新列表"
                                    )))
                                    .child(if self.topics_loading {
                                        crate::views::components::render_loading_spinner(
                                            "topic-list-new-badge-loading",
                                            px(12.5),
                                            Some(palette.accent),
                                        )
                                    } else {
                                        Icon::new(IconName::RefreshCw)
                                            .size(px(12.5))
                                            .flex_shrink_0()
                                            .text_color(palette.accent)
                                            .into_any_element()
                                    })
                                    .child(
                                        div()
                                            .text_size(px(11.5))
                                            .font_semibold()
                                            .text_color(palette.accent)
                                            .whitespace_nowrap()
                                            .child(badge_text),
                                    )
                                    .into_any_element()
                            } else {
                                Button::new("list-refresh-btn")
                                    .ghost()
                                    .small()
                                    .disabled(self.topics_loading)
                                    .icon(IconName::RefreshCw)
                                    .loading(self.topics_loading)
                                    .loading_icon(IconName::RefreshCw)
                                    .tooltip("刷新帖子列表")
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        view.refresh_topics_or_all_if_site_missing(cx);
                                    }))
                                    .into_any_element()
                            }),
                    ),
            )
            // 2. 按需展开的二合一搜索栏（输入实时过滤本地，回车或点右侧按钮全站搜索）
            .when(show_search_bar, |col| {
                col.child(
                    h_flex()
                        .px_3()
                        .py_2()
                        .gap_1p5()
                        .items_center()
                        .bg(palette.surface1)
                        .border_b_1()
                        .border_color(palette.border)
                        .child(
                            div().flex_1().min_w_0().child(
                                Input::new(&self.search_input)
                                    .prefix(Icon::new(IconName::Search).small())
                                    .cleanable(true),
                            ),
                        )
                        .child(
                            Button::new("topic-list-global-search-btn")
                                .ghost()
                                .small()
                                .icon(IconName::Search)
                                .label("全站")
                                .tooltip("打开全站高级搜索")
                                .on_click(cx.listener(|view, _, window, cx| {
                                    let q = view.search_query.clone();
                                    view.open_global_search_with_query(q, window, cx);
                                })),
                        ),
                )
            })
            // 3. 38px 快捷分类与激活标签胶囊行
            .child(self.render_category_chips_row(&palette, cx))
            // 3a. 热门排行时间粒度筛选行（仅在 Top 频道显示）
            .when(self.feed_filter == TopicFeedFilter::Top, |this| {
                this.child(
                    h_flex()
                        .w_full()
                        .px_2p5()
                        .py_1()
                        .items_center()
                        .gap_1()
                        .border_b_1()
                        .border_color(palette.border.opacity(0.65))
                        .bg(palette.background.opacity(0.55))
                        .child(
                            div()
                                .text_size(px(11.5))
                                .text_color(palette.text_muted)
                                .pr_1()
                                .child("榜单周期:"),
                        )
                        .children(TopPeriod::ALL.into_iter().enumerate().map(|(idx, period)| {
                            let active = self.top_period == period;
                            div()
                                .id(("top-period-chip", idx))
                                .px_2()
                                .py(px(2.))
                                .rounded_full()
                                .cursor_pointer()
                                .text_size(px(12.))
                                .bg(if active {
                                    palette.accent_soft
                                } else {
                                    palette.surface1
                                })
                                .border_1()
                                .border_color(if active {
                                    palette.accent.opacity(0.6)
                                } else {
                                    palette.border.opacity(0.75)
                                })
                                .text_color(if active {
                                    palette.accent
                                } else {
                                    palette.text_secondary
                                })
                                .when(active, |el| el.font_medium())
                                .hover(|s| s.bg(palette.surface2))
                                .on_click(cx.listener(move |view, _, _, cx| {
                                    view.select_top_period(period, cx);
                                }))
                                .child(period.display_name())
                        })),
                )
            })
            // 3b. P1 规则屏蔽轻提示条（统计已过滤关键字/用户数，并提供跳转管理入口）
            .when(
                self.app_settings.show_filtered_notice && self.blocked_filtered_count > 0,
                |this| {
                    let count = self.blocked_filtered_count;
                    this.child(
                        h_flex()
                            .mx_2p5()
                            .mt_1p5()
                            .px_2p5()
                            .py_1()
                            .rounded(px(8.))
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .bg(palette.surface1)
                            .border_1()
                            .border_color(palette.border.opacity(0.8))
                            .child(
                                h_flex()
                                    .items_center()
                                    .gap_1p5()
                                    .text_size(px(12.))
                                    .text_color(palette.text_muted)
                                    .child(Icon::new(LucideIcon::ShieldAlert).size(px(12.5)))
                                    .child(format!("已按屏蔽规则隐藏 {count} 篇话题")),
                            )
                            .child(
                                Button::new("manage-filter-rules-btn")
                                    .ghost()
                                    .xsmall()
                                    .label("管理规则")
                                    .tooltip("打开内容屏蔽与关键词规则设置")
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        view.settings_category = SettingsCategory::ContentFilter;
                                        view.open_settings_panel(cx);
                                    })),
                            ),
                    )
                },
            )
            // 4. Cloudflare 挑战提醒横幅
            .when(
                matches!(self.cf_verify_phase, CfVerifyPhase::AutoVerifying)
                    || self.cf_challenge_url.is_some(),
                |this| {
                    let auto_running =
                        matches!(self.cf_verify_phase, CfVerifyPhase::AutoVerifying);
                    this.child(
                        h_flex()
                            .mx_2p5()
                            .mt_2()
                            .px_3()
                            .py_2()
                            .gap_2()
                            .rounded(px(8.))
                            .items_center()
                            .justify_between()
                            .bg(if auto_running {
                                palette.accent_soft
                            } else {
                                palette.warning.opacity(0.14)
                            })
                            .border_1()
                            .border_color(if auto_running {
                                palette.accent.opacity(0.45)
                            } else {
                                palette.warning.opacity(0.4)
                            })
                            .child(
                                h_flex()
                                    .items_center()
                                    .gap_2()
                                    .min_w_0()
                                    .child(if auto_running {
                                        crate::views::components::render_loading_spinner(
                                            "cf-banner-auto-verifying",
                                            px(14.),
                                            Some(palette.accent),
                                        )
                                    } else {
                                        Icon::new(IconName::TriangleAlert)
                                            .small()
                                            .text_color(palette.warning)
                                            .into_any_element()
                                    })
                                    .child(
                                        div()
                                            .text_size(px(13.5))
                                            .text_color(palette.text_primary)
                                            .child(if auto_running {
                                                "正在后台自动静默过 CF 盾，请稍候..."
                                            } else {
                                                "需要完成 Cloudflare 安全校验后继续"
                                            }),
                                    ),
                            )
                            .child(
                                Button::new("banner-cf-btn")
                                    .primary()
                                    .small()
                                    .disabled(self.auth_in_flight)
                                    .label(if auto_running {
                                        "改用手动过盾"
                                    } else {
                                        "打开 WebView2 过盾"
                                    })
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        view.trigger_cf_shield_click(cx);
                                    })),
                            ),
                    )
                },
            )
            // 5. 紧凑圆角卡片虚拟列表 / 空态 / 加载态
            .child(if self.topics_loading && self.topics.is_empty() {
                v_flex()
                    .flex_1()
                    .items_center()
                    .justify_center()
                    .gap_2()
                    .text_size(px(14.5))
                    .text_color(palette.text_muted)
                    .child(crate::views::components::render_loading_spinner(
                        "topic-list-loading",
                        px(18.),
                        Some(palette.text_muted),
                    ))
                    .child(format!(
                        "正在从 {} 拉取真实话题列表...",
                        self.active_site.host()
                    ))
                    .into_any_element()
            } else if filtered_len == 0 {
                v_flex()
                    .flex_1()
                    .items_center()
                    .justify_center()
                    .gap_2()
                    .px_6()
                    .text_size(px(14.5))
                    .text_color(palette.text_muted)
                    .child(if self.cf_challenge_url.is_some() {
                        "触发 Cloudflare 验证，完成上方安全校验即可恢复"
                    } else if self.topics.is_empty() {
                        "当前视图暂无话题，请尝试切换分类、登录或刷新"
                    } else {
                        "没有匹配关键词的已加载话题"
                    })
                    .child(
                        Button::new("empty-reload-btn")
                            .ghost()
                            .small()
                            .icon(IconName::RefreshCw)
                            .label("重新加载")
                            .on_click(cx.listener(|view, _, _, cx| {
                                view.refresh_topics_or_all_if_site_missing(cx);
                            })),
                    )
                    .into_any_element()
            } else {
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .pt_2()
                    .overflow_hidden()
                    .child(
                        list(
                            self.topic_list_state.clone(),
                            cx.processor(Self::render_topic_row),
                        )
                        .size_full(),
                    )
                    .vertical_scrollbar(&self.topic_list_state)
                    .into_any_element()
            })
            // 6. 仅在自动续页加载中或加载失败时于底部展示轻量反馈，平时保持极简全高列表
            .when(self.topics_loading_more && !self.topics.is_empty(), |this| {
                this.child(
                    h_flex()
                        .px_3()
                        .py_1p5()
                        .items_center()
                        .justify_center()
                        .gap_1p5()
                        .border_t_1()
                        .border_color(palette.border)
                        .bg(palette.surface1)
                        .text_size(px(13.))
                        .text_color(palette.text_muted)
                        .child(crate::views::components::render_loading_spinner(
                            "topic-list-loading-more",
                            px(14.),
                            Some(palette.text_muted),
                        ))
                        .child("正在自动加载更多话题..."),
                )
            })
            .when(
                !self.topics_loading_more
                    && self.topics_load_more_failed
                    && self.has_more_topics
                    && !self.topics.is_empty(),
                |this| {
                    this.child(
                        h_flex()
                            .px_3()
                            .py_1p5()
                            .items_center()
                            .justify_between()
                            .border_t_1()
                            .border_color(palette.border)
                            .bg(palette.surface1)
                            .child(
                                div()
                                    .text_size(px(13.))
                                    .text_color(palette.error)
                                    .child("自动加载下一页未成功"),
                            )
                            .child(
                                Button::new("retry-more-topics-btn")
                                    .ghost()
                                    .small()
                                    .icon(IconName::RefreshCw)
                                    .label("点击重试")
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        view.load_next_topics_page(cx);
                                    })),
                            ),
                    )
                },
            )
            .into_any_element()
    }

    fn render_category_chips_row(
        &self,
        palette: &ClaudePalette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let all_active = self.selected_category_id.is_none() && self.selected_tag.is_none();
        let quick_cats = self.top_level_quick_categories.iter().take(4);

        h_flex()
            .h(px(38.))
            .flex_shrink_0()
            .px_2p5()
            .items_center()
            .gap_1p5()
            .overflow_hidden()
            .border_b_1()
            .border_color(palette.border)
            .bg(palette.background)
            .child(
                div()
                    .id("chip-cat-all")
                    .px_2p5()
                    .py(px(4.))
                    .rounded_full()
                    .cursor_pointer()
                    .flex_shrink_0()
                    .text_size(px(13.))
                    .bg(if all_active {
                        palette.accent_soft
                    } else {
                        palette.surface1
                    })
                    .text_color(if all_active {
                        palette.accent
                    } else {
                        palette.text_secondary
                    })
                    .when(all_active, |el| el.font_semibold())
                    .on_click(cx.listener(|view, _, _, cx| {
                        view.selected_tag = None;
                        view.select_category(None, cx);
                    }))
                    .child("全部"),
            )
            .children(quick_cats.map(|cat| {
                let cid = cat.id;
                let active = self.selected_category_id == Some(cid);
                let dot = resolve_category_color(&cat.color, palette.dark);
                div()
                    .id(("chip-cat", cid as usize))
                    .px_2p5()
                    .py(px(4.))
                    .rounded_full()
                    .cursor_pointer()
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .text_size(px(13.))
                    .bg(if active {
                        palette.accent_soft
                    } else {
                        palette.surface1
                    })
                    .text_color(if active {
                        palette.accent
                    } else {
                        palette.text_secondary
                    })
                    .when(active, |el| el.font_semibold())
                    .hover(|s| s.bg(palette.surface2))
                    .on_click(cx.listener(move |view, _, _, cx| {
                        view.select_category(Some(cid), cx);
                    }))
                    .child(div().w(px(7.)).h(px(7.)).rounded_full().bg(dot))
                    .child(cat.name.clone())
            }))
            .when_some(self.selected_tag.as_ref(), |row, tag| {
                let tag_clone = tag.clone();
                let display = tag.display_name().to_string();
                row.child(
                    div()
                        .id("chip-active-tag")
                        .px_2p5()
                        .py(px(4.))
                        .rounded_full()
                        .cursor_pointer()
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .gap_1()
                        .bg(palette.accent_soft)
                        .border_1()
                        .border_color(palette.accent.opacity(0.45))
                        .text_size(px(13.))
                        .text_color(palette.accent)
                        .on_click(cx.listener(move |view, _, _, cx| {
                            view.toggle_tag_item(tag_clone.clone(), cx);
                        }))
                        .child(format!("#{display} ×")),
                )
            })
            .child(
                div()
                    .id("chip-more-cats")
                    .ml_auto()
                    .px_2()
                    .py(px(4.))
                    .rounded_full()
                    .cursor_pointer()
                    .flex_shrink_0()
                    .text_size(px(14.))
                    .text_color(palette.text_muted)
                    .hover(|s| s.bg(palette.surface2))
                    .on_click(cx.listener(|view, _, _, cx| {
                        view.toggle_drawer(cx);
                    }))
                    .child("＋"),
            )
    }

    /// 渲染单张自适应高度的话题卡片，并在滚动临近尾部时自动续加载下一页。
    fn render_topic_row(
        &mut self,
        visible_pos: usize,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if visible_pos + 4 >= self.filtered_indices.len()
            && self.search_query.trim().is_empty()
            && self.has_more_topics
            && !self.topics_loading
            && !self.topics_loading_more
            && !self.topics_load_more_failed
            && !self.topics_auto_load_queued
        {
            self.topics_auto_load_queued = true;
            let weak = cx.weak_entity();
            cx.defer(move |cx| {
                let _ = weak.update(cx, |view, cx| {
                    view.topics_auto_load_queued = false;
                    view.load_next_topics_page(cx);
                });
            });
        }

        let Some(&topic_idx) = self.filtered_indices.get(visible_pos) else {
            return div().into_any_element();
        };
        let Some(topic) = self.topics.get(topic_idx) else {
            return div().into_any_element();
        };

        let palette = *cx.global::<ClaudePalette>();
        let topic_id = topic.id;
        let topic_highest_post = topic_effective_highest_post_number(topic);
        let topic_last_read = topic.last_read_post_number;
        let jump_post = topic.jump_post_number;
        let card_dom_seed = (topic_id as usize)
            .wrapping_mul(10_000)
            .wrapping_add(jump_post.unwrap_or(0) as usize);
        let is_selected = self.selected_topic_id == Some(topic_id);
        let inaccessible_kind = self.topic_inaccessible_kind(topic_id);
        let unread_badge = if inaccessible_kind.is_none() {
            resolve_topic_unread_badge(topic)
        } else {
            None
        };
        let has_unread = unread_badge.is_some();
        let is_fully_read = is_topic_fully_read(topic);
        let dim_read = is_fully_read || inaccessible_kind.is_some();
        let category = self.category_map.get(&topic.category_id);
        let compact_density = self.app_settings.compact_card_density;

        let card = render_topic_card_visual(
            ("compact-topic-card", card_dom_seed),
            topic,
            category,
            &self.app_settings,
            &palette,
            is_selected,
            dim_read,
            has_unread,
            inaccessible_kind,
        )
        .cursor_pointer()
        .when(!is_selected, |el| el.hover(|s| s.bg(palette.surface2)))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|view, _, window, cx| {
                view.focus_workspace_root(window, cx);
            }),
        )
        .on_click(cx.listener(move |view, _, window, cx| {
            view.focus_workspace_root(window, cx);
            let target_kind = WorkspaceTabKind::Topic(topic_id);
            let is_current_topic = view.selected_topic_id == Some(topic_id)
                && view.active_tab.as_ref() == Some(&target_kind);
            let is_inaccessible = view.topic_inaccessible_kind(topic_id).is_some();
            let tab_is_failed = view.open_tabs.iter().any(|t| {
                t.kind == target_kind && matches!(t.load_state, TopicTabLoadState::Failed(_))
            });
            let in_open_tabs = view.open_tabs.iter().any(|t| t.kind == target_kind);
            let cached = view.cached_topic_detail(topic_id);
            let cached_post_range = cached.and_then(|c| {
                Some((
                    c.rendered_posts.first()?.post.post_number,
                    c.rendered_posts.last()?.post.post_number,
                ))
            });
            let live_topic = view.topics.iter().find(|t| t.id == topic_id);
            let live_has_unread = live_topic
                .map(|t| resolve_topic_unread_badge(t).is_some())
                .unwrap_or(has_unread);
            let live_posts_count = live_topic
                .map(topic_effective_highest_post_number)
                .unwrap_or(topic_highest_post);
            let live_last_read = live_topic
                .and_then(|t| t.last_read_post_number)
                .or(topic_last_read);
            let effective_last_read = match (
                live_last_read,
                cached.and_then(|c| c.data.last_read_post_number),
            ) {
                (Some(a), Some(b)) => Some(a.max(b)),
                (a, b) => a.or(b),
            };
            if !is_inaccessible
                && !tab_is_failed
                && should_switch_to_cached_topic_tab(
                    is_current_topic,
                    in_open_tabs,
                    cached_post_range,
                    live_has_unread,
                    live_posts_count,
                    effective_last_read,
                    jump_post,
                )
            {
                view.switch_workspace_tab(target_kind, cx);
            } else {
                view.select_topic(topic_id, jump_post, cx);
            }
        }));

        div()
            .w_full()
            .px_2p5()
            .when(compact_density, |d| d.pb_1p5())
            .when(!compact_density, |d| d.pb_2p5())
            .child(card)
            .into_any_element()
    }
}

/// 共用话题卡片视觉渲染器（同时驱动中栏列表与设置中心实时预览）。
#[allow(clippy::too_many_arguments)]
pub(crate) fn render_topic_card_visual(
    dom_id: impl Into<ElementId>,
    topic: &TopicListItem,
    category: Option<&SiteCategory>,
    settings: &AppSettings,
    palette: &ClaudePalette,
    is_selected: bool,
    dim_read: bool,
    has_unread: bool,
    inaccessible_kind: Option<TopicInaccessibleKind>,
) -> Stateful<Div> {
    let category_name = category
        .map(|c| c.name.clone())
        .unwrap_or_else(|| "默认".to_string());
    let category_color = category
        .map(|c| resolve_category_color(&c.color, palette.dark))
        .unwrap_or(palette.accent);

    let author_display_name = topic
        .author_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(&topic.author_username);

    let replies_count = topic.posts_count.saturating_sub(1);
    let last_reply_rel = format_relative_cn(&topic.last_posted_at);
    let creation_badge = format_topic_creation_time(&topic.created_at);
    let reply_hot = !dim_read && (has_unread || replies_count >= 15);

    let compact_density = settings.compact_card_density;
    let title_px = f32::from(settings.card_title_font_size.clamp(13, 18));
    let title_line_h = (title_px * 1.42).round();
    let display_title = if settings.display_pangu_spacing {
        apply_pangu_spacing(&topic.title)
    } else {
        topic.title.clone()
    };
    let excerpt_text = if settings.show_topic_excerpt {
        topic.excerpt.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(|s| {
            if settings.display_pangu_spacing {
                apply_pangu_spacing(s)
            } else {
                s.to_string()
            }
        })
    } else {
        None
    };

    let show_meta_top_row = settings.show_topic_author_name || settings.show_topic_created_time;
    let show_any_stats = settings.show_topic_stats_views
        || settings.show_topic_stats_likes
        || settings.show_topic_stats_replies;
    let (card_bg, title_color, show_selected_bar) =
        resolve_topic_card_chrome(palette, is_selected, dim_read);

    v_flex()
        .id(dom_id)
        .relative()
        .w_full()
        .when(compact_density, |c| c.gap_2().px_3().py_2p5())
        .when(!compact_density, |c| c.gap_2p5().px_3p5().py_3p5())
        .rounded(px(10.))
        .bg(card_bg)
        .when(show_selected_bar, |card| {
            card.child(
                div()
                    .absolute()
                    .left(px(0.))
                    .top(px(12.))
                    .bottom(px(12.))
                    .w(px(3.))
                    .rounded_r_full()
                    .bg(palette.accent),
            )
        })
        // 上层：状态小标 + 自适应 1~2 行标题 + 右上角未读标记
        .child(
            h_flex()
                .w_full()
                .items_start()
                .justify_between()
                .gap_2()
                .child(
                    h_flex()
                        .flex_1()
                        .min_w_0()
                        .items_start()
                        .gap_1p5()
                        .when(topic.pinned, |row| {
                            row.child(
                                div().mt(px(3.)).flex_shrink_0().child(
                                    Icon::new(LucideIcon::Pin)
                                        .size(px(14.))
                                        .text_color(if dim_read {
                                            palette.text_muted
                                        } else {
                                            palette.accent
                                        }),
                                ),
                            )
                        })
                        .when(topic.has_accepted_answer, |row| {
                            row.child(
                                div().mt(px(3.)).flex_shrink_0().child(
                                    Icon::new(LucideIcon::SquareCheck)
                                        .size(px(15.))
                                        .text_color(if dim_read {
                                            palette.success.opacity(0.45)
                                        } else {
                                            palette.success
                                        }),
                                ),
                            )
                        })
                        .when(topic.closed, |row| {
                            row.child(
                                div().mt(px(3.)).flex_shrink_0().child(
                                    Icon::new(LucideIcon::Lock)
                                        .size(px(14.))
                                        .text_color(if dim_read {
                                            palette.text_muted
                                        } else {
                                            palette.text_secondary
                                        }),
                                ),
                            )
                        })
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_size(px(title_px))
                                .line_height(px(title_line_h))
                                .max_h(px(title_line_h * 2.0))
                                .overflow_hidden()
                                .when(!dim_read, |el| el.font_semibold())
                                .text_color(title_color)
                                .child(display_title),
                        ),
                )
                .when_some(topic.jump_post_number, |row, pno| {
                    row.child(
                        div()
                            .mt(px(2.))
                            .px_1p5()
                            .py(px(1.))
                            .flex_shrink_0()
                            .rounded(px(4.))
                            .bg(palette.surface2)
                            .border_1()
                            .border_color(palette.border.opacity(0.75))
                            .text_size(px(11.))
                            .text_color(palette.accent)
                            .child(format!("#{pno}")),
                    )
                })
                .when_some(inaccessible_kind, |row, kind| {
                    let (label, badge_color) = match kind {
                        TopicInaccessibleKind::DeletedOrNotFound => ("已删/失效", palette.error),
                        TopicInaccessibleKind::NoPermission => ("无权限", palette.warning),
                    };
                    row.child(
                        div()
                            .mt(px(2.))
                            .px_1p5()
                            .py(px(1.))
                            .flex_shrink_0()
                            .rounded(px(4.))
                            .bg(badge_color.opacity(0.14))
                            .border_1()
                            .border_color(badge_color.opacity(0.35))
                            .text_size(px(11.))
                            .font_medium()
                            .text_color(badge_color)
                            .child(label),
                    )
                })
                .when_some(
                    if has_unread && inaccessible_kind.is_none() {
                        resolve_topic_unread_badge(topic)
                    } else {
                        None
                    },
                    |row, badge| match badge {
                        TopicUnreadBadge::TrackedCount(count) => row.child(
                            div()
                                .mt(px(2.))
                                .px_1p5()
                                .py(px(1.))
                                .flex_shrink_0()
                                .rounded_full()
                                .bg(palette.accent_soft)
                                .text_size(px(11.5))
                                .font_semibold()
                                .text_color(palette.accent)
                                .child(count.to_string()),
                        ),
                        TopicUnreadBadge::RegularNewCount(count) => row.child(
                            div()
                                .mt(px(2.))
                                .px_1p5()
                                .py(px(1.))
                                .flex_shrink_0()
                                .rounded_full()
                                .bg(palette.surface2)
                                .border_1()
                                .border_color(palette.border.opacity(0.8))
                                .text_size(px(11.5))
                                .font_medium()
                                .text_color(palette.text_secondary)
                                .child(format!("+{count}")),
                        ),
                        TopicUnreadBadge::UnseenDot => row.child(
                            div()
                                .mt(px(6.))
                                .w(px(7.))
                                .h(px(7.))
                                .flex_shrink_0()
                                .rounded_full()
                                .bg(palette.accent),
                        ),
                    },
                ),
        )
        // 可选 2 行正文摘要
        .when_some(excerpt_text, |card, excerpt| {
            let excerpt_px = (title_px - 2.5).max(11.5);
            let excerpt_lh = (excerpt_px * 1.45).round();
            card.child(
                div()
                    .w_full()
                    .text_size(px(excerpt_px))
                    .line_height(px(excerpt_lh))
                    .max_h(px(excerpt_lh * 2.0))
                    .overflow_hidden()
                    .text_color(if dim_read {
                        palette.text_muted.opacity(0.75)
                    } else {
                        palette.text_muted
                    })
                    .child(excerpt),
            )
        })
        // 下层：可选 36px 圆形发帖人头像 + 右侧两小行（昵称+时间 / 板块+标签+统计）
        .child(
            h_flex()
                .w_full()
                .items_center()
                .gap_2p5()
                .when(settings.show_topic_avatar, |row| {
                    row.child(
                        div()
                            .opacity(if dim_read { 0.62 } else { 1.0 })
                            .child(render_round_avatar(
                                topic.author_avatar_url.as_deref(),
                                author_display_name,
                                px(36.),
                                palette,
                                None,
                                false,
                            )),
                    )
                })
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .gap(px(3.))
                        // 上小行：左 = 发帖人昵称，右 = 发帖时间着色 · 最后回复相对时间
                        .when(show_meta_top_row, |col| {
                            col.child(
                                h_flex()
                                    .w_full()
                                    .items_center()
                                    .justify_between()
                                    .gap_2()
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .truncate()
                                            .text_size(px(13.5))
                                            .when(!dim_read, |el| el.font_semibold())
                                            .text_color(if dim_read {
                                                palette.text_muted
                                            } else {
                                                palette.text_primary
                                            })
                                            .when(settings.show_topic_author_name, |el| {
                                                el.child(author_display_name.to_string())
                                            }),
                                    )
                                    .when(settings.show_topic_created_time, |row| {
                                        row.child(
                                            h_flex()
                                                .flex_shrink_0()
                                                .items_center()
                                                .gap_1()
                                                .text_size(px(12.5))
                                                .text_color(palette.text_muted)
                                                .map(|times| match creation_badge {
                                                    Some((ref age_text, bucket)) => {
                                                        let age_color = match bucket {
                                                            TopicAgeBucket::Today => palette.accent,
                                                            TopicAgeBucket::WithinWeek => {
                                                                palette.success
                                                            }
                                                            TopicAgeBucket::WithinMonth => {
                                                                palette.text_secondary
                                                            }
                                                            TopicAgeBucket::Older => {
                                                                palette.text_muted
                                                            }
                                                        };
                                                        let final_age_color = if dim_read {
                                                            age_color.opacity(0.65)
                                                        } else {
                                                            age_color
                                                        };
                                                        times
                                                            .child(
                                                                div()
                                                                    .text_color(final_age_color)
                                                                    .child(age_text.clone()),
                                                            )
                                                            .child("·")
                                                            .child(last_reply_rel)
                                                    }
                                                    None => times.child(last_reply_rel),
                                                }),
                                        )
                                    }),
                            )
                        })
                        // 下小行：左 = 8x8 板块小方色块/名称 + 纯文字 #标签，右 = 浏览/点赞/回复
                        .child(
                            h_flex()
                                .w_full()
                                .items_center()
                                .justify_between()
                                .gap_2()
                                .child(
                                    h_flex()
                                        .flex_1()
                                        .min_w_0()
                                        .items_center()
                                        .gap_1p5()
                                        .overflow_hidden()
                                        .when(settings.show_topic_category, |row| {
                                            row.child(
                                                h_flex()
                                                    .items_center()
                                                    .gap_1()
                                                    .flex_shrink_0()
                                                    .child(
                                                        div()
                                                            .w(px(8.))
                                                            .h(px(8.))
                                                            .rounded(px(2.))
                                                            .bg(if dim_read {
                                                                category_color.opacity(0.55)
                                                            } else {
                                                                category_color
                                                            }),
                                                    )
                                                    .child(
                                                        div()
                                                            .text_size(px(12.5))
                                                            .text_color(if dim_read {
                                                                palette.text_muted
                                                            } else {
                                                                palette.text_secondary
                                                            })
                                                            .child(category_name),
                                                    ),
                                            )
                                        })
                                        .when(settings.show_topic_tags, |row| {
                                            row.children(topic.tags.iter().take(4).map(|tag| {
                                                div()
                                                    .flex_shrink_0()
                                                    .text_size(px(12.5))
                                                    .text_color(palette.text_muted)
                                                    .child(format!("#{tag}"))
                                            }))
                                        }),
                                )
                                .when(show_any_stats, |row| {
                                    row.child(
                                        h_flex()
                                            .flex_shrink_0()
                                            .items_center()
                                            .gap_2()
                                            .text_size(px(12.5))
                                            .when(settings.show_topic_stats_views, |stats| {
                                                stats.child(
                                                    h_flex()
                                                        .items_center()
                                                        .gap_0p5()
                                                        .text_color(palette.text_muted)
                                                        .child(
                                                            Icon::new(LucideIcon::Eye)
                                                                .size(px(13.)),
                                                        )
                                                        .child(format_compact_count(topic.views)),
                                                )
                                            })
                                            .when(settings.show_topic_stats_likes, |stats| {
                                                stats.child(
                                                    h_flex()
                                                        .items_center()
                                                        .gap_0p5()
                                                        .text_color(palette.text_muted)
                                                        .child(
                                                            Icon::new(LucideIcon::Heart)
                                                                .size(px(13.)),
                                                        )
                                                        .child(format_compact_count(
                                                            topic.like_count,
                                                        )),
                                                )
                                            })
                                            .when(settings.show_topic_stats_replies, |stats| {
                                                stats.child(
                                                    h_flex()
                                                        .items_center()
                                                        .gap_0p5()
                                                        .text_color(if reply_hot {
                                                            palette.accent
                                                        } else {
                                                            palette.text_muted
                                                        })
                                                        .child(
                                                            Icon::new(LucideIcon::MessageSquare)
                                                                .size(px(13.)),
                                                        )
                                                        .child(format_compact_count(replies_count)),
                                                )
                                            }),
                                    )
                                }),
                        ),
                ),
        )
}

#[cfg(test)]
mod tests {
    use linuxdo_discourse::TopicListItem;

    use super::{
        TopicUnreadBadge, is_topic_fully_read, resolve_topic_card_chrome,
        resolve_topic_unread_badge, should_switch_to_cached_topic_tab,
    };
    use crate::theme::ClaudePalette;

    fn sample_topic(posts_count: u32, last_read: Option<u32>, unread: u32) -> TopicListItem {
        TopicListItem {
            id: 42,
            title: "测试帖子".to_string(),
            slug: "test-topic".to_string(),
            category_id: 1,
            posts_count,
            reply_count: posts_count.saturating_sub(1),
            views: 100,
            like_count: 5,
            excerpt: None,
            created_at: "2026-01-01T00:00:00Z".to_string(),
            last_posted_at: "2026-01-01T01:00:00Z".to_string(),
            bumped_at: None,
            author_username: "tester".to_string(),
            author_name: Some("Tester".to_string()),
            author_avatar_url: None,
            op_username: None,
            last_poster_username: None,
            pinned: false,
            closed: false,
            archived: false,
            unseen: false,
            unread_posts: unread,
            new_posts: 0,
            last_read_post_number: last_read,
            highest_post_number: posts_count,
            notification_level: None,
            has_accepted_answer: false,
            tags: Vec::new(),
            jump_post_number: None,
        }
    }

    #[test]
    fn fully_read_topic_dims_even_when_selected_and_keeps_selection_chrome() {
        let fully_read = sample_topic(12, Some(12), 0);
        assert!(is_topic_fully_read(&fully_read));

        let unread = sample_topic(12, Some(10), 2);
        assert!(!is_topic_fully_read(&unread));

        for dark in [false, true] {
            let palette = ClaudePalette::resolve(dark);
            let (bg, title_color, show_bar) =
                resolve_topic_card_chrome(&palette, true, is_topic_fully_read(&fully_read));
            assert_eq!(bg, palette.accent_soft);
            assert_eq!(title_color, palette.text_muted);
            assert!(show_bar);

            let (bg_unread, title_unread, show_bar_unread) =
                resolve_topic_card_chrome(&palette, true, is_topic_fully_read(&unread));
            assert_eq!(bg_unread, palette.accent_soft);
            assert_eq!(title_unread, palette.text_primary);
            assert!(show_bar_unread);
        }
    }

    #[test]
    fn switches_to_cached_topic_tab_only_when_safe_to_preserve_reading_position() {
        // 已打开且已缓存、无未读、且不是当前正在看的标签页 -> 优先切回保留滚动位置
        assert!(should_switch_to_cached_topic_tab(
            false,
            true,
            Some((1, 20)),
            false,
            20,
            Some(20),
            None,
        ));

        // 未读楼层起点仍在缓存区间内（例如读到第 10 楼、缓存含 1..=20） -> 切回保留阅读位置
        assert!(should_switch_to_cached_topic_tab(
            false,
            true,
            Some((1, 20)),
            true,
            30,
            Some(10),
            None,
        ));

        // 列表带 jump_post 且落入缓存范围内 -> 切回标签页（由切回逻辑增量检查新回复）
        assert!(should_switch_to_cached_topic_tab(
            false,
            true,
            Some((1, 20)),
            true,
            25,
            Some(15),
            Some(18),
        ));

        // 明确要跳转到缓存外新楼层（21 > 20） -> 回退 select_topic 重新定位
        assert!(!should_switch_to_cached_topic_tab(
            false,
            true,
            Some((1, 20)),
            true,
            25,
            Some(20),
            None,
        ));
        assert!(!should_switch_to_cached_topic_tab(
            false,
            true,
            Some((1, 20)),
            true,
            25,
            Some(20),
            Some(24),
        ));

        // 缓存窗口未覆盖前序目标楼层（例如缓存仅 21..=40 但 jump_post = 5） -> 回退 select_topic
        assert!(!should_switch_to_cached_topic_tab(
            false,
            true,
            Some((21, 40)),
            false,
            40,
            Some(40),
            Some(5),
        ));

        // 当前正选中该标签页、未在 open_tabs、或无缓存 -> 回退 select_topic
        assert!(!should_switch_to_cached_topic_tab(
            true,
            true,
            Some((1, 20)),
            false,
            20,
            Some(20),
            None,
        ));
        assert!(!should_switch_to_cached_topic_tab(
            false,
            false,
            Some((1, 20)),
            false,
            20,
            Some(20),
            None,
        ));
        assert!(!should_switch_to_cached_topic_tab(
            false,
            true,
            None,
            false,
            20,
            Some(20),
            None,
        ));
    }

    #[test]
    fn resolve_topic_unread_badge_and_dimming_cover_option2_matrix() {
        // 1. 静音未读帖：不显示角标且未读完不灰显；静音且已有已读记录：不显示角标且灰显
        let mut muted_unseen = sample_topic(8, None, 3);
        muted_unseen.unseen = true;
        muted_unseen.notification_level = Some(0);
        assert_eq!(resolve_topic_unread_badge(&muted_unseen), None);
        assert!(!is_topic_fully_read(&muted_unseen));

        let mut muted_read_with_new = sample_topic(8, Some(5), 3);
        muted_read_with_new.notification_level = Some(0);
        assert_eq!(resolve_topic_unread_badge(&muted_read_with_new), None);
        assert!(is_topic_fully_read(&muted_read_with_new));

        // 2. 追踪帖显式 unread_posts > 0 或 new_posts > 0 -> TrackedCount
        let tracked_unread = sample_topic(15, Some(10), 5);
        assert_eq!(
            resolve_topic_unread_badge(&tracked_unread),
            Some(TopicUnreadBadge::TrackedCount(5))
        );
        assert!(!is_topic_fully_read(&tracked_unread));

        let mut tracked_new_only = sample_topic(15, None, 0);
        tracked_new_only.new_posts = 4;
        tracked_new_only.notification_level = Some(2);
        assert_eq!(
            resolve_topic_unread_badge(&tracked_new_only),
            Some(TopicUnreadBadge::TrackedCount(4))
        );
        assert!(!is_topic_fully_read(&tracked_new_only));

        // 3. 追踪/关注 (>= 2) 即使服务端 unread_posts=0，只要 highest > last_read 也显示 TrackedCount
        let mut watching_delta = sample_topic(10, Some(10), 0);
        watching_delta.highest_post_number = 14;
        watching_delta.notification_level = Some(3);
        assert_eq!(
            resolve_topic_unread_badge(&watching_delta),
            Some(TopicUnreadBadge::TrackedCount(4))
        );
        assert!(!is_topic_fully_read(&watching_delta));

        // 4. 选项 2 核心：普通 Regular(1) 或 None 已读帖有新增楼层 -> 次级 RegularNewCount(N) 且不灰显
        let mut regular_new = sample_topic(12, Some(8), 0);
        regular_new.notification_level = Some(1);
        assert_eq!(
            resolve_topic_unread_badge(&regular_new),
            Some(TopicUnreadBadge::RegularNewCount(4))
        );
        assert!(!is_topic_fully_read(&regular_new));

        let mut deleted_floor_regular = sample_topic(10, Some(10), 0);
        deleted_floor_regular.highest_post_number = 12;
        deleted_floor_regular.notification_level = Some(1);
        assert_eq!(
            resolve_topic_unread_badge(&deleted_floor_regular),
            Some(TopicUnreadBadge::RegularNewCount(2))
        );
        assert!(!is_topic_fully_read(&deleted_floor_regular));

        // 5. 全新未看 -> UnseenDot；全楼层已读 -> 无角标且灰显
        let mut unseen = sample_topic(5, None, 0);
        unseen.unseen = true;
        assert_eq!(
            resolve_topic_unread_badge(&unseen),
            Some(TopicUnreadBadge::UnseenDot)
        );
        assert!(!is_topic_fully_read(&unseen));

        let mut fully_read = sample_topic(10, Some(12), 0);
        fully_read.highest_post_number = 12;
        fully_read.notification_level = Some(1);
        assert_eq!(resolve_topic_unread_badge(&fully_read), None);
        assert!(is_topic_fully_read(&fully_read));
    }
}
