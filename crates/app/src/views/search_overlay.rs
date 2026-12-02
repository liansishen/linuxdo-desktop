//! 全站搜索模态层：支持关键词检索、常用高级语法快捷插入、类型过滤与直达帖子楼层。

use gpui_kit::{
    AnyElement, Context, InteractiveElement as _, IntoElement, MouseButton, ParentElement as _,
    StatefulInteractiveElement as _, Styled,
    component::{
        Disableable as _, Icon, IconName, Sizable as _, StyledExt as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        input::Input,
        v_flex,
    },
    div, prelude::FluentBuilder as _, px, rgba,
};
use linuxdo_core::time::format_relative_cn;

use super::components::render_round_avatar;
use crate::{
    theme::{ClaudePalette, resolve_category_color},
    workspace::{
        SearchSortOrder, SearchStatusFilter, SearchTimeRange, WorkspaceView,
    },
};

impl WorkspaceView {
    /// 渲染全站搜索浮层（调用真实 `/search.json`）。
    pub(crate) fn render_search_overlay(
        &self,
        palette: &ClaudePalette,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if !self.search_overlay.open {
            return None;
        }
        let state = &self.search_overlay;
        let author_val = self.search_author_input.read(cx).value();
        let tag_val = self.search_tag_input.read(cx).value();
        let active_filter_count = usize::from(state.sort_order != SearchSortOrder::Relevance)
            + usize::from(state.status_filter.is_some())
            + usize::from(state.time_range.is_some())
            + usize::from(state.in_title_only)
            + usize::from(state.category_slug.is_some())
            + usize::from(!author_val.trim().is_empty())
            + usize::from(!tag_val.trim().is_empty());
        let search_history = self.local_state.search_history.clone();

        const TYPE_FILTERS: [(Option<&'static str>, &str); 3] =
            [(None, "全部"), (Some("post"), "仅帖子"), (Some("user"), "仅用户")];
        const SORT_OPTIONS: [SearchSortOrder; 5] = [
            SearchSortOrder::Relevance,
            SearchSortOrder::Latest,
            SearchSortOrder::Likes,
            SearchSortOrder::Views,
            SearchSortOrder::LatestTopic,
        ];
        const STATUS_OPTIONS: [Option<SearchStatusFilter>; 5] = [
            None,
            Some(SearchStatusFilter::Solved),
            Some(SearchStatusFilter::Unsolved),
            Some(SearchStatusFilter::Open),
            Some(SearchStatusFilter::Closed),
        ];
        const TIME_OPTIONS: [Option<SearchTimeRange>; 4] = [
            None,
            Some(SearchTimeRange::Last7Days),
            Some(SearchTimeRange::Last30Days),
            Some(SearchTimeRange::LastYear),
        ];

        Some(
            div()
                .id("search-overlay-backdrop")
                .absolute()
                .inset_0()
                .bg(rgba(0x0000006E))
                .flex()
                .items_start()
                .justify_center()
                .pt(px(56.))
                .px_6()
                .on_scroll(|_, _, cx| cx.stop_propagation())
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|view, _, _, cx| {
                        view.close_search_overlay(cx);
                    }),
                )
                .child(
                    v_flex()
                        .id("search-overlay-card")
                        .w(px(740.))
                        .max_w_full()
                        .max_h(px(620.))
                        .rounded(px(14.))
                        .bg(palette.surface1)
                        .border_1()
                        .border_color(palette.border_strong)
                        .overflow_hidden()
                        .on_scroll(|_, _, cx| cx.stop_propagation())
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        // 1. 顶部搜索框
                        .child(
                            h_flex()
                                .p_3()
                                .gap_2()
                                .items_center()
                                .border_b_1()
                                .border_color(palette.border)
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .child(
                                            Input::new(&self.global_search_input)
                                                .prefix(Icon::new(IconName::Search).small())
                                                .cleanable(true),
                                        ),
                                )
                                .child(
                                    Button::new("global-search-go-btn")
                                        .primary()
                                        .small()
                                        .disabled(state.loading)
                                        .label(if state.loading { "搜索中" } else { "搜索" })
                                        .on_click(cx.listener(|view, _, _, cx| {
                                            view.execute_global_search(1, cx);
                                        })),
                                )
                                .child(
                                    Button::new("global-search-close-btn")
                                        .ghost()
                                        .small()
                                        .icon(IconName::Close)
                                        .tooltip("关闭全站搜索 (Esc)")
                                        .on_click(cx.listener(|view, _, _, cx| {
                                            view.close_search_overlay(cx);
                                        })),
                                ),
                        )
                        // 2. 类型过滤 + 高级筛选开关与重置按钮
                        .child(
                            h_flex()
                                .px_3p5()
                                .py_2()
                                .items_center()
                                .justify_between()
                                .flex_wrap()
                                .gap_2()
                                .bg(palette.background)
                                .border_b_1()
                                .border_color(palette.border.opacity(0.6))
                                .child(
                                    h_flex()
                                        .items_center()
                                        .gap_1()
                                        .children(TYPE_FILTERS.into_iter().enumerate().map(|(idx, (tf, label))| {
                                            let active = state.type_filter == tf;
                                            div()
                                                .id(("search-type-tab", idx))
                                                .px_2p5()
                                                .py(px(3.))
                                                .rounded(px(6.))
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
                                                    view.set_search_type_filter(tf, cx);
                                                }))
                                                .child(label)
                                        })),
                                )
                                .child(
                                    h_flex()
                                        .items_center()
                                        .gap_1p5()
                                        .when(active_filter_count > 0, |row| {
                                            row.child(
                                                Button::new("search-reset-filters-btn")
                                                    .ghost()
                                                    .small()
                                                    .label("重置筛选")
                                                    .tooltip("清空全部高级筛选条件")
                                                    .on_click(cx.listener(|view, _, window, cx| {
                                                        view.reset_search_filters(window, cx);
                                                    })),
                                            )
                                        })
                                        .child(
                                            Button::new("search-toggle-adv-btn")
                                                .ghost()
                                                .small()
                                                .label(if active_filter_count > 0 {
                                                    format!("高级筛选 ({active_filter_count})")
                                                } else if state.advanced_open {
                                                    "收起筛选".to_string()
                                                } else {
                                                    "高级筛选".to_string()
                                                })
                                                .tooltip("展开/收起排序、状态、时间、作者与标签过滤")
                                                .on_click(cx.listener(|view, _, _, cx| {
                                                    view.toggle_search_advanced(cx);
                                                })),
                                        ),
                                ),
                        )
                        // 2b. 高级筛选可折叠面板
                        .when(state.advanced_open, |card| {
                            card.child(
                                v_flex()
                                    .w_full()
                                    .px_3p5()
                                    .py_2p5()
                                    .gap_2()
                                    .bg(palette.background.opacity(0.7))
                                    .border_b_1()
                                    .border_color(palette.border.opacity(0.65))
                                    // 排序
                                    .child(
                                        h_flex()
                                            .items_center()
                                            .flex_wrap()
                                            .gap_1p5()
                                            .child(
                                                div()
                                                    .w(px(56.))
                                                    .text_size(px(12.))
                                                    .text_color(palette.text_muted)
                                                    .child("排序:"),
                                            )
                                            .children(SORT_OPTIONS.into_iter().enumerate().map(|(idx, ord)| {
                                                let active = state.sort_order == ord;
                                                div()
                                                    .id(("search-sort-chip", idx))
                                                    .px_2()
                                                    .py(px(2.))
                                                    .rounded_full()
                                                    .cursor_pointer()
                                                    .text_size(px(12.))
                                                    .bg(if active { palette.accent_soft } else { palette.surface1 })
                                                    .border_1()
                                                    .border_color(if active { palette.accent.opacity(0.6) } else { palette.border.opacity(0.7) })
                                                    .text_color(if active { palette.accent } else { palette.text_secondary })
                                                    .on_click(cx.listener(move |view, _, _, cx| {
                                                        view.set_search_sort_order(ord, cx);
                                                    }))
                                                    .child(ord.label())
                                            })),
                                    )
                                    // 状态 + 仅标题
                                    .child(
                                        h_flex()
                                            .items_center()
                                            .flex_wrap()
                                            .gap_1p5()
                                            .child(
                                                div()
                                                    .w(px(56.))
                                                    .text_size(px(12.))
                                                    .text_color(palette.text_muted)
                                                    .child("状态:"),
                                            )
                                            .children(STATUS_OPTIONS.into_iter().enumerate().map(|(idx, st)| {
                                                let active = state.status_filter == st;
                                                let label = st.map_or("不限", SearchStatusFilter::label);
                                                div()
                                                    .id(("search-status-chip", idx))
                                                    .px_2()
                                                    .py(px(2.))
                                                    .rounded_full()
                                                    .cursor_pointer()
                                                    .text_size(px(12.))
                                                    .bg(if active { palette.accent_soft } else { palette.surface1 })
                                                    .border_1()
                                                    .border_color(if active { palette.accent.opacity(0.6) } else { palette.border.opacity(0.7) })
                                                    .text_color(if active { palette.accent } else { palette.text_secondary })
                                                    .on_click(cx.listener(move |view, _, _, cx| {
                                                        view.set_search_status_filter(st, cx);
                                                    }))
                                                    .child(label)
                                            }))
                                            .child(
                                                div()
                                                    .id("search-in-title-chip")
                                                    .ml_2()
                                                    .px_2()
                                                    .py(px(2.))
                                                    .rounded_full()
                                                    .cursor_pointer()
                                                    .text_size(px(12.))
                                                    .bg(if state.in_title_only { palette.accent_soft } else { palette.surface1 })
                                                    .border_1()
                                                    .border_color(if state.in_title_only { palette.accent.opacity(0.6) } else { palette.border.opacity(0.7) })
                                                    .text_color(if state.in_title_only { palette.accent } else { palette.text_secondary })
                                                    .on_click(cx.listener(|view, _, _, cx| {
                                                        view.toggle_search_in_title_only(cx);
                                                    }))
                                                    .child("仅搜标题"),
                                            ),
                                    )
                                    // 时间范围
                                    .child(
                                        h_flex()
                                            .items_center()
                                            .flex_wrap()
                                            .gap_1p5()
                                            .child(
                                                div()
                                                    .w(px(56.))
                                                    .text_size(px(12.))
                                                    .text_color(palette.text_muted)
                                                    .child("时间:"),
                                            )
                                            .children(TIME_OPTIONS.into_iter().enumerate().map(|(idx, range)| {
                                                let active = state.time_range == range;
                                                let label = range.map_or("不限", SearchTimeRange::label);
                                                div()
                                                    .id(("search-time-chip", idx))
                                                    .px_2()
                                                    .py(px(2.))
                                                    .rounded_full()
                                                    .cursor_pointer()
                                                    .text_size(px(12.))
                                                    .bg(if active { palette.accent_soft } else { palette.surface1 })
                                                    .border_1()
                                                    .border_color(if active { palette.accent.opacity(0.6) } else { palette.border.opacity(0.7) })
                                                    .text_color(if active { palette.accent } else { palette.text_secondary })
                                                    .on_click(cx.listener(move |view, _, _, cx| {
                                                        view.set_search_time_range(range, cx);
                                                    }))
                                                    .child(label)
                                            })),
                                    )
                                    // 作者与标签输入
                                    .child(
                                        h_flex()
                                            .items_center()
                                            .gap_2()
                                            .child(
                                                div()
                                                    .w(px(56.))
                                                    .text_size(px(12.))
                                                    .text_color(palette.text_muted)
                                                    .child("作者/签:"),
                                            )
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .min_w(px(140.))
                                                    .child(Input::new(&self.search_author_input).cleanable(true)),
                                            )
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .min_w(px(140.))
                                                    .child(Input::new(&self.search_tag_input).cleanable(true)),
                                            )
                                            .child(
                                                Button::new("search-apply-adv-btn")
                                                    .ghost()
                                                    .small()
                                                    .label("应用")
                                                    .on_click(cx.listener(|view, _, _, cx| {
                                                        view.execute_global_search(1, cx);
                                                    })),
                                            ),
                                    )
                                    // 快捷板块芯片
                                    .when(!self.top_level_quick_categories.is_empty(), |col| {
                                        col.child(
                                            h_flex()
                                                .items_center()
                                                .flex_wrap()
                                                .gap_1p5()
                                                .child(
                                                    div()
                                                        .w(px(56.))
                                                        .text_size(px(12.))
                                                        .text_color(palette.text_muted)
                                                        .child("板块:"),
                                                )
                                                .child(
                                                    div()
                                                        .id("search-cat-all")
                                                        .px_2()
                                                        .py(px(2.))
                                                        .rounded_full()
                                                        .cursor_pointer()
                                                        .text_size(px(12.))
                                                        .bg(if state.category_slug.is_none() { palette.accent_soft } else { palette.surface1 })
                                                        .border_1()
                                                        .border_color(if state.category_slug.is_none() { palette.accent.opacity(0.6) } else { palette.border.opacity(0.7) })
                                                        .text_color(if state.category_slug.is_none() { palette.accent } else { palette.text_secondary })
                                                        .on_click(cx.listener(|view, _, _, cx| {
                                                            view.set_search_category_slug(None, cx);
                                                        }))
                                                        .child("全部"),
                                                )
                                                .children(self.top_level_quick_categories.iter().take(7).enumerate().map(|(idx, cat)| {
                                                    let slug = cat.slug.clone();
                                                    let active = state.category_slug.as_deref() == Some(slug.as_str());
                                                    let dot_color = resolve_category_color(&cat.color, palette.dark);
                                                    h_flex()
                                                        .id(("search-cat-chip", idx))
                                                        .items_center()
                                                        .gap_1()
                                                        .px_2()
                                                        .py(px(2.))
                                                        .rounded_full()
                                                        .cursor_pointer()
                                                        .text_size(px(12.))
                                                        .bg(if active { palette.accent_soft } else { palette.surface1 })
                                                        .border_1()
                                                        .border_color(if active { palette.accent.opacity(0.6) } else { palette.border.opacity(0.7) })
                                                        .text_color(if active { palette.accent } else { palette.text_secondary })
                                                        .on_click(cx.listener(move |view, _, _, cx| {
                                                            let target = if view.search_overlay.category_slug.as_deref() == Some(slug.as_str()) {
                                                                None
                                                            } else {
                                                                Some(slug.clone())
                                                            };
                                                            view.set_search_category_slug(target, cx);
                                                        }))
                                                        .child(div().w(px(6.)).h(px(6.)).rounded_full().bg(dot_color))
                                                        .child(cat.name.clone())
                                                })),
                                        )
                                    }),
                            )
                        })
                        // 3. 结果列表 / 最近搜索历史
                        .child(
                            div()
                                .id("global-search-results-scroll")
                                .flex_1()
                                .min_h(px(200.))
                                .max_h(px(460.))
                                .overflow_y_scroll()
                                .p_3()
                                .child(if state.loading {
                                    v_flex()
                                        .py_10()
                                        .items_center()
                                        .gap_2()
                                        .text_size(px(13.5))
                                        .text_color(palette.text_muted)
                                        .child(Icon::new(IconName::LoaderCircle))
                                        .child("正在检索 Linux.do 全站索引...")
                                        .into_any_element()
                                } else if state.posts.is_empty() && state.users.is_empty() {
                                    if state.last_query.is_empty() && !search_history.is_empty() {
                                        v_flex()
                                            .w_full()
                                            .gap_2p5()
                                            .child(
                                                h_flex()
                                                    .w_full()
                                                    .items_center()
                                                    .justify_between()
                                                    .child(
                                                        div()
                                                            .text_size(px(12.5))
                                                            .font_medium()
                                                            .text_color(palette.text_secondary)
                                                            .child("最近搜索"),
                                                    )
                                                    .child(
                                                        Button::new("search-clear-history-btn")
                                                            .ghost()
                                                            .xsmall()
                                                            .label("清空历史")
                                                            .on_click(cx.listener(|view, _, _, cx| {
                                                                view.clear_search_history_now(cx);
                                                            })),
                                                    ),
                                            )
                                            .child(
                                                h_flex()
                                                    .flex_wrap()
                                                    .gap_2()
                                                    .children(search_history.into_iter().enumerate().map(|(idx, hist)| {
                                                        let hist_apply = hist.clone();
                                                        let hist_remove = hist.clone();
                                                        h_flex()
                                                            .id(("search-history-item", idx))
                                                            .items_center()
                                                            .gap_1p5()
                                                            .pl_2p5()
                                                            .pr_1p5()
                                                            .py_1()
                                                            .rounded_full()
                                                            .cursor_pointer()
                                                            .bg(palette.background)
                                                            .border_1()
                                                            .border_color(palette.border.opacity(0.85))
                                                            .hover(|s| s.border_color(palette.accent))
                                                            .on_click(cx.listener(move |view, _, window, cx| {
                                                                view.apply_search_history_item(
                                                                    hist_apply.clone(),
                                                                    window,
                                                                    cx,
                                                                );
                                                            }))
                                                            .child(
                                                                Icon::new(IconName::Search)
                                                                    .size(px(11.5))
                                                                    .text_color(palette.text_muted),
                                                            )
                                                            .child(
                                                                div()
                                                                    .max_w(px(220.))
                                                                    .truncate()
                                                                    .text_size(px(12.5))
                                                                    .text_color(palette.text_primary)
                                                                    .child(hist),
                                                            )
                                                            .child(
                                                                div()
                                                                    .id(("search-history-del", idx))
                                                                    .p(px(2.))
                                                                    .rounded_full()
                                                                    .cursor_pointer()
                                                                    .hover(|s| s.bg(palette.surface2))
                                                                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                                                        cx.stop_propagation();
                                                                    })
                                                                    .on_click(cx.listener(move |view, _, _, cx| {
                                                                        view.remove_search_history_item(
                                                                            hist_remove.clone(),
                                                                            cx,
                                                                        );
                                                                    }))
                                                                    .child(
                                                                        Icon::new(IconName::Close)
                                                                            .size(px(10.5))
                                                                            .text_color(palette.text_muted),
                                                                    ),
                                                            )
                                                    })),
                                            )
                                            .into_any_element()
                                    } else {
                                        v_flex()
                                            .py_10()
                                            .items_center()
                                            .gap_2()
                                            .text_size(px(13.5))
                                            .text_color(palette.text_muted)
                                            .child(Icon::new(IconName::Search).size(px(26.)))
                                            .child(if state.last_query.is_empty() {
                                                "输入关键词或展开高级筛选后搜索全站话题、楼层与坛友"
                                            } else {
                                                "未找到匹配的站内内容，请尝试更精简的关键词"
                                            })
                                            .into_any_element()
                                    }
                                } else {
                                    v_flex()
                                        .w_full()
                                        .gap_2()
                                        .when(!state.users.is_empty(), |col| {
                                            col.child(
                                                v_flex()
                                                    .gap_1p5()
                                                    .pb_2()
                                                    .child(
                                                        div()
                                                            .text_size(px(12.))
                                                            .text_color(palette.text_muted)
                                                            .child("匹配用户"),
                                                    )
                                                    .child(
                                                        h_flex()
                                                            .flex_wrap()
                                                            .gap_2()
                                                            .children(state.users.iter().map(|u| {
                                                                let display = u
                                                                    .name
                                                                    .as_deref()
                                                                    .filter(|s| !s.trim().is_empty())
                                                                    .unwrap_or(&u.username);
                                                                let uname = u.username.clone();
                                                                h_flex()
                                                                    .id(("search-user-hit", u.id as usize))
                                                                    .items_center()
                                                                    .gap_1p5()
                                                                    .px_2p5()
                                                                    .py_1()
                                                                    .rounded_full()
                                                                    .cursor_pointer()
                                                                    .bg(palette.background)
                                                                    .border_1()
                                                                    .border_color(palette.border)
                                                                    .hover(|s| s.border_color(palette.accent))
                                                                    .on_click(cx.listener(move |view, _, window, cx| {
                                                                        view.append_search_token(
                                                                            &format!("@{uname}"),
                                                                            window,
                                                                            cx,
                                                                        );
                                                                    }))
                                                                    .child(render_round_avatar(
                                                                        u.avatar_url.as_deref(),
                                                                        display,
                                                                        px(20.),
                                                                        palette,
                                                                        None,
                                                                        false,
                                                                    ))
                                                                    .child(
                                                                        div()
                                                                            .text_size(px(12.5))
                                                                            .text_color(palette.text_primary)
                                                                            .child(format!("{display} (@{})", u.username)),
                                                                    )
                                                            })),
                                                    ),
                                            )
                                        })
                                        .children(state.posts.iter().map(|hit| {
                                            let tid = hit.topic_id;
                                            let pno = hit.post_number;
                                            let author_display = hit
                                                .name
                                                .as_deref()
                                                .filter(|s| !s.trim().is_empty())
                                                .unwrap_or(&hit.username);
                                            let cat = hit.category_id.and_then(|cid| self.category_map.get(&cid));
                                            let cat_color = cat
                                                .map(|c| resolve_category_color(&c.color, palette.dark))
                                                .unwrap_or(palette.accent);

                                            v_flex()
                                                .id(("search-post-hit", hit.post_id as usize))
                                                .w_full()
                                                .p_3()
                                                .gap_1p5()
                                                .rounded(px(10.))
                                                .cursor_pointer()
                                                .bg(palette.background)
                                                .border_1()
                                                .border_color(palette.border.opacity(0.75))
                                                .hover(|s| s.border_color(palette.accent))
                                                .on_click(cx.listener(move |view, _, _, cx| {
                                                    view.close_search_overlay(cx);
                                                    view.select_topic(tid, Some(pno), cx);
                                                }))
                                                .child(
                                                    h_flex()
                                                        .items_center()
                                                        .justify_between()
                                                        .gap_2()
                                                        .child(
                                                            h_flex()
                                                                .items_center()
                                                                .gap_1p5()
                                                                .min_w_0()
                                                                .flex_1()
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
                                                                        .text_size(px(14.5))
                                                                        .font_semibold()
                                                                        .text_color(palette.text_primary)
                                                                        .child(hit.topic_title.clone()),
                                                                ),
                                                        )
                                                        .child(
                                                            div()
                                                                .px_1p5()
                                                                .py(px(1.))
                                                                .rounded(px(4.))
                                                                .bg(palette.surface2)
                                                                .text_size(px(11.5))
                                                                .text_color(palette.text_muted)
                                                                .child(format!("#{pno}")),
                                                        ),
                                                )
                                                .child(
                                                    div()
                                                        .text_size(px(13.))
                                                        .line_height(px(20.))
                                                        .text_color(palette.text_secondary)
                                                        .child(hit.blurb.clone()),
                                                )
                                                .child(
                                                    h_flex()
                                                        .items_center()
                                                        .justify_between()
                                                        .text_size(px(12.))
                                                        .text_color(palette.text_muted)
                                                        .child(
                                                            h_flex()
                                                                .items_center()
                                                                .gap_1p5()
                                                                .child(render_round_avatar(
                                                                    hit.avatar_url.as_deref(),
                                                                    author_display,
                                                                    px(18.),
                                                                    palette,
                                                                    None,
                                                                    false,
                                                                ))
                                                                .child(author_display.to_string()),
                                                        )
                                                        .child(format_relative_cn(&hit.created_at)),
                                                )
                                        }))
                                        .when(state.has_more_posts, |col| {
                                            let next_page = state.page + 1;
                                            col.child(
                                                div().pt_2().flex().justify_center().child(
                                                    Button::new("search-load-more-btn")
                                                        .ghost()
                                                        .small()
                                                        .disabled(state.loading_more)
                                                        .label(if state.loading_more {
                                                            "加载中..."
                                                        } else {
                                                            "加载更多结果"
                                                        })
                                                        .on_click(cx.listener(move |view, _, _, cx| {
                                                            view.execute_global_search(
                                                                next_page, cx,
                                                            );
                                                        })),
                                                ),
                                            )
                                        })
                                        .into_any_element()
                                }),
                        ),
                )
                .into_any_element(),
        )
    }
}
