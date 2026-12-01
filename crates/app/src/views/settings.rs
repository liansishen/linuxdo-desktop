//! 桌面偏好设置中心、存储与媒体缓存统计清理及多账号一键切换面板。

use gpui_kit::{
    AnyElement, Context, InteractiveElement as _, IntoElement, MouseButton, ParentElement as _,
    StatefulInteractiveElement as _, Styled,
    assets::IconName as LucideIcon,
    component::{
        Icon, IconName, Sizable as _, StyledExt as _,
        button::{Button, ButtonVariants as _},
        h_flex, v_flex,
    },
    div, prelude::FluentBuilder as _, px, rgba,
};
use linuxdo_core::settings::FontPreset;

use super::components::render_round_avatar;
use crate::{theme::ClaudePalette, workspace::WorkspaceView};

impl WorkspaceView {
    /// 渲染设置中心与多账号管理模态窗口。
    pub(crate) fn render_settings_overlay(
        &self,
        palette: &ClaudePalette,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if !self.settings_open {
            return None;
        }
        let s = &self.app_settings;
        let stats = self.media_stats_cache;
        let mem_mb = (stats.mem_bytes as f64) / (1024.0 * 1024.0);
        let disk_mb = (stats.disk_bytes as f64) / (1024.0 * 1024.0);

        const FONT_OPTIONS: [FontPreset; 3] = [
            FontPreset::WenkaiScreen,
            FontPreset::YaHei,
            FontPreset::SystemDefault,
        ];
        const SCALE_OPTIONS: [u16; 4] = [90, 100, 110, 120];

        Some(
            div()
                .id("settings-backdrop")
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
                        view.settings_open = false;
                        cx.notify();
                    }),
                )
                .child(
                    v_flex()
                        .id("settings-card")
                        .w(px(680.))
                        .max_w_full()
                        .max_h(px(640.))
                        .rounded(px(14.))
                        .bg(palette.surface1)
                        .border_1()
                        .border_color(palette.border_strong)
                        .overflow_hidden()
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        // 头部
                        .child(
                            h_flex()
                                .px_4()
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
                                            Icon::new(IconName::Settings)
                                                .size(px(16.))
                                                .text_color(palette.accent),
                                        )
                                        .child(
                                            div()
                                                .text_size(px(15.5))
                                                .font_semibold()
                                                .text_color(palette.text_primary)
                                                .child("设置中心与多账号管理"),
                                        ),
                                )
                                .child(
                                    Button::new("settings-close-btn")
                                        .ghost()
                                        .small()
                                        .icon(IconName::Close)
                                        .on_click(cx.listener(|view, _, _, cx| {
                                            view.settings_open = false;
                                            cx.notify();
                                        })),
                                ),
                        )
                        // 内容滚动体
                        .child(
                            div()
                                .id("settings-scroll")
                                .flex_1()
                                .min_h(px(260.))
                                .max_h(px(560.))
                                .overflow_y_scroll()
                                .p_4()
                                .child(
                                    v_flex()
                                        .w_full()
                                        .gap_4()
                                        // 1. 外观与阅读偏好
                                        .child(
                                            v_flex()
                                                .p_3p5()
                                                .gap_3()
                                                .rounded(px(11.))
                                                .bg(palette.background)
                                                .border_1()
                                                .border_color(palette.border.opacity(0.75))
                                                .child(
                                                    div()
                                                        .text_size(px(14.))
                                                        .font_semibold()
                                                        .text_color(palette.text_primary)
                                                        .child("外观、字体与阅读"),
                                                )
                                                .child(
                                                    h_flex()
                                                        .items_center()
                                                        .justify_between()
                                                        .child(
                                                            div()
                                                                .text_size(px(13.))
                                                                .text_color(palette.text_secondary)
                                                                .child("主题模式"),
                                                        )
                                                        .child(
                                                            Button::new("set-theme-btn")
                                                                .ghost()
                                                                .small()
                                                                .icon(if s.dark_mode {
                                                                    IconName::Moon
                                                                } else {
                                                                    IconName::Sun
                                                                })
                                                                .label(if s.dark_mode {
                                                                    "当前：暖炭黑（点击切暖羊皮）"
                                                                } else {
                                                                    "当前：暖羊皮（点击切暖炭黑）"
                                                                })
                                                                .on_click(cx.listener(|view, _, _, cx| {
                                                                    view.toggle_theme(cx);
                                                                })),
                                                        ),
                                                )
                                                .child(
                                                    v_flex()
                                                        .gap_1p5()
                                                        .child(
                                                            div()
                                                                .text_size(px(13.))
                                                                .text_color(palette.text_secondary)
                                                                .child("界面主字体预设"),
                                                        )
                                                        .child(
                                                            h_flex().flex_wrap().gap_1p5().children(
                                                                FONT_OPTIONS.into_iter().enumerate().map(|(idx, preset)| {
                                                                    let active = s.font_preset == preset;
                                                                    div()
                                                                        .id(("set-font-opt", idx))
                                                                        .px_2p5()
                                                                        .py_1()
                                                                        .rounded(px(7.))
                                                                        .cursor_pointer()
                                                                        .text_size(px(12.5))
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
                                                                        .text_color(if active {
                                                                            palette.accent
                                                                        } else {
                                                                            palette.text_primary
                                                                        })
                                                                        .on_click(cx.listener(move |view, _, _, cx| {
                                                                            view.update_font_preset(preset, cx);
                                                                        }))
                                                                        .child(preset.display_name())
                                                                }),
                                                            ),
                                                        ),
                                                )
                                                .child(
                                                    h_flex()
                                                        .items_center()
                                                        .justify_between()
                                                        .child(
                                                            div()
                                                                .text_size(px(13.))
                                                                .text_color(palette.text_secondary)
                                                                .child("全局字号缩放"),
                                                        )
                                                        .child(
                                                            h_flex().gap_1().children(
                                                                SCALE_OPTIONS.into_iter().enumerate().map(|(idx, sc)| {
                                                                    let active = s.font_scale_percent == sc;
                                                                    div()
                                                                        .id(("set-scale-opt", idx))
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
                                                                            view.update_font_scale(sc, cx);
                                                                        }))
                                                                        .child(format!("{sc}%"))
                                                                }),
                                                            ),
                                                        ),
                                                )
                                                .child(
                                                    h_flex()
                                                        .items_center()
                                                        .justify_between()
                                                        .child(
                                                            div()
                                                                .text_size(px(13.))
                                                                .text_color(palette.text_secondary)
                                                                .child("后台与托盘通知偏好"),
                                                        )
                                                        .child(
                                                            Button::new("set-tray-pref-btn")
                                                                .ghost()
                                                                .small()
                                                                .icon(LucideIcon::Bell)
                                                                .label(if s.minimize_to_tray {
                                                                    "最小化保持后台通知：开启"
                                                                } else {
                                                                    "最小化保持后台通知：关闭"
                                                                })
                                                                .on_click(cx.listener(|view, _, _, cx| {
                                                                    view.toggle_minimize_to_tray_pref(cx);
                                                                })),
                                                        ),
                                                ),
                                        )
                                        // 2. 存储与媒体缓存
                                        .child(
                                            v_flex()
                                                .p_3p5()
                                                .gap_2p5()
                                                .rounded(px(11.))
                                                .bg(palette.background)
                                                .border_1()
                                                .border_color(palette.border.opacity(0.75))
                                                .child(
                                                    div()
                                                        .text_size(px(14.))
                                                        .font_semibold()
                                                        .text_color(palette.text_primary)
                                                        .child("本地缓存与数据存储"),
                                                )
                                                .child(
                                                    div()
                                                        .text_size(px(12.5))
                                                        .text_color(palette.text_secondary)
                                                        .child(format!(
                                                            "热内存 LRU：{} 条 ({mem_mb:.1} MB / 64 MB) · 磁盘 LRU：{} 条 ({disk_mb:.1} MB / 300 MB)",
                                                            stats.mem_entries, stats.disk_entries
                                                        )),
                                                )
                                                .child(
                                                    h_flex()
                                                        .gap_2()
                                                        .child(
                                                            Button::new("set-refresh-cache-btn")
                                                                .ghost()
                                                                .small()
                                                                .icon(IconName::RefreshCw)
                                                                .label("刷新占用")
                                                                .on_click(cx.listener(|view, _, _, cx| {
                                                                    view.refresh_media_cache_stats(cx);
                                                                })),
                                                        )
                                                        .child(
                                                            Button::new("set-clear-cache-btn")
                                                                .ghost()
                                                                .small()
                                                                .label("清空图片缓存")
                                                                .on_click(cx.listener(|view, _, _, cx| {
                                                                    view.clear_media_cache_now(cx);
                                                                })),
                                                        )
                                                        .child(
                                                            Button::new("set-clear-history-btn")
                                                                .ghost()
                                                                .small()
                                                                .label("清空本地历史")
                                                                .on_click(cx.listener(|view, _, _, cx| {
                                                                    view.clear_local_history_now(cx);
                                                                })),
                                                        ),
                                                ),
                                        )
                                        // 3. 多账号管理与一键切换
                                        .child(
                                            v_flex()
                                                .p_3p5()
                                                .gap_2p5()
                                                .rounded(px(11.))
                                                .bg(palette.background)
                                                .border_1()
                                                .border_color(palette.border.opacity(0.75))
                                                .child(
                                                    h_flex()
                                                        .items_center()
                                                        .justify_between()
                                                        .child(
                                                            div()
                                                                .text_size(px(14.))
                                                                .font_semibold()
                                                                .text_color(palette.text_primary)
                                                                .child(format!(
                                                                    "多账号会话槽位（{}）",
                                                                    self.local_state.accounts.len()
                                                                )),
                                                        )
                                                        .child(
                                                            Button::new("set-add-account-btn")
                                                                .ghost()
                                                                .small()
                                                                .icon(IconName::Plus)
                                                                .label("登录 / 添加新账号")
                                                                .on_click(cx.listener(|view, _, _, cx| {
                                                                    view.settings_open = false;
                                                                    view.account_panel_open = true;
                                                                    cx.notify();
                                                                })),
                                                        ),
                                                )
                                                .child(if self.local_state.accounts.is_empty() {
                                                    div()
                                                        .text_size(px(12.5))
                                                        .text_color(palette.text_muted)
                                                        .child("当前尚无多账号归档记录；登录账号后会自动记住独立凭据槽位便于一键切换。")
                                                        .into_any_element()
                                                } else {
                                                    v_flex()
                                                        .w_full()
                                                        .gap_1p5()
                                                        .children(self.local_state.accounts.iter().enumerate().map(|(idx, slot)| {
                                                            let is_active = self
                                                                .current_user
                                                                .as_ref()
                                                                .is_some_and(|u| {
                                                                    u.username.eq_ignore_ascii_case(&slot.username)
                                                                });
                                                            let display = slot
                                                                .name
                                                                .as_deref()
                                                                .filter(|n| !n.trim().is_empty())
                                                                .unwrap_or(&slot.username);
                                                            let uname_switch = slot.username.clone();
                                                            let uname_remove = slot.username.clone();
                                                            h_flex()
                                                                .id(("set-acc-slot", idx))
                                                                .p_2()
                                                                .rounded(px(8.))
                                                                .items_center()
                                                                .justify_between()
                                                                .gap_2()
                                                                .bg(if is_active {
                                                                    palette.accent_soft.opacity(0.65)
                                                                } else {
                                                                    palette.surface1
                                                                })
                                                                .border_1()
                                                                .border_color(if is_active {
                                                                    palette.accent.opacity(0.45)
                                                                } else {
                                                                    palette.border
                                                                })
                                                                .child(
                                                                    h_flex()
                                                                        .items_center()
                                                                        .gap_2()
                                                                        .child(render_round_avatar(
                                                                            slot.avatar_url.as_deref(),
                                                                            display,
                                                                            px(28.),
                                                                            palette,
                                                                            None,
                                                                            false,
                                                                        ))
                                                                        .child(
                                                                            v_flex()
                                                                                .child(
                                                                                    div()
                                                                                        .text_size(px(13.))
                                                                                        .font_semibold()
                                                                                        .text_color(palette.text_primary)
                                                                                        .child(format!("{display} (@{})", slot.username)),
                                                                                ),
                                                                        ),
                                                                )
                                                                .child(
                                                                    h_flex()
                                                                        .items_center()
                                                                        .gap_1()
                                                                        .when(!is_active, |row| {
                                                                            row.child(
                                                                                Button::new(("set-acc-switch", idx))
                                                                                    .primary()
                                                                                    .small()
                                                                                    .label("切换")
                                                                                    .on_click(cx.listener(move |view, _, _, cx| {
                                                                                        view.switch_account(uname_switch.clone(), cx);
                                                                                    })),
                                                                            )
                                                                        })
                                                                        .when(is_active, |row| {
                                                                            row.child(
                                                                                div()
                                                                                    .px_2()
                                                                                    .text_size(px(12.))
                                                                                    .text_color(palette.accent)
                                                                                    .child("当前使用中"),
                                                                            )
                                                                        })
                                                                        .child(
                                                                            Button::new(("set-acc-del", idx))
                                                                                .ghost()
                                                                                .small()
                                                                                .icon(IconName::Close)
                                                                                .on_click(cx.listener(move |view, _, _, cx| {
                                                                                    view.remove_saved_account(uname_remove.clone(), cx);
                                                                                })),
                                                                        ),
                                                                )
                                                        }))
                                                        .into_any_element()
                                                }),
                                        ),
                                ),
                        ),
                )
                .into_any_element(),
        )
    }
}
