//! 原生图片缩放灯箱与引用原楼预览弹窗（Stage 2）。

use gpui_kit::{
    AnyElement, Context, ImageSource, InteractiveElement as _, IntoElement, MouseButton,
    MouseDownEvent, MouseMoveEvent, ObjectFit, ParentElement as _, ScrollEvent,
    StatefulInteractiveElement as _, Styled, StyledImage as _,
    assets::IconName as LucideIcon,
    component::{
        Disableable as _, Icon, IconName, Sizable as _, StyledExt as _,
        button::{Button, ButtonVariants as _},
        h_flex, v_flex,
    },
    div, img, prelude::FluentBuilder as _, px, rgb, rgba,
};
use linuxdo_core::time::format_relative_cn;

use super::components::render_round_avatar;
use crate::{
    theme::ClaudePalette,
    workspace::WorkspaceView,
};

impl WorkspaceView {
    /// 渲染全屏原生图片缩放灯箱（50%~400% 滚轮/按钮缩放、拖拽平移、旋转、位图复制、另存为与多图缩略图栏）。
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
        let pan_x = lb.pan_x;
        let pan_y = lb.pan_y;
        let busy = lb.image_action_busy;
        let dragging = lb.dragging;
        let rotated_arc = lb
            .rotated_image
            .as_ref()
            .filter(|(idx, deg, _)| *idx == lb.current_index && *deg == lb.rotation_deg)
            .map(|(_, _, img_arc)| img_arc.clone());
        let can_step = total > 1;
        let thumbs = lb.images.clone();
        let current_idx = lb.current_index;

