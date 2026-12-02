//! 右侧标签页双栏可搜索设置中心：左侧 210px 分类目录 + 顶部实时跨类搜索 + 右侧分组详情。

use gpui_kit::{
    AnyElement, Context, InteractiveElement as _, IntoElement, ParentElement as _,
    SharedString, StatefulInteractiveElement as _, Styled,
    assets::IconName as LucideIcon,
    component::{
        Icon, IconName, Sizable as _, StyledExt as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        input::{Input, Textarea},
        v_flex,
    },
    div, prelude::FluentBuilder as _, px, rgba,
};
use linuxdo_core::settings::FontPreset;

use crate::{
    theme::ClaudePalette,
    workspace::{SettingsCategory, ShortcutAction, WorkspaceView},
};

struct CategoryNavMeta {
    category: SettingsCategory,
    label: &'static str,
    icon: Icon,
    keywords: &'static str,
}

impl WorkspaceView {
    /// 渲染右侧工作区内的双栏可搜索设置中心标签页。
    pub(crate) fn render_settings_tab_view(
        &self,
        palette: &ClaudePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let query = self
            .settings_search_input
            .read(cx)
            .value()
            .trim()
            .to_ascii_lowercase();
        let searching = !query.is_empty();

        let categories = [
            CategoryNavMeta {
                category: SettingsCategory::Appearance,
                label: "外观与字体",
                icon: Icon::new(LucideIcon::Palette),
                keywords: "外观 主题 暗黑 深色 浅色 暖羊皮 暖炭黑 字体 霞鹜文楷 雅黑 自定义 缩放 字号 正文",
            },
            CategoryNavMeta {
                category: SettingsCategory::ListCards,
                label: "列表与卡片",
                icon: Icon::new(IconName::LayoutDashboard),
                keywords: "列表 卡片 紧凑 密度 头像 分类 板块 标签",
            },
            CategoryNavMeta {
                category: SettingsCategory::ReadingComposer,
                label: "阅读与编辑",
                icon: Icon::new(LucideIcon::BookOpen),
                keywords: "阅读 自动跳转 上次 续读 停靠 编辑器 浮层 匿名 分享 进度 上报 时间轴 启动 标签 托盘",
            },
            CategoryNavMeta {
                category: SettingsCategory::Notifications,
                label: "通知与系统弹窗",
                icon: Icon::new(LucideIcon::Bell),
                keywords: "通知 windows 系统 弹窗 toast 消息 聊天 测试",
            },
            CategoryNavMeta {
                category: SettingsCategory::ContentFilter,
                label: "内容过滤与屏蔽",
                icon: Icon::new(LucideIcon::ShieldAlert),
                keywords: "屏蔽 过滤 关键词 黑名单 用户 隐藏",
            },
            CategoryNavMeta {
                category: SettingsCategory::NetworkProxy,
                label: "网络与代理",
                icon: Icon::new(LucideIcon::Globe),
                keywords: "代理 网络 http https socks5 端口 热更新",
            },
            CategoryNavMeta {
                category: SettingsCategory::Shortcuts,
                label: "全局快捷键",
                icon: Icon::new(LucideIcon::Command),
                keywords: "快捷键 键盘 录键 搜索 刷新 发帖 回复 标签 设置 恢复默认",
            },
            CategoryNavMeta {
                category: SettingsCategory::DataAbout,
                label: "数据、备份与关于",
                icon: Icon::new(IconName::Settings),
                keywords: "缓存 媒体 清理 历史 备份 导出 导入 json 关于 版本 多账号",
            },
        ];

        let visible_sections: Vec<SettingsCategory> = if searching {
            categories
                .iter()
                .filter(|c| {
                    c.label.to_ascii_lowercase().contains(&query)
                        || c.keywords.to_ascii_lowercase().contains(&query)
                })
                .map(|c| c.category)
                .collect()
        } else {
            vec![self.settings_category]
        };

        h_flex()
            .id("settings-tab-root")
            .flex_1()
            .size_full()
            .min_h_0()
            .bg(palette.background)
            // 1. 左侧固定 210px 分类目录栏
            .child(
                v_flex()
                    .w(px(210.))
                    .flex_shrink_0()
                    .h_full()
                    .bg(palette.surface1)
                    .border_r_1()
                    .border_color(palette.border)
                    .p_3()
                    .gap_2()
                    .child(
                        v_flex()
                            .px_2()
                            .py_1()
                            .gap_0p5()
                            .child(
                                div()
                                    .text_size(px(15.5))
                                    .font_bold()
                                    .text_color(palette.text_primary)
                                    .child("设置中心"),
                            )
                            .child(
                                div()
                                    .text_size(px(11.5))
                                    .text_color(palette.text_muted)
                                    .child("支持左侧分类与跨类搜索"),
                            ),
                    )
                    .child(
                        v_flex()
                            .flex_1()
                            .gap_1()
                            .children(categories.into_iter().enumerate().map(|(idx, meta)| {
                                let cat = meta.category;
                                let active = !searching && self.settings_category == cat;
                                h_flex()
                                    .id(("settings-nav-cat", idx))
                                    .w_full()
                                    .px_2p5()
                                    .py_2()
                                    .gap_2()
                                    .items_center()
                                    .rounded(px(8.))
                                    .cursor_pointer()
                                    .bg(if active {
                                        palette.accent_soft
                                    } else {
                                        rgba(0x00000000).into()
                                    })
                                    .hover(|s| {
                                        if active {
                                            s
                                        } else {
                                            s.bg(palette.surface2)
                                        }
                                    })
                                    .on_click(cx.listener(move |view, _, _, cx| {
                                        view.set_settings_category(cat, cx);
                                    }))
                                    .child(meta.icon.size(px(15.)).text_color(if active {
                                        palette.accent
                                    } else {
                                        palette.text_secondary
                                    }))
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .truncate()
                                            .text_size(px(13.))
                                            .when(active, |d| d.font_semibold())
                                            .text_color(if active {
                                                palette.accent
                                            } else {
                                                palette.text_primary
                                            })
                                            .child(meta.label),
                                    )
                            })),
                    )
                    .child(
                        v_flex()
                            .pt_2()
                            .border_t_1()
                            .border_color(palette.border.opacity(0.6))
                            .gap_1()
                            .child(
                                Button::new("settings-nav-profile-btn")
                                    .ghost()
                                    .small()
                                    .icon(LucideIcon::User)
                                    .label("前往个人与账号页")
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        view.open_profile_panel(None, cx);
                                    })),
                            ),
                    ),
            )
            // 2. 右侧顶部搜索栏 + 分组卡片滚动体
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .min_h_0()
                    .child(
                        h_flex()
                            .px_6()
                            .py_3()
                            .gap_2()
                            .items_center()
                            .border_b_1()
                            .border_color(palette.border)
                            .bg(palette.surface1.opacity(0.45))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .child(Input::new(&self.settings_search_input).small()),
                            )
                            .when(searching, |row| {
                                row.child(
                                    div()
                                        .text_size(px(12.))
                                        .text_color(palette.text_muted)
                                        .child(format!("命中 {} 个分组", visible_sections.len())),
                                )
                                .child(
                                    Button::new("settings-clear-search-btn")
                                        .ghost()
                                        .small()
                                        .icon(IconName::Close)
                                        .label("清空搜索")
                                        .on_click(cx.listener(|view, _, window, cx| {
                                            view.settings_search_input
                                                .update(cx, |s, cx| s.set_value("", window, cx));
                                            cx.notify();
                                        })),
                                )
                            }),
                    )
                    .child(
                        div()
                            .id("settings-content-scroll")
                            .flex_1()
                            .min_h_0()
                            .w_full()
                            .overflow_y_scroll()
                            .child(
                                v_flex()
                                    .w_full()
                                    .max_w(px(780.))
                                    .p_6()
                                    .gap_4()
                                    .child(if visible_sections.is_empty() {
                                        v_flex()
                                            .py_12()
                                            .items_center()
                                            .gap_2()
                                            .text_size(px(13.5))
                                            .text_color(palette.text_muted)
                                            .child(Icon::new(IconName::Search).size(px(26.)))
                                            .child(format!("未找到与“{query}”相关的设置项"))
                                            .into_any_element()
                                    } else {
                                        v_flex()
                                            .w_full()
                                            .gap_4()
                                            .children(visible_sections.into_iter().map(|cat| {
                                                self.render_settings_category_section(
                                                    cat, palette, cx,
                                                )
                                            }))
                                            .into_any_element()
                                    }),
                            ),
                    ),
            )
            .into_any_element()
    }

    fn render_settings_category_section(
        &self,
        category: SettingsCategory,
        palette: &ClaudePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let s = &self.app_settings;
        match category {
            SettingsCategory::Appearance => {
                const FONT_OPTIONS: [FontPreset; 3] = [
                    FontPreset::WenkaiScreen,
                    FontPreset::YaHei,
                    FontPreset::SystemDefault,
                ];
                const GLOBAL_SCALES: [u16; 6] = [85, 90, 100, 110, 125, 140];
                const BODY_SCALES: [u16; 6] = [85, 95, 100, 110, 125, 140];

                Self::render_settings_card(
                    "外观、字体与排版字号",
                    "自定义主色板风格、全局 UI 字体及帖子阅读正文字号比例",
                    palette,
                    vec![
                        Self::render_action_row(
                            "主题色调",
                            "在温润浅色（暖羊皮）与深色阅读（暖炭黑）之间一键切换",
                            Button::new("set-theme-btn")
                                .ghost()
                                .small()
                                .icon(if s.dark_mode {
                                    IconName::Moon
                                } else {
                                    IconName::Sun
                                })
                                .label(if s.dark_mode {
                                    "当前：暖炭黑（深色）"
                                } else {
                                    "当前：暖羊皮（浅色）"
                                })
                                .on_click(cx.listener(|view, _, _, cx| {
                                    view.toggle_theme(cx);
                                }))
                                .into_any_element(),
                            palette,
                        ),
                        v_flex()
                            .gap_1p5()
                            .child(
                                div()
                                    .text_size(px(13.))
                                    .font_medium()
                                    .text_color(palette.text_primary)
                                    .child("预设界面字体"),
                            )
                            .child(
                                h_flex()
                                    .gap_1p5()
                                    .flex_wrap()
                                    .children(FONT_OPTIONS.into_iter().enumerate().map(
                                        |(idx, preset)| {
                                            let active = s.font_preset == preset
                                                && s.custom_font_family.trim().is_empty();
                                            Self::render_chip_btn(
                                                ("set-font", idx),
                                                preset.display_name(),
                                                active,
                                                palette,
                                                cx.listener(move |view, _, _, cx| {
                                                    view.update_font_preset(preset, cx);
                                                }),
                                            )
                                        },
                                    )),
                            )
                            .into_any_element(),
                        v_flex()
                            .gap_1p5()
                            .child(
                                div()
                                    .text_size(px(13.))
                                    .font_medium()
                                    .text_color(palette.text_primary)
                                    .child("自定义字体族名称（优先级高于预设，留空回退预设）"),
                            )
                            .child(
                                h_flex()
                                    .gap_2()
                                    .items_center()
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .child(Input::new(&self.settings_custom_font_input).small()),
                                    )
                                    .child(
                                        Button::new("set-apply-custom-font-btn")
                                            .primary()
                                            .small()
                                            .label("应用字体")
                                            .on_click(cx.listener(|view, _, _, cx| {
                                                view.apply_custom_font_from_input(cx);
                                            })),
                                    )
                                    .when(!s.custom_font_family.is_empty(), |row| {
                                        row.child(
                                            Button::new("set-clear-custom-font-btn")
                                                .ghost()
                                                .small()
                                                .label("清除")
                                                .on_click(cx.listener(|view, _, window, cx| {
                                                    view.clear_custom_font(window, cx);
                                                })),
                                        )
                                    }),
                            )
                            .into_any_element(),
                        Self::render_scale_selector(
                            "全局界面字号缩放",
                            "set-gscale",
                            &GLOBAL_SCALES,
                            s.font_scale_percent,
                            palette,
                            |view, pct, cx| view.update_font_scale(pct, cx),
                            cx,
                        ),
                        Self::render_scale_selector(
                            "帖子正文字号独立缩放",
                            "set-bscale",
                            &BODY_SCALES,
                            s.body_font_scale_percent,
                            palette,
                            |view, pct, cx| view.update_body_font_scale(pct, cx),
                            cx,
                        ),
                    ],
                )
            }
            SettingsCategory::ListCards => Self::render_settings_card(
                "中栏话题列表与卡片显示项",
                "按阅读喜好定制话题卡片信息密度与元元素显隐（即时生效）",
                palette,
                vec![
                    Self::render_toggle_row(
                        "set-compact-density",
                        "紧凑卡片密度",
                        "开启时收紧上下内边距，同屏展示更多话题；关闭切换宽松舒适间距",
                        s.compact_card_density,
                        palette,
                        cx.listener(|view, _, _, cx| view.toggle_compact_card_density(cx)),
                    ),
                    Self::render_toggle_row(
                        "set-show-avatar",
                        "显示发帖人头像",
                        "控制中栏话题卡片左下角是否显示作者圆形头像",
                        s.show_topic_avatar,
                        palette,
                        cx.listener(|view, _, _, cx| view.toggle_show_topic_avatar(cx)),
                    ),
                    Self::render_toggle_row(
                        "set-show-category",
                        "显示板块分类徽标",
                        "在卡片底部元数据栏中显示所属板块颜色块与名称",
                        s.show_topic_category,
                        palette,
                        cx.listener(|view, _, _, cx| view.toggle_show_topic_category(cx)),
                    ),
                    Self::render_toggle_row(
                        "set-show-tags",
                        "显示话题 #标签",
                        "显示或隐藏帖子所带的最多 4 个社区话题标签",
                        s.show_topic_tags,
                        palette,
                        cx.listener(|view, _, _, cx| view.toggle_show_topic_tags(cx)),
                    ),
                ],
            ),
            SettingsCategory::ReadingComposer => Self::render_settings_card(
                "阅读习惯、编辑器与窗口行为",
                "管理自动续读跳转、停靠写贴抽屉、匿名分享与启动策略",
                palette,
                vec![
                    Self::render_toggle_row(
                        "set-auto-jump-last-read",
                        "点开已读帖子自动跳回上次阅读楼层",
                        "开启后进入看过的帖子会自动直达之前读到的楼层，支持向上加载前序内容",
                        s.auto_jump_last_read,
                        palette,
                        cx.listener(|view, _, _, cx| view.toggle_auto_jump_last_read(cx)),
                    ),
                    Self::render_toggle_row(
                        "set-docked-composer",
                        "非阻塞底部停靠编辑器（推荐）",
                        "写回复/新帖时内嵌在右栏底部，可边滚读复制原帖内容；关闭则改用居中模态窗",
                        s.docked_composer,
                        palette,
                        cx.listener(|view, _, _, cx| view.toggle_docked_composer(cx)),
                    ),
                    Self::render_toggle_row(
                        "set-anonymous-share",
                        "匿名纯净分享链接",
                        "开启后复制帖子或楼层链接时不携带 ?u=你的用户名 参数",
                        s.anonymous_share_links,
                        palette,
                        cx.listener(|view, _, _, cx| view.toggle_anonymous_share_links(cx)),
                    ),
                    Self::render_toggle_row(
                        "set-auto-report-timings",
                        "自动上报阅读时长与已读进度",
                        "浏览话题后向站点同步已读楼层位置（关闭后变为纯本地浏览）",
                        s.auto_report_read_timings,
                        palette,
                        cx.listener(|view, _, _, cx| view.toggle_auto_report_read_timings(cx)),
                    ),
                    Self::render_toggle_row(
                        "set-reading-rail",
                        "显示右侧悬浮阅读时间轴与大纲",
                        "关闭后阅读区更宽阔纯粹，可在顶部随时重新呼出",
                        s.show_reading_rail,
                        palette,
                        cx.listener(|view, _, _, cx| view.toggle_reading_rail(cx)),
                    ),
                    Self::render_toggle_row(
                        "set-auto-load-startup",
                        "启动应用后自动打开首条话题详情",
                        "默认关闭以减少启动噪音；开启后刷新首页会主动展读第一篇帖子",
                        s.auto_load_on_startup,
                        palette,
                        cx.listener(|view, _, _, cx| view.toggle_auto_load_on_startup(cx)),
                    ),
                    Self::render_toggle_row(
                        "set-remember-tabs",
                        "多标签会话记忆偏好",
                        "保留当前浏览标签工作状态设置标识",
                        s.remember_tabs,
                        palette,
                        cx.listener(|view, _, _, cx| view.toggle_remember_tabs_pref(cx)),
                    ),
                    Self::render_toggle_row(
                        "set-tray-pref",
                        "关闭窗口时隐藏到系统托盘（保留开关）",
                        "记录桌面驻留偏好设置",
                        s.minimize_to_tray,
                        palette,
                        cx.listener(|view, _, _, cx| view.toggle_minimize_to_tray_pref(cx)),
                    ),
                ],
            ),
            SettingsCategory::Notifications => Self::render_settings_card(
                "Windows 原生系统弹窗通知",
                "使用 Windows WinRT Toast 通道推送新提醒与聊天动态，支持逐项独立开关",
                palette,
                vec![
                    Self::render_toggle_row(
                        "set-win-toast-all",
                        "启用 Windows 系统桌面通知总开关",
                        "关闭后所有 MessageBus 推送均仅在应用内静默更新数字角标",
                        s.windows_toast_enabled,
                        palette,
                        cx.listener(|view, _, _, cx| view.toggle_windows_toast_enabled(cx)),
                    ),
                    Self::render_toggle_row(
                        "set-win-toast-notifs",
                        "社区新通知触发系统弹窗",
                        "当收到新回复、提及、点赞或私信提醒时弹出系统级消息卡片",
                        s.windows_toast_for_notifications,
                        palette,
                        cx.listener(|view, _, _, cx| view.toggle_windows_toast_notifications(cx)),
                    ),
                    Self::render_toggle_row(
                        "set-win-toast-chat",
                        "聊天室新消息触发系统弹窗",
                        "当监听频道收到其他坛友发送的新消息时触发 Windows 系统弹窗",
                        s.windows_toast_for_chat,
                        palette,
                        cx.listener(|view, _, _, cx| view.toggle_windows_toast_chat(cx)),
                    ),
                    Self::render_action_row(
                        "弹窗通道测试",
                        "立刻通过当前 AUMID 向 Windows 系统通知中心投递一条测试消息",
                        Button::new("set-test-win-toast-btn")
                            .primary()
                            .small()
                            .icon(LucideIcon::Bell)
                            .label("发送测试系统弹窗")
                            .on_click(cx.listener(|view, _, _, cx| {
                                view.send_test_windows_toast(cx);
                            }))
                            .into_any_element(),
                        palette,
                    ),
                ],
            ),
            SettingsCategory::ContentFilter => Self::render_settings_card(
                "标题关键词与用户内容屏蔽",
                "即时隐藏话题列表中匹配关键词的标题/摘要或来自屏蔽用户的帖子",
                palette,
                vec![
                    v_flex()
                        .gap_2()
                        .child(
                            div()
                                .text_size(px(13.))
                                .font_medium()
                                .text_color(palette.text_primary)
                                .child("屏蔽标题 / 摘要关键词（不区分大小写）"),
                        )
                        .child(
                            h_flex()
                                .gap_2()
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .child(Input::new(&self.settings_blocked_keyword_input).small()),
                                )
                                .child(
                                    Button::new("set-add-kw-btn")
                                        .primary()
                                        .small()
                                        .icon(IconName::Plus)
                                        .label("添加关键词")
                                        .on_click(cx.listener(|view, _, window, cx| {
                                            view.add_blocked_keyword(window, cx);
                                        })),
                                ),
                        )
                        .child(Self::render_removable_chips(
                            "set-kw-chip",
                            &s.blocked_keywords,
                            "当前未设置屏蔽关键词",
                            palette,
                            |view, idx, cx| view.remove_blocked_keyword(idx, cx),
                            cx,
                        ))
                        .into_any_element(),
                    v_flex()
                        .pt_2()
                        .border_t_1()
                        .border_color(palette.border.opacity(0.6))
                        .gap_2()
                        .child(
                            div()
                                .text_size(px(13.))
                                .font_medium()
                                .text_color(palette.text_primary)
                                .child("屏蔽指定作者用户名"),
                        )
                        .child(
                            h_flex()
                                .gap_2()
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .child(Input::new(&self.settings_blocked_user_input).small()),
                                )
                                .child(
                                    Button::new("set-add-user-btn")
                                        .primary()
                                        .small()
                                        .icon(IconName::Plus)
                                        .label("屏蔽用户")
                                        .on_click(cx.listener(|view, _, window, cx| {
                                            view.add_blocked_username(window, cx);
                                        })),
                                ),
                        )
                        .child(Self::render_removable_chips(
                            "set-user-chip",
                            &s.blocked_usernames,
                            "当前未屏蔽任何用户",
                            palette,
                            |view, idx, cx| view.remove_blocked_username(idx, cx),
                            cx,
                        ))
                        .into_any_element(),
                ],
            ),
            SettingsCategory::NetworkProxy => Self::render_settings_card(
                "自定义 HTTP / SOCKS5 网络代理",
                "运行时热切换后台 REST 与图片加载通道（支持 http://、https://、socks5://）",
                palette,
                vec![
                    Self::render_toggle_row(
                        "set-proxy-toggle",
                        "启用自定义代理路由",
                        "关闭时沿用系统默认代理设置与直连通道",
                        s.proxy_enabled,
                        palette,
                        cx.listener(|view, _, _, cx| view.toggle_proxy_enabled(cx)),
                    ),
                    v_flex()
                        .gap_2()
                        .child(
                            div()
                                .text_size(px(13.))
                                .font_medium()
                                .text_color(palette.text_primary)
                                .child("代理服务地址"),
                        )
                        .child(
                            h_flex()
                                .gap_2()
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .child(Input::new(&self.settings_proxy_input).small()),
                                )
                                .child(
                                    Button::new("set-apply-proxy-btn")
                                        .primary()
                                        .small()
                                        .icon(IconName::Check)
                                        .label("应用代理")
                                        .on_click(cx.listener(|view, _, _, cx| {
                                            view.apply_proxy_from_input(cx);
                                        })),
                                ),
                        )
                        .child(
                            div()
                                .text_size(px(12.))
                                .text_color(palette.text_muted)
                                .child(match s.active_proxy_url() {
                                    Some(url) => format!("当前生效代理：{url}"),
                                    None => "当前连接模式：系统代理 / 直接连接".to_string(),
                                }),
                        )
                        .into_any_element(),
                ],
            ),
            SettingsCategory::Shortcuts => {
                let items = [
                    (ShortcutAction::Search, &s.shortcut_search),
                    (ShortcutAction::Refresh, &s.shortcut_refresh),
                    (ShortcutAction::NewTopic, &s.shortcut_new_topic),
                    (ShortcutAction::Reply, &s.shortcut_reply),
                    (ShortcutAction::NextTopic, &s.shortcut_next_topic),
                    (ShortcutAction::PrevTopic, &s.shortcut_prev_topic),
                    (ShortcutAction::CloseTab, &s.shortcut_close_tab),
                    (ShortcutAction::OpenSettings, &s.shortcut_open_settings),
                ];

                Self::render_settings_card(
                    "全局键盘快捷键（点击「录制」后直接按键）",
                    "聚焦在文本输入框内时单字母快捷键自动放行；带 Ctrl / Alt 修饰组合全局有效",
                    palette,
                    vec![
                        h_flex()
                            .justify_end()
                            .child(
                                Button::new("set-reset-shortcuts-btn")
                                    .ghost()
                                    .small()
                                    .icon(IconName::RefreshCw)
                                    .label("恢复全部默认快捷键")
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        view.reset_all_shortcuts(cx);
                                    })),
                            )
                            .into_any_element(),
                        v_flex()
                            .gap_2()
                            .children(items.into_iter().enumerate().map(|(idx, (action, combo))| {
                                let recording = self.recording_shortcut == Some(action);
                                h_flex()
                                    .p_2p5()
                                    .rounded(px(9.))
                                    .bg(palette.background)
                                    .border_1()
                                    .border_color(if recording {
                                        palette.accent
                                    } else {
                                        palette.border.opacity(0.65)
                                    })
                                    .items_center()
                                    .justify_between()
                                    .gap_3()
                                    .child(
                                        div()
                                            .text_size(px(13.))
                                            .text_color(palette.text_primary)
                                            .child(action.label()),
                                    )
                                    .child(
                                        h_flex()
                                            .items_center()
                                            .gap_2()
                                            .child(
                                                div()
                                                    .px_2p5()
                                                    .py(px(3.))
                                                    .rounded(px(6.))
                                                    .bg(palette.surface2)
                                                    .text_size(px(12.))
                                                    .font_semibold()
                                                    .text_color(palette.text_primary)
                                                    .child(combo.clone()),
                                            )
                                            .child(
                                                Button::new(("set-rec-sc", idx))
                                                    .ghost()
                                                    .small()
                                                    .label(if recording {
                                                        "请按键 (Esc取消)..."
                                                    } else {
                                                        "点击录制"
                                                    })
                                                    .on_click(cx.listener(move |view, _, _, cx| {
                                                        view.begin_shortcut_recording(action, cx);
                                                    })),
                                            ),
                                    )
                            }))
                            .into_any_element(),
                    ],
                )
            }
            SettingsCategory::DataAbout => {
                let stats = self.media_stats_cache;
                let mem_mb = (stats.mem_bytes as f64) / (1024.0 * 1024.0);
                let disk_mb = (stats.disk_bytes as f64) / (1024.0 * 1024.0);

                Self::render_settings_card(
                    "缓存清理、配置 JSON 备份与关于",
                    "管理磁盘缓存、历史记录以及配置跨设备迁移导入/导出",
                    palette,
                    vec![
                        Self::render_action_row(
                            "本地图片与文件缓存",
                            &format!(
                                "内存占用 {mem_mb:.2} MB（{} 条） · 磁盘缓存 {disk_mb:.2} MB（{} 文件）",
                                stats.mem_entries, stats.disk_entries
                            ),
                            Button::new("set-clear-cache-btn")
                                .ghost()
                                .small()
                                .icon(IconName::Delete)
                                .label("清空全部缓存")
                                .on_click(cx.listener(|view, _, _, cx| {
                                    view.clear_media_cache_now(cx);
                                }))
                                .into_any_element(),
                            palette,
                        ),
                        Self::render_action_row(
                            "本地浏览历史记录",
                            &format!(
                                "已记录 {} 条本地浏览足迹 · {} 条稍后阅读",
                                self.local_state.history.len(),
                                self.local_state.read_later.len()
                            ),
                            Button::new("set-clear-history-btn")
                                .ghost()
                                .small()
                                .icon(IconName::Delete)
                                .label("清空浏览历史")
                                .on_click(cx.listener(|view, _, _, cx| {
                                    view.clear_local_history_now(cx);
                                }))
                                .into_any_element(),
                            palette,
                        ),
                        v_flex()
                            .pt_2()
                            .border_t_1()
                            .border_color(palette.border.opacity(0.6))
                            .gap_2()
                            .child(
                                div()
                                    .text_size(px(13.))
                                    .font_medium()
                                    .text_color(palette.text_primary)
                                    .child("设置配置备份（JSON 导入 / 导出）"),
                            )
                            .child(
                                h_flex()
                                    .gap_2()
                                    .flex_wrap()
                                    .child(
                                        Button::new("set-export-json-btn")
                                            .primary()
                                            .small()
                                            .icon(LucideIcon::Copy)
                                            .label("导出设置到剪贴板并回填")
                                            .on_click(cx.listener(|view, _, window, cx| {
                                                view.export_settings_backup(window, cx);
                                            })),
                                    )
                                    .child(
                                        Button::new("set-import-clip-btn")
                                            .ghost()
                                            .small()
                                            .label("从剪贴板导入恢复")
                                            .on_click(cx.listener(|view, _, window, cx| {
                                                view.import_settings_backup_from_clipboard(
                                                    window, cx,
                                                );
                                            })),
                                    )
                                    .child(
                                        Button::new("set-import-text-btn")
                                            .ghost()
                                            .small()
                                            .icon(IconName::Check)
                                            .label("从下方文本框应用导入")
                                            .on_click(cx.listener(|view, _, window, cx| {
                                                view.import_settings_backup_from_input(window, cx);
                                            })),
                                    ),
                            )
                            .child(Textarea::new(&self.settings_backup_input))
                            .into_any_element(),
                        v_flex()
                            .pt_2()
                            .border_t_1()
                            .border_color(palette.border.opacity(0.6))
                            .gap_1()
                            .child(
                                div()
                                    .text_size(px(13.))
                                    .font_semibold()
                                    .text_color(palette.text_primary)
                                    .child(format!(
                                        "关于 Linux.do Desktop v{}",
                                        env!("CARGO_PKG_VERSION")
                                    )),
                            )
                            .child(
                                div()
                                    .text_size(px(12.5))
                                    .text_color(palette.text_muted)
                                    .child("Rust + GPUI 原生桌面客户端 · 集成 WebView2 CF 盾验证、Windows WinRT 系统通知、Windows 凭据管理器加密会话及完整 Discourse 交互。"),
                            )
                            .into_any_element(),
                    ],
                )
            }
        }
    }

    fn render_settings_card(
        title: &'static str,
        subtitle: &'static str,
        palette: &ClaudePalette,
        rows: Vec<AnyElement>,
    ) -> AnyElement {
        v_flex()
            .p_5()
            .gap_3p5()
            .rounded(px(12.))
            .bg(palette.surface1)
            .border_1()
            .border_color(palette.border.opacity(0.8))
            .child(
                v_flex()
                    .pb_2p5()
                    .border_b_1()
                    .border_color(palette.border.opacity(0.6))
                    .gap(px(2.))
                    .child(
                        div()
                            .text_size(px(15.))
                            .font_bold()
                            .text_color(palette.text_primary)
                            .child(title),
                    )
                    .child(
                        div()
                            .text_size(px(12.))
                            .text_color(palette.text_muted)
                            .child(subtitle),
                    ),
            )
            .children(rows)
            .into_any_element()
    }

    fn render_action_row(
        label: &'static str,
        desc: &str,
        action: AnyElement,
        palette: &ClaudePalette,
    ) -> AnyElement {
        h_flex()
            .w_full()
            .items_center()
            .justify_between()
            .gap_3()
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(px(2.))
                    .child(
                        div()
                            .text_size(px(13.))
                            .font_medium()
                            .text_color(palette.text_primary)
                            .child(label),
                    )
                    .child(
                        div()
                            .text_size(px(12.))
                            .text_color(palette.text_muted)
                            .child(desc.to_string()),
                    ),
            )
            .child(div().flex_shrink_0().child(action))
            .into_any_element()
    }

    fn render_toggle_row(
        id: &'static str,
        label: &'static str,
        desc: &'static str,
        checked: bool,
        palette: &ClaudePalette,
        on_click: impl Fn(&gpui_kit::ClickEvent, &mut gpui_kit::Window, &mut gpui_kit::App) + 'static,
    ) -> AnyElement {
        let ctrl = Button::new(id)
            .ghost()
            .small()
            .icon(if checked {
                IconName::Check
            } else {
                IconName::Close
            })
            .label(if checked { "已开启" } else { "已关闭" })
            .on_click(on_click)
            .into_any_element();
        Self::render_action_row(label, desc, ctrl, palette)
    }

    fn render_chip_btn(
        id: (&'static str, usize),
        label: impl Into<SharedString>,
        active: bool,
        palette: &ClaudePalette,
        on_click: impl Fn(&gpui_kit::ClickEvent, &mut gpui_kit::Window, &mut gpui_kit::App) + 'static,
    ) -> AnyElement {
        div()
            .id(id)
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
            .text_size(px(12.5))
            .text_color(if active {
                palette.accent
            } else {
                palette.text_secondary
            })
            .when(active, |d| d.font_semibold())
            .on_click(on_click)
            .child(label.into())
            .into_any_element()
    }

    fn render_scale_selector(
        label: &'static str,
        id_prefix: &'static str,
        options: &[u16],
        current: u16,
        palette: &ClaudePalette,
        apply_fn: impl Fn(&mut WorkspaceView, u16, &mut Context<WorkspaceView>) + Copy + 'static,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        v_flex()
            .gap_1p5()
            .child(
                div()
                    .text_size(px(13.))
                    .font_medium()
                    .text_color(palette.text_primary)
                    .child(format!("{label}（当前 {current}%）")),
            )
            .child(
                h_flex()
                    .gap_1p5()
                    .flex_wrap()
                    .children(options.iter().copied().enumerate().map(|(idx, pct)| {
                        let active = current == pct;
                        Self::render_chip_btn(
                            (id_prefix, idx),
                            format!("{pct}%"),
                            active,
                            palette,
                            cx.listener(move |view, _, _, cx| {
                                apply_fn(view, pct, cx);
                            }),
                        )
                    })),
            )
            .into_any_element()
    }

    fn render_removable_chips(
        id_prefix: &'static str,
        items: &[String],
        empty_hint: &'static str,
        palette: &ClaudePalette,
        remove_fn: impl Fn(&mut WorkspaceView, usize, &mut Context<WorkspaceView>) + Copy + 'static,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if items.is_empty() {
            return div()
                .text_size(px(12.))
                .text_color(palette.text_muted)
                .child(empty_hint)
                .into_any_element();
        }
        h_flex()
            .gap_1p5()
            .flex_wrap()
            .children(items.iter().enumerate().map(|(idx, val)| {
                h_flex()
                    .id((id_prefix, idx))
                    .px_2p5()
                    .py(px(3.))
                    .gap_1()
                    .items_center()
                    .rounded_full()
                    .bg(palette.background)
                    .border_1()
                    .border_color(palette.border)
                    .text_size(px(12.))
                    .text_color(palette.text_secondary)
                    .child(val.clone())
                    .child(
                        div()
                            .id((id_prefix, 10_000 + idx))
                            .cursor_pointer()
                            .text_color(palette.text_muted)
                            .hover(|s| s.text_color(palette.error))
                            .on_click(cx.listener(move |view, _, _, cx| {
                                remove_fn(view, idx, cx);
                            }))
                            .child(Icon::new(IconName::Close).size(px(11.))),
                    )
            }))
            .into_any_element()
    }
}
