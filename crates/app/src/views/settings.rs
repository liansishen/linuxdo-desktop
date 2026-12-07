//! 右侧标签页宽屏双栏可搜索设置中心：左侧 236px 分类目录 + 顶部居中搜索 + 960px 内容画布。

use gpui_kit::{
    AnyElement, Context, InteractiveElement as _, IntoElement, ParentElement as _,
    SharedString, StatefulInteractiveElement as _, Styled,
    assets::IconName as LucideIcon,
    component::{
        Disableable as _, Icon, IconName, Sizable as _, StyledExt as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        input::{Input, Textarea},
        v_flex,
    },
    div, prelude::FluentBuilder as _, px, rgba,
};
use linuxdo_core::{
    ForumSite,
    logging::is_env_log_override_active,
    settings::{
        AiProviderKind, BUILTIN_ECH_DOMAINS, CLOUDFLARE_ECH_QUERY_NAME,
        DEFAULT_RAIL_MAX_QUICK_CATEGORIES, DEFAULT_RAIL_MAX_QUICK_TAGS, DohRunMode, FontPreset,
        IpFamilyPreference, LogLevelPreference, MAX_CUSTOM_CF_NODES,
        MAX_RAIL_QUICK_CATEGORIES_CAP, MAX_RAIL_QUICK_TAGS_CAP, MojianAccent, ThemeModePreference,
        ThemeSkin,
    },
};
use linuxdo_discourse::{SiteCategory, TopicListItem};
use linuxdo_doh_gateway::{DohActiveState, SelectPhase};
use linuxdo_richtext::apply_pangu_spacing;

use super::{
    components::{render_category_icon, render_site_favicon, render_tag_initial_badge},
    topic_list::render_topic_card_visual,
};
use crate::{
    rail_registry::{RailFeatureAction, resolve_rail_features},
    theme::{ClaudePalette, resolve_category_color},
    workspace::{CfVerifyPhase, SettingsCategory, ShortcutAction, WorkspaceView},
};

struct CategoryNavMeta {
    category: SettingsCategory,
    label: &'static str,
    desc: &'static str,
    icon: Icon,
    keywords: &'static str,
}

/// 生成设置页"列表与卡片"卡片实时预览所需的拟真样例数据。
fn preview_sample_topic_and_category() -> (TopicListItem, SiteCategory) {
    let category = SiteCategory {
        id: 4,
        name: "开发调优".to_string(),
        slug: "develop".to_string(),
        color: "0088CC".to_string(),
        text_color: "FFFFFF".to_string(),
        topic_count: 1024,
        parent_category_id: None,
        position: 1,
        description_text: None,
        has_children: false,
        read_restricted: false,
        uploaded_logo_url: None,
        icon: None,
        topic_template: None,
        minimum_required_tags: 0,
        required_tag_groups: Vec::new(),
        allowed_tags: Vec::new(),
        allowed_tag_items: Vec::new(),
        allowed_tag_groups: Vec::new(),
        allow_global_tags: true,
        tag_restrictions_known: true,
        permission: None,
        min_post_length: None,
        min_first_post_length: None,
        custom_fields: serde_json::Value::Null,
        ..Default::default()
    };
    let topic = TopicListItem {
        id: 999_001,
        title: "使用Rust与GPUI开发LinuxDo原生桌面客户端2026实践指南".to_string(),
        slug: "rust-gpui-linuxdo-desktop".to_string(),
        category_id: 4,
        posts_count: 37,
        reply_count: 36,
        views: 2480,
        like_count: 89,
        excerpt: Some(
            "本文分享基于GPUI硬件加速渲染引擎打造Linux.do桌面客户端的架构经验，包括Markdown与HTML混排、WebView2静默过盾及系统通知集成。"
                .to_string(),
        ),
        created_at: "2026-12-01T10:00:00Z".to_string(),
        last_posted_at: "2026-12-02T03:30:00Z".to_string(),
        bumped_at: None,
        author_username: "rustacean".to_string(),
        author_name: Some("Claude工程师".to_string()),
        author_avatar_url: None,
        op_username: None,
        last_poster_username: Some("rustacean".to_string()),
        pinned: true,
        closed: false,
        archived: false,
        unseen: false,
        unread_posts: 3,
        new_posts: 0,
        last_read_post_number: None,
        highest_post_number: 37,
        notification_level: Some(2),
        has_accepted_answer: true,
        tags: vec!["Rust".to_string(), "GPUI".to_string(), "开源分享".to_string()],
        jump_post_number: None,
    };
    (topic, category)
}

