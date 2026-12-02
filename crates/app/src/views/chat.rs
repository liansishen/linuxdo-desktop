//! 原生 Discourse Chat 双栏聊天浮层：公共频道 / DM 私聊列表、消息流游标分页、表情回应、回复与实时推送。

use std::collections::HashSet;

use gpui_kit::{
    AnyElement, Context, Focusable as _, InteractiveElement as _, IntoElement, MouseButton,
    ParentElement as _, StatefulInteractiveElement as _, Styled, WeakEntity, Window,
    assets::IconName as LucideIcon,
    component::{
        Disableable as _, Icon, IconName, Sizable as _, StyledExt as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        input::Textarea,
        v_flex,
    },
    div, prelude::FluentBuilder as _, px, rgba,
};
use linuxdo_core::time::format_relative_cn;
use linuxdo_discourse::{
    ChatChannelItem, ChatMessageItem, ChatReactionItem, DiscourseError, MyChatChannels,
};

use super::components::render_round_avatar;
use crate::{
    theme::{ClaudePalette, resolve_category_color},
    workspace::{WorkspaceView, spawn_tokio},
};

const CHAT_QUICK_EMOJIS: [(&str, &str); 3] = [("heart", "❤️"), ("+1", "👍"), ("laughing", "😄")];

fn chat_emoji_symbol(name: &str) -> String {
    match name {
        "heart" => "❤️".to_string(),
        "+1" => "👍".to_string(),
        "laughing" => "😄".to_string(),
        "tada" => "🎉".to_string(),
        "thinking" => "🤔".to_string(),
        "eyes" => "👀".to_string(),
        "clap" => "👏".to_string(),
        "rocket" => "🚀".to_string(),
        other => format!(":{other}:"),
    }
}

fn format_chat_message_text(msg: &ChatMessageItem) -> String {
    if msg.deleted {
        return "[该消息已被删除]".to_string();
    }
    let raw = msg.message.trim();
    if !raw.is_empty() {
        return raw.to_string();
    }
    let mut text = String::with_capacity(msg.cooked.len());
    let mut in_tag = false;
    let cooked = msg
        .cooked
        .replace("<br>", "\n")
        .replace("<br/>", "\n")
        .replace("</p>", "\n");
    for ch in cooked.chars() {
        match ch {
            '<' => in_tag = true,
            '>' => in_tag = false,
            _ if !in_tag => text.push(ch),
            _ => {}
        }
    }
    let cleaned = text
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&nbsp;", " ");
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        "(富媒体或附件消息)".to_string()
    } else {
        trimmed.to_string()
    }
}

fn find_channel_mut(channels: &mut MyChatChannels, channel_id: u64) -> Option<&mut ChatChannelItem> {
    channels
        .public_channels
        .iter_mut()
        .chain(channels.direct_message_channels.iter_mut())
        .find(|c| c.id == channel_id)
}

fn merge_chat_messages(existing: &mut Vec<ChatMessageItem>, incoming: Vec<ChatMessageItem>) {
    let mut seen: HashSet<u64> = existing.iter().map(|m| m.id).collect();
    for msg in incoming {
        if seen.insert(msg.id) {
            existing.push(msg);
        } else if let Some(slot) = existing.iter_mut().find(|m| m.id == msg.id) {
            *slot = msg;
        }
    }
    existing.sort_by_key(|m| m.id);
}

