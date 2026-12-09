mod application;
mod audio_mod;
mod auxiliary_windows;
mod battle_net_config;
mod bundled_processor;
mod capabilities;
mod commands;
mod domain;
mod downloads;
mod error;
#[cfg(test)]
#[path = "../build_support/generated_permissions.rs"]
mod generated_permission_lifecycle_tests;
mod hub_mod_settings;
#[doc(hidden)]
pub mod infrastructure;
mod input_listener;
mod launch_context;
mod lightweight_mod;
pub mod logger;
mod mod_catalog;
mod mod_resources;
mod mod_waypoints;
mod mpq_mod;
mod resource_install;
mod rune_audio;
mod rune_data;
mod runtime_restart;
mod software_update;
mod state;
mod stats;
mod stats_page;
#[cfg(target_os = "windows")]
mod token_registry_change;
mod tray;
mod vision;
mod window_placement;

use crate::domain::config::GlobalConfig;
use state::AppState;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use tauri::Manager;

pub(crate) fn activate_application_runtime(app: &tauri::AppHandle) -> Result<bool, String> {
    let state = app.state::<state::SharedState>();
    let _activation_guard = state.runtime_activation_lock.lock();
    if state.runtime_activated.load(Ordering::Acquire) {
        return Ok(false);
    }

    let config = state
        .configuration()
        .snapshot()
        .ok_or_else(|| "全局配置尚未安全加载，拒绝激活运行服务".to_string())?;
    if !config.feature_profile_decided() {
        return Err("尚未选择 D2RHub 使用模式，拒绝激活运行服务".to_string());
    }
    if let Ok(_lease) = launch_context::HostRuntimeLease::try_acquire(state.inner()) {
        for directory in [&config.cn_saved_games_path, &config.global_saved_games_path] {
            let dir = std::path::Path::new(directory);
            if dir.is_absolute() && dir.is_dir() {
                if let Err(error) =
                    infrastructure::launch_settings::recover(&dir.join("Settings.json"))
                {
                    logger::log_msg("WARN", "Launch", &format!("恢复游戏设置失败：{error}"));
                }
            }
        }
    }
    mod_resources::recover_updates(app, state.inner())?;
    mod_catalog::recover_before_launch(state.inner(), app)?;
    if let Err(error) = commands::launch_scheme_recovery::recover(state.inner()) {
        state.scheme_recovery_pending.store(true, Ordering::Release);
        logger::report_background_error(
            "Launch",
            &format!("上次方案未完成恢复，可继续按账号默认设置启动：{error}"),
        );
    } else if let Err(error) =
        commands::launch_scheme_recovery::recover_processes(state.inner(), app)
    {
        logger::report_background_error("Launch", &format!("未能恢复上次方案的进程信息：{error}"));
    }
    // Complete recovery before optional version synchronization; both own the Mod lease.
    hub_mod_settings::synchronize_installed(state.inner());
    // Internal window creation uses the same activation gate as commands.
    state.runtime_activated.store(true, Ordering::Release);
    if config.optional_features_runtime_allowed() {
        capabilities::install(app);
    }
    if let Err(error) = capabilities::start(app) {
        state.runtime_activated.store(false, Ordering::Release);
        input_listener::set_optional_shortcuts_allowed(false);
        logger::log_msg("ERROR", "Capabilities", &error);
        return Err(error);
    }
    // Capability reconciliation is the single owner of auxiliary-window
    // creation. Starting the same WebViews here as well races the supervisor
    // and can leave one thread waiting for the Tauri event loop while another
    // path is trying to acquire the same lifecycle state.
    input_listener::start_input_listener(app.clone());
    tray::schedule_menu_update(app);
    logger::log_msg("INFO", "System", "用户确认披露后，应用运行服务已激活");
    Ok(true)
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    // A replacement process must wait for its predecessor before acquiring
    // the single-instance mutex or touching configuration and runtime state.
    if let Err(error) = runtime_restart::wait_for_predecessor() {
        eprintln!("{error}");
        return;
    }
    // ── 单实例检查：不允许同时运行多个 D2RHub ──
    #[cfg(target_os = "windows")]
    {
        extern "system" {
            fn CreateMutexW(
                lpMutexAttributes: *const std::ffi::c_void,
                bInitialOwner: i32,
                lpName: *const u16,
            ) -> isize;
            fn GetLastError() -> u32;
            fn FindWindowW(lpClassName: *const u16, lpWindowName: *const u16) -> isize;
            fn ShowWindow(hWnd: isize, nCmdShow: i32) -> i32;
            fn SetForegroundWindow(hWnd: isize) -> i32;
        }
        const ERROR_ALREADY_EXISTS: u32 = 183;
        const SW_RESTORE: i32 = 9;

        let name: Vec<u16> = "D2RHub_SingleInstance_Mutex\0".encode_utf16().collect();
        unsafe {
            let h = CreateMutexW(std::ptr::null(), 0, name.as_ptr());
            if GetLastError() == ERROR_ALREADY_EXISTS {
                // 已有实例在运行 — 激活其窗口后退出
                let title: Vec<u16> = "D2RHub\0".encode_utf16().collect();
                let hwnd = FindWindowW(std::ptr::null(), title.as_ptr());
                if hwnd != 0 {
                    // A tray-hidden window is not iconic; show it before focusing.
                    ShowWindow(hwnd, SW_RESTORE);
                    SetForegroundWindow(hwnd);
                }
                std::process::exit(0);
            }
            // 泄漏句柄以保持互斥体在进程生命周期内有效
            let _ = Box::leak(Box::new(h));
        }
    }

    let _ = logger::init_logger();
    logger::log_msg("INFO", "System", "D2RHub starting up...");

    // Clean up any leftover old updater executables on startup (using a retry loop for Windows file locks/antivirus scan delays)
    if let Ok(current_exe) = std::env::current_exe() {
        let old_exe = current_exe.with_extension("exe.old");
        if old_exe.exists() {
            std::thread::spawn(move || {
                for _ in 0..15 {
                    std::thread::sleep(std::time::Duration::from_secs(2));
                    if std::fs::remove_file(&old_exe).is_ok() {
                        logger::log_msg(
                            "INFO",
                            "System",
                            "Successfully cleaned up old executable.",
                        );
                        break;
                    }
                }
            });
        }
    }

    let app_state = Arc::new(AppState::new());
    runtime_restart::restore_instances(&app_state);

    // Load global config through the application transaction runtime so startup,
    // commands and background consumers all observe the same committed snapshot.
    match commands::global_config::load_global_config_into_state(&app_state) {
        Ok(_) => {}
        Err(error) => logger::log_msg(
            "ERROR",
            "Config",
            &format!("全局配置加载失败，为防止覆盖已停止自动初始化: {error}"),
        ),
    }

    // 从磁盘加载窗口几何并应用到初始窗口
    let geo = GlobalConfig::load_geometry(&app_state.app_data_dir);

    tauri::Builder::default()
        .plugin(tauri::plugin::Builder::<tauri::Wry>::new("desktop-webview")
            .on_webview_ready(|webview| {
                #[cfg(windows)]
                let _ = webview.with_webview(|native| unsafe {
                    use windows_core_webview::Interface;
                    let result = (|| -> windows_core_webview::Result<()> {
                        let settings = native.controller().CoreWebView2()?.Settings()?;
                        let settings: webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2Settings3 = settings.cast()?;
                        settings.SetAreBrowserAcceleratorKeysEnabled(false)?;
                        Ok(())
                    })();
                    if let Err(error) = result {
                        crate::logger::log_msg("WARN", "WebView", &format!("关闭浏览器快捷键失败: {error}"));
                    }
                });
            }).build())
        .plugin(tauri_plugin_shell::init())
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_clipboard_manager::init())
        .manage(app_state.clone())
        .manage(auxiliary_windows::AuxiliaryWindowLifecycle::default())
        .setup(move |app| {
            logger::set_error_window(app.handle().clone());
            let mut apply_default = true;
            if let Some(g) = &geo {
                if g.x > -32000 && g.y > -32000 && g.width > 100 && g.height > 100 {
                    apply_default = false;
                    if let Some(win) = app.get_webview_window("main") {
                        use tauri::LogicalPosition;
                        use tauri::LogicalSize;
                        let _ = win.set_position(LogicalPosition::new(g.x as f64, g.y as f64));
                        let _ = win.set_size(LogicalSize::new(g.width as f64, g.height as f64));
                    }
                }
            }
            if apply_default {
                if let Some(win) = app.get_webview_window("main") {
                    if let Ok(Some(monitor)) = win.current_monitor() {
                        let scale_factor = monitor.scale_factor();
                        let size = monitor.size();
                        let default_width = (size.width as f64 / scale_factor) * 0.7;
                        let default_height = default_width * 0.58;
                        use tauri::LogicalSize;
                        let _ = win.set_size(LogicalSize::new(default_width, default_height));
                        let _ = win.center();
                    }
                }
            }
            window_placement::ensure_main_window_visible(app.handle());

            window_placement::install_main_window_lifecycle(app.handle());
            commands::task::install_observer(app.handle(), &app_state);

            // 初始化托盘
            let _ = tray::create_tray(app.handle());

            Ok(())
        })
        // ── 全局配置 ──
        .invoke_handler(tauri::generate_handler![
            vision::commands::open_drop_screenshots_dir,
            vision::commands::vision_get_config,
            vision::commands::vision_save_config,
            vision::commands::vision_get_status,
            vision::commands::vision_get_resource_package,
            vision::commands::vision_prepare_resource_package,
            vision::commands::vision_open_resource_directory,
            vision::commands::vision_preview,
            commands::global_config::get_global_config,
            commands::capability::get_capability_statuses,
            commands::capability::get_capability_descriptors,
            commands::task::get_tasks,
            commands::task::get_task,
            commands::task::get_task_timeline,
            commands::task::get_task_retry_descriptor,
            commands::task::cancel_task,
            commands::task::retry_task,
            commands::diagnostics::export_diagnostic_bundle,
            commands::room_automation::room_automation_get_config,
            commands::config_repair::check_and_repair_configs,
            commands::room_automation::room_automation_save_config,
            commands::room_automation::room_automation_get_status,
            commands::room_automation::room_automation_start_primary,
            commands::room_automation::room_automation_start_followers,
            commands::room_automation::room_automation_retry,
            commands::room_automation::room_automation_cancel,
            commands::global_config::save_global_config,
            commands::global_config::patch_global_config,
            commands::global_config::switch_feature_profile,
            commands::global_config::patch_desktop_pet_settings,
            commands::pet::pet_get_wardrobe,
            commands::pet::pet_wardrobe_action,
            commands::pet::pet_settle_activity,
            commands::pet::pet_open_wardrobe,
            commands::pet::pet_set_menu_open,
            commands::global_config::save_window_geometry,
            commands::global_config::load_window_geometry,
            commands::global_config::save_overlay_geometry,
            commands::global_config::load_overlay_geometry,
            commands::global_config::save_stats_overlay_geometry,
            commands::global_config::load_stats_overlay_geometry,
            window_placement::restore_window_placement,
            window_placement::save_window_placement,
            window_placement::set_auxiliary_window_visible,
            window_placement::recover_auxiliary_windows,
            commands::global_config::save_theme,
            commands::global_config::detection::detect_saved_games_path,
            commands::global_config::detection::detect_global_saved_games_path,
            commands::global_config::detection::scan_saved_games,
            commands::global_config::detection::cancel_saved_games_scan,
            commands::global_config::detection::prepare_saved_games_folder,
            infrastructure::steam::get_steam_installation,
            infrastructure::steam::detect_steam_path,
            commands::account::save_steam_password,
            commands::global_config::check_saved_games_settings,
            commands::global_config::validate_config_path_selection,
            commands::global_config::detection::detect_program_data_agent_path,
            commands::global_config::detection::detect_app_data_roaming_bnet_path,
            commands::global_config::detection::detect_browser_path,
            commands::global_config::detection::detect_browser_path_by_type,
            // ── 账号管理 ──
            commands::account::list_accounts,
            commands::account::get_account,
            commands::account::create_account,
            commands::account::update_account_meta,
            commands::account::update_account_region,
            commands::account::delete_account,
            commands::account::rename_account,
            commands::account::mark_settings_customized,
            commands::account::set_settings_customized,
            commands::account::set_account_window_position,
            commands::account::update_account_positions,
            commands::window_layout::get_game_layout_monitors,
            commands::window_layout::create_game_window_layout,
            commands::window_layout::get_game_layout_account_order,
            commands::window_layout::capture_game_window_layout,
            commands::window_layout::capture_account_window_position,
            commands::window_layout::restore_game_window_layout,
            commands::account::initialize_bnet_account,
            commands::account::reinitialize_account,
            commands::account::reorder_accounts,
            commands::account::get_account_dir_path,
            commands::account::open_account_dir,
            commands::account::move_game_window,
            commands::account::focus_game_window,
            commands::account_transfer::export_accounts,
            commands::account_transfer::import_accounts,
            // ── 启动引擎 ──
            commands::launch::launch_accounts,
            commands::launch::launch_saved_scheme,
            commands::launch_scheme::save_launch_scheme,
            commands::launch_scheme::delete_launch_scheme,
            commands::launch_scheme::get_launch_scheme_defaults,
            commands::launch::launch_battle_net_only,
            commands::launch::cancel_launch,
            // ── Settings 编辑器 ──
            commands::settings::get_account_settings,
            commands::settings::save_account_settings,
            commands::settings::patch_account_settings,
            commands::settings::get_game_settings,
            commands::settings::snapshot_system_settings_to_account,
            // ── 浏览器 ──
            commands::browser::launch_browser_for_account,
            commands::browser::open_url_in_browser,
            commands::browser::open_token_login_url,
            commands::browser::check_browser_running,
            commands::browser::kill_browser_processes,
            // ── 系统工具 ──
            commands::system::is_admin,
            commands::system::get_d2r_pids,
            commands::system::kill_all_d2r_processes,
            commands::account_batch::inspect_account_launch_health,
            commands::account_batch::close_selected_accounts,
            commands::system::bring_bnet_to_foreground,
            commands::system::bring_self_to_foreground,
            commands::system::hide_main_window,
            commands::system::bring_window_by_title_to_front,
            commands::system::get_foreground_window_title,
            commands::system::get_d2r_window_titles,
            commands::system::refresh_account_running_state,
            commands::system::send_keys_to_window,
            commands::system::snapshot_processes,
            commands::system::wait_for_new_process,
            commands::system::exit_app,
            commands::system::open_logs_dir,
            commands::system::open_user_guide,
            commands::system::activate_application_runtime,
            commands::disclosure::get_application_disclosure_acceptance,
            commands::disclosure::accept_application_disclosure,
            commands::terror_zone::get_terror_zone_snapshot,
            commands::terror_zone::get_next_terror_zone,
            // ── 声纹 Mod 一键准备 ──
            audio_mod::get_audio_mod_setup_state,
            mod_resources::get_mod_resources,
            mod_resources::install_mod_resource,
            bundled_processor::get_bundled_processor_status,
            mod_resources::check_mod_resource_updates,
            software_update::check_software_update,
            software_update::download_software_update,
            software_update::launch_downloaded_update,
            mod_catalog::get_mod_capsule_pool,
            mod_catalog::scan_mod_capsule_pool,
            mpq_mod::unpack_mod_capsule,
            mod_catalog::open_mods_directory,
            mod_catalog::set_mod_auto_exit_on_death_enabled,
            mod_waypoints::get_mod_waypoints,
            mod_waypoints::save_mod_waypoints,
            hub_mod_settings::get_hub_mod_settings,
            hub_mod_settings::save_hub_mod_data_version,
            mod_catalog::add_mod_capsule,
            mod_catalog::update_mod_capsule,
            mod_catalog::delete_mod_capsule,
            mod_catalog::assign_mod_capsule_to_account,
            audio_mod::prepare_audio_mod,
            audio_mod::upgrade_audio_mod,
            audio_mod::apply_audio_mod_to_account,
            // ── 符文音频声纹 ──
            rune_audio::monitor::start_rune_audio_monitor,
            rune_audio::monitor::restart_rune_audio_monitor,
            rune_audio::monitor::stop_rune_audio_monitor,
            rune_audio::monitor::get_rune_audio_status,
            rune_audio::external::get_external_audio_instances,
            rune_audio::external::select_external_audio_instance,
            rune_audio::monitor::start_rune_audio_diagnostic_recording,
            rune_audio::monitor::stop_rune_audio_diagnostic_recording,
            // ── 数据统计 ──
            stats::save_scene_record,
            stats::get_stats_data,
            stats::get_stats_json,
            stats::get_stats_page_preferences,
            stats::save_stats_page_preferences,
            stats::get_scene_avg_time,
            stats::get_scene_stats,
            stats::delete_scene_record,
            stats::open_stats_page,
            commands::system::get_app_version,
            commands::system::install_update,
            commands::system::check_cloud_version,
            commands::system::check_path_exists,
            logger::write_log,
            logger::take_background_errors,
            input_listener::set_bongo_cat_input_visible,
            input_listener::set_shortcut_capture_active,
            input_listener::validate_shortcut_availability,
        ])
        .run(tauri::generate_context!())
        .unwrap_or_else(|e| {
            logger::log_msg("ERROR", "System", &format!("Tauri run failed: {}", e));
            panic!("启动 D2RHub 时发生错误: {}", e);
        });
}
