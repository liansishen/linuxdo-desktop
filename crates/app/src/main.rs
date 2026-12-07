//! Linux.do Desktop 主程序入口。

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod composer_autocomplete;
mod composer_helpers;
mod crypto_toolbox;
mod eco_authority;
mod http_adapter;
mod image_cache;
mod lightbox_gate;
mod rail_registry;
mod theme;
mod views;
mod workspace;

use std::{cell::RefCell, sync::Arc, time::Duration};

use gpui_kit::{
    App, AppContext as _, Bounds, Pixels, WindowBounds, WindowOptions, component::TitleBar, point,
    px, size,
};
use linuxdo_core::{
    deeplink::{
        DeepLinkForwardOutcome, PrimaryInstanceGuard, is_supported_deeplink,
        register_hkcu_protocol, try_acquire_primary_with_ui_gate,
        try_acquire_primary_with_ui_gate_retry, try_forward_deeplink_outcome,
    },
    local_state::{WindowLayoutState, WindowStateMode, load_local_state_for_site},
    notifications::init_process_app_user_model_id,
    paths::{media_cache_dir, stable_user_storage_root},
    settings::{ThemeModePreference, load_settings},
    storage_lease::{StorageWriteMode, WriterCapability},
};
use linuxdo_auth_webview::WebviewStaRegistry;
use linuxdo_discourse::DiscourseClient;
use linuxdo_media::DiskMediaCache;

