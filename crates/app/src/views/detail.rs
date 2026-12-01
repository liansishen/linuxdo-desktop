//! 右栏帖子阅读面板（对齐图 2 通透无框画布 + 发丝线楼层 + 右侧悬浮时间轴 `TopicReadingRail`）。

use gpui_kit::{
    AnyElement, App, Context, InteractiveElement as _, IntoElement, ParentElement as _,
    StatefulInteractiveElement as _, Styled, WeakEntity,
    assets::IconName as LucideIcon,
    component::{
        Disableable as _, Icon, IconName, Sizable as _, StyledExt as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        scroll::ScrollableElement as _,
        text::TextView,
        v_flex,
    },
    div, prelude::FluentBuilder as _, px,
};
use linuxdo_core::{shell::open_external_url, time::format_relative_cn};
use linuxdo_discourse::TopicDetailData;
use linuxdo_richtext::extract_internal_topic_id;

use super::components::{format_compact_count, render_category_icon, render_round_avatar};
use crate::{
    theme::{ClaudePalette, resolve_category_color},
    workspace::{ActiveTopicDetail, RenderedPost, SITE_ORIGIN, WorkspaceView},
};

impl WorkspaceView {
    /// 渲染右栏详情工作区：左侧 `800px` 居中通透阅读画布，右侧透明悬浮 `TopicReadingRail`。
    pub(crate) fn render_detail_panel(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let palette = *cx.global::<ClaudePalette>();
        let weak_view = cx.weak_entity();

        let offset_y = f32::from(self.detail_scroll_handle.offset().y);
        let max_offset_y = f32::from(self.detail_scroll_handle.max_offset().y);
        let scrolled_y = (-offset_y).max(0.0);
        let scroll_ratio = if max_offset_y > 1.0 {
            (scrolled_y / max_offset_y).clamp(0.0, 1.0)
        } else {
            0.0
        };

        let remaining_count = self
            .detail
            .as_ref()
            .map(|active| {
                active
                    .data
                    .stream_post_ids
                    .len()
                    .saturating_sub(active.loaded_post_ids.len())
            })
            .unwrap_or(0);

        if max_offset_y > 1.0
            && (max_offset_y - scrolled_y) <= 560.0
            && remaining_count > 0
            && !self.detail_loading
            && !self.loading_more_posts
            && !self.posts_load_more_failed
            && !self.posts_auto_load_queued
        {
            self.posts_auto_load_queued = true;
            let weak = cx.weak_entity();
            cx.defer(move |cx| {
                let _ = weak.update(cx, |view, cx| {
                    view.posts_auto_load_queued = false;
                    view.load_more_posts(cx);
                });
            });
        }

        h_flex()
            .size_full()
            .min_w_0()
            .min_h_0()
            .overflow_hidden()
            .bg(palette.background)
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .overflow_hidden()
                    .child(if self.detail_loading {
                        v_flex()
                            .size_full()
                            .items_center()
                            .justify_center()
                            .gap_2()
                            .text_size(px(14.5))
                            .text_color(palette.text_muted)
                            .child(Icon::new(IconName::LoaderCircle))
                            .child("正在拉取话题正文与楼层...")
                            .into_any_element()
                    } else if let Some(active) = &self.detail {
                        let detail = &active.data;
                        let total_stream = detail
                            .stream_post_ids
                            .len()
                            .max(active.rendered_posts.len());

                        div()
                            .relative()
                            .size_full()
                            .overflow_hidden()
                            .child(
                                div()
                                    .id("real-topic-detail-scroll")
                                    .size_full()
                                    .overflow_y_scroll()
                                    .track_scroll(&self.detail_scroll_handle)
                                    .child(
                                        // 居中限宽 800px，通透统一暖色画布
                                        div()
                                            .w_full()
                                            .flex()
                                            .justify_center()
                                            .px_6()
                                            .py_5()
                                            .child(
                                                v_flex()
                                                    .w_full()
                                                    .max_w(px(800.))
                                                    .min_w_0()
                                                    .child(self.render_topic_header(
                                                        detail,
                                                        &palette,
                                                        cx,
                                                    ))
                                                    .children(active.rendered_posts.iter().map(
                                                        |rp| {
                                                            Self::render_post_item(
                                                                detail.id,
                                                                rp,
                                                                &palette,
                                                                weak_view.clone(),
                                                            )
                                                        },
                                                    ))
                                                    .child(self.render_detail_footer(
                                                        total_stream,
                                                        remaining_count,
                                                        max_offset_y,
                                                        &palette,
                                                        cx,
                                                    )),
                                            ),
                                    ),
                            )
                            .vertical_scrollbar(&self.detail_scroll_handle)
                            .into_any_element()
                    } else {
                        v_flex()
                            .size_full()
                            .items_center()
                            .justify_center()
                            .gap_2()
                            .text_size(px(14.5))
                            .text_color(palette.text_muted)
                            .child(Icon::new(IconName::BookOpen).size(px(30.)))
                            .child("从左侧话题列表选择一个帖子开始阅读")
                            .into_any_element()
                    }),
            )
            // 右侧透明悬浮阅读时间轴（无背景条、无左竖边框）
            .when(
                self.reading_rail_visible && self.detail.is_some() && !self.detail_loading,
                |flex| {
                    if let Some(active) = &self.detail {
                        flex.child(self.render_reading_rail(
                            active,
                            scroll_ratio,
                            &palette,
                            cx,
                        ))
                    } else {
                        flex
                    }
                },
            )
            .into_any_element()
    }

    fn render_topic_header(
        &self,
        detail: &TopicDetailData,
        palette: &ClaudePalette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let category = self.category_map.get(&detail.category_id);
        let category_name = category
            .map(|c| c.name.clone())
            .unwrap_or_else(|| "默认".to_string());
        let category_color = category
            .map(|c| resolve_category_color(&c.color, palette.dark))
            .unwrap_or(palette.accent);
        let header_time = if !detail.created_at.trim().is_empty() {
            format_relative_cn(&detail.created_at)
        } else {
            format_relative_cn(&detail.last_posted_at)
        };
        let replies_count = detail.posts_count.saturating_sub(1);
        let topic_web_url = format!("{SITE_ORIGIN}/t/{}/{}", detail.slug, detail.id);

        v_flex()
            .pb_4()
            .gap_2p5()
            .border_b_1()
            .border_color(palette.border.opacity(0.75))
            // 1. 大号粗体主标题 + 阅读轨显隐开关
            .child(
                h_flex()
                    .items_start()
                    .justify_between()
                    .gap_3()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(px(22.))
                            .line_height(px(30.))
                            .font_bold()
                            .text_color(palette.text_primary)
                            .child(detail.title.clone()),
                    )
                    .child(
                        h_flex()
                            .items_center()
                            .gap_1()
                            .flex_shrink_0()
                            .when(!self.reading_rail_visible, |row| {
                                row.child(
                                    Button::new("hdr-refresh-topic-btn")
                                        .ghost()
                                        .small()
                                        .disabled(self.detail_loading)
                                        .icon(IconName::RefreshCw)
                                        .on_click(cx.listener(|view, _, _, cx| {
                                            view.refresh_current_topic(cx);
                                        })),
                                )
                                .child(
                                    Button::new("hdr-open-browser-btn")
                                        .ghost()
                                        .small()
                                        .icon(IconName::ExternalLink)
                                        .on_click(cx.listener(move |view, _, _, cx| {
                                            if let Err(err) = open_external_url(&topic_web_url) {
                                                view.show_error(
                                                    format!("打开外部浏览器失败: {err:#}"),
                                                    false,
                                                    cx,
                                                );
                                            }
                                        })),
                                )
                            })
                            .child(
                                Button::new("toggle-reading-rail-btn")
                                    .ghost()
                                    .small()
                                    .icon(if self.reading_rail_visible {
                                        IconName::PanelRightClose
                                    } else {
                                        IconName::PanelRightOpen
                                    })
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        view.toggle_reading_rail(cx);
                                    })),
                            ),
                    ),
            )
            // 2. 分类软胶囊 + 标签软胶囊
            .child(
                h_flex()
                    .items_center()
                    .gap_2()
                    .flex_wrap()
                    .child(
                        h_flex()
                            .items_center()
                            .gap_1p5()
                            .px_2p5()
                            .py(px(3.))
                            .rounded_full()
                            .bg(category_color.opacity(0.14))
                            .child(match category {
                                Some(cat) => render_category_icon(cat, category_color, px(14.)),
                                None => div()
                                    .w(px(8.))
                                    .h(px(8.))
                                    .rounded_full()
                                    .bg(category_color)
                                    .into_any_element(),
                            })
                            .child(
                                div()
                                    .text_size(px(13.))
                                    .font_medium()
                                    .text_color(palette.text_primary)
                                    .child(category_name),
                            ),
                    )
                    .when(detail.has_accepted_answer, |this| {
                        this.child(
                            div()
                                .px_2p5()
                                .py(px(3.))
                                .rounded_full()
                                .bg(palette.success.opacity(0.14))
                                .text_size(px(13.))
                                .text_color(palette.success)
                                .child("已有解决方案"),
                        )
                    })
                    .when(detail.closed, |this| {
                        this.child(
                            div()
                                .px_2p5()
                                .py(px(3.))
                                .rounded_full()
                                .bg(palette.surface2)
                                .text_size(px(13.))
                                .text_color(palette.text_muted)
                                .child("已关闭"),
                        )
                    })
                    .children(detail.tags.iter().map(|tag| {
                        h_flex()
                            .items_center()
                            .gap_1p5()
                            .px_2p5()
                            .py(px(3.))
                            .rounded_full()
                            .bg(palette.surface1)
                            .child(
                                div()
                                    .w(px(5.))
                                    .h(px(5.))
                                    .rounded_full()
                                    .bg(palette.text_muted.opacity(0.65)),
                            )
                            .child(
                                div()
                                    .text_size(px(13.))
                                    .text_color(palette.text_secondary)
                                    .child(tag.clone()),
                            )
                    })),
            )
            // 3. 极简统计行（回复 · 浏览 · 时间）
            .child(
                h_flex()
                    .items_center()
                    .gap_2()
                    .text_size(px(13.))
                    .text_color(palette.text_muted)
                    .child(
                        h_flex()
                            .items_center()
                            .gap_1()
                            .child(Icon::new(LucideIcon::MessageSquare).size(px(13.5)))
                            .child(format!("{replies_count} 回复")),
                    )
                    .child("·")
                    .child(
                        h_flex()
                            .items_center()
                            .gap_1()
                            .child(Icon::new(LucideIcon::Eye).size(px(13.5)))
                            .child(format!("{} 浏览", format_compact_count(detail.views))),
                    )
                    .child("·")
                    .child(
                        h_flex()
                            .items_center()
                            .gap_1()
                            .child(Icon::new(LucideIcon::Clock).size(px(13.5)))
                            .child(header_time),
                    ),
            )
            // 4. 重叠参与者小圆头像 + 参与者与赞数
            .when(
                detail.participant_count > 0 || !detail.participants.is_empty() || detail.like_count > 0,
                |this| {
                    this.child(
                        h_flex()
                            .items_center()
                            .gap_2()
                            .pt(px(2.))
                            .when(!detail.participants.is_empty(), |row| {
                                row.child(
                                    h_flex().items_center().children(
                                        detail.participants.iter().take(5).enumerate().map(
                                            |(idx, participant)| {
                                                let name = participant
                                                    .name
                                                    .as_deref()
                                                    .map(str::trim)
                                                    .filter(|s| !s.is_empty())
                                                    .unwrap_or(&participant.username);
                                                div()
                                                    .when(idx > 0, |el| el.ml(px(-6.)))
                                                    .child(render_round_avatar(
                                                        participant.avatar_url.as_deref(),
                                                        name,
                                                        px(22.),
                                                        palette,
                                                        Some(palette.background),
                                                        true,
                                                    ))
                                            },
                                        ),
                                    ),
                                )
                            })
                            .when(detail.participant_count > 0, |row| {
                                row.child(
                                    div()
                                        .text_size(px(13.))
                                        .text_color(palette.text_secondary)
                                        .child(format!("{} 参与者", detail.participant_count)),
                                )
                            })
                            .when(detail.participant_count > 0 && detail.like_count > 0, |row| {
                                row.child(
                                    div()
                                        .text_size(px(13.))
                                        .text_color(palette.text_muted)
                                        .child("·"),
                                )
                            })
                            .when(detail.like_count > 0, |row| {
                                row.child(
                                    h_flex()
                                        .items_center()
                                        .gap_1()
                                        .text_size(px(13.))
                                        .text_color(palette.text_secondary)
                                        .child(Icon::new(LucideIcon::Heart).size(px(13.)))
                                        .child(format!(
                                            "{} 赞",
                                            format_compact_count(detail.like_count)
                                        )),
                                )
                            }),
                    )
                },
            )
    }

    fn render_post_item(
        topic_id: u64,
        rendered: &RenderedPost,
        palette: &ClaudePalette,
        weak_view: WeakEntity<Self>,
    ) -> impl IntoElement {
        let post = &rendered.post;
        let time_label = format_relative_cn(&post.created_at);
        let author_display_name = post
            .name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&post.username);

        let weak_like = weak_view.clone();
        let weak_react = weak_view.clone();
        let weak_reply = weak_view.clone();
        let weak_copy = weak_view.clone();
        let post_id_usize = post.id as usize;
        let post_no = post.post_number;

        v_flex()
            .w_full()
            .min_w_0()
            .py_5()
            .gap_3()
            .border_b_1()
            .border_color(palette.border.opacity(0.65))
            // 1. 头部：左（38px 圆形头像 + 两行昵称/@username+设备），右（两行右对齐时间 + 浅灰 #楼号）
            .child(
                h_flex()
                    .items_start()
                    .justify_between()
                    .gap_3()
                    .child(
                        h_flex()
                            .items_center()
                            .gap_2p5()
                            .min_w_0()
                            .flex_1()
                            .child(render_round_avatar(
                                post.avatar_url.as_deref(),
                                author_display_name,
                                px(38.),
                                palette,
                                None,
                                false,
                            ))
                            .child(
                                v_flex()
                                    .min_w_0()
                                    .flex_1()
                                    .gap(px(2.))
                                    .child(
                                        h_flex()
                                            .items_center()
                                            .gap_1p5()
                                            .min_w_0()
                                            .flex_wrap()
                                            .child(
                                                div()
                                                    .text_size(px(15.))
                                                    .font_semibold()
                                                    .text_color(palette.text_primary)
                                                    .child(author_display_name.to_string()),
                                            )
                                            .when(post.admin || post.moderator, |this| {
                                                this.child(
                                                    div()
                                                        .px_1p5()
                                                        .py(px(1.))
                                                        .rounded(px(4.))
                                                        .bg(palette.accent_soft)
                                                        .text_size(px(11.5))
                                                        .text_color(palette.accent)
                                                        .child(if post.admin {
                                                            "管理员"
                                                        } else {
                                                            "版主"
                                                        }),
                                                )
                                            })
                                            .when(post.accepted_answer, |this| {
                                                this.child(
                                                    div()
                                                        .px_1p5()
                                                        .py(px(1.))
                                                        .rounded(px(4.))
                                                        .bg(palette.success.opacity(0.14))
                                                        .text_size(px(11.5))
                                                        .text_color(palette.success)
                                                        .child("解决方案"),
                                                )
                                            })
                                            .when_some(post.reply_to_post_number, |this, target_no| {
                                                this.child(
                                                    div()
                                                        .px_1p5()
                                                        .py(px(1.))
                                                        .rounded(px(4.))
                                                        .bg(palette.surface1)
                                                        .text_size(px(11.5))
                                                        .text_color(palette.text_muted)
                                                        .child(format!("回复 #{target_no}")),
                                                )
                                            }),
                                    )
                                    .child(
                                        h_flex()
                                            .items_center()
                                            .gap_1p5()
                                            .min_w_0()
                                            .child(
                                                div()
                                                    .text_size(px(12.5))
                                                    .text_color(palette.text_muted)
                                                    .child(format!("@{}", post.username)),
                                            )
                                            .when_some(post.ios_device_name.as_ref(), |row, dev| {
                                                row.child(
                                                    h_flex()
                                                        .items_center()
                                                        .gap_1()
                                                        .px_1p5()
                                                        .py(px(1.))
                                                        .rounded(px(4.))
                                                        .bg(palette.surface1)
                                                        .text_size(px(11.5))
                                                        .text_color(palette.text_muted)
                                                        .child(
                                                            Icon::new(LucideIcon::Smartphone)
                                                                .size(px(11.5)),
                                                        )
                                                        .child(dev.clone()),
                                                )
                                            }),
                                    ),
                            ),
                    )
                    .child(
                        v_flex()
                            .items_end()
                            .flex_shrink_0()
                            .gap(px(2.))
                            .child(
                                div()
                                    .text_size(px(12.5))
                                    .text_color(palette.text_muted)
                                    .child(time_label),
                            )
                            .child(
                                div()
                                    .text_size(px(12.))
                                    .text_color(palette.text_muted.opacity(0.75))
                                    .child(format!("#{post_no}")),
                            ),
                    ),
            )
            // 2. 通透舒适的正文区
            .child(
                TextView::html(("post-body", post_id_usize), rendered.clean_html.clone())
                    .w_full()
                    .text_size(px(15.5))
                    .line_height(px(26.))
                    .selectable(true)
                    .on_link_click({
                        let weak_view = weak_view.clone();
                        move |url, _event, _window, cx| {
                            tracing::debug!(topic_id, url = %url, "点击楼层正文链接");
                            Self::handle_post_link_click(url.as_ref(), &weak_view, cx);
                        }
                    }),
            )
            // 3. 底部轻操作栏：左置点赞胶囊，右置极简圆角图标栏
            .child(
                h_flex()
                    .w_full()
                    .items_center()
                    .justify_between()
                    .pt_1()
                    .child(if post.like_count > 0 {
                        h_flex()
                            .items_center()
                            .gap_1()
                            .px_2p5()
                            .py(px(3.))
                            .rounded_full()
                            .bg(palette.surface1)
                            .text_size(px(12.5))
                            .text_color(palette.text_secondary)
                            .child(Icon::new(LucideIcon::Heart).size(px(13.)))
                            .child(format_compact_count(post.like_count))
                            .into_any_element()
                    } else {
                        div().into_any_element()
                    })
                    .child(
                        h_flex()
                            .items_center()
                            .gap_1()
                            .child(Self::render_post_icon_action(
                                ("post-like-btn", post_id_usize),
                                Icon::new(LucideIcon::Heart).size(px(15.)),
                                palette,
                                move |_, _, cx| {
                                    let _ = weak_like.update(cx, |view, cx| {
                                        view.show_stage3_hint("楼层点赞", cx);
                                    });
                                },
                            ))
                            .child(Self::render_post_icon_action(
                                ("post-react-btn", post_id_usize),
                                Icon::new(LucideIcon::HeartPlus).size(px(15.)),
                                palette,
                                move |_, _, cx| {
                                    let _ = weak_react.update(cx, |view, cx| {
                                        view.show_stage3_hint("表情回应", cx);
                                    });
                                },
                            ))
                            .child(Self::render_post_icon_action(
                                ("post-reply-btn", post_id_usize),
                                Icon::new(LucideIcon::Reply).size(px(15.)),
                                palette,
                                move |_, _, cx| {
                                    let _ = weak_reply.update(cx, |view, cx| {
                                        view.show_stage3_hint("楼层回复", cx);
                                    });
                                },
                            ))
                            .child(Self::render_post_icon_action(
                                ("post-more-btn", post_id_usize),
                                Icon::new(IconName::Ellipsis).size(px(15.)),
                                palette,
                                move |_, _, cx| {
                                    let _ = weak_copy.update(cx, |view, cx| {
                                        view.copy_post_url(post_no, cx);
                                    });
                                },
                            )),
                    ),
            )
    }

    fn render_post_icon_action(
        id: (&'static str, usize),
        icon: Icon,
        palette: &ClaudePalette,
        on_click: impl Fn(&gpui_kit::ClickEvent, &mut gpui_kit::Window, &mut App) + 'static,
    ) -> impl IntoElement {
        div()
            .id(id)
            .px_2()
            .py_1()
            .rounded(px(8.))
            .cursor_pointer()
            .flex()
            .items_center()
            .justify_center()
            .text_color(palette.text_muted)
            .hover(|s| s.bg(palette.surface1).text_color(palette.text_primary))
            .on_click(on_click)
            .child(icon)
    }

    fn render_detail_footer(
        &self,
        total_stream: usize,
        remaining_count: usize,
        max_offset_y: f32,
        palette: &ClaudePalette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        div().w_full().py_5().flex().justify_center().child(
            if self.loading_more_posts {
                h_flex()
                    .items_center()
                    .gap_2()
                    .text_size(px(13.))
                    .text_color(palette.text_muted)
                    .child(Icon::new(IconName::LoaderCircle).size(px(15.)))
                    .child("正在自动加载后续楼层...")
                    .into_any_element()
            } else if self.posts_load_more_failed && remaining_count > 0 {
                h_flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .text_size(px(13.))
                            .text_color(palette.error)
                            .child("自动加载后续楼层失败"),
                    )
                    .child(
                        Button::new("retry-more-posts-btn")
                            .ghost()
                            .small()
                            .icon(IconName::RefreshCw)
                            .label("点击重试")
                            .on_click(cx.listener(|view, _, _, cx| {
                                view.load_more_posts(cx);
                            })),
                    )
                    .into_any_element()
            } else if remaining_count > 0 && max_offset_y <= 1.0 {
                Button::new("fallback-more-posts-btn")
                    .ghost()
                    .small()
                    .icon(IconName::ChevronDown)
                    .label(format!("继续加载剩余 {remaining_count} 楼"))
                    .on_click(cx.listener(|view, _, _, cx| {
                        view.load_more_posts(cx);
                    }))
                    .into_any_element()
            } else if remaining_count == 0 {
                div()
                    .text_size(px(13.))
                    .text_color(palette.text_muted)
                    .child(format!("— 已加载全部 {total_stream} 层 —"))
                    .into_any_element()
            } else {
                div().into_any_element()
            },
        )
    }

    /// 渲染右侧透明悬浮 `TopicReadingRail`：无灰底边框、竖向时间轴与柔和快捷操作。
    fn render_reading_rail(
        &self,
        active: &ActiveTopicDetail,
        scroll_ratio: f32,
        palette: &ClaudePalette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let total_stream = active
            .data
            .stream_post_ids
            .len()
            .max(active.rendered_posts.len())
            .max(1);
        let loaded_posts = &active.rendered_posts;
        let max_loaded_idx = loaded_posts.len().saturating_sub(1);
        let est_idx = ((max_loaded_idx as f32) * scroll_ratio).round() as usize;
        let current_post = loaded_posts.get(est_idx.min(max_loaded_idx));
        let current_post_no = current_post.map(|rp| rp.post.post_number).unwrap_or(1);
        let current_date_label = current_post
            .map(|rp| format_relative_cn(&rp.post.created_at))
            .unwrap_or_else(|| "今天".to_string());
        let top_date_label = loaded_posts
            .first()
            .map(|rp| format_relative_cn(&rp.post.created_at))
            .unwrap_or_else(|| "开头".to_string());

        let track_height: f32 = 160.0;
        let thumb_height: f32 = 28.0;
        let thumb_top = (track_height - thumb_height) * scroll_ratio;
        let topic_web_url = format!("{SITE_ORIGIN}/t/{}/{}", active.data.slug, active.data.id);

        v_flex()
            .w(px(188.))
            .flex_shrink_0()
            .h_full()
            .bg(palette.background)
            .px_4()
            .py_5()
            .gap_4()
            // 1. 极细竖向时间轴 + 陶土红进度块
            .child(
                h_flex()
                    .id("reading-rail-timeline")
                    .cursor_pointer()
                    .items_start()
                    .gap_2p5()
                    .on_click(cx.listener(|view, _, _, cx| {
                        view.scroll_detail_to_top(cx);
                    }))
                    .child(
                        div()
                            .relative()
                            .w(px(4.))
                            .h(px(track_height))
                            .flex()
                            .justify_center()
                            .child(
                                div()
                                    .w(px(2.))
                                    .h_full()
                                    .rounded_full()
                                    .bg(palette.border),
                            )
                            .child(
                                div()
                                    .absolute()
                                    .top(px(thumb_top))
                                    .left(px(0.))
                                    .w(px(4.))
                                    .h(px(thumb_height))
                                    .rounded_full()
                                    .bg(palette.accent),
                            ),
                    )
                    .child(
                        div()
                            .text_size(px(12.))
                            .text_color(palette.text_muted)
                            .child(top_date_label),
                    ),
            )
            // 2. 当前楼层比与时间
            .child(
                v_flex()
                    .gap_0p5()
                    .child(
                        div()
                            .text_size(px(15.5))
                            .font_semibold()
                            .text_color(palette.text_primary)
                            .child(format!("{current_post_no} / {total_stream}")),
                    )
                    .child(
                        div()
                            .text_size(px(12.5))
                            .text_color(palette.text_muted)
                            .child(current_date_label),
                    ),
            )
            // 3. 柔和灰胶囊回复入口（外观对齐图 2，阶段 3 接编辑器）
            .child(
                h_flex()
                    .id("rail-quick-reply-pill")
                    .w_full()
                    .px_3()
                    .py_2()
                    .rounded_full()
                    .cursor_pointer()
                    .bg(palette.surface2)
                    .hover(|s| s.bg(palette.surface3))
                    .items_center()
                    .gap_2()
                    .on_click(cx.listener(|view, _, _, cx| {
                        view.show_stage3_hint("回帖编辑器", cx);
                    }))
                    .child(
                        Icon::new(LucideIcon::Pencil)
                            .size(px(14.))
                            .text_color(palette.text_secondary),
                    )
                    .child(
                        div()
                            .text_size(px(13.))
                            .text_color(palette.text_secondary)
                            .truncate()
                            .child("写下你的回复…"),
                    ),
            )
            // 4. 极简文字动作
            .child(
                v_flex()
                    .gap_1()
                    .child(
                        h_flex()
                            .id("rail-action-top")
                            .px_2()
                            .py_1()
                            .rounded(px(8.))
                            .cursor_pointer()
                            .items_center()
                            .gap_2()
                            .text_size(px(13.))
                            .text_color(palette.text_secondary)
                            .hover(|s| s.bg(palette.surface1).text_color(palette.text_primary))
                            .on_click(cx.listener(|view, _, _, cx| {
                                view.scroll_detail_to_top(cx);
                            }))
                            .child(Icon::new(IconName::ArrowUp).size(px(14.)))
                            .child("回到顶部"),
                    )
                    .child(
                        h_flex()
                            .id("rail-action-refresh")
                            .px_2()
                            .py_1()
                            .rounded(px(8.))
                            .cursor_pointer()
                            .items_center()
                            .gap_2()
                            .text_size(px(13.))
                            .text_color(palette.text_secondary)
                            .hover(|s| s.bg(palette.surface1).text_color(palette.text_primary))
                            .on_click(cx.listener(|view, _, _, cx| {
                                view.refresh_current_topic(cx);
                            }))
                            .child(Icon::new(IconName::RefreshCw).size(px(14.)))
                            .child("刷新当前帖"),
                    ),
            )
            // 5. 底排快捷小图标行（书签 / 复制链接 / 浏览器打开 / 收起阅读轨）
            .child(
                h_flex()
                    .items_center()
                    .gap_1()
                    .child(Self::render_rail_bottom_icon(
                        "rail-bookmark-btn",
                        Icon::new(LucideIcon::Bookmark).size(px(15.)),
                        palette,
                        cx.listener(|view, _, _, cx| {
                            view.show_stage3_hint("话题书签", cx);
                        }),
                    ))
                    .child(Self::render_rail_bottom_icon(
                        "rail-copy-btn",
                        Icon::new(LucideIcon::Link2).size(px(15.)),
                        palette,
                        cx.listener(|view, _, _, cx| {
                            view.copy_current_topic_url(cx);
                        }),
                    ))
                    .child(Self::render_rail_bottom_icon(
                        "rail-browser-btn",
                        Icon::new(IconName::ExternalLink).size(px(15.)),
                        palette,
                        cx.listener(move |view, _, _, cx| {
                            if let Err(err) = open_external_url(&topic_web_url) {
                                view.show_error(
                                    format!("打开外部浏览器失败: {err:#}"),
                                    false,
                                    cx,
                                );
                            }
                        }),
                    ))
                    .child(Self::render_rail_bottom_icon(
                        "rail-collapse-btn",
                        Icon::new(IconName::PanelRightClose).size(px(15.)),
                        palette,
                        cx.listener(|view, _, _, cx| {
                            view.toggle_reading_rail(cx);
                        }),
                    )),
            )
    }

    fn render_rail_bottom_icon(
        id: &'static str,
        icon: Icon,
        palette: &ClaudePalette,
        on_click: impl Fn(&gpui_kit::ClickEvent, &mut gpui_kit::Window, &mut App) + 'static,
    ) -> impl IntoElement {
        div()
            .id(id)
            .p_1p5()
            .rounded(px(8.))
            .cursor_pointer()
            .flex()
            .items_center()
            .justify_center()
            .text_color(palette.text_muted)
            .hover(|s| s.bg(palette.surface1).text_color(palette.text_primary))
            .on_click(on_click)
            .child(icon)
    }

    /// 处理正文内超链接：站内 `/t/...` 切帖跳转，外部 URL 经协议校验交由默认浏览器。
    fn handle_post_link_click(raw_url: &str, weak_view: &WeakEntity<Self>, cx: &mut App) {
        if let Some((target_topic_id, target_post_number)) =
            extract_internal_topic_id(raw_url, SITE_ORIGIN)
        {
            let _ = weak_view.update(cx, |view, cx| {
                view.select_topic(target_topic_id, target_post_number, cx);
            });
            return;
        }

        let resolved = if raw_url.starts_with('/') {
            format!("{SITE_ORIGIN}{raw_url}")
        } else {
            raw_url.to_string()
        };

        if let Err(err) = open_external_url(&resolved) {
            let err_msg = format!("打开链接失败（{resolved}）: {err:#}");
            let _ = weak_view.update(cx, |view, cx| {
                view.show_error(err_msg, false, cx);
            });
        }
    }
}
