//! Linux.do Desktop 主程序入口。

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod http_adapter;
mod theme;
mod views;
mod workspace;

use std::{cell::RefCell, sync::Arc};

use futures::channel::mpsc;
use gpui_kit::{
    AppContext as _, WindowBounds, WindowOptions, component::TitleBar, px, size,
};
use linuxdo_core::{
    deeplink::{is_discourse_auth_callback, start_deeplink_listener, try_forward_deeplink},
    paths::media_cache_dir,
};
use linuxdo_discourse::DiscourseClient;
use linuxdo_media::DiskMediaCache;

use crate::{
    http_adapter::DiscourseGpuiHttpClient,
    theme::{apply_claude_theme, init_ui_fonts},
    workspace::{SITE_ORIGIN, WorkspaceView},
};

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

    let discourse = DiscourseClient::new(SITE_ORIGIN).expect("初始化 Discourse 客户端失败");
    let media_cache = Arc::new(DiskMediaCache::default_limits(media_cache_dir()));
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
            apply_claude_theme(false, cx);

            let mut options: WindowOptions = TitleBar::window_options();
            options.window_bounds =
                Some(WindowBounds::centered(None, size(px(1440.), px(900.)), cx));
            options.window_min_size = Some(size(px(960.), px(640.)));

            let initial_rx = rx_slot.borrow_mut().take();
            let cache_for_view = media_cache.clone();
            if let Err(err) = gpui_kit::open_window(options, cx, move |window, cx| {
                cx.new(|cx| {
                    WorkspaceView::new(
                        tokio_rt.clone(),
                        discourse.clone(),
                        cache_for_view,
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