use crate::{
    eco_authority::EcoAuthorityHub,
    http_adapter::DiscourseGpuiHttpClient,
    theme::{apply_appearance_settings, init_ui_fonts, is_window_appearance_dark},
    workspace::{DeeplinkInbox, WorkspaceView},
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

enum InstanceStartupDecision<P> {
    Primary {
        primary: Option<P>,
        pending_deeplinks: Vec<String>,
    },
    ExitForwarded,
}

fn acquire_or_forward_deeplinks<P, E, FA, FR, FF>(
    cli_deeplinks: &[String],
    mut try_acquire_primary: FA,
    mut try_acquire_retry: FR,
    mut try_forward: FF,
) -> InstanceStartupDecision<P>
where
    E: std::fmt::Display,
    FA: FnMut() -> Result<Option<P>, E>,
    FR: FnMut() -> Result<Option<P>, E>,
    FF: FnMut(&str) -> DeepLinkForwardOutcome,
{
    match try_acquire_primary() {
        Ok(Some(primary)) => InstanceStartupDecision::Primary {
            primary: Some(primary),
            pending_deeplinks: cli_deeplinks.to_vec(),
        },
        Err(err) => {
            tracing::warn!(
                "获取主实例或启动深链监听服务失败（已自动释放单实例锁，IPC 不可用）: {err}"
            );
            InstanceStartupDecision::Primary {
                primary: None,
                pending_deeplinks: cli_deeplinks.to_vec(),
            }
        }
        Ok(None) => {
            if cli_deeplinks.is_empty() {
                tracing::info!("检测到主实例已在运行，退出重复启动进程");
                return InstanceStartupDecision::ExitForwarded;
            }
            for (idx, uri) in cli_deeplinks.iter().enumerate() {
                match try_forward(uri) {
                    DeepLinkForwardOutcome::Enqueued { .. } => {}
                    DeepLinkForwardOutcome::ExplicitRejected { reason } => {
                        tracing::warn!("主实例明确拒绝深链请求（{reason}）");
                    }
                    DeepLinkForwardOutcome::OutcomeUncertain { request_id, reason } => {
                        tracing::warn!(
                            "深链转发结果未知（request_id={request_id}，{reason}），已跳过当前条目且绝不重发或抢锁，继续处理后续深链"
                        );
                    }
                    DeepLinkForwardOutcome::Unreachable { reason }
                    | DeepLinkForwardOutcome::ShuttingDown { reason, .. } => {
                        tracing::info!("主实例不可达或正在关窗停机（{reason}），尝试重抢单实例锁接管剩余深链");
                        match try_acquire_retry() {
                            Ok(Some(primary)) => {
                                return InstanceStartupDecision::Primary {
                                    primary: Some(primary),
                                    pending_deeplinks: cli_deeplinks[idx..].to_vec(),
                                };
                            }
                            Ok(None) => {
                                // 若恰好另一实例完成接管，只对当前条再补一次安全投递检查；仍不阻塞其余未尝试后缀。
                                match try_forward(uri) {
                                    DeepLinkForwardOutcome::Enqueued { .. } => {}
                                    DeepLinkForwardOutcome::OutcomeUncertain {
                                        request_id,
                                        reason,
                                    } => {
                                        tracing::warn!(
                                            "接管竞争后深链转发结果未知（request_id={request_id}，{reason}），跳过当前条目并继续处理后续深链"
                                        );
                                    }
                                    DeepLinkForwardOutcome::ExplicitRejected { reason } => {
                                        tracing::warn!("接管竞争后主实例拒绝深链请求（{reason}）");
                                    }
                                    DeepLinkForwardOutcome::Unreachable { reason }
                                    | DeepLinkForwardOutcome::ShuttingDown { reason, .. } => {
                                        tracing::warn!(
                                            "接管竞争后主实例仍不可达或停机（{reason}），停止重抢当前条目并继续检查剩余深链"
                                        );
                                    }
                                }
                            }
                            Err(err) => {
                                tracing::warn!(
                                    "副进程接管主实例监听失败（已释放单实例锁）: {err}"
                                );
                                return InstanceStartupDecision::Primary {
                                    primary: None,
                                    pending_deeplinks: cli_deeplinks[idx..].to_vec(),
                                };
                            }
                        }
                    }
                }
            }
            InstanceStartupDecision::ExitForwarded
        }
    }
}

fn main() {
    let boot_log_level = load_settings().map(|s| s.log_level).unwrap_or_default();
    linuxdo_core::logging::init_with_level(boot_log_level);
    if let Err(err) = init_process_app_user_model_id() {
        tracing::warn!("初始化进程 AppUserModelID 失败: {err:#}");
    }

    // 扫描全部命令行参数中受支持的深链（覆盖 discourse:// 与 linuxdo-desktop://）。
    let cli_deeplinks: Vec<String> = std::env::args()
        .skip(1)
        .filter(|arg| is_supported_deeplink(arg))
        .collect();

    let (deeplink_inbox, deeplink_wake_rx) = DeeplinkInbox::new();
    let listener_inbox = Arc::clone(&deeplink_inbox);
    let (primary_guard, pending_deeplinks) = match acquire_or_forward_deeplinks(
        &cli_deeplinks,
        || {
            let inbox = Arc::clone(&listener_inbox);
            try_acquire_primary_with_ui_gate(move |uri| inbox.push(uri))
        },
        || {
            let inbox = Arc::clone(&listener_inbox);
            try_acquire_primary_with_ui_gate_retry(Duration::from_millis(1200), move |uri| {
                inbox.push(uri)
            })
        },
        try_forward_deeplink_outcome,
    ) {
        InstanceStartupDecision::Primary {
            primary,
            pending_deeplinks,
        } => (primary.map(Arc::new), pending_deeplinks),
        InstanceStartupDecision::ExitForwarded => return,
    };
    let primary_guard_holder: Arc<std::sync::Mutex<Option<Arc<PrimaryInstanceGuard>>>> =
        Arc::new(std::sync::Mutex::new(primary_guard));
    let run_guard_holder = Arc::clone(&primary_guard_holder);

    let storage_write_mode = match stable_user_storage_root() {
        Ok(root) => match WriterCapability::try_acquire(&root, Duration::from_millis(1200)) {
            Ok(Some(cap)) => StorageWriteMode::ExclusiveWriter(cap),
            Ok(None) => StorageWriteMode::ReadOnlyDegraded {
                reason: "检测到同用户另一实例或登录会话正在持有用户存储写者租约，当前以只读降级模式运行"
                    .to_string(),
            },
            Err(err) => StorageWriteMode::ReadOnlyDegraded {
                reason: format!("获取用户存储写者租约失败，进入只读降级模式: {err}"),
            },
        },
        Err(err) => StorageWriteMode::ReadOnlyDegraded {
            reason: format!("无法解析稳定用户存储根目录，进入只读降级模式: {err}"),
        },
    };
    if let StorageWriteMode::ReadOnlyDegraded { reason } = &storage_write_mode {
        tracing::warn!(reason = %reason, "共享存储写者租约未就绪，已物理禁用共享写操作");
    }

    let initial_settings = load_settings().unwrap_or_default().normalized();
    if initial_settings.log_level != boot_log_level {
        let _ = linuxdo_core::logging::apply_log_level(initial_settings.log_level);
    }
    let initial_site = initial_settings.active_site;
    let initial_local_state_res =
        load_local_state_for_site(initial_site).map_err(|err| format!("{err:#}"));

    let tokio_rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .thread_name("linuxdo-net")
        .enable_all()
        .build()
        .expect("初始化 Tokio 后台网络运行时失败");
    let tokio_handle = tokio_rt.handle().clone();
    // 安装协调锁可能在等待，不占用主窗口和 IPC 的就绪预算。
    if let Ok(exe_path) = std::env::current_exe()
        && let Err(err) = std::thread::Builder::new()
            .name("linuxdo-protocol-registration".into())
            .spawn(move || {
                if let Err(err) = register_hkcu_protocol(&exe_path) {
                    tracing::warn!("注册 HKCU URL 协议失败: {err:#}");
                }
            })
    {
        tracing::warn!("无法启动协议注册任务: {err:#}");
    }

    for uri in pending_deeplinks {
        let _ = deeplink_inbox.push(uri);
    }

    let discourse =
        DiscourseClient::new(initial_site.base_url()).expect("初始化 Discourse 客户端失败");
    let (doh_ca_dir_path, doh_select_path) = match &storage_write_mode {
        StorageWriteMode::ExclusiveWriter(cap) => (
            Some(linuxdo_core::paths::doh_ca_dir_in(cap.root())),
            Some(linuxdo_core::paths::doh_select_state_path_in(cap.root())),
        ),
        StorageWriteMode::ReadOnlyDegraded { .. } => (
            Some(linuxdo_core::paths::doh_ca_dir()),
            Some(linuxdo_core::paths::doh_select_state_path()),
        ),
    };
    let doh_manager = linuxdo_doh_gateway::DohRuntimeManager::new(
        &initial_settings.doh,
        &storage_write_mode,
        doh_ca_dir_path,
        doh_select_path,
    )
    .expect("初始化 DoH 运行时协调器失败");
    let doh_boot_status = tokio_rt.block_on(doh_manager.apply_settings(
        &initial_settings.doh,
        initial_settings.active_proxy_url().is_some(),
    ));
    tracing::info!(
        state = %doh_boot_status.active_state.label(),
        "DoH / ECH 网络传输初始化完成"
    );
    let _ = discourse.set_transport_config(crate::workspace::build_transport_config(
        &initial_settings,
        &doh_manager,
    ));
    let initial_media_max_disk_bytes =
        u64::from(initial_settings.media_cache_max_mb.clamp(50, 2048)) * 1024 * 1024;
    let media_cache = Arc::new(DiskMediaCache::from_write_mode(
        media_cache_dir(),
        linuxdo_media::DEFAULT_MEM_CACHE_BYTES,
        initial_media_max_disk_bytes,
        &storage_write_mode,
    ));
    let http_adapter = Arc::new(DiscourseGpuiHttpClient::new(
        discourse.clone(),
        tokio_handle.clone(),
        media_cache.clone(),
    ));
    let webview_registry = WebviewStaRegistry::new();
    let eco_authority = EcoAuthorityHub::new(initial_site);
    let write_mode_for_view = storage_write_mode.clone();
    let registry_for_view = Arc::clone(&webview_registry);
    let eco_authority_for_view = Arc::clone(&eco_authority);
    let doh_manager_for_view = Arc::clone(&doh_manager);
    let webview_registry_shutdown = Arc::clone(&webview_registry);
    let eco_authority_shutdown = Arc::clone(&eco_authority);
    let doh_manager_shutdown = Arc::clone(&doh_manager);
    let rx_slot = RefCell::new(Some(deeplink_wake_rx));
    let shutdown_handoff: crate::workspace::ShutdownHandoffHandle =
        Arc::new(std::sync::Mutex::new(None));
    let handoff_for_view = Arc::clone(&shutdown_handoff);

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

            let initial_layout = initial_local_state_res
                .as_ref()
                .map(|s| s.layout.clone())
                .unwrap_or_default();
            let mut options: WindowOptions = TitleBar::window_options();
            options.window_bounds = Some(resolve_initial_window_bounds(&initial_layout, cx));
            options.window_min_size = Some(size(px(960.), px(640.)));

            let initial_rx = rx_slot.borrow_mut().take();
            let current_guard = run_guard_holder
                .lock()
                .ok()
                .and_then(|slot| slot.as_ref().cloned());
            let guard_for_view = current_guard.clone();
            let inbox_for_view = Arc::clone(&deeplink_inbox);
            let cache_for_view = media_cache.clone();
            let settings_for_view = initial_settings.clone();
            let state_for_view = initial_local_state_res.clone();
            let shutdown_handoff_for_view = Arc::clone(&handoff_for_view);
            match gpui_kit::open_window(options, cx, move |window, cx| {
                cx.new(|cx| {
                    WorkspaceView::new(
                        tokio_handle.clone(),
                        discourse.clone(),
                        cache_for_view,
                        settings_for_view,
                        state_for_view,
                        inbox_for_view,
                        initial_rx,
                        guard_for_view,
                        shutdown_handoff_for_view,
                        write_mode_for_view,
                        registry_for_view,
                        eco_authority_for_view,
                        doh_manager_for_view,
                        window,
                        cx,
                    )
                })
            }) {
                Ok(_window_handle) => {
                    // 主窗口与消费泵均已成功挂载，正式开放 UI 就绪闸门接收新深链
                    if let Some(guard) = &current_guard {
                        guard.mark_ui_ready();
                    }
                }
                Err(err) => {
                    tracing::error!("打开主窗口失败: {err:#}");
                    if let Some(guard) = current_guard {
                        guard.begin_shutdown();
                    }
                    let _ = deeplink_inbox.close_and_drain();
                    if let Ok(mut slot) = run_guard_holder.lock() {
                        *slot = None;
                    }
                    cx.quit();
                }
            }
        });
    let handoff_saved = match crate::workspace::flush_shutdown_deeplinks_before_lock_release(&shutdown_handoff) {
        Ok(()) => true,
        Err(err) => {
            tracing::error!("退出前无法持久化未展示的深链: {err:#}");
            false
        }
    };
    doh_manager_shutdown.shutdown();
    crate::workspace::execute_shutdown_handoff(
        tokio_rt.handle(),
        &shutdown_handoff,
        &storage_write_mode,
        &webview_registry_shutdown,
        &eco_authority_shutdown,
        || {
            if handoff_saved && let Ok(mut slot) = primary_guard_holder.lock() {
                *slot = None;
            }
        },
    );
    drop(storage_write_mode);
    tokio_rt.shutdown_timeout(Duration::from_millis(800));
}

