//! 第二梯队（Tier 2）业务交互与按需浮层模块：
//! - 个人中心辅助（群组搜索/加入/退出、徽章星标）
//! - 用户资料快速卡片（User Card + 关注 + 发私信）
//! - 书签备注与定时提醒编辑弹窗
//! - 帖子编辑历史（Revision Diff）行内/双栏对比弹窗

use gpui_kit::{
    AnyElement, Context, Entity, Focusable as _, InteractiveElement as _, IntoElement, MouseButton,
    ParentElement as _, StatefulInteractiveElement as _, Styled, Window,
    assets::IconName as LucideIcon,
    component::{
        Disableable as _, Icon, IconName, Sizable as _, StyledExt as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        input::{Input, InputEvent, InputState},
        v_flex,
    },
    div, prelude::FluentBuilder as _, px, rgba,
};
use linuxdo_core::time::format_relative_cn;
use linuxdo_discourse::{BookmarkEntry, DiscourseError, PostRevisionDetail};

use super::components::render_round_avatar;
use crate::{
    theme::ClaudePalette,
    workspace::{
        BookmarkDialogState, BookmarkReminderPreset, PostRevisionDialogState, ProfileTab,
        UserCardOverlayState, WorkspaceView, format_utc_iso_after_secs, spawn_tokio,
    },
};

/// 修订历史 Diff HTML 解析片段类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DiffRunKind {
    Unchanged,
    Added,
    Removed,
}

/// 轻量级解析 Discourse 编辑历史返回的 `inline_diff_html` / `side_by_side_html` 片段，
/// 保持明暗/纯黑主题下高可读性且避免复杂嵌套表格错位。
pub(crate) fn extract_revision_diff_runs(html: &str) -> Vec<(DiffRunKind, String)> {
    let mut runs: Vec<(DiffRunKind, String)> = Vec::new();
    let mut kind_stack: Vec<DiffRunKind> = Vec::new();
    let bytes = html.as_bytes();
    let mut i = 0usize;
    let mut cur = String::new();

    let push_seg = |runs: &mut Vec<(DiffRunKind, String)>, k: DiffRunKind, text: &mut String| {
        if text.is_empty() {
            return;
        }
        if let Some((last_k, last_t)) = runs.last_mut()
            && *last_k == k
        {
            last_t.push_str(text);
        } else {
            runs.push((k, std::mem::take(text)));
        }
        text.clear();
    };

    while i < bytes.len() {
        if bytes[i] == b'<' {
            let active_kind = kind_stack.last().copied().unwrap_or(DiffRunKind::Unchanged);
            if let Some(rel_end) = html[i..].find('>') {
                let raw_tag = html[i + 1..i + rel_end].trim();
                let lower = raw_tag.to_ascii_lowercase();
                let tag_name = lower
                    .split(|c: char| c.is_whitespace() || c == '/')
                    .next()
                    .unwrap_or("");
                let is_close = lower.starts_with('/');
                let close_name = if is_close {
                    lower[1..]
                        .split(|c: char| c.is_whitespace())
                        .next()
                        .unwrap_or("")
                } else {
                    ""
                };

                if !is_close && tag_name == "ins" {
                    push_seg(&mut runs, active_kind, &mut cur);
                    kind_stack.push(DiffRunKind::Added);
                } else if !is_close && tag_name == "del" {
                    push_seg(&mut runs, active_kind, &mut cur);
                    kind_stack.push(DiffRunKind::Removed);
                } else if is_close && (close_name == "ins" || close_name == "del") {
                    push_seg(&mut runs, active_kind, &mut cur);
                    kind_stack.pop();
                } else if (!is_close && tag_name == "br")
                    || (is_close && matches!(close_name, "p" | "div" | "li" | "tr" | "h1" | "h2" | "h3" | "blockquote" | "pre"))
                {
                    if !cur.ends_with('\n') {
                        cur.push('\n');
                    }
                } else if is_close && matches!(close_name, "td" | "th") && !cur.ends_with(' ') && !cur.ends_with('\n') {
                    cur.push_str("  ");
                }
                i += rel_end + 1;
                continue;
            }
        }

        if bytes[i] == b'&'
            && let Some(semi) = html[i..].find(';').filter(|&p| p <= 10)
        {
            let ent = &html[i + 1..i + semi];
            let decoded = match ent {
                "lt" => Some('<'),
                "gt" => Some('>'),
                "amp" => Some('&'),
                "quot" => Some('"'),
                "#39" | "apos" => Some('\''),
                "nbsp" => Some(' '),
                _ => None,
            };
            if let Some(ch) = decoded {
                cur.push(ch);
                i += semi + 1;
                continue;
            }
        }

        if let Some(ch) = html[i..].chars().next() {
            cur.push(ch);
            i += ch.len_utf8();
        } else {
            break;
        }
    }

    let final_kind = kind_stack.last().copied().unwrap_or(DiffRunKind::Unchanged);
    push_seg(&mut runs, final_kind, &mut cur);
    runs
}

