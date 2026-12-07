//! 原生 Markdown 编辑器：默认采用非阻塞底部停靠抽屉（支持高度调节与折叠最小化），可选设置切换回模态浮层。

use gpui_kit::{
    AnyElement, Context, ExternalPaths, InteractiveElement as _, IntoElement, MouseButton,
    MouseDownEvent, ParentElement as _, StatefulInteractiveElement as _, Styled,
    assets::IconName as LucideIcon,
    component::{
        Disableable as _, Icon, IconName, Sizable as _, StyledExt as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        input::{Input, Textarea},
        scroll::ScrollableElement as _,
        text::TextView,
        v_flex,
    },
    div, prelude::FluentBuilder as _, px, rgba,
};
use linuxdo_discourse::{ComposerTagSelection, SiteCategory, validate_discourse_new_tag};

use super::components::{render_category_icon, render_round_avatar, style_rich_text_view};
use crate::{
    composer_autocomplete::AutocompleteKind,
    theme::{ClaudePalette, resolve_category_color},
    workspace::{
        ComposerMode, ComposerState, DraftSaveMode, TagPickerOption, WorkspaceView,
        category_allows_creating_new_tags, composer_has_local_edits,
        filter_creatable_composer_categories, validate_new_topic_tags,
    },
};

impl WorkspaceView {
    /// 渲染右栏底部的非阻塞停靠编辑器抽屉（当开启 `docked_composer` 时调用）。
    pub(crate) fn render_docked_composer(
        &self,
        palette: &ClaudePalette,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if !self.app_settings.docked_composer {
            return None;
        }
        let state = self.composer.as_ref()?;
        if matches!(state.mode, ComposerMode::NewTopic) {
            return None;
        }
        let (header_title, header_sub, submit_label) = Self::composer_labels(&state.mode);

        if self.composer_minimized {
            return Some(
                div()
                    .id("composer-dock-minimized")
                    .w_full()
                    .flex_shrink_0()
                    .px_6()
                    .pb_2p5()
                    .flex()
                    .justify_center()
                    .child(
                        h_flex()
                            .w_full()
                            .max_w(px(800.))
                            .h(px(38.))
                            .px_4()
                            .rounded(px(10.))
                            .bg(palette.surface1)
                            .border_1()
                            .border_color(palette.accent.opacity(0.45))
                            .items_center()
                            .justify_between()
                            .gap_3()
                            .child(
                                h_flex()
                                    .id("composer-dock-min-title")
                                    .items_center()
                                    .gap_2()
                                    .min_w_0()
                                    .flex_1()
                                    .cursor_pointer()
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        view.toggle_composer_minimized(cx);
                                    }))
                                    .child(
                                        Icon::new(LucideIcon::SquarePen)
                                            .size(px(14.5))
                                            .text_color(palette.accent),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(13.))
                                            .font_semibold()
                                            .text_color(palette.text_primary)
                                            .child(format!("{header_title}（已折叠）")),
                                    )
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .truncate()
                                            .text_size(px(12.))
                                            .text_color(palette.text_muted)
                                            .child(header_sub),
                                    ),
                            )
                            .child(
                                h_flex()
                                    .items_center()
                                    .gap_1p5()
                                    .flex_shrink_0()
                                    .child(
                                        Button::new("composer-restore-btn")
                                            .ghost()
                                            .small()
                                            .icon(IconName::ChevronUp)
                                            .label("展开编辑")
                                            .tooltip("展开编辑器")
                                            .on_click(cx.listener(|view, _, _, cx| {
                                                view.toggle_composer_minimized(cx);
                                            })),
                                    )
                                    .child(
                                        Button::new("composer-min-close-btn")
                                            .ghost()
                                            .small()
                                            .icon(IconName::Close)
                                            .tooltip("关闭编辑器")
                                            .on_click(cx.listener(|view, _, window, cx| {
                                                view.close_composer(cx);
                                                view.focus_workspace_root(window, cx);
                                            })),
                                    ),
                            ),
                    )
                    .into_any_element(),
            );
        }

        let dock_height = self.active_composer_dock_height();
        let dragging = self.composer_resize_drag.is_some();
        let measured_body_h = self
            .composer_body_slot_height
            .get()
            .map(|slot_h| (slot_h - 16.0).max(72.0));
        let fallback_body_h = if matches!(state.mode, ComposerMode::NewTopic) {
            (dock_height - 320.0).max(72.0)
        } else {
            (dock_height - 196.0).max(80.0)
        };
        let body_height_px = measured_body_h.unwrap_or(fallback_body_h);
        let card = self.render_composer_card(
            true,
            body_height_px,
            header_title,
            header_sub,
            submit_label,
            palette,
            cx,
        );
        Some(
            div()
                .id("composer-dock-host")
                .w_full()
                .flex_shrink_0()
                .px_6()
                .pb_2p5()
                .flex()
                .justify_center()
                .child(
                    v_flex()
                        .id("composer-dock-container")
                        .w_full()
                        .max_w(px(800.))
                        .h(px(dock_height))
                        .rounded(px(12.))
                        .bg(palette.surface1)
                        .border_1()
                        .border_color(if dragging {
                            palette.accent
                        } else {
                            palette.accent.opacity(0.45)
                        })
                        .overflow_hidden()
                        // 卡片内部顶部手动拖动调整高度把手
                        .child(
                            div()
                                .id("composer-dock-resize-handle")
                                .w_full()
                                .h(px(9.))
                                .flex_shrink_0()
                                .cursor_ns_resize()
                                .flex()
                                .items_center()
                                .justify_center()
                                .hover(|s| s.bg(palette.accent.opacity(0.08)))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|view, ev: &MouseDownEvent, _, cx| {
                                        cx.stop_propagation();
                                        view.begin_composer_resize_drag(
                                            f32::from(ev.position.y),
                                            cx,
                                        );
                                    }),
                                )
                                .child(
                                    div()
                                        .w(px(46.))
                                        .h(px(3.))
                                        .rounded_full()
                                        .bg(if dragging {
                                            palette.accent
                                        } else {
                                            palette.border_strong
                                        }),
                                ),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_h_0()
                                .w_full()
                                .overflow_hidden()
                                .child(card),
                        ),
                )
                .into_any_element(),
        )
    }

    /// 渲染居中 Markdown 发帖/回复/编辑浮层（仅当关闭 `docked_composer` 时回退启用）。
    pub(crate) fn render_composer_overlay(
        &self,
        palette: &ClaudePalette,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if self.app_settings.docked_composer {
            return None;
        }
        let state = self.composer.as_ref()?;
        if matches!(state.mode, ComposerMode::NewTopic) {
            return None;
        }
        let (header_title, header_sub, submit_label) = Self::composer_labels(&state.mode);
        let measured_body_h = self
            .composer_body_slot_height
            .get()
            .map(|slot_h| (slot_h - 16.0).max(80.0));
        let fallback_body_h = if matches!(state.mode, ComposerMode::NewTopic) {
            300.0
        } else {
            420.0
        };
        let body_height_px = measured_body_h.unwrap_or(fallback_body_h);
        let card = self.render_composer_card(
            false,
            body_height_px,
            header_title,
            header_sub,
            submit_label,
            palette,
            cx,
        );

        Some(
            div()
                .id("composer-backdrop")
                .occlude()
                .absolute()
                .inset_0()
                .bg(rgba(0x00000072))
                .flex()
                .items_center()
                .justify_center()
                .p_6()
                .on_scroll(|_, _, cx| cx.stop_propagation())
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|view, _, window, cx| {
                        view.close_composer(cx);
                        view.focus_workspace_root(window, cx);
                    }),
                )
                .child(
                    div()
                        .id("composer-card")
                        .w(px(800.))
                        .max_w_full()
                        .h(px(620.))
                        .max_h_full()
                        .rounded(px(14.))
                        .bg(palette.surface1)
                        .border_1()
                        .border_color(palette.border_strong)
                        .overflow_hidden()
                        .on_scroll(|_, _, cx| cx.stop_propagation())
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .child(card),
                )
                .into_any_element(),
        )
    }

    /// 将「发布新帖」渲染为工作区右侧独立单例空白标签页。
    pub(crate) fn render_new_topic_tab_view(
        &self,
        palette: &ClaudePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let root = v_flex()
            .id("new-topic-tab-page")
            .flex_1()
            .size_full()
            .min_w_0()
            .min_h_0()
            .overflow_hidden()
            .bg(palette.background);

        if let Some(state) = self
            .composer
            .as_ref()
            .filter(|c| matches!(c.mode, ComposerMode::NewTopic))
        {
            let (header_title, header_sub, submit_label) = Self::composer_labels(&state.mode);
            let body_height_px = self
                .composer_body_slot_height
                .get()
                .map(|slot_h| (slot_h - 16.0).max(160.0))
                .unwrap_or(360.0);
            let card = self.render_composer_card(
                false,
                body_height_px,
                header_title,
                header_sub,
                submit_label,
                palette,
                cx,
            );
            root.child(
                v_flex()
                    .flex_1()
                    .size_full()
                    .min_w_0()
                    .min_h_0()
                    .px_6()
                    .py_5()
                    .items_center()
                    .child(
                        div()
                            .id("new-topic-tab-card")
                            .w_full()
                            .max_w(px(860.))
                            .flex_1()
                            .min_h_0()
                            .rounded(px(12.))
                            .bg(palette.surface1)
                            .border_1()
                            .border_color(palette.border_strong)
                            .overflow_hidden()
                            .child(card),
                    ),
            )
            .into_any_element()
        } else {
            root.child(
                v_flex()
                    .flex_1()
                    .size_full()
                    .items_center()
                    .justify_center()
                    .gap_3()
                    .px_6()
                    .child(
                        Icon::new(LucideIcon::SquarePen)
                            .size(px(32.))
                            .text_color(palette.text_muted),
                    )
                    .child(
                        div()
                            .text_size(px(14.5))
                            .font_medium()
                            .text_color(palette.text_secondary)
                            .child("新建话题编辑器未开启"),
                    )
                    .child(
                        Button::new("new-topic-tab-reopen-btn")
                            .primary()
                            .small()
                            .icon(LucideIcon::SquarePen)
                            .label("开始编写新话题")
                            .on_click(cx.listener(|view, _, window, cx| {
                                view.open_new_topic_composer(window, cx);
                            })),
                    ),
            )
            .into_any_element()
        }
    }

    fn composer_labels(mode: &ComposerMode) -> (String, String, &'static str) {
        match mode {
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
            ComposerMode::EditTopic { .. } => (
                "编辑话题信息".to_string(),
                "修改话题标题、所属板块与标签".to_string(),
                "保存修改",
            ),
            ComposerMode::PrivateMessage { recipients } => {
                let sub = if recipients.is_empty() {
                    "输入收件人用户名或可接收私信的群组，发送站内私信".to_string()
                } else {
                    format!("发送给：{}", recipients.join(", "))
                };
                ("发送私信".to_string(), sub, "发送私信")
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn render_composer_card(
        &self,
        is_docked: bool,
        body_height_px: f32,
        header_title: String,
        header_sub: String,
        submit_label: &'static str,
        palette: &ClaudePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(state) = self.composer.as_ref() else {
            return div().into_any_element();
        };
        let title_value = self.composer_title_input.read(cx).value().to_string();
        let body_value = self.composer_body_input.read(cx).value().to_string();
        let body_preview_source = if state.preview_mode {
            body_value.clone()
        } else {
            String::new()
        };
        let (min_body_len, max_body_len, title_limits) = self.composer_length_requirements();
        let body_chars = body_value.trim().chars().count();
        let body_invalid = body_chars < min_body_len || body_chars > max_body_len;
        let title_chars = title_value.trim().chars().count();
        let title_invalid = title_limits
            .is_some_and(|(min_t, max_t)| title_chars < min_t || title_chars > max_t);
        let is_new_topic = matches!(state.mode, ComposerMode::NewTopic);
        let is_edit_post = matches!(state.mode, ComposerMode::EditPost { .. });
        let uploading_count = state.uploading_count;
        let has_pending_uncertain = self.has_pending_uncertain_for_composer().is_some();
        let has_in_flight_submit = self.has_in_flight_submit_for_composer();
        let account_switching = self.account_switch_in_flight;
        let emoji_picker_open = state.emoji_picker_open;
        let auto_draft_enabled = self.app_settings.composer_auto_save_draft;
        let has_local_edits = composer_has_local_edits(
            &state.mode,
            &title_value,
            &body_value,
            state.selected_category_id,
            &state.selected_tags,
            state.applied_topic_template.as_deref(),
        );
        let show_manual_save_draft = !is_edit_post
            && !state.draft_conflict
            && has_local_edits
            && !state.submitting
            && (!auto_draft_enabled || state.draft_saved_content_version != Some(state.content_version));
        let weak_view = cx.weak_entity();
        let weak_paste = cx.weak_entity();
        let weak_drop = cx.weak_entity();
        let slot_cell = self.composer_body_slot_height.clone();
        let weak_measure = cx.weak_entity();

        v_flex()
            .size_full()
            .min_h_0()
            .overflow_hidden()
            .on_children_prepainted(move |children_bounds, _, app| {
                // 最后一个子项是底部发送栏，倒数第二个恒定为 flex_1 正文槽位
                if let Some(slot_idx) = children_bounds.len().checked_sub(2)
                    && let Some(b) = children_bounds.get(slot_idx)
                {
                    let h = f32::from(b.size.height);
                    if h > 24.0 {
                        let prev = slot_cell.get();
                        if prev.is_none_or(|p| (p - h).abs() >= 1.5) {
                            slot_cell.set(Some(h));
                            let weak = weak_measure.clone();
                            app.defer(move |cx| {
                                let _ = weak.update(cx, |_, cx| {
                                    cx.notify();
                                });
                            });
                        }
                    }
                }
            })
            // 1. 顶部标题与控制按钮
            .child(
                h_flex()
                    .flex_shrink_0()
                    .px_4()
                    .py_2()
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .border_b_1()
                    .border_color(palette.border)
                    .child(
                        v_flex()
                            .min_w_0()
                            .flex_1()
                            .gap(px(1.))
                            .child(
                                h_flex()
                                    .items_center()
                                    .gap_2()
                                    .child(
                                        Icon::new(LucideIcon::SquarePen)
                                            .size(px(15.))
                                            .text_color(palette.accent),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(14.5))
                                            .font_semibold()
                                            .text_color(palette.text_primary)
                                            .child(header_title),
                                    ),
                            )
                            .child(
                                div()
                                    .truncate()
                                    .text_size(px(12.))
                                    .text_color(palette.text_muted)
                                    .child(header_sub),
                            ),
                    )
                    .child(
                        h_flex()
                            .items_center()
                            .gap_1()
                            .flex_shrink_0()
                            .when(is_docked, |row| {
                                row.child(
                                    Button::new("composer-minimize-btn")
                                        .ghost()
                                        .small()
                                        .icon(IconName::ChevronDown)
                                        .label("折叠")
                                        .tooltip("折叠到右下角")
                                        .on_click(cx.listener(|view, _, window, cx| {
                                            view.toggle_composer_minimized(cx);
                                            view.focus_workspace_root(window, cx);
                                        })),
                                )
                            })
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
                                    .tooltip(if state.preview_mode {
                                        "返回 Markdown 编辑"
                                    } else {
                                        "切换实时预览"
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
                                    .tooltip("关闭编辑器")
                                    .on_click(cx.listener(|view, _, window, cx| {
                                        view.close_composer(cx);
                                        view.focus_workspace_root(window, cx);
                                    })),
                            ),
                    ),
            )
            // 2. NewTopic 专属：标题、可搜索父子板块选择器、内联关键字标签选择器
            .when(is_new_topic, |col| {
                col.child(self.render_new_topic_metadata_section(state, palette, cx))
            })
            // 3. Markdown 快捷工具栏（对齐 CFluxDo 工具布局）
            .when(!state.preview_mode, |col| {
                const FORMAT_TOOLS: [(&str, LucideIcon, &str, &str, &str, &str); 12] = [
                    ("b", LucideIcon::Bold, "**", "**", "粗体文本", "粗体"),
                    ("i", LucideIcon::Italic, "*", "*", "斜体文本", "斜体"),
                    ("s", LucideIcon::Strikethrough, "~~", "~~", "删除文本", "删除线"),
                    ("h", LucideIcon::Heading, "\n## ", "", "二级标题", "标题"),
                    ("c", LucideIcon::Code, "`", "`", "code", "行内代码"),
                    ("blk", LucideIcon::SquareCode, "\n```\n", "\n```\n", "代码片段", "代码块"),
                    ("q", LucideIcon::Quote, "\n> ", "", "引用内容", "引用"),
                    ("ul", LucideIcon::List, "\n- ", "", "列表项", "无序列表"),
                    ("ol", LucideIcon::ListOrdered, "\n1. ", "", "列表项", "有序列表"),
                    ("lnk", LucideIcon::Link, "[", "](https://)", "链接文字", "插入链接"),
                    (
                        "det",
                        LucideIcon::ChevronRight,
                        "\n<details><summary>展开详情</summary>\n\n",
                        "\n</details>\n",
                        "折叠内容",
                        "折叠块 [details]",
                    ),
                    ("sp", LucideIcon::EyeOff, "[spoiler]", "[/spoiler]", "剧透内容", "剧透遮罩 [spoiler]"),
                ];
                const QUICK_EMOJIS: [(&str, &str); 14] = [
                    ("👍 ", "赞同"),
                    ("❤️ ", "喜欢"),
                    ("😄 ", "大笑"),
                    ("🎉 ", "庆祝"),
                    ("🚀 ", "起飞"),
                    ("🔥 ", "火热"),
                    ("💡 ", "灵感"),
                    ("🤔 ", "思考"),
                    ("👀 ", "围观"),
                    ("🙏 ", "感谢"),
                    ("👏 ", "鼓掌"),
                    ("✅ ", "通过"),
                    ("😭 ", "哭泣"),
                    ("🥳 ", "开心"),
                ];

                col.child(
                    v_flex()
                        .flex_shrink_0()
                        .bg(palette.background)
                        .border_b_1()
                        .border_color(palette.border.opacity(0.6))
                        .child(
                            h_flex()
                                .px_4()
                                .py_1()
                                .gap_0p5()
                                .flex_wrap()
                                .items_center()
                                .children(FORMAT_TOOLS.into_iter().enumerate().map(
                                    |(idx, (_id, icon, prefix, suffix, placeholder, tip))| {
                                        Button::new(("composer-fmt-btn", idx))
                                            .ghost()
                                            .small()
                                            .icon(icon)
                                            .tooltip(tip)
                                            .on_click(cx.listener(move |view, _, window, cx| {
                                                view.wrap_composer_selection(
                                                    prefix,
                                                    suffix,
                                                    placeholder,
                                                    window,
                                                    cx,
                                                );
                                            }))
                                    },
                                ))
                                .child(div().w(px(1.)).h(px(16.)).mx_1().bg(palette.border))
                                .child(
                                    Button::new("composer-upload-img-btn")
                                        .ghost()
                                        .small()
                                        .icon(LucideIcon::Image)
                                        .tooltip("上传图片（支持 Ctrl+V 粘贴或拖入）")
                                        .on_click(cx.listener(|view, _, window, cx| {
                                            view.pick_and_upload_composer_files(window, cx);
                                        })),
                                )
                                .child(
                                    Button::new("composer-upload-file-btn")
                                        .ghost()
                                        .small()
                                        .icon(LucideIcon::Paperclip)
                                        .tooltip("上传附件")
                                        .on_click(cx.listener(|view, _, window, cx| {
                                            view.pick_and_upload_composer_files(window, cx);
                                        })),
                                )
                                .child(
                                    Button::new("composer-emoji-btn")
                                        .ghost()
                                        .small()
                                        .icon(LucideIcon::HeartPlus)
                                        .tooltip("常用表情符号")
                                        .on_click(cx.listener(|view, _, _, cx| {
                                            view.toggle_composer_emoji_picker(cx);
                                        })),
                                )
                                .child(
                                    Button::new("composer-poll-btn")
                                        .ghost()
                                        .small()
                                        .icon(LucideIcon::Vote)
                                        .tooltip("插入投票 [poll]")
                                        .on_click(cx.listener(|view, _, window, cx| {
                                            view.open_poll_dialog(window, cx);
                                        })),
                                )
                                .child(
                                    Button::new("composer-crypto-btn")
                                        .ghost()
                                        .small()
                                        .icon(LucideIcon::Lock)
                                        .tooltip("加解密与编码工具箱 (ENC1 / OpenSSL)")
                                        .on_click(cx.listener(|view, _, window, cx| {
                                            view.open_crypto_dialog(window, cx);
                                        })),
                                )
                                .child(
                                    Button::new("composer-ai-polish-btn")
                                        .ghost()
                                        .small()
                                        .disabled(self.composer_ai_loading)
                                        .icon(LucideIcon::Sparkles)
                                        .label("AI 润色")
                                        .tooltip("使用已配置的 AI 模型润色并优化正文 Markdown")
                                        .on_click(cx.listener(|view, _, window, cx| {
                                            view.run_composer_ai_action(
                                                crate::views::tier3_tools::ComposerAiMode::Polish,
                                                window,
                                                cx,
                                            );
                                        })),
                                )
                                .child(
                                    Button::new("composer-ai-translate-btn")
                                        .ghost()
                                        .small()
                                        .disabled(self.composer_ai_loading)
                                        .icon(LucideIcon::Globe)
                                        .label("AI 翻译")
                                        .tooltip("使用已配置的 AI 模型对正文执行中英互译")
                                        .on_click(cx.listener(|view, _, window, cx| {
                                            view.run_composer_ai_action(
                                                crate::views::tier3_tools::ComposerAiMode::Translate,
                                                window,
                                                cx,
                                            );
                                        })),
                                ),
                        )
                        .when(emoji_picker_open, |bar| {
                            bar.child(
                                h_flex()
                                    .px_4()
                                    .py_1()
                                    .gap_1()
                                    .flex_wrap()
                                    .border_t_1()
                                    .border_color(palette.border.opacity(0.45))
                                    .children(QUICK_EMOJIS.into_iter().enumerate().map(
                                        |(e_idx, (glyph, tip))| {
                                            Button::new(("composer-emoji-pick", e_idx))
                                                .ghost()
                                                .small()
                                                .label(glyph)
                                                .tooltip(tip)
                                                .on_click(cx.listener(
                                                    move |view, _, window, cx| {
                                                        view.insert_markdown_snippet(
                                                            glyph, window, cx,
                                                        );
                                                    },
                                                ))
                                        },
                                    )),
                            )
                        }),
                )
            })
            // 4. 正文编辑区或实时 Markdown 预览区（高度跟随实测槽位高度动态匹配，不被底栏遮挡）
            .child(
                div()
                    .id("composer-body-dropzone")
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .px_4()
                    .py_2()
                    .overflow_hidden()
                    .on_drop::<ExternalPaths>(move |paths, window, app| {
                        let _ = weak_drop.update(app, |view, cx| {
                            view.handle_composer_drop_paths(paths, window, cx);
                        });
                    })
                    .child(if state.preview_mode {
                        div()
                            .id("composer-preview-scroll")
                            .w_full()
                            .h(px(body_height_px))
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
                                style_rich_text_view(
                                    TextView::markdown("composer-md-preview", body_preview_source),
                                    palette,
                                    false,
                                )
                                .w_full()
                                .text_size(px(15.))
                                .line_height(px(24.))
                                .selectable(true)
                                .on_link_click({
                                    let weak = weak_view.clone();
                                    move |url, event, _window, cx| {
                                        let mode = super::detail::classify_post_link_click(event);
                                        Self::handle_post_link_click_with_mode(
                                            url.as_ref(),
                                            &weak,
                                            mode,
                                            cx,
                                        );
                                    }
                                })
                                .into_any_element()
                            })
                            .into_any_element()
                    } else {
                        let ac_opt = state.autocomplete.clone();
                        div()
                            .relative()
                            .w_full()
                            .h(px(body_height_px))
                            .child(
                                Textarea::new(&self.composer_body_input)
                                    .w_full()
                                    .h(px(body_height_px))
                                    .on_paste(move |item, window, app| {
                                        weak_paste
                                            .update(app, |view, cx| {
                                                view.handle_composer_paste(item, window, cx)
                                            })
                                            .unwrap_or(false)
                                    }),
                            )
                            .when_some(ac_opt, |box_el, ac| {
                                let header_label = match ac.trigger.kind {
                                    AutocompleteKind::Mention => "@ 提及坛友或群组",
                                    AutocompleteKind::Hashtag => "# 引用分类或标签",
                                    AutocompleteKind::Emoji => ": 插入标准表情",
                                };
                                let sel_idx = ac.selected_index;
                                box_el.child(
                                    v_flex()
                                        .id("composer-autocomplete-popup")
                                        .occlude()
                                        .absolute()
                                        .left(px(8.))
                                        .bottom(px(8.))
                                        .w(px(330.))
                                        .max_w_full()
                                        .max_h(px(210.))
                                        .rounded(px(10.))
                                        .bg(palette.surface1)
                                        .border_1()
                                        .border_color(palette.border_strong)
                                        .overflow_hidden()
                                        .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                            cx.stop_propagation();
                                        })
                                        .on_scroll(|_, _, cx| cx.stop_propagation())
                                        .child(
                                            h_flex()
                                                .px_2p5()
                                                .py_1()
                                                .items_center()
                                                .justify_between()
                                                .border_b_1()
                                                .border_color(palette.border.opacity(0.65))
                                                .bg(palette.background.opacity(0.85))
                                                .child(
                                                    h_flex()
                                                        .items_center()
                                                        .gap_1p5()
                                                        .child(
                                                            div()
                                                                .text_size(px(11.5))
                                                                .font_semibold()
                                                                .text_color(palette.text_secondary)
                                                                .child(header_label),
                                                        )
                                                        .when(ac.loading, |r| {
                                                            r.child(
                                                                crate::views::components::render_loading_spinner(
                                                                    "composer-ac-loading",
                                                                    px(11.),
                                                                    Some(palette.text_muted),
                                                                ),
                                                            )
                                                        }),
                                                )
                                                .child(
                                                    Button::new("composer-ac-close")
                                                        .ghost()
                                                        .xsmall()
                                                        .icon(IconName::Close)
                                                        .tooltip("关闭自动补全 (Esc)")
                                                        .on_click(cx.listener(|view, _, _, cx| {
                                                            view.dismiss_composer_autocomplete(cx);
                                                        })),
                                                ),
                                        )
                                        .child(if ac.candidates.is_empty() {
                                            div()
                                                .px_3()
                                                .py_2()
                                                .text_size(px(12.))
                                                .text_color(palette.text_muted)
                                                .child(if ac.loading {
                                                    "正在检索匹配项..."
                                                } else {
                                                    "未找到匹配候选"
                                                })
                                                .into_any_element()
                                        } else {
                                            v_flex()
                                                .w_full()
                                                .p_1()
                                                .gap_0p5()
                                                .children(ac.candidates.into_iter().enumerate().map(
                                                    |(idx, cand)| {
                                                        let is_sel = idx == sel_idx;
                                                        let swatch_hex = cand.badge_color.clone();
                                                        let avatar = cand.avatar_url.clone();
                                                        let glyph = cand.glyph.clone();
                                                        h_flex()
                                                            .id(("composer-ac-row", idx))
                                                            .w_full()
                                                            .px_2()
                                                            .py_1()
                                                            .rounded(px(6.))
                                                            .items_center()
                                                            .justify_between()
                                                            .gap_2()
                                                            .cursor_pointer()
                                                            .bg(if is_sel {
                                                                palette.accent_soft
                                                            } else {
                                                                rgba(0x00000000).into()
                                                            })
                                                            .hover(|s| s.bg(palette.surface2))
                                                            .on_click(cx.listener(
                                                                move |view, _, window, cx| {
                                                                    view.apply_composer_autocomplete(
                                                                        idx, window, cx,
                                                                    );
                                                                },
                                                            ))
                                                            .child(
                                                                h_flex()
                                                                    .items_center()
                                                                    .gap_1p5()
                                                                    .min_w_0()
                                                                    .flex_1()
                                                                    .when_some(glyph, |r, g| {
                                                                        r.child(
                                                                            div()
                                                                                .text_size(px(14.))
                                                                                .child(g),
                                                                        )
                                                                    })
                                                                    .when_some(avatar, |r, av| {
                                                                        r.child(render_round_avatar(
                                                                            Some(&av),
                                                                            &cand.primary_label,
                                                                            px(18.),
                                                                            palette,
                                                                            None,
                                                                            false,
                                                                        ))
                                                                    })
                                                                    .when_some(swatch_hex, |r, hex| {
                                                                        let col = resolve_category_color(
                                                                            hex.trim_start_matches('#'),
                                                                            palette.dark,
                                                                        );
                                                                        r.child(
                                                                            div()
                                                                                .w(px(8.))
                                                                                .h(px(8.))
                                                                                .rounded_full()
                                                                                .flex_shrink_0()
                                                                                .bg(col),
                                                                        )
                                                                    })
                                                                    .child(
                                                                        div()
                                                                            .truncate()
                                                                            .text_size(px(12.5))
                                                                            .font_medium()
                                                                            .text_color(if is_sel {
                                                                                palette.accent
                                                                            } else {
                                                                                palette.text_primary
                                                                            })
                                                                            .child(cand.primary_label),
                                                                    ),
                                                            )
                                                            .when_some(cand.secondary_label, |r, sec| {
                                                                r.child(
                                                                    div()
                                                                        .flex_shrink_0()
                                                                        .max_w(px(120.))
                                                                        .truncate()
                                                                        .text_size(px(11.5))
                                                                        .text_color(palette.text_muted)
                                                                        .child(sec),
                                                                )
                                                            })
                                                    },
                                                ))
                                                .into_any_element()
                                        })
                                        .child(
                                            div()
                                                .px_2p5()
                                                .py(px(3.))
                                                .border_t_1()
                                                .border_color(palette.border.opacity(0.45))
                                                .text_size(px(11.))
                                                .text_color(palette.text_muted)
                                                .child("↑↓ 切换 · Enter / Tab 插入 · Esc 关闭"),
                                        ),
                                )
                            })
                            .into_any_element()
                    }),
            )
            // 5. 底栏：实时字数校验 / 上传状态 / 草稿状态 + 取消 / 提交按钮
            .child(
                h_flex()
                    .flex_shrink_0()
                    .px_4()
                    .py_2()
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .border_t_1()
                    .border_color(palette.border)
                    .child(
                        h_flex()
                            .items_center()
                            .gap_2p5()
                            .min_w_0()
                            .flex_1()
                            .when_some(title_limits, |row, (min_t, max_t)| {
                                row.child(
                                    div()
                                        .flex_shrink_0()
                                        .text_size(px(11.5))
                                        .font_medium()
                                        .text_color(if title_invalid {
                                            palette.error
                                        } else {
                                            palette.text_secondary
                                        })
                                        .child(format!("标题 {title_chars}/{min_t}..{max_t}")),
                                )
                            })
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .text_size(px(11.5))
                                    .font_medium()
                                    .text_color(if body_invalid {
                                        palette.error
                                    } else {
                                        palette.text_secondary
                                    })
                                    .child(format!("正文 {body_chars}/{min_body_len}..{max_body_len}")),
                            )
                            .child(
                                div()
                                    .truncate()
                                    .text_size(px(12.))
                                    .text_color(if state.draft_conflict {
                                        palette.error
                                    } else if uploading_count > 0 {
                                        palette.accent
                                    } else {
                                        palette.text_muted
                                    })
                                    .child(if uploading_count > 0 {
                                        format!("正在上传 {uploading_count} 个文件，完成后可发送...")
                                    } else {
                                        state.draft_status.clone().unwrap_or_else(|| {
                                            if auto_draft_enabled {
                                                "Ctrl+Enter 发送 · 停顿 8 秒保守同步云端草稿 · 支持 Ctrl+V / 拖拽上传"
                                                    .to_string()
                                            } else {
                                                "Ctrl+Enter 发送 · 支持 Ctrl+V / 拖拽上传".to_string()
                                            }
                                        })
                                    }),
                            )
                            .when(state.draft_conflict, |row| {
                                row.child(
                                    Button::new("composer-force-draft-btn")
                                        .ghost()
                                        .small()
                                        .disabled(account_switching)
                                        .label("强制覆盖云端草稿")
                                        .tooltip("忽略版本冲突并强行用本地内容覆盖云端草稿")
                                        .on_click(cx.listener(|view, _, _, cx| {
                                            view.force_save_composer_draft(cx);
                                        })),
                                )
                            })
                            .when(show_manual_save_draft, |row| {
                                row.child(
                                    Button::new("composer-manual-save-draft-btn")
                                        .ghost()
                                        .small()
                                        .disabled(account_switching)
                                        .label("保存草稿")
                                        .tooltip("按云端版本校验安全同步当前草稿（遇到版本冲突时会提示而非覆盖）")
                                        .on_click(cx.listener(|view, _, _, cx| {
                                            view.save_composer_draft_now(
                                                DraftSaveMode::ManualConditional,
                                                cx,
                                            );
                                        })),
                                )
                            }),
                    )
                    .child(
                        h_flex()
                            .flex_shrink_0()
                            .items_center()
                            .gap_2()
                            .child(
                                Button::new("composer-cancel-btn")
                                    .ghost()
                                    .small()
                                    .disabled(state.submitting || account_switching)
                                    .label("放弃并关闭")
                                    .tooltip("关闭编辑器（Ctrl+W）")
                                    .on_click(cx.listener(|view, _, window, cx| {
                                        view.close_composer(cx);
                                        view.focus_workspace_root(window, cx);
                                    })),
                            )
                            .child(
                                Button::new("composer-submit-btn")
                                    .primary()
                                    .small()
                                    .disabled(
                                        state.submitting
                                            || uploading_count > 0
                                            || has_pending_uncertain
                                            || has_in_flight_submit
                                            || account_switching,
                                    )
                                    .icon(IconName::Check)
                                    .loading(state.submitting || has_in_flight_submit)
                                    .loading_icon(IconName::LoaderCircle)
                                    .label(if account_switching {
                                        "切换账号中...".to_string()
                                    } else if state.submitting {
                                        "正在发送...".to_string()
                                    } else if has_in_flight_submit {
                                        "重发进行中...".to_string()
                                    } else if uploading_count > 0 {
                                        format!("上传中({uploading_count})...")
                                    } else if has_pending_uncertain {
                                        "存在未决提交，请下方处理".to_string()
                                    } else {
                                        format!("{submit_label} (Ctrl+Enter)")
                                    })
                                    .tooltip(if account_switching {
                                        "正在切换账号，请稍候完成后再发送"
                                    } else if has_in_flight_submit {
                                        "当前目标已有旧快照重发请求正在发送中，请等待其完成"
                                    } else if has_pending_uncertain {
                                        "存在同目标的未知结果提交，请先在底部操作条只读核对、重新发送或放弃提示"
                                    } else {
                                        "提交发布（Ctrl+Enter）"
                                    })
                                    .on_click(cx.listener(|view, _, window, cx| {
                                        view.submit_composer(window, cx);
                                    })),
                            ),
                    ),
            )
            .into_any_element()
    }

    fn render_new_topic_metadata_section(
        &self,
        state: &ComposerState,
        palette: &ClaudePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let selected_cat_ref = state
            .selected_category_id
            .and_then(|cid| self.category_map.get(&cid));
        let parent_cat_ref = selected_cat_ref
            .and_then(|cat| cat.parent_category_id)
            .and_then(|pid| self.category_map.get(&pid));

        v_flex()
            .flex_shrink_0()
            .px_4()
            .py_2()
            .gap_1p5()
            .border_b_1()
            .border_color(palette.border.opacity(0.6))
            .child(Input::new(&self.composer_title_input))
            .child(
                h_flex()
                    .w_full()
                    .items_center()
                    .gap_2()
                    .flex_wrap()
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_size(px(12.))
                            .text_color(palette.text_muted)
                            .child("板块："),
                    )
                    .child(
                        h_flex()
                            .id("composer-cat-picker-trigger")
                            .h(px(30.))
                            .px_2p5()
                            .rounded(px(8.))
                            .cursor_pointer()
                            .flex_1()
                            .min_w(px(220.))
                            .max_w(px(460.))
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .bg(palette.background)
                            .border_1()
                            .border_color(if state.category_picker_open {
                                palette.accent
                            } else {
                                palette.border
                            })
                            .hover(|s| s.border_color(palette.accent.opacity(0.75)))
                            .on_click(cx.listener(|view, _, window, cx| {
                                view.toggle_composer_category_picker(window, cx);
                            }))
                            .child(
                                h_flex()
                                    .items_center()
                                    .gap_1p5()
                                    .min_w_0()
                                    .flex_1()
                                    .when_some(selected_cat_ref, |row, cat| {
                                        let cat_col =
                                            resolve_category_color(&cat.color, palette.dark);
                                        row.child(render_category_icon(cat, cat_col, px(13.)))
                                            .when_some(parent_cat_ref, |r, parent| {
                                                r.child(
                                                    div()
                                                        .flex_shrink_0()
                                                        .text_size(px(12.))
                                                        .text_color(palette.text_muted)
                                                        .child(format!("{} /", parent.name)),
                                                )
                                            })
                                            .child(
                                                div()
                                                    .truncate()
                                                    .text_size(px(12.5))
                                                    .font_medium()
                                                    .text_color(palette.text_primary)
                                                    .child(cat.name.clone()),
                                            )
                                    })
                                    .when(selected_cat_ref.is_none(), |row| {
                                        row.child(
                                            div()
                                                .text_size(px(12.5))
                                                .text_color(palette.text_muted)
                                                .child("请选择发布板块"),
                                        )
                                    }),
                            )
                            .child(
                                Icon::new(if state.category_picker_open {
                                    IconName::ChevronUp
                                } else {
                                    IconName::ChevronDown
                                })
                                .size(px(13.))
                                .text_color(palette.text_muted),
                            ),
                    )
                    .when(state.applied_topic_template.is_some(), |row| {
                        row.child(
                            div()
                                .flex_shrink_0()
                                .px_2()
                                .py(px(3.))
                                .rounded(px(6.))
                                .bg(palette.accent_soft)
                                .border_1()
                                .border_color(palette.accent.opacity(0.35))
                                .text_size(px(11.))
                                .text_color(palette.accent)
                                .child("已套用板块模板"),
                        )
                    }),
            )
            .when(state.category_picker_open, |col| {
                col.child(self.render_composer_category_picker_panel(state, palette, cx))
            })
            .child(self.render_composer_tag_section(state, selected_cat_ref, palette, cx))
            .when(self.can_tag_topics && state.tag_picker_open, |col| {
                col.child(self.render_composer_tag_picker_panel(state, palette, cx))
            })
            .into_any_element()
    }

    fn render_composer_category_picker_panel(
        &self,
        state: &ComposerState,
        palette: &ClaudePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let cat_query = self.composer_category_search_input.read(cx).value().to_string();
        let searching = !cat_query.trim().is_empty();
        let filtered_cats = filter_creatable_composer_categories(
            &self.ordered_categories,
            &self.category_map,
            &cat_query,
        );

        v_flex()
            .w_full()
            .rounded(px(8.))
            .bg(palette.surface1)
            .border_1()
            .border_color(palette.border)
            .overflow_hidden()
            .child(
                h_flex()
                    .items_center()
                    .gap_2()
                    .px_2()
                    .py_1p5()
                    .border_b_1()
                    .border_color(palette.border.opacity(0.6))
                    .child(
                        div().flex_1().min_w_0().child(
                            Input::new(&self.composer_category_search_input)
                                .small()
                                .prefix(Icon::new(IconName::Search).small())
                                .cleanable(true),
                        ),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_size(px(11.))
                            .text_color(palette.text_muted)
                            .child("↑↓ 选择 · Enter 确认"),
                    )
                    .child(
                        Button::new("composer-cat-picker-close-btn")
                            .ghost()
                            .xsmall()
                            .icon(IconName::Close)
                            .tooltip("收起板块列表（Esc）")
                            .on_click(cx.listener(|view, _, _, cx| {
                                view.close_composer_pickers(cx);
                            })),
                    ),
            )
            .child(if filtered_cats.is_empty() {
                div()
                    .px_3()
                    .py_3()
                    .text_size(px(12.))
                    .text_color(palette.text_muted)
                    .child("未找到匹配的可用发帖板块")
                    .into_any_element()
            } else {
                div()
                    .relative()
                    .h(px(192.))
                    .w_full()
                    .overflow_hidden()
                    .child(
                        div()
                            .id("composer-cat-picker-scroll")
                            .size_full()
                            .overflow_y_scroll()
                            .track_scroll(&self.composer_category_scroll_handle)
                            .child(
                                v_flex()
                                    .p_1()
                                    .gap_0p5()
                                    .children(filtered_cats.into_iter().enumerate().map(
                                        |(idx, oc)| {
                                            let cid = oc.category.id;
                                            let active = state.selected_category_id == Some(cid);
                                            let highlighted =
                                                idx == state.category_picker_selected_index;
                                            let cat_col = resolve_category_color(
                                                &oc.category.color,
                                                palette.dark,
                                            );
                                            let parent_name = if searching && oc.is_child {
                                                oc.category
                                                    .parent_category_id
                                                    .and_then(|pid| self.category_map.get(&pid))
                                                    .map(|p| p.name.clone())
                                            } else {
                                                None
                                            };
                                            let has_template = oc
                                                .category
                                                .topic_template
                                                .as_deref()
                                                .is_some_and(|t| !t.trim().is_empty());
                                            let needs_tag =
                                                !oc.category.required_tag_groups.is_empty()
                                                    || oc.category.minimum_required_tags > 0;

                                            h_flex()
                                                .id(("composer-cat-opt", cid as usize))
                                                .w_full()
                                                .py_1()
                                                .pr_2p5()
                                                .when(oc.is_child, |row| row.pl_6())
                                                .when(!oc.is_child, |row| row.pl_2p5())
                                                .rounded(px(6.))
                                                .cursor_pointer()
                                                .items_center()
                                                .justify_between()
                                                .gap_2()
                                                .when(highlighted, |row| row.bg(palette.surface2))
                                                .when(!highlighted && active, |row| {
                                                    row.bg(palette.accent_soft.opacity(0.65))
                                                })
                                                .hover(|s| s.bg(palette.surface2))
                                                .on_click(cx.listener(move |view, _, window, cx| {
                                                    cx.stop_propagation();
                                                    view.select_composer_category(cid, window, cx);
                                                }))
                                                .child(
                                                    h_flex()
                                                        .items_center()
                                                        .gap_1p5()
                                                        .min_w_0()
                                                        .flex_1()
                                                        .child(render_category_icon(
                                                            &oc.category,
                                                            cat_col,
                                                            px(13.),
                                                        ))
                                                        .when_some(parent_name, |row, pname| {
                                                            row.child(
                                                                div()
                                                                    .flex_shrink_0()
                                                                    .text_size(px(11.5))
                                                                    .text_color(palette.text_muted)
                                                                    .child(format!("{pname} /")),
                                                            )
                                                        })
                                                        .child(
                                                            div()
                                                                .truncate()
                                                                .text_size(px(12.5))
                                                                .when(active || highlighted, |d| {
                                                                    d.font_medium()
                                                                })
                                                                .text_color(if active {
                                                                    palette.accent
                                                                } else {
                                                                    palette.text_primary
                                                                })
                                                                .child(oc.category.name.clone()),
                                                        ),
                                                )
                                                .child(
                                                    h_flex()
                                                        .flex_shrink_0()
                                                        .items_center()
                                                        .gap_1p5()
                                                        .when(has_template, |row| {
                                                            row.child(
                                                                div()
                                                                    .px_1p5()
                                                                    .py(px(1.))
                                                                    .rounded(px(4.))
                                                                    .bg(palette.background)
                                                                    .text_size(px(10.5))
                                                                    .text_color(palette.text_muted)
                                                                    .child("模板"),
                                                            )
                                                        })
                                                        .when(needs_tag, |row| {
                                                            row.child(
                                                                div()
                                                                    .px_1p5()
                                                                    .py(px(1.))
                                                                    .rounded(px(4.))
                                                                    .bg(palette.background)
                                                                    .text_size(px(10.5))
                                                                    .text_color(palette.warning)
                                                                    .child("需标签"),
                                                            )
                                                        })
                                                        .when(active, |row| {
                                                            row.child(
                                                                Icon::new(IconName::Check)
                                                                    .size(px(13.))
                                                                    .text_color(palette.accent),
                                                            )
                                                        }),
                                                )
                                        },
                                    )),
                            ),
                    )
                    .vertical_scrollbar(&self.composer_category_scroll_handle)
                    .into_any_element()
            })
            .into_any_element()
    }

    fn render_composer_tag_section(
        &self,
        state: &ComposerState,
        selected_cat_ref: Option<&SiteCategory>,
        palette: &ClaudePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if !self.can_tag_topics {
            return h_flex()
                .w_full()
                .items_center()
                .gap_1p5()
                .px_2p5()
                .py_1()
                .rounded(px(8.))
                .bg(palette.surface1)
                .border_1()
                .border_color(palette.border.opacity(0.7))
                .child(
                    Icon::new(LucideIcon::Tag)
                        .size(px(12.5))
                        .text_color(palette.text_muted),
                )
                .child(
                    div()
                        .text_size(px(12.))
                        .text_color(palette.text_muted)
                        .child("标签：当前站点或账号权限不支持添加话题标签"),
                )
                .into_any_element();
        }

        let max_tags = self.site_post_limits.max_tags_per_topic.max(1) as usize;
        let selected_count = state.selected_tags.len();
        let reached_limit = selected_count >= max_tags;
        let picker_open = state.tag_picker_open;
        let active_req_group = state.active_required_tag_group();
        let is_admin = self.current_user.as_ref().is_some_and(|u| u.admin);
        let tag_validation_err = validate_new_topic_tags(
            self.can_tag_topics,
            is_admin,
            self.current_user_moderator,
            selected_cat_ref,
            &state.selected_tags,
            active_req_group,
        )
        .err();
        let tag_search_err = state.tag_search_error.clone();

        v_flex()
            .w_full()
            .gap_1()
            .child(
                h_flex()
                    .id("composer-tag-input-box")
                    .w_full()
                    .min_h(px(32.))
                    .px_2()
                    .py_1()
                    .gap_1p5()
                    .items_center()
                    .rounded(px(8.))
                    .bg(palette.background)
                    .border_1()
                    .border_color(if picker_open {
                        palette.accent
                    } else {
                        palette.border
                    })
                    .cursor_text()
                    .on_click(cx.listener(|view, _, window, cx| {
                        view.open_composer_tag_picker(window, cx);
                    }))
                    .child(
                        h_flex()
                            .flex_1()
                            .min_w_0()
                            .flex_wrap()
                            .items_center()
                            .gap_1p5()
                            .child(
                                Icon::new(LucideIcon::Tag)
                                    .size(px(13.))
                                    .text_color(palette.text_muted),
                            )
                            .children(state.selected_tags.iter().enumerate().map(|(idx, tag)| {
                                let tag_for_remove = tag.clone();
                                h_flex()
                                    .id(("composer-selected-tag", idx))
                                    .items_center()
                                    .gap_1()
                                    .px_2()
                                    .py(px(2.))
                                    .rounded(px(6.))
                                    .bg(palette.accent_soft)
                                    .border_1()
                                    .border_color(palette.accent.opacity(0.45))
                                    .child(
                                        div()
                                            .text_size(px(12.))
                                            .font_medium()
                                            .text_color(palette.accent)
                                            .child(tag.name.clone()),
                                    )
                                    .child(
                                        div()
                                            .id(("composer-remove-tag", idx))
                                            .cursor_pointer()
                                            .rounded(px(4.))
                                            .p(px(2.))
                                            .hover(|s| s.bg(palette.accent.opacity(0.18)))
                                            .on_click(cx.listener(move |view, _, _, cx| {
                                                cx.stop_propagation();
                                                view.remove_composer_tag_selection(
                                                    &tag_for_remove,
                                                    cx,
                                                );
                                            }))
                                            .child(
                                                Icon::new(IconName::Close)
                                                    .size(px(10.))
                                                    .text_color(palette.accent),
                                            ),
                                    )
                            }))
                            .when(!reached_limit, |row| {
                                row.child(
                                    div().flex_1().min_w(px(130.)).child(
                                        Input::new(&self.composer_tags_input)
                                            .appearance(false)
                                            .bordered(false)
                                            .focus_bordered(false)
                                            .small(),
                                    ),
                                )
                            })
                            .when(reached_limit, |row| {
                                row.child(
                                    div()
                                        .text_size(px(11.5))
                                        .text_color(palette.text_muted)
                                        .child(format!("已达最多 {max_tags} 个标签上限")),
                                )
                            }),
                    )
                    .child(
                        h_flex()
                            .flex_shrink_0()
                            .items_center()
                            .gap_1()
                            .child(
                                div()
                                    .text_size(px(11.))
                                    .text_color(palette.text_muted)
                                    .child(format!("{selected_count}/{max_tags}")),
                            )
                            .child(
                                div()
                                    .id("composer-tag-picker-toggle-btn")
                                    .p(px(3.))
                                    .rounded(px(5.))
                                    .cursor_pointer()
                                    .hover(|s| s.bg(palette.surface2))
                                    .on_click(cx.listener(move |view, _, window, cx| {
                                        cx.stop_propagation();
                                        if picker_open {
                                            view.close_composer_pickers(cx);
                                        } else {
                                            view.open_composer_tag_picker(window, cx);
                                        }
                                    }))
                                    .child(
                                        Icon::new(if picker_open {
                                            IconName::ChevronUp
                                        } else {
                                            IconName::ChevronDown
                                        })
                                        .size(px(13.))
                                        .text_color(palette.text_muted),
                                    ),
                            ),
                    ),
            )
            .when_some(tag_validation_err, |col, err_msg| {
                col.child(
                    div()
                        .px_1()
                        .text_size(px(11.5))
                        .text_color(palette.warning)
                        .child(err_msg),
                )
            })
            .when_some(tag_search_err, |col, err_msg| {
                col.child(
                    h_flex()
                        .px_1()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_size(px(11.5))
                                .text_color(palette.text_muted)
                                .child(err_msg),
                        )
                        .child(
                            Button::new("composer-tag-retry-validate-btn")
                                .ghost()
                                .xsmall()
                                .label("重试校验")
                                .on_click(cx.listener(|view, _, _, cx| {
                                    view.fetch_composer_tag_candidates(false, cx);
                                })),
                        ),
                )
            })
            .into_any_element()
    }

    fn render_composer_tag_picker_panel(
        &self,
        state: &ComposerState,
        palette: &ClaudePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let tag_query = self.composer_tags_input.read(cx).value().to_string();
        let ready_options = self.composer_tag_picker_ready_options(&tag_query);
        let active_req_group = state.active_required_tag_group();
        let header_hint = if state.tag_picker_loading {
            "正在检索可选标签...".to_string()
        } else if let Some(req) = active_req_group {
            format!(
                "需从必选标签组「{}」至少选择 {} 个标签",
                req.name, req.min_count
            )
        } else {
            format!(
                "匹配标签（{}）· 点击或 ↑↓ Enter 选择",
                ready_options.len()
            )
        };

        v_flex()
            .w_full()
            .rounded(px(8.))
            .bg(palette.surface1)
            .border_1()
            .border_color(palette.border)
            .overflow_hidden()
            .child(
                h_flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .px_2p5()
                    .py_1()
                    .border_b_1()
                    .border_color(palette.border.opacity(0.6))
                    .child(
                        div()
                            .truncate()
                            .text_size(px(11.5))
                            .text_color(if active_req_group.is_some() {
                                palette.warning
                            } else {
                                palette.text_muted
                            })
                            .child(header_hint),
                    )
                    .child(
                        Button::new("composer-tag-picker-close-btn")
                            .ghost()
                            .xsmall()
                            .icon(IconName::Close)
                            .tooltip("收起标签列表（Esc）")
                            .on_click(cx.listener(|view, _, _, cx| {
                                view.close_composer_pickers(cx);
                            })),
                    ),
            )
            .child(if ready_options.is_empty() {
                let selected_cat = state
                    .selected_category_id
                    .and_then(|cid| self.category_map.get(&cid));
                let trimmed_query = tag_query.trim();
                let empty_hint = if state.tag_picker_loading {
                    "正在加载可选标签...".to_string()
                } else if state.tag_picker_forbidden {
                    state
                        .tag_picker_forbidden_message
                        .clone()
                        .unwrap_or_else(|| "当前板块或上下文不允许使用或创建该标签".to_string())
                } else if !state.tag_picker_results_online {
                    "在线标签校验暂不可用，请点击上方「重试校验」获取当前板块可用标签"
                        .to_string()
                } else if self.can_create_tag
                    && state.tag_picker_results_online
                    && !trimmed_query.is_empty()
                {
                    if !category_allows_creating_new_tags(selected_cat) {
                        if selected_cat.is_some_and(|c| c.tag_restrictions_known) {
                            "当前板块仅允许使用白名单内的已有标签，不支持新建标签".to_string()
                        } else {
                            "当前板块未在站点摘要中明确开放全局新建，请从在线搜索结果中选择已有标签"
                                .to_string()
                        }
                    } else if let Err(reason) = validate_discourse_new_tag(
                        &tag_query,
                        self.site_post_limits.max_tag_length,
                        self.site_post_limits.force_lowercase_tags,
                    ) {
                        reason.user_message()
                    } else {
                        "未找到匹配的可用标签（可修改关键字或切换板块）".to_string()
                    }
                } else {
                    "未找到匹配的可用标签（可修改关键字或切换板块）".to_string()
                };
                div()
                    .px_3()
                    .py_3()
                    .text_size(px(12.))
                    .text_color(palette.text_muted)
                    .child(empty_hint)
                    .into_any_element()
            } else {
                div()
                    .relative()
                    .h(px(168.))
                    .w_full()
                    .overflow_hidden()
                    .child(
                        div()
                            .id("composer-tag-picker-scroll")
                            .size_full()
                            .overflow_y_scroll()
                            .track_scroll(&self.composer_tag_scroll_handle)
                            .child(
                                v_flex()
                                    .p_1()
                                    .gap_0p5()
                                    .children(ready_options.into_iter().enumerate().map(
                                        |(idx, option)| {
                                            let highlighted =
                                                idx == state.tag_picker_selected_index;
                                            let (tag_sel, primary_label, sub_text, count, is_create_new) =
                                                match option {
                                                    TagPickerOption::Existing(item) => {
                                                        let show_sub = !item.text.trim().is_empty()
                                                            && item.text != item.name;
                                                        (
                                                            ComposerTagSelection::from_search_item(
                                                                &item,
                                                            ),
                                                            item.name,
                                                            show_sub.then_some(item.text),
                                                            item.count,
                                                            false,
                                                        )
                                                    }
                                                    TagPickerOption::CreateNew {
                                                        name,
                                                        rules_known,
                                                    } => (
                                                        ComposerTagSelection::from_name(
                                                            name.clone(),
                                                        ),
                                                        format!("创建并添加 #{name}"),
                                                        Some(if rules_known {
                                                            "新标签将随发帖一并创建".to_string()
                                                        } else {
                                                            "站点标签规则尚未加载，最终名称将按服务端规则规范化"
                                                                .to_string()
                                                        }),
                                                        0,
                                                        true,
                                                    ),
                                                };

                                            h_flex()
                                                .id(("composer-tag-opt", idx))
                                                .w_full()
                                                .px_2p5()
                                                .py_1()
                                                .rounded(px(6.))
                                                .cursor_pointer()
                                                .items_center()
                                                .justify_between()
                                                .gap_2()
                                                .when(highlighted, |row| row.bg(palette.surface2))
                                                .hover(|s| s.bg(palette.surface2))
                                                .on_click(cx.listener(move |view, _, window, cx| {
                                                    cx.stop_propagation();
                                                    view.add_composer_tag(
                                                        tag_sel.clone(),
                                                        window,
                                                        cx,
                                                    );
                                                }))
                                                .child(
                                                    h_flex()
                                                        .items_center()
                                                        .gap_1p5()
                                                        .min_w_0()
                                                        .flex_1()
                                                        .child(
                                                            if is_create_new {
                                                                Icon::new(IconName::Plus)
                                                            } else {
                                                                Icon::new(LucideIcon::Tag)
                                                            }
                                                            .size(px(12.))
                                                            .text_color(if highlighted || is_create_new {
                                                                palette.accent
                                                            } else {
                                                                palette.text_muted
                                                            }),
                                                        )
                                                        .child(
                                                            div()
                                                                .truncate()
                                                                .text_size(px(12.5))
                                                                .when(highlighted || is_create_new, |d| {
                                                                    d.font_medium()
                                                                })
                                                                .text_color(if is_create_new {
                                                                    palette.accent
                                                                } else {
                                                                    palette.text_primary
                                                                })
                                                                .child(primary_label),
                                                        )
                                                        .when_some(sub_text, |row, sub| {
                                                            row.child(
                                                                div()
                                                                    .truncate()
                                                                    .text_size(px(11.5))
                                                                    .text_color(palette.text_muted)
                                                                    .child(sub),
                                                            )
                                                        }),
                                                )
                                                .when(count > 0, |row| {
                                                    row.child(
                                                        div()
                                                            .flex_shrink_0()
                                                            .text_size(px(11.))
                                                            .text_color(palette.text_muted)
                                                            .child(format!("{count} 篇")),
                                                    )
                                                })
                                        },
                                    )),
                            ),
                    )
                    .vertical_scrollbar(&self.composer_tag_scroll_handle)
                    .into_any_element()
            })
            .into_any_element()
    }
}
