//! 原生图片缩放灯箱与引用原楼预览弹窗（Stage 2）。

use gpui_kit::{
    AnyElement, Context, InteractiveElement as _, IntoElement, MouseButton, ObjectFit,
    ParentElement as _, StatefulInteractiveElement as _, Styled, StyledImage as _,
    assets::IconName as LucideIcon,
    component::{
        Disableable as _, Icon, IconName, Sizable as _, StyledExt as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        text::TextView,
        v_flex,
    },
    div, img, prelude::FluentBuilder as _, px, rgb, rgba,
};
use linuxdo_core::time::format_relative_cn;

use super::components::render_round_avatar;
use crate::{
    theme::ClaudePalette,
    workspace::{SITE_ORIGIN, WorkspaceView},
};

impl WorkspaceView {
    /// 渲染全屏原生图片缩放灯箱（50%~300% 缩放、多图切换、复制原图链接、默认浏览器打开）。
    pub(crate) fn render_lightbox_overlay(
        &self,
        palette: &ClaudePalette,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let lb = self.lightbox.as_ref()?;
        let total = lb.images.len();
        let current = lb.images.get(lb.current_index)?;
        let img_url = current.full_url.clone();
        let open_url = img_url.clone();
        let alt_label = if current.alt.trim().is_empty() {
            "帖子图片大图".to_string()
        } else {
            current.alt.clone()
        };
        let zoom = lb.zoom_percent;
        let can_step = total > 1;

        Some(
            div()
                .id("lightbox-backdrop")
                .absolute()
                .inset_0()
                .bg(rgba(0x0B0B0CE8))
                .flex()
                .flex_col()
                .on_scroll(|_, _, cx| cx.stop_propagation())
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|view, _, _, cx| {
                        view.close_lightbox(cx);
                    }),
                )
                // 顶部控制栏
                .child(
                    h_flex()
                        .id("lightbox-toolbar")
                        .w_full()
                        .h(px(52.))
                        .flex_shrink_0()
                        .px_4()
                        .items_center()
                        .justify_between()
                        .gap_3()
                        .bg(rgba(0x161618DD))
                        .border_b_1()
                        .border_color(rgba(0xFFFFFF18))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .child(
                            h_flex()
                                .items_center()
                                .gap_2p5()
                                .min_w_0()
                                .flex_1()
                                .child(
                                    div()
                                        .px_2()
                                        .py(px(2.))
                                        .rounded(px(6.))
                                        .bg(rgba(0xFFFFFF1F))
                                        .text_size(px(12.5))
                                        .font_semibold()
                                        .text_color(rgb(0xF5F5F5))
                                        .child(format!("{} / {total}", lb.current_index + 1)),
                                )
                                .child(
                                    div()
                                        .min_w_0()
                                        .flex_1()
                                        .truncate()
                                        .text_size(px(13.5))
                                        .text_color(rgb(0xD6D6D6))
                                        .child(alt_label),
                                ),
                        )
                        .child(
                            h_flex()
                                .items_center()
                                .gap_1()
                                .flex_shrink_0()
                                .child(
                                    Button::new("lightbox-zoom-out")
                                        .ghost()
                                        .small()
                                        .disabled(zoom <= 50)
                                        .icon(LucideIcon::ZoomOut)
                                        .tooltip("缩小图片")
                                        .on_click(cx.listener(|view, _, _, cx| {
                                            view.lightbox_zoom(-25, false, cx);
                                        })),
                                )
                                .child(
                                    div()
                                        .id("lightbox-zoom-label")
                                        .px_2()
                                        .py(px(2.))
                                        .rounded(px(6.))
                                        .cursor_pointer()
                                        .hover(|s| s.bg(rgba(0xFFFFFF1A)))
                                        .text_size(px(12.5))
                                        .text_color(rgb(0xEAEAEA))
                                        .on_click(cx.listener(|view, _, _, cx| {
                                            view.lightbox_zoom(0, true, cx);
                                        }))
                                        .child(format!("{zoom}%")),
                                )
                                .child(
                                    Button::new("lightbox-zoom-in")
                                        .ghost()
                                        .small()
                                        .disabled(zoom >= 300)
                                        .icon(LucideIcon::ZoomIn)
                                        .tooltip("放大图片")
                                        .on_click(cx.listener(|view, _, _, cx| {
                                            view.lightbox_zoom(25, false, cx);
                                        })),
                                )
                                .child(
                                    Button::new("lightbox-zoom-reset")
                                        .ghost()
                                        .small()
                                        .icon(LucideIcon::RotateCcw)
                                        .tooltip("重置缩放为 100%")
                                        .on_click(cx.listener(|view, _, _, cx| {
                                            view.lightbox_zoom(0, true, cx);
                                        })),
                                )
                                .child(
                                    Button::new("lightbox-copy-url")
                                        .ghost()
                                        .small()
                                        .icon(LucideIcon::Copy)
                                        .tooltip("复制图片链接")
                                        .on_click(cx.listener(|view, _, _, cx| {
                                            view.copy_lightbox_url(cx);
                                        })),
                                )
                                .child(
                                    Button::new("lightbox-open-browser")
                                        .ghost()
                                        .small()
                                        .icon(IconName::ExternalLink)
                                        .tooltip("在浏览器中打开原图")
                                        .on_click(cx.listener(move |view, _, _, cx| {
                                            view.open_external_link(
                                                &open_url,
                                                "图片预览 - Linux.do",
                                                cx,
                                            );
                                        })),
                                )
                                .child(
                                    Button::new("lightbox-close")
                                        .ghost()
                                        .small()
                                        .icon(IconName::Close)
                                        .tooltip("关闭大图预览 (Esc)")
                                        .on_click(cx.listener(|view, _, _, cx| {
                                            view.close_lightbox(cx);
                                        })),
                                ),
                        ),
                )
                // 中央图片视口（含左右切换按钮）
                .child(
                    div()
                        .relative()
                        .flex_1()
                        .min_h_0()
                        .w_full()
                        .flex()
                        .items_center()
                        .justify_center()
                        .p_4()
                        .child(if zoom == 100 {
                            div()
                                .id("lightbox-stage-fit")
                                .flex()
                                .items_center()
                                .justify_center()
                                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                .child(
                                    img(img_url)
                                        .max_w(px(1140.))
                                        .max_h(px(720.))
                                        .rounded(px(6.))
                                        .object_fit(ObjectFit::Contain),
                                )
                                .into_any_element()
                        } else {
                            let scale = f32::from(zoom) / 100.0;
                            let target_w = px(960.0 * scale);
                            let target_h = px(640.0 * scale);
                            div()
                                .id("lightbox-stage-zoomed")
                                .max_w_full()
                                .max_h_full()
                                .overflow_scroll()
                                .p_2()
                                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                .child(
                                    img(img_url)
                                        .w(target_w)
                                        .h(target_h)
                                        .rounded(px(6.))
                                        .object_fit(ObjectFit::Contain),
                                )
                                .into_any_element()
                        })
                        .when(can_step, |stage| {
                            stage
                                .child(
                                    div()
                                        .id("lightbox-prev-btn")
                                        .absolute()
                                        .left(px(18.))
                                        .w(px(40.))
                                        .h(px(40.))
                                        .rounded_full()
                                        .cursor_pointer()
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .bg(rgba(0x1E1E22CC))
                                        .border_1()
                                        .border_color(rgba(0xFFFFFF24))
                                        .hover(|s| s.bg(palette.accent))
                                        .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                            cx.stop_propagation();
                                        })
                                        .on_click(cx.listener(|view, _, _, cx| {
                                            view.lightbox_step(-1, cx);
                                        }))
                                        .child(
                                            Icon::new(LucideIcon::ChevronLeft)
                                                .size(px(20.))
                                                .text_color(rgb(0xFFFFFF)),
                                        ),
                                )
                                .child(
                                    div()
                                        .id("lightbox-next-btn")
                                        .absolute()
                                        .right(px(18.))
                                        .w(px(40.))
                                        .h(px(40.))
                                        .rounded_full()
                                        .cursor_pointer()
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .bg(rgba(0x1E1E22CC))
                                        .border_1()
                                        .border_color(rgba(0xFFFFFF24))
                                        .hover(|s| s.bg(palette.accent))
                                        .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                            cx.stop_propagation();
                                        })
                                        .on_click(cx.listener(|view, _, _, cx| {
                                            view.lightbox_step(1, cx);
                                        }))
                                        .child(
                                            Icon::new(LucideIcon::ChevronRight)
                                                .size(px(20.))
                                                .text_color(rgb(0xFFFFFF)),
                                        ),
                                )
                        }),
                )
                .into_any_element(),
        )
    }

    /// 渲染被回复目标楼层的轻量预览浮窗，支持一键直达跳转。
    pub(crate) fn render_quoted_post_preview_overlay(
        &self,
        palette: &ClaudePalette,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let preview = self.quoted_post_preview.as_ref()?;
        let post = &preview.post;
        let display_name = post
            .name
            .as_deref()
            .filter(|n| !n.trim().is_empty())
            .unwrap_or(&post.username);
        let post_no = post.post_number;
        let post_id_usize = post.id as usize;
        let weak_view = cx.weak_entity();

        Some(
            div()
                .id("quoted-preview-backdrop")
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
                        view.close_quoted_post_preview(cx);
                    }),
                )
                .child(
                    v_flex()
                        .id("quoted-preview-card")
                        .w(px(640.))
                        .max_w_full()
                        .max_h(px(520.))
                        .rounded(px(14.))
                        .bg(palette.surface1)
                        .border_1()
                        .border_color(palette.border_strong)
                        .overflow_hidden()
                        .on_scroll(|_, _, cx| cx.stop_propagation())
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        // 弹窗头部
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
                                    h_flex()
                                        .items_center()
                                        .gap_2p5()
                                        .min_w_0()
                                        .child(render_round_avatar(
                                            post.avatar_url.as_deref(),
                                            display_name,
                                            px(34.),
                                            palette,
                                            None,
                                            false,
                                        ))
                                        .child(
                                            v_flex()
                                                .min_w_0()
                                                .gap(px(1.))
                                                .child(
                                                    h_flex()
                                                        .items_center()
                                                        .gap_1p5()
                                                        .child(
                                                            div()
                                                                .text_size(px(14.5))
                                                                .font_semibold()
                                                                .text_color(palette.text_primary)
                                                                .child(display_name.to_string()),
                                                        )
                                                        .child(
                                                            div()
                                                                .px_1p5()
                                                                .py(px(1.))
                                                                .rounded(px(4.))
                                                                .bg(palette.accent_soft)
                                                                .text_size(px(11.5))
                                                                .text_color(palette.accent)
                                                                .child(format!("#{post_no}")),
                                                        ),
                                                )
                                                .child(
                                                    div()
                                                        .text_size(px(12.))
                                                        .text_color(palette.text_muted)
                                                        .child(format!(
                                                            "@{} · {}",
                                                            post.username,
                                                            format_relative_cn(&post.created_at)
                                                        )),
                                                ),
                                        ),
                                )
                                .child(
                                    Button::new("quoted-preview-close")
                                        .ghost()
                                        .small()
                                        .icon(IconName::Close)
                                        .tooltip("关闭引用楼层预览")
                                        .on_click(cx.listener(|view, _, _, cx| {
                                            view.close_quoted_post_preview(cx);
                                        })),
                                ),
                        )
                        // 可滚正文区
                        .child(
                            div()
                                .relative()
                                .flex_1()
                                .min_h_0()
                                .w_full()
                                .overflow_hidden()
                                .child(
                                    div()
                                        .id("quoted-preview-body-scroll")
                                        .max_h(px(360.))
                                        .overflow_y_scroll()
                                        .p_4()
                                        .child(
                                            TextView::html(
                                                ("quoted-post-preview", post_id_usize),
                                                preview.clean_html.clone(),
                                            )
                                            .w_full()
                                            .text_size(px(14.5))
                                            .line_height(px(24.))
                                            .selectable(true)
                                            .on_link_click({
                                                let weak_view = weak_view.clone();
                                                move |url, _event, _window, cx| {
                                                    Self::handle_post_link_click(
                                                        url.as_ref(),
                                                        &weak_view,
                                                        cx,
                                                    );
                                                }
                                            }),
                                        ),
                                ),
                        )
                        // 底部操作栏
                        .child(
                            h_flex()
                                .px_4()
                                .py_2p5()
                                .items_center()
                                .justify_end()
                                .gap_2()
                                .border_t_1()
                                .border_color(palette.border)
                                .child(
                                    Button::new("quoted-preview-dismiss")
                                        .ghost()
                                        .small()
                                        .label("关闭")
                                        .on_click(cx.listener(|view, _, _, cx| {
                                            view.close_quoted_post_preview(cx);
                                        })),
                                )
                                .child(
                                    Button::new("quoted-preview-jump")
                                        .primary()
                                        .small()
                                        .icon(IconName::ArrowDown)
                                        .label(format!("跳至 #{post_no} 楼"))
                                        .on_click(cx.listener(move |view, _, _, cx| {
                                            view.close_quoted_post_preview(cx);
                                            view.jump_to_post_number(post_no, cx);
                                        })),
                                ),
                        ),
                )
                .into_any_element(),
        )
    }

    #[allow(dead_code)]
    pub(crate) fn site_origin() -> &'static str {
        SITE_ORIGIN
    }
}