        Some(
            div()
                .id("lightbox-backdrop")
                .occlude()
                .absolute()
                .inset_0()
                .bg(rgba(0x0B0B0CE8))
                .flex()
                .flex_col()
                .on_scroll(cx.listener(|view, ev: &ScrollEvent, _, cx| {
                    cx.stop_propagation();
                    let dy = f32::from(ev.delta.pixel_delta(px(20.)).y);
                    if dy > 0.0 {
                        view.lightbox_zoom(15, false, cx);
                    } else if dy < 0.0 {
                        view.lightbox_zoom(-15, false, cx);
                    }
                }))
                .when(dragging, |el| {
                    el.on_mouse_move(cx.listener(|view, ev: &MouseMoveEvent, _, cx| {
                        if ev.pressed_button != Some(MouseButton::Left) {
                            view.end_lightbox_drag(cx);
                            return;
                        }
                        view.update_lightbox_drag(ev.position, cx);
                    }))
                    .on_mouse_up(
                        MouseButton::Left,
                        cx.listener(|view, _, _, cx| {
                            view.end_lightbox_drag(cx);
                        }),
                    )
                })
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
                                        .tooltip("缩小图片 (-)")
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
                                        .disabled(zoom >= 400)
                                        .icon(LucideIcon::ZoomIn)
                                        .tooltip("放大图片 (+)")
                                        .on_click(cx.listener(|view, _, _, cx| {
                                            view.lightbox_zoom(25, false, cx);
                                        })),
                                )
                                .child(
                                    Button::new("lightbox-zoom-reset")
                                        .ghost()
                                        .small()
                                        .label("1:1")
                                        .tooltip("重置缩放与平移 (0)")
                                        .on_click(cx.listener(|view, _, _, cx| {
                                            view.lightbox_zoom(0, true, cx);
                                        })),
                                )
                                .child(
                                    Button::new("lightbox-rotate-left")
                                        .ghost()
                                        .small()
                                        .disabled(busy)
                                        .icon(LucideIcon::RotateCcw)
                                        .tooltip("逆时针旋转 90°")
                                        .on_click(cx.listener(|view, _, _, cx| {
                                            view.rotate_lightbox(-90, cx);
                                        })),
                                )
                                .child(
                                    Button::new("lightbox-rotate-right")
                                        .ghost()
                                        .small()
                                        .disabled(busy)
                                        .icon(LucideIcon::RotateCw)
                                        .tooltip("顺时针旋转 90° (R)")
                                        .on_click(cx.listener(|view, _, _, cx| {
                                            view.rotate_lightbox(90, cx);
                                        })),
                                )
                                .child(
                                    Button::new("lightbox-copy-image")
                                        .ghost()
                                        .small()
                                        .disabled(busy)
                                        .icon(LucideIcon::Image)
                                        .tooltip("复制图片位图到剪贴板")
                                        .on_click(cx.listener(|view, _, _, cx| {
                                            view.copy_lightbox_image(cx);
                                        })),
                                )
                                .child(
                                    Button::new("lightbox-save-image")
                                        .ghost()
                                        .small()
                                        .disabled(busy)
                                        .icon(LucideIcon::Download)
                                        .tooltip("另存图片到本地...")
                                        .on_click(cx.listener(|view, _, _, cx| {
                                            view.save_lightbox_image(cx);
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
                                            let site_name = view.active_site_name().to_string();
                                            view.open_external_link(
                                                &open_url,
                                                format!("图片预览 - {site_name}"),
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
                // 中央图片视口（支持滚轮缩放、左键拖拽平移、旋转显示及左右切换）
                .child(
                    div()
                        .relative()
                        .flex_1()
                        .min_h_0()
                        .w_full()
                        .overflow_hidden()
                        .flex()
                        .items_center()
                        .justify_center()
                        .p_4()
                        .child({
                            let rendered_img = match rotated_arc {
                                Some(arc) => img(ImageSource::Render(arc)),
                                None => img(img_url),
                            };
                            let styled_img = if zoom == 100 {
                                rendered_img
                                    .max_w(px(1140.))
                                    .max_h(px(if can_step { 650. } else { 720. }))
                                    .rounded(px(6.))
                                    .object_fit(ObjectFit::Contain)
                            } else {
                                let scale = f32::from(zoom) / 100.0;
                                rendered_img
                                    .w(px(960.0 * scale))
                                    .h(px(620.0 * scale))
                                    .rounded(px(6.))
                                    .object_fit(ObjectFit::Contain)
                            };
                            div()
                                .id("lightbox-stage-drag")
                                .relative()
                                .left(px(pan_x))
                                .top(px(pan_y))
                                .cursor_grab()
                                .flex()
                                .items_center()
                                .justify_center()
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|view, ev: &MouseDownEvent, _, cx| {
                                        cx.stop_propagation();
                                        view.begin_lightbox_drag(ev.position, cx);
                                    }),
                                )
                                .child(styled_img)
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
                // 多图底部缩略图导航条
                .when(can_step, |root| {
                    root.child(
                        h_flex()
                            .id("lightbox-thumb-strip")
                            .w_full()
                            .h(px(68.))
                            .flex_shrink_0()
                            .px_4()
                            .items_center()
                            .justify_center()
                            .gap_2()
                            .bg(rgba(0x161618DD))
                            .border_t_1()
                            .border_color(rgba(0xFFFFFF18))
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .children(thumbs.into_iter().enumerate().map(|(idx, thumb)| {
                                let is_cur = idx == current_idx;
                                div()
                                    .id(("lightbox-thumb", idx))
                                    .w(px(48.))
                                    .h(px(48.))
                                    .flex_shrink_0()
                                    .rounded(px(6.))
                                    .overflow_hidden()
                                    .cursor_pointer()
                                    .bg(rgba(0x2A2A2ECC))
                                    .border_2()
                                    .border_color(if is_cur {
                                        palette.accent
                                    } else {
                                        rgba(0xFFFFFF24).into()
                                    })
                                    .opacity(if is_cur { 1.0 } else { 0.65 })
                                    .hover(|s| s.opacity(1.0))
                                    .on_click(cx.listener(move |view, _, _, cx| {
                                        view.lightbox_select_index(idx, cx);
                                    }))
                                    .child(
                                        img(thumb.src)
                                            .size_full()
                                            .object_fit(ObjectFit::Cover),
                                    )
                            })),
                    )
                })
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
        let weak_view = cx.weak_entity();

        Some(
            div()
                .id("quoted-preview-backdrop")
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
                                        .child(self.render_post_content_blocks(
                                            "quoted-preview-block",
                                            post,
                                            &preview.content_blocks,
                                            &preview.images,
                                            preview.topic_id,
                                            14.5,
                                            self.app_settings.display_pangu_spacing,
                                            palette,
                                            &weak_view,
                                        )),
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
}
