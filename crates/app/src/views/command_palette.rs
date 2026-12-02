//! 快捷命令面板（`Ctrl+K`）：支持动作、面板与常用板块的中英文模糊检索与一键触发。

use gpui_kit::{
    AnyElement, Context, InteractiveElement as _, IntoElement, MouseButton, ParentElement as _,
    StatefulInteractiveElement as _, Styled,
    assets::IconName as LucideIcon,
    component::{
        Icon, IconName, Sizable as _, StyledExt as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        input::Input,
        v_flex,
    },
    div, px, rgba,
};

use crate::{theme::ClaudePalette, workspace::WorkspaceView};

/// 单条命令面板可执行项。
#[derive(Clone)]
pub(crate) enum PaletteAction {
    NewTopic,
    GlobalSearch,
    Notifications,
    OpenChat,
    ProfileSelf,
    Settings,
    ToggleTheme,
    ToggleReadingRail,
    ToggleFocusReading,
    GenerateAiSummary,
    OpenAiAssistant,
    OpenEcosystem,
    OpenDownloads,
    ToggleNestedView,
    CheckUpdate,
    ReloadTopics,
    CloseAllTabs,
    SwitchCategory(u32, String),
}

pub(crate) struct PaletteItem {
    pub title: String,
    pub subtitle: String,
    pub shortcut: &'static str,
    pub action: PaletteAction,
}

impl WorkspaceView {
    /// 根据当前关键字筛选命中的快捷命令集合。
    pub(crate) fn filtered_palette_items(&self, cx: &Context<Self>) -> Vec<PaletteItem> {
        let query = self
            .command_palette_input
            .read(cx)
            .value()
            .trim()
            .to_ascii_lowercase();

        let mut items = vec![
            PaletteItem {
                title: "发布新话题".into(),
                subtitle: "打开 Markdown 编辑器创建一篇新主题".into(),
                shortcut: "Ctrl+N",
                action: PaletteAction::NewTopic,
            },
            PaletteItem {
                title: "全站搜索".into(),
                subtitle: "检索 Linux.do 全部帖子与用户".into(),
                shortcut: "Ctrl+F",
                action: PaletteAction::GlobalSearch,
            },
            PaletteItem {
                title: "打开通知中心".into(),
                subtitle: "查看互动回复、点赞与社区系统消息".into(),
                shortcut: "",
                action: PaletteAction::Notifications,
            },
            PaletteItem {
                title: "打开社区聊天室".into(),
                subtitle: "浏览 Discourse 公共频道与 DM 私聊实时对话".into(),
                shortcut: "",
                action: PaletteAction::OpenChat,
            },
            PaletteItem {
                title: "切换纯净阅读模式".into(),
                subtitle: "隐藏左侧与话题列表，仅保留专注长文阅读区".into(),
                shortcut: "",
                action: PaletteAction::ToggleFocusReading,
            },
            PaletteItem {
                title: "生成当前话题 AI 摘要".into(),
                subtitle: "探测或流式生成当前阅读话题的核心要点总结".into(),
                shortcut: "",
                action: PaletteAction::GenerateAiSummary,
            },
            PaletteItem {
                title: "打开多模型 AI 助手".into(),
                subtitle: "展开对话面板进行当前帖子解析、自由问答与深度解读".into(),
                shortcut: "",
                action: PaletteAction::OpenAiAssistant,
            },
            PaletteItem {
                title: "打开 Linux.do 生态中心".into(),
                subtitle: "浏览 LDC 积分、CDK 分发项目与 LD 士多商品".into(),
                shortcut: "",
                action: PaletteAction::OpenEcosystem,
            },
            PaletteItem {
                title: "打开下载管理器".into(),
                subtitle: "查看附件与安装包下载进度、取消任务或打开下载目录".into(),
                shortcut: "",
                action: PaletteAction::OpenDownloads,
            },
            PaletteItem {
                title: "切换树形嵌套 / 平铺楼层视图".into(),
                subtitle: "按楼层回复层级缩进展示或切回按时间顺序平铺".into(),
                shortcut: "",
                action: PaletteAction::ToggleNestedView,
            },
            PaletteItem {
                title: "检查应用新版本".into(),
                subtitle: "向 GitHub Releases 查询最新桌面客户端发布信息".into(),
                shortcut: "",
                action: PaletteAction::CheckUpdate,
            },
            PaletteItem {
                title: "个人中心与私信".into(),
                subtitle: "查看发帖、书签、私信收发、云端与本地历史及稍后阅读".into(),
                shortcut: "",
                action: PaletteAction::ProfileSelf,
            },
            PaletteItem {
                title: "打开设置中心与多账号管理".into(),
                subtitle: "调整主题、字体、字号缩放、媒体缓存与多账号切换".into(),
                shortcut: "",
                action: PaletteAction::Settings,
            },
            PaletteItem {
                title: "切换亮 / 暗主题".into(),
                subtitle: "在 Warm Parchment 与 Warm Charcoal 间切换".into(),
                shortcut: "",
                action: PaletteAction::ToggleTheme,
            },
            PaletteItem {
                title: "显示 / 隐藏右侧阅读轨".into(),
                subtitle: "切换右侧时间轴与目录大纲可见性".into(),
                shortcut: "",
                action: PaletteAction::ToggleReadingRail,
            },
            PaletteItem {
                title: "刷新话题与板块列表".into(),
                subtitle: "重新拉取当前频道与帖子最新内容".into(),
                shortcut: "Ctrl+R",
                action: PaletteAction::ReloadTopics,
            },
            PaletteItem {
                title: "关闭全部话题标签页".into(),
                subtitle: "清理右栏顶部打开的多个话题标签".into(),
                shortcut: "",
                action: PaletteAction::CloseAllTabs,
            },
        ];

        for oc in self.ordered_categories.iter().filter(|o| !o.is_child).take(8) {
            items.push(PaletteItem {
                title: format!("切换板块 · {}", oc.category.name),
                subtitle: format!("按「{}」板块浏览话题流 ({})", oc.category.name, oc.category.slug),
                shortcut: "",
                action: PaletteAction::SwitchCategory(oc.category.id, oc.category.name.clone()),
            });
        }

        if query.is_empty() {
            return items;
        }

        items
            .into_iter()
            .filter(|it| {
                it.title.to_ascii_lowercase().contains(&query)
                    || it.subtitle.to_ascii_lowercase().contains(&query)
                    || it.shortcut.to_ascii_lowercase().contains(&query)
            })
            .collect()
    }

