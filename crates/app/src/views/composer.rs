//! 原生 Markdown 编辑器浮层：支持发布新话题、回复/引用楼层、编辑原帖与双端草稿防抖。

use gpui_kit::{
    AnyElement, Context, InteractiveElement as _, IntoElement, MouseButton, ParentElement as _,
    StatefulInteractiveElement as _, Styled,
    assets::IconName as LucideIcon,
    component::{
        Disableable as _, Icon, IconName, Sizable as _, StyledExt as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        input::{Input, Textarea},
        text::TextView,
        v_flex,
    },
    div, prelude::FluentBuilder as _, px, rgba,
};

use crate::{
    theme::{ClaudePalette, resolve_category_color},
    workspace::{ComposerMode, WorkspaceView},
};

impl WorkspaceView {
    /// 渲染居中 Markdown 发帖/回复/编辑浮层。
    pub(crate) fn render_composer_overlay(
        &self,
        palette: &ClaudePalette,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let state = self.composer.as_ref()?;
        let body_preview_source = if state.preview_mode {
            self.composer_body_input.read(cx).value().to_string()
        } else {
            String::new()
        };

        let (header_title, header_sub, submit_label) = match &state.mode {
            ComposerMode::NewTopic => (
                "发布新话题".to_string(),
                "支持完整 Markdown、代码块、<details> 折叠与 [spoiler] 剧透语法".to_string(),
                "发布话题",
            ),
            ComposerMode::Reply {
                topic_title,
                reply_to_post_number,
                reply_to_username,
                ..
            } => {
                let sub = match (reply_to_post_number, reply_to_username) {
                    (Some(no), Some(user)) => format!("回复 #{no} @{user} · {topic_title}"),
                    (Some(no), None) => format!("回复 #{no} · {topic_title}"),
                    _ => format!("回复话题 · {topic_title}"),
                };
                ("写下回复".to_string(), sub, "发送回复")
            }
            ComposerMode::EditPost { post_number, .. } => (
                format!("编辑 #{post_number} 楼内容"),
                "修改后的正文将实时覆盖原楼层并记录版本修订".to_string(),
                "保存修改",
            ),
        };

        let is_new_topic = matches!(state.mode, ComposerMode::NewTopic);
        let selected_cat = state.selected_category_id;
        let weak_view = cx.weak_entity();

        Some(
            div()
                .id("composer-backdrop")
                .absolute()
                .inset_0()
                .bg(rgba(0x00000072))
                .flex()
                .items_center()
                .justify_center()
                .p_6()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|view, _, _, cx| {
                        view.close_composer(cx);
                    }),
                )
                .child(
                    v_flex()
                        .id("composer-card")
                        .w(px(760.))
                        .max_w_full()
                        .max_h(px(680.))
                        .rounded(px(14.))
                        .bg(palette.surface1)
                        .border_1()
                        .border_color(palette.border_strong)
                        .overflow_hidden()
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        // 1. 顶部标题与编辑/预览切换
                        .child(
                            h_flex()
                                .px_4()
                                .py_3()
                                .items_center()
                                .justify_between()
                                .gap_3()
                                .border_b_1()
                                .border_color(palette.border)
                                .child(
                                    v_flex()
                                        .min_w_0()
                                        .flex_1()
                                        .gap(px(2.))
                                        .child(
                                            h_flex()
                                                .items_center()
                                                .gap_2()
                                                .child(
                                                    Icon::new(LucideIcon::SquarePen)
                                                        .size(px(16.))
                                                        .text_color(palette.accent),
                                                )
                                                .child(
                                                    div()
                                                        .text_size(px(15.5))
                                                        .font_semibold()
                                                        .text_color(palette.text_primary)
                                                        .child(header_title),
                                                ),
                                        )
                                        .child(
                                            div()
                                                .truncate()
                                                .text_size(px(12.5))
                                                .text_color(palette.text_muted)
                                                .child(header_sub),
                                        ),
                                )
                                .child(
                                    h_flex()
                                        .items_center()
                                        .gap_1p5()
                                        .child(
                                            Button::new("composer-toggle-preview-btn")
                                                .ghost()
                                                .small()
                                                .icon(LucideIcon::Eye)
                                                .label(if state.preview_mode {
                                                    "返回编辑"
                                                } else {
                                                    "实时预览"
                                                })
                                                .on_click(cx.listener(|view, _, _, cx| {
                                                    view.toggle_composer_preview(cx);
                                                })),
                                        )
                                        .child(
                                            Button::new("composer-close-btn")
                                                .ghost()
                                                .small()
                                                .icon(IconName::Close)
                                                .on_click(cx.listener(|view, _, _, cx| {
                                                    view.close_composer(cx);
                                                })),
                                        ),
                                ),
                        )
                        // 2. NewTopic 专属：标题、板块挑选、标签输入
                        .when(is_new_topic, |col| {
                            let quick_cats: Vec<_> = self
                                .ordered_categories
                                .iter()
                                .filter(|oc| !oc.is_child)
                                .take(10)
                                .map(|oc| oc.category.clone())
                                .collect();
                            col.child(
                                v_flex()
                                    .px_4()
                                    .pt_3()
                                    .pb_2()
                                    .gap_2()
                                    .border_b_1()
                                    .border_color(palette.border.opacity(0.6))
                                    .child(Input::new(&self.composer_title_input))
                                    .child(
                                        h_flex()
                                            .flex_wrap()
                                            .items_center()
                                            .gap_1p5()
                                            .child(
                                                div()
                                                    .text_size(px(12.5))
                                                    .text_color(palette.text_muted)
                                                    .child("板块:"),
                                            )
                                            .children(quick_cats.into_iter().map(|cat| {
                                                let cid = cat.id;
                                                let active = selected_cat == Some(cid);
                                                let dot_color =
                                                    resolve_category_color(&cat.color, palette.dark);
                                                h_flex()
                                                    .id(("composer-cat-chip", cid as usize))
                                                    .items_center()
                                                    .gap_1()
                                                    .px_2p5()
                                                    .py(px(3.))
                                                    .rounded_full()
                                                    .cursor_pointer()
                                                    .bg(if active {
                                                        palette.accent_soft
                                                    } else {
                                                        palette.surface2
                                                    })
                                                    .border_1()
                                                    .border_color(if active {
                                                        palette.accent
                                                    } else {
                                                        palette.border
                                                    })
                                                    .on_click(cx.listener(move |view, _, _, cx| {
                                                        view.select_composer_category(cid, cx);
                                                    }))
                                                    .child(
                                                        div()
                                                            .w(px(7.))
                                                            .h(px(7.))
                                                            .rounded_full()
                                                            .bg(dot_color),
                                                    )
                                                    .child(
                                                        div()
                                                            .text_size(px(12.5))
                                                            .text_color(if active {
                                                                palette.accent
                                                            } else {
                                                                palette.text_secondary
                                                            })
                                                            .child(cat.name),
                                                    )
                                            })),
                                    )
                                    .child(Input::new(&self.composer_tags_input).small()),
                            )
                        })
                        // 3. Markdown 快捷工具栏
                        .when(!state.preview_mode, |col| {
                            const SNIPPETS: [(&str, &str, &str); 8] = [
                                ("b", "B 粗体", "**粗体文本**"),
                                ("i", "I 斜体", "*斜体文本*"),
                                ("c", "</> 代码", "`代码`"),
                                ("blk", "代码块", "\n```rust\n\n```\n"),
                                ("q", "引用", "\n> 引用内容\n"),
                                ("lnk", "链接", "[链接标题](https://)"),
                                (
                                    "det",
                                    "折叠",
                                    "\n<details><summary>展开详情</summary>\n\n</details>\n",
                                ),
                                ("sp", "剧透", "[spoiler]剧透内容[/spoiler]"),
                            ];
                            col.child(
                                h_flex()
                                    .px_4()
                                    .py_1p5()
                                    .gap_1()
                                    .flex_wrap()
                                    .bg(palette.background)
                                    .border_b_1()
                                    .border_color(palette.border.opacity(0.6))
                                    .children(SNIPPETS.into_iter().enumerate().map(
                                        |(idx, (_key, label, snippet))| {
                                            Button::new(("composer-fmt", idx))
                                                .ghost()
                                                .small()
                                                .label(label)
                                                .on_click(cx.listener(move |view, _, window, cx| {
                                                    view.insert_markdown_snippet(
                                                        snippet, window, cx,
                                                    );
                                                }))
                                        },
                                    )),
                            )
                        })
                        // 4. 正文编辑区或实时 Markdown 预览区
                        .child(
                            div()
                                .flex_1()
                                .min_h(px(220.))
                                .max_h(px(340.))
                                .p_4()
                                .overflow_hidden()
                                .child(if state.preview_mode {
                                    div()
                                        .id("composer-preview-scroll")
                                        .size_full()
                                        .overflow_y_scroll()
                                        .rounded(px(8.))
                                        .p_3()
                                        .bg(palette.background)
                                        .border_1()
                                        .border_color(palette.border)
                                        .child(if body_preview_source.trim().is_empty() {
                                            div()
                                                .text_size(px(14.))
                                                .text_color(palette.text_muted)
                                                .child("正文为空，切换回编辑模式输入内容")
                                                .into_any_element()
                                        } else {
                                            TextView::markdown(
                                                "composer-md-preview",
                                                body_preview_source,
                                            )
                                            .w_full()
                                            .text_size(px(15.))
                                            .line_height(px(24.))
                                            .selectable(true)
                                            .on_link_click({
                                                let weak = weak_view.clone();
                                                move |url, _event, _window, cx| {
                                                    Self::handle_post_link_click(
                                                        url.as_ref(),
                                                        &weak,
                                                        cx,
                                                    );
                                                }
                                            })
                                            .into_any_element()
                                        })
                                        .into_any_element()
                                } else {
                                    Textarea::new(&self.composer_body_input).into_any_element()
                                }),
                        )
                        // 5. 底栏：草稿状态 / 409 冲突确认 + 取消 / 提交按钮
                        .child(
                            h_flex()
                                .px_4()
                                .py_3()
                                .items_center()
                                .justify_between()
                                .gap_3()
                                .border_t_1()
                                .border_color(palette.border)
                                .child(
                                    h_flex()
                                        .items_center()
                                        .gap_2()
                                        .min_w_0()
                                        .flex_1()
                                        .child(
                                            div()
                                                .truncate()
                                                .text_size(px(12.5))
                                                .text_color(if state.draft_conflict {
                                                    palette.error
                                                } else {
                                                    palette.text_muted
                                                })
                                                .child(
                                                    state
                                                        .draft_status
                                                        .clone()
                                                        .unwrap_or_else(|| {
                                                            "输入内容后将自动防抖保存云端草稿".to_string()
                                                        }),
                                                ),
                                        )
                                        .when(state.draft_conflict, |row| {
                                            row.child(
                                                Button::new("composer-force-draft-btn")
                                                    .ghost()
                                                    .small()
                                                    .label("强制覆盖云端草稿")
                                                    .on_click(cx.listener(|view, _, _, cx| {
                                                        view.force_save_composer_draft(cx);
                                                    })),
                                            )
                                        }),
                                )
                                .child(
                                    h_flex()
                                        .items_center()
                                        .gap_2()
                                        .child(
                                            Button::new("composer-cancel-btn")
                                                .ghost()
                                                .small()
                                                .disabled(state.submitting)
                                                .label("取消")
                                                .on_click(cx.listener(|view, _, _, cx| {
                                                    view.close_composer(cx);
                                                })),
                                        )
                                        .child(
                                            Button::new("composer-submit-btn")
                                                .primary()
                                                .small()
                                                .disabled(state.submitting)
                                                .icon(if state.submitting {
                                                    IconName::LoaderCircle
                                                } else {
                                                    IconName::Check
                                                })
                                                .label(if state.submitting {
                                                    "正在发送..."
                                                } else {
                                                    submit_label
                                                })
                                                .on_click(cx.listener(|view, _, window, cx| {
                                                    view.submit_composer(window, cx);
                                                })),
                                        ),
                                ),
                        ),
                )
                .into_any_element(),
        )
    }
}