impl WorkspaceView {
    /// 渲染右侧工作区内的宽屏双栏可搜索设置中心标签页。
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
                desc: "主题模式 / 纯黑 / 字体缩放",
                icon: Icon::new(LucideIcon::Palette),
                keywords: "外观 主题 跟随系统 暗黑 深色 浅色 纯黑 oled 暖羊皮 暖炭黑 字体 霞鹜文楷 雅黑 自定义 缩放 字号 正文",
            },
            CategoryNavMeta {
                category: SettingsCategory::ListCards,
                label: "列表与卡片",
                desc: "即时预览 / 密度 / 显隐字段",
                icon: Icon::new(IconName::LayoutDashboard),
                keywords: "列表 卡片 紧凑 宽松 密度 字号 头像 用户名 作者 时间 板块 分类 标签 回复 点赞 浏览 摘要 预览 重置",
            },
            CategoryNavMeta {
                category: SettingsCategory::NavigationRail,
                label: "导航与快捷栏",
                desc: "功能入口排序 / 板块与标签上限",
                icon: Icon::new(IconName::PanelLeftOpen),
                keywords: "左侧栏 导航 快捷入口 排序 显示 隐藏 发帖 下载管理 聊天室 书签 稍后阅读 板块 分类 标签 首字 图标 上限 数量 抽屉",
            },
            CategoryNavMeta {
                category: SettingsCategory::ReadingComposer,
                label: "阅读与编辑",
                desc: "排版 / 外链打开 / 草稿同步",
                icon: Icon::new(LucideIcon::BookOpen),
                keywords: "阅读 盘古 空格 中英文 外链 webview 内置浏览器 自动跳转 上次 续读 停靠 编辑器 实时 更新 messagebus 阅读轨 上报 草稿 自动保存 发送 快捷键",
            },
            CategoryNavMeta {
                category: SettingsCategory::Notifications,
                label: "通知与隐私",
                desc: "系统弹窗 / 匿名 / 剪贴板",
                icon: Icon::new(LucideIcon::Bell),
                keywords: "通知 windows 系统 弹窗 toast 消息 聊天 测试 匿名 分享 剪贴板 链接 检测 识别",
            },
            CategoryNavMeta {
                category: SettingsCategory::ContentFilter,
                label: "内容过滤与屏蔽",
                desc: "屏蔽词 / 黑名单 / 隐藏提示",
                icon: Icon::new(LucideIcon::ShieldAlert),
                keywords: "屏蔽 过滤 关键词 黑名单 用户 隐藏 提示条",
            },
            CategoryNavMeta {
                category: SettingsCategory::NetworkProxy,
                label: "网络、过盾与日志",
                desc: "限流 / DoH 与 ECH / 优选 / 代理与日志",
                icon: Icon::new(LucideIcon::Globe),
                keywords: "代理 网络 http https socks5 端口 热更新 过盾 cloudflare cf 自动 静默 日志 等级 级别 debug info warn error 调试 诊断 文件夹 限流 并发 频率 滑动窗口 省心 均衡 极速 doh dns 加密 ech sni 阻断 优选 ipv6 ipv4 缓存 测速 网关 证书 bootstrap",
            },
            CategoryNavMeta {
                category: SettingsCategory::Shortcuts,
                label: "全局快捷键",
                desc: "15 项按键绑定与录制",
                icon: Icon::new(LucideIcon::Command),
                keywords: "快捷键 键盘 录键 搜索 刷新 发帖 回复 导航 固定 顶部 底部 点赞 收藏 主题 标签 设置 恢复默认",
            },
            CategoryNavMeta {
                category: SettingsCategory::AiTools,
                label: "AI 助手与模型",
                desc: "多模型接口 / 密钥 / 提示词",
                icon: Icon::new(LucideIcon::Bot),
                keywords: "ai openai anthropic claude gemini 模型 密钥 api key base url 提示词 摘要 润色 翻译",
            },
            CategoryNavMeta {
                category: SettingsCategory::DataAbout,
                label: "数据、备份与关于",
                desc: "站点 / 启动 / 缓存 / 备份",
                icon: Icon::new(IconName::Settings),
                keywords: "站点 切换 idc flare linux.do idcflare 启动 加载 记住 标签 托盘 缓存 媒体 清理 退出 数据目录 历史 备份 导出 导入 json 关于 版本 多账号",
            },
        ];

        let visible_sections: Vec<SettingsCategory> = if searching {
            categories
                .iter()
                .filter(|c| {
                    c.label.to_ascii_lowercase().contains(&query)
                        || c.desc.to_ascii_lowercase().contains(&query)
                        || c.keywords.to_ascii_lowercase().contains(&query)
                })
                .map(|c| c.category)
                .collect()
        } else {
            vec![self.settings_category]
        };

        div()
            .id("settings-tab-root")
            .flex()
            .flex_row()
            .items_stretch()
            .flex_1()
            .size_full()
            .min_h_0()
            .bg(palette.background)
            // 1. 左侧固定 236px 分类目录栏（满高贴合 + 快捷目录直达）
            .child(
                v_flex()
                    .w(px(236.))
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
                                    .text_size(px(16.))
                                    .font_bold()
                                    .text_color(palette.text_primary)
                                    .child("设置中心"),
                            )
                            .child(
                                div()
                                    .text_size(px(12.))
                                    .text_color(palette.text_muted)
                                    .child("分类导航与实时跨组搜索"),
                            ),
                    )
                    .child(
                        div()
                            .id("settings-nav-scroll")
                            .flex_1()
                            .min_h_0()
                            .overflow_y_scroll()
                            .child(
                                v_flex()
                                    .gap_1()
                                    .children(categories.into_iter().enumerate().map(|(idx, meta)| {
                                        let cat = meta.category;
                                        let active = !searching && self.settings_category == cat;
                                        h_flex()
                                            .id(("settings-nav-cat", idx))
                                            .w_full()
                                            .px_2p5()
                                            .py_2()
                                            .gap_2p5()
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
                                            .child(
                                                div()
                                                    .flex_shrink_0()
                                                    .text_color(if active {
                                                        palette.accent
                                                    } else {
                                                        palette.text_secondary
                                                    })
                                                    .child(meta.icon.size(px(16.))),
                                            )
                                            .child(
                                                v_flex()
                                                    .flex_1()
                                                    .min_w_0()
                                                    .gap(px(1.))
                                                    .child(
                                                        div()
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
                                                    .child(
                                                        div()
                                                            .truncate()
                                                            .text_size(px(11.))
                                                            .text_color(palette.text_muted)
                                                            .child(meta.desc),
                                                    ),
                                            )
                                    })),
                            ),
                    )
                    .child(
                        v_flex()
                            .pt_2()
                            .border_t_1()
                            .border_color(palette.border.opacity(0.6))
                            .gap_1()
                            .child(
                                Button::new("settings-nav-data-dir-btn")
                                    .ghost()
                                    .small()
                                    .icon(LucideIcon::Database)
                                    .label("打开本地数据目录")
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        view.open_data_folder(cx);
                                    })),
                            )
                            .child(
                                Button::new("settings-nav-log-dir-btn")
                                    .ghost()
                                    .small()
                                    .icon(LucideIcon::FileText)
                                    .label("打开运行日志目录")
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        view.open_logs_folder(cx);
                                    })),
                            )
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
            // 2. 右侧顶部居中搜索栏 + 960px 居中分组卡片画布
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .min_h_0()
                    .child(
                        div()
                            .w_full()
                            .px_6()
                            .py_3()
                            .border_b_1()
                            .border_color(palette.border)
                            .bg(palette.surface1.opacity(0.45))
                            .flex()
                            .justify_center()
                            .child(
                                h_flex()
                                    .w_full()
                                    .max_w(px(960.))
                                    .min_w_0()
                                    .gap_2()
                                    .items_center()
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .child(Input::new(&self.settings_search_input).small()),
                                    )
                                    .when(searching, |row| {
                                        row.child(
                                            div()
                                                .flex_shrink_0()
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
                                                    view.settings_search_input.update(
                                                        cx,
                                                        |s, cx| s.set_value("", window, cx),
                                                    );
                                                    cx.notify();
                                                })),
                                        )
                                    }),
                            ),
                    )
                    .child(
                        div()
                            .id("settings-content-scroll")
                            .flex_1()
                            .min_h_0()
                            .w_full()
                            .overflow_y_scroll()
                            .child(
                                div().w_full().flex().justify_center().child(
                                    v_flex()
                                        .w_full()
                                        .max_w(px(960.))
                                        .min_w_0()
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
            SettingsCategory::Appearance => self.render_appearance_section(palette, cx),
            SettingsCategory::ListCards => self.render_list_cards_section(palette, cx),
            SettingsCategory::NavigationRail => self.render_navigation_rail_section(palette, cx),
            SettingsCategory::ReadingComposer => self.render_reading_composer_section(palette, cx),
            SettingsCategory::Notifications => self.render_notifications_section(palette, cx),
            SettingsCategory::ContentFilter => self.render_content_filter_section(palette, cx),
            SettingsCategory::NetworkProxy => self.render_network_proxy_section(palette, cx),
            SettingsCategory::Shortcuts => self.render_shortcuts_section(palette, cx),
            SettingsCategory::AiTools => self.render_ai_tools_section(palette, cx),
            SettingsCategory::DataAbout => {
                let stats = self.media_stats_cache;
                let mb = (stats.disk_bytes as f64) / (1024.0 * 1024.0);
                let orphan_mb = (stats.orphan_disk_bytes as f64) / (1024.0 * 1024.0);
                let av_mb = (stats.avatar_bytes as f64) / (1024.0 * 1024.0);
                let post_mb = (stats.post_image_bytes as f64) / (1024.0 * 1024.0);
                let read_only = self.storage_write_mode.is_read_only_degraded();
                let orphan_hint = if stats.orphan_disk_bytes > 0 {
                    format!(" · 待回收/旧版 {orphan_mb:.2} MB")
                } else {
                    String::new()
                };
                let current_cap_mb = s.media_cache_max_mb.clamp(50, 2048);
                const CACHE_CAP_PRESETS: [(u32, &str); 5] = [
                    (100, "100 MB"),
                    (300, "300 MB"),
                    (500, "500 MB"),
                    (1024, "1 GB"),
                    (2048, "2 GB"),
                ];
                Self::render_settings_card(
                    "数据、缓存、备份与关于",
                    "管理社区站点切换、启动加载策略、分项本地媒体/WebView 缓存、配置 JSON 导入导出与目录快捷访问",
                    palette,
                    vec![
                        v_flex()
                            .gap_2()
                            .p_3()
                            .rounded(px(10.))
                            .bg(palette.background)
                            .border_1()
                            .border_color(palette.border.opacity(0.75))
                            .child(
                                h_flex()
                                    .items_center()
                                    .justify_between()
                                    .gap_2()
                                    .child(
                                        div()
                                            .text_size(px(13.))
                                            .font_semibold()
                                            .text_color(palette.text_primary)
                                            .child("社区站点切换（支持 LINUX DO 与 IDC Flare）"),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(11.5))
                                            .text_color(palette.accent)
                                            .child(format!(
                                                "当前：{} ({})",
                                                self.active_site.display_name(),
                                                self.active_site.host()
                                            )),
                                    ),
                            )
                            .child(
                                div()
                                    .text_size(px(12.))
                                    .text_color(palette.text_muted)
                                    .child("各站点的登录凭据、浏览历史、稍后再看、快捷板块与 WebView2 缓存空间彼此独立，切换后即刻热更新无需重启。"),
                            )
                            .child(
                                h_flex()
                                    .w_full()
                                    .gap_2p5()
                                    .flex_wrap()
                                    .children(ForumSite::ALL.into_iter().enumerate().map(
                                        |(idx, site)| {
                                            let active = self.active_site == site;
                                            h_flex()
                                                .id(("set-site-switch-card", idx))
                                                .flex_1()
                                                .min_w(px(210.))
                                                .p_2p5()
                                                .rounded(px(9.))
                                                .cursor_pointer()
                                                .items_center()
                                                .justify_between()
                                                .gap_2()
                                                .bg(if active {
                                                    palette.accent_soft
                                                } else {
                                                    palette.surface1
                                                })
                                                .border_1()
                                                .border_color(if active {
                                                    palette.accent
                                                } else {
                                                    palette.border.opacity(0.75)
                                                })
                                                .hover(|s| s.border_color(palette.accent))
                                                .on_click(cx.listener(move |view, _, _, cx| {
                                                    view.switch_site(site, cx);
                                                }))
                                                .child(
                                                    h_flex()
                                                        .items_center()
                                                        .gap_2()
                                                        .child(render_site_favicon(site, px(24.)))
                                                        .child(
                                                            v_flex()
                                                                .gap(px(1.))
                                                                .child(
                                                                    div()
                                                                        .text_size(px(13.))
                                                                        .font_semibold()
                                                                        .text_color(palette.text_primary)
                                                                        .child(site.display_name()),
                                                                )
                                                                .child(
                                                                    div()
                                                                        .text_size(px(11.5))
                                                                        .text_color(palette.text_muted)
                                                                        .child(site.host()),
                                                                ),
                                                        ),
                                                )
                                                .when(active, |card| {
                                                    card.child(
                                                        Icon::new(IconName::Check)
                                                            .size(px(15.))
                                                            .text_color(palette.accent),
                                                    )
                                                })
                                        },
                                    )),
                            )
                            .into_any_element(),
                        Self::render_toggle_row(
                            "set-auto-load-startup-btn",
                            "启动后自动拉取最新话题流",
                            "关闭时启动仅加载站点结构与账号信息，点击首页或分类时按需拉取（节省请求）",
                            s.auto_load_on_startup,
                            palette,
                            cx.listener(|view, _, _, cx| {
                                view.toggle_auto_load_on_startup(cx);
                            }),
                        ),
                        Self::render_toggle_row(
                            "set-remember-tabs-btn",
                            "自动恢复上次浏览标签页",
                            "重启桌面端后尝试保留最近打开的话题标签页结构",
                            s.remember_tabs,
                            palette,
                            cx.listener(|view, _, _, cx| {
                                view.toggle_remember_tabs_pref(cx);
                            }),
                        ),
                        Self::render_toggle_row(
                            "set-tray-btn",
                            "关闭窗口时最小化到系统托盘",
                            "开启后点右上角关闭按钮将隐藏窗口并常驻右下角系统托盘（右键托盘可切换主题或彻底退出）",
                            s.minimize_to_tray,
                            palette,
                            cx.listener(|view, _, _, cx| {
                                view.toggle_minimize_to_tray_pref(cx);
                            }),
                        ),
                        Self::render_toggle_row(
                            "set-clear-cache-exit-btn",
                            "退出应用时自动清理图片缓存",
                            "开启后每次正常退出桌面客户端时自动清空磁盘图片与表情缓存以控制占用",
                            s.clear_cache_on_exit,
                            palette,
                            cx.listener(|view, _, _, cx| {
                                view.toggle_clear_cache_on_exit(cx);
                            }),
                        ),
                        v_flex()
                            .px_2()
                            .py_1p5()
                            .gap_2()
                            .child(
                                h_flex()
                                    .w_full()
                                    .items_center()
                                    .justify_between()
                                    .gap_3()
                                    .child(
                                        v_flex()
                                            .gap(px(2.))
                                            .child(
                                                div()
                                                    .text_size(px(13.))
                                                    .font_medium()
                                                    .text_color(palette.text_primary)
                                                    .child("本地媒体磁盘缓存上限"),
                                            )
                                            .child(
                                                div()
                                                    .text_size(px(12.))
                                                    .text_color(palette.text_muted)
                                                    .child(format!(
                                                        "当前上限 {current_cap_mb} MB（可选 50 ~ 2048 MB，下调后超额部分将自动按 LRU 淘汰）"
                                                    )),
                                            ),
                                    )
                                    .child(
                                        h_flex()
                                            .gap_1p5()
                                            .items_center()
                                            .child(
                                                Button::new("set-cache-cap-dec-btn")
                                                    .ghost()
                                                    .small()
                                                    .label("-50 MB")
                                                    .disabled(current_cap_mb <= 50)
                                                    .on_click(cx.listener(
                                                        move |view, _, _, cx| {
                                                            view.update_media_cache_max_mb(
                                                                current_cap_mb.saturating_sub(50),
                                                                cx,
                                                            );
                                                        },
                                                    )),
                                            )
                                            .child(
                                                Button::new("set-cache-cap-inc-btn")
                                                    .ghost()
                                                    .small()
                                                    .label("+50 MB")
                                                    .disabled(current_cap_mb >= 2048)
                                                    .on_click(cx.listener(
                                                        move |view, _, _, cx| {
                                                            view.update_media_cache_max_mb(
                                                                current_cap_mb.saturating_add(50),
                                                                cx,
                                                            );
                                                        },
                                                    )),
                                            ),
                                    ),
                            )
                            .child(
                                h_flex()
                                    .gap_2()
                                    .flex_wrap()
                                    .children(CACHE_CAP_PRESETS.into_iter().enumerate().map(
                                        |(idx, (mb_cap, label))| {
                                            Self::render_chip_btn(
                                                ("set-cache-cap-preset", idx),
                                                label,
                                                current_cap_mb == mb_cap,
                                                palette,
                                                cx.listener(move |view, _, _, cx| {
                                                    view.update_media_cache_max_mb(mb_cap, cx);
                                                }),
                                            )
                                        },
                                    )),
                            )
                            .into_any_element(),
                        v_flex()
                            .px_2()
                            .py_1p5()
                            .gap_2()
                            .child(
                                h_flex()
                                    .w_full()
                                    .items_center()
                                    .justify_between()
                                    .gap_3()
                                    .flex_wrap()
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
                                                    .child("本地与 WebView 分类缓存清理"),
                                            )
                                            .child(
                                                div()
                                                    .text_size(px(12.))
                                                    .text_color(palette.text_muted)
                                                    .child(format!(
                                                        "总计 {} 有效条目 ({mb:.2} MB{orphan_hint}) · 头像 {} 个 ({av_mb:.2} MB) · 帖子图 {} 个 ({post_mb:.2} MB) · 内存 {} 条",
                                                        stats.disk_entries,
                                                        stats.avatar_entries,
                                                        stats.post_image_entries,
                                                        stats.mem_entries
                                                    )),
                                            ),
                                    )
                                    .child(
                                        h_flex()
                                            .gap_2()
                                            .child(
                                                Button::new("set-open-data-dir-btn")
                                                    .ghost()
                                                    .small()
                                                    .icon(LucideIcon::Database)
                                                    .label("打开数据目录")
                                                    .on_click(cx.listener(|view, _, _, cx| {
                                                        view.open_data_folder(cx);
                                                    })),
                                            )
                                            .child(
                                                Button::new("set-refresh-cache-btn")
                                                    .ghost()
                                                    .small()
                                                    .icon(IconName::RefreshCw)
                                                    .label("刷新统计")
                                                    .on_click(cx.listener(|view, _, _, cx| {
                                                        view.refresh_media_cache_stats(cx);
                                                    })),
                                            ),
                                    ),
                            )
                            .child(
                                h_flex()
                                    .gap_2()
                                    .flex_wrap()
                                    .child(
                                        Button::new("set-clear-mem-cache-btn")
                                            .ghost()
                                            .small()
                                            .icon(IconName::Delete)
                                            .label("仅清内存缓存")
                                            .tooltip("清理本进程内存图片与解码贴图（不修改共享磁盘缓存）")
                                            .on_click(cx.listener(|view, _, _, cx| {
                                                view.clear_memory_media_cache_now(cx);
                                            })),
                                    )
                                    .child(
                                        Button::new("set-clear-avatar-cache-btn")
                                            .ghost()
                                            .small()
                                            .disabled(read_only)
                                            .icon(IconName::Delete)
                                            .label("清理头像缓存")
                                            .tooltip(if read_only {
                                                "只读降级模式已禁用共享磁盘清理（可改用「仅清内存缓存」）"
                                            } else {
                                                "清理磁盘与内存中的头像缓存"
                                            })
                                            .on_click(cx.listener(|view, _, _, cx| {
                                                view.clear_avatar_cache_now(cx);
                                            })),
                                    )
                                    .child(
                                        Button::new("set-clear-post-img-cache-btn")
                                            .ghost()
                                            .small()
                                            .disabled(read_only)
                                            .icon(IconName::Delete)
                                            .label("清理帖子图片缓存")
                                            .tooltip(if read_only {
                                                "只读降级模式已禁用共享磁盘清理（可改用「仅清内存缓存」）"
                                            } else {
                                                "清理磁盘与内存中的帖子图片缓存"
                                            })
                                            .on_click(cx.listener(|view, _, _, cx| {
                                                view.clear_post_image_cache_now(cx);
                                            })),
                                    )
                                    .child(
                                        Button::new("set-clear-webview-cache-btn")
                                            .ghost()
                                            .small()
                                            .disabled(read_only)
                                            .icon(LucideIcon::Globe)
                                            .label("清理 WebView 网页缓存（保留登录）")
                                            .tooltip(if read_only {
                                                "只读降级模式已禁用共享 WebView 缓存清理"
                                            } else {
                                                "清理已释放的 WebView2 网页缓存"
                                            })
                                            .on_click(cx.listener(|view, _, _, cx| {
                                                view.clear_webview_http_cache_now(cx);
                                            })),
                                    )
                                    .child(
                                        Button::new("set-clear-cache-btn")
                                            .ghost()
                                            .small()
                                            .disabled(read_only)
                                            .icon(IconName::Delete)
                                            .label("清空全部媒体")
                                            .tooltip(if read_only {
                                                "只读降级模式已禁用共享磁盘清理（可改用「仅清内存缓存」）"
                                            } else {
                                                "清空全部本地内存与共享磁盘媒体缓存"
                                            })
                                            .on_click(cx.listener(|view, _, _, cx| {
                                                view.clear_media_cache_now(cx);
                                            })),
                                    ),
                            )
                            .into_any_element(),
                        Self::render_action_row(
                            "本地阅读历史与稍后再看",
                            &format!(
                                "当前已保存 {} 条浏览记录、{} 篇稍后再看",
                                self.local_state.history.len(),
                                self.local_state.read_later.len()
                            ),
                            Button::new("set-clear-history-btn")
                                .ghost()
                                .small()
                                .icon(IconName::Delete)
                                .label("清空本地历史")
                                .on_click(cx.listener(|view, _, _, cx| {
                                    view.clear_local_history_now(cx);
                                })),
                            palette,
                        ),
                        v_flex()
                            .gap_2()
                            .pt_1()
                            .child(
                                div()
                                    .text_size(px(13.))
                                    .font_medium()
                                    .text_color(palette.text_primary)
                                    .child("配置 JSON 导出与导入备份"),
                            )
                            .child(
                                h_flex()
                                    .gap_2()
                                    .flex_wrap()
                                    .child(
                                        Button::new("set-export-backup-btn")
                                            .primary()
                                            .small()
                                            .icon(LucideIcon::Copy)
                                            .label("导出设置并复制 JSON")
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
                        self.render_updater_block(palette, cx),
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
                                    .child("Rust + GPUI 原生桌面客户端 · 集成 WebView2 隐蔽自动过盾与外链浏览、Windows WinRT 系统通知、Windows 凭据管理器加密会话及完整 Discourse 交互。"),
                            )
                            .into_any_element(),
                    ],
                )
            }
        }
    }

    fn render_appearance_section(
        &self,
        palette: &ClaudePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        const FONT_OPTIONS: [FontPreset; 3] = [
            FontPreset::WenkaiScreen,
            FontPreset::YaHei,
            FontPreset::SystemDefault,
        ];
        let theme_modes: [(ThemeModePreference, Icon, &str); 3] = [
            (ThemeModePreference::System, Icon::new(LucideIcon::Monitor), "跟随系统"),
            (ThemeModePreference::Light, Icon::new(IconName::Sun), "暖阳浅色"),
            (ThemeModePreference::Dark, Icon::new(IconName::Moon), "暖炭深色"),
        ];

        let s = &self.app_settings;
        let current_mode = s.effective_theme_mode();
        let body_scale = f32::from(s.body_font_scale_percent.clamp(80, 150)) / 100.0;
        let sample_title_raw = "Linux.do Desktop与GPUI字体渲染效果预览2026";
        let sample_body_raw = "正在预览Rust驱动的Warm Parchment / Warm Charcoal主题与盘古之白中英文自动排版效果。";
        let (sample_title, sample_body) = if s.display_pangu_spacing {
            (
                apply_pangu_spacing(sample_title_raw),
                apply_pangu_spacing(sample_body_raw),
            )
        } else {
            (sample_title_raw.to_string(), sample_body_raw.to_string())
        };

        Self::render_settings_card(
            "外观、字体与视觉缩放",
            "自定义主题皮肤、明暗跟随策略、OLED 纯黑深色、字体族与界面/正文独立比例缩放",
            palette,
            vec![
                v_flex()
                    .gap_1p5()
                    .child(
                        div()
                            .text_size(px(13.))
                            .font_medium()
                            .text_color(palette.text_primary)
                            .child("主题皮肤"),
                    )
                    .child(
                        h_flex()
                            .gap_2()
                            .flex_wrap()
                            .children(
                                [ThemeSkin::Claude, ThemeSkin::Mojian, ThemeSkin::VsCode]
                                    .into_iter()
                                    .enumerate()
                                    .map(|(idx, skin)| {
                                        let active = s.theme_skin == skin;
                                        Self::render_chip_btn(
                                            ("set-theme-skin", idx),
                                            skin.display_name(),
                                            active,
                                            palette,
                                            cx.listener(move |view, _, _, cx| {
                                                view.set_theme_skin(skin, cx);
                                            }),
                                        )
                                    }),
                            ),
                    )
                    .when(matches!(s.theme_skin, ThemeSkin::Mojian), |col| {
                        col.child(
                            v_flex()
                                .pt_1p5()
                                .gap_1()
                                .child(
                                    div()
                                        .text_size(px(12.))
                                        .text_color(palette.text_muted)
                                        .child("墨笺强调色（朱砂 / 黛青 / 松烟 / 赭石）"),
                                )
                                .child(
                                    h_flex()
                                        .gap_1p5()
                                        .flex_wrap()
                                        .children(
                                            [
                                                MojianAccent::Cinnabar,
                                                MojianAccent::Indigo,
                                                MojianAccent::Pine,
                                                MojianAccent::Ochre,
                                            ]
                                            .into_iter()
                                            .enumerate()
                                            .map(|(idx, accent)| {
                                                let active = s.mojian_accent == accent;
                                                Self::render_chip_btn(
                                                    ("set-mojian-accent", idx),
                                                    accent.display_name(),
                                                    active,
                                                    palette,
                                                    cx.listener(move |view, _, _, cx| {
                                                        view.set_mojian_accent(accent, cx);
                                                    }),
                                                )
                                            }),
                                        ),
                                ),
                        )
                    })
                    .into_any_element(),
                v_flex()
                    .gap_1p5()
                    .child(
                        h_flex()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .child(
                                div()
                                    .text_size(px(13.))
                                    .font_medium()
                                    .text_color(palette.text_primary)
                                    .child("主题模式"),
                            )
                            .child(
                                div()
                                    .text_size(px(12.))
                                    .text_color(palette.text_muted)
                                    .child(if self.dark_mode {
                                        if s.pure_black_dark {
                                            "当前生效：纯黑 OLED 深色"
                                        } else {
                                            "当前生效：暖炭深色"
                                        }
                                    } else {
                                        "当前生效：暖羊皮浅色"
                                    }),
                            ),
                    )
                    .child(
                        h_flex()
                            .gap_2()
                            .flex_wrap()
                            .children(theme_modes.into_iter().enumerate().map(
                                |(idx, (mode, icon_el, label))| {
                                    let active = current_mode == mode;
                                    Button::new(("set-theme-mode-chip", idx))
                                        .ghost()
                                        .small()
                                        .icon(icon_el)
                                        .label(label)
                                        .when(active, |b| b.primary())
                                        .on_click(cx.listener(move |view, _, window, cx| {
                                            view.set_theme_mode(mode, window, cx);
                                        }))
                                },
                            )),
                    )
                    .into_any_element(),
                Self::render_toggle_row(
                    "set-pure-black-btn",
                    "OLED 纯黑深色背景",
                    "深色模式下启用 #000000 纯黑背景与高对比卡片层，夜间阅读更省电",
                    s.pure_black_dark,
                    palette,
                    cx.listener(|view, _, _, cx| {
                        view.toggle_pure_black_dark(cx);
                    }),
                ),
                v_flex()
                    .gap_1p5()
                    .child(
                        div()
                            .text_size(px(13.))
                            .font_medium()
                            .text_color(palette.text_primary)
                            .child("字体预设（自定义名称非空时优先生效）"),
                    )
                    .child(
                        h_flex()
                            .gap_2()
                            .flex_wrap()
                            .children(FONT_OPTIONS.into_iter().enumerate().map(|(idx, preset)| {
                                let active =
                                    s.custom_font_family.trim().is_empty() && s.font_preset == preset;
                                Self::render_chip_btn(
                                    ("set-font-preset", idx),
                                    preset.display_name(),
                                    active,
                                    palette,
                                    cx.listener(move |view, _, _, cx| {
                                        view.update_font_preset(preset, cx);
                                    }),
                                )
                            })),
                    )
                    .into_any_element(),
                v_flex()
                    .gap_1p5()
                    .child(
                        div()
                            .text_size(px(13.))
                            .font_medium()
                            .text_color(palette.text_primary)
                            .child("自定义字体名称（Font Family）"),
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
                            .child(
                                Button::new("set-clear-custom-font-btn")
                                    .ghost()
                                    .small()
                                    .label("清除")
                                    .on_click(cx.listener(|view, _, window, cx| {
                                        view.clear_custom_font(window, cx);
                                    })),
                            ),
                    )
                    .into_any_element(),
                Self::render_scale_selector(
                    "全局界面文字缩放",
                    "set-ui-scale",
                    &[90, 100, 110, 120, 130],
                    s.font_scale_percent,
                    palette,
                    |view, pct, cx| view.update_font_scale(pct, cx),
                    cx,
                ),
                Self::render_scale_selector(
                    "帖子详情正文缩放",
                    "set-body-scale",
                    &[90, 100, 110, 120, 135],
                    s.body_font_scale_percent,
                    palette,
                    |view, pct, cx| view.update_body_font_scale(pct, cx),
                    cx,
                ),
                // 实时排版与字号预览样例卡片
                v_flex()
                    .p_4()
                    .gap_2()
                    .rounded(px(10.))
                    .bg(palette.background)
                    .border_1()
                    .border_color(palette.border)
                    .child(
                        h_flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .text_size(px(12.))
                                    .font_semibold()
                                    .text_color(palette.accent)
                                    .child("实时字体与正文排版样例"),
                            )
                            .child(
                                div()
                                    .text_size(px(11.5))
                                    .text_color(palette.text_muted)
                                    .child(format!(
                                        "全局 {}% · 正文 {}%{}",
                                        s.font_scale_percent,
                                        s.body_font_scale_percent,
                                        if s.display_pangu_spacing {
                                            " · 盘古空格开启"
                                        } else {
                                            ""
                                        }
                                    )),
                            ),
                    )
                    .child(
                        div()
                            .text_size(px(16. * body_scale))
                            .font_bold()
                            .text_color(palette.text_primary)
                            .child(sample_title),
                    )
                    .child(
                        div()
                            .text_size(px(15. * body_scale))
                            .line_height(px(15. * body_scale * 1.6))
                            .text_color(palette.text_secondary)
                            .child(sample_body),
                    )
                    .into_any_element(),
            ],
        )
    }

    fn render_list_cards_section(
        &self,
        palette: &ClaudePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        const TITLE_SIZES: [u8; 6] = [13, 14, 15, 16, 17, 18];
        let s = &self.app_settings;
        let (sample_topic, sample_cat) = preview_sample_topic_and_category();

        Self::render_settings_card(
            "中栏话题列表与卡片定制",
            "调整下方开关与标题字号时，上方预览卡片会实时响应效果（所见即所得）",
            palette,
            vec![
                v_flex()
                    .gap_2()
                    .p_3()
                    .rounded(px(10.))
                    .bg(palette.background)
                    .border_1()
                    .border_color(palette.border)
                    .child(
                        h_flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .text_size(px(12.))
                                    .font_semibold()
                                    .text_color(palette.accent)
                                    .child("实时卡片样式预览"),
                            )
                            .child(
                                Button::new("set-reset-card-style-btn")
                                    .ghost()
                                    .xsmall()
                                    .icon(LucideIcon::RotateCcw)
                                    .label("恢复默认样式")
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        view.reset_topic_card_style(cx);
                                    })),
                            ),
                    )
                    .child(render_topic_card_visual(
                        "settings-preview-topic-card",
                        &sample_topic,
                        Some(&sample_cat),
                        s,
                        palette,
                        false,
                        false,
                        true,
                        None,
                    ))
                    .into_any_element(),
                v_flex()
                    .gap_1p5()
                    .child(
                        div()
                            .text_size(px(13.))
                            .font_medium()
                            .text_color(palette.text_primary)
                            .child(format!(
                                "卡片标题字号（当前 {} px）",
                                s.card_title_font_size
                            )),
                    )
                    .child(
                        h_flex()
                            .gap_1p5()
                            .flex_wrap()
                            .children(TITLE_SIZES.into_iter().enumerate().map(|(idx, size_px)| {
                                Self::render_chip_btn(
                                    ("set-card-title-px", idx),
                                    format!("{size_px} px"),
                                    s.card_title_font_size == size_px,
                                    palette,
                                    cx.listener(move |view, _, _, cx| {
                                        view.set_card_title_font_size(size_px, cx);
                                    }),
                                )
                            })),
                    )
                    .into_any_element(),
                Self::render_toggle_row(
                    "set-compact-density-btn",
                    "紧凑型话题卡片",
                    "减少行内边距与卡片外距，同等窗口高度展示更多主题帖",
                    s.compact_card_density,
                    palette,
                    cx.listener(|view, _, _, cx| {
                        view.toggle_compact_card_density(cx);
                    }),
                ),
                Self::render_toggle_row(
                    "set-show-excerpt-btn",
                    "显示话题正文摘要（最多 2 行）",
                    "在卡片标题下方预览列表接口返回的前两行首楼摘要",
                    s.show_topic_excerpt,
                    palette,
                    cx.listener(|view, _, _, cx| {
                        view.toggle_show_topic_excerpt(cx);
                    }),
                ),
                Self::render_toggle_row(
                    "set-show-avatar-btn",
                    "显示发帖人圆形头像",
                    "在话题卡片左侧显示 36px 圆形作者头像",
                    s.show_topic_avatar,
                    palette,
                    cx.listener(|view, _, _, cx| {
                        view.toggle_show_topic_avatar(cx);
                    }),
                ),
                Self::render_toggle_row(
                    "set-show-author-name-btn",
                    "显示发帖人昵称",
                    "控制卡片元信息左上方的作者昵称展示",
                    s.show_topic_author_name,
                    palette,
                    cx.listener(|view, _, _, cx| {
                        view.toggle_show_topic_author_name(cx);
                    }),
                ),
                Self::render_toggle_row(
                    "set-show-created-time-btn",
                    "显示发布与活跃时间",
                    "控制卡片右上方的发帖时段着色与最后回复相对时间",
                    s.show_topic_created_time,
                    palette,
                    cx.listener(|view, _, _, cx| {
                        view.toggle_show_topic_created_time(cx);
                    }),
                ),
                Self::render_toggle_row(
                    "set-show-category-btn",
                    "显示所属板块标记",
                    "在卡片底部展示板块颜色方标与分类名称",
                    s.show_topic_category,
                    palette,
                    cx.listener(|view, _, _, cx| {
                        view.toggle_show_topic_category(cx);
                    }),
                ),
                Self::render_toggle_row(
                    "set-show-tags-btn",
                    "显示话题标签",
                    "在卡片底部展示最多 4 个 #标签 徽章",
                    s.show_topic_tags,
                    palette,
                    cx.listener(|view, _, _, cx| {
                        view.toggle_show_topic_tags(cx);
                    }),
                ),
                Self::render_toggle_row(
                    "set-show-stats-replies-btn",
                    "显示回复数统计",
                    "在卡片右下角展示话题总回复条数与热议高亮色",
                    s.show_topic_stats_replies,
                    palette,
                    cx.listener(|view, _, _, cx| {
                        view.toggle_show_topic_stats_replies(cx);
                    }),
                ),
                Self::render_toggle_row(
                    "set-show-stats-likes-btn",
                    "显示点赞数统计",
                    "在卡片右下角展示主楼/话题总点赞数量",
                    s.show_topic_stats_likes,
                    palette,
                    cx.listener(|view, _, _, cx| {
                        view.toggle_show_topic_stats_likes(cx);
                    }),
                ),
                Self::render_toggle_row(
                    "set-show-stats-views-btn",
                    "显示浏览量统计",
                    "在卡片右下角展示话题累计浏览次数",
                    s.show_topic_stats_views,
                    palette,
                    cx.listener(|view, _, _, cx| {
                        view.toggle_show_topic_stats_views(cx);
                    }),
                ),
            ],
        )
    }

    fn render_compact_switch(checked: bool, palette: &ClaudePalette) -> AnyElement {
        let track = if checked {
            div()
                .w(px(36.))
                .h(px(20.))
                .rounded_full()
                .px(px(2.5))
                .flex()
                .items_center()
                .justify_end()
                .bg(palette.accent)
                .child(div().w(px(15.)).h(px(15.)).rounded_full().bg(palette.on_accent))
        } else {
            div()
                .w(px(36.))
                .h(px(20.))
                .rounded_full()
                .px(px(2.5))
                .flex()
                .items_center()
                .justify_start()
                .bg(palette.surface3)
                .border_1()
                .border_color(palette.border_strong)
                .child(div().w(px(15.)).h(px(15.)).rounded_full().bg(palette.background))
        };
        h_flex()
            .items_center()
            .gap_2()
            .child(
                div()
                    .text_size(px(11.5))
                    .when(checked, |d| d.font_semibold().text_color(palette.accent))
                    .when(!checked, |d| d.text_color(palette.text_muted))
                    .child(if checked { "显示" } else { "隐藏" }),
            )
            .child(track)
            .into_any_element()
    }

    fn render_navigation_rail_section(
        &self,
        palette: &ClaudePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let rail_cfg = &self.app_settings.rail;
        let site_name = self.active_site.display_name();
        let resolved_features = resolve_rail_features(&rail_cfg.feature_shortcuts);
        let feature_total = resolved_features.len();

        let feature_card = Self::render_settings_card(
            "左侧功能快捷入口",
            "自定义左侧顶部快捷功能按钮是否显示及展示顺序（修改即时同步生效；微应用入口将在后续版本开放）",
            palette,
            vec![
                v_flex()
                    .gap_2()
                    .children(resolved_features.into_iter().enumerate().map(|(idx, entry)| {
                        let desc = entry.descriptor;
                        let feat_id_up = desc.id;
                        let feat_id_down = desc.id;
                        let feat_id_toggle = desc.id;
                        let visible = entry.visible;
                        let can_up = idx > 0;
                        let can_down = idx + 1 < feature_total;
                        let icon_el: Icon = match desc.action {
                            RailFeatureAction::NewTopic => LucideIcon::SquarePen.into(),
                            RailFeatureAction::Downloads => LucideIcon::Download.into(),
                            RailFeatureAction::Chat => LucideIcon::MessagesSquare.into(),
                            RailFeatureAction::Bookmarks => LucideIcon::Bookmark.into(),
                            RailFeatureAction::ReadLater => LucideIcon::Clock.into(),
                        };

                        h_flex()
                            .id(("set-rail-feat-row", idx))
                            .w_full()
                            .px_3()
                            .py_2()
                            .gap_3()
                            .items_center()
                            .justify_between()
                            .rounded(px(9.))
                            .bg(palette.background)
                            .border_1()
                            .border_color(if visible {
                                palette.border.opacity(0.85)
                            } else {
                                palette.border.opacity(0.45)
                            })
                            .child(
                                h_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .items_center()
                                    .gap_2p5()
                                    .child(
                                        div()
                                            .w(px(30.))
                                            .h(px(30.))
                                            .flex_shrink_0()
                                            .rounded(px(8.))
                                            .bg(if visible {
                                                palette.accent_soft
                                            } else {
                                                palette.surface2
                                            })
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .child(icon_el.size(px(16.)).text_color(if visible {
                                                palette.accent
                                            } else {
                                                palette.text_muted
                                            })),
                                    )
                                    .child(
                                        v_flex()
                                            .flex_1()
                                            .min_w_0()
                                            .gap(px(1.))
                                            .child(
                                                div()
                                                    .truncate()
                                                    .text_size(px(13.))
                                                    .font_semibold()
                                                    .text_color(if visible {
                                                        palette.text_primary
                                                    } else {
                                                        palette.text_secondary
                                                    })
                                                    .child(desc.label),
                                            )
                                            .child(
                                                div()
                                                    .truncate()
                                                    .text_size(px(11.5))
                                                    .text_color(palette.text_muted)
                                                    .child(desc.description),
                                            ),
                                    ),
                            )
                            .child(
                                h_flex()
                                    .flex_shrink_0()
                                    .items_center()
                                    .gap_1p5()
                                    .child(
                                        Button::new(("set-rail-feat-up", idx))
                                            .ghost()
                                            .xsmall()
                                            .disabled(!can_up)
                                            .icon(LucideIcon::ArrowUp)
                                            .tooltip("上移一位")
                                            .on_click(cx.listener(move |view, _, _, cx| {
                                                view.move_rail_feature(feat_id_up, -1, cx);
                                            })),
                                    )
                                    .child(
                                        Button::new(("set-rail-feat-down", idx))
                                            .ghost()
                                            .xsmall()
                                            .disabled(!can_down)
                                            .icon(LucideIcon::ArrowDown)
                                            .tooltip("下移一位")
                                            .on_click(cx.listener(move |view, _, _, cx| {
                                                view.move_rail_feature(feat_id_down, 1, cx);
                                            })),
                                    )
                                    .child(
                                        div()
                                            .id(("set-rail-feat-toggle", idx))
                                            .pl_1p5()
                                            .cursor_pointer()
                                            .on_click(cx.listener(move |view, _, _, cx| {
                                                view.toggle_rail_feature_visibility(
                                                    feat_id_toggle,
                                                    cx,
                                                );
                                            }))
                                            .child(Self::render_compact_switch(visible, palette)),
                                    ),
                            )
                    }))
                    .child(
                        h_flex()
                            .pt_1()
                            .justify_end()
                            .child(
                                Button::new("set-rail-feat-reset-btn")
                                    .ghost()
                                    .small()
                                    .icon(IconName::RefreshCw)
                                    .label("恢复功能默认显隐与顺序")
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        view.reset_rail_features_default(cx);
                                    })),
                            ),
                    )
                    .into_any_element(),
            ],
        );

        let cat_cap = rail_cfg.max_quick_categories;
        let cat_cap_label = if cat_cap == 0 {
            "不限制".to_string()
        } else {
            format!("最多 {cat_cap} 个")
        };
        let pinned_cats = &self.top_level_quick_categories;
        let cat_total = pinned_cats.len();
        let unpinned_cats: Vec<SiteCategory> = self
            .ordered_categories
            .iter()
            .filter(|entry| !self.is_category_pinned_in_rail(entry.category.id))
            .map(|entry| entry.category.clone())
            .collect();

        let categories_card = Self::render_settings_card(
            "快捷板块入口（按站点独立保存）",
            "控制当前站点在左侧栏展示的快捷板块、显示上限与全部分类抽屉入口；超出上限仅暂隐，不会移除已固定列表",
            palette,
            vec![
                Self::render_toggle_row(
                    "set-rail-show-cats-btn",
                    "显示左侧快捷板块",
                    "关闭后左侧栏不再展示固定板块图标，但仍可通过顶部芯片与搜索筛选板块",
                    rail_cfg.show_quick_categories,
                    palette,
                    cx.listener(|view, _, _, cx| {
                        view.toggle_rail_show_quick_categories(cx);
                    }),
                ),
                Self::render_action_row(
                    "左侧快捷板块显示上限",
                    "调节左侧栏最多展示多少个快捷板块（可设 1~20 或不限；默认 6 个）",
                    h_flex()
                        .items_center()
                        .gap_1p5()
                        .child(
                            Button::new("set-rail-cat-cap-dec")
                                .ghost()
                                .small()
                                .disabled(cat_cap == 1)
                                .label("-")
                                .on_click(cx.listener(|view, _, _, cx| {
                                    view.step_rail_max_quick_categories(-1, cx);
                                })),
                        )
                        .child(
                            div()
                                .min_w(px(74.))
                                .px_2p5()
                                .py_1()
                                .rounded(px(6.))
                                .bg(palette.background)
                                .border_1()
                                .border_color(palette.border)
                                .text_center()
                                .text_size(px(12.))
                                .font_semibold()
                                .text_color(palette.text_primary)
                                .child(cat_cap_label),
                        )
                        .child(
                            Button::new("set-rail-cat-cap-inc")
                                .ghost()
                                .small()
                                .disabled(cat_cap == MAX_RAIL_QUICK_CATEGORIES_CAP)
                                .label("+")
                                .on_click(cx.listener(|view, _, _, cx| {
                                    view.step_rail_max_quick_categories(1, cx);
                                })),
                        )
                        .child(
                            Button::new("set-rail-cat-cap-unlim")
                                .ghost()
                                .small()
                                .label(if cat_cap == 0 {
                                    format!("恢复默认 ({DEFAULT_RAIL_MAX_QUICK_CATEGORIES})")
                                } else {
                                    "不限".to_string()
                                })
                                .on_click(cx.listener(move |view, _, _, cx| {
                                    let next = if cat_cap == 0 {
                                        DEFAULT_RAIL_MAX_QUICK_CATEGORIES
                                    } else {
                                        0
                                    };
                                    view.set_rail_max_quick_categories(next, cx);
                                })),
                        ),
                    palette,
                ),
                Self::render_toggle_row(
                    "set-rail-show-drawer-btn",
                    "显示「全部板块与标签 (+)」按钮",
                    "在左侧板块区底部保留快速展开全部分类与热门标签抽屉的按钮",
                    rail_cfg.show_all_drawer_button,
                    palette,
                    cx.listener(|view, _, _, cx| {
                        view.toggle_rail_show_all_drawer_button(cx);
                    }),
                ),
                v_flex()
                    .gap_2()
                    .child(
                        h_flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .text_size(px(12.5))
                                    .font_semibold()
                                    .text_color(palette.text_primary)
                                    .child(format!(
                                        "{site_name} 已固定快捷板块（{cat_total} 个）"
                                    )),
                            )
                            .child(
                                Button::new("set-rail-cats-reset-btn")
                                    .ghost()
                                    .xsmall()
                                    .icon(IconName::RefreshCw)
                                    .label("恢复站点默认")
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        view.reset_quick_categories(cx);
                                    })),
                            ),
                    )
                    .when(pinned_cats.is_empty(), |col| {
                        col.child(
                            div()
                                .p_3()
                                .rounded(px(8.))
                                .bg(palette.background)
                                .text_size(px(12.))
                                .text_color(palette.text_muted)
                                .child("当前站点暂未固定任何快捷板块，可从下方列表快速添加或恢复站点默认"),
                        )
                    })
                    .when(!pinned_cats.is_empty(), |col| {
                        col.child(
                            v_flex()
                                .gap_1()
                                .children(pinned_cats.iter().enumerate().map(|(idx, cat)| {
                                    let cid = cat.id;
                                    let dot = resolve_category_color(&cat.color, palette.dark);
                                    let over_cap =
                                        cat_cap > 0 && idx >= cat_cap as usize;
                                    h_flex()
                                        .id(("set-rail-cat-row", cid as usize))
                                        .w_full()
                                        .px_2p5()
                                        .py_1p5()
                                        .items_center()
                                        .justify_between()
                                        .gap_2()
                                        .rounded(px(8.))
                                        .bg(palette.background)
                                        .border_1()
                                        .border_color(palette.border.opacity(0.65))
                                        .child(
                                            h_flex()
                                                .flex_1()
                                                .min_w_0()
                                                .items_center()
                                                .gap_2()
                                                .child(render_category_icon(cat, dot, px(16.)))
                                                .child(
                                                    div()
                                                        .truncate()
                                                        .text_size(px(12.5))
                                                        .font_medium()
                                                        .text_color(if over_cap {
                                                            palette.text_muted
                                                        } else {
                                                            palette.text_primary
                                                        })
                                                        .child(cat.name.clone()),
                                                )
                                                .when(over_cap, |row| {
                                                    row.child(
                                                        div()
                                                            .px_1p5()
                                                            .py(px(1.))
                                                            .rounded(px(4.))
                                                            .bg(palette.surface2)
                                                            .text_size(px(10.5))
                                                            .text_color(palette.text_muted)
                                                            .child("超出上限暂隐"),
                                                    )
                                                }),
                                        )
                                        .child(
                                            h_flex()
                                                .flex_shrink_0()
                                                .items_center()
                                                .gap_1()
                                                .child(
                                                    Button::new(("set-rail-cat-up", cid as usize))
                                                        .ghost()
                                                        .xsmall()
                                                        .disabled(idx == 0)
                                                        .icon(LucideIcon::ArrowUp)
                                                        .on_click(cx.listener(move |view, _, _, cx| {
                                                            view.move_quick_category(cid, -1, cx);
                                                        })),
                                                )
                                                .child(
                                                    Button::new(("set-rail-cat-down", cid as usize))
                                                        .ghost()
                                                        .xsmall()
                                                        .disabled(idx + 1 >= cat_total)
                                                        .icon(LucideIcon::ArrowDown)
                                                        .on_click(cx.listener(move |view, _, _, cx| {
                                                            view.move_quick_category(cid, 1, cx);
                                                        })),
                                                )
                                                .child(
                                                    Button::new(("set-rail-cat-rm", cid as usize))
                                                        .ghost()
                                                        .xsmall()
                                                        .icon(IconName::Close)
                                                        .tooltip("从左侧快捷栏移除")
                                                        .on_click(cx.listener(move |view, _, _, cx| {
                                                            view.toggle_pin_quick_category(cid, cx);
                                                        })),
                                                ),
                                        )
                                })),
                        )
                    })
                    .when(!unpinned_cats.is_empty(), |col| {
                        col.child(
                            v_flex()
                                .pt_1()
                                .gap_1p5()
                                .child(
                                    div()
                                        .text_size(px(12.))
                                        .text_color(palette.text_muted)
                                        .child("快速添加板块到左侧栏："),
                                )
                                .child(
                                    h_flex().flex_wrap().gap_1p5().children(
                                        unpinned_cats.into_iter().take(16).map(|cat| {
                                            let cid = cat.id;
                                            let dot =
                                                resolve_category_color(&cat.color, palette.dark);
                                            h_flex()
                                                .id(("set-rail-cat-add", cid as usize))
                                                .px_2p5()
                                                .py_1()
                                                .rounded_full()
                                                .cursor_pointer()
                                                .items_center()
                                                .gap_1()
                                                .bg(palette.background)
                                                .border_1()
                                                .border_color(palette.border.opacity(0.75))
                                                .hover(|s| {
                                                    s.border_color(palette.accent)
                                                        .bg(palette.accent_soft)
                                                })
                                                .on_click(cx.listener(move |view, _, _, cx| {
                                                    view.toggle_pin_quick_category(cid, cx);
                                                }))
                                                .child(render_category_icon(&cat, dot, px(13.)))
                                                .child(
                                                    div()
                                                        .text_size(px(12.))
                                                        .text_color(palette.text_secondary)
                                                        .child(format!("+ {}", cat.name)),
                                                )
                                        }),
                                    ),
                                ),
                        )
                    })
                    .into_any_element(),
            ],
        );

        let tag_cap = rail_cfg.max_quick_tags;
        let tag_cap_label = if tag_cap == 0 {
            "不限制".to_string()
        } else {
            format!("最多 {tag_cap} 个")
        };
        let pinned_tags = self.pinned_quick_tags_for_current_site();
        let tag_total = pinned_tags.len();
        let unpinned_hot_tags: Vec<_> = self
            .top_tags
            .iter()
            .filter(|t| {
                !self.is_tag_pinned_in_rail(t.storage_key())
                    && !self.is_tag_pinned_in_rail(t.display_name())
            })
            .cloned()
            .collect();

        let tags_card = Self::render_settings_card(
            "快捷标签入口（首字图标 · 按站点保存）",
            "固定常用标签到左侧栏，窄栏自动以标签首字生成彩色徽标图标，支持自定义添加、排序与显示上限控制",
            palette,
            vec![
                Self::render_toggle_row(
                    "set-rail-show-tags-btn",
                    "显示左侧快捷标签",
                    "关闭后左侧栏暂不显示固定标签入口，仍可保留列表稍后重新开启",
                    rail_cfg.show_quick_tags,
                    palette,
                    cx.listener(|view, _, _, cx| {
                        view.toggle_rail_show_quick_tags(cx);
                    }),
                ),
                Self::render_action_row(
                    "左侧快捷标签显示上限",
                    "控制左侧栏最多展示多少个快捷标签（可设 1~12 或不限；默认 5 个）",
                    h_flex()
                        .items_center()
                        .gap_1p5()
                        .child(
                            Button::new("set-rail-tag-cap-dec")
                                .ghost()
                                .small()
                                .disabled(tag_cap == 1)
                                .label("-")
                                .on_click(cx.listener(|view, _, _, cx| {
                                    view.step_rail_max_quick_tags(-1, cx);
                                })),
                        )
                        .child(
                            div()
                                .min_w(px(74.))
                                .px_2p5()
                                .py_1()
                                .rounded(px(6.))
                                .bg(palette.background)
                                .border_1()
                                .border_color(palette.border)
                                .text_center()
                                .text_size(px(12.))
                                .font_semibold()
                                .text_color(palette.text_primary)
                                .child(tag_cap_label),
                        )
                        .child(
                            Button::new("set-rail-tag-cap-inc")
                                .ghost()
                                .small()
                                .disabled(tag_cap == MAX_RAIL_QUICK_TAGS_CAP)
                                .label("+")
                                .on_click(cx.listener(|view, _, _, cx| {
                                    view.step_rail_max_quick_tags(1, cx);
                                })),
                        )
                        .child(
                            Button::new("set-rail-tag-cap-unlim")
                                .ghost()
                                .small()
                                .label(if tag_cap == 0 {
                                    format!("恢复默认 ({DEFAULT_RAIL_MAX_QUICK_TAGS})")
                                } else {
                                    "不限".to_string()
                                })
                                .on_click(cx.listener(move |view, _, _, cx| {
                                    let next = if tag_cap == 0 {
                                        DEFAULT_RAIL_MAX_QUICK_TAGS
                                    } else {
                                        0
                                    };
                                    view.set_rail_max_quick_tags(next, cx);
                                })),
                        ),
                    palette,
                ),
                v_flex()
                    .gap_2()
                    .child(
                        h_flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .text_size(px(12.5))
                                    .font_semibold()
                                    .text_color(palette.text_primary)
                                    .child(format!(
                                        "{site_name} 已固定快捷标签（{tag_total} 个）"
                                    )),
                            )
                            .when(!pinned_tags.is_empty(), |hdr| {
                                hdr.child(
                                    Button::new("set-rail-tags-clear-btn")
                                        .ghost()
                                        .xsmall()
                                        .icon(LucideIcon::Trash)
                                        .label("清空标签")
                                        .on_click(cx.listener(|view, _, _, cx| {
                                            view.clear_quick_tags_for_current_site(cx);
                                        })),
                                )
                            }),
                    )
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .child(Input::new(&self.settings_rail_tag_input).small()),
                            )
                            .child(
                                Button::new("set-rail-tag-add-btn")
                                    .primary()
                                    .small()
                                    .icon(IconName::Plus)
                                    .label("添加快捷标签")
                                    .on_click(cx.listener(|view, _, window, cx| {
                                        view.add_custom_quick_tag_from_settings_input(window, cx);
                                    })),
                            ),
                    )
                    .when(pinned_tags.is_empty(), |col| {
                        col.child(
                            div()
                                .p_3()
                                .rounded(px(8.))
                                .bg(palette.background)
                                .text_size(px(12.))
                                .text_color(palette.text_muted)
                                .child("暂未固定快捷标签，可在上方输入标签名，或从下方热门标签 / 左侧「+」抽屉中一键固定"),
                        )
                    })
                    .when(!pinned_tags.is_empty(), |col| {
                        col.child(
                            v_flex()
                                .gap_1()
                                .children(pinned_tags.into_iter().enumerate().map(|(idx, tag)| {
                                    let display = self.resolve_quick_tag(&tag).display_name().to_string();
                                    let tag_up = tag.clone();
                                    let tag_down = tag.clone();
                                    let tag_rm = tag.clone();
                                    let over_cap =
                                        tag_cap > 0 && idx >= tag_cap as usize;
                                    h_flex()
                                        .id(("set-rail-tag-row", idx))
                                        .w_full()
                                        .px_2p5()
                                        .py_1p5()
                                        .items_center()
                                        .justify_between()
                                        .gap_2()
                                        .rounded(px(8.))
                                        .bg(palette.background)
                                        .border_1()
                                        .border_color(palette.border.opacity(0.65))
                                        .child(
                                            h_flex()
                                                .flex_1()
                                                .min_w_0()
                                                .items_center()
                                                .gap_2()
                                                .child(render_tag_initial_badge(
                                                    &display,
                                                    px(22.),
                                                    px(6.),
                                                    px(12.),
                                                    !over_cap,
                                                    palette,
                                                ))
                                                .child(
                                                    div()
                                                        .truncate()
                                                        .text_size(px(12.5))
                                                        .font_medium()
                                                        .text_color(if over_cap {
                                                            palette.text_muted
                                                        } else {
                                                            palette.text_primary
                                                        })
                                                        .child(format!("#{display}")),
                                                )
                                                .when(over_cap, |row| {
                                                    row.child(
                                                        div()
                                                            .px_1p5()
                                                            .py(px(1.))
                                                            .rounded(px(4.))
                                                            .bg(palette.surface2)
                                                            .text_size(px(10.5))
                                                            .text_color(palette.text_muted)
                                                            .child("超出上限暂隐"),
                                                    )
                                                }),
                                        )
                                        .child(
                                            h_flex()
                                                .flex_shrink_0()
                                                .items_center()
                                                .gap_1()
                                                .child(
                                                    Button::new(("set-rail-tag-up", idx))
                                                        .ghost()
                                                        .xsmall()
                                                        .disabled(idx == 0)
                                                        .icon(LucideIcon::ArrowUp)
                                                        .on_click(cx.listener(move |view, _, _, cx| {
                                                            view.move_quick_tag(&tag_up, -1, cx);
                                                        })),
                                                )
                                                .child(
                                                    Button::new(("set-rail-tag-down", idx))
                                                        .ghost()
                                                        .xsmall()
                                                        .disabled(idx + 1 >= tag_total)
                                                        .icon(LucideIcon::ArrowDown)
                                                        .on_click(cx.listener(move |view, _, _, cx| {
                                                            view.move_quick_tag(&tag_down, 1, cx);
                                                        })),
                                                )
                                                .child(
                                                    Button::new(("set-rail-tag-rm", idx))
                                                        .ghost()
                                                        .xsmall()
                                                        .icon(IconName::Close)
                                                        .tooltip("从左侧快捷标签移除")
                                                        .on_click(cx.listener(move |view, _, _, cx| {
                                                            view.toggle_pin_quick_tag(&tag_rm, cx);
                                                        })),
                                                ),
                                        )
                                })),
                        )
                    })
                    .when(!unpinned_hot_tags.is_empty(), |col| {
                        col.child(
                            v_flex()
                                .pt_1()
                                .gap_1p5()
                                .child(
                                    div()
                                        .text_size(px(12.))
                                        .text_color(palette.text_muted)
                                        .child("从当前站点热门标签快速固定："),
                                )
                                .child(
                                    h_flex().flex_wrap().gap_1p5().children(
                                        unpinned_hot_tags.into_iter().enumerate().map(
                                            |(idx, tag)| {
                                                let tag_add = tag.clone();
                                                let display = tag.display_name().to_string();
                                                h_flex()
                                                    .id(("set-rail-hot-tag-add", idx))
                                                    .px_2p5()
                                                    .py_1()
                                                    .rounded_full()
                                                    .cursor_pointer()
                                                    .items_center()
                                                    .gap_1()
                                                    .bg(palette.background)
                                                    .border_1()
                                                    .border_color(palette.border.opacity(0.75))
                                                    .hover(|s| {
                                                        s.border_color(palette.accent)
                                                            .bg(palette.accent_soft)
                                                    })
                                                    .on_click(cx.listener(move |view, _, _, cx| {
                                                        view.toggle_pin_quick_tag_item(&tag_add, cx);
                                                    }))
                                                    .child(render_tag_initial_badge(
                                                        &display,
                                                        px(16.),
                                                        px(4.),
                                                        px(10.),
                                                        false,
                                                        palette,
                                                    ))
                                                    .child(
                                                        div()
                                                            .text_size(px(12.))
                                                            .text_color(palette.text_secondary)
                                                            .child(format!("#{display}")),
                                                    )
                                            },
                                        ),
                                    ),
                                ),
                        )
                    })
                    .into_any_element(),
            ],
        );

        v_flex()
            .w_full()
            .gap_4()
            .when_some(
                self.effective_settings_persist_error().map(str::to_string),
                |col, err_msg| {
                col.child(
                    h_flex()
                        .w_full()
                        .px_4()
                        .py_2p5()
                        .gap_3()
                        .items_center()
                        .justify_between()
                        .rounded(px(10.))
                        .bg(palette.surface1)
                        .border_1()
                        .border_color(palette.error.opacity(0.65))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_size(px(12.5))
                                .text_color(palette.error)
                                .child(err_msg),
                        )
                        .child(
                            Button::new("set-rail-retry-persist-btn")
                                .ghost()
                                .small()
                                .icon(IconName::RefreshCw)
                                .label("重试保存")
                                .on_click(cx.listener(|view, _, _, cx| {
                                    view.persist_settings_with_feedback(cx);
                                })),
                        ),
                )
            })
            .child(feature_card)
            .child(categories_card)
            .child(tags_card)
            .into_any_element()
    }

    fn render_reading_composer_section(
        &self,
        palette: &ClaudePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let s = &self.app_settings;
        Self::render_settings_card(
            "阅读体验、排版与发帖交互",
            "控制楼层续读、盘古之白自动空格、外链打开方式、实时推流与非模态编辑器行为",
            palette,
            vec![
                Self::render_toggle_row(
                    "set-reading-rail-btn",
                    "默认展开右侧阅读时间轴",
                    "展示楼层进度的悬浮时间轴，支持目录和楼层跳转",
                    s.show_reading_rail,
                    palette,
                    cx.listener(|view, _, _, cx| {
                        view.toggle_reading_rail(cx);
                    }),
                ),
                Self::render_toggle_row(
                    "set-titlebar-score-pill-btn",
                    "在窗口标题栏显示预计积分胶囊",
                    "在窗口顶部标题栏右侧展示 LDC 预计获取积分（未连接时不显示，点击直达个人主页）",
                    s.show_titlebar_score_pill,
                    palette,
                    cx.listener(|view, _, _, cx| {
                        view.toggle_titlebar_score_pill(cx);
                    }),
                ),
                Self::render_toggle_row(
                    "set-pangu-spacing-btn",
                    "盘古之白（中英文混排自动加空格）",
                    "在帖子标题、摘要与正文的中文与英文字母/数字间自动插入可读空格（跳过代码块与网址）",
                    s.display_pangu_spacing,
                    palette,
                    cx.listener(|view, _, _, cx| {
                        view.toggle_display_pangu_spacing(cx);
                    }),
                ),
                Self::render_toggle_row(
                    "set-external-webview-btn",
                    "使用内置 WebView2 窗口打开外部链接",
                    "开启后点击文章外链/原帖链接用内置浏览窗打开；OAuth 账号授权仍始终调用系统浏览器",
                    s.open_external_links_in_webview,
                    palette,
                    cx.listener(|view, _, _, cx| {
                        view.toggle_open_external_links_in_webview(cx);
                    }),
                ),
                Self::render_toggle_row(
                    "set-auto-fetch-updates-btn",
                    "自动拉取当前话题实时新回复",
                    "开启时当 MessageBus 推送新楼层或编辑事件后自动拉取最新楼层；关闭则保持阅读位置静默",
                    s.auto_fetch_topic_updates,
                    palette,
                    cx.listener(|view, _, _, cx| {
                        view.toggle_auto_fetch_topic_updates(cx);
                    }),
                ),
                Self::render_toggle_row(
                    "set-auto-jump-btn",
                    "点开已读帖子自动跳至上次阅读位置",
                    "打开已有阅读进度的话题时，自动平滑滚动到上次停留的楼层",
                    s.auto_jump_last_read,
                    palette,
                    cx.listener(|view, _, _, cx| {
                        view.toggle_auto_jump_last_read(cx);
                    }),
                ),
                Self::render_toggle_row(
                    "set-docked-composer-btn",
                    "底部非模态停靠发帖/回复框",
                    "回复与发帖支持悬浮于右下角并可拖拽调节高度，边看楼层复制内容边撰写",
                    s.docked_composer,
                    palette,
                    cx.listener(|view, _, _, cx| {
                        view.toggle_docked_composer(cx);
                    }),
                ),
                Self::render_toggle_row(
                    "set-auto-save-draft-btn",
                    "自动保存云端草稿（保守频率）",
                    "开启后输入停顿 8 秒且距上次保存满 15 秒时同步云端，关闭后不自动上传草稿（可用 Ctrl+Enter 直接发送）",
                    s.composer_auto_save_draft,
                    palette,
                    cx.listener(|view, _, _, cx| {
                        view.toggle_composer_auto_save_draft(cx);
                    }),
                ),
                Self::render_toggle_row(
                    "set-read-timings-btn",
                    "自动同步阅读时长与已读楼层进度",
                    "向 Discourse 上报阅读进度（/topics/timings）以同步全平台已读徽章",
                    s.auto_report_read_timings,
                    palette,
                    cx.listener(|view, _, _, cx| {
                        view.toggle_auto_report_read_timings(cx);
                    }),
                ),
            ],
        )
    }

    fn render_notifications_section(
        &self,
        palette: &ClaudePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let s = &self.app_settings;
        Self::render_settings_card(
            "Windows 系统通知与隐私便捷能力",
            "配置 Windows 原生弹窗推送策略、匿名分享与剪贴板链接快速识别",
            palette,
            vec![
                Self::render_toggle_row(
                    "set-win-toast-btn",
                    "启用 Windows 原生桌面通知弹窗",
                    "总开关：收到实时推送时通过 Windows 通知中心弹出横幅提醒",
                    s.windows_toast_enabled,
                    palette,
                    cx.listener(|view, _, _, cx| {
                        view.toggle_windows_toast_enabled(cx);
                    }),
                ),
                Self::render_toggle_row(
                    "set-win-notif-toast-btn",
                    "论坛回复 / 提及 / 站内通知触发系统弹窗",
                    "当被他人回复、@提及或收到私信提醒时推送 Windows 通知",
                    s.windows_toast_for_notifications,
                    palette,
                    cx.listener(|view, _, _, cx| {
                        view.toggle_windows_toast_notifications(cx);
                    }),
                ),
                Self::render_toggle_row(
                    "set-win-chat-toast-btn",
                    "Discourse Chat 新聊天消息触发系统弹窗",
                    "在频道或私聊收到新聊天消息时弹窗提醒（不会自发自收刷屏）",
                    s.windows_toast_for_chat,
                    palette,
                    cx.listener(|view, _, _, cx| {
                        view.toggle_windows_toast_chat(cx);
                    }),
                ),
                Self::render_action_row(
                    "测试 Windows 桌面通知",
                    "立即向 Windows 系统发送一条示例弹窗以验证通知权限",
                    Button::new("set-test-win-toast-btn")
                        .primary()
                        .small()
                        .icon(LucideIcon::Bell)
                        .label("发送测试弹窗")
                        .on_click(cx.listener(|view, _, _, cx| {
                            view.send_test_windows_toast(cx);
                        })),
                    palette,
                ),
                Self::render_toggle_row(
                    "set-anon-share-btn",
                    "默认复制匿名分享链接",
                    "开启后复制帖子链接不再附带 ?u=你的用户名 参数，更好保护个人隐私",
                    s.anonymous_share_links,
                    palette,
                    cx.listener(|view, _, _, cx| {
                        view.toggle_anonymous_share_links(cx);
                    }),
                ),
                Self::render_toggle_row(
                    "set-clipboard-link-btn",
                    "剪贴板社区链接自动检测",
                    "切回主窗口时自动识别剪贴板中当前活跃站点（/t/）的话题链接并弹出「打开话题」直达提示",
                    s.clipboard_link_detection,
                    palette,
                    cx.listener(|view, _, _, cx| {
                        view.toggle_clipboard_link_detection(cx);
                    }),
                ),
            ],
        )
    }

    fn render_content_filter_section(
        &self,
        palette: &ClaudePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let s = &self.app_settings;
        Self::render_settings_card(
            "内容过滤与屏蔽规则",
            "命中以下规则的话题将在中栏话题流实时隐藏（支持标题/摘要关键字与精确用户名）",
            palette,
            vec![
                Self::render_toggle_row(
                    "set-show-filtered-notice-btn",
                    "在列表顶部显示“已屏蔽 N 篇话题”轻提示",
                    "当有话题被关键字或黑名单过滤时，在中栏顶部分类条下方展示隐藏计数与快捷规则入口",
                    s.show_filtered_notice,
                    palette,
                    cx.listener(|view, _, _, cx| {
                        view.toggle_show_filtered_notice(cx);
                    }),
                ),
                v_flex()
                    .gap_2()
                    .child(
                        div()
                            .text_size(px(13.))
                            .font_medium()
                            .text_color(palette.text_primary)
                            .child("屏蔽话题关键词（不区分大小写）"),
                    )
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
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
                    .gap_2()
                    .pt_2()
                    .border_t_1()
                    .border_color(palette.border.opacity(0.6))
                    .child(
                        div()
                            .text_size(px(13.))
                            .font_medium()
                            .text_color(palette.text_primary)
                            .child("屏蔽用户名（作者匹配将自动隐藏）"),
                    )
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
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
                                    .label("添加屏蔽用户")
                                    .on_click(cx.listener(|view, _, window, cx| {
                                        view.add_blocked_username(window, cx);
                                    })),
                            ),
                    )
                    .child(Self::render_removable_chips(
                        "set-user-chip",
                        &s.blocked_usernames,
                        "当前未设置屏蔽用户",
                        palette,
                        |view, idx, cx| view.remove_blocked_username(idx, cx),
                        cx,
                    ))
                    .into_any_element(),
            ],
        )
    }

    fn render_network_proxy_section(
        &self,
        palette: &ClaudePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let s = &self.app_settings;
        let current_log_level = s.log_level;
        let env_log_override = is_env_log_override_active();
        let cf_label = match self.cf_verify_phase {
            CfVerifyPhase::AutoVerifying => "后台自动过盾中...",
            CfVerifyPhase::ManualRequired => "等待手动过盾",
            CfVerifyPhase::Idle if self.cf_challenge_url.is_some() => "需要过盾校验",
            CfVerifyPhase::Idle => "正常直通",
        };
        let cf_color = match self.cf_verify_phase {
            CfVerifyPhase::AutoVerifying => palette.accent,
            CfVerifyPhase::ManualRequired => palette.warning,
            CfVerifyPhase::Idle if self.cf_challenge_url.is_some() => palette.warning,
            CfVerifyPhase::Idle => palette.success,
        };
        let auth_label = match &self.current_user {
            Some(u) => format!("已登录 @{}", u.username),
            None => "未登录（访客）".to_string(),
        };
        let proxy_status_label = match s.active_proxy_url() {
            Some(url) => format!("已启用自定义代理：{url}"),
            None => match &self.doh_status.active_state {
                DohActiveState::GatewayRunning => format!(
                    "DoH + ECH 网关接管中（{}）",
                    self.doh_status.proxy_url.as_deref().unwrap_or("127.0.0.1")
                ),
                DohActiveState::DohOnly => format!(
                    "仅 DoH 加密解析生效中（{}）",
                    self.doh_status.effective_server_name
                ),
                _ => "当前使用系统默认直连".to_string(),
            },
        };
        let logs_preview_text = if self.recent_logs_preview.trim().is_empty() {
            "（今天暂无已落盘日志文件，或在首次错误/网络请求后点击上方「刷新日志」）".to_string()
        } else {
            self.recent_logs_preview.clone()
        };

        let proxy_and_logs_card = Self::render_settings_card(
            "网络、自动过盾与日志诊断",
            "实时查看站内连通健康态、自动/手动 WebView2 过盾、代理热更新及运行日志诊断",
            palette,
            vec![
                // 网络健康与状态概览条
                h_flex()
                    .p_3()
                    .rounded(px(10.))
                    .bg(palette.background)
                    .border_1()
                    .border_color(palette.border)
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .flex_wrap()
                    .child(
                        h_flex()
                            .items_center()
                            .gap_3()
                            .flex_wrap()
                            .child(Self::render_status_pill(
                                Icon::new(LucideIcon::User),
                                &auth_label,
                                if self.current_user.is_some() {
                                    palette.success
                                } else {
                                    palette.text_muted
                                },
                                palette,
                            ))
                            .child(Self::render_status_pill(
                                Icon::new(LucideIcon::Shield),
                                cf_label,
                                cf_color,
                                palette,
                            ))
                            .child(
                                div()
                                    .text_size(px(12.))
                                    .text_color(palette.text_muted)
                                    .child(proxy_status_label),
                            ),
                    )
                    .child(
                        Button::new("set-manual-cf-btn")
                            .primary()
                            .small()
                            .disabled(self.auth_in_flight)
                            .icon(LucideIcon::ShieldAlert)
                            .label("立即手动过盾")
                            .on_click(cx.listener(|view, _, _, cx| {
                                view.trigger_cf_shield_click(cx);
                            })),
                    )
                    .into_any_element(),
                Self::render_toggle_row(
                    "set-auto-cf-verify-btn",
                    "触发 Cloudflare 时尝试后台隐藏自动过盾",
                    "开启后遇到 403/503 CF 挑战先启动离屏 WebView2 无感通过；若失败或冷却中再弹出手动过盾提示",
                    s.auto_cf_verify,
                    palette,
                    cx.listener(|view, _, _, cx| {
                        view.toggle_auto_cf_verify(cx);
                    }),
                ),
                Self::render_toggle_row(
                    "set-proxy-enabled-btn",
                    "启用自定义网络代理",
                    "关闭时清空定制代理并沿用操作系统环境代理设置",
                    s.proxy_enabled,
                    palette,
                    cx.listener(|view, _, _, cx| {
                        view.toggle_proxy_enabled(cx);
                    }),
                ),
                v_flex()
                    .gap_2()
                    .child(
                        div()
                            .text_size(px(13.))
                            .font_medium()
                            .text_color(palette.text_primary)
                            .child("代理服务器地址（支持 http:// 或 socks5://）"),
                    )
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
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
                                    .label("应用并热更新")
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        view.apply_proxy_from_input(cx);
                                    })),
                            ),
                    )
                    .into_any_element(),
                // 本地磁盘运行日志诊断卡
                v_flex()
                    .gap_2()
                    .pt_2()
                    .border_t_1()
                    .border_color(palette.border.opacity(0.6))
                    .child(
                        h_flex()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .child(
                                h_flex()
                                    .items_center()
                                    .gap_1p5()
                                    .text_size(px(13.))
                                    .font_semibold()
                                    .text_color(palette.text_primary)
                                    .child(Icon::new(LucideIcon::Terminal).size(px(14.)))
                                    .child("本地运行日志诊断（最近 60 行）"),
                            )
                            .child(
                                h_flex()
                                    .gap_2()
                                    .child(
                                        Button::new("set-refresh-logs-btn")
                                            .ghost()
                                            .small()
                                            .icon(IconName::RefreshCw)
                                            .label("刷新日志")
                                            .on_click(cx.listener(|view, _, _, cx| {
                                                view.refresh_recent_logs_preview(cx);
                                            })),
                                    )
                                    .child(
                                        Button::new("set-open-logs-dir-btn")
                                            .ghost()
                                            .small()
                                            .icon(LucideIcon::FileText)
                                            .label("打开日志目录")
                                            .on_click(cx.listener(|view, _, _, cx| {
                                                view.open_logs_folder(cx);
                                            })),
                                    ),
                            ),
                    )
                    .child(
                        v_flex()
                            .gap_1p5()
                            .p_2p5()
                            .rounded(px(8.))
                            .bg(palette.background)
                            .border_1()
                            .border_color(palette.border)
                            .child(
                                h_flex()
                                    .items_center()
                                    .justify_between()
                                    .gap_3()
                                    .flex_wrap()
                                    .child(
                                        div()
                                            .text_size(px(12.5))
                                            .font_medium()
                                            .text_color(palette.text_primary)
                                            .child("日志输出等级"),
                                    )
                                    .child(
                                        h_flex().gap_1p5().flex_wrap().children(
                                            LogLevelPreference::ALL.iter().copied().enumerate().map(
                                                |(idx, level)| {
                                                    Self::render_chip_btn(
                                                        ("set-log-level", idx),
                                                        level.short_label(),
                                                        current_log_level == level,
                                                        palette,
                                                        cx.listener(move |view, _, _, cx| {
                                                            view.set_log_level(level, cx);
                                                        }),
                                                    )
                                                },
                                            ),
                                        ),
                                    ),
                            )
                            .child(
                                div()
                                    .text_size(px(11.5))
                                    .text_color(palette.text_muted)
                                    .child(format!(
                                        "{}（切换后即时生效，无需重启）",
                                        current_log_level.description()
                                    )),
                            )
                            .when(env_log_override, |el| {
                                el.child(
                                    div()
                                        .text_size(px(11.5))
                                        .text_color(palette.warning)
                                        .child("检测到环境变量 RUST_LOG 已启用，当前过滤规则由环境变量接管；此处选择已保存，移除 RUST_LOG 后生效"),
                                )
                            }),
                    )
                    .child(
                        div()
                            .id("settings-logs-preview-scroll")
                            .w_full()
                            .h(px(220.))
                            .p_3()
                            .rounded(px(8.))
                            .bg(palette.background)
                            .border_1()
                            .border_color(palette.border)
                            .overflow_y_scroll()
                            .child(
                                div()
                                    .text_size(px(11.5))
                                    .line_height(px(17.))
                                    .text_color(palette.text_secondary)
                                    .child(logs_preview_text),
                            ),
                    )
                    .into_any_element(),
            ],
        );

        let doh_gateway_card = self.render_doh_gateway_card(palette, cx);
        let doh_cf_select_card = self.render_doh_cf_select_card(palette, cx);
        let doh_servers_and_cache_card = self.render_doh_servers_and_cache_card(palette, cx);
        let rate_limit_card = self.render_rate_limit_card(palette, cx);
        v_flex()
            .w_full()
            .gap_4()
            .child(doh_gateway_card)
            .child(doh_cf_select_card)
            .child(doh_servers_and_cache_card)
            .child(rate_limit_card)
            .child(proxy_and_logs_card)
            .into_any_element()
    }

    fn render_doh_gateway_card(
        &self,
        palette: &ClaudePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let s = &self.app_settings;
        let st = &self.doh_status;
        let custom_proxy_active = s.active_proxy_url().is_some();

        let (state_icon, state_label, state_color) = match &st.active_state {
            DohActiveState::Off => (
                Icon::new(LucideIcon::Globe),
                "未启用（跟随系统 DNS）",
                palette.text_muted,
            ),
            DohActiveState::YieldedToCustomProxy => (
                Icon::new(LucideIcon::ShieldAlert),
                "已为自定义代理自动让路",
                palette.warning,
            ),
            DohActiveState::DohOnly => (
                Icon::new(LucideIcon::Shield),
                "仅 DoH 加密解析已就绪",
                palette.success,
            ),
            DohActiveState::GatewayRunning => (
                Icon::new(LucideIcon::Lock),
                "DoH + ECH 加速网关运行中",
                palette.success,
            ),
            DohActiveState::GatewayFailed(_) => (
                Icon::new(LucideIcon::ShieldAlert),
                "DoH / ECH 网关启动失败",
                palette.error,
            ),
        };

        let ech_srv_summary = match s.doh.ech_server_url.as_deref() {
            Some(url) => {
                let name = s
                    .doh
                    .find_server(url)
                    .map(|srv| srv.name)
                    .unwrap_or_else(|| url.to_string());
                format!(" • ECH 查询：{name}")
            }
            None => String::new(),
        };

        let spki_preview = st.ca_spki_sha256.as_deref().map(|spki| {
            let prefix: String = spki.chars().take(16).collect();
            format!("{prefix}…")
        });

        let mut mode_chips = Vec::new();
        for (idx, mode) in DohRunMode::ALL.into_iter().enumerate() {
            mode_chips.push(Self::render_chip_btn(
                ("doh-mode-chip", idx),
                mode.short_label(),
                s.doh.mode == mode,
                palette,
                cx.listener(move |view, _, _, cx| {
                    view.set_doh_mode(mode, cx);
                }),
            ));
        }

        let mut family_chips = Vec::new();
        for (idx, pref) in IpFamilyPreference::ALL.into_iter().enumerate() {
            family_chips.push(Self::render_chip_btn(
                ("doh-ip-family-chip", idx),
                pref.short_label(),
                s.doh.ip_family == pref,
                palette,
                cx.listener(move |view, _, _, cx| {
                    view.set_doh_ip_family(pref, cx);
                }),
            ));
        }

        Self::render_settings_card(
            "加密 DNS（DoH）与 ECH 加速网关",
            "纯内嵌 DoH 防 DNS 污染；开启 DoH + ECH 网关可在进程内加密 TLS SNI 并向 WebView2 注入仅应用内 SPKI 信任",
            palette,
            vec![
                v_flex()
                    .gap_2p5()
                    .p_3()
                    .rounded(px(10.))
                    .bg(palette.background)
                    .border_1()
                    .border_color(palette.border)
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
                                    .child(Self::render_status_pill(
                                        state_icon,
                                        state_label,
                                        state_color,
                                        palette,
                                    ))
                                    .child(
                                        div()
                                            .text_size(px(12.))
                                            .text_color(palette.text_secondary)
                                            .child(format!(
                                                "主 DoH：{}{}（{}）",
                                                st.effective_server_name,
                                                ech_srv_summary,
                                                s.doh.ip_family.short_label()
                                            )),
                                    ),
                            )
                            .child(
                                h_flex()
                                    .items_center()
                                    .gap_1p5()
                                    .child(
                                        Button::new("doh-refresh-status-btn")
                                            .ghost()
                                            .small()
                                            .icon(IconName::RefreshCw)
                                            .label("刷新状态")
                                            .on_click(cx.listener(|view, _, _, cx| {
                                                view.refresh_doh_status_snapshot(cx);
                                            })),
                                    )
                                    .child(
                                        Button::new("doh-restart-gw-btn")
                                            .ghost()
                                            .small()
                                            .disabled(
                                                s.doh.mode != DohRunMode::DohEchGateway
                                                    || custom_proxy_active
                                                    || self.doh_apply_in_flight,
                                            )
                                            .icon(LucideIcon::Zap)
                                            .label(if self.doh_apply_in_flight {
                                                "应用中..."
                                            } else {
                                                "重启网关"
                                            })
                                            .on_click(cx.listener(|view, _, _, cx| {
                                                view.restart_doh_gateway(cx);
                                            })),
                                    ),
                            ),
                    )
                    .when(
                        matches!(st.active_state, DohActiveState::YieldedToCustomProxy),
                        |el| {
                            el.child(
                                div()
                                    .px_2p5()
                                    .py_1p5()
                                    .rounded(px(6.))
                                    .bg(palette.warning.opacity(0.12))
                                    .border_1()
                                    .border_color(palette.warning.opacity(0.35))
                                    .text_size(px(12.))
                                    .text_color(palette.text_primary)
                                    .child("当前已开启自定义代理，DoH 与 ECH 网关已自动让路以免流量回环；关闭自定义代理后自动恢复。"),
                            )
                        },
                    )
                    .when_some(
                        match &st.active_state {
                            DohActiveState::GatewayFailed(err) => Some(err.clone()),
                            _ => None,
                        },
                        |el, err| {
                            el.child(
                                div()
                                    .px_2p5()
                                    .py_1p5()
                                    .rounded(px(6.))
                                    .bg(palette.error.opacity(0.12))
                                    .border_1()
                                    .border_color(palette.error.opacity(0.35))
                                    .text_size(px(12.))
                                    .text_color(palette.error)
                                    .child(format!("网关错误详情：{err}")),
                            )
                        },
                    )
                    .when_some(
                        st.proxy_url.as_ref().zip(spki_preview.as_ref()),
                        |el, (gw_url, spki)| {
                            el.child(
                                div()
                                    .text_size(px(11.5))
                                    .text_color(palette.text_muted)
                                    .child(format!(
                                        "回环网关：{gw_url}  •  应用内 WebView2 SPKI 摘要：{spki}（零系统根证书修改）"
                                    )),
                            )
                        },
                    )
                    .into_any_element(),
                v_flex()
                    .gap_2()
                    .child(
                        div()
                            .text_size(px(13.))
                            .font_medium()
                            .text_color(palette.text_primary)
                            .child("工作模式"),
                    )
                    .child(h_flex().gap_1p5().flex_wrap().children(mode_chips))
                    .child(
                        div()
                            .text_size(px(12.))
                            .text_color(palette.text_muted)
                            .child(s.doh.mode.description()),
                    )
                    .into_any_element(),
                v_flex()
                    .gap_2()
                    .child(
                        div()
                            .text_size(px(13.))
                            .font_medium()
                            .text_color(palette.text_primary)
                            .child("IP 地址族偏好"),
                    )
                    .child(h_flex().gap_1p5().flex_wrap().children(family_chips))
                    .child(
                        div()
                            .text_size(px(12.))
                            .text_color(palette.text_muted)
                            .child(s.doh.ip_family.description()),
                    )
                    .into_any_element(),
            ],
        )
    }

    fn render_doh_cf_select_card(
        &self,
        palette: &ClaudePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let s = &self.app_settings;
        let sel = &self.doh_status.select_status;
        let custom_proxy_active = s.active_proxy_url().is_some();

        let (phase_color, phase_icon) = match sel.phase {
            SelectPhase::Ready => (palette.success, Icon::new(LucideIcon::Shield)),
            SelectPhase::Racing => (palette.accent, Icon::new(LucideIcon::Zap)),
            SelectPhase::Failed => (palette.warning, Icon::new(LucideIcon::ShieldAlert)),
            SelectPhase::Idle => (palette.text_muted, Icon::new(LucideIcon::Globe)),
        };

        let winner_summary = match sel.winner_ip {
            Some(ip) => {
                let lat = sel
                    .winner_latency_ms
                    .map(|ms| format!(" • {ms} ms"))
                    .unwrap_or_default();
                let src = sel
                    .winner_source
                    .as_deref()
                    .map(|v| format!(" • 来源 {v}"))
                    .unwrap_or_default();
                format!("最优边缘节点：{ip}{lat}{src}")
            }
            None => "当前尚未选出最优节点（开启 DoH 后自动按需竞速或手动指定节点）".to_string(),
        };

        let mut custom_node_chips = Vec::new();
        for (idx, node) in s.doh.custom_nodes.iter().enumerate() {
            let node_remove = node.clone();
            custom_node_chips.push(
                Button::new(("doh-rm-custom-node", idx))
                    .ghost()
                    .small()
                    .icon(IconName::Close)
                    .label(node.clone())
                    .on_click(cx.listener(move |view, _, _, cx| {
                        view.remove_doh_custom_node(node_remove.clone(), cx);
                    }))
                    .into_any_element(),
            );
        }

        Self::render_settings_card(
            "Cloudflare 边缘节点优选与自定义节点",
            "纯本地探测多路公开节点池、大厂共享 IP 与自选节点（TLS + ECH 握手 RTT 竞速与自动熔断回退）",
            palette,
            vec![
                Self::render_toggle_row(
                    "doh-cf-select-toggle",
                    "启用纯本地 Cloudflare 节点自动优选",
                    "自动从共享候选与本地直连 DoH 探测低延迟可用 IP；若存在自定义节点将优先参与竞速",
                    s.doh.cf_select_enabled,
                    palette,
                    cx.listener(|view, _, _, cx| {
                        view.toggle_doh_cf_select(cx);
                    }),
                ),
                h_flex()
                    .p_3()
                    .rounded(px(10.))
                    .bg(palette.background)
                    .border_1()
                    .border_color(palette.border)
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .flex_wrap()
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap_1p5()
                            .child(
                                h_flex()
                                    .items_center()
                                    .gap_2()
                                    .flex_wrap()
                                    .child(Self::render_status_pill(
                                        phase_icon,
                                        sel.phase.label(),
                                        phase_color,
                                        palette,
                                    ))
                                    .child(
                                        div()
                                            .text_size(px(12.))
                                            .text_color(palette.text_secondary)
                                            .child(format!(
                                                "备用节点：{} 个  •  ECH 公钥：{}  •  自选节点：{} 个",
                                                sel.backup_ips.len(),
                                                if sel.has_ech_key { "已缓存" } else { "未获取" },
                                                sel.custom_nodes_count
                                            )),
                                    ),
                            )
                            .child(
                                div()
                                    .text_size(px(12.5))
                                    .font_medium()
                                    .text_color(palette.text_primary)
                                    .child(winner_summary),
                            )
                            .when_some(sel.last_error.as_ref(), |el, err| {
                                el.child(
                                    div()
                                        .text_size(px(11.5))
                                        .text_color(palette.warning)
                                        .child(format!("最近优选提示：{err}")),
                                )
                            }),
                    )
                    .child(
                        Button::new("doh-cf-rerace-btn")
                            .primary()
                            .small()
                            .disabled(
                                self.doh_reracing
                                    || s.doh.mode == DohRunMode::Off
                                    || custom_proxy_active,
                            )
                            .icon(LucideIcon::Zap)
                            .label(if self.doh_reracing {
                                "优选测速中..."
                            } else {
                                "立即重新优选"
                            })
                            .on_click(cx.listener(|view, _, _, cx| {
                                view.trigger_doh_cf_rerace(cx);
                            })),
                    )
                    .into_any_element(),
                v_flex()
                    .gap_2()
                    .child(
                        div()
                            .text_size(px(13.))
                            .font_medium()
                            .text_color(palette.text_primary)
                            .child(format!(
                                "自定义 Cloudflare 边缘节点（{}/{MAX_CUSTOM_CF_NODES}）",
                                s.doh.custom_nodes.len()
                            )),
                    )
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .child(Input::new(&self.settings_doh_custom_node_input).small()),
                            )
                            .child(
                                Button::new("doh-add-custom-node-btn")
                                    .ghost()
                                    .small()
                                    .disabled(s.doh.custom_nodes.len() >= MAX_CUSTOM_CF_NODES)
                                    .icon(IconName::Plus)
                                    .label("添加节点")
                                    .on_click(cx.listener(|view, _, window, cx| {
                                        view.add_doh_custom_node_from_input(window, cx);
                                    })),
                            ),
                    )
                    .when(!custom_node_chips.is_empty(), |el| {
                        el.child(h_flex().flex_wrap().gap_1p5().children(custom_node_chips))
                    })
                    .child(
                        div()
                            .text_size(px(12.))
                            .text_color(palette.text_muted)
                            .child("支持纯 IPv4 / IPv6、带端口 :443 或优选域名（如 cf.090227.xyz），点击已添加标签即可移除"),
                    )
                    .into_any_element(),
            ],
        )
    }

    fn render_doh_servers_and_cache_card(
        &self,
        palette: &ClaudePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let s = &self.app_settings;
        let all_servers = s.doh.all_servers();
        let builtin_urls: Vec<String> = linuxdo_core::settings::builtin_doh_servers()
            .into_iter()
            .map(|b| b.url)
            .collect();

        let mut server_rows = Vec::new();
        for (idx, srv) in all_servers.into_iter().enumerate() {
            let is_selected_main = s.doh.selected_server_url == srv.url;
            let is_selected_ech = s.doh.ech_server_url.as_deref() == Some(srv.url.as_str());
            let is_custom = !builtin_urls.contains(&srv.url);
            let is_testing = self.doh_latency_testing.contains(&srv.url);
            let bootstrap_desc = if srv.bootstrap_ips.is_empty() {
                "无 Bootstrap（依赖网络直连域名）".to_string()
            } else {
                format!("Bootstrap：{}", srv.bootstrap_ips.join(", "))
            };
            let latency_badge: Option<(String, gpui_kit::Hsla)> = if is_testing {
                Some(("测速中...".to_string(), palette.accent))
            } else {
                match self.doh_latency_results.get(&srv.url) {
                    Some(Ok(ms)) => {
                        let color = if *ms <= 150 {
                            palette.success
                        } else if *ms <= 400 {
                            palette.warning
                        } else {
                            palette.error
                        };
                        Some((format!("{ms} ms"), color))
                    }
                    Some(Err(_)) => Some(("失败".to_string(), palette.error)),
                    None => None,
                }
            };

            let url_for_main = srv.url.clone();
            let url_for_ech = srv.url.clone();
            let url_for_del = srv.url.clone();
            let srv_for_test = srv.clone();

            server_rows.push(
                h_flex()
                    .w_full()
                    .p_2p5()
                    .rounded(px(8.))
                    .bg(if is_selected_main {
                        palette.accent_soft.opacity(0.45)
                    } else {
                        palette.background
                    })
                    .border_1()
                    .border_color(if is_selected_main {
                        palette.accent.opacity(0.55)
                    } else {
                        palette.border
                    })
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .flex_wrap()
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap(px(2.))
                            .child(
                                h_flex()
                                    .items_center()
                                    .gap_1p5()
                                    .flex_wrap()
                                    .child(
                                        div()
                                            .text_size(px(13.))
                                            .font_semibold()
                                            .text_color(palette.text_primary)
                                            .child(srv.name.clone()),
                                    )
                                    .when(is_selected_main, |el| {
                                        el.child(Self::render_status_pill(
                                            Icon::new(LucideIcon::Shield),
                                            "主 DoH",
                                            palette.accent,
                                            palette,
                                        ))
                                    })
                                    .when(is_selected_ech, |el| {
                                        el.child(Self::render_status_pill(
                                            Icon::new(LucideIcon::Lock),
                                            "ECH 专用",
                                            palette.success,
                                            palette,
                                        ))
                                    })
                                    .when(is_custom, |el| {
                                        el.child(
                                            div()
                                                .px_1p5()
                                                .py(px(1.))
                                                .rounded(px(4.))
                                                .bg(palette.surface2)
                                                .text_size(px(11.))
                                                .text_color(palette.text_muted)
                                                .child("自定义"),
                                        )
                                    }),
                            )
                            .child(
                                div()
                                    .text_size(px(11.5))
                                    .text_color(palette.text_secondary)
                                    .child(srv.url.clone()),
                            )
                            .child(
                                div()
                                    .text_size(px(11.))
                                    .text_color(palette.text_muted)
                                    .child(bootstrap_desc),
                            ),
                    )
                    .child(
                        h_flex()
                            .items_center()
                            .gap_1p5()
                            .flex_wrap()
                            .when_some(latency_badge, |el, (lat_text, lat_color)| {
                                el.child(
                                    div()
                                        .px_2()
                                        .py(px(2.))
                                        .rounded_full()
                                        .bg(lat_color.opacity(0.14))
                                        .text_size(px(11.5))
                                        .font_medium()
                                        .text_color(lat_color)
                                        .child(lat_text),
                                )
                            })
                            .child(Self::render_chip_btn(
                                ("doh-srv-main", idx),
                                if is_selected_main {
                                    "当前主用"
                                } else {
                                    "设为主用"
                                },
                                is_selected_main,
                                palette,
                                cx.listener(move |view, _, _, cx| {
                                    view.select_doh_server(url_for_main.clone(), cx);
                                }),
                            ))
                            .child(Self::render_chip_btn(
                                ("doh-srv-ech", idx),
                                if is_selected_ech {
                                    "取消 ECH 专用"
                                } else {
                                    "设为 ECH"
                                },
                                is_selected_ech,
                                palette,
                                cx.listener(move |view, _, _, cx| {
                                    let next = if is_selected_ech {
                                        None
                                    } else {
                                        Some(url_for_ech.clone())
                                    };
                                    view.set_doh_ech_server(next, cx);
                                }),
                            ))
                            .child(
                                Button::new(("doh-srv-test", idx))
                                    .ghost()
                                    .small()
                                    .disabled(is_testing)
                                    .label(if is_testing { "测速..." } else { "测速" })
                                    .on_click(cx.listener(move |view, _, _, cx| {
                                        view.test_doh_server_latency_async(srv_for_test.clone(), cx);
                                    })),
                            )
                            .when(is_custom, |el| {
                                el.child(
                                    Button::new(("doh-srv-del", idx))
                                        .ghost()
                                        .small()
                                        .icon(IconName::Delete)
                                        .label("删除")
                                        .on_click(cx.listener(move |view, _, _, cx| {
                                            view.remove_custom_doh_server(url_for_del.clone(), cx);
                                        })),
                                )
                            }),
                    )
                    .into_any_element(),
            );
        }

        let mut ech_domain_chips = Vec::new();
        for (idx, domain) in s.doh.ech_dns_policy.custom_domains.iter().enumerate() {
            let domain_remove = domain.clone();
            ech_domain_chips.push(
                Button::new(("doh-rm-ech-domain", idx))
                    .ghost()
                    .small()
                    .icon(IconName::Close)
                    .label(domain.clone())
                    .on_click(cx.listener(move |view, _, _, cx| {
                        view.remove_doh_ech_domain(domain_remove.clone(), cx);
                    }))
                    .into_any_element(),
            );
        }

        let cache = &self.doh_dns_cache;
        let cache_records_el = if cache.records.is_empty() {
            div()
                .text_size(px(12.))
                .text_color(palette.text_muted)
                .child("（暂无已缓存的 DoH / ECH 记录；当开启 DoH 并发起请求或点击上方「强制刷新」后显示）")
                .into_any_element()
        } else {
            v_flex()
                .w_full()
                .gap_1p5()
                .children(cache.records.iter().map(|rec| {
                    let ips_str = if rec.ips.is_empty() {
                        "无 IP 记录".to_string()
                    } else {
                        rec.ips.join(", ")
                    };
                    h_flex()
                        .w_full()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .flex_wrap()
                        .pb_1()
                        .border_b_1()
                        .border_color(palette.border.opacity(0.45))
                        .child(
                            h_flex()
                                .items_center()
                                .gap_1p5()
                                .flex_wrap()
                                .child(
                                    div()
                                        .text_size(px(12.))
                                        .font_semibold()
                                        .text_color(palette.text_primary)
                                        .child(rec.host.clone()),
                                )
                                .when(rec.has_ech, |el| {
                                    el.child(
                                        div()
                                            .px_1p5()
                                            .py(px(1.))
                                            .rounded(px(4.))
                                            .bg(palette.success.opacity(0.15))
                                            .text_size(px(10.5))
                                            .font_medium()
                                            .text_color(palette.success)
                                            .child("ECH"),
                                    )
                                })
                                .child(
                                    div()
                                        .text_size(px(11.5))
                                        .text_color(palette.text_secondary)
                                        .child(ips_str),
                                ),
                        )
                        .child(
                            div()
                                .text_size(px(11.))
                                .text_color(palette.text_muted)
                                .child(format!("TTL {}s • {}", rec.ttl_remaining_secs, rec.source)),
                        )
                }))
                .into_any_element()
        };

        Self::render_settings_card(
            "DoH 服务器、ECH 策略与本地 DNS 缓存",
            "管理 7 家预设及自定义 DoH 解析器（支持分离 ECH 查询、延迟测速与 RFC 7830 Padding）、公共 ECH 策略与缓存诊断",
            palette,
            vec![
                v_flex()
                    .gap_2p5()
                    .child(
                        h_flex()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .flex_wrap()
                            .child(
                                div()
                                    .text_size(px(13.))
                                    .font_medium()
                                    .text_color(palette.text_primary)
                                    .child("DoH 解析服务器列表（支持主解析与 ECH 查询分离）"),
                            )
                            .child(
                                h_flex()
                                    .items_center()
                                    .gap_1p5()
                                    .flex_wrap()
                                    .child(Self::render_chip_btn(
                                        ("doh-ech-follow-main", 0usize),
                                        "ECH 跟随主 DoH",
                                        s.doh.ech_server_url.is_none(),
                                        palette,
                                        cx.listener(|view, _, _, cx| {
                                            view.set_doh_ech_server(None, cx);
                                        }),
                                    ))
                                    .child(
                                        Button::new("doh-test-all-btn")
                                            .ghost()
                                            .small()
                                            .disabled(!self.doh_latency_testing.is_empty())
                                            .icon(LucideIcon::Zap)
                                            .label(if self.doh_latency_testing.is_empty() {
                                                "全部测速"
                                            } else {
                                                "并发测速中..."
                                            })
                                            .on_click(cx.listener(|view, _, _, cx| {
                                                view.test_all_doh_servers_latency_async(cx);
                                            })),
                                    ),
                            ),
                    )
                    .child(v_flex().gap_2().children(server_rows))
                    .into_any_element(),
                v_flex()
                    .gap_2()
                    .child(
                        div()
                            .text_size(px(13.))
                            .font_medium()
                            .text_color(palette.text_primary)
                            .child("添加自定义 DoH 服务器"),
                    )
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .flex_wrap()
                            .child(
                                div()
                                    .w(px(180.))
                                    .child(Input::new(&self.settings_doh_custom_name_input).small()),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(220.))
                                    .child(Input::new(&self.settings_doh_custom_url_input).small()),
                            ),
                    )
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .child(Input::new(&self.settings_doh_custom_bootstrap_input).small()),
                            )
                            .child(
                                Button::new("doh-add-custom-srv-btn")
                                    .primary()
                                    .small()
                                    .icon(IconName::Plus)
                                    .label("添加 DoH")
                                    .on_click(cx.listener(|view, _, window, cx| {
                                        view.add_custom_doh_server_from_inputs(window, cx);
                                    })),
                            ),
                    )
                    .into_any_element(),
                v_flex()
                    .gap_2()
                    .child(Self::render_toggle_row(
                        "doh-ech-policy-toggle",
                        "启用 Cloudflare 公共 ECH 入口策略",
                        "对命中域名优先经由 cloudflare-ech.com 查询共享 ECHConfig，降低国内网络环境被拦截概率",
                        s.doh.ech_dns_policy.enabled,
                        palette,
                        cx.listener(|view, _, _, cx| {
                            view.toggle_doh_ech_policy(cx);
                        }),
                    ))
                    .child(
                        div()
                            .text_size(px(12.))
                            .text_color(palette.text_muted)
                            .child(format!(
                                "内置覆盖主站与资源域：{}  →  查询记录：{}",
                                BUILTIN_ECH_DOMAINS.join("、"),
                                CLOUDFLARE_ECH_QUERY_NAME
                            )),
                    )
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .child(Input::new(&self.settings_doh_ech_domain_input).small()),
                            )
                            .child(
                                Button::new("doh-add-ech-domain-btn")
                                    .ghost()
                                    .small()
                                    .icon(IconName::Plus)
                                    .label("添加覆盖域名")
                                    .on_click(cx.listener(|view, _, window, cx| {
                                        view.add_doh_ech_domain_from_input(window, cx);
                                    })),
                            ),
                    )
                    .when(!ech_domain_chips.is_empty(), |el| {
                        el.child(h_flex().flex_wrap().gap_1p5().children(ech_domain_chips))
                    })
                    .into_any_element(),
                v_flex()
                    .gap_2()
                    .child(
                        h_flex()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .flex_wrap()
                            .child(
                                div()
                                    .text_size(px(13.))
                                    .font_medium()
                                    .text_color(palette.text_primary)
                                    .child(format!(
                                        "本地 DNS / ECH 缓存（共 {} 条记录，{} 条含 ECH）",
                                        cache.entry_count, cache.ech_entry_count
                                    )),
                            )
                            .child(
                                h_flex()
                                    .items_center()
                                    .gap_1p5()
                                    .flex_wrap()
                                    .child(
                                        Button::new("doh-cache-observe-btn")
                                            .ghost()
                                            .small()
                                            .icon(IconName::RefreshCw)
                                            .label("刷新观测")
                                            .on_click(cx.listener(|view, _, _, cx| {
                                                view.refresh_doh_status_snapshot(cx);
                                            })),
                                    )
                                    .child(
                                        Button::new("doh-cache-force-refresh-btn")
                                            .ghost()
                                            .small()
                                            .disabled(self.doh_cache_refreshing)
                                            .icon(LucideIcon::Zap)
                                            .label(if self.doh_cache_refreshing {
                                                "刷新中..."
                                            } else {
                                                "强制刷新"
                                            })
                                            .on_click(cx.listener(|view, _, _, cx| {
                                                view.force_refresh_doh_dns_cache(cx);
                                            })),
                                    )
                                    .child(
                                        Button::new("doh-cache-clear-btn")
                                            .ghost()
                                            .small()
                                            .icon(IconName::Delete)
                                            .label("清空缓存")
                                            .on_click(cx.listener(|view, _, _, cx| {
                                                view.clear_doh_dns_cache(cx);
                                            })),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .id("settings-doh-dns-cache-scroll")
                            .w_full()
                            .h(px(190.))
                            .p_3()
                            .rounded(px(8.))
                            .bg(palette.background)
                            .border_1()
                            .border_color(palette.border)
                            .overflow_y_scroll()
                            .child(cache_records_el),
                    )
                    .into_any_element(),
            ],
        )
    }

    /// 对标 CFluxDo `RateLimitCard`：四档预设（省心 / 均衡 / 极速 / 自定义）与高级滑动窗口调节。
    fn render_rate_limit_card(
        &self,
        palette: &ClaudePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let s = &self.app_settings;
        let conc = s.network_max_concurrent.clamp(1, 10);
        let max_per_win = s.network_max_per_window.clamp(2, 30);
        let win_secs = s.network_window_seconds.clamp(1, 10);
        let img_conc = conc.clamp(2, 6);

        const PRESETS: [(&str, &str, u32, u32, u32); 3] = [
            ("省心", "弱网环境，最不易触发限流与 Cloudflare 盾", 2, 6, 5),
            ("均衡", "日常推荐，平衡加载速度与风控稳定", 3, 6, 3),
            ("极速", "网络稳定时并发更快", 6, 15, 3),
        ];

        let matched_preset = PRESETS
            .iter()
            .position(|&(_, _, c, m, w)| c == conc && m == max_per_win && w == win_secs);
        let is_custom = matched_preset.is_none();
        let is_default = conc == 3 && max_per_win == 6 && win_secs == 3;
        let advanced_open = is_custom || self.rate_limit_advanced_open;
        let preset_desc = matched_preset
            .map(|idx| PRESETS[idx].1)
            .unwrap_or("手动微调下方并发数与滑动窗口参数");

        let mut preset_chips: Vec<AnyElement> = PRESETS
            .iter()
            .enumerate()
            .map(|(idx, &(name, _, p_conc, p_max, p_win))| {
                Self::render_chip_btn(
                    ("set-rl-preset", idx),
                    name,
                    matched_preset == Some(idx),
                    palette,
                    cx.listener(move |view, _, _, cx| {
                        view.set_network_rate_limit(p_conc, p_max, p_win, cx);
                    }),
                )
            })
            .collect();
        preset_chips.push(Self::render_chip_btn(
            ("set-rl-preset", 3),
            "自定义",
            is_custom,
            palette,
            cx.listener(|view, _, _, cx| {
                view.toggle_rate_limit_advanced(Some(true), cx);
            }),
        ));

        let mut rows: Vec<AnyElement> = vec![
            v_flex()
                .gap_2()
                .child(
                    h_flex()
                        .items_center()
                        .justify_between()
                        .gap_3()
                        .flex_wrap()
                        .child(h_flex().gap_1p5().flex_wrap().children(preset_chips))
                        .child(
                            Button::new("set-rl-reset-btn")
                                .ghost()
                                .small()
                                .disabled(is_default)
                                .icon(IconName::RefreshCw)
                                .label("恢复默认")
                                .on_click(cx.listener(|view, _, _, cx| {
                                    view.set_network_rate_limit(3, 6, 3, cx);
                                    view.toggle_rate_limit_advanced(Some(false), cx);
                                })),
                        ),
                )
                .child(
                    div()
                        .text_size(px(12.))
                        .text_color(palette.text_secondary)
                        .child(preset_desc),
                )
                .child(
                    div()
                        .text_size(px(12.))
                        .text_color(palette.text_muted)
                        .child(format!(
                            "当前策略：每 {win_secs} 秒最多 {max_per_win} 个接口请求，最多同时进行 {conc} 个；站内图片并发上限 {img_conc} 个（即时生效）"
                        )),
                )
                .into_any_element(),
            h_flex()
                .id("set-rl-advanced-toggle")
                .w_full()
                .items_center()
                .justify_between()
                .cursor_pointer()
                .px_2()
                .py_1p5()
                .rounded(px(8.))
                .hover(|s| s.bg(palette.surface2.opacity(0.55)))
                .on_click(cx.listener(|view, _, _, cx| {
                    view.toggle_rate_limit_advanced(None, cx);
                }))
                .child(
                    h_flex()
                        .items_center()
                        .gap_2()
                        .child(
                            Icon::new(LucideIcon::Zap)
                                .size(px(14.))
                                .text_color(palette.text_secondary),
                        )
                        .child(
                            div()
                                .text_size(px(13.))
                                .font_medium()
                                .text_color(palette.text_primary)
                                .child("高级参数"),
                        ),
                )
                .child(
                    Icon::new(if advanced_open {
                        IconName::ChevronUp
                    } else {
                        IconName::ChevronDown
                    })
                    .size(px(14.))
                    .text_color(palette.text_muted),
                )
                .into_any_element(),
        ];

        if advanced_open {
            rows.push(Self::render_rate_limit_stepper(
                "set-rl-conc",
                "最大并发请求数",
                "同一时间最多并行发起的 API 请求数（推荐 2~4）",
                conc,
                1,
                10,
                1,
                "个",
                palette,
                move |view, next, cx| {
                    view.set_network_rate_limit(next, max_per_win, win_secs, cx);
                },
                cx,
            ));
            rows.push(Self::render_rate_limit_stepper(
                "set-rl-max-win",
                "滑动窗口内最大请求数",
                "在单个时间窗口内允许发送的总请求数上限（推荐 6~12）",
                max_per_win,
                2,
                30,
                2,
                "次",
                palette,
                move |view, next, cx| {
                    view.set_network_rate_limit(conc, next, win_secs, cx);
                },
                cx,
            ));
            rows.push(Self::render_rate_limit_stepper(
                "set-rl-win-secs",
                "滑动窗口时长",
                "速率统计时间窗口宽度（秒）",
                win_secs,
                1,
                10,
                1,
                "秒",
                palette,
                move |view, next, cx| {
                    view.set_network_rate_limit(conc, max_per_win, next, cx);
                },
                cx,
            ));
        }

        Self::render_settings_card(
            "并发与请求频率限制",
            "对外发请求与站内图片加载进行调度限流，显著减少 429 限流及触发 Cloudflare 盾的频率",
            palette,
            rows,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn render_rate_limit_stepper(
        id_prefix: &'static str,
        label: &'static str,
        desc: &'static str,
        value: u32,
        min: u32,
        max: u32,
        step: u32,
        unit: &'static str,
        palette: &ClaudePalette,
        apply_fn: impl Fn(&mut WorkspaceView, u32, &mut Context<WorkspaceView>) + Copy + 'static,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let dec_val = value.saturating_sub(step).max(min);
        let inc_val = (value + step).min(max);
        let ctrl = h_flex()
            .items_center()
            .gap_1p5()
            .child(
                Button::new((id_prefix, 0usize))
                    .ghost()
                    .small()
                    .disabled(value <= min)
                    .label(format!("-{step}"))
                    .on_click(cx.listener(move |view, _, _, cx| {
                        apply_fn(view, dec_val, cx);
                    })),
            )
            .child(
                div()
                    .min_w(px(64.))
                    .px_2p5()
                    .py_1()
                    .rounded(px(6.))
                    .bg(palette.background)
                    .border_1()
                    .border_color(palette.border)
                    .text_size(px(12.5))
                    .font_semibold()
                    .text_color(palette.accent)
                    .child(format!("{value} {unit}")),
            )
            .child(
                Button::new((id_prefix, 1usize))
                    .ghost()
                    .small()
                    .disabled(value >= max)
                    .label(format!("+{step}"))
                    .on_click(cx.listener(move |view, _, _, cx| {
                        apply_fn(view, inc_val, cx);
                    })),
            );
        Self::render_action_row(label, desc, ctrl, palette)
    }

    fn render_shortcuts_section(
        &self,
        palette: &ClaudePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let s = &self.app_settings;
        let groups: [(&str, Vec<(ShortcutAction, &str)>); 3] = [
            (
                "全局与导航",
                vec![
                    (ShortcutAction::Search, s.shortcut_search.as_str()),
                    (ShortcutAction::OpenSettings, s.shortcut_open_settings.as_str()),
                    (ShortcutAction::ToggleRail, s.shortcut_toggle_rail.as_str()),
                    (ShortcutAction::ToggleTheme, s.shortcut_toggle_theme.as_str()),
                    (ShortcutAction::Refresh, s.shortcut_refresh.as_str()),
                ],
            ),
            (
                "标签页与列表",
                vec![
                    (ShortcutAction::CloseTab, s.shortcut_close_tab.as_str()),
                    (ShortcutAction::PinTab, s.shortcut_pin_tab.as_str()),
                    (ShortcutAction::NextTopic, s.shortcut_next_topic.as_str()),
                    (ShortcutAction::PrevTopic, s.shortcut_prev_topic.as_str()),
                    (ShortcutAction::NewTopic, s.shortcut_new_topic.as_str()),
                ],
            ),
            (
                "帖子阅读与互动（非输入框激活）",
                vec![
                    (ShortcutAction::Reply, s.shortcut_reply.as_str()),
                    (ShortcutAction::ScrollTop, s.shortcut_scroll_top.as_str()),
                    (
                        ShortcutAction::ScrollBottom,
                        s.shortcut_scroll_bottom.as_str(),
                    ),
                    (ShortcutAction::LikeTopic, s.shortcut_like_topic.as_str()),
                    (
                        ShortcutAction::BookmarkTopic,
                        s.shortcut_bookmark_topic.as_str(),
                    ),
                ],
            ),
        ];

        let mut rows: Vec<AnyElement> = vec![
            Self::render_action_row(
                "快捷键自定义录制（共 15 项 · 编辑器固定支持 Ctrl+Enter 发送）",
                "点击任意按键徽章进入录制模式后直接按下新组合键（Esc 取消，单键不干扰输入框打字）；发帖与回复框聚焦时按 Ctrl+Enter 可直接发送",
                Button::new("set-reset-shortcuts-btn")
                    .ghost()
                    .small()
                    .icon(IconName::RefreshCw)
                    .label("恢复全部默认")
                    .on_click(cx.listener(|view, _, _, cx| {
                        view.reset_all_shortcuts(cx);
                    })),
                palette,
            ),
        ];

        let mut row_idx = 0usize;
        for (group_title, items) in groups {
            rows.push(
                div()
                    .pt_2()
                    .text_size(px(12.))
                    .font_semibold()
                    .text_color(palette.accent)
                    .child(group_title)
                    .into_any_element(),
            );
            for (action, combo) in items {
                let recording = self.recording_shortcut == Some(action);
                let idx = row_idx;
                row_idx += 1;
                rows.push(
                    h_flex()
                        .id(("set-shortcut-row", idx))
                        .w_full()
                        .px_3()
                        .py_2()
                        .rounded(px(8.))
                        .bg(palette.background)
                        .border_1()
                        .border_color(if recording {
                            palette.accent
                        } else {
                            palette.border.opacity(0.75)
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
                            div()
                                .id(("set-shortcut-btn", idx))
                                .px_3()
                                .py_1()
                                .rounded(px(6.))
                                .cursor_pointer()
                                .bg(if recording {
                                    palette.accent_soft
                                } else {
                                    palette.surface1
                                })
                                .border_1()
                                .border_color(if recording {
                                    palette.accent
                                } else {
                                    palette.border
                                })
                                .text_size(px(12.5))
                                .font_semibold()
                                .text_color(if recording {
                                    palette.accent
                                } else {
                                    palette.text_secondary
                                })
                                .on_click(cx.listener(move |view, _, _, cx| {
                                    view.begin_shortcut_recording(action, cx);
                                }))
                                .child(if recording {
                                    "请按键（Esc 取消）".to_string()
                                } else {
                                    combo.to_string()
                                }),
                        )
                        .into_any_element(),
                );
            }
        }

        Self::render_settings_card(
            "全局键盘快捷键",
            "支持自定义修改任意快捷键并立即生效，持久化到本地设置文件",
            palette,
            rows,
        )
    }

    fn render_status_pill(
        icon_el: Icon,
        label: &str,
        color: gpui_kit::Hsla,
        palette: &ClaudePalette,
    ) -> AnyElement {
        h_flex()
            .px_2p5()
            .py_1()
            .gap_1p5()
            .items_center()
            .rounded_full()
            .bg(color.opacity(0.14))
            .border_1()
            .border_color(color.opacity(0.35))
            .text_size(px(12.))
            .font_medium()
            .text_color(palette.text_primary)
            .child(icon_el.size(px(13.)).text_color(color))
            .child(label.to_string())
            .into_any_element()
    }

    fn render_settings_card(
        title: &'static str,
        subtitle: &'static str,
        palette: &ClaudePalette,
        rows: Vec<AnyElement>,
    ) -> AnyElement {
        let total = rows.len();
        v_flex()
            .w_full()
            .p_5()
            .gap_0()
            .rounded(px(12.))
            .bg(palette.surface1)
            .border_1()
            .border_color(palette.border.opacity(0.8))
            .child(
                v_flex()
                    .pb_3()
                    .border_b_1()
                    .border_color(palette.border.opacity(0.6))
                    .gap(px(2.))
                    .child(
                        div()
                            .text_size(px(15.5))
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
            .children(rows.into_iter().enumerate().map(|(idx, row)| {
                let is_last = idx + 1 == total;
                div()
                    .w_full()
                    .py_2p5()
                    .when(!is_last, |d| {
                        d.border_b_1().border_color(palette.border.opacity(0.6))
                    })
                    .child(row)
            }))
            .into_any_element()
    }

    fn render_action_row(
        label: &'static str,
        desc: &str,
        action: impl IntoElement,
        palette: &ClaudePalette,
    ) -> AnyElement {
        h_flex()
            .w_full()
            .items_center()
            .justify_between()
            .gap_3()
            .px_2()
            .py_1p5()
            .rounded(px(8.))
            .hover(|s| s.bg(palette.surface2.opacity(0.55)))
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
        let track = if checked {
            div()
                .w(px(42.))
                .h(px(24.))
                .rounded_full()
                .px(px(3.))
                .flex()
                .items_center()
                .justify_end()
                .bg(palette.accent)
                .child(
                    div()
                        .w(px(18.))
                        .h(px(18.))
                        .rounded_full()
                        .bg(palette.on_accent),
                )
        } else {
            div()
                .w(px(42.))
                .h(px(24.))
                .rounded_full()
                .px(px(3.))
                .flex()
                .items_center()
                .justify_start()
                .bg(palette.surface3)
                .border_1()
                .border_color(palette.border_strong)
                .child(
                    div()
                        .w(px(18.))
                        .h(px(18.))
                        .rounded_full()
                        .bg(palette.background),
                )
        };

        let ctrl = h_flex()
            .id(id)
            .cursor_pointer()
            .items_center()
            .gap_2p5()
            .child(
                div()
                    .text_size(px(12.))
                    .when(checked, |d| d.font_semibold().text_color(palette.accent))
                    .when(!checked, |d| d.text_color(palette.text_muted))
                    .child(if checked { "已开启" } else { "已关闭" }),
            )
            .child(track)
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

    fn render_ai_tools_section(
        &self,
        palette: &ClaudePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let ai = &self.app_settings.ai_assistant;
        let providers = [
            AiProviderKind::OpenAiCompatible,
            AiProviderKind::Anthropic,
            AiProviderKind::Gemini,
        ];

        Self::render_settings_card(
            "多模型 AI 助手配置",
            "配置通用 OpenAI / Claude / Gemini 接口地址、默认模型、系统提示词与安全密钥",
            palette,
            vec![
                Self::render_toggle_row(
                    "set-ai-drawer-auto-hide-rail-btn",
                    "打开 AI 抽屉时自动隐藏右侧阅读时间轴",
                    "开启后打开右侧 AI 助手抽屉时自动收起阅读时间轴让正文更宽敞，关闭则两者并存",
                    self.app_settings.ai_drawer_auto_hide_reading_rail,
                    palette,
                    cx.listener(|view, _, _, cx| {
                        view.toggle_ai_drawer_auto_hide_reading_rail(cx);
                    }),
                ),
                v_flex()
                    .gap_1p5()
                    .child(
                        div()
                            .text_size(px(13.))
                            .font_medium()
                            .text_color(palette.text_primary)
                            .child("API 协议预设（切换时自动填充默认 Endpoint 与模型）"),
                    )
                    .child(
                        h_flex()
                            .gap_2()
                            .flex_wrap()
                            .children(providers.into_iter().enumerate().map(|(idx, p)| {
                                let active = ai.provider == p;
                                Self::render_chip_btn(
                                    ("set-ai-provider", idx),
                                    p.display_name(),
                                    active,
                                    palette,
                                    cx.listener(move |view, _, window, cx| {
                                        view.set_ai_provider(p, window, cx);
                                    }),
                                )
                            })),
                    )
                    .into_any_element(),
                v_flex()
                    .gap_2()
                    .child(
                        div()
                            .text_size(px(13.))
                            .font_medium()
                            .text_color(palette.text_primary)
                            .child("API 接口地址（Base URL）与模型名称"),
                    )
                    .child(Input::new(&self.settings_ai_base_url_input).small())
                    .child(Input::new(&self.settings_ai_model_input).small())
                    .child(
                        div()
                            .text_size(px(12.5))
                            .font_medium()
                            .text_color(palette.text_secondary)
                            .child("默认系统提示词（System Prompt）"),
                    )
                    .child(Textarea::new(&self.settings_ai_system_prompt_input))
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .child(
                                Button::new("set-ai-save-cfg-btn")
                                    .primary()
                                    .small()
                                    .icon(IconName::Check)
                                    .label("保存模型配置")
                                    .tooltip("保存 Base URL、模型标识与系统提示词")
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        view.save_ai_settings_from_inputs(cx);
                                    })),
                            )
                            .child(
                                Button::new("set-ai-test-conn-btn")
                                    .ghost()
                                    .small()
                                    .disabled(self.ai_test_in_flight)
                                    .icon(LucideIcon::Zap)
                                    .label(if self.ai_test_in_flight {
                                        "测试中..."
                                    } else {
                                        "测试连通性"
                                    })
                                    .tooltip("使用当前配置向 AI 模型发送简短连通性测试请求")
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        view.test_ai_connection(cx);
                                    })),
                            )
                            .when_some(self.ai_test_status.as_ref(), |row, (ok, msg)| {
                                row.child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .text_size(px(12.))
                                        .text_color(if *ok { palette.success } else { palette.error })
                                        .child(msg.clone()),
                                )
                            }),
                    )
                    .into_any_element(),
                v_flex()
                    .gap_2()
                    .child(
                        h_flex()
                            .justify_between()
                            .items_center()
                            .child(
                                div()
                                    .text_size(px(13.))
                                    .font_medium()
                                    .text_color(palette.text_primary)
                                    .child("API 密钥（独立加密存放于 Windows 凭据管理器，绝不写入 settings.json）"),
                            )
                            .child(
                                div()
                                    .px_2()
                                    .py(px(2.))
                                    .rounded_full()
                                    .bg(if self.ai_api_key_saved {
                                        palette.success.opacity(0.14)
                                    } else {
                                        palette.surface2
                                    })
                                    .text_size(px(11.5))
                                    .text_color(if self.ai_api_key_saved {
                                        palette.success
                                    } else {
                                        palette.text_muted
                                    })
                                    .child(if self.ai_api_key_saved {
                                        "已安全保存密钥"
                                    } else {
                                        "未保存密钥"
                                    }),
                            ),
                    )
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .child(Input::new(&self.settings_ai_api_key_input).small().mask_toggle()),
                            )
                            .child(
                                Button::new("set-ai-save-key-btn")
                                    .primary()
                                    .small()
                                    .icon(LucideIcon::Lock)
                                    .label("保存密钥")
                                    .tooltip("加密存入 Windows 凭据管理器")
                                    .on_click(cx.listener(|view, _, window, cx| {
                                        view.save_ai_api_key_from_input(window, cx);
                                    })),
                            )
                            .child(
                                Button::new("set-ai-clear-key-btn")
                                    .ghost()
                                    .small()
                                    .disabled(!self.ai_api_key_saved)
                                    .icon(IconName::Delete)
                                    .label("清除密钥")
                                    .tooltip("从 Windows 凭据管理器删除已存密钥")
                                    .on_click(cx.listener(|view, _, window, cx| {
                                        view.clear_ai_api_key(window, cx);
                                    })),
                            ),
                    )
                    .into_any_element(),
            ],
        )
    }

    fn render_updater_block(
        &self,
        palette: &ClaudePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let s = &self.app_settings;
        v_flex()
            .gap_2()
            .pt_1()
            .child(
                h_flex()
                    .justify_between()
                    .items_center()
                    .child(
                        div()
                            .text_size(px(13.))
                            .font_medium()
                            .text_color(palette.text_primary)
                            .child("应用自动更新（GitHub Releases）"),
                    )
                    .child(
                        div()
                            .text_size(px(12.))
                            .text_color(palette.text_muted)
                            .child(format!("当前版本：v{}", env!("CARGO_PKG_VERSION"))),
                    ),
            )
            .child(Self::render_toggle_row(
                "set-auto-update-check-btn",
                "启动后自动静默检查版本更新",
                "在主界面完成首屏同步后后台查询最新 Release，发现更新再通知",
                s.update_check_on_startup,
                palette,
                cx.listener(|view, _, _, cx| {
                    view.toggle_update_check_on_startup(cx);
                }),
            ))
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(Input::new(&self.settings_update_repo_input).small()),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(Input::new(&self.settings_update_mirror_input).small()),
                    ),
            )
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(
                        Button::new("set-update-save-btn")
                            .ghost()
                            .small()
                            .icon(IconName::Check)
                            .label("保存更新配置")
                            .tooltip("保存 GitHub 仓库与加速镜像前缀")
                            .on_click(cx.listener(|view, _, _, cx| {
                                view.save_updater_inputs(cx);
                            })),
                    )
                    .child(
                        Button::new("set-update-check-now-btn")
                            .primary()
                            .small()
                            .disabled(self.update_check_in_flight)
                            .icon(IconName::RefreshCw)
                            .label(if self.update_check_in_flight {
                                "检查中..."
                            } else {
                                "立即检查更新"
                            })
                            .tooltip("立即检查 GitHub Releases 最新版本")
                            .on_click(cx.listener(|view, _, _, cx| {
                                view.check_app_update(false, cx);
                            })),
                    )
                    .when_some(self.update_status_message.as_ref(), |r, msg| {
                        r.child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_size(px(12.))
                                .text_color(if self.update_has_newer {
                                    palette.accent
                                } else {
                                    palette.text_muted
                                })
                                .child(msg.clone()),
                        )
                    }),
            )
            .when_some(self.update_latest_release.as_ref(), |col, rel| {
                let installer = rel.installer_asset.clone();
                let portable = rel.portable_asset.clone();
                let html_url = rel.html_url.clone();
                let summary_body: String = rel.body.chars().take(280).collect();
                col.child(
                    v_flex()
                        .p_3()
                        .gap_1p5()
                        .rounded(px(8.))
                        .bg(palette.background)
                        .border_1()
                        .border_color(if self.update_has_newer {
                            palette.accent.opacity(0.45)
                        } else {
                            palette.border
                        })
                        .child(
                            div()
                                .text_size(px(13.))
                                .font_semibold()
                                .text_color(palette.text_primary)
                                .child(format!("{} ({})", rel.title, rel.tag_name)),
                        )
                        .when(!summary_body.is_empty(), |c| {
                            c.child(
                                div()
                                    .text_size(px(12.))
                                    .text_color(palette.text_secondary)
                                    .child(summary_body),
                            )
                        })
                        .child(
                            h_flex()
                                .gap_2()
                                .flex_wrap()
                                .when_some(installer, |r, asset| {
                                    let u = asset.download_url.clone();
                                    let n = asset.name.clone();
                                    r.child(
                                        Button::new("set-update-dl-installer")
                                            .primary()
                                            .small()
                                            .label(format!("下载安装包 ({})", asset.name))
                                            .on_click(cx.listener(move |view, _, _, cx| {
                                                view.download_update_asset(u.clone(), n.clone(), cx);
                                            })),
                                    )
                                })
                                .when_some(portable, |r, asset| {
                                    let u = asset.download_url.clone();
                                    let n = asset.name.clone();
                                    r.child(
                                        Button::new("set-update-dl-portable")
                                            .ghost()
                                            .small()
                                            .label(format!("下载便携版 ({})", asset.name))
                                            .on_click(cx.listener(move |view, _, _, cx| {
                                                view.download_update_asset(u.clone(), n.clone(), cx);
                                            })),
                                    )
                                })
                                .when(!html_url.is_empty(), |r| {
                                    let u = html_url.clone();
                                    r.child(
                                        Button::new("set-update-open-page")
                                            .ghost()
                                            .small()
                                            .icon(LucideIcon::Globe)
                                            .label("打开发布页")
                                            .on_click(cx.listener(move |view, _, _, cx| {
                                                view.open_external_link(&u, "GitHub Releases", cx);
                                            })),
                                    )
                                }),
                        ),
                )
            })
            .into_any_element()
    }
}