    pub(crate) fn run_palette_action(
        &mut self,
        action: PaletteAction,
        window: &mut gpui_kit::Window,
        cx: &mut Context<Self>,
    ) {
        self.command_palette_open = false;
        match action {
            PaletteAction::NewTopic => self.open_new_topic_composer(window, cx),
            PaletteAction::GlobalSearch => self.open_global_search(window, cx),
            PaletteAction::Notifications => self.open_notifications_panel(cx),
            PaletteAction::OpenChat => self.open_chat_panel(window, cx),
            PaletteAction::ProfileSelf => self.open_profile_panel(None, cx),
            PaletteAction::Settings => self.open_settings_panel(cx),
            PaletteAction::ToggleTheme => self.toggle_theme(cx),
            PaletteAction::ToggleReadingRail => self.toggle_reading_rail(cx),
            PaletteAction::ToggleFocusReading => self.toggle_focus_reading_mode(cx),
            PaletteAction::GenerateAiSummary => self.request_topic_ai_summary(false, cx),
            PaletteAction::OpenAiAssistant => {
                self.open_ai_assistant_overlay(true, Some(window), cx);
            }
            PaletteAction::OpenEcosystem => {
                self.open_ecosystem_overlay(crate::views::tier3_tools::EcosystemTab::Ldc, cx);
            }
            PaletteAction::OpenDownloads => self.open_downloads_overlay(cx),
            PaletteAction::ToggleNestedView => self.toggle_nested_view(cx),
            PaletteAction::CheckUpdate => self.check_app_update(false, cx),
            PaletteAction::ReloadTopics => self.refresh_all(cx),
            PaletteAction::CloseAllTabs => self.close_all_tabs(cx),
            PaletteAction::SwitchCategory(cid, cname) => {
                self.select_category(Some(cid), cx);
                self.show_notice(format!("已切换至「{cname}」板块"), cx);
            }
        }
    }