pub(crate) fn collect_revision_metadata_diffs_with(
    detail: &PostRevisionDetail,
    resolve_category_name: impl Fn(Option<u32>) -> String,
) -> Vec<(&'static str, String, String)> {
    let mut items: Vec<(&'static str, String, String)> = Vec::new();
    if detail.title_before.is_some() || detail.title_after.is_some() {
        items.push((
            "标题",
            detail
                .title_before
                .as_deref()
                .unwrap_or("（无）")
                .to_string(),
            detail
                .title_after
                .as_deref()
                .unwrap_or("（无）")
                .to_string(),
        ));
    }
    if detail.category_id_before.is_some() || detail.category_id_after.is_some() {
        items.push((
            "所属板块",
            resolve_category_name(detail.category_id_before),
            resolve_category_name(detail.category_id_after),
        ));
    }
    if !detail.tags_before.is_empty() || !detail.tags_after.is_empty() {
        let before = if detail.tags_before.is_empty() {
            "（无）".to_string()
        } else {
            detail.tags_before.join(", ")
        };
        let after = if detail.tags_after.is_empty() {
            "（无）".to_string()
        } else {
            detail.tags_after.join(", ")
        };
        items.push(("话题标签", before, after));
    }
    if detail.wiki_before.is_some() || detail.wiki_after.is_some() {
        let fmt_wiki = |w: Option<bool>| match w {
            Some(true) => "Wiki 协作帖",
            Some(false) => "普通帖",
            None => "未记录",
        };
        items.push((
            "Wiki 状态",
            fmt_wiki(detail.wiki_before).to_string(),
            fmt_wiki(detail.wiki_after).to_string(),
        ));
    }
    if detail.reply_to_post_number_before.is_some() || detail.reply_to_post_number_after.is_some()
    {
        let fmt_reply = |r: Option<u32>| match r {
            Some(n) => format!("#{n} 楼"),
            None => "话题主楼（无指定楼层）".to_string(),
        };
        items.push((
            "回复目标",
            fmt_reply(detail.reply_to_post_number_before),
            fmt_reply(detail.reply_to_post_number_after),
        ));
    }
    items
}

impl WorkspaceView {
    // =========================================================================
    // 1. 个人中心辅助：群组搜索/加入/退出、徽章星标、快捷跳转私信
    // =========================================================================

    pub(crate) fn on_profile_group_search_input_event(
        &mut self,
        state: &Entity<InputState>,
        event: &InputEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let current = state.read(cx).value().trim().to_string();
        match event {
            InputEvent::PressEnter { .. } => {
                self.profile_panel.group_search_query = current;
                if self.profile_panel.active_tab == ProfileTab::Groups {
                    self.load_profile_tab_data(cx);
                }
            }
            InputEvent::Change
                if current.is_empty() && !self.profile_panel.group_search_query.is_empty() =>
            {
                self.profile_panel.group_search_query.clear();
                if self.profile_panel.active_tab == ProfileTab::Groups {
                    self.load_profile_tab_data(cx);
                }
            }
            _ => {}
        }
    }

    pub(crate) fn toggle_profile_groups_mine_filter(&mut self, cx: &mut Context<Self>) {
        if !self.profile_panel.group_filter_mine && !self.require_login("筛选我加入的群组", cx) {
            return;
        }
        self.profile_panel.group_filter_mine = !self.profile_panel.group_filter_mine;
        if self.profile_panel.active_tab == ProfileTab::Groups {
            self.load_profile_tab_data(cx);
        } else {
            cx.notify();
        }
    }

    pub(crate) fn toggle_group_membership(
        &mut self,
        group_id: u64,
        currently_member: bool,
        cx: &mut Context<Self>,
    ) {
        if !self.require_login("加入或退出群组", cx) {
            return;
        }
        if self.profile_panel.group_action_in_flight.contains(&group_id) {
            return;
        }
        let op_id = self.profile_panel.next_write_op_id();
        self.profile_panel.group_action_in_flight.insert(group_id);
        self.profile_panel.group_op_ids.insert(group_id, op_id);
        cx.notify();

        let (scope, client) = self.snapshot_ui_write_scope();
        let op_epoch = self.profile_panel.write_epoch;
        let op_target = self.profile_panel.target_username.clone();
        let tokio_rt = self.tokio_rt.clone();
        cx.spawn(async move |this, cx| {
            let res: Result<(), DiscourseError> = spawn_tokio(&tokio_rt, async move {
                if currently_member {
                    client.leave_group(group_id).await
                } else {
                    client.join_group(group_id).await
                }
            })
            .await
            .unwrap_or_else(|e| Err(DiscourseError::Network(e.to_string())));

            let _ = this.update(cx, |view, cx| {
                let is_parked = view.account_switch_in_flight
                    && view.active_site == scope.site
                    && view.parked_switch_state.as_ref().is_some_and(|p| {
                        p.prev_identity == scope.identity
                            && p.parked_profile_writes.as_ref().is_some_and(|pw| {
                                pw.parked_write_epoch == op_epoch
                                    && pw.group_op_ids.get(&group_id).copied() == Some(op_id)
                                    && pw.group_action_in_flight.contains(&group_id)
                            })
                    });
                if is_parked {
                    if let Some(ref mut parked) = view.parked_switch_state
                        && let Some(ref mut pw) = parked.parked_profile_writes
                    {
                        pw.group_op_ids.remove(&group_id);
                        pw.group_action_in_flight.remove(&group_id);
                        match res {
                            Ok(()) => {
                                pw.settled_group_results.push((group_id, op_id, !currently_member));
                                parked.settled_notices.push(
                                    if currently_member {
                                        "已退出该群组".to_string()
                                    } else {
                                        "已加入该群组".to_string()
                                    },
                                );
                            }
                            Err(err) => {
                                parked.settled_notices.push(format!("群组操作失败: {err}"));
                            }
                        }
                    }
                    return;
                }
                let matches_op = view.ui_write_identity_matches(scope)
                    && view.profile_panel.write_epoch == op_epoch
                    && view.profile_panel.target_username.eq_ignore_ascii_case(&op_target)
                    && view.profile_panel.group_op_ids.get(&group_id).copied() == Some(op_id)
                    && view.profile_panel.group_action_in_flight.contains(&group_id);
                if !matches_op {
                    return;
                }
                view.profile_panel.group_op_ids.remove(&group_id);
                view.profile_panel.group_action_in_flight.remove(&group_id);
                match res {
                    Ok(()) => {
                        if let Some(grp) = view
                            .profile_panel
                            .groups
                            .iter_mut()
                            .find(|g| g.id == group_id)
                        {
                            grp.is_member = !currently_member;
                            if currently_member {
                                grp.user_count = grp.user_count.saturating_sub(1);
                            } else {
                                grp.user_count = grp.user_count.saturating_add(1);
                            }
                        }
                        view.show_notice(
                            if currently_member {
                                "已退出该群组"
                            } else {
                                "已加入该群组"
                            },
                            cx,
                        );
                    }
                    Err(err) => view.handle_discourse_error(&err, cx),
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn toggle_badge_favorite(
        &mut self,
        user_badge_id: u64,
        cx: &mut Context<Self>,
    ) {
        if !self.require_login("收藏或取消收藏徽章展示", cx) {
            return;
        }
        let Some(pos) = self
            .profile_panel
            .badges
            .iter()
            .position(|b| b.user_badge_id == user_badge_id)
        else {
            return;
        };
        if !self.profile_panel.badges[pos].can_favorite {
            self.show_notice("当前徽章不支持切换星标展示", cx);
            return;
        }
        let prev_fav = self.profile_panel.badges[pos].is_favorite;
        let op_id = self.profile_panel.next_write_op_id();
        self.profile_panel.badge_op_ids.insert(user_badge_id, op_id);
        self.profile_panel.badges[pos].is_favorite = !prev_fav;
        cx.notify();

        let (scope, client) = self.snapshot_ui_write_scope();
        let op_epoch = self.profile_panel.write_epoch;
        let tokio_rt = self.tokio_rt.clone();
        cx.spawn(async move |this, cx| {
            let res = spawn_tokio(&tokio_rt, async move {
                client.toggle_favorite_user_badge(user_badge_id).await
            })
            .await
            .unwrap_or_else(|e| Err(DiscourseError::Network(e.to_string())));

            let _ = this.update(cx, |view, cx| {
                let is_parked = view.account_switch_in_flight
                    && view.active_site == scope.site
                    && view.parked_switch_state.as_ref().is_some_and(|p| {
                        p.prev_identity == scope.identity
                            && p.parked_profile_writes
                                .as_ref()
                                .is_some_and(|pw| pw.parked_write_epoch == op_epoch)
                    });
                if is_parked {
                    if let Some(ref mut parked) = view.parked_switch_state
                        && let Some(ref mut pw) = parked.parked_profile_writes
                    {
                        match res {
                            Ok(()) => {
                                parked.settled_notices.push(
                                    if !prev_fav {
                                        "已将徽章设为资料卡片展示星标".to_string()
                                    } else {
                                        "已取消徽章星标展示".to_string()
                                    },
                                );
                            }
                            Err(err) => {
                                pw.settled_badge_toggles
                                    .push((user_badge_id, op_id, prev_fav));
                                parked.settled_notices.push(format!("徽章操作失败: {err}"));
                            }
                        }
                    }
                    return;
                }
                let matches_op = view.profile_panel.write_epoch == op_epoch
                    && view.profile_panel.badge_op_ids.get(&user_badge_id).copied() == Some(op_id);
                if matches_op {
                    view.profile_panel.badge_op_ids.remove(&user_badge_id);
                }
                if !view.ui_write_identity_matches(scope) || !matches_op {
                    return;
                }
                match res {
                    Ok(()) => {
                        view.show_notice(
                            if !prev_fav {
                                "已将徽章设为资料卡片展示星标"
                            } else {
                                "已取消徽章星标展示"
                            },
                            cx,
                        );
                    }
                    Err(err) => {
                        if let Some(b) = view
                            .profile_panel
                            .badges
                            .iter_mut()
                            .find(|b| b.user_badge_id == user_badge_id)
                        {
                            b.is_favorite = prev_fav;
                        }
                        view.handle_discourse_error(&err, cx);
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }

    // =========================================================================
    // 2. 用户资料快速卡片（User Card Modal）
    // =========================================================================

    pub(crate) fn open_user_card(
        &mut self,
        username: String,
        topic_id: Option<u64>,
        cx: &mut Context<Self>,
    ) {
        let uname = username.trim().trim_start_matches('@').to_string();
        if uname.is_empty() {
            return;
        }
        let cached = self.get_cached_user_card(&uname.to_ascii_lowercase());
        self.user_card_req_seq = self.user_card_req_seq.wrapping_add(1).max(1);
        let req_gen = self.user_card_req_seq;

        self.user_card_overlay = Some(UserCardOverlayState {
            username: uname.clone(),
            loading: cached.is_none(),
            error: None,
            card: cached.clone(),
            follow_in_flight: false,
            req_gen,
        });
        cx.notify();

        let (scope, client) = self.snapshot_ui_read_scope();
        let tokio_rt = self.tokio_rt.clone();
        cx.spawn(async move |this, cx| {
            let res = spawn_tokio(&tokio_rt, async move {
                client.fetch_user_card(&uname, topic_id).await
            })
            .await
            .unwrap_or_else(|e| Err(DiscourseError::Network(e.to_string())));

            let _ = this.update(cx, |view, cx| {
                if !view.ui_read_identity_matches(scope) {
                    return;
                }
                if let Ok(ref info) = res {
                    view.insert_cached_user_card(info.clone());
                }
                let Some(card_state) = view.user_card_overlay.as_mut() else {
                    return;
                };
                if card_state.req_gen != req_gen {
                    return;
                }
                card_state.loading = false;
                match res {
                    Ok(info) => {
                        card_state.card = Some(info);
                    }
                    Err(err) => {
                        if card_state.card.is_none() {
                            card_state.error = Some(err.to_string());
                        }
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

    pub(crate) fn close_user_card(&mut self, cx: &mut Context<Self>) {
        if self.user_card_overlay.take().is_some() {
            cx.notify();
        }
    }

    pub(crate) fn toggle_follow_user_card(&mut self, cx: &mut Context<Self>) {
        if !self.require_login("关注或取消关注用户", cx) {
            return;
        }
        let Some(state) = self.user_card_overlay.as_mut() else {
            return;
        };
        if state.follow_in_flight {
            return;
        }
        let Some(card) = state.card.as_ref() else {
            return;
        };
        let uname = card.username.clone();
        let was_followed = card.is_followed;
        let req_gen = state.req_gen;
        state.follow_in_flight = true;
        cx.notify();

        let (scope, client) = self.snapshot_ui_write_scope();
        let tokio_rt = self.tokio_rt.clone();
        cx.spawn(async move |this, cx| {
            let res = spawn_tokio(&tokio_rt, async move {
                if was_followed {
                    client.unfollow_user(&uname).await
                } else {
                    client.follow_user(&uname).await
                }
            })
            .await
            .unwrap_or_else(|e| Err(DiscourseError::Network(e.to_string())));

            let _ = this.update(cx, |view, cx| {
                if !view.ui_write_identity_matches(scope) {
                    return;
                }
                let Some(state) = view.user_card_overlay.as_mut() else {
                    return;
                };
                if state.req_gen != req_gen {
                    return;
                }
                state.follow_in_flight = false;
                match res {
                    Ok(()) => {
                        if let Some(c) = state.card.as_mut() {
                            c.is_followed = !was_followed;
                        }
                        view.show_notice(
                            if was_followed {
                                "已取消关注该坛友"
                            } else {
                                "已关注该坛友"
                            },
                            cx,
                        );
                    }
                    Err(err) => view.handle_discourse_error(&err, cx),
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn open_pm_from_user_card(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(uname) = self
            .user_card_overlay
            .as_ref()
            .map(|s| s.username.clone())
            .filter(|s| !s.is_empty())
        else {
            return;
        };
        if !self.require_login("发送站内私信", cx) {
            return;
        }
        self.user_card_overlay = None;
        self.open_private_message_composer(vec![uname], None, None, window, cx);
        cx.notify();
    }

    pub(crate) fn render_user_card_overlay(
        &self,
        palette: &ClaudePalette,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let state = self.user_card_overlay.as_ref()?;
        let card = state.card.as_ref();
        let display_name = card
            .and_then(|c| c.name.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| state.username.clone());
        let avatar_url = card.and_then(|c| c.avatar_url.clone());
        let is_self = self
            .current_user
            .as_ref()
            .is_some_and(|u| u.username.eq_ignore_ascii_case(&state.username));
        let target_uname = state.username.clone();

        Some(
            div()
                .id("user-card-modal-backdrop")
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
                        view.close_user_card(cx);
                    }),
                )
                .child(
                    v_flex()
                        .id("user-card-modal-card")
                        .w(px(460.))
                        .max_w_full()
                        .p_5()
                        .gap_3p5()
                        .rounded(px(14.))
                        .bg(palette.surface1)
                        .border_1()
                        .border_color(palette.border_strong)
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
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
                                            avatar_url.as_deref(),
                                            &display_name,
                                            px(56.),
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
                                                                .text_size(px(16.5))
                                                                .font_bold()
                                                                .text_color(palette.text_primary)
                                                                .child(display_name),
                                                        )
                                                        .when_some(card.map(|c| c.trust_level), |row, tl| {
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
                                                        }),
                                                )
                                                .child(
                                                    div()
                                                        .text_size(px(12.5))
                                                        .text_color(palette.text_muted)
                                                        .child(format!("@{}", state.username)),
                                                )
                                                .when_some(
                                                    card.and_then(|c| c.title.as_ref()),
                                                    |col, title| {
                                                        col.child(
                                                            div()
                                                                .text_size(px(12.))
                                                                .text_color(palette.accent)
                                                                .child(title.clone()),
                                                        )
                                                    },
                                                ),
                                        ),
                                )
                                .child(
                                    Button::new("user-card-close-btn")
                                        .ghost()
                                        .small()
                                        .icon(IconName::Close)
                                        .tooltip("关闭用户资料卡片")
                                        .on_click(cx.listener(|view, _, _, cx| {
                                            view.close_user_card(cx);
                                        })),
                                ),
                        )
                        .child(if state.loading {
                            h_flex()
                                .py_6()
                                .items_center()
                                .justify_center()
                                .gap_2()
                                .text_size(px(13.))
                                .text_color(palette.text_muted)
                                .child(crate::views::components::render_loading_spinner(
                                    "user-card-modal-loading",
                                    px(16.),
                                    Some(palette.text_muted),
                                ))
                                .child("正在加载用户信息...")
                                .into_any_element()
                        } else if let Some(err) = &state.error {
                            div()
                                .p_3()
                                .rounded(px(8.))
                                .bg(palette.error.opacity(0.1))
                                .text_size(px(12.5))
                                .text_color(palette.error)
                                .child(format!("读取用户资料失败：{err}"))
                                .into_any_element()
                        } else if let Some(info) = card {
                            let read_hours = info.time_read / 3600;
                            let read_mins = (info.time_read % 3600) / 60;
                            let read_text = if read_hours > 0 {
                                format!("{read_hours} 小时")
                            } else {
                                format!("{read_mins} 分钟")
                            };
                            v_flex()
                                .gap_2p5()
                                .when_some(info.bio_excerpt.as_ref(), |col, bio| {
                                    col.child(
                                        div()
                                            .p_2p5()
                                            .rounded(px(8.))
                                            .bg(palette.background)
                                            .border_1()
                                            .border_color(palette.border.opacity(0.65))
                                            .text_size(px(13.))
                                            .text_color(palette.text_secondary)
                                            .child(bio.clone()),
                                    )
                                })
                                .child(
                                    h_flex()
                                        .gap_2()
                                        .flex_wrap()
                                        .child(Self::render_user_card_stat(
                                            "徽章",
                                            format!("{} 枚", info.badge_count),
                                            palette,
                                        ))
                                        .child(Self::render_user_card_stat(
                                            "阅读时长",
                                            read_text,
                                            palette,
                                        ))
                                        .when_some(info.topic_post_count, |row, cnt| {
                                            row.child(Self::render_user_card_stat(
                                                "本帖发言",
                                                format!("{cnt} 层"),
                                                palette,
                                            ))
                                        })
                                        .when_some(info.last_seen_at.as_deref(), |row, seen| {
                                            row.child(Self::render_user_card_stat(
                                                "最近在线",
                                                format_relative_cn(seen),
                                                palette,
                                            ))
                                        }),
                                )
                                .when(
                                    info.location.is_some() || info.website_name.is_some(),
                                    |col| {
                                        let mut parts = Vec::new();
                                        if let Some(loc) = info.location.as_deref() {
                                            parts.push(format!("位置：{loc}"));
                                        }
                                        if let Some(site) = info.website_name.as_deref() {
                                            parts.push(format!("主页：{site}"));
                                        }
                                        col.child(
                                            div()
                                                .text_size(px(12.))
                                                .text_color(palette.text_muted)
                                                .child(parts.join(" · ")),
                                        )
                                    },
                                )
                                .into_any_element()
                        } else {
                            div().into_any_element()
                        })
                        .child(
                            h_flex()
                                .pt_1()
                                .items_center()
                                .justify_between()
                                .gap_2()
                                .child(
                                    Button::new("user-card-open-profile-btn")
                                        .ghost()
                                        .small()
                                        .icon(LucideIcon::User)
                                        .label("查看完整主页")
                                        .tooltip("在新标签页中展开完整用户资料")
                                        .on_click(cx.listener(move |view, _, _, cx| {
                                            let uname = target_uname.clone();
                                            view.user_card_overlay = None;
                                            view.open_profile_panel(Some(uname), cx);
                                        })),
                                )
                                .child(
                                    h_flex()
                                        .items_center()
                                        .gap_2()
                                        .when(
                                            !is_self && card.is_some_and(|c| c.can_follow),
                                            |row| {
                                                let followed =
                                                    card.is_some_and(|c| c.is_followed);
                                                row.child(
                                                    Button::new("user-card-follow-btn")
                                                        .ghost()
                                                        .small()
                                                        .disabled(state.follow_in_flight)
                                                        .icon(if followed {
                                                            IconName::Check
                                                        } else {
                                                            IconName::Plus
                                                        })
                                                        .label(if followed {
                                                            "已关注"
                                                        } else {
                                                            "关注"
                                                        })
                                                        .tooltip("关注或取消关注该坛友")
                                                        .on_click(cx.listener(|view, _, _, cx| {
                                                            view.toggle_follow_user_card(cx);
                                                        })),
                                                )
                                            },
                                        )
                                        .when(
                                            !is_self && card.is_some_and(|c| c.can_send_pm),
                                            |row| {
                                                row.child(
                                                    Button::new("user-card-pm-btn")
                                                        .primary()
                                                        .small()
                                                        .icon(LucideIcon::MessageSquare)
                                                        .label("发私信")
                                                        .tooltip("直接向该坛友发送站内私信")
                                                        .on_click(cx.listener(|view, _, window, cx| {
                                                            view.open_pm_from_user_card(window, cx);
                                                        })),
                                                )
                                            },
                                        ),
                                ),
                        ),
                )
                .into_any_element(),
        )
    }

    fn render_user_card_stat(
        label: &'static str,
        value: String,
        palette: &ClaudePalette,
    ) -> AnyElement {
        v_flex()
            .flex_1()
            .min_w(px(96.))
            .px_2p5()
            .py_1p5()
            .rounded(px(8.))
            .bg(palette.background)
            .border_1()
            .border_color(palette.border.opacity(0.65))
            .gap(px(2.))
            .child(
                div()
                    .text_size(px(11.))
                    .text_color(palette.text_muted)
                    .child(label),
            )
            .child(
                div()
                    .text_size(px(13.))
                    .font_semibold()
                    .text_color(palette.text_primary)
                    .child(value),
            )
            .into_any_element()
    }

    // =========================================================================
    // 3. 书签备注与定时提醒弹窗
    // =========================================================================

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn open_bookmark_dialog(
        &mut self,
        bookmarkable_type: &'static str,
        bookmarkable_id: u64,
        topic_id: Option<u64>,
        existing_bookmark_id: Option<u64>,
        initial_name: Option<String>,
        initial_reminder_at: Option<String>,
        target_label: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.require_login("管理书签备注与提醒", cx) {
            return;
        }
        let note_text = initial_name.unwrap_or_default();
        self.bookmark_note_input
            .update(cx, |s, cx| s.set_value(note_text, window, cx));
        if let Some(comp) = self.composer.as_mut() {
            comp.category_picker_open = false;
            comp.tag_picker_open = false;
            comp.emoji_picker_open = false;
        }
        self.bookmark_dialog = Some(BookmarkDialogState {
            bookmarkable_type,
            bookmarkable_id,
            topic_id,
            existing_bookmark_id,
            target_label,
            reminder_preset: BookmarkReminderPreset::KeepOrNone,
            current_reminder_at: initial_reminder_at,
            submitting: false,
        });
        let focus = self.bookmark_note_input.read(cx).focus_handle(cx);
        focus.focus(window, cx);
        cx.notify();
    }

    pub(crate) fn open_bookmark_dialog_from_entry(
        &mut self,
        entry: &BookmarkEntry,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let bm_type: &'static str = if entry.bookmarkable_type.eq_ignore_ascii_case("Topic") {
            "Topic"
        } else {
            "Post"
        };
        let topic_id = entry
            .topic_id
            .or_else(|| (bm_type == "Topic").then_some(entry.bookmarkable_id));
        let label = match entry.post_number {
            Some(pno) => format!("{} (#{} 楼)", entry.title, pno),
            None => entry.title.clone(),
        };
        self.open_bookmark_dialog(
            bm_type,
            entry.bookmarkable_id,
            topic_id,
            Some(entry.id),
            entry.name.clone(),
            entry.reminder_at.clone(),
            label,
            window,
            cx,
        );
    }

    pub(crate) fn close_bookmark_dialog(&mut self, cx: &mut Context<Self>) {
        if self.bookmark_dialog.take().is_some() {
            cx.notify();
        }
    }

    pub(crate) fn set_bookmark_reminder_preset(
        &mut self,
        preset: BookmarkReminderPreset,
        cx: &mut Context<Self>,
    ) {
        if let Some(dialog) = self.bookmark_dialog.as_mut() {
            dialog.reminder_preset = preset;
            cx.notify();
        }
    }

    pub(crate) fn submit_bookmark_dialog(
        &mut self,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.require_login("保存书签备注", cx) {
            return;
        }
        let Some(dialog) = self.bookmark_dialog.as_mut() else {
            return;
        };
        if dialog.submitting {
            return;
        }
        let bm_type = dialog.bookmarkable_type;
        let bm_target_id = dialog.bookmarkable_id;
        let dialog_topic_id = dialog.topic_id;
        let existing_id = dialog.existing_bookmark_id;
        let (reminder_at, clear_reminder) = match dialog.reminder_preset {
            BookmarkReminderPreset::KeepOrNone => (dialog.current_reminder_at.clone(), false),
            BookmarkReminderPreset::Clear => (None, true),
            BookmarkReminderPreset::InHours(hours) => {
                (Some(format_utc_iso_after_secs(i64::from(hours) * 3600)), false)
            }
        };
        let note_raw = self.bookmark_note_input.read(cx).value().trim().to_string();
        let note_opt = (!note_raw.is_empty()).then_some(note_raw);

        dialog.submitting = true;
        self.in_flight_bookmark_writes = self.in_flight_bookmark_writes.saturating_add(1);
        cx.notify();

        let (scope, client) = self.snapshot_ui_write_scope();
        let tokio_rt = self.tokio_rt.clone();
        let note_send = note_opt.clone();
        let reminder_send = reminder_at.clone();
        cx.spawn(async move |this, cx| {
            let res: Result<u64, DiscourseError> = spawn_tokio(&tokio_rt, async move {
                if let Some(bm_id) = existing_id {
                    client
                        .update_bookmark(
                            bm_id,
                            note_send.as_deref(),
                            reminder_send.as_deref(),
                            clear_reminder,
                        )
                        .await?;
                    Ok(bm_id)
                } else {
                    client
                        .bookmark_target_with_options(
                            bm_type,
                            bm_target_id,
                            note_send.as_deref(),
                            reminder_send.as_deref(),
                        )
                        .await
                }
            })
            .await
            .unwrap_or_else(|e| Err(DiscourseError::Network(e.to_string())));

            let _ = this.update(cx, |view, cx| {
                view.in_flight_bookmark_writes = view.in_flight_bookmark_writes.saturating_sub(1);
                if !view.ui_write_identity_matches(scope) {
                    return;
                }
                match res {
                    Ok(saved_id) => {
                        view.bump_bookmarks_data_version();
                        let bm_ver = view.bookmarks_data_version;
                        if view.bookmark_dialog.as_ref().is_some_and(|d| {
                            d.bookmarkable_type == bm_type && d.bookmarkable_id == bm_target_id
                        }) {
                            view.bookmark_dialog = None;
                        }
                        if bm_type == "Topic" {
                            let tid = dialog_topic_id.unwrap_or(bm_target_id);
                            view.record_confirmed_topic_bookmark_override(
                                scope.identity,
                                tid,
                                bm_ver,
                                true,
                                Some(saved_id),
                            );
                            view.apply_bookmark_mutation_by_identity(scope, Some(tid), |active| {
                                active.data.bookmarked = true;
                                active.data.bookmark_id = Some(saved_id);
                            });
                        } else if bm_type == "Post" {
                            if let Some(tid) = dialog_topic_id {
                                view.record_confirmed_post_bookmark_override(
                                    scope.identity,
                                    tid,
                                    bm_target_id,
                                    bm_ver,
                                    true,
                                    Some(saved_id),
                                );
                            }
                            view.apply_bookmark_mutation_by_identity(
                                scope,
                                dialog_topic_id,
                                |active| {
                                    active.bump_post_bookmark_version(bm_target_id);
                                    active.update_post_in_place(bm_target_id, |p| {
                                        p.bookmarked = true;
                                        p.bookmark_id = Some(saved_id);
                                    });
                                },
                            );
                        }
                        let is_self_profile = view.is_profile_target_self();
                        let profile_hit = if is_self_profile {
                            if let Some(entry) = view
                                .profile_panel
                                .bookmarks
                                .iter_mut()
                                .find(|b| b.id == saved_id)
                            {
                                entry.name = note_opt.clone();
                                entry.reminder_at = if clear_reminder {
                                    None
                                } else {
                                    reminder_at.clone()
                                };
                                true
                            } else {
                                false
                            }
                        } else {
                            false
                        };
                        let panel_hit = if let Some(entry) = view
                            .bookmarks_panel
                            .items
                            .iter_mut()
                            .find(|b| b.id == saved_id)
                        {
                            entry.name = note_opt;
                            entry.reminder_at = if clear_reminder { None } else { reminder_at };
                            true
                        } else {
                            false
                        };
                        if !panel_hit || (is_self_profile && !profile_hit) {
                            view.invalidate_and_refresh_bookmarks_lists_after_write(cx);
                        }
                        view.show_notice("书签备注与提醒已保存", cx);
                        cx.notify();
                    }
                    Err(err) => {
                        if let Some(d) = view.bookmark_dialog.as_mut()
                            && d.bookmarkable_type == bm_type
                            && d.bookmarkable_id == bm_target_id
                        {
                            d.submitting = false;
                        }
                        view.handle_discourse_error(&err, cx);
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }

    pub(crate) fn delete_bookmark_from_dialog(&mut self, cx: &mut Context<Self>) {
        if !self.require_login("移除书签", cx) {
            return;
        }
        let Some(dialog) = self.bookmark_dialog.as_mut() else {
            return;
        };
        if dialog.submitting {
            return;
        }
        let Some(bm_id) = dialog.existing_bookmark_id else {
            return;
        };
        let bm_type = dialog.bookmarkable_type;
        let bm_target_id = dialog.bookmarkable_id;
        let dialog_topic_id = dialog.topic_id;
        dialog.submitting = true;
        self.in_flight_bookmark_writes = self.in_flight_bookmark_writes.saturating_add(1);
        cx.notify();

        let (scope, client) = self.snapshot_ui_write_scope();
        let tokio_rt = self.tokio_rt.clone();
        cx.spawn(async move |this, cx| {
            let res = spawn_tokio(&tokio_rt, async move { client.delete_bookmark(bm_id).await })
                .await
                .unwrap_or_else(|e| Err(DiscourseError::Network(e.to_string())));

            let _ = this.update(cx, |view, cx| {
                view.in_flight_bookmark_writes = view.in_flight_bookmark_writes.saturating_sub(1);
                if !view.ui_write_identity_matches(scope) {
                    return;
                }
                match res {
                    Ok(()) => {
                        view.bump_bookmarks_data_version();
                        let bm_ver = view.bookmarks_data_version;
                        view.record_confirmed_deleted_bookmark_id(scope.identity, bm_id, bm_ver);
                        if view.bookmark_dialog.as_ref().is_some_and(|d| {
                            d.bookmarkable_type == bm_type && d.bookmarkable_id == bm_target_id
                        }) {
                            view.bookmark_dialog = None;
                        }
                        if bm_type == "Topic" {
                            let tid = dialog_topic_id.unwrap_or(bm_target_id);
                            view.record_confirmed_topic_bookmark_override(
                                scope.identity,
                                tid,
                                bm_ver,
                                false,
                                None,
                            );
                            view.apply_bookmark_mutation_by_identity(scope, Some(tid), |active| {
                                active.data.bookmarked = false;
                                active.data.bookmark_id = None;
                            });
                        } else if bm_type == "Post" {
                            if let Some(tid) = dialog_topic_id {
                                view.record_confirmed_post_bookmark_override(
                                    scope.identity,
                                    tid,
                                    bm_target_id,
                                    bm_ver,
                                    false,
                                    None,
                                );
                            }
                            view.apply_bookmark_mutation_by_identity(
                                scope,
                                dialog_topic_id,
                                |active| {
                                    active.bump_post_bookmark_version(bm_target_id);
                                    active.update_post_in_place(bm_target_id, |p| {
                                        p.bookmarked = false;
                                        p.bookmark_id = None;
                                    });
                                },
                            );
                        }
                        view.profile_panel.bookmarks.retain(|b| b.id != bm_id);
                        view.bookmarks_panel.items.retain(|b| b.id != bm_id);
                        view.show_notice("已移除该书签", cx);
                        cx.notify();
                    }
                    Err(err) => {
                        if let Some(d) = view.bookmark_dialog.as_mut()
                            && d.bookmarkable_type == bm_type
                            && d.bookmarkable_id == bm_target_id
                        {
                            d.submitting = false;
                        }
                        view.handle_discourse_error(&err, cx);
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }

    pub(crate) fn render_bookmark_dialog_overlay(
        &self,
        palette: &ClaudePalette,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let dialog = self.bookmark_dialog.as_ref()?;
        let presets: [(BookmarkReminderPreset, &'static str); 6] = [
            (BookmarkReminderPreset::KeepOrNone, "保持 / 无提醒"),
            (BookmarkReminderPreset::InHours(2), "2 小时后"),
            (BookmarkReminderPreset::InHours(24), "明天 (+24h)"),
            (BookmarkReminderPreset::InHours(72), "3 天后"),
            (BookmarkReminderPreset::InHours(168), "下周 (+7d)"),
            (BookmarkReminderPreset::Clear, "清除提醒"),
        ];

        Some(
            div()
                .id("bookmark-dialog-backdrop")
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
                    cx.listener(|view, _, _, cx| {
                        view.close_bookmark_dialog(cx);
                    }),
                )
                .child(
                    v_flex()
                        .id("bookmark-dialog-card")
                        .w(px(460.))
                        .max_w_full()
                        .p_5()
                        .gap_3p5()
                        .rounded(px(14.))
                        .bg(palette.surface1)
                        .border_1()
                        .border_color(palette.border_strong)
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .child(
                            h_flex()
                                .items_center()
                                .justify_between()
                                .child(
                                    h_flex()
                                        .items_center()
                                        .gap_2()
                                        .child(
                                            Icon::new(LucideIcon::Bookmark)
                                                .size(px(16.))
                                                .text_color(palette.accent),
                                        )
                                        .child(
                                            div()
                                                .text_size(px(15.5))
                                                .font_bold()
                                                .text_color(palette.text_primary)
                                                .child("书签备注与定时提醒"),
                                        ),
                                )
                                .child(
                                    Button::new("bookmark-dialog-close")
                                        .ghost()
                                        .small()
                                        .icon(IconName::Close)
                                        .tooltip("关闭书签设置弹窗")
                                        .on_click(cx.listener(|view, _, _, cx| {
                                            view.close_bookmark_dialog(cx);
                                        })),
                                ),
                        )
                        .child(
                            div()
                                .px_3()
                                .py_2()
                                .rounded(px(8.))
                                .bg(palette.background)
                                .border_1()
                                .border_color(palette.border.opacity(0.65))
                                .truncate()
                                .text_size(px(12.5))
                                .text_color(palette.text_secondary)
                                .child(dialog.target_label.clone()),
                        )
                        .child(
                            v_flex()
                                .gap_1()
                                .child(
                                    div()
                                        .text_size(px(12.5))
                                        .font_medium()
                                        .text_color(palette.text_primary)
                                        .child("书签备注名"),
                                )
                                .child(Input::new(&self.bookmark_note_input)),
                        )
                        .child(
                            v_flex()
                                .gap_1p5()
                                .child(
                                    h_flex()
                                        .items_center()
                                        .justify_between()
                                        .child(
                                            div()
                                                .text_size(px(12.5))
                                                .font_medium()
                                                .text_color(palette.text_primary)
                                                .child("定时提醒时间"),
                                        )
                                        .when_some(
                                            dialog.current_reminder_at.as_deref(),
                                            |row, rem| {
                                                row.child(
                                                    div()
                                                        .text_size(px(11.5))
                                                        .text_color(palette.accent)
                                                        .child(format!(
                                                            "当前设定：{}",
                                                            format_relative_cn(rem)
                                                        )),
                                                )
                                            },
                                        ),
                                )
                                .child(
                                    h_flex()
                                        .gap_1p5()
                                        .flex_wrap()
                                        .children(presets.into_iter().enumerate().map(
                                            |(idx, (preset, label))| {
                                                let active = dialog.reminder_preset == preset;
                                                div()
                                                    .id(("bm-reminder-chip", idx))
                                                    .px_2p5()
                                                    .py(px(4.))
                                                    .rounded(px(7.))
                                                    .cursor_pointer()
                                                    .bg(if active {
                                                        palette.accent_soft
                                                    } else {
                                                        palette.background
                                                    })
                                                    .border_1()
                                                    .border_color(if active {
                                                        palette.accent
                                                    } else {
                                                        palette.border
                                                    })
                                                    .text_size(px(12.))
                                                    .text_color(if active {
                                                        palette.accent
                                                    } else {
                                                        palette.text_secondary
                                                    })
                                                    .when(active, |d| d.font_semibold())
                                                    .on_click(cx.listener(move |view, _, _, cx| {
                                                        view.set_bookmark_reminder_preset(
                                                            preset, cx,
                                                        );
                                                    }))
                                                    .child(label)
                                            },
                                        )),
                                ),
                        )
                        .child(
                            h_flex()
                                .pt_1()
                                .items_center()
                                .justify_between()
                                .child(
                                    div().when(dialog.existing_bookmark_id.is_some(), |slot| {
                                        slot.child(
                                            Button::new("bookmark-dialog-delete")
                                                .ghost()
                                                .small()
                                                .disabled(dialog.submitting)
                                                .icon(LucideIcon::Trash)
                                                .label("移除书签")
                                                .on_click(cx.listener(|view, _, _, cx| {
                                                    view.delete_bookmark_from_dialog(cx);
                                                })),
                                        )
                                    }),
                                )
                                .child(
                                    h_flex()
                                        .gap_2()
                                        .child(
                                            Button::new("bookmark-dialog-cancel")
                                                .ghost()
                                                .small()
                                                .label("取消")
                                                .on_click(cx.listener(|view, _, _, cx| {
                                                    view.close_bookmark_dialog(cx);
                                                })),
                                        )
                                        .child(
                                            Button::new("bookmark-dialog-save")
                                                .primary()
                                                .small()
                                                .disabled(dialog.submitting)
                                                .icon(IconName::Check)
                                                .label(if dialog.submitting {
                                                    "保存中..."
                                                } else {
                                                    "保存书签"
                                                })
                                                .on_click(cx.listener(|view, _, window, cx| {
                                                    view.submit_bookmark_dialog(window, cx);
                                                })),
                                        ),
                                ),
                        ),
                )
                .into_any_element(),
        )
    }

    // =========================================================================
    // 4. 帖子编辑历史（Revision Diff）弹窗
    // =========================================================================

    pub(crate) fn open_post_revision_dialog(
        &mut self,
        post_id: u64,
        post_number: u32,
        current_version: u32,
        cx: &mut Context<Self>,
    ) {
        self.post_revision_req_seq = self.post_revision_req_seq.wrapping_add(1).max(1);
        let req_gen = self.post_revision_req_seq;
        self.post_revision_dialog = Some(PostRevisionDialogState {
            post_id,
            post_number,
            current_version,
            loading: true,
            error: None,
            detail: None,
            side_by_side: false,
            req_gen,
        });
        cx.notify();
        self.load_post_revision(post_id, None, cx);
    }

    pub(crate) fn load_post_revision(
        &mut self,
        post_id: u64,
        revision: Option<u32>,
        cx: &mut Context<Self>,
    ) {
        self.post_revision_req_seq = self.post_revision_req_seq.wrapping_add(1).max(1);
        let req_gen = self.post_revision_req_seq;
        let Some(state) = self.post_revision_dialog.as_mut() else {
            return;
        };
        state.req_gen = req_gen;
        state.loading = true;
        state.error = None;
        cx.notify();

        let (scope, client) = self.snapshot_ui_read_scope();
        let tokio_rt = self.tokio_rt.clone();
        cx.spawn(async move |this, cx| {
            let res = spawn_tokio(&tokio_rt, async move {
                client.fetch_post_revision(post_id, revision).await
            })
            .await
            .unwrap_or_else(|e| Err(DiscourseError::Network(e.to_string())));

            let _ = this.update(cx, |view, cx| {
                if !view.ui_read_identity_matches(scope) {
                    return;
                }
                let Some(dialog) = view.post_revision_dialog.as_mut() else {
                    return;
                };
                if dialog.req_gen != req_gen {
                    return;
                }
                dialog.loading = false;
                match res {
                    Ok(detail) => dialog.detail = Some(detail),
                    Err(err) => {
                        dialog.error = Some(err.to_string());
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

    pub(crate) fn close_post_revision_dialog(&mut self, cx: &mut Context<Self>) {
        if self.post_revision_dialog.take().is_some() {
            cx.notify();
        }
    }

    pub(crate) fn toggle_post_revision_side_by_side(&mut self, cx: &mut Context<Self>) {
        if let Some(dialog) = self.post_revision_dialog.as_mut() {
            dialog.side_by_side = !dialog.side_by_side;
            cx.notify();
        }
    }

    pub(crate) fn render_post_revision_dialog_overlay(
        &self,
        palette: &ClaudePalette,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let dialog = self.post_revision_dialog.as_ref()?;
        let pid = dialog.post_id;

        Some(
            div()
                .id("post-revision-backdrop")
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
                    cx.listener(|view, _, _, cx| {
                        view.close_post_revision_dialog(cx);
                    }),
                )
                .child(
                    v_flex()
                        .id("post-revision-card")
                        .w(px(760.))
                        .max_w_full()
                        .max_h(px(620.))
                        .rounded(px(14.))
                        .bg(palette.surface1)
                        .border_1()
                        .border_color(palette.border_strong)
                        .overflow_hidden()
                        .on_scroll(|_, _, cx| cx.stop_propagation())
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .child(
                            h_flex()
                                .px_5()
                                .py_3p5()
                                .items_center()
                                .justify_between()
                                .gap_3()
                                .bg(palette.background)
                                .border_b_1()
                                .border_color(palette.border)
                                .child(
                                    h_flex()
                                        .items_center()
                                        .gap_2()
                                        .child(
                                            Icon::new(LucideIcon::Pencil)
                                                .size(px(16.))
                                                .text_color(palette.accent),
                                        )
                                        .child(
                                            div()
                                                .text_size(px(15.5))
                                                .font_bold()
                                                .text_color(palette.text_primary)
                                                .child(format!(
                                                    "#{} 楼编辑历史（共 {} 版）",
                                                    dialog.post_number,
                                                    dialog
                                                        .detail
                                                        .as_ref()
                                                        .map_or(dialog.current_version, |d| d.version_count)
                                                )),
                                        ),
                                )
                                .child(
                                    h_flex()
                                        .items_center()
                                        .gap_1p5()
                                        .child(
                                            Button::new("post-rev-mode-btn")
                                                .ghost()
                                                .small()
                                                .icon(LucideIcon::FileText)
                                                .label(if dialog.side_by_side {
                                                    "切换行内 Diff"
                                                } else {
                                                    "切换双栏对比"
                                                })
                                                .on_click(cx.listener(|view, _, _, cx| {
                                                    view.toggle_post_revision_side_by_side(cx);
                                                })),
                                        )
                                        .child(
                                            Button::new("post-rev-close-btn")
                                                .ghost()
                                                .small()
                                                .icon(IconName::Close)
                                                .tooltip("关闭编辑历史窗口")
                                                .on_click(cx.listener(|view, _, _, cx| {
                                                    view.close_post_revision_dialog(cx);
                                                })),
                                        ),
                                ),
                        )
                        .child(
                            div()
                                .id("post-revision-body-scroll")
                                .flex_1()
                                .min_h_0()
                                .w_full()
                                .overflow_y_scroll()
                                .p_5()
                                .child(if dialog.loading {
                                    v_flex()
                                        .py_12()
                                        .items_center()
                                        .gap_2()
                                        .text_size(px(13.))
                                        .text_color(palette.text_muted)
                                        .child(crate::views::components::render_loading_spinner(
                                            "post-revision-loading",
                                            px(16.),
                                            Some(palette.text_muted),
                                        ))
                                        .child("正在拉取版本修订对比...")
                                        .into_any_element()
                                } else if let Some(err) = &dialog.error {
                                    div()
                                        .p_3()
                                        .rounded(px(8.))
                                        .bg(palette.error.opacity(0.1))
                                        .text_size(px(13.))
                                        .text_color(palette.error)
                                        .child(format!("无法读取修订记录：{err}"))
                                        .into_any_element()
                                } else if let Some(detail) = &dialog.detail {
                                    self.render_post_revision_detail_body(
                                        detail,
                                        dialog.side_by_side,
                                        palette,
                                    )
                                } else {
                                    div().into_any_element()
                                }),
                        )
                        .when_some(dialog.detail.as_ref(), |card, d| {
                            let has_prev = d.current_revision > d.first_revision;
                            let prev_target = d
                                .previous_revision
                                .max(d.first_revision)
                                .min(d.current_revision.saturating_sub(1));
                            let next_target = d.next_revision;
                            let last_rev = d.last_revision;
                            let first_rev = d.first_revision;
                            card.child(
                                h_flex()
                                    .px_5()
                                    .py_3()
                                    .items_center()
                                    .justify_between()
                                    .bg(palette.background)
                                    .border_t_1()
                                    .border_color(palette.border)
                                    .child(
                                        h_flex()
                                            .items_center()
                                            .gap_1p5()
                                            .child(
                                                Button::new("post-rev-first")
                                                    .ghost()
                                                    .small()
                                                    .disabled(!has_prev)
                                                    .label("最初")
                                                    .on_click(cx.listener(move |view, _, _, cx| {
                                                        view.load_post_revision(
                                                            pid,
                                                            Some(first_rev),
                                                            cx,
                                                        );
                                                    })),
                                            )
                                            .child(
                                                Button::new("post-rev-prev")
                                                    .ghost()
                                                    .small()
                                                    .disabled(!has_prev)
                                                    .icon(IconName::ChevronLeft)
                                                    .label("上一版")
                                                    .on_click(cx.listener(move |view, _, _, cx| {
                                                        view.load_post_revision(
                                                            pid,
                                                            Some(prev_target),
                                                            cx,
                                                        );
                                                    })),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(12.5))
                                            .text_color(palette.text_secondary)
                                            .child(format!(
                                                "正在对比 v{} → v{}（总版本 {}）",
                                                d.previous_revision,
                                                d.current_revision,
                                                d.version_count
                                            )),
                                    )
                                    .child(
                                        h_flex()
                                            .items_center()
                                            .gap_1p5()
                                            .child(
                                                Button::new("post-rev-next")
                                                    .ghost()
                                                    .small()
                                                    .disabled(next_target.is_none())
                                                    .icon(IconName::ChevronRight)
                                                    .label("下一版")
                                                    .on_click(cx.listener(move |view, _, _, cx| {
                                                        if let Some(next_r) = next_target {
                                                            view.load_post_revision(
                                                                pid,
                                                                Some(next_r),
                                                                cx,
                                                            );
                                                        }
                                                    })),
                                            )
                                            .child(
                                                Button::new("post-rev-last")
                                                    .ghost()
                                                    .small()
                                                    .disabled(d.current_revision >= last_rev)
                                                    .label("最新")
                                                    .on_click(cx.listener(move |view, _, _, cx| {
                                                        view.load_post_revision(
                                                            pid,
                                                            Some(last_rev),
                                                            cx,
                                                        );
                                                    })),
                                            ),
                                    ),
                            )
                        }),
                )
                .into_any_element(),
        )
    }

    fn format_revision_category_name(&self, category_id: Option<u32>) -> String {
        match category_id {
            Some(cid) => self
                .category_map
                .get(&cid)
                .map(|c| format!("{} (#{cid})", c.name))
                .unwrap_or_else(|| format!("板块 #{cid}")),
            None => "无分类".to_string(),
        }
    }

    fn collect_revision_metadata_diffs(
        &self,
        detail: &PostRevisionDetail,
    ) -> Vec<(&'static str, String, String)> {
        collect_revision_metadata_diffs_with(detail, |cid| self.format_revision_category_name(cid))
    }

    fn render_post_revision_detail_body(
        &self,
        detail: &PostRevisionDetail,
        side_by_side: bool,
        palette: &ClaudePalette,
    ) -> AnyElement {
        let editor_name = detail
            .display_username
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(&detail.username);
        let acting_user = detail
            .acting_user_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let meta_diffs = self.collect_revision_metadata_diffs(detail);
        let raw_html = if side_by_side {
            detail
                .side_by_side_html
                .as_deref()
                .or(detail.inline_diff_html.as_deref())
                .unwrap_or("")
        } else {
            detail
                .inline_diff_html
                .as_deref()
                .or(detail.side_by_side_html.as_deref())
                .unwrap_or("")
        };
        let runs = extract_revision_diff_runs(raw_html);

        v_flex()
            .gap_3()
            .child(
                h_flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .flex_wrap()
                    .child(
                        h_flex()
                            .items_center()
                            .gap_2()
                            .flex_wrap()
                            .child(render_round_avatar(
                                detail.avatar_url.as_deref(),
                                editor_name,
                                px(28.),
                                palette,
                                None,
                                false,
                            ))
                            .child(
                                div()
                                    .text_size(px(13.))
                                    .font_semibold()
                                    .text_color(palette.text_primary)
                                    .child(format!("{editor_name} (@{})", detail.username)),
                            )
                            .when(!detail.created_at.is_empty(), |row| {
                                row.child(
                                    div()
                                        .text_size(px(12.))
                                        .text_color(palette.text_muted)
                                        .child(format!(
                                            "编辑于 {}",
                                            format_relative_cn(&detail.created_at)
                                        )),
                                )
                            })
                            .when_some(acting_user, |row, actor| {
                                row.child(
                                    div()
                                        .px_2()
                                        .py(px(1.5))
                                        .rounded(px(5.))
                                        .bg(palette.surface2)
                                        .text_size(px(11.5))
                                        .text_color(palette.text_secondary)
                                        .child(format!("操作人：{actor}")),
                                )
                            }),
                    )
                    .when_some(detail.edit_reason.as_ref(), |row, reason| {
                        row.child(
                            div()
                                .px_2p5()
                                .py(px(3.))
                                .rounded(px(6.))
                                .bg(palette.accent_soft)
                                .text_size(px(12.))
                                .text_color(palette.accent)
                                .child(format!("修改说明：{reason}")),
                        )
                    }),
            )
            .when(!meta_diffs.is_empty(), |col| {
                col.child(
                    v_flex()
                        .p_3()
                        .gap_1p5()
                        .rounded(px(8.))
                        .bg(palette.background)
                        .border_1()
                        .border_color(palette.border.opacity(0.65))
                        .child(
                            div()
                                .text_size(px(11.5))
                                .font_semibold()
                                .text_color(palette.text_muted)
                                .child("元数据变更 Diff"),
                        )
                        .children(meta_diffs.into_iter().map(|(label, before, after)| {
                            v_flex()
                                .gap_0p5()
                                .pt_1()
                                .border_t_1()
                                .border_color(palette.border.opacity(0.4))
                                .child(
                                    div()
                                        .text_size(px(11.5))
                                        .font_medium()
                                        .text_color(palette.text_secondary)
                                        .child(label),
                                )
                                .child(
                                    div()
                                        .text_size(px(12.))
                                        .text_color(palette.error)
                                        .child(format!("- {before}")),
                                )
                                .child(
                                    div()
                                        .text_size(px(12.))
                                        .text_color(palette.success)
                                        .child(format!("+ {after}")),
                                )
                        })),
                )
            })
            .child(if detail.diff_error {
                div()
                    .p_3()
                    .rounded(px(8.))
                    .bg(palette.error.opacity(0.1))
                    .text_size(px(13.))
                    .text_color(palette.error)
                    .child("服务端计算本次修订 Diff 时返回了异常提示，请尝试切换相邻版本")
                    .into_any_element()
            } else if runs.is_empty() {
                div()
                    .py_8()
                    .text_center()
                    .text_size(px(13.))
                    .text_color(palette.text_muted)
                    .child("当前版本仅修改元数据（或服务端未提供正文 Diff 摘要）")
                    .into_any_element()
            } else if side_by_side {
                let before_text: String = runs
                    .iter()
                    .filter(|(k, _)| *k != DiffRunKind::Added)
                    .map(|(_, t)| t.as_str())
                    .collect();
                let after_text: String = runs
                    .iter()
                    .filter(|(k, _)| *k != DiffRunKind::Removed)
                    .map(|(_, t)| t.as_str())
                    .collect();
                h_flex()
                    .w_full()
                    .gap_3()
                    .items_start()
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .p_3()
                            .gap_1p5()
                            .rounded(px(9.))
                            .bg(palette.background)
                            .border_1()
                            .border_color(palette.error.opacity(0.45))
                            .child(
                                div()
                                    .text_size(px(11.5))
                                    .font_semibold()
                                    .text_color(palette.error)
                                    .child(format!("修改前 (v{})", detail.previous_revision)),
                            )
                            .child(
                                div()
                                    .text_size(px(13.))
                                    .line_height(px(20.))
                                    .text_color(palette.text_secondary)
                                    .child(before_text),
                            ),
                    )
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .p_3()
                            .gap_1p5()
                            .rounded(px(9.))
                            .bg(palette.background)
                            .border_1()
                            .border_color(palette.success.opacity(0.45))
                            .child(
                                div()
                                    .text_size(px(11.5))
                                    .font_semibold()
                                    .text_color(palette.success)
                                    .child(format!("修改后 (v{})", detail.current_revision)),
                            )
                            .child(
                                div()
                                    .text_size(px(13.))
                                    .line_height(px(20.))
                                    .text_color(palette.text_primary)
                                    .child(after_text),
                            ),
                    )
                    .into_any_element()
            } else {
                v_flex()
                    .w_full()
                    .p_3p5()
                    .gap_1p5()
                    .rounded(px(9.))
                    .bg(palette.background)
                    .border_1()
                    .border_color(palette.border.opacity(0.65))
                    .children(runs.into_iter().filter(|(_, t)| !t.trim().is_empty()).map(
                        |(kind, text)| {
                            let (bg, fg, prefix) = match kind {
                                DiffRunKind::Added => {
                                    (palette.success.opacity(0.14), palette.success, "+ ")
                                }
                                DiffRunKind::Removed => {
                                    (palette.error.opacity(0.14), palette.error, "- ")
                                }
                                DiffRunKind::Unchanged => (
                                    rgba(0x00000000).into(),
                                    palette.text_primary,
                                    "",
                                ),
                            };
                            div()
                                .px_2()
                                .py(px(2.))
                                .rounded(px(5.))
                                .bg(bg)
                                .text_size(px(13.5))
                                .line_height(px(21.))
                                .text_color(fg)
                                .child(format!("{prefix}{text}"))
                        },
                    ))
                    .into_any_element()
            })
            .into_any_element()
    }

    // =========================================================================
}

#[cfg(test)]
mod tests {
    use linuxdo_discourse::PostRevisionDetail;

    use super::{
        DiffRunKind, collect_revision_metadata_diffs_with, extract_revision_diff_runs,
    };

    #[test]
    fn collect_revision_metadata_diffs_includes_category_wiki_and_reply_target() {
        let detail = PostRevisionDetail {
            title_before: Some("旧标题".to_string()),
            title_after: Some("新标题".to_string()),
            category_id_before: Some(4),
            category_id_after: Some(11),
            tags_before: vec![],
            tags_after: vec!["rust".to_string(), "gpui".to_string()],
            wiki_before: Some(false),
            wiki_after: Some(true),
            reply_to_post_number_before: None,
            reply_to_post_number_after: Some(3),
            ..PostRevisionDetail::default()
        };
        let diffs = collect_revision_metadata_diffs_with(&detail, |cid| match cid {
            Some(4) => "开发调优 (#4)".to_string(),
            Some(11) => "搞七捻三 (#11)".to_string(),
            Some(other) => format!("板块 #{other}"),
            None => "无分类".to_string(),
        });
        assert_eq!(
            diffs,
            vec![
                ("标题", "旧标题".to_string(), "新标题".to_string()),
                (
                    "所属板块",
                    "开发调优 (#4)".to_string(),
                    "搞七捻三 (#11)".to_string()
                ),
                ("话题标签", "（无）".to_string(), "rust, gpui".to_string()),
                (
                    "Wiki 状态",
                    "普通帖".to_string(),
                    "Wiki 协作帖".to_string()
                ),
                (
                    "回复目标",
                    "话题主楼（无指定楼层）".to_string(),
                    "#3 楼".to_string()
                ),
            ]
        );
    }

    #[test]
    fn extract_revision_diff_runs_splits_ins_and_del_tags() {
        let html = "<p>Hello <del>old &amp; rusty</del><ins>new &lt;clean&gt;</ins> world</p>";
        let runs = extract_revision_diff_runs(html);
        assert_eq!(
            runs,
            vec![
                (DiffRunKind::Unchanged, "Hello ".to_string()),
                (DiffRunKind::Removed, "old & rusty".to_string()),
                (DiffRunKind::Added, "new <clean>".to_string()),
                (DiffRunKind::Unchanged, " world\n".to_string()),
            ]
        );
    }

    #[test]
    fn extract_revision_diff_runs_handles_empty_or_plain_html() {
        assert!(extract_revision_diff_runs("").is_empty());
        let runs = extract_revision_diff_runs("<ins>first line</ins><br><del>drop</del>");
        assert_eq!(
            runs,
            vec![
                (DiffRunKind::Added, "first line".to_string()),
                (DiffRunKind::Unchanged, "\n".to_string()),
                (DiffRunKind::Removed, "drop".to_string()),
            ]
        );
    }
}
