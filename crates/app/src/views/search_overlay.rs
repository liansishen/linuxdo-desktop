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
    workspace::WorkspaceView,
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

        const SYNTAX_HINTS: [(&str, &str); 3] = [
            ("in:title", "仅搜标题"),
            ("order:latest", "按最新排序"),
            ("status:solved", "已解决"),
        ];
        const TYPE_FILTERS: [(Option<&'static str>, &str); 3] =
            [(None, "全部"), (Some("post"), "仅帖子"), (Some("user"), "仅用户")];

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
                        // 2. 类型过滤 + 高级语法快捷插入栏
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
                                        .gap_1()
                                        .children(SYNTAX_HINTS.into_iter().enumerate().map(|(idx, (token, hint))| {
                                            Button::new(("search-token", idx))
                                                .ghost()
                                                .small()
                                                .label(format!("+ {hint}"))
                                                .on_click(cx.listener(move |view, _, window, cx| {
                                                    view.append_search_token(token, window, cx);
                                                }))
                                        })),
                                ),
                        )
                        // 3. 结果列表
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
                                    v_flex()
                                        .py_10()
                                        .items_center()
                                        .gap_2()
                                        .text_size(px(13.5))
                                        .text_color(palette.text_muted)
                                        .child(Icon::new(IconName::Search).size(px(26.)))
                                        .child(if state.last_query.is_empty() {
                                            "输入关键词并按回车搜索全站话题、楼层与坛友"
                                        } else {
                                            "未找到匹配的站内内容，请尝试更精简的关键词"
                                        })
                                        .into_any_element()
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