    /// 渲染 `Ctrl+K` 快捷命令面板浮层。
    pub(crate) fn render_command_palette_overlay(
        &self,
        palette: &ClaudePalette,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if !self.command_palette_open {
            return None;
        }
        let items = self.filtered_palette_items(cx);

        Some(
            div()
                .id("cmd-palette-backdrop")
                .absolute()
                .inset_0()
                .bg(rgba(0x0000006E))
                .flex()
                .items_start()
                .justify_center()
                .pt(px(72.))
                .px_6()
                .on_scroll(|_, _, cx| cx.stop_propagation())
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|view, _, _, cx| {
                        view.command_palette_open = false;
                        cx.notify();
                    }),
                )
                .child(
                    v_flex()
                        .id("cmd-palette-card")
                        .w(px(600.))
                        .max_w_full()
                        .max_h(px(520.))
                        .rounded(px(14.))
                        .bg(palette.surface1)
                        .border_1()
                        .border_color(palette.border_strong)
                        .overflow_hidden()
                        .on_scroll(|_, _, cx| cx.stop_propagation())
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .child(
                            h_flex()
                                .p_3()
                                .gap_2()
                                .items_center()
                                .border_b_1()
                                .border_color(palette.border)
                                .child(
                                    Icon::new(LucideIcon::Command)
                                        .size(px(17.))
                                        .text_color(palette.accent),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .child(
                                            Input::new(&self.command_palette_input).cleanable(true),
                                        ),
                                )
                                .child(
                                    Button::new("cmd-palette-close")
                                        .ghost()
                                        .small()
                                        .icon(IconName::Close)
                                        .tooltip("关闭命令面板 (Esc)")
                                        .on_click(cx.listener(|view, _, _, cx| {
                                            view.command_palette_open = false;
                                            cx.notify();
                                        })),
                                ),
                        )
                        .child(
                            div()
                                .id("cmd-palette-list-scroll")
                                .flex_1()
                                .min_h(px(180.))
                                .max_h(px(410.))
                                .overflow_y_scroll()
                                .p_2p5()
                                .child(if items.is_empty() {
                                    div()
                                        .py_8()
                                        .text_center()
                                        .text_size(px(13.5))
                                        .text_color(palette.text_muted)
                                        .child("没有匹配的快捷指令")
                                        .into_any_element()
                                } else {
                                    v_flex()
                                        .w_full()
                                        .gap_1()
                                        .children(items.into_iter().enumerate().map(|(idx, item)| {
                                            let action = item.action;
                                            h_flex()
                                                .id(("cmd-palette-item", idx))
                                                .w_full()
                                                .px_3()
                                                .py_2()
                                                .rounded(px(9.))
                                                .cursor_pointer()
                                                .items_center()
                                                .justify_between()
                                                .gap_3()
                                                .hover(|s| s.bg(palette.surface2))
                                                .on_click(cx.listener(move |view, _, window, cx| {
                                                    view.run_palette_action(
                                                        action.clone(),
                                                        window,
                                                        cx,
                                                    );
                                                }))
                                                .child(
                                                    v_flex()
                                                        .min_w_0()
                                                        .flex_1()
                                                        .gap(px(2.))
                                                        .child(
                                                            div()
                                                                .text_size(px(14.))
                                                                .font_semibold()
                                                                .text_color(palette.text_primary)
                                                                .child(item.title),
                                                        )
                                                        .child(
                                                            div()
                                                                .truncate()
                                                                .text_size(px(12.))
                                                                .text_color(palette.text_muted)
                                                                .child(item.subtitle),
                                                        ),
                                                )
                                                .child(if item.shortcut.is_empty() {
                                                    div().into_any_element()
                                                } else {
                                                    div()
                                                        .px_2()
                                                        .py(px(2.))
                                                        .rounded(px(5.))
                                                        .bg(palette.surface2)
                                                        .border_1()
                                                        .border_color(palette.border)
                                                        .text_size(px(11.5))
                                                        .text_color(palette.text_secondary)
                                                        .child(item.shortcut)
                                                        .into_any_element()
                                                })
                                        }))
                                        .into_any_element()
                                }),
                        ),
                )
                .into_any_element(),
        )
    }
}