impl WorkspaceView {
    /// 打开原生 Discourse Chat 浮层面板并刷新频道列表。
    pub(crate) fn open_chat_panel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.require_login("进入社区聊天室", cx) {
            return;
        }
        let was_open = self.chat_overlay.open;
        self.close_all_overlays(cx);
        if was_open {
            return;
        }
        self.chat_overlay.open = true;
        self.load_chat_channels(true, cx);
        let handle = self.chat_input.read(cx).focus_handle(cx);
        handle.focus(window, cx);
        cx.notify();
    }

    /// 关闭聊天浮层并清理 `/chat/{id}` MessageBus 订阅。
    pub(crate) fn close_chat_panel(&mut self, cx: &mut Context<Self>) {
        if !self.chat_overlay.open {
            return;
        }
        self.chat_overlay.open = false;
        self.message_bus.set_chat_channel(None);
        cx.notify();
    }

    /// 登录后静默刷新一次聊天未读总数，用于左侧导航徽标显示。
    pub(crate) fn refresh_chat_unread_silent(&mut self, cx: &mut Context<Self>) {
        if self.current_user.is_none() || !self.client.has_auth_token() {
            self.chat_unread_total = 0;
            return;
        }
        let client = self.client.clone();
        let tokio_rt = self.tokio_rt.clone();
        cx.spawn(async move |this, cx| {
            let res = spawn_tokio(&tokio_rt, async move { client.fetch_my_chat_channels().await })
                .await
                .unwrap_or_else(|e| Err(DiscourseError::Network(e.to_string())));

            if let Ok(channels) = res {
                let _ = this.update(cx, |view, cx| {
                    view.chat_unread_total = channels.total_unread();
                    if view.chat_overlay.open {
                        view.chat_overlay.channels = channels;
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// 拉取我的公共聊天频道与私聊列表。
    pub(crate) fn load_chat_channels(&mut self, auto_select: bool, cx: &mut Context<Self>) {
        if self.current_user.is_none() {
            return;
        }
        self.chat_overlay.loading_channels = true;
        self.chat_overlay.channels_error = None;
        cx.notify();

        let client = self.client.clone();
        let tokio_rt = self.tokio_rt.clone();
        cx.spawn(async move |this, cx| {
            let res = spawn_tokio(&tokio_rt, async move { client.fetch_my_chat_channels().await })
                .await
                .unwrap_or_else(|e| Err(DiscourseError::Network(e.to_string())));

            let _ = this.update(cx, |view, cx| {
                view.chat_overlay.loading_channels = false;
                match res {
                    Ok(channels) => {
                        view.chat_unread_total = channels.total_unread();
                        let pick_id = if auto_select {
                            view.chat_overlay
                                .active_channel_id
                                .filter(|id| {
                                    channels
                                        .public_channels
                                        .iter()
                                        .chain(channels.direct_message_channels.iter())
                                        .any(|c| c.id == *id)
                                })
                                .or_else(|| {
                                    channels
                                        .public_channels
                                        .iter()
                                        .chain(channels.direct_message_channels.iter())
                                        .find(|c| c.unread_count > 0)
                                        .map(|c| c.id)
                                })
                                .or_else(|| {
                                    channels
                                        .public_channels
                                        .first()
                                        .or_else(|| channels.direct_message_channels.first())
                                        .map(|c| c.id)
                                })
                        } else {
                            view.chat_overlay.active_channel_id
                        };
                        view.chat_overlay.channels = channels;
                        if let Some(cid) = pick_id {
                            view.select_chat_channel(cid, cx);
                        }
                    }
                    Err(err) => {
                        view.chat_overlay.channels_error = Some(err.to_string());
                        if matches!(err, DiscourseError::CfChallenge { .. }) {
                            view.handle_discourse_error(&err, cx);
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// 切换并拉取指定 Chat 频道的消息流，同时订阅实时推送和上报已读。
    pub(crate) fn select_chat_channel(&mut self, channel_id: u64, cx: &mut Context<Self>) {
        self.chat_overlay.req_gen = self.chat_overlay.req_gen.wrapping_add(1);
        let req_gen = self.chat_overlay.req_gen;

        self.chat_overlay.active_channel_id = Some(channel_id);
        self.chat_overlay.loading_messages = true;
        self.chat_overlay.loading_more = false;
        self.chat_overlay.messages_error = None;
        self.chat_overlay.reply_to = None;
        self.chat_overlay.messages.clear();
        if self.chat_overlay.open {
            self.message_bus.set_chat_channel(Some(channel_id));
        }
        cx.notify();

        let client = self.client.clone();
        let tokio_rt = self.tokio_rt.clone();
        cx.spawn(async move |this, cx| {
            let res = spawn_tokio(&tokio_rt, async move {
                client.fetch_chat_messages(channel_id, None, 50).await
            })
            .await
            .unwrap_or_else(|e| Err(DiscourseError::Network(e.to_string())));

            let _ = this.update(cx, |view, cx| {
                if view.chat_overlay.req_gen != req_gen {
                    return;
                }
                view.chat_overlay.loading_messages = false;
                match res {
                    Ok(mut page) => {
                        page.messages.sort_by_key(|m| m.id);
                        let latest_id = page.messages.last().map(|m| m.id);
                        view.chat_overlay.can_load_more_past = page.can_load_more_past;
                        view.chat_overlay.messages = page.messages;
                        if let Some(ch) =
                            find_channel_mut(&mut view.chat_overlay.channels, channel_id)
                        {
                            ch.unread_count = 0;
                            ch.mention_count = 0;
                            if let Some(mid) = latest_id {
                                ch.last_read_message_id = Some(mid);
                            }
                        }
                        view.chat_unread_total = view.chat_overlay.channels.total_unread();
                        if latest_id.is_some() {
                            view.mark_active_chat_read(channel_id, latest_id);
                        }
                    }
                    Err(err) => {
                        view.chat_overlay.messages_error = Some(err.to_string());
                        if matches!(err, DiscourseError::CfChallenge { .. }) {
                            view.handle_discourse_error(&err, cx);
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// 向上游标翻页加载更早的历史聊天消息。
    pub(crate) fn load_older_chat_messages(&mut self, cx: &mut Context<Self>) {
        if self.chat_overlay.loading_more || !self.chat_overlay.can_load_more_past {
            return;
        }
        let Some(channel_id) = self.chat_overlay.active_channel_id else {
            return;
        };
        let Some(oldest_id) = self.chat_overlay.messages.first().map(|m| m.id) else {
            return;
        };

        let req_gen = self.chat_overlay.req_gen;
        self.chat_overlay.loading_more = true;
        cx.notify();

        let client = self.client.clone();
        let tokio_rt = self.tokio_rt.clone();
        cx.spawn(async move |this, cx| {
            let res = spawn_tokio(&tokio_rt, async move {
                client
                    .fetch_chat_messages(channel_id, Some(oldest_id), 50)
                    .await
            })
            .await
            .unwrap_or_else(|e| Err(DiscourseError::Network(e.to_string())));

            let _ = this.update(cx, |view, cx| {
                if view.chat_overlay.req_gen != req_gen {
                    return;
                }
                view.chat_overlay.loading_more = false;
                match res {
                    Ok(page) => {
                        view.chat_overlay.can_load_more_past = page.can_load_more_past;
                        merge_chat_messages(&mut view.chat_overlay.messages, page.messages);
                    }
                    Err(err) => {
                        view.handle_discourse_error(&err, cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn mark_active_chat_read(&self, channel_id: u64, message_id: Option<u64>) {
        let client = self.client.clone();
        self.tokio_rt.spawn(async move {
            let _ = client.mark_chat_channel_read(channel_id, message_id).await;
        });
    }

    /// 设定/取消当前要回复的 Chat 消息引用。
    pub(crate) fn set_chat_reply_target(
        &mut self,
        target: Option<(u64, String, String)>,
        cx: &mut Context<Self>,
    ) {
        self.chat_overlay.reply_to = target;
        cx.notify();
    }

    /// 发送当前聊天输入框中的消息，并在完成后合入最新消息。
    pub(crate) fn send_active_chat_message(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.chat_overlay.sending {
            return;
        }
        let Some(channel_id) = self.chat_overlay.active_channel_id else {
            self.show_notice("请先在左侧选择一个聊天频道", cx);
            return;
        };
        let text = self.chat_input.read(cx).value().trim().to_string();
        if text.is_empty() {
            return;
        }
        let reply_id = self.chat_overlay.reply_to.as_ref().map(|r| r.0);

        self.chat_overlay.sending = true;
        cx.notify();

        let client = self.client.clone();
        let tokio_rt = self.tokio_rt.clone();
        let sent_text = text.clone();
        let win_handle = window.window_handle();
        cx.spawn(async move |this, cx| {
            let send_res = spawn_tokio(&tokio_rt, async move {
                let sent_id = client
                    .send_chat_message(channel_id, &sent_text, reply_id)
                    .await?;
                let latest = client.fetch_chat_messages(channel_id, None, 25).await.ok();
                Ok::<(Option<u64>, Option<Vec<ChatMessageItem>>), DiscourseError>((
                    sent_id,
                    latest.map(|p| p.messages),
                ))
            })
            .await
            .unwrap_or_else(|e| Err(DiscourseError::Network(e.to_string())));

            let _ = this.update(cx, |view, cx| {
                view.chat_overlay.sending = false;
                match send_res {
                    Ok((_sent_id, maybe_latest)) => {
                        view.chat_overlay.reply_to = None;
                        let _ = win_handle.update(cx, |_, window, cx| {
                            view.chat_input.update(cx, |s, cx| s.set_value("", window, cx));
                        });
                        if let Some(latest) = maybe_latest
                            && view.chat_overlay.active_channel_id == Some(channel_id)
                        {
                            merge_chat_messages(&mut view.chat_overlay.messages, latest);
                            if let Some(last_id) = view.chat_overlay.messages.last().map(|m| m.id) {
                                view.mark_active_chat_read(channel_id, Some(last_id));
                            }
                        }
                    }
                    Err(err) => {
                        view.handle_discourse_error(&err, cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// 切换指定聊天消息的表情回应。
    pub(crate) fn toggle_active_chat_reaction(
        &mut self,
        message_id: u64,
        emoji: String,
        cx: &mut Context<Self>,
    ) {
        let Some(channel_id) = self.chat_overlay.active_channel_id else {
            return;
        };
        let currently_reacted = self
            .chat_overlay
            .messages
            .iter()
            .find(|m| m.id == message_id)
            .and_then(|m| m.reactions.iter().find(|r| r.emoji == emoji))
            .is_some_and(|r| r.reacted);
        let add = !currently_reacted;

        if let Some(msg) = self
            .chat_overlay
            .messages
            .iter_mut()
            .find(|m| m.id == message_id)
        {
            if let Some(pos) = msg.reactions.iter().position(|r| r.emoji == emoji) {
                if add {
                    msg.reactions[pos].count = msg.reactions[pos].count.saturating_add(1);
                    msg.reactions[pos].reacted = true;
                } else if msg.reactions[pos].count <= 1 {
                    msg.reactions.remove(pos);
                } else {
                    msg.reactions[pos].count = msg.reactions[pos].count.saturating_sub(1);
                    msg.reactions[pos].reacted = false;
                }
            } else if add {
                msg.reactions.push(ChatReactionItem {
                    emoji: emoji.clone(),
                    count: 1,
                    reacted: true,
                });
            }
        }
        cx.notify();

        let client = self.client.clone();
        let tokio_rt = self.tokio_rt.clone();
        cx.spawn(async move |this, cx| {
            let res = spawn_tokio(&tokio_rt, async move {
                client
                    .toggle_chat_reaction(channel_id, message_id, &emoji, add)
                    .await
            })
            .await
            .unwrap_or_else(|e| Err(DiscourseError::Network(e.to_string())));

            if let Err(err) = res {
                let _ = this.update(cx, |view, cx| {
                    view.handle_discourse_error(&err, cx);
                    if view.chat_overlay.open && view.chat_overlay.active_channel_id == Some(channel_id)
                    {
                        view.select_chat_channel(channel_id, cx);
                    }
                });
            }
        })
        .detach();
    }

    /// 消费后台 MessageBus 推送的 `/chat/{channel_id}` 增量事件。
    pub(crate) fn handle_chat_message_bus_event(
        &mut self,
        channel_id: u64,
        data: &serde_json::Value,
        cx: &mut Context<Self>,
    ) {
        let kind = data.get("type").and_then(|v| v.as_str()).unwrap_or("");
        let is_viewing_channel =
            self.chat_overlay.open && self.chat_overlay.active_channel_id == Some(channel_id);

        if matches!(kind, "sent" | "edit" | "processed" | "refresh" | "restore")
            && let Some(raw_msg) = data.get("chat_message")
            && let Some(msg) = linuxdo_discourse::parse_chat_message_value(
                raw_msg,
                channel_id,
                crate::workspace::SITE_ORIGIN,
            )
        {
            let is_other_user = self
                .current_user
                .as_ref()
                .is_none_or(|u| !u.username.eq_ignore_ascii_case(&msg.username));
            let preview = format_chat_message_text(&msg);

            if !is_viewing_channel {
                if kind == "sent" && is_other_user {
                    self.chat_unread_total = self.chat_unread_total.saturating_add(1);
                    if let Some(ch) = find_channel_mut(&mut self.chat_overlay.channels, channel_id) {
                        ch.last_message_preview = Some(preview.clone());
                        ch.unread_count = ch.unread_count.saturating_add(1);
                    }
                    self.maybe_send_windows_toast(
                        true,
                        format!("Linux.do 聊天 · @{}", msg.username),
                        preview,
                    );
                    cx.notify();
                }
                return;
            }

            let msg_id = msg.id;
            let is_new = !self.chat_overlay.messages.iter().any(|m| m.id == msg_id);
            let sender_name = msg.username.clone();
            merge_chat_messages(&mut self.chat_overlay.messages, vec![msg]);
            if let Some(ch) = find_channel_mut(&mut self.chat_overlay.channels, channel_id) {
                ch.last_message_preview = Some(preview.clone());
                ch.unread_count = 0;
            }
            if is_new && kind == "sent" {
                self.mark_active_chat_read(channel_id, Some(msg_id));
                if is_other_user {
                    self.maybe_send_windows_toast(
                        true,
                        format!("Linux.do 聊天 · @{sender_name}"),
                        preview,
                    );
                }
            }
            cx.notify();
            return;
        }

        if !is_viewing_channel {
            return;
        }

        match kind {
            "delete" => {
                if let Some(deleted_id) = data.get("deleted_id").and_then(|v| v.as_u64())
                    && let Some(slot) = self
                        .chat_overlay
                        .messages
                        .iter_mut()
                        .find(|m| m.id == deleted_id)
                {
                    slot.deleted = true;
                    cx.notify();
                }
            }
            "reaction" => {
                // 其他人表情回应变动时异步刷新最近一页状态以保持精准计数
                let client = self.client.clone();
                let tokio_rt = self.tokio_rt.clone();
                let req_gen = self.chat_overlay.req_gen;
                cx.spawn(async move |this, cx| {
                    if let Ok(Ok(page)) = spawn_tokio(&tokio_rt, async move {
                        client.fetch_chat_messages(channel_id, None, 25).await
                    })
                    .await
                    {
                        let _ = this.update(cx, |view, cx| {
                            if view.chat_overlay.req_gen == req_gen
                                && view.chat_overlay.active_channel_id == Some(channel_id)
                            {
                                merge_chat_messages(&mut view.chat_overlay.messages, page.messages);
                                cx.notify();
                            }
                        });
                    }
                })
                .detach();
            }
            _ => {}
        }
    }

    /// 渲染 Discourse Chat 双栏模态面板。
    pub(crate) fn render_chat_overlay(
        &self,
        palette: &ClaudePalette,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if !self.chat_overlay.open {
            return None;
        }
        let chat = &self.chat_overlay;
        let weak_view = cx.weak_entity();
        let dark_mode = self.dark_mode;
        let active_channel = chat.active_channel_id.and_then(|id| {
            chat.channels
                .public_channels
                .iter()
                .chain(chat.channels.direct_message_channels.iter())
                .find(|c| c.id == id)
        });

        Some(
            div()
                .id("chat-modal-backdrop")
                .absolute()
                .inset_0()
                .bg(rgba(0x00000068))
                .flex()
                .items_center()
                .justify_center()
                .p_6()
                .on_scroll(|_, _, cx| cx.stop_propagation())
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|view, _, _, cx| {
                        view.close_chat_panel(cx);
                    }),
                )
                .child(
                    h_flex()
                        .id("chat-modal-card")
                        .w(px(940.))
                        .max_w_full()
                        .h(px(640.))
                        .max_h_full()
                        .rounded(px(14.))
                        .bg(palette.surface1)
                        .border_1()
                        .border_color(palette.border_strong)
                        .overflow_hidden()
                        .on_scroll(|_, _, cx| cx.stop_propagation())
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        // 1. 左侧频道列表栏
                        .child(
                            v_flex()
                                .w(px(252.))
                                .h_full()
                                .flex_shrink_0()
                                .bg(palette.background)
                                .border_r_1()
                                .border_color(palette.border)
                                .child(
                                    h_flex()
                                        .px_3p5()
                                        .py_3()
                                        .items_center()
                                        .justify_between()
                                        .border_b_1()
                                        .border_color(palette.border)
                                        .child(
                                            h_flex()
                                                .items_center()
                                                .gap_2()
                                                .child(
                                                    Icon::new(LucideIcon::MessagesSquare)
                                                        .size(px(16.))
                                                        .text_color(palette.accent),
                                                )
                                                .child(
                                                    div()
                                                        .text_size(px(14.5))
                                                        .font_semibold()
                                                        .text_color(palette.text_primary)
                                                        .child("社区聊天室"),
                                                ),
                                        )
                                        .child(
                                            Button::new("chat-refresh-channels-btn")
                                                .ghost()
                                                .small()
                                                .disabled(chat.loading_channels)
                                                .icon(IconName::RefreshCw)
                                                .tooltip("刷新聊天室频道列表")
                                                .on_click(cx.listener(|view, _, _, cx| {
                                                    view.load_chat_channels(false, cx);
                                                })),
                                        ),
                                )
                                .child(
                                    div()
                                        .id("chat-channels-scroll")
                                        .flex_1()
                                        .min_h_0()
                                        .w_full()
                                        .overflow_y_scroll()
                                        .track_scroll(&self.chat_channel_scroll)
                                        .p_2()
                                        .child(if chat.loading_channels
                                            && chat.channels.public_channels.is_empty()
                                            && chat.channels.direct_message_channels.is_empty()
                                        {
                                            v_flex()
                                                .py_8()
                                                .items_center()
                                                .gap_2()
                                                .text_size(px(13.))
                                                .text_color(palette.text_muted)
                                                .child(Icon::new(IconName::LoaderCircle))
                                                .child("加载频道列表中...")
                                                .into_any_element()
                                        } else if let Some(err) = &chat.channels_error {
                                            div()
                                                .p_3()
                                                .rounded(px(8.))
                                                .bg(palette.error.opacity(0.1))
                                                .text_size(px(12.5))
                                                .text_color(palette.error)
                                                .child(format!("无法读取聊天频道：{err}"))
                                                .into_any_element()
                                        } else {
                                            v_flex()
                                                .gap_3()
                                                .when(!chat.channels.public_channels.is_empty(), |col| {
                                                    col.child(
                                                        v_flex()
                                                            .gap_1()
                                                            .child(
                                                                div()
                                                                    .px_2()
                                                                    .text_size(px(11.5))
                                                                    .font_semibold()
                                                                    .text_color(palette.text_muted)
                                                                    .child("公共频道"),
                                                            )
                                                            .children(
                                                                chat.channels.public_channels.iter().map(|ch| {
                                                                    Self::render_chat_channel_row(
                                                                        ch,
                                                                        chat.active_channel_id == Some(ch.id),
                                                                        dark_mode,
                                                                        palette,
                                                                        weak_view.clone(),
                                                                    )
                                                                }),
                                                            ),
                                                    )
                                                })
                                                .when(
                                                    !chat.channels.direct_message_channels.is_empty(),
                                                    |col| {
                                                        col.child(
                                                            v_flex()
                                                                .gap_1()
                                                                .child(
                                                                    div()
                                                                        .px_2()
                                                                        .text_size(px(11.5))
                                                                        .font_semibold()
                                                                        .text_color(palette.text_muted)
                                                                        .child("私聊 / 群聊"),
                                                                )
                                                                .children(
                                                                    chat.channels
                                                                        .direct_message_channels
                                                                        .iter()
                                                                        .map(|ch| {
                                                                            Self::render_chat_channel_row(
                                                                                ch,
                                                                                chat.active_channel_id
                                                                                    == Some(ch.id),
                                                                                dark_mode,
                                                                                palette,
                                                                                weak_view.clone(),
                                                                            )
                                                                        }),
                                                                ),
                                                        )
                                                    },
                                                )
                                                .when(
                                                    chat.channels.public_channels.is_empty()
                                                        && chat.channels.direct_message_channels.is_empty(),
                                                    |col| {
                                                        col.child(
                                                            div()
                                                                .py_8()
                                                                .px_2()
                                                                .text_size(px(12.5))
                                                                .text_color(palette.text_muted)
                                                                .child("暂无已加入的聊天频道或私聊会话"),
                                                        )
                                                    },
                                                )
                                                .into_any_element()
                                        }),
                                ),
                        )
                        // 2. 右侧活跃消息对话流与回复栏
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .h_full()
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
                                                    div()
                                                        .truncate()
                                                        .text_size(px(15.))
                                                        .font_semibold()
                                                        .text_color(palette.text_primary)
                                                        .child(
                                                            active_channel
                                                                .map(|c| c.title.clone())
                                                                .unwrap_or_else(|| {
                                                                    "请选择一个聊天频道".to_string()
                                                                }),
                                                        ),
                                                )
                                                .when_some(
                                                    active_channel.and_then(|c| c.description.clone()),
                                                    |col, desc| {
                                                        col.child(
                                                            div()
                                                                .truncate()
                                                                .text_size(px(12.))
                                                                .text_color(palette.text_muted)
                                                                .child(desc),
                                                        )
                                                    },
                                                ),
                                        )
                                        .child(
                                            Button::new("chat-close-btn")
                                                .ghost()
                                                .small()
                                                .icon(IconName::Close)
                                                .tooltip("收起聊天室侧栏")
                                                .on_click(cx.listener(|view, _, _, cx| {
                                                    view.close_chat_panel(cx);
                                                })),
                                        ),
                                )
                                .child(
                                    div()
                                        .id("chat-messages-scroll")
                                        .flex_1()
                                        .min_h_0()
                                        .w_full()
                                        .overflow_y_scroll()
                                        .track_scroll(&self.chat_message_scroll)
                                        .px_4()
                                        .py_3()
                                        .child(if chat.active_channel_id.is_none() {
                                            div()
                                                .py_12()
                                                .flex()
                                                .justify_center()
                                                .text_size(px(13.5))
                                                .text_color(palette.text_muted)
                                                .child("从左侧栏选择频道开始实时沟通")
                                                .into_any_element()
                                        } else if chat.loading_messages {
                                            v_flex()
                                                .py_12()
                                                .items_center()
                                                .gap_2()
                                                .text_size(px(13.))
                                                .text_color(palette.text_muted)
                                                .child(Icon::new(IconName::LoaderCircle))
                                                .child("正在拉取频道近期消息...")
                                                .into_any_element()
                                        } else if let Some(err) = &chat.messages_error {
                                            div()
                                                .p_3()
                                                .rounded(px(8.))
                                                .bg(palette.error.opacity(0.1))
                                                .text_size(px(12.5))
                                                .text_color(palette.error)
                                                .child(format!("拉取聊天消息失败：{err}"))
                                                .into_any_element()
                                        } else {
                                            v_flex()
                                                .gap_2()
                                                .when(chat.can_load_more_past, |col| {
                                                    col.child(
                                                        div()
                                                            .flex()
                                                            .justify_center()
                                                            .pb_1()
                                                            .child(
                                                                Button::new("chat-load-more-past")
                                                                    .ghost()
                                                                    .small()
                                                                    .disabled(chat.loading_more)
                                                                    .label(if chat.loading_more {
                                                                        "加载中..."
                                                                    } else {
                                                                        "加载更早消息"
                                                                    })
                                                                    .on_click(cx.listener(|view, _, _, cx| {
                                                                        view.load_older_chat_messages(cx);
                                                                    })),
                                                            ),
                                                    )
                                                })
                                                .when(chat.messages.is_empty(), |col| {
                                                    col.child(
                                                        div()
                                                            .py_12()
                                                            .flex()
                                                            .justify_center()
                                                            .text_size(px(13.))
                                                            .text_color(palette.text_muted)
                                                            .child("当前频道暂时还没有聊天记录，来发第一条吧"),
                                                    )
                                                })
                                                .children(
                                                    chat.messages.iter().map(|msg| {
                                                        Self::render_chat_message_row(
                                                            msg,
                                                            palette,
                                                            weak_view.clone(),
                                                        )
                                                    }),
                                                )
                                                .into_any_element()
                                        }),
                                )
                                // 3. 底部回复条与发送框
                                .child(
                                    v_flex()
                                        .px_4()
                                        .py_3()
                                        .gap_2()
                                        .bg(palette.background)
                                        .border_t_1()
                                        .border_color(palette.border)
                                        .when_some(chat.reply_to.clone(), |col, (_rid, ruser, rexcerpt)| {
                                            col.child(
                                                h_flex()
                                                    .px_2p5()
                                                    .py_1()
                                                    .rounded(px(6.))
                                                    .bg(palette.accent_soft)
                                                    .items_center()
                                                    .justify_between()
                                                    .gap_2()
                                                    .child(
                                                        div()
                                                            .flex_1()
                                                            .min_w_0()
                                                            .truncate()
                                                            .text_size(px(12.))
                                                            .text_color(palette.accent)
                                                            .child(format!("回复 @{ruser}：{rexcerpt}")),
                                                    )
                                                    .child(
                                                        Button::new("chat-cancel-reply-btn")
                                                            .ghost()
                                                            .small()
                                                            .icon(IconName::Close)
                                                            .tooltip("取消引用回复")
                                                            .on_click(cx.listener(|view, _, _, cx| {
                                                                view.set_chat_reply_target(None, cx);
                                                            })),
                                                    ),
                                            )
                                        })
                                        .child(
                                            h_flex()
                                                .items_end()
                                                .gap_2()
                                                .child(
                                                    div()
                                                        .flex_1()
                                                        .min_w_0()
                                                        .child(Textarea::new(&self.chat_input)),
                                                )
                                                .child(
                                                    Button::new("chat-send-btn")
                                                        .primary()
                                                        .disabled(
                                                            chat.sending
                                                                || chat.active_channel_id.is_none(),
                                                        )
                                                        .label(if chat.sending {
                                                            "发送中..."
                                                        } else {
                                                            "发送"
                                                        })
                                                        .on_click(cx.listener(|view, _, window, cx| {
                                                            view.send_active_chat_message(window, cx);
                                                        })),
                                                ),
                                        ),
                                ),
                        ),
                )
                .into_any_element(),
        )
    }

    fn render_chat_channel_row(
        ch: &ChatChannelItem,
        active: bool,
        dark_mode: bool,
        palette: &ClaudePalette,
        weak_view: WeakEntity<Self>,
    ) -> impl IntoElement {
        let cid = ch.id;
        let dot_color = ch
            .category_color
            .as_deref()
            .map(|hex| resolve_category_color(hex, dark_mode))
            .unwrap_or(palette.accent);
        h_flex()
            .id(("chat-channel-row", cid as usize))
            .w_full()
            .px_2p5()
            .py_2()
            .gap_2()
            .rounded(px(8.))
            .cursor_pointer()
            .items_center()
            .bg(if active {
                palette.accent_soft
            } else {
                rgba(0x00000000).into()
            })
            .hover(|s| s.bg(palette.surface2))
            .on_click(move |_, _, cx| {
                let _ = weak_view.update(cx, |view, cx| {
                    view.select_chat_channel(cid, cx);
                });
            })
            .child(if ch.is_direct_message {
                render_round_avatar(
                    ch.dm_avatar_url.as_deref(),
                    &ch.title,
                    px(26.),
                    palette,
                    None,
                    false,
                )
                .into_any_element()
            } else {
                div()
                    .w(px(26.))
                    .h(px(26.))
                    .rounded_full()
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .bg(dot_color.opacity(0.16))
                    .child(div().w(px(9.)).h(px(9.)).rounded_full().bg(dot_color))
                    .into_any_element()
            })
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(px(2.))
                    .child(
                        h_flex()
                            .items_center()
                            .justify_between()
                            .gap_1()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(px(13.))
                                    .text_color(if active {
                                        palette.accent
                                    } else {
                                        palette.text_primary
                                    })
                                    .when(active || ch.unread_count > 0, |d| d.font_semibold())
                                    .child(ch.title.clone()),
                            )
                            .when(ch.unread_count > 0, |row| {
                                row.child(
                                    div()
                                        .px_1p5()
                                        .py(px(1.))
                                        .rounded_full()
                                        .bg(palette.accent)
                                        .text_size(px(10.5))
                                        .font_semibold()
                                        .text_color(gpui_kit::rgb(0xffffff))
                                        .child(ch.unread_count.to_string()),
                                )
                            }),
                    )
                    .when_some(ch.last_message_preview.as_ref(), |col, preview| {
                        col.child(
                            div()
                                .truncate()
                                .text_size(px(11.5))
                                .text_color(palette.text_muted)
                                .child(preview.clone()),
                        )
                    }),
            )
    }

    fn render_chat_message_row(
        msg: &ChatMessageItem,
        palette: &ClaudePalette,
        weak_view: WeakEntity<Self>,
    ) -> impl IntoElement {
        let mid = msg.id;
        let weak_react_quick = weak_view.clone();
        let weak_reply = weak_view.clone();
        let weak_react_pill = weak_view;
        let display_name = msg
            .name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&msg.username)
            .to_string();
        let body_text = format_chat_message_text(msg);
        let reply_excerpt: String = body_text.chars().take(36).collect();
        let reply_uname = msg.username.clone();
        let time_label = if msg.created_at.is_empty() {
            String::new()
        } else {
            format_relative_cn(&msg.created_at)
        };

        h_flex()
            .id(("chat-msg-row", mid as usize))
            .w_full()
            .px_2p5()
            .py_2()
            .gap_2p5()
            .rounded(px(10.))
            .items_start()
            .hover(|s| s.bg(palette.background))
            .child(render_round_avatar(
                msg.avatar_url.as_deref(),
                &display_name,
                px(30.),
                palette,
                None,
                false,
            ))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_1()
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
                                    .child(
                                        div()
                                            .text_size(px(13.))
                                            .font_semibold()
                                            .text_color(palette.text_primary)
                                            .child(display_name),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(11.5))
                                            .text_color(palette.text_muted)
                                            .child(format!("@{}", msg.username)),
                                    )
                                    .when(!time_label.is_empty(), |row| {
                                        row.child(
                                            div()
                                                .text_size(px(11.5))
                                                .text_color(palette.text_muted)
                                                .child(time_label),
                                        )
                                    })
                                    .when(msg.edited, |row| {
                                        row.child(
                                            div()
                                                .text_size(px(11.))
                                                .text_color(palette.text_muted)
                                                .child("已编辑"),
                                        )
                                    }),
                            )
                            .when(!msg.deleted, |row| {
                                row.child(
                                    h_flex()
                                        .items_center()
                                        .gap_1()
                                        .children(CHAT_QUICK_EMOJIS.into_iter().enumerate().map(
                                            |(idx, (eid, symbol))| {
                                                let emoji_owned = eid.to_string();
                                                let weak_btn = weak_react_quick.clone();
                                                div()
                                                    .id(("chat-msg-quick-react", mid as usize * 10 + idx))
                                                    .px_1p5()
                                                    .py(px(1.))
                                                    .rounded(px(5.))
                                                    .cursor_pointer()
                                                    .text_size(px(12.))
                                                    .hover(|s| s.bg(palette.surface2))
                                                    .on_click(move |_, _, cx| {
                                                        let emoji_send = emoji_owned.clone();
                                                        let _ = weak_btn.update(cx, |view, cx| {
                                                            view.toggle_active_chat_reaction(
                                                                mid,
                                                                emoji_send,
                                                                cx,
                                                            );
                                                        });
                                                    })
                                                    .child(symbol)
                                            },
                                        ))
                                        .child(
                                            div()
                                                .id(("chat-msg-reply", mid as usize))
                                                .p_1()
                                                .rounded(px(5.))
                                                .cursor_pointer()
                                                .text_color(palette.text_muted)
                                                .hover(|s| s.bg(palette.surface2).text_color(palette.accent))
                                                .on_click(move |_, _, cx| {
                                                    let uname = reply_uname.clone();
                                                    let excerpt = reply_excerpt.clone();
                                                    let _ = weak_reply.update(cx, |view, cx| {
                                                        view.set_chat_reply_target(
                                                            Some((mid, uname, excerpt)),
                                                            cx,
                                                        );
                                                    });
                                                })
                                                .child(Icon::new(LucideIcon::Reply).size(px(13.))),
                                        ),
                                )
                            }),
                    )
                    .when(msg.in_reply_to_id.is_some(), |col| {
                        let ref_user = msg.in_reply_to_user.as_deref().unwrap_or("某人");
                        let ref_text = msg.in_reply_to_excerpt.as_deref().unwrap_or("原消息");
                        col.child(
                            div()
                                .pl_2()
                                .border_l_2()
                                .border_color(palette.accent.opacity(0.6))
                                .text_size(px(12.))
                                .text_color(palette.text_muted)
                                .truncate()
                                .child(format!("回复 @{ref_user}：{ref_text}")),
                        )
                    })
                    .child(
                        div()
                            .text_size(px(13.5))
                            .line_height(px(20.))
                            .text_color(if msg.deleted {
                                palette.text_muted
                            } else {
                                palette.text_primary
                            })
                            .child(body_text),
                    )
                    .when(!msg.reactions.is_empty(), |col| {
                        col.child(
                            h_flex()
                                .flex_wrap()
                                .gap_1()
                                .pt_0p5()
                                .children(msg.reactions.iter().enumerate().map(|(r_idx, r)| {
                                    let emoji_owned = r.emoji.clone();
                                    let weak_pill = weak_react_pill.clone();
                                    let label = format!(
                                        "{} {}",
                                        chat_emoji_symbol(&r.emoji),
                                        r.count
                                    );
                                    div()
                                        .id(("chat-msg-reaction-pill", mid as usize * 100 + r_idx))
                                        .px_2()
                                        .py(px(2.))
                                        .rounded_full()
                                        .cursor_pointer()
                                        .text_size(px(11.5))
                                        .bg(if r.reacted {
                                            palette.accent_soft
                                        } else {
                                            palette.surface2
                                        })
                                        .border_1()
                                        .border_color(if r.reacted {
                                            palette.accent.opacity(0.5)
                                        } else {
                                            palette.border
                                        })
                                        .text_color(if r.reacted {
                                            palette.accent
                                        } else {
                                            palette.text_secondary
                                        })
                                        .on_click(move |_, _, cx| {
                                            let emoji_send = emoji_owned.clone();
                                            let _ = weak_pill.update(cx, |view, cx| {
                                                view.toggle_active_chat_reaction(
                                                    mid,
                                                    emoji_send,
                                                    cx,
                                                );
                                            });
                                        })
                                        .child(label)
                                })),
                        )
                    }),
            )
    }
}
