//! 原生 Discourse Chat 双栏聊天浮层：公共频道 / DM 私聊列表、消息流游标分页、表情回应、回复与实时推送。

use std::collections::HashSet;

use gpui_kit::{
    AnyElement, AppContext as _, ClipboardEntry, ClipboardItem, Context, Entity, ExternalPaths,
    Focusable as _, InteractiveElement as _, IntoElement, MouseButton, ObjectFit,
    ParentElement as _, PathPromptOptions, StatefulInteractiveElement as _, Styled,
    StyledImage as _, WeakEntity, Window,
    assets::IconName as LucideIcon,
    component::{
        Disableable as _, Icon, IconName, Sizable as _, StyledExt as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        input::{Input, InputEvent, InputState, Textarea},
        scroll::ScrollableElement as _,
        v_flex,
    },
    div, img, prelude::FluentBuilder as _, px, rgba,
};
use linuxdo_core::time::format_relative_cn;
use linuxdo_discourse::{
    ChatChannelItem, ChatMessageItem, ChatReactionItem, DiscourseClient, DiscourseError,
    MyChatChannels,
};
use linuxdo_richtext::PostImage;

use super::components::{build_text_tooltip, render_round_avatar};
use crate::{
    theme::{ClaudePalette, resolve_category_color},
    workspace::{
        UiWriteScopeSnapshot, WorkspaceView, guess_mime_and_image_flag, spawn_blocking_io,
        spawn_tokio,
    },
};

