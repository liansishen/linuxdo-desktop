//! 中栏 Master 话题列表面板（对齐图 1 紧凑卡片 + 变高自适应行 + 已读/未读高对比度 + 触底无感自动翻页）。

use gpui_kit::{
    AnyElement, Context, InteractiveElement as _, IntoElement, MouseButton, ParentElement as _,
    StatefulInteractiveElement as _, Styled, Window,
    assets::IconName as LucideIcon,
    component::{
        Disableable as _, Icon, IconName, Sizable as _, StyledExt as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        input::Input,
        scroll::ScrollableElement as _,
        v_flex,
    },
    div, list, prelude::FluentBuilder as _, px,
};
use linuxdo_core::time::{TopicAgeBucket, format_relative_cn, format_topic_creation_time};

use super::components::{format_compact_count, render_round_avatar};
use crate::{
    theme::{ClaudePalette, resolve_category_color},
    workspace::{CfVerifyPhase, WorkspaceView},
};

impl WorkspaceView {
    /// 渲染中栏 Master 话题流面板。
    pub(crate) fn render_topic_list_panel(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = *cx.global::<ClaudePalette>();
        let filtered_len = self.filtered_indices.len();
        let show_search_bar = self.search_expanded || !self.search_query.trim().is_empty();

        v_flex()
            .size_full()
            .min_w_0()
            .min_h_0()
            .overflow_hidden()
            .bg(palette.background)
            .border_r_1()
            .border_color(palette.border)
            // 1. 常驻 46px 顶部工具栏（☰ + 聚合频道下拉 | 搜索切换 + 刷新）
            .child(
                h_flex()
                    .h(px(46.))
                    .flex_shrink_0()
                    .px_2p5()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .bg(palette.background)
                    .border_b_1()
                    .border_color(palette.border)
                    .child(
                        h_flex()
                            .items_center()
                            .gap_1p5()
                            .min_w_0()
                            .child(
                                Button::new("list-drawer-btn")
                                    .ghost()
                                    .small()
                                    .icon(IconName::Menu)
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        view.toggle_drawer(cx);
                                    })),
                            )
                            .child(
                                div()
                                    .id("feed-filter-trigger")
                                    .px_2p5()
                                    .py_1()
                                    .rounded(px(8.))
                                    .cursor_pointer()
                                    .flex()
                                    .items_center()
                                    .gap_1()
                                    .bg(if self.feed_menu_open {
                                        palette.surface2
                                    } else {
                                        gpui_kit::rgba(0x00000000).into()
                                    })
                                    .hover(|s| s.bg(palette.surface2))
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        let next = !view.feed_menu_open;
                                        view.close_all_overlays(cx);
                                        view.feed_menu_open = next;
                                        cx.notify();
                                    }))
                                    .child(
                                        div()
                                            .text_size(px(15.))
                                            .font_semibold()
                                            .text_color(palette.text_primary)
                                            .child(self.feed_filter.display_name()),
                                    )
                                    .child(
                                        Icon::new(IconName::ChevronDown)
                                            .size(px(15.))
                                            .text_color(palette.text_secondary),
                                    ),
                            ),
                    )
                    .child(
                        h_flex()
                            .items_center()
                            .gap_1()
                            .child(
                                Button::new("toggle-search-btn")
                                    .ghost()
                                    .small()
                                    .icon(IconName::Search)
                                    .on_click(cx.listener(|view, _, window, cx| {
                                        view.toggle_search(window, cx);
                                    })),
                            )
                            .child(
                                Button::new("list-refresh-btn")
                                    .ghost()
                                    .small()
                                    .disabled(self.topics_loading)
                                    .icon(IconName::RefreshCw)
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        view.reload_topics(cx);
                                    })),
                            ),
                    ),
            )
            // 2. 按需展开的二合一搜索栏（输入实时过滤本地，回车或点右侧按钮全站搜索）
            .when(show_search_bar, |col| {
                col.child(
                    h_flex()
                        .px_3()
                        .py_2()
                        .gap_1p5()
                        .items_center()
                        .bg(palette.surface1)
                        .border_b_1()
                        .border_color(palette.border)
                        .child(
                            div().flex_1().min_w_0().child(
                                Input::new(&self.search_input)
                                    .prefix(Icon::new(IconName::Search).small())
                                    .cleanable(true),
                            ),
                        )
                        .child(
                            Button::new("topic-list-global-search-btn")
                                .ghost()
                                .small()
                                .icon(IconName::Search)
                                .label("全站")
                                .on_click(cx.listener(|view, _, window, cx| {
                                    let q = view.search_query.clone();
                                    view.open_global_search_with_query(q, window, cx);
                                })),
                        ),
                )
            })
            // 3. 38px 快捷分类与激活标签胶囊行
            .child(self.render_category_chips_row(&palette, cx))
            // 4. Cloudflare 挑战提醒横幅
            .when(
                matches!(self.cf_verify_phase, CfVerifyPhase::AutoVerifying)
                    || self.cf_challenge_url.is_some(),
                |this| {
                    let auto_running =
                        matches!(self.cf_verify_phase, CfVerifyPhase::AutoVerifying);
                    this.child(
                        h_flex()
                            .mx_2p5()
                            .mt_2()
                            .px_3()
                            .py_2()
                            .gap_2()
                            .rounded(px(8.))
                            .items_center()
                            .justify_between()
                            .bg(if auto_running {
                                palette.accent_soft
                            } else {
                                palette.warning.opacity(0.14)
                            })
                            .border_1()
                            .border_color(if auto_running {
                                palette.accent.opacity(0.45)
                            } else {
                                palette.warning.opacity(0.4)
                            })
                            .child(
                                h_flex()
                                    .items_center()
                                    .gap_2()
                                    .min_w_0()
                                    .child(
                                        Icon::new(if auto_running {
                                            IconName::LoaderCircle
                                        } else {
                                            IconName::TriangleAlert
                                        })
                                        .small()
                                        .text_color(if auto_running {
                                            palette.accent
                                        } else {
                                            palette.warning
                                        }),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(13.5))
                                            .text_color(palette.text_primary)
                                            .child(if auto_running {
                                                "正在后台自动静默过 CF 盾，请稍候..."
                                            } else {
                                                "需要完成 Cloudflare 安全校验后继续"
                                            }),
                                    ),
                            )
                            .child(
                                Button::new("banner-cf-btn")
                                    .primary()
                                    .small()
                                    .disabled(self.auth_in_flight)
                                    .label(if auto_running {
                                        "改用手动过盾"
                                    } else {
                                        "打开 WebView2 过盾"
                                    })
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        view.trigger_cf_shield_click(cx);
                                    })),
                            ),
                    )
                },
            )
            // 5. 紧凑圆角卡片虚拟列表 / 空态 / 加载态
            .child(if self.topics_loading && self.topics.is_empty() {
                v_flex()
                    .flex_1()
                    .items_center()
                    .justify_center()
                    .gap_2()
                    .text_size(px(14.5))
                    .text_color(palette.text_muted)
                    .child(Icon::new(IconName::LoaderCircle))
                    .child("正在从 linux.do 拉取真实话题列表...")
                    .into_any_element()
            } else if filtered_len == 0 {
                v_flex()
                    .flex_1()
                    .items_center()
                    .justify_center()
                    .gap_2()
                    .px_6()
                    .text_size(px(14.5))
                    .text_color(palette.text_muted)
                    .child(if self.cf_challenge_url.is_some() {
                        "触发 Cloudflare 验证，完成上方安全校验即可恢复"
                    } else if self.topics.is_empty() {
                        "当前视图暂无话题，请尝试切换分类、登录或刷新"
                    } else {
                        "没有匹配关键词的已加载话题"
                    })
                    .child(
                        Button::new("empty-reload-btn")
                            .ghost()
                            .small()
                            .icon(IconName::RefreshCw)
                            .label("重新加载")
                            .on_click(cx.listener(|view, _, _, cx| {
                                view.reload_topics(cx);
                            })),
                    )
                    .into_any_element()
            } else {
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .pt_2()
                    .overflow_hidden()
                    .child(
                        list(
                            self.topic_list_state.clone(),
                            cx.processor(Self::render_topic_row),
                        )
                        .size_full(),
                    )
                    .vertical_scrollbar(&self.topic_list_state)
                    .into_any_element()
            })
            // 6. 仅在自动续页加载中或加载失败时于底部展示轻量反馈，平时保持极简全高列表
            .when(self.topics_loading_more && !self.topics.is_empty(), |this| {
                this.child(
                    h_flex()
                        .px_3()
                        .py_1p5()
                        .items_center()
                        .justify_center()
                        .gap_1p5()
                        .border_t_1()
                        .border_color(palette.border)
                        .bg(palette.surface1)
                        .text_size(px(13.))
                        .text_color(palette.text_muted)
                        .child(Icon::new(IconName::LoaderCircle).size(px(14.)))
                        .child("正在自动加载更多话题..."),
                )
            })
            .when(
                !self.topics_loading_more
                    && self.topics_load_more_failed
                    && self.has_more_topics
                    && !self.topics.is_empty(),
                |this| {
                    this.child(
                        h_flex()
                            .px_3()
                            .py_1p5()
                            .items_center()
                            .justify_between()
                            .border_t_1()
                            .border_color(palette.border)
                            .bg(palette.surface1)
                            .child(
                                div()
                                    .text_size(px(13.))
                                    .text_color(palette.error)
                                    .child("自动加载下一页未成功"),
                            )
                            .child(
                                Button::new("retry-more-topics-btn")
                                    .ghost()
                                    .small()
                                    .icon(IconName::RefreshCw)
                                    .label("点击重试")
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        view.load_next_topics_page(cx);
                                    })),
                            ),
                    )
                },
            )
    }

    fn render_category_chips_row(
        &self,
        palette: &ClaudePalette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let all_active = self.selected_category_id.is_none() && self.selected_tag.is_none();
        let quick_cats = self.top_level_quick_categories.iter().take(4);

        h_flex()
            .h(px(38.))
            .flex_shrink_0()
            .px_2p5()
            .items_center()
            .gap_1p5()
            .overflow_hidden()
            .border_b_1()
            .border_color(palette.border)
            .bg(palette.background)
            .child(
                div()
                    .id("chip-cat-all")
                    .px_2p5()
                    .py(px(4.))
                    .rounded_full()
                    .cursor_pointer()
                    .flex_shrink_0()
                    .text_size(px(13.))
                    .bg(if all_active {
                        palette.accent_soft
                    } else {
                        palette.surface1
                    })
                    .text_color(if all_active {
                        palette.accent
                    } else {
                        palette.text_secondary
                    })
                    .when(all_active, |el| el.font_semibold())
                    .on_click(cx.listener(|view, _, _, cx| {
                        view.selected_tag = None;
                        view.select_category(None, cx);
                    }))
                    .child("全部"),
            )
            .children(quick_cats.map(|cat| {
                let cid = cat.id;
                let active = self.selected_category_id == Some(cid);
                let dot = resolve_category_color(&cat.color, palette.dark);
                div()
                    .id(("chip-cat", cid as usize))
                    .px_2p5()
                    .py(px(4.))
                    .rounded_full()
                    .cursor_pointer()
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .text_size(px(13.))
                    .bg(if active {
                        palette.accent_soft
                    } else {
                        palette.surface1
                    })
                    .text_color(if active {
                        palette.accent
                    } else {
                        palette.text_secondary
                    })
                    .when(active, |el| el.font_semibold())
                    .hover(|s| s.bg(palette.surface2))
                    .on_click(cx.listener(move |view, _, _, cx| {
                        view.select_category(Some(cid), cx);
                    }))
                    .child(div().w(px(7.)).h(px(7.)).rounded_full().bg(dot))
                    .child(cat.name.clone())
            }))
            .when_some(self.selected_tag.as_ref(), |row, tag| {
                let tag_clone = tag.clone();
                row.child(
                    div()
                        .id("chip-active-tag")
                        .px_2p5()
                        .py(px(4.))
                        .rounded_full()
                        .cursor_pointer()
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .gap_1()
                        .bg(palette.accent_soft)
                        .border_1()
                        .border_color(palette.accent.opacity(0.45))
                        .text_size(px(13.))
                        .text_color(palette.accent)
                        .on_click(cx.listener(move |view, _, _, cx| {
                            view.toggle_tag(tag_clone.clone(), cx);
                        }))
                        .child(format!("#{tag} ×")),
                )
            })
            .child(
                div()
                    .id("chip-more-cats")
                    .ml_auto()
                    .px_2()
                    .py(px(4.))
                    .rounded_full()
                    .cursor_pointer()
                    .flex_shrink_0()
                    .text_size(px(14.))
                    .text_color(palette.text_muted)
                    .hover(|s| s.bg(palette.surface2))
                    .on_click(cx.listener(|view, _, _, cx| {
                        view.toggle_drawer(cx);
                    }))
                    .child("＋"),
            )
    }

    /// 渲染单张自适应高度的话题卡片，并在滚动临近尾部时自动续加载下一页。
    fn render_topic_row(
        &mut self,
        visible_pos: usize,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if visible_pos + 4 >= self.filtered_indices.len()
            && self.search_query.trim().is_empty()
            && self.has_more_topics
            && !self.topics_loading
            && !self.topics_loading_more
            && !self.topics_load_more_failed
            && !self.topics_auto_load_queued
        {
            self.topics_auto_load_queued = true;
            let weak = cx.weak_entity();
            cx.defer(move |cx| {
                let _ = weak.update(cx, |view, cx| {
                    view.topics_auto_load_queued = false;
                    view.load_next_topics_page(cx);
                });
            });
        }

        let Some(&topic_idx) = self.filtered_indices.get(visible_pos) else {
            return div().into_any_element();
        };
        let Some(topic) = self.topics.get(topic_idx) else {
            return div().into_any_element();
        };

        let palette = *cx.global::<ClaudePalette>();
        let topic_id = topic.id;
        let is_selected = self.selected_topic_id == Some(topic_id);
        let has_unread = topic.unseen || topic.unread_posts > 0 || topic.new_posts > 0;
        let is_fully_read =
            !topic.unseen && topic.unread_posts == 0 && topic.last_read_post_number.is_some();
        let dim_read = is_fully_read && !is_selected;

        let category = self.category_map.get(&topic.category_id);
        let category_name = category
            .map(|c| c.name.clone())
            .unwrap_or_else(|| "默认".to_string());
        let category_color = category
            .map(|c| resolve_category_color(&c.color, palette.dark))
            .unwrap_or(palette.accent);

        let author_display_name = topic
            .author_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&topic.author_username);

        let replies_count = topic.posts_count.saturating_sub(1);
        let last_reply_rel = format_relative_cn(&topic.last_posted_at);
        let creation_badge = format_topic_creation_time(&topic.created_at);
        let reply_hot = !dim_read && (has_unread || replies_count >= 15);

        let compact_density = self.app_settings.compact_card_density;
        let show_avatar = self.app_settings.show_topic_avatar;
        let show_category = self.app_settings.show_topic_category;
        let show_tags = self.app_settings.show_topic_tags;

        div()
            .w_full()
            .px_2p5()
            .when(compact_density, |d| d.pb_1p5())
            .when(!compact_density, |d| d.pb_2p5())
            .child(
                v_flex()
                    .id(("compact-topic-card", topic_id as usize))
                    .relative()
                    .w_full()
                    .when(compact_density, |c| c.gap_2().px_3().py_2p5())
                    .when(!compact_density, |c| c.gap_2p5().px_3p5().py_3p5())
                    .rounded(px(10.))
                    .cursor_pointer()
                    .bg(if is_selected {
                        palette.accent_soft
                    } else {
                        palette.surface1
                    })
                    .when(!is_selected, |el| el.hover(|s| s.bg(palette.surface2)))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|view, _, window, cx| {
                            view.focus_workspace_root(window, cx);
                        }),
                    )
                    .on_click(cx.listener(move |view, _, window, cx| {
                        view.focus_workspace_root(window, cx);
                        view.select_topic(topic_id, None, cx);
                    }))
                    .when(is_selected, |card| {
                        card.child(
                            div()
                                .absolute()
                                .left(px(0.))
                                .top(px(12.))
                                .bottom(px(12.))
                                .w(px(3.))
                                .rounded_r_full()
                                .bg(palette.accent),
                        )
                    })
                    // 上层：状态小标 + 自适应 1~2 行标题 + 右上角未读标记
                    .child(
                        h_flex()
                            .w_full()
                            .items_start()
                            .justify_between()
                            .gap_2()
                            .child(
                                h_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .items_start()
                                    .gap_1p5()
                                    .when(topic.pinned, |row| {
                                        row.child(
                                            div().mt(px(3.)).flex_shrink_0().child(
                                                Icon::new(LucideIcon::Pin)
                                                    .size(px(14.))
                                                    .text_color(if dim_read {
                                                        palette.text_muted
                                                    } else {
                                                        palette.accent
                                                    }),
                                            ),
                                        )
                                    })
                                    .when(topic.has_accepted_answer, |row| {
                                        row.child(
                                            div().mt(px(3.)).flex_shrink_0().child(
                                                Icon::new(LucideIcon::SquareCheck)
                                                    .size(px(15.))
                                                    .text_color(if dim_read {
                                                        palette.success.opacity(0.45)
                                                    } else {
                                                        palette.success
                                                    }),
                                            ),
                                        )
                                    })
                                    .when(topic.closed, |row| {
                                        row.child(
                                            div().mt(px(3.)).flex_shrink_0().child(
                                                Icon::new(LucideIcon::Lock)
                                                    .size(px(14.))
                                                    .text_color(if dim_read {
                                                        palette.text_muted
                                                    } else {
                                                        palette.text_secondary
                                                    }),
                                            ),
                                        )
                                    })
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .text_size(px(15.5))
                                            .line_height(px(22.))
                                            .max_h(px(44.))
                                            .overflow_hidden()
                                            .when(!dim_read, |el| el.font_semibold())
                                            .text_color(if dim_read {
                                                palette.text_muted
                                            } else {
                                                palette.text_primary
                                            })
                                            .child(topic.title.clone()),
                                    ),
                            )
                            .when(has_unread, |row| {
                                if topic.unread_posts > 0 {
                                    row.child(
                                        div()
                                            .mt(px(2.))
                                            .px_1p5()
                                            .py(px(1.))
                                            .flex_shrink_0()
                                            .rounded_full()
                                            .bg(palette.accent_soft)
                                            .text_size(px(11.5))
                                            .font_semibold()
                                            .text_color(palette.accent)
                                            .child(topic.unread_posts.to_string()),
                                    )
                                } else {
                                    row.child(
                                        div()
                                            .mt(px(6.))
                                            .w(px(7.))
                                            .h(px(7.))
                                            .flex_shrink_0()
                                            .rounded_full()
                                            .bg(palette.accent),
                                    )
                                }
                            }),
                    )
                    // 下层：可选 36px 圆形发帖人头像 + 右侧两小行（昵称+时间 / 板块+标签+三项统计）
                    .child(
                        h_flex()
                            .w_full()
                            .items_center()
                            .gap_2p5()
                            .when(show_avatar, |row| {
                                row.child(
                                    div()
                                        .opacity(if dim_read { 0.62 } else { 1.0 })
                                        .child(render_round_avatar(
                                            topic.author_avatar_url.as_deref(),
                                            author_display_name,
                                            px(36.),
                                            &palette,
                                            None,
                                            false,
                                        )),
                                )
                            })
                            .child(
                                v_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .gap(px(3.))
                                    // 上小行：左 = 发帖人昵称，右 = 发帖时间着色 · 最后回复相对时间
                                    .child(
                                        h_flex()
                                            .w_full()
                                            .items_center()
                                            .justify_between()
                                            .gap_2()
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .min_w_0()
                                                    .truncate()
                                                    .text_size(px(13.5))
                                                    .when(!dim_read, |el| el.font_semibold())
                                                    .text_color(if dim_read {
                                                        palette.text_muted
                                                    } else {
                                                        palette.text_primary
                                                    })
                                                    .child(author_display_name.to_string()),
                                            )
                                            .child(
                                                h_flex()
                                                    .flex_shrink_0()
                                                    .items_center()
                                                    .gap_1()
                                                    .text_size(px(12.5))
                                                    .text_color(palette.text_muted)
                                                    .map(|times| match creation_badge {
                                                        Some((ref age_text, bucket)) => {
                                                            let age_color = match bucket {
                                                                TopicAgeBucket::Today => {
                                                                    palette.accent
                                                                }
                                                                TopicAgeBucket::WithinWeek => {
                                                                    palette.success
                                                                }
                                                                TopicAgeBucket::WithinMonth => {
                                                                    palette.text_secondary
                                                                }
                                                                TopicAgeBucket::Older => {
                                                                    palette.text_muted
                                                                }
                                                            };
                                                            let final_age_color = if dim_read {
                                                                age_color.opacity(0.65)
                                                            } else {
                                                                age_color
                                                            };
                                                            times
                                                                .child(
                                                                    div()
                                                                        .text_color(final_age_color)
                                                                        .child(age_text.clone()),
                                                                )
                                                                .child("·")
                                                                .child(last_reply_rel)
                                                        }
                                                        None => times.child(last_reply_rel),
                                                    }),
                                            ),
                                    )
                                    // 下小行：左 = 8x8 板块小方色块/名称 + 纯文字 #标签，右 = 浏览/点赞/回复
                                    .child(
                                        h_flex()
                                            .w_full()
                                            .items_center()
                                            .justify_between()
                                            .gap_2()
                                            .child(
                                                h_flex()
                                                    .flex_1()
                                                    .min_w_0()
                                                    .items_center()
                                                    .gap_1p5()
                                                    .overflow_hidden()
                                                    .when(show_category, |row| {
                                                        row.child(
                                                            h_flex()
                                                                .items_center()
                                                                .gap_1()
                                                                .flex_shrink_0()
                                                                .child(
                                                                    div()
                                                                        .w(px(8.))
                                                                        .h(px(8.))
                                                                        .rounded(px(2.))
                                                                        .bg(if dim_read {
                                                                            category_color
                                                                                .opacity(0.55)
                                                                        } else {
                                                                            category_color
                                                                        }),
                                                                )
                                                                .child(
                                                                    div()
                                                                        .text_size(px(12.5))
                                                                        .text_color(if dim_read {
                                                                            palette.text_muted
                                                                        } else {
                                                                            palette.text_secondary
                                                                        })
                                                                        .child(category_name),
                                                                ),
                                                        )
                                                    })
                                                    .when(show_tags, |row| {
                                                        row.children(topic.tags.iter().take(4).map(
                                                            |tag| {
                                                                div()
                                                                    .flex_shrink_0()
                                                                    .text_size(px(12.5))
                                                                    .text_color(palette.text_muted)
                                                                    .child(format!("#{tag}"))
                                                            },
                                                        ))
                                                    }),
                                            )
                                            .child(
                                                h_flex()
                                                    .flex_shrink_0()
                                                    .items_center()
                                                    .gap_2()
                                                    .text_size(px(12.5))
                                                    .child(
                                                        h_flex()
                                                            .items_center()
                                                            .gap_0p5()
                                                            .text_color(palette.text_muted)
                                                            .child(
                                                                Icon::new(LucideIcon::Eye)
                                                                    .size(px(13.)),
                                                            )
                                                            .child(format_compact_count(
                                                                topic.views,
                                                            )),
                                                    )
                                                    .child(
                                                        h_flex()
                                                            .items_center()
                                                            .gap_0p5()
                                                            .text_color(palette.text_muted)
                                                            .child(
                                                                Icon::new(LucideIcon::Heart)
                                                                    .size(px(13.)),
                                                            )
                                                            .child(format_compact_count(
                                                                topic.like_count,
                                                            )),
                                                    )
                                                    .child(
                                                        h_flex()
                                                            .items_center()
                                                            .gap_0p5()
                                                            .text_color(if reply_hot {
                                                                palette.accent
                                                            } else {
                                                                palette.text_muted
                                                            })
                                                            .child(
                                                                Icon::new(
                                                                    LucideIcon::MessageSquare,
                                                                )
                                                                .size(px(13.)),
                                                            )
                                                            .child(format_compact_count(
                                                                replies_count,
                                                            )),
                                                    ),
                                            ),
                                    ),
                            ),
                    ),
            )
            .into_any_element()
    }
}
