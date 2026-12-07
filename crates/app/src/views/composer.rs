//! 原生 Markdown 编辑器：默认采用非阻塞底部停靠抽屉（支持高度调节与折叠最小化），可选设置切换回模态浮层。

use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};

use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, ExternalPaths, InteractiveElement as _,
    IntoElement, KeyDownEvent, MouseButton, MouseDownEvent, ParentElement as _, RenderOnce,
    StatefulInteractiveElement as _, Styled, Subscription, WeakEntity, Window,
    assets::IconName as LucideIcon,
    component::{
        Disableable as _, Icon, IconName, Sizable as _, StyledExt as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        input::{Input, InputEvent, InputState, Textarea},
        scroll::ScrollableElement as _,
        text::TextView,
        v_flex,
    },
    div, prelude::FluentBuilder as _, px, rgba,
};
use linuxdo_discourse::{ComposerTagSelection, SiteCategory, validate_discourse_new_tag};

use super::components::{
    build_text_tooltip, render_category_icon, render_loading_spinner, render_round_avatar,
    style_rich_text_view,
};
use crate::{
    composer_autocomplete::AutocompleteKind,
    theme::{ClaudePalette, resolve_category_color},
    workspace::{
        ComposerMode, ComposerState, ComposerUploadStatus, ComposerUploadTask, DraftSaveMode,
        PmRecipientCandidate, TagPickerOption, WorkspaceView, category_allows_creating_new_tags,
        composer_has_local_edits, extract_upload_short_urls, filter_creatable_composer_categories,
        strip_html_plain_text, validate_new_topic_tags,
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
                                            .tooltip("关闭编辑器（Ctrl+W）")
                                            .on_click(cx.listener(|view, _, window, cx| {
                                                view.request_close_composer(cx);
                                                if view.composer.is_none() {
                                                    view.focus_workspace_root(window, cx);
                                                }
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
        let fallback_body_h = match &state.mode {
            ComposerMode::NewTopic => (dock_height - 320.0).max(72.0),
            ComposerMode::PrivateMessage { .. } => (dock_height - 250.0).max(72.0),
            _ => (dock_height - 196.0).max(80.0),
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
                        .capture_key_down(cx.listener(|view, ev: &KeyDownEvent, window, cx| {
                            if composer_ctrl_w_matches(ev) {
                                cx.stop_propagation();
                                view.request_close_composer(cx);
                                if view.composer.is_none() {
                                    view.focus_workspace_root(window, cx);
                                }
                            }
                        }))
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
        let fallback_body_h = match &state.mode {
            ComposerMode::NewTopic | ComposerMode::PrivateMessage { .. } => 300.0,
            _ => 420.0,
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
                        view.request_close_composer(cx);
                        if view.composer.is_none() {
                            view.focus_workspace_root(window, cx);
                        }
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
                        .capture_key_down(cx.listener(|view, ev: &KeyDownEvent, window, cx| {
                            if composer_ctrl_w_matches(ev) {
                                cx.stop_propagation();
                                view.request_close_composer(cx);
                                if view.composer.is_none() {
                                    view.focus_workspace_root(window, cx);
                                }
                            }
                        }))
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
                            .capture_key_down(cx.listener(|view, ev: &KeyDownEvent, window, cx| {
                                if composer_ctrl_w_matches(ev) {
                                    cx.stop_propagation();
                                    view.request_close_composer(cx);
                                    if view.composer.is_none() {
                                        view.focus_workspace_root(window, cx);
                                    }
                                }
                            }))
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
                "保存话题",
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
        let is_new_topic = matches!(state.mode, ComposerMode::NewTopic);
        let is_edit_post = matches!(state.mode, ComposerMode::EditPost { .. });
        let is_edit_topic = matches!(state.mode, ComposerMode::EditTopic { .. });
        let is_reply = matches!(state.mode, ComposerMode::Reply { .. });
        let is_pm = matches!(state.mode, ComposerMode::PrivateMessage { .. });
        let edit_topic_is_pm = match &state.mode {
            ComposerMode::EditTopic { topic_id, .. } => self
                .detail
                .as_ref()
                .filter(|d| d.data.id == *topic_id)
                .is_some_and(|d| d.data.is_private_message()),
            _ => false,
        };
        let body_loading_locked = is_edit_post && state.loading_raw;
        let (body_preview_md, unresolved_upload_urls) = if state.preview_mode && !is_edit_topic {
            let resolved = self.preview_markdown_with_resolved_uploads(&body_value);
            let unresolved = extract_upload_short_urls(&resolved);
            (
                format_discourse_bbcode_for_markdown_preview(&resolved),
                unresolved,
            )
        } else {
            (String::new(), Vec::new())
        };
        let (min_body_len, max_body_len, title_limits) = self.composer_length_requirements();
        let body_chars = self.composer_effective_body_chars(cx);
        let raw_total_chars = body_value.trim().chars().count();
        let body_invalid =
            !is_edit_topic && (body_chars < min_body_len || raw_total_chars > max_body_len);
        let title_chars = title_value.trim().chars().count();
        let title_invalid = title_limits
            .is_some_and(|(min_t, max_t)| title_chars < min_t || title_chars > max_t);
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
            && !is_edit_topic
            && !state.draft_conflict
            && has_local_edits
            && !state.submitting
            && (!auto_draft_enabled
                || state.draft_saved_content_version != Some(state.content_version));
        let pm_recipients = match &state.mode {
            ComposerMode::PrivateMessage { recipients } => recipients.as_slice(),
            _ => &[],
        };
        let weak_view = cx.weak_entity();
        let weak_paste = cx.weak_entity();
        let weak_drop = cx.weak_entity();
        let slot_cell = self.composer_body_slot_height.clone();
        let weak_measure = cx.weak_entity();

        v_flex()
            .size_full()
            .min_h_0()
            .overflow_hidden()
            .when(!is_edit_topic, |el| {
                el.on_children_prepainted(move |children_bounds, _, app| {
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
                            .when(!is_edit_topic, |row| {
                                row.child(
                                    Button::new("composer-toggle-preview-btn")
                                        .ghost()
                                        .small()
                                        .disabled(body_loading_locked || state.submitting)
                                        .icon(LucideIcon::Eye)
                                        .label(if state.preview_mode {
                                            "返回编辑"
                                        } else {
                                            "实时预览"
                                        })
                                        .tooltip(if body_loading_locked {
                                            "正在拉取最新源码，加载完成后可预览"
                                        } else if state.preview_mode {
                                            "返回 Markdown 编辑"
                                        } else {
                                            "切换实时预览"
                                        })
                                        .on_click(cx.listener(|view, _, _, cx| {
                                            view.toggle_composer_preview(cx);
                                        })),
                                )
                            })
                            .child(
                                Button::new("composer-close-btn")
                                    .ghost()
                                    .small()
                                    .icon(IconName::Close)
                                    .tooltip("关闭编辑器（Ctrl+W）")
                                    .on_click(cx.listener(|view, _, window, cx| {
                                        view.request_close_composer(cx);
                                        if view.composer.is_none() {
                                            view.focus_workspace_root(window, cx);
                                        }
                                    })),
                            ),
                    ),
            )
            // 2. 各模式专属元信息区域（NewTopic 元数据 / PrivateMessage 收件人+标题 / Reply 目标栏 / EditPost 编辑理由与加载锁）
            .when(is_new_topic, |col| {
                col.child(self.render_topic_metadata_section(state, true, false, palette, cx))
            })
            .when(is_pm, |col| {
                col.child(self.render_pm_metadata_section(state, pm_recipients, palette, cx))
            })
            .when(is_reply, |col| {
                if let Some(reply_bar) = self.render_reply_target_section(state, palette, cx) {
                    col.child(reply_bar)
                } else {
                    col
                }
            })
            .when(is_edit_post, |col| {
                col.child(self.render_edit_post_meta_section(state, palette, cx))
            })
            // 3. Markdown 快捷工具栏（EditTopic 无正文故隐藏）
            .when(!is_edit_topic && !state.preview_mode, |col| {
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
                let toolbar_locked = body_loading_locked || state.submitting;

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
                                            .disabled(toolbar_locked)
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
                                        .disabled(toolbar_locked)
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
                                        .disabled(toolbar_locked)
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
                                        .disabled(toolbar_locked)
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
                                        .disabled(toolbar_locked)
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
                                        .disabled(toolbar_locked)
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
                                        .disabled(self.composer_ai_loading || toolbar_locked)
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
                                        .disabled(self.composer_ai_loading || toolbar_locked)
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
                        .when(emoji_picker_open && !toolbar_locked, |bar| {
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
            // 3.5 单文件上传任务队列条
            .when(!is_edit_topic && !state.upload_tasks.is_empty(), |col| {
                col.child(self.render_upload_tasks_bar(&state.upload_tasks, palette, cx))
            })
            // 4. 槽位区域（EditTopic 为元信息编辑滚动区；其余模式为正文编辑/预览区，恒居倒数第二位）
            .child(if is_edit_topic {
                div()
                    .id("composer-edit-topic-body")
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .overflow_y_scroll()
                    .child(
                        v_flex()
                            .w_full()
                            .gap_2()
                            .child(self.render_topic_metadata_section(
                                state,
                                false,
                                edit_topic_is_pm,
                                palette,
                                cx,
                            ))
                            .child(
                                div()
                                    .px_4()
                                    .pb_3()
                                    .text_size(px(12.))
                                    .text_color(palette.text_muted)
                                    .child(if edit_topic_is_pm {
                                        "提示：站内私信仅支持修改标题；保存后将同步更新当前私信标题。"
                                    } else {
                                        "提示：仅保存话题标题、所属板块与标签变更，不会改动一楼正文内容。"
                                    }),
                            ),
                    )
                    .into_any_element()
            } else {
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
                            let locked = view.composer.as_ref().is_some_and(|c| {
                                c.submitting
                                    || matches!(c.mode, ComposerMode::EditTopic { .. })
                                    || (matches!(c.mode, ComposerMode::EditPost { .. })
                                        && c.loading_raw)
                            });
                            if !locked {
                                view.handle_composer_drop_paths(paths, window, cx);
                            }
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
                            .child(if body_value.trim().is_empty() {
                                div()
                                    .text_size(px(14.))
                                    .text_color(palette.text_muted)
                                    .child("正文为空，切换回编辑模式输入内容")
                                    .into_any_element()
                            } else {
                                v_flex()
                                    .w_full()
                                    .gap_2()
                                    .when(!unresolved_upload_urls.is_empty(), |col| {
                                        col.child(
                                            h_flex()
                                                .w_full()
                                                .px_2p5()
                                                .py_1()
                                                .rounded(px(6.))
                                                .bg(palette.surface1)
                                                .border_1()
                                                .border_color(palette.border)
                                                .items_center()
                                                .justify_between()
                                                .gap_2()
                                                .child(
                                                    div()
                                                        .text_size(px(11.5))
                                                        .text_color(palette.text_muted)
                                                        .child(format!(
                                                            "检测到 {} 个 upload:// 短链尚未替换为真实预览 URL",
                                                            unresolved_upload_urls.len()
                                                        )),
                                                )
                                                .child(
                                                    Button::new("composer-preview-resolve-uploads-btn")
                                                        .ghost()
                                                        .xsmall()
                                                        .icon(LucideIcon::RefreshCw)
                                                        .label("解析图片链接")
                                                        .on_click(cx.listener(|view, _, _, cx| {
                                                            view.resolve_composer_preview_upload_urls(cx);
                                                        })),
                                                ),
                                        )
                                    })
                                    .child(
                                        style_rich_text_view(
                                            TextView::markdown(
                                                "composer-md-preview",
                                                body_preview_md,
                                            ),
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
                                                let mode =
                                                    super::detail::classify_post_link_click(event);
                                                Self::handle_post_link_click_with_mode(
                                                    url.as_ref(),
                                                    &weak,
                                                    mode,
                                                    cx,
                                                );
                                            }
                                        }),
                                    )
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
                                    .disabled(body_loading_locked || state.submitting)
                                    .on_paste(move |item, window, app| {
                                        weak_paste
                                            .update(app, |view, cx| {
                                                let locked = view.composer.as_ref().is_some_and(|c| {
                                                    c.submitting
                                                        || (matches!(
                                                            c.mode,
                                                            ComposerMode::EditPost { .. }
                                                        ) && c.loading_raw)
                                                });
                                                if locked {
                                                    false
                                                } else {
                                                    view.handle_composer_paste(item, window, cx)
                                                }
                                            })
                                            .unwrap_or(false)
                                    }),
                            )
                            .when(body_loading_locked, |box_el| {
                                box_el.child(
                                    h_flex()
                                        .id("composer-loading-raw-overlay")
                                        .occlude()
                                        .absolute()
                                        .inset_0()
                                        .rounded(px(8.))
                                        .bg(palette.background.opacity(0.76))
                                        .items_center()
                                        .justify_center()
                                        .gap_2()
                                        .child(render_loading_spinner(
                                            "composer-body-loading-raw-spinner",
                                            px(16.),
                                            Some(palette.accent),
                                        ))
                                        .child(
                                            div()
                                                .text_size(px(13.))
                                                .font_medium()
                                                .text_color(palette.text_secondary)
                                                .child("正在从服务端拉取该楼层最新 Markdown 源码，请稍候..."),
                                        ),
                                )
                            })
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
                                                            r.child(render_loading_spinner(
                                                                "composer-ac-loading",
                                                                px(11.),
                                                                Some(palette.text_muted),
                                                            ))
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
                    })
                    .into_any_element()
            })
            // 5. 底栏：可选 409 草稿冲突双按钮提示条 + 实时有效净字数校验 / 状态 + 关闭 / 提交按钮
            .child(
                v_flex()
                    .flex_shrink_0()
                    .border_t_1()
                    .border_color(palette.border)
                    .when(state.draft_conflict, |col| {
                        col.child(self.render_draft_conflict_banner(
                            state,
                            account_switching,
                            palette,
                            cx,
                        ))
                    })
                    .child(
                        h_flex()
                            .px_4()
                            .py_2()
                            .items_center()
                            .justify_between()
                            .gap_3()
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
                                    .when(!is_edit_topic, |row| {
                                        let body_label = if body_chars != raw_total_chars {
                                            format!(
                                                "净字数 {body_chars} (总 {raw_total_chars})/{min_body_len}..{max_body_len}"
                                            )
                                        } else {
                                            format!("正文 {body_chars}/{min_body_len}..{max_body_len}")
                                        };
                                        row.child(
                                            div()
                                                .id("composer-body-char-count")
                                                .flex_shrink_0()
                                                .text_size(px(11.5))
                                                .font_medium()
                                                .text_color(if body_invalid {
                                                    palette.error
                                                } else {
                                                    palette.text_secondary
                                                })
                                                .tooltip(build_text_tooltip(
                                                    "有效净字数已自动剥离 [quote] 引用块与上传占位符，与发布前校验口径一致",
                                                ))
                                                .child(body_label),
                                        )
                                    })
                                    .child(
                                        div()
                                            .truncate()
                                            .text_size(px(12.))
                                            .text_color(if state.draft_conflict {
                                                palette.error
                                            } else if uploading_count > 0 || body_loading_locked {
                                                palette.accent
                                            } else {
                                                palette.text_muted
                                            })
                                            .child(if body_loading_locked {
                                                "正在从服务端拉取最新源码，加载完成前已禁用输入与提交..."
                                                    .to_string()
                                            } else if uploading_count > 0 {
                                                format!("正在上传 {uploading_count} 个文件，完成后可发送...")
                                            } else if is_edit_topic {
                                                state.draft_status.clone().unwrap_or_else(|| {
                                                    "Ctrl+Enter 保存话题元信息".to_string()
                                                })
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
                                    .when(show_manual_save_draft, |row| {
                                        row.child(
                                            Button::new("composer-manual-save-draft-btn")
                                                .ghost()
                                                .small()
                                                .disabled(account_switching || body_loading_locked)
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
                                            .label("关闭")
                                            .tooltip("关闭编辑器（未保存修改将提示保存或放弃，Ctrl+W）")
                                            .on_click(cx.listener(|view, _, window, cx| {
                                                view.request_close_composer(cx);
                                                if view.composer.is_none() {
                                                    view.focus_workspace_root(window, cx);
                                                }
                                            })),
                                    )
                                    .child(
                                        Button::new("composer-submit-btn")
                                            .primary()
                                            .small()
                                            .disabled(
                                                state.submitting
                                                    || body_loading_locked
                                                    || (!is_edit_topic && uploading_count > 0)
                                                    || has_pending_uncertain
                                                    || has_in_flight_submit
                                                    || account_switching,
                                            )
                                            .icon(IconName::Check)
                                            .loading(state.submitting || has_in_flight_submit)
                                            .loading_icon(IconName::LoaderCircle)
                                            .label(if account_switching {
                                                "切换账号中...".to_string()
                                            } else if body_loading_locked {
                                                "拉取源码中...".to_string()
                                            } else if state.submitting {
                                                "正在发送...".to_string()
                                            } else if has_in_flight_submit {
                                                "重发进行中...".to_string()
                                            } else if !is_edit_topic && uploading_count > 0 {
                                                format!("上传中({uploading_count})...")
                                            } else if has_pending_uncertain {
                                                "存在未决提交，请下方处理".to_string()
                                            } else {
                                                format!("{submit_label} (Ctrl+Enter)")
                                            })
                                            .tooltip(if account_switching {
                                                "正在切换账号，请稍候完成后再发送"
                                            } else if body_loading_locked {
                                                "正在拉取楼层最新源码，完成后即可编辑保存"
                                            } else if has_in_flight_submit {
                                                "当前目标已有旧快照重发请求正在发送中，请等待其完成"
                                            } else if has_pending_uncertain {
                                                "存在同目标的未知结果提交，请先在底部操作条只读核对、重新发送或放弃提示"
                                            } else {
                                                "提交保存（Ctrl+Enter）"
                                            })
                                            .on_click(cx.listener(|view, _, window, cx| {
                                                view.submit_composer(window, cx);
                                            })),
                                    ),
                            ),
                    ),
            )
            .into_any_element()
    }

    fn render_draft_conflict_banner(
        &self,
        state: &ComposerState,
        account_switching: bool,
        palette: &ClaudePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let conflict_hint = state
            .draft_status
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or("检测到云端草稿版本冲突（409），自动保存已暂停以防覆写他端修改");
        h_flex()
            .id("composer-draft-conflict-banner")
            .w_full()
            .px_4()
            .py_1p5()
            .items_center()
            .justify_between()
            .gap_2()
            .bg(palette.error.opacity(0.10))
            .border_b_1()
            .border_color(palette.error.opacity(0.35))
            .child(
                h_flex()
                    .items_center()
                    .gap_1p5()
                    .min_w_0()
                    .flex_1()
                    .child(
                        Icon::new(IconName::TriangleAlert)
                            .size(px(13.5))
                            .text_color(palette.error),
                    )
                    .child(
                        div()
                            .truncate()
                            .text_size(px(12.))
                            .font_medium()
                            .text_color(palette.error)
                            .child(conflict_hint.to_string()),
                    ),
            )
            .child(
                h_flex()
                    .flex_shrink_0()
                    .items_center()
                    .gap_1p5()
                    .child(
                        Button::new("composer-reload-cloud-draft-btn")
                            .outline()
                            .small()
                            .disabled(state.submitting || account_switching)
                            .icon(LucideIcon::Download)
                            .label("拉取云端覆盖本地")
                            .tooltip("从服务端重新拉取最新云端草稿覆写本地并解除 409 冲突")
                            .on_click(cx.listener(|view, _, window, cx| {
                                view.reload_cloud_draft_for_composer(window, cx);
                            })),
                    )
                    .child(
                        Button::new("composer-force-draft-btn")
                            .outline()
                            .small()
                            .disabled(state.submitting || account_switching)
                            .icon(LucideIcon::Upload)
                            .label("强制覆盖云端")
                            .tooltip("忽略版本冲突并强行用当前本地内容覆盖云端草稿")
                            .on_click(cx.listener(|view, _, _, cx| {
                                view.force_save_composer_draft(cx);
                            })),
                    ),
            )
            .into_any_element()
    }

    fn render_topic_metadata_section(
        &self,
        state: &ComposerState,
        is_new_topic: bool,
        is_pm_topic: bool,
        palette: &ClaudePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let selected_cat_ref = state
            .selected_category_id
            .and_then(|cid| self.category_map.get(&cid));
        let parent_cat_ref = selected_cat_ref
            .and_then(|cat| cat.parent_category_id)
            .and_then(|pid| self.category_map.get(&pid));
        let allow_uncategorized = self.site_post_limits.allow_uncategorized_topics;
        let can_featured_link = is_new_topic && self.can_use_composer_featured_link();
        let forces_post_voting = is_new_topic && self.active_category_forces_post_voting();
        let site_has_post_voting = self.ordered_categories.iter().any(|oc| {
            oc.category.create_as_post_voting_default || oc.category.only_post_voting_in_this_category
        });
        let show_post_voting = is_new_topic
            && (forces_post_voting
                || state.create_as_post_voting
                || selected_cat_ref.is_some_and(|c| c.create_as_post_voting_default)
                || site_has_post_voting);

        v_flex()
            .flex_shrink_0()
            .px_4()
            .py_2()
            .gap_1p5()
            .border_b_1()
            .border_color(palette.border.opacity(0.6))
            .child(Input::new(&self.composer_title_input).disabled(state.submitting))
            .when(!is_pm_topic, |col| {
                col.child(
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
                                                    .child(if allow_uncategorized {
                                                        "未分类（当前站点允许无分类话题）"
                                                    } else {
                                                        "请选择发布板块"
                                                    }),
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
                        .when(is_new_topic && allow_uncategorized && state.selected_category_id.is_some(), |row| {
                            row.child(
                                Button::new("composer-clear-category-btn")
                                    .ghost()
                                    .small()
                                    .disabled(state.submitting)
                                    .icon(IconName::Close)
                                    .label("清除分类")
                                    .tooltip("取消已选板块，设为无分类话题")
                                    .on_click(cx.listener(|view, _, window, cx| {
                                        view.clear_composer_category(window, cx);
                                    })),
                            )
                        })
                        .when(is_new_topic && state.applied_topic_template.is_some(), |row| {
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
            })
            .when(can_featured_link, |col| {
                col.child(ComposerFeaturedLinkInputRow {
                    instance_id: state.instance_id,
                    value: state.featured_link.clone(),
                    disabled: state.submitting,
                    palette: *palette,
                    weak_view: cx.weak_entity(),
                })
            })
            .when(show_post_voting, |col| {
                let active = forces_post_voting || state.create_as_post_voting;
                col.child(
                    h_flex()
                        .w_full()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .child(
                            h_flex()
                                .id("composer-post-voting-toggle-btn")
                                .px_2p5()
                                .py_1()
                                .rounded(px(7.))
                                .cursor_pointer()
                                .items_center()
                                .gap_1p5()
                                .bg(if active {
                                    palette.accent_soft
                                } else {
                                    palette.background
                                })
                                .border_1()
                                .border_color(if active {
                                    palette.accent.opacity(0.6)
                                } else {
                                    palette.border
                                })
                                .hover(|s| s.border_color(palette.accent.opacity(0.8)))
                                .tooltip(build_text_tooltip(if forces_post_voting {
                                    "当前板块强制所有新话题以 Post Voting 问答投票模式发布"
                                } else {
                                    "开启后该话题楼层将支持问答投票排序（create_as_post_voting）"
                                }))
                                .on_click(cx.listener(|view, _, _, cx| {
                                    view.toggle_composer_post_voting(cx);
                                }))
                                .child(
                                    if active {
                                        Icon::new(IconName::Check)
                                    } else {
                                        Icon::new(LucideIcon::Vote)
                                    }
                                    .size(px(12.5))
                                    .text_color(if active {
                                        palette.accent
                                    } else {
                                        palette.text_muted
                                    }),
                                )
                                .child(
                                    div()
                                        .text_size(px(12.))
                                        .when(active, |d| d.font_medium())
                                        .text_color(if active {
                                            palette.accent
                                        } else {
                                            palette.text_secondary
                                        })
                                        .child(if forces_post_voting {
                                            "问答投票帖（当前板块强制启用）"
                                        } else if active {
                                            "已开启：创建为问答投票帖（Post Voting）"
                                        } else {
                                            "创建为问答投票帖（Post Voting）"
                                        }),
                                ),
                        ),
                )
            })
            .into_any_element()
    }

    fn render_pm_metadata_section(
        &self,
        state: &ComposerState,
        recipients: &[String],
        palette: &ClaudePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let show_candidates = !self.pm_recipient_candidates.is_empty()
            || self.pm_recipient_search_loading
            || self.pm_recipient_search_error.is_some();

        v_flex()
            .flex_shrink_0()
            .px_4()
            .py_2()
            .gap_1p5()
            .border_b_1()
            .border_color(palette.border.opacity(0.6))
            .child(
                h_flex()
                    .w_full()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_size(px(12.))
                            .text_color(palette.text_muted)
                            .child("收件人："),
                    )
                    .child(
                        h_flex()
                            .id("composer-pm-recipients-box")
                            .flex_1()
                            .min_w_0()
                            .min_h(px(32.))
                            .px_2()
                            .py_1()
                            .gap_1p5()
                            .items_center()
                            .rounded(px(8.))
                            .bg(palette.background)
                            .border_1()
                            .border_color(if recipients.is_empty() {
                                palette.warning.opacity(0.65)
                            } else {
                                palette.border
                            })
                            .child(
                                h_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .flex_wrap()
                                    .items_center()
                                    .gap_1p5()
                                    .children(recipients.iter().enumerate().map(|(idx, uname)| {
                                        let uname_remove = uname.clone();
                                        h_flex()
                                            .id(("composer-pm-recipient-chip", idx))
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
                                                    .child(format!("@{uname}")),
                                            )
                                            .child(
                                                div()
                                                    .id(("composer-pm-remove-recipient", idx))
                                                    .cursor_pointer()
                                                    .rounded(px(4.))
                                                    .p(px(2.))
                                                    .hover(|s| s.bg(palette.accent.opacity(0.18)))
                                                    .on_click(cx.listener(move |view, _, _, cx| {
                                                        cx.stop_propagation();
                                                        if !view
                                                            .composer
                                                            .as_ref()
                                                            .is_some_and(|c| c.submitting)
                                                        {
                                                            view.remove_pm_recipient(
                                                                &uname_remove,
                                                                cx,
                                                            );
                                                        }
                                                    }))
                                                    .child(
                                                        Icon::new(IconName::Close)
                                                            .size(px(10.))
                                                            .text_color(palette.accent),
                                                    ),
                                            )
                                    }))
                                    .child(
                                        div().flex_1().min_w(px(150.)).child(
                                            Input::new(&self.composer_pm_recipient_input)
                                                .appearance(false)
                                                .bordered(false)
                                                .focus_bordered(false)
                                                .disabled(state.submitting)
                                                .small(),
                                        ),
                                    ),
                            )
                            .child(
                                h_flex()
                                    .flex_shrink_0()
                                    .items_center()
                                    .gap_1()
                                    .when(self.pm_recipient_search_loading, |row| {
                                        row.child(render_loading_spinner(
                                            "composer-pm-search-spinner",
                                            px(12.),
                                            Some(palette.accent),
                                        ))
                                    })
                                    .child(
                                        div()
                                            .text_size(px(11.))
                                            .text_color(if recipients.is_empty() {
                                                palette.warning
                                            } else {
                                                palette.text_muted
                                            })
                                            .child(format!("{} 位", recipients.len())),
                                    ),
                            ),
                    ),
            )
            .when(show_candidates, |col| {
                col.child(self.render_pm_recipient_candidates_panel(
                    &self.pm_recipient_candidates,
                    palette,
                    cx,
                ))
            })
            .child(
                h_flex()
                    .w_full()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_size(px(12.))
                            .text_color(palette.text_muted)
                            .child("主题："),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(Input::new(&self.composer_title_input).disabled(state.submitting)),
                    ),
            )
            .into_any_element()
    }

    fn render_pm_recipient_candidates_panel(
        &self,
        candidates: &[PmRecipientCandidate],
        palette: &ClaudePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        v_flex()
            .id("composer-pm-candidate-panel")
            .w_full()
            .rounded(px(8.))
            .bg(palette.surface1)
            .border_1()
            .border_color(palette.border_strong)
            .overflow_hidden()
            .child(if let Some(err) = &self.pm_recipient_search_error {
                div()
                    .px_3()
                    .py_2()
                    .text_size(px(12.))
                    .text_color(palette.error)
                    .child(err.clone())
                    .into_any_element()
            } else if candidates.is_empty() {
                div()
                    .px_3()
                    .py_2()
                    .text_size(px(12.))
                    .text_color(palette.text_muted)
                    .child(if self.pm_recipient_search_loading {
                        "正在检索用户或可私信群组..."
                    } else {
                        "未找到匹配收件人"
                    })
                    .into_any_element()
            } else {
                div()
                    .id("composer-pm-candidates-scroll")
                    .w_full()
                    .max_h(px(124.))
                    .overflow_y_scroll()
                    .child(
                        v_flex()
                            .p_1()
                            .gap_0p5()
                            .children(candidates.iter().enumerate().map(|(idx, cand)| {
                                let uname = cand.username.clone();
                                h_flex()
                                    .id(("composer-pm-candidate-row", idx))
                                    .w_full()
                                    .px_2p5()
                                    .py_1()
                                    .rounded(px(6.))
                                    .cursor_pointer()
                                    .items_center()
                                    .justify_between()
                                    .gap_2()
                                    .hover(|s| s.bg(palette.surface2))
                                    .on_click(cx.listener(move |view, _, window, cx| {
                                        cx.stop_propagation();
                                        view.add_pm_recipient(uname.clone(), Some(window), cx);
                                    }))
                                    .child(
                                        h_flex()
                                            .items_center()
                                            .gap_1p5()
                                            .min_w_0()
                                            .flex_1()
                                            .child(if cand.is_group {
                                                div()
                                                    .w(px(18.))
                                                    .h(px(18.))
                                                    .rounded_full()
                                                    .flex_shrink_0()
                                                    .bg(palette.accent_soft)
                                                    .flex()
                                                    .items_center()
                                                    .justify_center()
                                                    .child(
                                                        Icon::new(LucideIcon::Users)
                                                            .size(px(11.))
                                                            .text_color(palette.accent),
                                                    )
                                                    .into_any_element()
                                            } else {
                                                render_round_avatar(
                                                    cand.avatar_url.as_deref(),
                                                    &cand.username,
                                                    px(18.),
                                                    palette,
                                                    None,
                                                    false,
                                                )
                                            })
                                            .child(
                                                div()
                                                    .truncate()
                                                    .text_size(px(12.5))
                                                    .font_medium()
                                                    .text_color(palette.text_primary)
                                                    .child(cand.username.clone()),
                                            )
                                            .when_some(cand.display_name.clone(), |row, dname| {
                                                row.child(
                                                    div()
                                                        .truncate()
                                                        .text_size(px(11.5))
                                                        .text_color(palette.text_muted)
                                                        .child(dname),
                                                )
                                            }),
                                    )
                                    .child(
                                        div()
                                            .flex_shrink_0()
                                            .px_1p5()
                                            .py(px(1.))
                                            .rounded(px(4.))
                                            .bg(palette.background)
                                            .text_size(px(10.5))
                                            .text_color(if cand.is_group {
                                                palette.accent
                                            } else {
                                                palette.text_muted
                                            })
                                            .child(if cand.is_group {
                                                "可私信群组"
                                            } else {
                                                "用户"
                                            }),
                                    )
                            })),
                    )
                    .into_any_element()
            })
            .into_any_element()
    }

    fn render_reply_target_section(
        &self,
        state: &ComposerState,
        palette: &ClaudePalette,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let ComposerMode::Reply {
            topic_id,
            topic_title,
            reply_to_post_number,
            reply_to_username,
        } = &state.mode
        else {
            return None;
        };

        let has_target_post = reply_to_post_number.is_some() || reply_to_username.is_some();
        let slow_mode_secs = self.active_topic_slow_mode_seconds();
        let is_staff = self.current_user.as_ref().is_some_and(|u| u.admin)
            || self.current_user_moderator;
        let reply_is_pm = self
            .detail
            .as_ref()
            .filter(|d| d.data.id == *topic_id)
            .is_some_and(|d| d.data.is_private_message());
        let show_whisper = is_staff && !reply_is_pm;

        if !has_target_post && slow_mode_secs.is_none() && !show_whisper {
            return None;
        }

        let target_excerpt = reply_to_post_number.and_then(|pno| {
            self.detail
                .as_ref()
                .filter(|d| d.data.id == *topic_id)
                .and_then(|d| {
                    d.rendered_posts
                        .iter()
                        .find(|rp| rp.post.post_number == pno)
                        .map(|rp| {
                            let plain = strip_html_plain_text(&rp.clean_html);
                            let compact: String =
                                plain.split_whitespace().collect::<Vec<_>>().join(" ");
                            compact_preview_chars(&compact, 72)
                        })
                })
                .filter(|s| !s.is_empty())
        });

        let target_summary = match (reply_to_post_number, reply_to_username.as_deref()) {
            (Some(no), Some(user)) => format!("回复 #{no} @{user}"),
            (Some(no), None) => format!("回复 #{no} 楼"),
            (None, Some(user)) => format!("回复 @{user}"),
            (None, None) => format!("回复话题：{topic_title}"),
        };

        Some(
            h_flex()
                .id("composer-reply-target-bar")
                .flex_shrink_0()
                .px_4()
                .py_1p5()
                .items_center()
                .justify_between()
                .gap_2()
                .bg(palette.background)
                .border_b_1()
                .border_color(palette.border.opacity(0.6))
                .child(
                    h_flex()
                        .items_center()
                        .gap_2()
                        .min_w_0()
                        .flex_1()
                        .child(
                            Icon::new(if has_target_post {
                                LucideIcon::Reply
                            } else {
                                LucideIcon::MessageSquare
                            })
                            .size(px(13.))
                            .text_color(palette.accent),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .text_size(px(12.))
                                .font_medium()
                                .text_color(palette.text_primary)
                                .child(target_summary),
                        )
                        .when_some(target_excerpt, |row, excerpt| {
                            row.child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(px(11.5))
                                    .text_color(palette.text_muted)
                                    .child(format!("「{excerpt}」")),
                            )
                        }),
                )
                .child(
                    h_flex()
                        .flex_shrink_0()
                        .items_center()
                        .gap_1p5()
                        .when_some(slow_mode_secs, |row, secs| {
                            row.child(
                                div()
                                    .px_2()
                                    .py(px(2.))
                                    .rounded(px(5.))
                                    .bg(palette.warning.opacity(0.14))
                                    .border_1()
                                    .border_color(palette.warning.opacity(0.4))
                                    .text_size(px(11.))
                                    .text_color(palette.warning)
                                    .child(format!("慢速模式 {secs}s")),
                            )
                        })
                        .when(show_whisper, |row| {
                            let active = state.is_whisper;
                            row.child(
                                h_flex()
                                    .id("composer-whisper-toggle-btn")
                                    .px_2()
                                    .py(px(3.))
                                    .rounded(px(6.))
                                    .cursor_pointer()
                                    .items_center()
                                    .gap_1()
                                    .bg(if active {
                                        palette.accent_soft
                                    } else {
                                        palette.surface1
                                    })
                                    .border_1()
                                    .border_color(if active {
                                        palette.accent.opacity(0.6)
                                    } else {
                                        palette.border
                                    })
                                    .hover(|s| s.border_color(palette.accent.opacity(0.8)))
                                    .tooltip(build_text_tooltip(
                                        "悄悄话回复仅管理员与版主可见（whisper）",
                                    ))
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        view.toggle_composer_whisper(cx);
                                    }))
                                    .child(
                                        Icon::new(LucideIcon::EyeOff)
                                            .size(px(11.5))
                                            .text_color(if active {
                                                palette.accent
                                            } else {
                                                palette.text_muted
                                            }),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(11.5))
                                            .when(active, |d| d.font_medium())
                                            .text_color(if active {
                                                palette.accent
                                            } else {
                                                palette.text_secondary
                                            })
                                            .child(if active { "悄悄话已开启" } else { "悄悄话" }),
                                    ),
                            )
                        })
                        .when(has_target_post, |row| {
                            let cancel_label = match reply_to_post_number {
                                Some(no) => format!("取消回复 #{no}"),
                                None => "取消指定回复".to_string(),
                            };
                            row.child(
                                Button::new("composer-clear-reply-target-btn")
                                    .ghost()
                                    .xsmall()
                                    .disabled(state.submitting)
                                    .icon(IconName::Close)
                                    .label(cancel_label)
                                    .tooltip("取消回复指定楼层，保留已写正文转为直接回复话题")
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        view.clear_composer_reply_target(cx);
                                    })),
                            )
                        }),
                )
                .into_any_element(),
        )
    }

    fn render_edit_post_meta_section(
        &self,
        state: &ComposerState,
        palette: &ClaudePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let locked = state.loading_raw || state.submitting;
        let has_reason = !state.edit_reason.trim().is_empty();

        v_flex()
            .flex_shrink_0()
            .px_4()
            .py_1p5()
            .gap_1p5()
            .bg(palette.background)
            .border_b_1()
            .border_color(palette.border.opacity(0.6))
            .when(state.loading_raw, |col| {
                col.child(
                    h_flex()
                        .id("composer-edit-post-loading-raw-banner")
                        .w_full()
                        .px_2p5()
                        .py_1()
                        .rounded(px(6.))
                        .bg(palette.accent_soft)
                        .border_1()
                        .border_color(palette.accent.opacity(0.35))
                        .items_center()
                        .gap_2()
                        .child(render_loading_spinner(
                            "composer-edit-post-loading-raw-spinner",
                            px(12.),
                            Some(palette.accent),
                        ))
                        .child(
                            div()
                                .text_size(px(12.))
                                .font_medium()
                                .text_color(palette.accent)
                                .child("正在从服务端拉取最新楼层源码，加载完成前已锁定输入与保存"),
                        ),
                )
            })
            .child(
                h_flex()
                    .w_full()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_size(px(12.))
                            .text_color(palette.text_muted)
                            .child("编辑理由："),
                    )
                    .child(
                        div().flex_1().min_w_0().child(
                            Input::new(&self.composer_edit_reason_input)
                                .small()
                                .disabled(locked),
                        ),
                    )
                    .when(has_reason && !locked, |row| {
                        row.child(
                            Button::new("composer-clear-edit-reason-btn")
                                .ghost()
                                .xsmall()
                                .icon(IconName::Close)
                                .label("清空")
                                .tooltip("清空编辑理由")
                                .on_click(cx.listener(|view, _, _, cx| {
                                    view.set_composer_edit_reason(String::new(), cx);
                                })),
                        )
                    }),
            )
            .into_any_element()
    }

    fn render_upload_tasks_bar(
        &self,
        tasks: &[ComposerUploadTask],
        palette: &ClaudePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        h_flex()
            .id("composer-upload-tasks-bar")
            .flex_shrink_0()
            .w_full()
            .px_4()
            .py_1p5()
            .gap_1p5()
            .flex_wrap()
            .items_center()
            .bg(palette.background)
            .border_b_1()
            .border_color(palette.border.opacity(0.6))
            .children(tasks.iter().map(|task| {
                let tid = task.task_id;
                let (status_label, status_color, tip_text) = match &task.status {
                    ComposerUploadStatus::Uploading => (
                        "上传中".to_string(),
                        palette.accent,
                        format!("正在上传 {}", task.filename),
                    ),
                    ComposerUploadStatus::Succeeded => (
                        "已上传".to_string(),
                        palette.success,
                        format!("{} 上传成功", task.filename),
                    ),
                    ComposerUploadStatus::Failed(err) => (
                        format!("失败: {}", compact_preview_chars(err, 22)),
                        palette.error,
                        format!("{} 上传失败：{err}", task.filename),
                    ),
                    ComposerUploadStatus::Cancelled => (
                        "已取消".to_string(),
                        palette.text_muted,
                        format!("{} 已取消上传", task.filename),
                    ),
                };

                h_flex()
                    .id(("composer-upload-task-pill", tid as usize))
                    .max_w(px(360.))
                    .px_2()
                    .py(px(3.))
                    .rounded(px(6.))
                    .bg(palette.surface1)
                    .border_1()
                    .border_color(match task.status {
                        ComposerUploadStatus::Failed(_) => palette.error.opacity(0.45),
                        ComposerUploadStatus::Uploading => palette.accent.opacity(0.45),
                        _ => palette.border,
                    })
                    .items_center()
                    .gap_1p5()
                    .tooltip(build_text_tooltip(tip_text))
                    .child(match task.status {
                        ComposerUploadStatus::Uploading => render_loading_spinner(
                            ("composer-upload-task-spin", tid as usize),
                            px(11.5),
                            Some(palette.accent),
                        ),
                        ComposerUploadStatus::Succeeded => Icon::new(IconName::Check)
                            .size(px(12.))
                            .text_color(palette.success)
                            .into_any_element(),
                        ComposerUploadStatus::Failed(_) => Icon::new(IconName::TriangleAlert)
                            .size(px(12.))
                            .text_color(palette.error)
                            .into_any_element(),
                        ComposerUploadStatus::Cancelled => Icon::new(IconName::Close)
                            .size(px(11.5))
                            .text_color(palette.text_muted)
                            .into_any_element(),
                    })
                    .child(
                        div()
                            .max_w(px(140.))
                            .truncate()
                            .text_size(px(11.5))
                            .font_medium()
                            .text_color(palette.text_primary)
                            .child(task.filename.clone()),
                    )
                    .child(
                        div()
                            .truncate()
                            .text_size(px(11.))
                            .text_color(status_color)
                            .child(status_label),
                    )
                    .when(matches!(task.status, ComposerUploadStatus::Uploading), |row| {
                        row.child(
                            Button::new(("composer-upload-cancel-btn", tid as usize))
                                .ghost()
                                .xsmall()
                                .label("取消")
                                .tooltip("取消此上传并移除占位符")
                                .on_click(cx.listener(move |view, _, _, cx| {
                                    view.cancel_composer_upload_task(tid, cx);
                                })),
                        )
                    })
                    .when(
                        matches!(
                            task.status,
                            ComposerUploadStatus::Failed(_) | ComposerUploadStatus::Cancelled
                        ),
                        |row| {
                            row.child(
                                Button::new(("composer-upload-retry-btn", tid as usize))
                                    .ghost()
                                    .xsmall()
                                    .label("重试")
                                    .tooltip("重新上传此文件")
                                    .on_click(cx.listener(move |view, _, window, cx| {
                                        view.retry_composer_upload_task(tid, window, cx);
                                    })),
                            )
                        },
                    )
                    .when(!matches!(task.status, ComposerUploadStatus::Uploading), |row| {
                        row.child(
                            Button::new(("composer-upload-dismiss-btn", tid as usize))
                                .ghost()
                                .xsmall()
                                .icon(IconName::Close)
                                .tooltip("从队列列表移除此条目")
                                .on_click(cx.listener(move |view, _, _, cx| {
                                    view.dismiss_composer_upload_task(tid, cx);
                                })),
                        )
                    })
            }))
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

struct FeaturedLinkBoxState {
    input: Entity<InputState>,
    last_instance_id: Cell<u64>,
    synced_from_state: Rc<RefCell<String>>,
    suppress_emit: Rc<Cell<bool>>,
    _sub: Subscription,
}

#[derive(IntoElement)]
struct ComposerFeaturedLinkInputRow {
    instance_id: u64,
    value: String,
    disabled: bool,
    palette: ClaudePalette,
    weak_view: WeakEntity<WorkspaceView>,
}

impl RenderOnce for ComposerFeaturedLinkInputRow {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let initial_val = self.value.clone();
        let weak_for_sub = self.weak_view.clone();
        let instance_id = self.instance_id;
        let link_box = window.use_keyed_state(
            "composer-featured-link-box-state",
            cx,
            |window, cx| {
                let input = cx.new(|cx| {
                    InputState::new(window, cx)
                        .placeholder("可选：填写关联文章或外链 URL（如 https://example.com）")
                });
                if !initial_val.is_empty() {
                    input.update(cx, |s, cx| s.set_value(initial_val.clone(), window, cx));
                }
                let synced_from_state = Rc::new(RefCell::new(initial_val));
                let suppress_emit = Rc::new(Cell::new(false));
                let synced_sub = synced_from_state.clone();
                let suppress_sub = suppress_emit.clone();
                let sub = cx.subscribe(&input, move |_, input_ent, event: &InputEvent, cx| {
                    if suppress_sub.get() {
                        return;
                    }
                    if matches!(event, InputEvent::Change) {
                        let next_val = input_ent.read(cx).value().to_string();
                        *synced_sub.borrow_mut() = next_val.clone();
                        let _ = weak_for_sub.update(cx, |view, cx| {
                            view.set_composer_featured_link(next_val, cx);
                        });
                    }
                });
                FeaturedLinkBoxState {
                    input,
                    last_instance_id: Cell::new(instance_id),
                    synced_from_state,
                    suppress_emit,
                    _sub: sub,
                }
            },
        );

        let (input_entity, needs_sync, suppress_flag) = {
            let st = link_box.read(cx);
            let inst_changed = st.last_instance_id.get() != self.instance_id;
            let val_changed = *st.synced_from_state.borrow() != self.value;
            if inst_changed || val_changed {
                st.last_instance_id.set(self.instance_id);
                *st.synced_from_state.borrow_mut() = self.value.clone();
                let cur_input = st.input.read(cx).value().to_string();
                (
                    st.input.clone(),
                    cur_input != self.value,
                    st.suppress_emit.clone(),
                )
            } else {
                (st.input.clone(), false, st.suppress_emit.clone())
            }
        };

        if needs_sync {
            let target_val = self.value.clone();
            let input_for_defer = input_entity.clone();
            window.defer(cx, move |window, cx| {
                suppress_flag.set(true);
                input_for_defer.update(cx, |s, cx| s.set_value(target_val, window, cx));
                suppress_flag.set(false);
            });
        }

        h_flex()
            .id("composer-featured-link-row")
            .w_full()
            .items_center()
            .gap_2()
            .child(
                h_flex()
                    .flex_shrink_0()
                    .items_center()
                    .gap_1()
                    .child(
                        Icon::new(LucideIcon::Link)
                            .size(px(12.5))
                            .text_color(self.palette.text_muted),
                    )
                    .child(
                        div()
                            .text_size(px(12.))
                            .text_color(self.palette.text_muted)
                            .child("关联外链："),
                    ),
            )
            .child(
                div().flex_1().min_w_0().child(
                    Input::new(&input_entity)
                        .small()
                        .cleanable(true)
                        .disabled(self.disabled),
                ),
            )
    }
}

fn composer_ctrl_w_matches(ev: &KeyDownEvent) -> bool {
    (ev.keystroke.modifiers.control || ev.keystroke.modifiers.platform)
        && !ev.keystroke.modifiers.alt
        && !ev.keystroke.modifiers.shift
        && ev.keystroke.key.eq_ignore_ascii_case("w")
}

fn compact_preview_chars(text: &str, max_chars: usize) -> String {
    let trimmed = text.trim();
    if trimmed.is_empty() || max_chars == 0 {
        return String::new();
    }
    let mut chars = trimmed.chars();
    let taken: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{taken}…")
    } else {
        taken
    }
}

fn detect_md_fence_open(trimmed_line: &str) -> Option<(u8, usize)> {
    let first = trimmed_line.as_bytes().first().copied()?;
    if first != b'`' && first != b'~' {
        return None;
    }
    let count = trimmed_line.bytes().take_while(|&b| b == first).count();
    if count < 3 {
        return None;
    }
    let info = &trimmed_line[count..];
    if first == b'`' && info.contains('`') {
        return None;
    }
    Some((first, count))
}

fn is_md_fence_close(trimmed_line: &str, fence_char: u8, min_len: usize) -> bool {
    let count = trimmed_line.bytes().take_while(|&b| b == fence_char).count();
    count >= min_len && trimmed_line[count..].trim().is_empty()
}

fn scan_preview_inline_code_span(s: &str) -> Option<usize> {
    let bytes = s.as_bytes();
    let ticks = bytes.iter().take_while(|&&b| b == b'`').count();
    if ticks == 0 {
        return None;
    }
    let mut i = ticks;
    while i < bytes.len() {
        if bytes[i] == b'`' {
            let run = bytes[i..].iter().take_while(|&&b| b == b'`').count();
            if run == ticks {
                return Some(i + run);
            }
            i += run;
        } else {
            i += 1;
        }
    }
    None
}

/// 解析位于 `s` 开头的 BBCode 开始标签（如 `[quote]`、`[quote="..."]`、`[spoiler]`、`[poll ...]`），返回 `(完整标签字节长度, 属性文本)`。
fn parse_bbcode_open_tag<'a>(s: &'a str, tag_name: &str) -> Option<(usize, &'a str)> {
    let bytes = s.as_bytes();
    let name_len = tag_name.len();
    if bytes.len() < name_len + 2 || !bytes[0..1].eq(b"[") {
        return None;
    }
    if !bytes[1..1 + name_len].eq_ignore_ascii_case(tag_name.as_bytes()) {
        return None;
    }
    let after = bytes[1 + name_len];
    if after == b']' {
        return Some((1 + name_len + 1, ""));
    }
    if after != b'=' && !after.is_ascii_whitespace() {
        return None;
    }

    let mut i = 1 + name_len;
    let attr_start = if after == b'=' { i + 1 } else { i };
    let mut in_quote: Option<u8> = None;
    let mut escaped = false;
    while i < bytes.len() {
        let b = bytes[i];
        if escaped {
            escaped = false;
            i += 1;
            continue;
        }
        if let Some(q) = in_quote {
            if b == b'\\' {
                escaped = true;
            } else if b == q {
                in_quote = None;
            }
            i += 1;
            continue;
        }
        match b {
            b'"' | b'\'' => {
                in_quote = Some(b);
                i += 1;
            }
            b']' => {
                let attrs = s[attr_start..i].trim();
                return Some((i + 1, attrs));
            }
            b'\n' | b'\r' => return None,
            _ => i += 1,
        }
    }
    None
}

/// 解析位于 `s` 开头的 BBCode 闭合标签（如 `[/quote]`），返回完整标签字节长度。
fn parse_bbcode_close_tag(s: &str, tag_name: &str) -> Option<usize> {
    let bytes = s.as_bytes();
    let name_len = tag_name.len();
    if bytes.len() < name_len + 3 || !bytes[..2].eq(b"[/") {
        return None;
    }
    if !bytes[2..2 + name_len].eq_ignore_ascii_case(tag_name.as_bytes()) {
        return None;
    }
    let mut i = 2 + name_len;
    while i < bytes.len() && bytes[i].is_ascii_whitespace() {
        if bytes[i] == b'\n' || bytes[i] == b'\r' {
            return None;
        }
        i += 1;
    }
    if i < bytes.len() && bytes[i] == b']' {
        Some(i + 1)
    } else {
        None
    }
}

/// 在 `s`（从起始标签之后开始）查找匹配的闭合 BBCode 标签，返回 `(内部内容结束相对偏移, 闭合标签结束相对偏移)`。
fn find_matching_bbcode_close(rest_after_open: &str, tag_name: &str) -> Option<(usize, usize)> {
    let bytes = rest_after_open.as_bytes();
    let mut i = 0usize;
    let mut depth = 1usize;
    let mut fence: Option<(u8, usize)> = None;
    let mut at_line_start = true;

    while i < bytes.len() {
        if at_line_start {
            let line_end = rest_after_open[i..]
                .find('\n')
                .map_or(bytes.len(), |idx| i + idx);
            let line = rest_after_open[i..line_end]
                .strip_suffix('\r')
                .unwrap_or(&rest_after_open[i..line_end]);
            let trimmed = line.trim_start();
            if let Some((fc, flen)) = fence {
                if is_md_fence_close(trimmed, fc, flen) {
                    fence = None;
                }
                i = if line_end < bytes.len() {
                    line_end + 1
                } else {
                    line_end
                };
                at_line_start = true;
                continue;
            }
            if let Some((fc, flen)) = detect_md_fence_open(trimmed) {
                fence = Some((fc, flen));
                i = if line_end < bytes.len() {
                    line_end + 1
                } else {
                    line_end
                };
                at_line_start = true;
                continue;
            }
            at_line_start = false;
        }

        if bytes[i] == b'\n' {
            at_line_start = true;
            i += 1;
            continue;
        }

        let rest = &rest_after_open[i..];
        if bytes[i] == b'`' {
            let line_end = rest.find('\n').unwrap_or(rest.len());
            if let Some(span_len) = scan_preview_inline_code_span(&rest[..line_end]) {
                i += span_len;
                continue;
            }
            let ticks = rest.bytes().take_while(|&b| b == b'`').count();
            i += ticks;
            continue;
        }

        if bytes[i] == b'[' {
            if let Some((open_len, _)) = parse_bbcode_open_tag(rest, tag_name) {
                depth += 1;
                i += open_len;
                continue;
            }
            if let Some(close_len) = parse_bbcode_close_tag(rest, tag_name) {
                depth -= 1;
                if depth == 0 {
                    return Some((i, i + close_len));
                }
                i += close_len;
                continue;
            }
        }

        if let Some(ch) = rest.chars().next() {
            i += ch.len_utf8();
        } else {
            break;
        }
    }
    None
}

fn format_quote_preview_header(attrs: &str) -> String {
    let cleaned = attrs.trim().trim_matches(|c| c == '"' || c == '\'').trim();
    if cleaned.is_empty() {
        return "**引用内容**".to_string();
    }
    let mut username: Option<String> = None;
    let mut post_no: Option<String> = None;
    for part in cleaned.split(',') {
        let p = part.trim();
        if p.is_empty() {
            continue;
        }
        if let Some(val) = p.strip_prefix("post:") {
            let v = val.trim();
            if !v.is_empty() {
                post_no = Some(v.to_string());
            }
        } else if !p.contains(':') && username.is_none() {
            username = Some(p.trim_start_matches('@').to_string());
        }
    }
    match (username, post_no) {
        (Some(u), Some(p)) => format!("**引用 @{u} (#{p})**"),
        (Some(u), None) => format!("**引用 @{u}**"),
        (None, Some(p)) => format!("**引用 #{p} 楼**"),
        (None, None) => "**引用内容**".to_string(),
    }
}

fn format_poll_preview_header(attrs: &str) -> String {
    let mut meta: Vec<&str> = Vec::new();
    let lower = attrs.to_ascii_lowercase();
    if lower.contains("type=multiple") {
        meta.push("多选");
    } else if lower.contains("type=number") {
        meta.push("评分");
    } else {
        meta.push("单选");
    }
    if lower.contains("public=true") {
        meta.push("公开投票");
    }
    if lower.contains("results=on_vote") {
        meta.push("投票后看结果");
    } else if lower.contains("results=on_close") {
        meta.push("结束后看结果");
    } else if lower.contains("results=always") {
        meta.push("实时结果");
    }
    if meta.is_empty() {
        "**投票预览**".to_string()
    } else {
        format!("**投票预览**（{}）", meta.join(" · "))
    }
}

fn push_prefixed_blockquote_lines(out: &mut String, header: &str, inner: &str) {
    if !out.is_empty() && !out.ends_with('\n') {
        out.push('\n');
    }
    out.push_str("> ");
    out.push_str(header);
    out.push('\n');

    let trimmed = inner.trim_matches(|c| c == '\r' || c == '\n');
    if !trimmed.is_empty() {
        for line in trimmed.lines() {
            let clean_line = line.strip_suffix('\r').unwrap_or(line);
            if clean_line.trim().is_empty() {
                out.push_str(">\n");
            } else {
                out.push_str("> ");
                out.push_str(clean_line);
                out.push('\n');
            }
        }
    }
}

fn format_poll_body_to_blockquote(out: &mut String, attrs: &str, inner: &str) {
    if !out.is_empty() && !out.ends_with('\n') {
        out.push('\n');
    }
    out.push_str("> ");
    out.push_str(&format_poll_preview_header(attrs));
    out.push('\n');

    for raw_line in inner.lines() {
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line).trim();
        if line.is_empty() {
            continue;
        }
        if let Some(title) = line.strip_prefix('#') {
            let clean_title = title.trim_start_matches('#').trim();
            if !clean_title.is_empty() {
                out.push_str("> **");
                out.push_str(clean_title);
                out.push_str("**\n");
                continue;
            }
        }
        if let Some(opt) = line.strip_prefix("* ").or_else(|| line.strip_prefix("- ")) {
            out.push_str("> - ");
            out.push_str(opt.trim());
            out.push('\n');
        } else {
            out.push_str("> ");
            out.push_str(line);
            out.push('\n');
        }
    }
}

fn try_parse_uploading_comment_line(rest: &str) -> Option<(usize, String)> {
    const PREFIX: &str = "<!-- uploading:";
    const SUFFIX: &str = "-->";
    if !rest.starts_with(PREFIX) {
        return None;
    }
    let after = &rest[PREFIX.len()..];
    let line_end = after.find(['\n', '\r']).unwrap_or(after.len());
    let close_rel = after[..line_end].find(SUFFIX)?;
    let inner = after[..close_rel].trim();
    let filename = inner
        .split_once(':')
        .map(|(_, name)| name.trim())
        .filter(|s| !s.is_empty())
        .unwrap_or("附件")
        .to_string();
    Some((PREFIX.len() + close_rel + SUFFIX.len(), filename))
}

/// 将预览中的 Discourse BBCode（`[quote]`、`[spoiler]`、`[poll]`）与未完成上传占位符转换为可读的 Markdown 提示块，保留代码围栏与行内代码原样。
pub(crate) fn format_discourse_bbcode_for_markdown_preview(markdown: &str) -> String {
    let normalized = markdown.replace("\r\n", "\n").replace('\r', "\n");
    let bytes = normalized.as_bytes();
    let mut out = String::with_capacity(normalized.len() + 64);
    let mut fence: Option<(u8, usize)> = None;
    let mut i = 0usize;
    let mut at_line_start = true;

    while i < bytes.len() {
        if at_line_start {
            let line_end = normalized[i..]
                .find('\n')
                .map_or(bytes.len(), |idx| i + idx);
            let line = &normalized[i..line_end];
            let trimmed = line.trim_start();
            if let Some((fc, flen)) = fence {
                if is_md_fence_close(trimmed, fc, flen) {
                    fence = None;
                }
                let end_with_nl = if line_end < bytes.len() {
                    line_end + 1
                } else {
                    line_end
                };
                out.push_str(&normalized[i..end_with_nl]);
                i = end_with_nl;
                at_line_start = true;
                continue;
            }
            if let Some((fc, flen)) = detect_md_fence_open(trimmed) {
                fence = Some((fc, flen));
                let end_with_nl = if line_end < bytes.len() {
                    line_end + 1
                } else {
                    line_end
                };
                out.push_str(&normalized[i..end_with_nl]);
                i = end_with_nl;
                at_line_start = true;
                continue;
            }
            at_line_start = false;
        }

        if bytes[i] == b'\n' {
            out.push('\n');
            at_line_start = true;
            i += 1;
            continue;
        }

        let rest = &normalized[i..];
        if bytes[i] == b'`' {
            let line_end = rest.find('\n').unwrap_or(rest.len());
            if let Some(span_len) = scan_preview_inline_code_span(&rest[..line_end]) {
                out.push_str(&rest[..span_len]);
                i += span_len;
                continue;
            }
            let ticks = rest.bytes().take_while(|&b| b == b'`').count();
            out.push_str(&rest[..ticks]);
            i += ticks;
            continue;
        }

        if bytes[i] == b'<'
            && let Some((span_len, filename)) = try_parse_uploading_comment_line(rest)
        {
            out.push_str(&format!("`[正在上传附件: {filename}]`"));
            i += span_len;
            continue;
        }

        if bytes[i] == b'[' {
            if let Some((open_len, attrs)) = parse_bbcode_open_tag(rest, "quote")
                && let Some((inner_end, close_end)) =
                    find_matching_bbcode_close(&rest[open_len..], "quote")
            {
                let inner_raw = &rest[open_len..open_len + inner_end];
                let formatted_inner = format_discourse_bbcode_for_markdown_preview(inner_raw);
                let header = format_quote_preview_header(attrs);
                push_prefixed_blockquote_lines(&mut out, &header, &formatted_inner);
                i += open_len + close_end;
                at_line_start = i > 0 && bytes[i - 1] == b'\n';
                continue;
            }

            if let Some((open_len, _attrs)) = parse_bbcode_open_tag(rest, "spoiler")
                && let Some((inner_end, close_end)) =
                    find_matching_bbcode_close(&rest[open_len..], "spoiler")
            {
                let inner_raw = &rest[open_len..open_len + inner_end];
                let formatted_inner = format_discourse_bbcode_for_markdown_preview(inner_raw);
                let line_start = normalized[..i].rfind('\n').map_or(0, |idx| idx + 1);
                let before_ws = normalized[line_start..i]
                    .chars()
                    .all(|c| c == ' ' || c == '\t');
                let after_end = i + open_len + close_end;
                let line_tail_end = normalized[after_end..]
                    .find('\n')
                    .map_or(normalized.len(), |idx| after_end + idx);
                let after_ws = normalized[after_end..line_tail_end]
                    .chars()
                    .all(|c| c == ' ' || c == '\t');
                if inner_raw.contains('\n') || (before_ws && after_ws) {
                    push_prefixed_blockquote_lines(
                        &mut out,
                        "**剧透内容（发布后将折叠隐藏）**",
                        &formatted_inner,
                    );
                } else {
                    out.push_str(&format!("【剧透：{}】", formatted_inner.trim()));
                }
                i += open_len + close_end;
                at_line_start = i > 0 && bytes[i - 1] == b'\n';
                continue;
            }

            if let Some((open_len, attrs)) = parse_bbcode_open_tag(rest, "poll")
                && let Some((inner_end, close_end)) =
                    find_matching_bbcode_close(&rest[open_len..], "poll")
            {
                let inner_raw = &rest[open_len..open_len + inner_end];
                format_poll_body_to_blockquote(&mut out, attrs, inner_raw);
                i += open_len + close_end;
                at_line_start = i > 0 && bytes[i - 1] == b'\n';
                continue;
            }
        }

        if let Some(ch) = rest.chars().next() {
            out.push(ch);
            i += ch.len_utf8();
        } else {
            break;
        }
    }

    out
}

#[cfg(test)]
mod tests {
    use super::{format_discourse_bbcode_for_markdown_preview, WorkspaceView};
    use crate::workspace::ComposerMode;

    #[test]
    fn composer_labels_cover_edit_topic_and_private_message() {
        let edit_topic = WorkspaceView::composer_labels(&ComposerMode::EditTopic {
            topic_id: 42,
            original_title: "原标题".into(),
            original_category_id: Some(1),
            original_tags: vec!["rust".into()],
        });
        assert_eq!(edit_topic.2, "保存话题");

        let pm_empty = WorkspaceView::composer_labels(&ComposerMode::PrivateMessage {
            recipients: Vec::new(),
        });
        assert_eq!(pm_empty.2, "发送私信");
        assert!(pm_empty.1.contains("收件人"));

        let pm_with = WorkspaceView::composer_labels(&ComposerMode::PrivateMessage {
            recipients: vec!["neo".into(), "alice".into()],
        });
        assert!(pm_with.1.contains("neo, alice"));
    }

    #[test]
    fn preview_formats_bbcode_blocks_and_preserves_code_fences() {
        let md = concat!(
            "[quote=\"neo, post:12, topic:99\"]\n",
            "第一行引用\n",
            "[/quote]\n\n",
            "正文中含有 [spoiler]剧透答案[/spoiler] 与 ",
            "<!-- uploading:1:demo.png -->。\n\n",
            "[spoiler]\n多行隐藏内容\n[/spoiler]\n\n",
            "[poll type=multiple results=on_vote]\n",
            "# 你最喜欢的语言？\n",
            "* Rust\n",
            "* TypeScript\n",
            "[/poll]\n\n",
            "```markdown\n",
            "[spoiler]代码里保持原样[/spoiler]\n",
            "[quote]代码里保持原样[/quote]\n",
            "```\n"
        );
        let rendered = format_discourse_bbcode_for_markdown_preview(md);
        assert!(rendered.contains("> **引用 @neo (#12)**"));
        assert!(rendered.contains("> 第一行引用"));
        assert!(rendered.contains("【剧透：剧透答案】"));
        assert!(rendered.contains("`[正在上传附件: demo.png]`"));
        assert!(rendered.contains("> **剧透内容（发布后将折叠隐藏）**"));
        assert!(rendered.contains("> 多行隐藏内容"));
        assert!(rendered.contains("> **投票预览**（多选 · 投票后看结果）"));
        assert!(rendered.contains("> **你最喜欢的语言？**"));
        assert!(rendered.contains("> - Rust"));
        assert!(rendered.contains("[spoiler]代码里保持原样[/spoiler]"));
        assert!(rendered.contains("[quote]代码里保持原样[/quote]"));
    }
}
