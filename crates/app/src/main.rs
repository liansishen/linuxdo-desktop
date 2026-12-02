//! Linux.do Desktop 主程序入口。

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod composer_autocomplete;
mod crypto_toolbox;
mod http_adapter;
mod theme;
mod views;
mod workspace;

use std::{cell::RefCell, sync::Arc};

use futures::channel::mpsc;
use gpui_kit::{
    App, AppContext as _, Bounds, Pixels, WindowBounds, WindowOptions, component::TitleBar, point,
    px, size,
};
use linuxdo_core::{
    deeplink::{is_discourse_auth_callback, start_deeplink_listener, try_forward_deeplink},
    local_state::{WindowLayoutState, WindowStateMode, load_local_state_for_site},
    paths::media_cache_dir,
    settings::{ThemeModePreference, load_settings},
};
use linuxdo_discourse::DiscourseClient;
use linuxdo_media::DiskMediaCache;

use crate::{
    http_adapter::DiscourseGpuiHttpClient,
    theme::{apply_appearance_settings, init_ui_fonts, is_window_appearance_dark},
    workspace::WorkspaceView,
};

fn bounds_visible_on_any_display(candidate: Bounds<Pixels>, cx: &App) -> bool {
    let min_visible = 64.0_f32;
    let c_left = f32::from(candidate.origin.x);
    let c_top = f32::from(candidate.origin.y);
    let c_right = c_left + f32::from(candidate.size.width);
    let c_bottom = c_top + f32::from(candidate.size.height);

    cx.displays().into_iter().any(|display| {
        let d = display.visible_bounds();
        let d_left = f32::from(d.origin.x);
        let d_top = f32::from(d.origin.y);
        let d_right = d_left + f32::from(d.size.width);
        let d_bottom = d_top + f32::from(d.size.height);

        let inter_w = c_right.min(d_right) - c_left.max(d_left);
        let inter_h = c_bottom.min(d_bottom) - c_top.max(d_top);
        inter_w >= min_visible && inter_h >= min_visible
    })
}

fn resolve_initial_window_bounds(layout: &WindowLayoutState, cx: &App) -> WindowBounds {
    let norm = layout.normalized();
    let restore_size = size(px(norm.window_width as f32), px(norm.window_height as f32));
    let restore_bounds = match (norm.window_x, norm.window_y) {
        (Some(x), Some(y)) => {
            let candidate = Bounds {
                origin: point(px(x as f32), px(y as f32)),
                size: restore_size,
            };
            if bounds_visible_on_any_display(candidate, cx) {
                candidate
            } else {
                Bounds::centered(None, restore_size, cx)
            }
        }
        _ => Bounds::centered(None, restore_size, cx),
    };

    match norm.window_mode {
        WindowStateMode::Windowed => WindowBounds::Windowed(restore_bounds),
        WindowStateMode::Maximized => WindowBounds::Maximized(restore_bounds),
        WindowStateMode::Fullscreen => WindowBounds::Fullscreen(restore_bounds),
    }
}

fn main() {
    linuxdo_core::logging::init();

    // 若由浏览器通过 `discourse://auth_redirect?...` 协议拉起：优先透传给运行中的主实例并静默退出。
    if let Some(callback_uri) = std::env::args()
        .skip(1)
        .find(|arg| is_discourse_auth_callback(arg))
    {
        if try_forward_deeplink(&callback_uri) {
            return;
        }
        tracing::warn!("未检测到运行中的主实例，无法自动接续本次深链授权回调");
    }

    let initial_settings = load_settings().unwrap_or_default().normalized();
    let initial_site = initial_settings.active_site;
    let initial_local_state = load_local_state_for_site(initial_site).unwrap_or_default();

    let tokio_rt = Arc::new(
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("linuxdo-net")
            .enable_all()
            .build()
            .expect("初始化 Tokio 后台网络运行时失败"),
    );

    let (deeplink_tx, deeplink_rx) = mpsc::unbounded::<String>();
    let _deeplink_guard = match start_deeplink_listener(move |uri| {
        let _ = deeplink_tx.unbounded_send(uri);
    }) {
        Ok(guard) => Some(guard),
        Err(err) => {
            tracing::warn!("启动本地深链监听服务失败（浏览器 OAuth 回调不可用）: {err:#}");
            None
        }
    };

    let discourse =
        DiscourseClient::new(initial_site.base_url()).expect("初始化 Discourse 客户端失败");
    let media_cache = Arc::new(DiskMediaCache::default_limits(media_cache_dir()));
    media_cache.set_max_disk_bytes(u64::from(initial_settings.media_cache_max_mb.clamp(50, 2048)) * 1024 * 1024);
    let http_adapter = Arc::new(DiscourseGpuiHttpClient::new(
        discourse.clone(),
        tokio_rt.clone(),
        media_cache.clone(),
    ));
    let rx_slot = RefCell::new(Some(deeplink_rx));

    gpui_kit::application()
        .with_assets(gpui_kit::assets::AllAssets)
        .with_http_client(http_adapter)
        .run(move |cx| {
            gpui_kit::init(cx);
            init_ui_fonts(cx);
            let initial_dark = match initial_settings.effective_theme_mode() {
                ThemeModePreference::System => is_window_appearance_dark(cx.window_appearance()),
                ThemeModePreference::Light => false,
                ThemeModePreference::Dark => true,
            };
            apply_appearance_settings(
                initial_settings.theme_skin,
                initial_settings.mojian_accent,
                initial_dark,
                initial_settings.pure_black_dark,
                initial_settings.font_preset,
                &initial_settings.custom_font_family,
                initial_settings.font_scale_percent,
                cx,
            );

            let mut options: WindowOptions = TitleBar::window_options();
            options.window_bounds = Some(resolve_initial_window_bounds(
                &initial_local_state.layout,
                cx,
            ));
            options.window_min_size = Some(size(px(960.), px(640.)));

            let initial_rx = rx_slot.borrow_mut().take();
            let cache_for_view = media_cache.clone();
            let settings_for_view = initial_settings.clone();
            let state_for_view = initial_local_state.clone();
            if let Err(err) = gpui_kit::open_window(options, cx, move |window, cx| {
                cx.new(|cx| {
                    WorkspaceView::new(
                        tokio_rt.clone(),
                        discourse.clone(),
                        cache_for_view,
                        settings_for_view,
                        state_for_view,
                        initial_rx,
                        window,
                        cx,
                    )
                })
            }) {
                tracing::error!("打开主窗口失败: {err:#}");
            }
        });
}