#[cfg(test)]
mod tests {
    use linuxdo_core::deeplink::DeepLinkForwardOutcome;

    use super::{InstanceStartupDecision, acquire_or_forward_deeplinks};

    #[test]
    fn secondary_process_handles_enqueued_uncertain_and_unreachable_takeover() {
        let uris = vec![
            "linuxdo-desktop://open?site=linuxdo&topic_id=10".to_string(),
            "linuxdo-desktop://open?site=linuxdo&topic_id=20".to_string(),
            "linuxdo-desktop://open?site=linuxdo&topic_id=30".to_string(),
        ];

        // 1. 第一条已入队、第二条 Unreachable（主实例刚退出）：仅重抢锁接管未完成后缀 [20, 30]
        let mut forward_calls = 0usize;
        let mut retry_calls = 0usize;
        let decision = acquire_or_forward_deeplinks(
            &uris,
            || Ok::<Option<&'static str>, String>(None),
            || {
                retry_calls += 1;
                Ok(Some("taken_over"))
            },
            |_| {
                forward_calls += 1;
                if forward_calls == 1 {
                    DeepLinkForwardOutcome::Enqueued {
                        instance_id: "old".into(),
                        pid: Some(1),
                        request_id: "r1".into(),
                    }
                } else {
                    DeepLinkForwardOutcome::Unreachable {
                        reason: "connection refused".into(),
                    }
                }
            },
        );
        assert_eq!(retry_calls, 1);
        match decision {
            InstanceStartupDecision::Primary {
                primary,
                pending_deeplinks,
            } => {
                assert_eq!(primary, Some("taken_over"));
                assert_eq!(pending_deeplinks, vec![uris[1].clone(), uris[2].clone()]);
            }
            InstanceStartupDecision::ExitForwarded => panic!("expected takeover"),
        }

        // 2. 第一条 OutcomeUncertain：严禁重发或为第一条抢锁，必须继续尝试后续后缀（第二条 Enqueued、第三条 ShuttingDown 接管仅剩 [30]）
        let mut seen_uris = Vec::new();
        let mut uncertain_retries = 0usize;
        let decision2 = acquire_or_forward_deeplinks(
            &uris,
            || Ok::<Option<&'static str>, String>(None),
            || {
                uncertain_retries += 1;
                Ok(Some("takeover_after_shutting_down"))
            },
            |uri| {
                seen_uris.push(uri.to_string());
                if seen_uris.len() == 1 {
                    DeepLinkForwardOutcome::OutcomeUncertain {
                        request_id: "req-unc".into(),
                        reason: "timeout after write".into(),
                    }
                } else if seen_uris.len() == 2 {
                    DeepLinkForwardOutcome::Enqueued {
                        instance_id: "old".into(),
                        pid: Some(1),
                        request_id: "r2".into(),
                    }
                } else {
                    DeepLinkForwardOutcome::ShuttingDown {
                        instance_id: "old".into(),
                        request_id: "r3".into(),
                        reason: "main window closing".into(),
                    }
                }
            },
        );
        assert_eq!(seen_uris, uris);
        assert_eq!(uncertain_retries, 1);
        match decision2 {
            InstanceStartupDecision::Primary {
                primary,
                pending_deeplinks,
            } => {
                assert_eq!(primary, Some("takeover_after_shutting_down"));
                assert_eq!(pending_deeplinks, vec![uris[2].clone()]);
            }
            InstanceStartupDecision::ExitForwarded => panic!("expected suffix takeover"),
        }

        // 2b. 单条 OutcomeUncertain：既不重发也不重抢锁，正常退出副进程
        let mut single_uncertain_retries = 0usize;
        let decision2b = acquire_or_forward_deeplinks(
            &uris[..1],
            || Ok::<Option<&'static str>, String>(None),
            || {
                single_uncertain_retries += 1;
                Ok(Some("must_not_take_over"))
            },
            |_| DeepLinkForwardOutcome::OutcomeUncertain {
                request_id: "req-single".into(),
                reason: "timeout after write".into(),
            },
        );
        assert_eq!(single_uncertain_retries, 0);
        assert!(matches!(decision2b, InstanceStartupDecision::ExitForwarded));

        // 3. 监听绑定失败时：已释放锁且保留 CLI 深链降级继续启动，不冒充可转发主实例
        let decision3 = acquire_or_forward_deeplinks(
            &uris[..1],
            || Err::<Option<&'static str>, _>("bind failed"),
            || Ok(None),
            |_| unreachable!("should not forward when primary acquire errored"),
        );
        match decision3 {
            InstanceStartupDecision::Primary {
                primary,
                pending_deeplinks,
            } => {
                assert!(primary.is_none());
                assert_eq!(pending_deeplinks, vec![uris[0].clone()]);
            }
            InstanceStartupDecision::ExitForwarded => panic!("expected degraded startup"),
        }

        // 4. 收到 ExplicitRejected（含 UI 就绪闸门超时拒绝）时既不重发也不误抢主实例锁
        let mut rejected_retries = 0usize;
        let decision4 = acquire_or_forward_deeplinks(
            &uris[..1],
            || Ok::<Option<&'static str>, String>(None),
            || {
                rejected_retries += 1;
                Ok(Some("must_not_take_over"))
            },
            |_| DeepLinkForwardOutcome::ExplicitRejected {
                reason: "server_not_ready".into(),
            },
        );
        assert_eq!(rejected_retries, 0);
        assert!(matches!(decision4, InstanceStartupDecision::ExitForwarded));
    }