#[derive(Clone)]
struct ChatUploadContext {
    scope: UiWriteScopeSnapshot,
    client: DiscourseClient,
    channel_id: Option<u64>,
    thread_id: Option<u64>,
    is_thread: bool,
    write_epoch: u64,
    target_gen: u64,
}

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
        let (scope, client) = self.snapshot_ui_read_scope();
        let tokio_rt = self.tokio_rt.clone();
        cx.spawn(async move |this, cx| {
            let res = spawn_tokio(&tokio_rt, async move { client.fetch_my_chat_channels().await })
                .await
                .unwrap_or_else(|e| Err(DiscourseError::Network(e.to_string())));

            if let Ok(channels) = res {
                let _ = this.update(cx, |view, cx| {
                    if !view.ui_read_identity_matches(scope) {
                        return;
                    }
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
        self.chat_overlay.channels_req_gen = self.chat_overlay.channels_req_gen.wrapping_add(1).max(1);
        let channels_req_gen = self.chat_overlay.channels_req_gen;
        self.chat_overlay.loading_channels = true;
        self.chat_overlay.channels_error = None;
        cx.notify();

        let (scope, client) = self.snapshot_ui_read_scope();
        let tokio_rt = self.tokio_rt.clone();
        cx.spawn(async move |this, cx| {
            let res = spawn_tokio(&tokio_rt, async move { client.fetch_my_chat_channels().await })
                .await
                .unwrap_or_else(|e| Err(DiscourseError::Network(e.to_string())));

            let _ = this.update(cx, |view, cx| {
                if !view.ui_read_identity_matches(scope)
                    || view.chat_overlay.channels_req_gen != channels_req_gen
                {
                    return;
                }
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
        self.chat_overlay.req_gen = self.chat_overlay.req_gen.wrapping_add(1).max(1);
        let req_gen = self.chat_overlay.req_gen;
        let changed = self.chat_overlay.active_channel_id != Some(channel_id);
        if changed {
            self.chat_overlay.target_gen = self.chat_overlay.target_gen.wrapping_add(1).max(1);
            self.chat_overlay.thread_target_gen = self.chat_overlay.thread_target_gen.wrapping_add(1).max(1);
            self.chat_overlay.thread_req_gen = self.chat_overlay.thread_req_gen.wrapping_add(1).max(1);
        }
        let target_gen = self.chat_overlay.target_gen;

        self.chat_overlay.active_channel_id = Some(channel_id);
        self.chat_overlay.browsing_channels = false;
        self.chat_overlay.search_open = false;
        if changed {
            self.chat_overlay.active_thread_id = None;
            self.chat_overlay.active_thread_root = None;
            self.chat_overlay.thread_messages.clear();
            self.chat_overlay.thread_error = None;
            self.chat_overlay.thread_loading = false;
            self.chat_overlay.thread_pending_uploads.clear();
            self.chat_overlay.pending_uploads.clear();
            self.chat_overlay.reply_to = None;
        }
        self.chat_overlay.loading_messages = true;
        self.chat_overlay.loading_more = false;
        self.chat_overlay.messages_error = None;
        self.chat_overlay.messages.clear();
        if self.chat_overlay.open {
            self.message_bus.set_chat_channel(Some(channel_id));
        }
        cx.notify();

        let (scope, client) = self.snapshot_ui_read_scope();
        let tokio_rt = self.tokio_rt.clone();
        cx.spawn(async move |this, cx| {
            let res = spawn_tokio(&tokio_rt, async move {
                client.fetch_chat_messages(channel_id, None, 50).await
            })
            .await
            .unwrap_or_else(|e| Err(DiscourseError::Network(e.to_string())));

            let _ = this.update(cx, |view, cx| {
                if !view.ui_read_identity_matches(scope)
                    || view.chat_overlay.req_gen != req_gen
                    || view.chat_overlay.target_gen != target_gen
                    || view.chat_overlay.active_channel_id != Some(channel_id)
                {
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
        let target_gen = self.chat_overlay.target_gen;
        self.chat_overlay.loading_more = true;
        cx.notify();

        let (scope, client) = self.snapshot_ui_read_scope();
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
                if !view.ui_read_identity_matches(scope)
                    || view.chat_overlay.req_gen != req_gen
                    || view.chat_overlay.target_gen != target_gen
                    || view.chat_overlay.active_channel_id != Some(channel_id)
                {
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
        if self.account_switch_in_flight || self.current_user.is_none() || !self.client.has_auth_token() {
            return;
        }
        let client = self.client.pinned_write_client_for_current_session();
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

    /// 发送当前聊天输入框中的消息（支持附带已上传图片/附件 `upload_ids`），并在完成后合入最新消息。
    pub(crate) fn send_active_chat_message(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.require_login("发送聊天消息", cx) {
            return;
        }
        if self.chat_overlay.sending || self.chat_overlay.uploading_count > 0 {
            return;
        }
        let Some(channel_id) = self.chat_overlay.active_channel_id else {
            self.show_notice("请先在左侧选择一个聊天频道", cx);
            return;
        };
        let text = self.chat_input.read(cx).value().trim().to_string();
        let upload_ids: Vec<u64> = self
            .chat_overlay
            .pending_uploads
            .iter()
            .map(|(id, _, _)| *id)
            .collect();
        if text.is_empty() && upload_ids.is_empty() {
            return;
        }
        let reply_id = self.chat_overlay.reply_to.as_ref().map(|r| r.0);

        let op_id = self.chat_overlay.next_write_op_id();
        let target_gen = self.chat_overlay.target_gen;
        self.chat_overlay.sending = true;
        self.chat_overlay.sending_op_id = Some(op_id);
        self.chat_overlay.sending_channel_id = Some(channel_id);
        self.chat_overlay.active_send_snapshot =
            Some((op_id, target_gen, text.clone(), upload_ids.clone()));
        cx.notify();

        let (scope, client) = self.snapshot_ui_write_scope();
        let op_epoch = self.chat_overlay.write_epoch;
        let tokio_rt = self.tokio_rt.clone();
        let sent_text = text.clone();
        let submitted_raw = text;
        let submitted_uploads = upload_ids.clone();
        let win_handle = window.window_handle();
        cx.spawn(async move |this, cx| {
            let send_res = spawn_tokio(&tokio_rt, async move {
                let sent_id = client
                    .send_chat_message_ext(channel_id, &sent_text, reply_id, None, &upload_ids)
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
                let is_parked = view.account_switch_in_flight
                    && view.active_site == scope.site
                    && view.parked_switch_state.as_ref().is_some_and(|p| {
                        p.prev_identity == scope.identity
                            && p.parked_chat_writes
                                .as_ref()
                                .is_some_and(|cw| cw.sending_op_id == Some(op_id))
                    });
                if is_parked {
                    if let Some(ref mut parked) = view.parked_switch_state
                        && let Some(ref mut cw) = parked.parked_chat_writes
                    {
                        cw.sending = false;
                        cw.sending_op_id = None;
                        cw.sending_channel_id = None;
                        cw.active_send_snapshot = None;
                        match send_res {
                            Ok((sent_id, maybe_latest)) => {
                                let _ = sent_id;
                                cw.settled_channel_send = Some(
                                    crate::workspace::ParkedChatSendSettlement {
                                        op_id,
                                        is_thread: false,
                                        channel_id: Some(channel_id),
                                        thread_id: None,
                                        target_gen,
                                        sent_raw: submitted_raw,
                                        sent_upload_ids: submitted_uploads,
                                        sent_msg: None,
                                        fetched_msgs: maybe_latest.unwrap_or_default(),
                                    },
                                );
                                parked.settled_notices.push("聊天消息已发送".to_string());
                            }
                            Err(err) => {
                                cw.settled_errors.push(format!("发送聊天消息失败: {err}"));
                            }
                        }
                    }
                    return;
                }
                let matches_op = view.chat_overlay.write_epoch == op_epoch
                    && view.chat_overlay.sending_op_id == Some(op_id);
                if matches_op {
                    view.chat_overlay.sending = false;
                    view.chat_overlay.sending_op_id = None;
                    view.chat_overlay.sending_channel_id = None;
                    view.chat_overlay.active_send_snapshot = None;
                }
                if !view.ui_write_identity_matches(scope) || !matches_op {
                    return;
                }
                match send_res {
                    Ok((_sent_id, maybe_latest)) => {
                        if view.chat_overlay.active_channel_id == Some(channel_id)
                            && view.chat_overlay.target_gen == target_gen
                        {
                            view.chat_overlay.reply_to = None;
                            view.chat_overlay.pending_uploads.retain(|(id, _, _)| !submitted_uploads.contains(id));
                            let _ = win_handle.update(cx, |_, window, cx| {
                                if view.chat_input.read(cx).value().trim() == submitted_raw {
                                    view.chat_input.update(cx, |s, cx| s.set_value("", window, cx));
                                }
                            });
                        }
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
        if !self.require_login("切换聊天表情回应", cx) {
            return;
        }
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

        let (scope, client) = self.snapshot_ui_write_scope();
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
                    if !view.ui_write_identity_matches(scope) {
                        return;
                    }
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
                self.site_origin(),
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
                        format!("{} 聊天 · @{}", self.active_site.display_name(), msg.username),
                        preview,
                    );
                    cx.notify();
                }
                return;
            }

            let msg_id = msg.id;
            let msg_thread_id = msg.thread_id;
            let is_new = !self.chat_overlay.messages.iter().any(|m| m.id == msg_id);
            let sender_name = msg.username.clone();
            if let Some(active_tid) = self.chat_overlay.active_thread_id
                && msg_thread_id == Some(active_tid)
            {
                merge_chat_messages(&mut self.chat_overlay.thread_messages, vec![msg.clone()]);
                if kind == "sent"
                    && let Some(root) = self
                        .chat_overlay
                        .messages
                        .iter_mut()
                        .find(|m| m.thread_id == Some(active_tid))
                {
                    root.thread_reply_count = root.thread_reply_count.saturating_add(1);
                }
            }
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
                if let Some(deleted_id) = data.get("deleted_id").and_then(|v| v.as_u64()) {
                    if let Some(slot) = self
                        .chat_overlay
                        .messages
                        .iter_mut()
                        .find(|m| m.id == deleted_id)
                    {
                        slot.deleted = true;
                    }
                    if let Some(slot) = self
                        .chat_overlay
                        .thread_messages
                        .iter_mut()
                        .find(|m| m.id == deleted_id)
                    {
                        slot.deleted = true;
                    }
                    cx.notify();
                }
            }
            "reaction" => {
                // 其他人表情回应变动时异步刷新最近一页状态以保持精准计数
                let (scope, client) = self.snapshot_ui_read_scope();
                let tokio_rt = self.tokio_rt.clone();
                let req_gen = self.chat_overlay.req_gen;
                let target_gen = self.chat_overlay.target_gen;
                cx.spawn(async move |this, cx| {
                    if let Ok(Ok(page)) = spawn_tokio(&tokio_rt, async move {
                        client.fetch_chat_messages(channel_id, None, 25).await
                    })
                    .await
                    {
                        let _ = this.update(cx, |view, cx| {
                            if view.ui_read_identity_matches(scope)
                                && view.chat_overlay.req_gen == req_gen
                                && view.chat_overlay.target_gen == target_gen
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

    // --- Tier 2：发现公开频道、加入/退出、Thread 串回复、图片上传粘贴与聊天搜索 ---

    pub(crate) fn on_chat_browse_filter_input_event(
        &mut self,
        state: &Entity<InputState>,
        event: &InputEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let current = state.read(cx).value().trim().to_string();
        match event {
            InputEvent::PressEnter { .. } => {
                self.chat_overlay.browse_filter_query = current;
                if self.chat_overlay.open && self.chat_overlay.browsing_channels {
                    self.load_browse_chat_channels(cx);
                }
            }
            InputEvent::Change
                if current.is_empty() && !self.chat_overlay.browse_filter_query.is_empty() =>
            {
                self.chat_overlay.browse_filter_query.clear();
                if self.chat_overlay.open && self.chat_overlay.browsing_channels {
                    self.load_browse_chat_channels(cx);
                }
            }
            _ => {}
        }
    }

    pub(crate) fn on_chat_search_input_event(
        &mut self,
        _state: &Entity<InputState>,
        event: &InputEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if matches!(event, InputEvent::PressEnter { .. })
            && self.chat_overlay.open
            && self.chat_overlay.search_open
        {
            self.execute_chat_search(false, cx);
        }
    }

    pub(crate) fn toggle_chat_browse_channels(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.chat_overlay.browsing_channels = !self.chat_overlay.browsing_channels;
        if self.chat_overlay.browsing_channels {
            if self.chat_overlay.browse_channels.is_empty() {
                self.load_browse_chat_channels(cx);
            }
            let handle = self.chat_browse_filter_input.read(cx).focus_handle(cx);
            handle.focus(window, cx);
        }
        cx.notify();
    }

    pub(crate) fn load_browse_chat_channels(&mut self, cx: &mut Context<Self>) {
        if self.current_user.is_none() {
            return;
        }
        self.chat_overlay.browse_req_gen = self.chat_overlay.browse_req_gen.wrapping_add(1).max(1);
        let browse_req_gen = self.chat_overlay.browse_req_gen;
        self.chat_overlay.browse_loading = true;
        self.chat_overlay.browse_error = None;
        let query = self.chat_overlay.browse_filter_query.trim().to_string();
        cx.notify();

        let (scope, client) = self.snapshot_ui_read_scope();
        let tokio_rt = self.tokio_rt.clone();
        cx.spawn(async move |this, cx| {
            let res = spawn_tokio(&tokio_rt, async move {
                let filter_opt = (!query.is_empty()).then_some(query.as_str());
                client.browse_chat_channels(filter_opt, 0, 50).await
            })
            .await
            .unwrap_or_else(|e| Err(DiscourseError::Network(e.to_string())));

            let _ = this.update(cx, |view, cx| {
                if !view.ui_read_identity_matches(scope)
                    || view.chat_overlay.browse_req_gen != browse_req_gen
                {
                    return;
                }
                view.chat_overlay.browse_loading = false;
                match res {
                    Ok(items) => view.chat_overlay.browse_channels = items,
                    Err(err) => {
                        view.chat_overlay.browse_error = Some(err.to_string());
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

    pub(crate) fn join_chat_channel_action(&mut self, channel_id: u64, cx: &mut Context<Self>) {
        if !self.require_login("加入聊天频道", cx) {
            return;
        }
        if self
            .chat_overlay
            .channel_membership_in_flight
            .contains(&channel_id)
        {
            return;
        }
        let op_id = self.chat_overlay.next_write_op_id();
        self.chat_overlay
            .channel_membership_in_flight
            .insert(channel_id);
        self.chat_overlay
            .channel_membership_op_ids
            .insert(channel_id, op_id);
        cx.notify();

        let (scope, client) = self.snapshot_ui_write_scope();
        let op_epoch = self.chat_overlay.write_epoch;
        let tokio_rt = self.tokio_rt.clone();
        cx.spawn(async move |this, cx| {
            let res = spawn_tokio(&tokio_rt, async move {
                client.join_chat_channel(channel_id).await
            })
            .await
            .unwrap_or_else(|e| Err(DiscourseError::Network(e.to_string())));

            let _ = this.update(cx, |view, cx| {
                let is_parked = view.account_switch_in_flight
                    && view.active_site == scope.site
                    && view.chat_overlay.channel_membership_op_ids.get(&channel_id).copied()
                        == Some(op_id)
                    && view.parked_switch_state.as_ref().is_some_and(|p| {
                        p.prev_identity == scope.identity
                            && p.parked_chat_writes
                                .as_ref()
                                .is_some_and(|cw| cw.channel_membership_in_flight.contains(&channel_id))
                    });
                if is_parked {
                    view.chat_overlay.channel_membership_op_ids.remove(&channel_id);
                    if let Some(ref mut parked) = view.parked_switch_state
                        && let Some(ref mut cw) = parked.parked_chat_writes
                    {
                        cw.channel_membership_in_flight.remove(&channel_id);
                        match res {
                            Ok(()) => {
                                cw.settled_joined_channels.push(channel_id);
                                parked
                                    .settled_notices
                                    .push("已加入该公共聊天频道".to_string());
                            }
                            Err(err) => {
                                cw.settled_errors.push(format!("加入频道失败: {err}"));
                            }
                        }
                    }
                    return;
                }
                let matches_op = view.chat_overlay.write_epoch == op_epoch
                    && view
                        .chat_overlay
                        .channel_membership_op_ids
                        .get(&channel_id)
                        .copied()
                        == Some(op_id);
                if matches_op {
                    view.chat_overlay.channel_membership_op_ids.remove(&channel_id);
                    view.chat_overlay
                        .channel_membership_in_flight
                        .remove(&channel_id);
                }
                if !view.ui_write_identity_matches(scope) || !matches_op {
                    return;
                }
                match res {
                    Ok(()) => {
                        if let Some(ch) = view
                            .chat_overlay
                            .browse_channels
                            .iter_mut()
                            .find(|c| c.id == channel_id)
                        {
                            ch.following = true;
                            ch.members_count = ch.members_count.saturating_add(1);
                        }
                        view.select_chat_channel(channel_id, cx);
                        view.load_chat_channels(true, cx);
                        view.show_notice("已加入该公共聊天频道", cx);
                    }
                    Err(err) => view.handle_discourse_error(&err, cx),
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn leave_chat_channel_action(&mut self, channel_id: u64, cx: &mut Context<Self>) {
        if !self.require_login("退出聊天频道", cx) {
            return;
        }
        if self
            .chat_overlay
            .channel_membership_in_flight
            .contains(&channel_id)
        {
            return;
        }
        let op_id = self.chat_overlay.next_write_op_id();
        self.chat_overlay
            .channel_membership_in_flight
            .insert(channel_id);
        self.chat_overlay
            .channel_membership_op_ids
            .insert(channel_id, op_id);
        cx.notify();

        let (scope, client) = self.snapshot_ui_write_scope();
        let op_epoch = self.chat_overlay.write_epoch;
        let tokio_rt = self.tokio_rt.clone();
        cx.spawn(async move |this, cx| {
            let res = spawn_tokio(&tokio_rt, async move {
                client.leave_chat_channel(channel_id).await
            })
            .await
            .unwrap_or_else(|e| Err(DiscourseError::Network(e.to_string())));

            let _ = this.update(cx, |view, cx| {
                let is_parked = view.account_switch_in_flight
                    && view.active_site == scope.site
                    && view.chat_overlay.channel_membership_op_ids.get(&channel_id).copied()
                        == Some(op_id)
                    && view.parked_switch_state.as_ref().is_some_and(|p| {
                        p.prev_identity == scope.identity
                            && p.parked_chat_writes
                                .as_ref()
                                .is_some_and(|cw| cw.channel_membership_in_flight.contains(&channel_id))
                    });
                if is_parked {
                    view.chat_overlay.channel_membership_op_ids.remove(&channel_id);
                    if let Some(ref mut parked) = view.parked_switch_state
                        && let Some(ref mut cw) = parked.parked_chat_writes
                    {
                        cw.channel_membership_in_flight.remove(&channel_id);
                        match res {
                            Ok(()) => {
                                cw.settled_left_channels.push(channel_id);
                                parked.settled_notices.push("已退出该聊天频道".to_string());
                            }
                            Err(err) => {
                                cw.settled_errors.push(format!("退出频道失败: {err}"));
                            }
                        }
                    }
                    return;
                }
                let matches_op = view.chat_overlay.write_epoch == op_epoch
                    && view
                        .chat_overlay
                        .channel_membership_op_ids
                        .get(&channel_id)
                        .copied()
                        == Some(op_id);
                if matches_op {
                    view.chat_overlay.channel_membership_op_ids.remove(&channel_id);
                    view.chat_overlay
                        .channel_membership_in_flight
                        .remove(&channel_id);
                }
                if !view.ui_write_identity_matches(scope) || !matches_op {
                    return;
                }
                match res {
                    Ok(()) => {
                        view.chat_overlay
                            .channels
                            .public_channels
                            .retain(|c| c.id != channel_id);
                        if let Some(ch) = view
                            .chat_overlay
                            .browse_channels
                            .iter_mut()
                            .find(|c| c.id == channel_id)
                        {
                            ch.following = false;
                            ch.members_count = ch.members_count.saturating_sub(1);
                        }
                        view.chat_unread_total = view.chat_overlay.channels.total_unread();
                        if view.chat_overlay.active_channel_id == Some(channel_id) {
                            view.chat_overlay.active_channel_id = None;
                            view.chat_overlay.messages.clear();
                            view.close_chat_thread(cx);
                            if let Some(next_id) = view
                                .chat_overlay
                                .channels
                                .public_channels
                                .first()
                                .or_else(|| {
                                    view.chat_overlay.channels.direct_message_channels.first()
                                })
                                .map(|c| c.id)
                            {
                                view.select_chat_channel(next_id, cx);
                            }
                        }
                        view.show_notice("已退出该聊天频道", cx);
                    }
                    Err(err) => view.handle_discourse_error(&err, cx),
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn open_chat_thread(
        &mut self,
        root_msg: ChatMessageItem,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.account_switch_in_flight {
            return;
        }
        let existing_tid = root_msg.thread_id;
        if existing_tid.is_none() && !self.require_login("创建聊天话题串", cx) {
            return;
        }
        let Some(channel_id) = self.chat_overlay.active_channel_id else {
            return;
        };
        let req_gen = self.chat_overlay.thread_req_gen.wrapping_add(1).max(1);
        self.chat_overlay.thread_req_gen = req_gen;
        self.chat_overlay.thread_target_gen = self.chat_overlay.thread_target_gen.wrapping_add(1).max(1);
        let target_gen = self.chat_overlay.thread_target_gen;
        self.chat_overlay.search_open = false;
        self.chat_overlay.active_thread_id = root_msg.thread_id;
        self.chat_overlay.active_thread_root = Some(root_msg.clone());
        self.chat_overlay.thread_messages.clear();
        self.chat_overlay.thread_loading = true;
        self.chat_overlay.thread_error = None;
        self.chat_overlay.thread_pending_uploads.clear();
        cx.notify();

        let focus = self.chat_thread_input.read(cx).focus_handle(cx);
        focus.focus(window, cx);

        let root_msg_id = root_msg.id;
        let (scope, client) = self.snapshot_ui_write_scope();
        let op_epoch = self.chat_overlay.write_epoch;
        let tokio_rt = self.tokio_rt.clone();
        cx.spawn(async move |this, cx| {
            let res: Result<(u64, Vec<ChatMessageItem>), DiscourseError> =
                spawn_tokio(&tokio_rt, async move {
                    let tid = match existing_tid {
                        Some(id) => id,
                        None => client.create_chat_thread(channel_id, root_msg_id).await?,
                    };
                    let page = client
                        .fetch_chat_thread_messages(channel_id, tid, None, 50)
                        .await?;
                    Ok((tid, page.messages))
                })
                .await
                .unwrap_or_else(|e| Err(DiscourseError::Network(e.to_string())));

            let _ = this.update(cx, |view, cx| {
                if view.chat_overlay.write_epoch == op_epoch
                    && view.chat_overlay.thread_req_gen == req_gen
                {
                    view.chat_overlay.thread_loading = false;
                }
                if !view.ui_write_identity_matches(scope)
                    || view.chat_overlay.write_epoch != op_epoch
                    || view.chat_overlay.thread_req_gen != req_gen
                    || view.chat_overlay.thread_target_gen != target_gen
                    || view.chat_overlay.active_channel_id != Some(channel_id)
                {
                    return;
                }
                match res {
                    Ok((tid, mut msgs)) => {
                        msgs.sort_by_key(|m| m.id);
                        view.chat_overlay.active_thread_id = Some(tid);
                        view.chat_overlay.thread_messages = msgs;
                        if let Some(m) = view
                            .chat_overlay
                            .messages
                            .iter_mut()
                            .find(|m| m.id == root_msg_id)
                        {
                            m.thread_id = Some(tid);
                        }
                    }
                    Err(err) => {
                        view.chat_overlay.thread_error = Some(err.to_string());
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

    pub(crate) fn close_chat_thread(&mut self, cx: &mut Context<Self>) {
        self.chat_overlay.thread_target_gen = self.chat_overlay.thread_target_gen.wrapping_add(1).max(1);
        self.chat_overlay.thread_req_gen = self.chat_overlay.thread_req_gen.wrapping_add(1).max(1);
        self.chat_overlay.active_thread_id = None;
        self.chat_overlay.active_thread_root = None;
        self.chat_overlay.thread_messages.clear();
        self.chat_overlay.thread_loading = false;
        self.chat_overlay.thread_error = None;
        self.chat_overlay.thread_pending_uploads.clear();
        cx.notify();
    }

    pub(crate) fn send_chat_thread_message(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.require_login("发送聊天话题回复", cx) {
            return;
        }
        if self.chat_overlay.thread_sending || self.chat_overlay.thread_uploading_count > 0 {
            return;
        }
        let (Some(channel_id), Some(thread_id)) = (
            self.chat_overlay.active_channel_id,
            self.chat_overlay.active_thread_id,
        ) else {
            return;
        };
        let text = self.chat_thread_input.read(cx).value().trim().to_string();
        let upload_ids: Vec<u64> = self
            .chat_overlay
            .thread_pending_uploads
            .iter()
            .map(|(id, _, _)| *id)
            .collect();
        if text.is_empty() && upload_ids.is_empty() {
            return;
        }

        let op_id = self.chat_overlay.next_write_op_id();
        let target_gen = self.chat_overlay.thread_target_gen;
        self.chat_overlay.thread_sending = true;
        self.chat_overlay.thread_sending_op_id = Some(op_id);
        self.chat_overlay.thread_sending_id = Some(thread_id);
        self.chat_overlay.active_thread_send_snapshot =
            Some((op_id, target_gen, text.clone(), upload_ids.clone()));
        cx.notify();

        let (scope, client) = self.snapshot_ui_write_scope();
        let op_epoch = self.chat_overlay.write_epoch;
        let tokio_rt = self.tokio_rt.clone();
        let submitted_raw = text.clone();
        let submitted_uploads = upload_ids.clone();
        let win_handle = window.window_handle();
        cx.spawn(async move |this, cx| {
            let res = spawn_tokio(&tokio_rt, async move {
                let sent_id = client
                    .send_chat_message_ext(channel_id, &text, None, Some(thread_id), &upload_ids)
                    .await?;
                let latest = client
                    .fetch_chat_thread_messages(channel_id, thread_id, None, 50)
                    .await
                    .ok();
                Ok::<(Option<u64>, Option<Vec<ChatMessageItem>>), DiscourseError>((
                    sent_id,
                    latest.map(|p| p.messages),
                ))
            })
            .await
            .unwrap_or_else(|e| Err(DiscourseError::Network(e.to_string())));

            let _ = this.update(cx, |view, cx| {
                let is_parked = view.account_switch_in_flight
                    && view.active_site == scope.site
                    && view.parked_switch_state.as_ref().is_some_and(|p| {
                        p.prev_identity == scope.identity
                            && p.parked_chat_writes
                                .as_ref()
                                .is_some_and(|cw| cw.thread_sending_op_id == Some(op_id))
                    });
                if is_parked {
                    if let Some(ref mut parked) = view.parked_switch_state
                        && let Some(ref mut cw) = parked.parked_chat_writes
                    {
                        cw.thread_sending = false;
                        cw.thread_sending_op_id = None;
                        cw.thread_sending_id = None;
                        cw.active_thread_send_snapshot = None;
                        match res {
                            Ok((sent_id, maybe_latest)) => {
                                let _ = sent_id;
                                cw.settled_thread_send = Some(
                                    crate::workspace::ParkedChatSendSettlement {
                                        op_id,
                                        is_thread: true,
                                        channel_id: Some(channel_id),
                                        thread_id: Some(thread_id),
                                        target_gen,
                                        sent_raw: submitted_raw,
                                        sent_upload_ids: submitted_uploads,
                                        sent_msg: None,
                                        fetched_msgs: maybe_latest.unwrap_or_default(),
                                    },
                                );
                                parked.settled_notices.push("聊天话题回复已发送".to_string());
                            }
                            Err(err) => {
                                cw.settled_errors.push(format!("发送串回复失败: {err}"));
                            }
                        }
                    }
                    return;
                }
                let matches_op = view.chat_overlay.write_epoch == op_epoch
                    && view.chat_overlay.thread_sending_op_id == Some(op_id);
                if matches_op {
                    view.chat_overlay.thread_sending = false;
                    view.chat_overlay.thread_sending_op_id = None;
                    view.chat_overlay.thread_sending_id = None;
                    view.chat_overlay.active_thread_send_snapshot = None;
                }
                if !view.ui_write_identity_matches(scope) || !matches_op {
                    return;
                }
                match res {
                    Ok((_sent_id, maybe_latest)) => {
                        if view.chat_overlay.active_channel_id == Some(channel_id)
                            && view.chat_overlay.active_thread_id == Some(thread_id)
                            && view.chat_overlay.thread_target_gen == target_gen
                        {
                            view.chat_overlay.thread_pending_uploads.retain(|(id, _, _)| !submitted_uploads.contains(id));
                            let _ = win_handle.update(cx, |_, window, cx| {
                                if view.chat_thread_input.read(cx).value().trim() == submitted_raw {
                                    view.chat_thread_input.update(cx, |s, cx| s.set_value("", window, cx));
                                }
                            });
                        }
                        if let Some(latest) = maybe_latest
                            && view.chat_overlay.active_channel_id == Some(channel_id)
                            && view.chat_overlay.active_thread_id == Some(thread_id)
                            && view.chat_overlay.thread_target_gen == target_gen
                        {
                            merge_chat_messages(&mut view.chat_overlay.thread_messages, latest);
                        }
                        if view.chat_overlay.active_channel_id == Some(channel_id)
                            && view.chat_overlay.active_thread_id == Some(thread_id)
                            && view.chat_overlay.thread_target_gen == target_gen
                            && let Some(root_id) =
                            view.chat_overlay.active_thread_root.as_ref().map(|r| r.id)
                            && let Some(m) = view
                                .chat_overlay
                                .messages
                                .iter_mut()
                                .find(|m| m.id == root_id)
                        {
                            m.thread_reply_count = m.thread_reply_count.saturating_add(1);
                        }
                    }
                    Err(err) => view.handle_discourse_error(&err, cx),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn capture_chat_upload_ctx(&self, is_thread: bool) -> Option<ChatUploadContext> {
        if !self.chat_overlay.open || self.account_switch_in_flight {
            return None;
        }
        let channel_id = self.chat_overlay.active_channel_id?;
        let thread_id = if is_thread {
            Some(self.chat_overlay.active_thread_id?)
        } else {
            None
        };
        let (scope, client) = self.snapshot_ui_write_scope();
        Some(ChatUploadContext {
            scope,
            client,
            channel_id: Some(channel_id),
            thread_id,
            is_thread,
            write_epoch: self.chat_overlay.write_epoch,
            target_gen: if is_thread { self.chat_overlay.thread_target_gen } else { self.chat_overlay.target_gen },
        })
    }

    fn chat_upload_ctx_matches_live(&self, ctx: &ChatUploadContext) -> bool {
        self.ui_write_identity_matches(ctx.scope)
            && self.chat_overlay.write_epoch == ctx.write_epoch
            && (if ctx.is_thread { self.chat_overlay.thread_target_gen } else { self.chat_overlay.target_gen }) == ctx.target_gen
            && self.chat_overlay.active_channel_id == ctx.channel_id
            && (!ctx.is_thread || self.chat_overlay.active_thread_id == ctx.thread_id)
    }

    pub(crate) fn pick_and_upload_chat_images(
        &mut self,
        is_thread: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.require_login("在聊天室上传图片或文件", cx) {
            return;
        }
        let Some(upload_ctx) = self.capture_chat_upload_ctx(is_thread) else {
            return;
        };
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some("选择要发送到聊天室的图片或附件".into()),
        });
        let win_handle = window.window_handle();
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx.await
                && !paths.is_empty()
            {
                let _ = cx.update_window(win_handle, |_, _window, cx| {
                    let _ = this.update(cx, |view, cx| {
                        view.upload_chat_paths_with_ctx(upload_ctx, paths, cx);
                    });
                });
            }
        })
        .detach();
    }

    pub(crate) fn handle_chat_paste(
        &mut self,
        is_thread: bool,
        item: &ClipboardItem,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let mut has_image = false;
        let mut pasted_images: Vec<(String, String, Vec<u8>)> = Vec::new();
        let mut pasted_paths: Vec<std::path::PathBuf> = Vec::new();

        for entry in item.entries() {
            match entry {
                ClipboardEntry::Image(img) => {
                    has_image = true;
                    let ext = img.format.extension();
                    let mime = img.format.mime_type().to_string();
                    pasted_images.push((format!("chat-paste.{ext}"), mime, img.bytes.clone()));
                }
                ClipboardEntry::ExternalPaths(ext_paths) => {
                    for p in &ext_paths.0 {
                        pasted_paths.push(p.clone());
                    }
                }
                _ => {}
            }
        }

        if !has_image && pasted_paths.is_empty() {
            return false;
        }
        let Some(upload_ctx) = self.capture_chat_upload_ctx(is_thread) else {
            return false;
        };
        for (filename, mime, bytes) in pasted_images {
            self.upload_chat_bytes_with_ctx(
                upload_ctx.clone(),
                filename,
                Some(mime),
                bytes,
                cx,
            );
        }
        if !pasted_paths.is_empty() {
            self.upload_chat_paths_with_ctx(upload_ctx, pasted_paths, cx);
        }
        true
    }

    pub(crate) fn handle_chat_drop_paths(
        &mut self,
        is_thread: bool,
        paths: &ExternalPaths,
        cx: &mut Context<Self>,
    ) {
        if !self.chat_overlay.open || paths.0.is_empty() {
            return;
        }
        let Some(upload_ctx) = self.capture_chat_upload_ctx(is_thread) else {
            return;
        };
        let collected: Vec<std::path::PathBuf> = paths.0.iter().cloned().collect();
        self.upload_chat_paths_with_ctx(upload_ctx, collected, cx);
    }

    fn upload_chat_paths_with_ctx(
        &mut self,
        upload_ctx: ChatUploadContext,
        paths: Vec<std::path::PathBuf>,
        cx: &mut Context<Self>,
    ) {
        if paths.is_empty()
            || !self.require_login("上传聊天附件", cx)
            || !self.chat_upload_ctx_matches_live(&upload_ctx)
        {
            return;
        }
        let tokio_rt = self.tokio_rt.clone();
        cx.spawn(async move |this, cx| {
            let loaded = spawn_blocking_io(&tokio_rt, move || {
                let mut files = Vec::with_capacity(paths.len());
                for path in paths {
                    let name = path
                        .file_name()
                        .and_then(|s| s.to_str())
                        .unwrap_or("attachment.bin")
                        .to_string();
                    match std::fs::read(&path) {
                        Ok(bytes) => files.push((name, bytes)),
                        Err(err) => return Err(format!("读取文件 {name} 失败: {err}")),
                    }
                }
                Ok(files)
            })
            .await;

            let _ = this.update(cx, |view, cx| {
                if !view.chat_upload_ctx_matches_live(&upload_ctx) {
                    return;
                }
                match loaded {
                    Ok(Ok(files)) => {
                        for (name, bytes) in files {
                            view.upload_chat_bytes_with_ctx(
                                upload_ctx.clone(),
                                name,
                                None,
                                bytes,
                                cx,
                            );
                        }
                    }
                    Ok(Err(msg)) => view.show_error(msg, false, cx),
                    Err(err) => view.show_error(format!("读取文件失败: {err}"), false, cx),
                }
            });
        })
        .detach();
    }

    fn upload_chat_bytes_with_ctx(
        &mut self,
        upload_ctx: ChatUploadContext,
        filename: String,
        explicit_mime: Option<String>,
        bytes: Vec<u8>,
        cx: &mut Context<Self>,
    ) {
        if !self.require_login("上传聊天附件", cx)
            || !self.chat_upload_ctx_matches_live(&upload_ctx)
        {
            return;
        }
        let (mime, is_image) = guess_mime_and_image_flag(&filename, explicit_mime.as_deref());
        let max_kb = if is_image {
            self.site_post_limits.max_image_size_kb
        } else {
            self.site_post_limits.max_attachment_size_kb
        };
        let max_bytes = (max_kb as usize).saturating_mul(1024);
        if max_bytes > 0 && bytes.len() > max_bytes {
            self.show_error(
                format!("{filename} 超过限制大小（最大 {max_kb} KB）"),
                false,
                cx,
            );
            return;
        }

        let op_id = self.chat_overlay.next_write_op_id();
        if upload_ctx.is_thread {
            self.chat_overlay.active_thread_upload_ops.insert(op_id);
            self.chat_overlay.thread_uploading_count =
                self.chat_overlay.active_thread_upload_ops.len();
        } else {
            self.chat_overlay.active_upload_ops.insert(op_id);
            self.chat_overlay.uploading_count = self.chat_overlay.active_upload_ops.len();
        }
        cx.notify();

        let client = upload_ctx.client.clone();
        let tokio_rt = self.tokio_rt.clone();
        let clean_name = filename.replace(['<', '>', '\n', '\r'], "_");
        cx.spawn(async move |this, cx| {
            let res = spawn_tokio(&tokio_rt, async move {
                client.upload_composer_bytes(&clean_name, &mime, bytes).await
            })
            .await
            .unwrap_or_else(|e| Err(DiscourseError::Network(e.to_string())));

            let _ = this.update(cx, |view, cx| {
                let is_parked = view.account_switch_in_flight
                    && view.active_site == upload_ctx.scope.site
                    && view.parked_switch_state.as_ref().is_some_and(|p| {
                        p.prev_identity == upload_ctx.scope.identity
                            && p.parked_chat_writes.as_ref().is_some_and(|cw| {
                                if upload_ctx.is_thread {
                                    cw.active_thread_upload_ops.contains(&op_id)
                                } else {
                                    cw.active_upload_ops.contains(&op_id)
                                }
                            })
                    });
                if is_parked {
                    if let Some(ref mut parked) = view.parked_switch_state
                        && let Some(ref mut cw) = parked.parked_chat_writes
                    {
                        if upload_ctx.is_thread {
                            cw.active_thread_upload_ops.remove(&op_id);
                        } else {
                            cw.active_upload_ops.remove(&op_id);
                        }
                        match res {
                            Ok(uploaded) => {
                                if let Some(uid) = uploaded.id.filter(|&id| id > 0).map(|id| id as u64)
                                {
                                    let url_opt = (!uploaded.url.trim().is_empty())
                                        .then_some(uploaded.url);
                                    cw.settled_uploads.push(crate::workspace::ParkedChatUploadResult {
                                        scope: upload_ctx.scope,
                                        is_thread: upload_ctx.is_thread,
                                        op_id,
                                        channel_id: upload_ctx.channel_id,
                                        thread_id: upload_ctx.thread_id,
                                        target_gen: upload_ctx.target_gen,
                                        upload_id: uid,
                                        original_filename: uploaded.original_filename,
                                        short_url: url_opt,
                                    });
                                    parked
                                        .settled_notices
                                        .push("聊天附件已上传成功".to_string());
                                }
                            }
                            Err(err) => {
                                cw.settled_errors.push(format!("聊天附件上传失败: {err}"));
                            }
                        }
                    }
                    return;
                }
                let mut op_was_live = false;
                if view.chat_overlay.write_epoch == upload_ctx.write_epoch {
                    if upload_ctx.is_thread {
                        op_was_live = view.chat_overlay.active_thread_upload_ops.remove(&op_id);
                        view.chat_overlay.thread_uploading_count =
                            view.chat_overlay.active_thread_upload_ops.len();
                    } else {
                        op_was_live = view.chat_overlay.active_upload_ops.remove(&op_id);
                        view.chat_overlay.uploading_count =
                            view.chat_overlay.active_upload_ops.len();
                    }
                }
                if !op_was_live || !view.chat_upload_ctx_matches_live(&upload_ctx) {
                    return;
                }
                match res {
                    Ok(uploaded) => {
                        if let Some(uid) = uploaded.id.filter(|&id| id > 0).map(|id| id as u64) {
                            let url_opt = (!uploaded.url.trim().is_empty()).then_some(uploaded.url);
                            let entry = (uid, uploaded.original_filename, url_opt);
                            if upload_ctx.is_thread {
                                view.chat_overlay.thread_pending_uploads.push(entry);
                            } else {
                                view.chat_overlay.pending_uploads.push(entry);
                            }
                            view.show_notice("附件上传成功，可继续输入或直接发送", cx);
                        } else {
                            view.show_error("上传成功但未返回有效 upload_id", false, cx);
                        }
                    }
                    Err(err) => view.handle_discourse_error(&err, cx),
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn remove_chat_pending_upload(
        &mut self,
        is_thread: bool,
        upload_id: u64,
        cx: &mut Context<Self>,
    ) {
        if is_thread {
            self.chat_overlay
                .thread_pending_uploads
                .retain(|(id, _, _)| *id != upload_id);
        } else {
            self.chat_overlay
                .pending_uploads
                .retain(|(id, _, _)| *id != upload_id);
        }
        cx.notify();
    }

    pub(crate) fn toggle_chat_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.chat_overlay.search_open = !self.chat_overlay.search_open;
        if self.chat_overlay.search_open {
            self.close_chat_thread(cx);
            let handle = self.chat_search_input.read(cx).focus_handle(cx);
            handle.focus(window, cx);
        } else {
            cx.notify();
        }
    }

    pub(crate) fn toggle_chat_search_scope(&mut self, cx: &mut Context<Self>) {
        self.chat_overlay.search_all_channels = !self.chat_overlay.search_all_channels;
        if self.chat_overlay.search_open
            && !self.chat_search_input.read(cx).value().trim().is_empty()
        {
            self.execute_chat_search(false, cx);
        } else {
            cx.notify();
        }
    }

    pub(crate) fn execute_chat_search(&mut self, load_more: bool, cx: &mut Context<Self>) {
        let query = self.chat_search_input.read(cx).value().trim().to_string();
        if query.is_empty() {
            self.chat_overlay.search_results.clear();
            self.chat_overlay.search_has_more = false;
            self.chat_overlay.search_error = None;
            cx.notify();
            return;
        }
        let offset = if load_more {
            self.chat_overlay.search_offset
        } else {
            0
        };
        let scope_cid = if self.chat_overlay.search_all_channels {
            None
        } else {
            self.chat_overlay.active_channel_id
        };
        self.chat_overlay.search_req_gen = self.chat_overlay.search_req_gen.wrapping_add(1).max(1);
        let req_gen = self.chat_overlay.search_req_gen;
        self.chat_overlay.search_loading = true;
        self.chat_overlay.search_error = None;
        if !load_more {
            self.chat_overlay.search_results.clear();
            self.chat_overlay.search_offset = 0;
        }
        cx.notify();

        let (scope, client) = self.snapshot_ui_read_scope();
        let tokio_rt = self.tokio_rt.clone();
        cx.spawn(async move |this, cx| {
            let res = spawn_tokio(&tokio_rt, async move {
                client.search_chat_messages(&query, scope_cid, offset, 25).await
            })
            .await
            .unwrap_or_else(|e| Err(DiscourseError::Network(e.to_string())));

            let _ = this.update(cx, |view, cx| {
                if !view.ui_read_identity_matches(scope)
                    || view.chat_overlay.search_req_gen != req_gen
                {
                    return;
                }
                view.chat_overlay.search_loading = false;
                match res {
                    Ok(page) => {
                        let count = page.messages.len() as u32;
                        if load_more {
                            view.chat_overlay.search_results.extend(page.messages);
                        } else {
                            view.chat_overlay.search_results = page.messages;
                        }
                        view.chat_overlay.search_offset = offset.saturating_add(count);
                        view.chat_overlay.search_has_more = page.has_more;
                    }
                    Err(err) => {
                        view.chat_overlay.search_error = Some(err.to_string());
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

    pub(crate) fn jump_to_chat_search_result(&mut self, channel_id: u64, cx: &mut Context<Self>) {
        self.chat_overlay.search_open = false;
        if channel_id > 0 {
            self.select_chat_channel(channel_id, cx);
        } else {
            cx.notify();
        }
    }

    /// 渲染 Discourse Chat 双栏 / 三栏（含 Thread 串回复）模态面板。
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
        let has_thread = chat.active_thread_id.is_some() || chat.active_thread_root.is_some();
        let allow_thread = active_channel.is_some_and(|c| c.threading_enabled || !c.is_direct_message);
        let modal_w = if has_thread { 1080. } else { 940. };

        Some(
            div()
                .id("chat-modal-backdrop")
                .occlude()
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
                        .w(px(modal_w))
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
                        // 1. 左侧频道列表 / 发现公开频道栏
                        .child(self.render_chat_left_sidebar(
                            chat,
                            dark_mode,
                            palette,
                            weak_view.clone(),
                            cx,
                        ))
                        // 2. 中间活跃消息对话流（含搜索抽屉）与底部发送栏
                        .child(self.render_chat_main_column(
                            chat,
                            active_channel,
                            allow_thread,
                            palette,
                            weak_view.clone(),
                            cx,
                        ))
                        // 3. 右侧可选 Thread 串回复栏（宽屏扩展至 1080px）
                        .when(has_thread, |card| {
                            card.child(self.render_chat_thread_column(
                                chat,
                                palette,
                                weak_view.clone(),
                                cx,
                            ))
                        }),
                )
                .into_any_element(),
        )
    }

    fn render_chat_left_sidebar(
        &self,
        chat: &crate::workspace::ChatOverlayState,
        dark_mode: bool,
        palette: &ClaudePalette,
        weak_view: WeakEntity<Self>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let joined_ids: HashSet<u64> = chat
            .channels
            .public_channels
            .iter()
            .map(|c| c.id)
            .collect();

        v_flex()
            .w(px(260.))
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
                                    .child(if chat.browsing_channels {
                                        "发现公开频道"
                                    } else {
                                        "社区聊天室"
                                    }),
                            ),
                    )
                    .child(
                        h_flex()
                            .items_center()
                            .gap_1()
                            .child(
                                Button::new("chat-browse-channels-btn")
                                    .ghost()
                                    .small()
                                    .icon(if chat.browsing_channels {
                                        IconName::ChevronLeft
                                    } else {
                                        IconName::Plus
                                    })
                                    .tooltip(if chat.browsing_channels {
                                        "返回已加入频道列表"
                                    } else {
                                        "发现并加入公开频道"
                                    })
                                    .on_click(cx.listener(|view, _, window, cx| {
                                        view.toggle_chat_browse_channels(window, cx);
                                    })),
                            )
                            .child(
                                Button::new("chat-refresh-channels-btn")
                                    .ghost()
                                    .small()
                                    .disabled(if chat.browsing_channels {
                                        chat.browse_loading
                                    } else {
                                        chat.loading_channels
                                    })
                                    .icon(IconName::RefreshCw)
                                    .loading(if chat.browsing_channels {
                                        chat.browse_loading
                                    } else {
                                        chat.loading_channels
                                    })
                                    .loading_icon(IconName::RefreshCw)
                                    .tooltip("刷新频道列表")
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        if view.chat_overlay.browsing_channels {
                                            view.chat_overlay.browse_filter_query = view
                                                .chat_browse_filter_input
                                                .read(cx)
                                                .value()
                                                .trim()
                                                .to_string();
                                            view.load_browse_chat_channels(cx);
                                        } else {
                                            view.load_chat_channels(false, cx);
                                        }
                                    })),
                            ),
                    ),
            )
            .when(chat.browsing_channels, |col| {
                col.child(
                    h_flex()
                        .px_2p5()
                        .py_2()
                        .gap_1p5()
                        .border_b_1()
                        .border_color(palette.border.opacity(0.65))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .child(Input::new(&self.chat_browse_filter_input).small()),
                        )
                        .child(
                            Button::new("chat-browse-search-go")
                                .ghost()
                                .small()
                                .icon(IconName::Search)
                                .tooltip("搜索公开频道")
                                .on_click(cx.listener(|view, _, _, cx| {
                                    view.chat_overlay.browse_filter_query = view
                                        .chat_browse_filter_input
                                        .read(cx)
                                        .value()
                                        .trim()
                                        .to_string();
                                    view.load_browse_chat_channels(cx);
                                })),
                        ),
                )
            })
            .child(
                div()
                    .id("chat-channels-scroll")
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .overflow_y_scroll()
                    .track_scroll(&self.chat_channel_scroll)
                    .p_2()
                    .child(if chat.browsing_channels {
                        if chat.browse_loading && chat.browse_channels.is_empty() {
                            v_flex()
                                .py_8()
                                .items_center()
                                .gap_2()
                                .text_size(px(13.))
                                .text_color(palette.text_muted)
                                .child(crate::views::components::render_loading_spinner(
                                    "chat-browse-channels-loading",
                                    px(16.),
                                    Some(palette.text_muted),
                                ))
                                .child("正在检索公开频道...")
                                .into_any_element()
                        } else if let Some(err) = &chat.browse_error {
                            div()
                                .p_3()
                                .rounded(px(8.))
                                .bg(palette.error.opacity(0.1))
                                .text_size(px(12.5))
                                .text_color(palette.error)
                                .child(format!("无法拉取公开频道：{err}"))
                                .into_any_element()
                        } else if chat.browse_channels.is_empty() {
                            div()
                                .py_8()
                                .px_2()
                                .text_center()
                                .text_size(px(12.5))
                                .text_color(palette.text_muted)
                                .child("未找到符合条件的公开频道")
                                .into_any_element()
                        } else {
                            v_flex()
                                .gap_1p5()
                                .children(chat.browse_channels.iter().map(|ch| {
                                    let cid = ch.id;
                                    let already_in = ch.following || joined_ids.contains(&cid);
                                    let in_flight = chat.channel_membership_in_flight.contains(&cid);
                                    let weak_join = weak_view.clone();
                                    v_flex()
                                        .id(("chat-browse-row", cid as usize))
                                        .w_full()
                                        .p_2p5()
                                        .gap_1()
                                        .rounded(px(8.))
                                        .bg(palette.surface1)
                                        .border_1()
                                        .border_color(palette.border.opacity(0.65))
                                        .child(
                                            h_flex()
                                                .items_center()
                                                .justify_between()
                                                .gap_1p5()
                                                .child(
                                                    div()
                                                        .flex_1()
                                                        .min_w_0()
                                                        .truncate()
                                                        .text_size(px(13.))
                                                        .font_semibold()
                                                        .text_color(palette.text_primary)
                                                        .child(ch.title.clone()),
                                                )
                                                .child(
                                                    Button::new(("chat-browse-join-btn", cid as usize))
                                                        .ghost()
                                                        .small()
                                                        .disabled(in_flight)
                                                        .label(if in_flight {
                                                            "处理中"
                                                        } else if already_in {
                                                            "进入"
                                                        } else {
                                                            "加入"
                                                        })
                                                        .on_click(move |_, _, cx| {
                                                            let _ = weak_join.update(cx, |view, cx| {
                                                                if already_in {
                                                                    view.chat_overlay.browsing_channels =
                                                                        false;
                                                                    view.select_chat_channel(cid, cx);
                                                                } else {
                                                                    view.join_chat_channel_action(cid, cx);
                                                                }
                                                            });
                                                        }),
                                                ),
                                        )
                                        .when_some(
                                            ch.description.as_deref().filter(|d| !d.trim().is_empty()),
                                            |col, desc| {
                                                col.child(
                                                    div()
                                                        .truncate()
                                                        .text_size(px(11.5))
                                                        .text_color(palette.text_secondary)
                                                        .child(desc.to_string()),
                                                )
                                            },
                                        )
                                        .child(
                                            div()
                                                .text_size(px(11.))
                                                .text_color(palette.text_muted)
                                                .child(format!("{} 位成员", ch.members_count)),
                                        )
                                }))
                                .into_any_element()
                        }
                    } else if chat.loading_channels
                        && chat.channels.public_channels.is_empty()
                        && chat.channels.direct_message_channels.is_empty()
                    {
                        v_flex()
                            .py_8()
                            .items_center()
                            .gap_2()
                            .text_size(px(13.))
                            .text_color(palette.text_muted)
                            .child(crate::views::components::render_loading_spinner(
                                "chat-channels-loading",
                                px(16.),
                                Some(palette.text_muted),
                            ))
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
                                        .children(chat.channels.public_channels.iter().map(|ch| {
                                            Self::render_chat_channel_row(
                                                ch,
                                                chat.active_channel_id == Some(ch.id),
                                                dark_mode,
                                                palette,
                                                weak_view.clone(),
                                            )
                                        })),
                                )
                            })
                            .when(!chat.channels.direct_message_channels.is_empty(), |col| {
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
                                            chat.channels.direct_message_channels.iter().map(|ch| {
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
                                chat.channels.public_channels.is_empty()
                                    && chat.channels.direct_message_channels.is_empty(),
                                |col| {
                                    col.child(
                                        div()
                                            .py_8()
                                            .px_2()
                                            .text_size(px(12.5))
                                            .text_color(palette.text_muted)
                                            .child("暂无已加入的聊天频道，可点右上角「+」发现公共频道"),
                                    )
                                },
                            )
                            .into_any_element()
                    }),
            )
            .into_any_element()
    }

    fn render_chat_main_column(
        &self,
        chat: &crate::workspace::ChatOverlayState,
        active_channel: Option<&ChatChannelItem>,
        allow_thread: bool,
        palette: &ClaudePalette,
        weak_view: WeakEntity<Self>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let can_leave = active_channel.is_some_and(|c| !c.is_direct_message);
        let active_cid = active_channel.map(|c| c.id);
        let leave_in_flight =
            active_cid.is_some_and(|cid| chat.channel_membership_in_flight.contains(&cid));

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
                                            .unwrap_or_else(|| "请选择一个聊天频道".to_string()),
                                    ),
                            )
                            .when_some(active_channel.and_then(|c| c.description.clone()), |col, desc| {
                                col.child(
                                    div()
                                        .truncate()
                                        .text_size(px(12.))
                                        .text_color(palette.text_muted)
                                        .child(desc),
                                )
                            }),
                    )
                    .child(
                        h_flex()
                            .items_center()
                            .gap_1()
                            .child(
                                Button::new("chat-toggle-search-btn")
                                    .ghost()
                                    .small()
                                    .icon(IconName::Search)
                                    .tooltip("搜索聊天消息记录")
                                    .on_click(cx.listener(|view, _, window, cx| {
                                        view.toggle_chat_search(window, cx);
                                    })),
                            )
                            .when(can_leave, |row| {
                                let cid = active_cid.unwrap_or(0);
                                row.child(
                                    Button::new("chat-leave-channel-btn")
                                        .ghost()
                                        .small()
                                        .disabled(leave_in_flight)
                                        .label(if leave_in_flight { "退出中..." } else { "退出" })
                                        .tooltip("退出当前公共聊天频道")
                                        .on_click(cx.listener(move |view, _, _, cx| {
                                            if cid > 0 {
                                                view.leave_chat_channel_action(cid, cx);
                                            }
                                        })),
                                )
                            })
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
                    ),
            )
            .when(chat.search_open, |col| {
                col.child(
                    v_flex()
                        .px_4()
                        .py_2p5()
                        .gap_2()
                        .bg(palette.background)
                        .border_b_1()
                        .border_color(palette.border)
                        .child(
                            h_flex()
                                .items_center()
                                .gap_1p5()
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .child(Input::new(&self.chat_search_input).small()),
                                )
                                .child(
                                    Button::new("chat-search-scope-btn")
                                        .ghost()
                                        .small()
                                        .label(if chat.search_all_channels {
                                            "全站频道"
                                        } else {
                                            "当前频道"
                                        })
                                        .tooltip("切换在当前频道或所有频道中搜索")
                                        .on_click(cx.listener(|view, _, _, cx| {
                                            view.toggle_chat_search_scope(cx);
                                        })),
                                )
                                .child(
                                    Button::new("chat-search-exec-btn")
                                        .primary()
                                        .small()
                                        .disabled(chat.search_loading)
                                        .label(if chat.search_loading { "搜索中" } else { "搜索" })
                                        .on_click(cx.listener(|view, _, _, cx| {
                                            view.execute_chat_search(false, cx);
                                        })),
                                )
                                .child(
                                    Button::new("chat-search-close-btn")
                                        .ghost()
                                        .small()
                                        .icon(IconName::Close)
                                        .tooltip("关闭搜索返回当前聊天流")
                                        .on_click(cx.listener(|view, _, window, cx| {
                                            view.toggle_chat_search(window, cx);
                                        })),
                                ),
                        ),
                )
            })
            .child(if chat.search_open {
                div()
                    .id("chat-search-results-scroll")
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .overflow_y_scroll()
                    .px_4()
                    .py_3()
                    .child(if chat.search_loading && chat.search_results.is_empty() {
                        v_flex()
                            .py_10()
                            .items_center()
                            .gap_2()
                            .text_size(px(13.))
                            .text_color(palette.text_muted)
                            .child(crate::views::components::render_loading_spinner(
                                "chat-search-loading",
                                px(16.),
                                Some(palette.text_muted),
                            ))
                            .child("正在搜索聊天消息...")
                            .into_any_element()
                    } else if let Some(err) = &chat.search_error {
                        div()
                            .p_3()
                            .rounded(px(8.))
                            .bg(palette.error.opacity(0.1))
                            .text_size(px(12.5))
                            .text_color(palette.error)
                            .child(format!("搜索聊天记录失败：{err}"))
                            .into_any_element()
                    } else if chat.search_results.is_empty() {
                        div()
                            .py_10()
                            .text_center()
                            .text_size(px(13.))
                            .text_color(palette.text_muted)
                            .child("输入关键词并回车开始检索聊天历史")
                            .into_any_element()
                    } else {
                        v_flex()
                            .gap_2()
                            .children(chat.search_results.iter().enumerate().map(|(idx, msg)| {
                                let cid = msg.channel_id;
                                let preview = format_chat_message_text(msg);
                                h_flex()
                                    .id(("chat-search-hit", idx))
                                    .w_full()
                                    .p_2p5()
                                    .gap_2()
                                    .rounded(px(9.))
                                    .cursor_pointer()
                                    .items_start()
                                    .justify_between()
                                    .bg(palette.background)
                                    .border_1()
                                    .border_color(palette.border.opacity(0.65))
                                    .hover(|s| s.border_color(palette.accent))
                                    .on_click(cx.listener(move |view, _, _, cx| {
                                        view.jump_to_chat_search_result(cid, cx);
                                    }))
                                    .child(
                                        v_flex()
                                            .flex_1()
                                            .min_w_0()
                                            .gap_1()
                                            .child(
                                                div()
                                                    .text_size(px(12.5))
                                                    .font_semibold()
                                                    .text_color(palette.accent)
                                                    .child(format!(
                                                        "@{} · 频道 #{cid}",
                                                        msg.username
                                                    )),
                                            )
                                            .child(
                                                div()
                                                    .text_size(px(13.))
                                                    .text_color(palette.text_primary)
                                                    .child(preview),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .flex_shrink_0()
                                            .text_size(px(11.5))
                                            .text_color(palette.text_muted)
                                            .child(format_relative_cn(&msg.created_at)),
                                    )
                            }))
                            .when(chat.search_has_more, |col| {
                                col.child(
                                    div().flex().justify_center().pt_1().child(
                                        Button::new("chat-search-more-btn")
                                            .ghost()
                                            .small()
                                            .disabled(chat.search_loading)
                                            .label("加载更多结果")
                                            .on_click(cx.listener(|view, _, _, cx| {
                                                view.execute_chat_search(true, cx);
                                            })),
                                    ),
                                )
                            })
                            .into_any_element()
                    })
                    .into_any_element()
            } else {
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
                            .child(crate::views::components::render_loading_spinner(
                                "chat-messages-loading",
                                px(16.),
                                Some(palette.text_muted),
                            ))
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
                                    div().flex().justify_center().pb_1().child(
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
                            .children(chat.messages.iter().map({
                                let origin = self.site_origin();
                                let weak_row = weak_view.clone();
                                move |msg| {
                                    Self::render_chat_message_row(
                                        msg,
                                        allow_thread,
                                        false,
                                        origin,
                                        palette,
                                        weak_row.clone(),
                                    )
                                }
                            }))
                            .into_any_element()
                    })
                    .into_any_element()
            })
            .vertical_scrollbar(&self.chat_message_scroll)
            // 3. 底部回复条、待发送附件与发送框
            .child(
                v_flex()
                    .id("chat-main-composer-dropzone")
                    .px_4()
                    .py_3()
                    .gap_2()
                    .bg(palette.background)
                    .border_t_1()
                    .border_color(palette.border)
                    .on_drop::<ExternalPaths>({
                        let weak_drop = weak_view.clone();
                        move |paths, _window, app| {
                            let _ = weak_drop.update(app, |view, cx| {
                                view.handle_chat_drop_paths(false, paths, cx);
                            });
                        }
                    })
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
                    .when(
                        !chat.pending_uploads.is_empty() || chat.uploading_count > 0,
                        |col| {
                            col.child(Self::render_chat_pending_uploads_row(
                                false,
                                &chat.pending_uploads,
                                chat.uploading_count,
                                palette,
                                weak_view.clone(),
                            ))
                        },
                    )
                    .child(
                        h_flex()
                            .items_end()
                            .gap_2()
                            .child(
                                Button::new("chat-upload-image-btn")
                                    .ghost()
                                    .small()
                                    .disabled(chat.active_channel_id.is_none())
                                    .icon(LucideIcon::Image)
                                    .tooltip("上传图片或附件（也支持在输入框直接 Ctrl+V 粘贴/拖入文件）")
                                    .on_click(cx.listener(|view, _, window, cx| {
                                        view.pick_and_upload_chat_images(false, window, cx);
                                    })),
                            )
                            .child(
                                div().flex_1().min_w_0().child(
                                    Textarea::new(&self.chat_input).on_paste({
                                        let weak_paste = weak_view.clone();
                                        move |item, window, app| {
                                            weak_paste
                                                .update(app, |view, cx| {
                                                    view.handle_chat_paste(false, item, window, cx)
                                                })
                                                .unwrap_or(false)
                                        }
                                    }),
                                ),
                            )
                            .child(
                                Button::new("chat-send-btn")
                                    .primary()
                                    .disabled(
                                        chat.sending
                                            || chat.uploading_count > 0
                                            || chat.active_channel_id.is_none(),
                                    )
                                    .label(if chat.sending {
                                        "发送中..."
                                    } else if chat.uploading_count > 0 {
                                        "上传中..."
                                    } else {
                                        "发送"
                                    })
                                    .on_click(cx.listener(|view, _, window, cx| {
                                        view.send_active_chat_message(window, cx);
                                    })),
                            ),
                    ),
            )
            .into_any_element()
    }

    fn render_chat_thread_column(
        &self,
        chat: &crate::workspace::ChatOverlayState,
        palette: &ClaudePalette,
        weak_view: WeakEntity<Self>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        v_flex()
            .w(px(330.))
            .h_full()
            .flex_shrink_0()
            .bg(palette.background)
            .border_l_1()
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
                            .gap_1p5()
                            .child(
                                Icon::new(LucideIcon::Reply)
                                    .size(px(14.))
                                    .text_color(palette.accent),
                            )
                            .child(
                                div()
                                    .text_size(px(14.))
                                    .font_semibold()
                                    .text_color(palette.text_primary)
                                    .child("话题串回复 (Thread)"),
                            ),
                    )
                    .child(
                        Button::new("chat-thread-close-btn")
                            .ghost()
                            .small()
                            .icon(IconName::Close)
                            .tooltip("收起话题串面板")
                            .on_click(cx.listener(|view, _, _, cx| {
                                view.close_chat_thread(cx);
                            })),
                    ),
            )
            .when_some(chat.active_thread_root.as_ref(), |col, root| {
                col.child(
                    v_flex()
                        .mx_3()
                        .mt_2p5()
                        .p_2p5()
                        .gap_1()
                        .rounded(px(8.))
                        .bg(palette.surface1)
                        .border_1()
                        .border_color(palette.border.opacity(0.75))
                        .child(
                            div()
                                .text_size(px(11.5))
                                .font_semibold()
                                .text_color(palette.accent)
                                .child(format!("起始消息 · @{}", root.username)),
                        )
                        .child(
                            div()
                                .text_size(px(12.5))
                                .text_color(palette.text_secondary)
                                .child(format_chat_message_text(root)),
                        ),
                )
            })
            .child(
                div()
                    .id("chat-thread-scroll")
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .overflow_y_scroll()
                    .track_scroll(&self.chat_thread_scroll)
                    .p_3()
                    .child(if chat.thread_loading {
                        v_flex()
                            .py_8()
                            .items_center()
                            .gap_2()
                            .text_size(px(12.5))
                            .text_color(palette.text_muted)
                            .child(crate::views::components::render_loading_spinner(
                                "chat-thread-loading",
                                px(16.),
                                Some(palette.text_muted),
                            ))
                            .child("正在加载话题串...")
                            .into_any_element()
                    } else if let Some(err) = &chat.thread_error {
                        div()
                            .p_2p5()
                            .rounded(px(8.))
                            .bg(palette.error.opacity(0.1))
                            .text_size(px(12.))
                            .text_color(palette.error)
                            .child(format!("加载串回复失败：{err}"))
                            .into_any_element()
                    } else if chat.thread_messages.is_empty() {
                        div()
                            .py_8()
                            .text_center()
                            .text_size(px(12.5))
                            .text_color(palette.text_muted)
                            .child("暂无串内回复，发送第一条延续讨论吧")
                            .into_any_element()
                    } else {
                        v_flex()
                            .gap_1p5()
                            .children(chat.thread_messages.iter().map({
                                let origin = self.site_origin();
                                let weak_row = weak_view.clone();
                                move |msg| {
                                    Self::render_chat_message_row(
                                        msg,
                                        false,
                                        true,
                                        origin,
                                        palette,
                                        weak_row.clone(),
                                    )
                                }
                            }))
                            .into_any_element()
                    }),
            )
            .vertical_scrollbar(&self.chat_thread_scroll)
            .child(
                v_flex()
                    .id("chat-thread-composer-dropzone")
                    .p_3()
                    .gap_1p5()
                    .bg(palette.surface1)
                    .border_t_1()
                    .border_color(palette.border)
                    .on_drop::<ExternalPaths>({
                        let weak_drop = weak_view.clone();
                        move |paths, _window, app| {
                            let _ = weak_drop.update(app, |view, cx| {
                                view.handle_chat_drop_paths(true, paths, cx);
                            });
                        }
                    })
                    .when(
                        !chat.thread_pending_uploads.is_empty() || chat.thread_uploading_count > 0,
                        |col| {
                            col.child(Self::render_chat_pending_uploads_row(
                                true,
                                &chat.thread_pending_uploads,
                                chat.thread_uploading_count,
                                palette,
                                weak_view.clone(),
                            ))
                        },
                    )
                    .child(
                        h_flex()
                            .items_end()
                            .gap_1p5()
                            .child(
                                Button::new("chat-thread-upload-btn")
                                    .ghost()
                                    .small()
                                    .disabled(chat.active_thread_id.is_none())
                                    .icon(LucideIcon::Image)
                                    .tooltip("上传图片到串回复")
                                    .on_click(cx.listener(|view, _, window, cx| {
                                        view.pick_and_upload_chat_images(true, window, cx);
                                    })),
                            )
                            .child(
                                div().flex_1().min_w_0().child(
                                    Textarea::new(&self.chat_thread_input).on_paste({
                                        let weak_paste = weak_view.clone();
                                        move |item, window, app| {
                                            weak_paste
                                                .update(app, |view, cx| {
                                                    view.handle_chat_paste(true, item, window, cx)
                                                })
                                                .unwrap_or(false)
                                        }
                                    }),
                                ),
                            )
                            .child(
                                Button::new("chat-thread-send-btn")
                                    .primary()
                                    .small()
                                    .disabled(
                                        chat.thread_sending
                                            || chat.thread_uploading_count > 0
                                            || chat.active_thread_id.is_none(),
                                    )
                                    .label(if chat.thread_sending { "..." } else { "回复" })
                                    .on_click(cx.listener(|view, _, window, cx| {
                                        view.send_chat_thread_message(window, cx);
                                    })),
                            ),
                    ),
            )
            .into_any_element()
    }

    fn render_chat_pending_uploads_row(
        is_thread: bool,
        uploads: &[(u64, String, Option<String>)],
        uploading_count: usize,
        palette: &ClaudePalette,
        weak_view: WeakEntity<Self>,
    ) -> AnyElement {
        h_flex()
            .flex_wrap()
            .gap_1p5()
            .items_center()
            .when(uploading_count > 0, |row| {
                row.child(
                    h_flex()
                        .px_2()
                        .py(px(2.))
                        .gap_1()
                        .items_center()
                        .rounded(px(6.))
                        .bg(palette.accent_soft)
                        .text_size(px(11.5))
                        .text_color(palette.accent)
                        .child(crate::views::components::render_loading_spinner(
                            if is_thread {
                                "chat-thread-upload-loading"
                            } else {
                                "chat-main-upload-loading"
                            },
                            px(12.),
                            Some(palette.accent),
                        ))
                        .child(format!("正在上传 {uploading_count} 个文件...")),
                )
            })
            .children(uploads.iter().map(|(uid, name, _url)| {
                let id_remove = *uid;
                let weak_rm = weak_view.clone();
                let chip_ns = if is_thread {
                    "chat-thread-upload-rm"
                } else {
                    "chat-main-upload-rm"
                };
                h_flex()
                    .px_2()
                    .py(px(2.))
                    .gap_1()
                    .items_center()
                    .rounded(px(6.))
                    .bg(palette.surface2)
                    .border_1()
                    .border_color(palette.border)
                    .text_size(px(11.5))
                    .text_color(palette.text_primary)
                    .child(Icon::new(LucideIcon::Image).size(px(12.)))
                    .child(name.clone())
                    .child(
                        div()
                            .id((chip_ns, id_remove as usize))
                            .cursor_pointer()
                            .text_color(palette.text_muted)
                            .hover(|s| s.text_color(palette.error))
                            .on_click(move |_, _, cx| {
                                let _ = weak_rm.update(cx, |view, cx| {
                                    view.remove_chat_pending_upload(is_thread, id_remove, cx);
                                });
                            })
                            .child(Icon::new(IconName::Close).size(px(11.))),
                    )
            }))
            .into_any_element()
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
                                        .text_color(palette.on_accent)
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
        allow_thread: bool,
        is_inside_thread: bool,
        site_origin: &str,
        palette: &ClaudePalette,
        weak_view: WeakEntity<Self>,
    ) -> impl IntoElement {
        let mid = msg.id;
        let weak_react_quick = weak_view.clone();
        let weak_reply = weak_view.clone();
        let weak_thread_btn = weak_view.clone();
        let weak_thread_pill = weak_view.clone();
        let weak_lightbox = weak_view.clone();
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
        let row_ns = if is_inside_thread {
            "chat-tmsg-row"
        } else {
            "chat-msg-row"
        };
        let react_ns = if is_inside_thread {
            "chat-tmsg-quick-react"
        } else {
            "chat-msg-quick-react"
        };
        let pill_ns = if is_inside_thread {
            "chat-tmsg-reaction-pill"
        } else {
            "chat-msg-reaction-pill"
        };
        let msg_for_thread = msg.clone();
        let msg_for_thread_pill = msg.clone();

        let image_uploads: Vec<PostImage> = msg
            .uploads
            .iter()
            .filter(|u| {
                !u.url.trim().is_empty()
                    && (u.width.is_some()
                        || u.height.is_some()
                        || guess_mime_and_image_flag(&u.original_filename, None).1
                        || guess_mime_and_image_flag(&u.url, None).1)
            })
            .map(|u| {
                let full_url = if u.url.starts_with('/') {
                    format!("{site_origin}{}", u.url)
                } else {
                    u.url.clone()
                };
                PostImage {
                    src: full_url.clone(),
                    full_url,
                    alt: u.original_filename.clone(),
                }
            })
            .collect();

        h_flex()
            .id((row_ns, mid as usize))
            .w_full()
            .px_2p5()
            .py_2()
            .gap_2p5()
            .rounded(px(10.))
            .items_start()
            .hover(|s| s.bg(if is_inside_thread { palette.surface1 } else { palette.background }))
            .child(render_round_avatar(
                msg.avatar_url.as_deref(),
                &display_name,
                px(if is_inside_thread { 26. } else { 30. }),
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
                                                    .id((react_ns, mid as usize * 10 + idx))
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
                                        .when(!is_inside_thread, |act| {
                                            act.child(
                                                div()
                                                    .id(("chat-msg-reply", mid as usize))
                                                    .p_1()
                                                    .rounded(px(5.))
                                                    .cursor_pointer()
                                                    .text_color(palette.text_muted)
                                                    .hover(|s| {
                                                        s.bg(palette.surface2)
                                                            .text_color(palette.accent)
                                                    })
                                                    .tooltip(build_text_tooltip("引用回复此消息"))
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
                                                    .child(
                                                        Icon::new(LucideIcon::Reply).size(px(13.)),
                                                    ),
                                            )
                                        })
                                        .when(!is_inside_thread && allow_thread, |act| {
                                            act.child(
                                                div()
                                                    .id(("chat-msg-thread-open", mid as usize))
                                                    .p_1()
                                                    .rounded(px(5.))
                                                    .cursor_pointer()
                                                    .text_color(palette.text_muted)
                                                    .hover(|s| {
                                                        s.bg(palette.surface2)
                                                            .text_color(palette.accent)
                                                    })
                                                    .tooltip(build_text_tooltip("在话题串中回复"))
                                                    .on_click(move |_, window, cx| {
                                                        let root = msg_for_thread.clone();
                                                        let _ = weak_thread_btn.update(
                                                            cx,
                                                            |view, cx| {
                                                                view.open_chat_thread(
                                                                    root, window, cx,
                                                                );
                                                            },
                                                        );
                                                    })
                                                    .child(
                                                        Icon::new(LucideIcon::MessagesSquare)
                                                            .size(px(13.)),
                                                    ),
                                            )
                                        }),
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
                    .when(!image_uploads.is_empty(), |col| {
                        let gallery = image_uploads.clone();
                        col.child(
                            h_flex()
                                .flex_wrap()
                                .gap_1p5()
                                .pt_1()
                                .children(image_uploads.iter().enumerate().map(|(img_idx, item)| {
                                    let click_imgs = gallery.clone();
                                    let weak_lb = weak_lightbox.clone();
                                    div()
                                        .id((
                                            if is_inside_thread {
                                                "chat-tmsg-img"
                                            } else {
                                                "chat-msg-img"
                                            },
                                            mid as usize * 100 + img_idx,
                                        ))
                                        .w(px(136.))
                                        .h(px(92.))
                                        .rounded(px(8.))
                                        .overflow_hidden()
                                        .cursor_pointer()
                                        .bg(palette.surface2)
                                        .border_1()
                                        .border_color(palette.border)
                                        .hover(|s| s.border_color(palette.accent))
                                        .on_click(move |_, _, cx| {
                                            let imgs = click_imgs.clone();
                                            let _ = weak_lb.update(cx, |view, cx| {
                                                view.open_lightbox(imgs, img_idx, cx);
                                            });
                                        })
                                        .child(
                                            img(item.src.clone())
                                                .size_full()
                                                .object_fit(ObjectFit::Cover),
                                        )
                                })),
                        )
                    })
                    .when(
                        !is_inside_thread && (msg.thread_reply_count > 0 || msg.thread_id.is_some()),
                        |col| {
                            let label = if msg.thread_reply_count > 0 {
                                format!("{} 条串内回复 · 查看话题串 →", msg.thread_reply_count)
                            } else {
                                "查看已开启的话题串 →".to_string()
                            };
                            col.child(
                                div()
                                    .id(("chat-msg-thread-pill", mid as usize))
                                    .px_2p5()
                                    .py(px(3.))
                                    .mt_0p5()
                                    .rounded(px(6.))
                                    .cursor_pointer()
                                    .bg(palette.accent_soft)
                                    .text_size(px(12.))
                                    .font_medium()
                                    .text_color(palette.accent)
                                    .hover(|s| s.bg(palette.accent.opacity(0.2)))
                                    .on_click(move |_, window, cx| {
                                        let root = msg_for_thread_pill.clone();
                                        let _ = weak_thread_pill.update(cx, |view, cx| {
                                            view.open_chat_thread(root, window, cx);
                                        });
                                    })
                                    .child(label),
                            )
                        },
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
                                        .id((pill_ns, mid as usize * 100 + r_idx))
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