    #[test]
    fn owned_runtime_shutdown_timeout_is_bounded_with_live_handle_and_blocked_task() {
        use std::{
            sync::{Arc, Condvar, Mutex},
            time::{Duration, Instant},
        };

        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let live_handle = rt.handle().clone();

        let entered = Arc::new((Mutex::new(false), Condvar::new()));
        let release = Arc::new((Mutex::new(false), Condvar::new()));
        let entered_bg = Arc::clone(&entered);
        let release_bg = Arc::clone(&release);

        // 在后台 blocking 池中故意挂起一个非 WebView 阻塞任务
        live_handle.spawn_blocking(move || {
            {
                let mut g = entered_bg.0.lock().unwrap();
                *g = true;
                entered_bg.1.notify_all();
            }
            let mut g = release_bg.0.lock().unwrap();
            let deadline = Instant::now() + Duration::from_secs(30);
            while !*g {
                let rem = deadline.saturating_duration_since(Instant::now());
                if rem.is_zero() {
                    break;
                }
                let (next, _) = release_bg.1.wait_timeout(g, rem).unwrap();
                g = next;
            }
        });

        {
            let mut g = entered.0.lock().unwrap();
            while !*g {
                g = entered.1.wait(g).unwrap();
            }
        }

        // 即便存在活跃 Handle 与长耗时非 WebView 阻塞任务，main 独占 Runtime 的 shutdown_timeout 也必须在预算附近有界返回
        let started = Instant::now();
        rt.shutdown_timeout(Duration::from_millis(200));
        let elapsed = started.elapsed();

        assert!(
            elapsed < Duration::from_millis(1200),
            "shutdown_timeout 必须有界返回，实际耗时={elapsed:?}"
        );

        // 释放后台阻塞线程以便测试进程整洁清理
        {
            let mut g = release.0.lock().unwrap();
            *g = true;
            release.1.notify_all();
        }
        let _ = live_handle;
    }
}
