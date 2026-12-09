#[path = "build_support/generated_permissions.rs"]
mod generated_permissions;

const APP_COMMANDS: &[&str] = &[
    "open_drop_screenshots_dir",
    "vision_get_config",
    "vision_save_config",
    "vision_get_status",
    "vision_get_resource_package",
    "vision_prepare_resource_package",
    "vision_open_resource_directory",
    "vision_preview",
    "get_global_config",
    "get_capability_statuses",
    "get_capability_descriptors",
    "get_tasks",
    "get_task",
    "get_task_timeline",
    "get_task_retry_descriptor",
    "cancel_task",
    "retry_task",
    "export_diagnostic_bundle",
    "room_automation_get_config",
    "check_and_repair_configs",
    "room_automation_save_config",
    "room_automation_get_status",
    "room_automation_start_primary",
    "room_automation_start_followers",
    "room_automation_retry",
    "room_automation_cancel",
    "save_global_config",
    "patch_global_config",
    "switch_feature_profile",
    "patch_desktop_pet_settings",
    "pet_get_wardrobe",
    "pet_wardrobe_action",
    "pet_settle_activity",
    "pet_open_wardrobe",
    "pet_set_menu_open",
    "save_window_geometry",
    "load_window_geometry",
    "save_overlay_geometry",
    "load_overlay_geometry",
    "save_stats_overlay_geometry",
    "load_stats_overlay_geometry",
    "restore_window_placement",
    "save_window_placement",
    "set_auxiliary_window_visible",
    "recover_auxiliary_windows",
    "save_theme",
    "detect_saved_games_path",
    "detect_global_saved_games_path",
    "detect_blizzard_paths",
    "get_steam_installation",
    "get_steam_game_directory",
    "detect_steam_path",
    "save_steam_password",
    "check_saved_games_settings",
    "validate_config_path_selection",
    "detect_program_data_agent_path",
    "detect_app_data_roaming_bnet_path",
    "detect_browser_path",
    "detect_browser_path_by_type",
    "list_accounts",
    "get_account",
    "create_account",
    "update_account_meta",
    "update_account_region",
    "delete_account",
    "rename_account",
    "mark_settings_customized",
    "set_settings_customized",
    "set_account_window_position",
    "update_account_positions",
    "get_game_layout_monitors",
    "create_game_window_layout",
    "get_game_layout_account_order",
    "capture_game_window_layout",
    "capture_account_window_position",
    "restore_game_window_layout",
    "initialize_bnet_account",
    "reinitialize_account",
    "reorder_accounts",
    "get_account_dir_path",
    "open_account_dir",
    "move_game_window",
    "focus_game_window",
    "export_accounts",
    "import_accounts",
    "launch_accounts",
    "launch_saved_scheme",
    "save_launch_scheme",
    "delete_launch_scheme",
    "get_launch_scheme_defaults",
    "launch_battle_net_only",
    "cancel_launch",
    "get_account_settings",
    "save_account_settings",
    "patch_account_settings",
    "get_game_settings",
    "snapshot_system_settings_to_account",
    "launch_browser_for_account",
    "open_token_login_url",
    "open_url_in_browser",
    "check_browser_running",
    "kill_browser_processes",
    "is_admin",
    "get_d2r_pids",
    "kill_all_d2r_processes",
    "inspect_account_launch_health",
    "close_selected_accounts",
    "bring_bnet_to_foreground",
    "bring_self_to_foreground",
    "hide_main_window",
    "bring_window_by_title_to_front",
    "get_foreground_window_title",
    "get_d2r_window_titles",
    "refresh_account_running_state",
    "send_keys_to_window",
    "snapshot_processes",
    "wait_for_new_process",
    "exit_app",
    "open_logs_dir",
    "open_user_guide",
    "activate_application_runtime",
    "get_application_disclosure_acceptance",
    "accept_application_disclosure",
    "get_terror_zone_snapshot",
    "get_next_terror_zone",
    "get_audio_mod_setup_state",
    "get_mod_capsule_pool",
    "get_mod_resources",
    "check_mod_resource_updates",
    "check_software_update",
    "download_software_update",
    "launch_downloaded_update",
    "install_mod_resource",
    "get_bundled_processor_status",
    "scan_mod_capsule_pool",
    "unpack_mod_capsule",
    "open_mods_directory",
    "set_mod_auto_exit_on_death_enabled",
    "get_mod_waypoints",
    "save_mod_waypoints",
    "get_hub_mod_settings",
    "save_hub_mod_data_version",
    "sync_hub_mod_data_version",
    "add_mod_capsule",
    "update_mod_capsule",
    "delete_mod_capsule",
    "assign_mod_capsule_to_account",
    "prepare_audio_mod",
    "upgrade_audio_mod",
    "apply_audio_mod_to_account",
    "start_rune_audio_monitor",
    "restart_rune_audio_monitor",
    "stop_rune_audio_monitor",
    "get_rune_audio_status",
    "get_external_audio_instances",
    "select_external_audio_instance",
    "start_rune_audio_diagnostic_recording",
    "stop_rune_audio_diagnostic_recording",
    "save_scene_record",
    "get_stats_data",
    "get_stats_json",
    "get_stats_page_preferences",
    "save_stats_page_preferences",
    "get_scene_avg_time",
    "get_scene_stats",
    "delete_scene_record",
    "open_stats_page",
    "get_app_version",
    "install_update",
    "check_cloud_version",
    "check_path_exists",
    "write_log",
    "take_background_errors",
    "set_bongo_cat_input_visible",
    "set_shortcut_capture_active",
    "validate_shortcut_availability",
];

fn main() {
    validate_command_surfaces();
    println!("cargo:rerun-if-changed=build_support/generated_permissions.rs");
    let manifest_dir = std::path::PathBuf::from(
        std::env::var_os("CARGO_MANIFEST_DIR").expect("missing CARGO_MANIFEST_DIR"),
    );
    for command in generated_permissions::retire_removed_commands(&manifest_dir, APP_COMMANDS)
        .expect("failed to retire obsolete generated Tauri permissions")
    {
        println!("cargo:warning=Retired obsolete generated permission: {command}");
    }

    // Read version from config file
    let version = get_version_from_config();
    println!("cargo:rustc-env=APP_VERSION={}", version);

    let mut windows = tauri_build::WindowsAttributes::new();

    // Define the manifest with requireAdministrator
    let manifest = r#"
        <assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
            <dependency>
                <dependentAssembly>
                    <assemblyIdentity type="win32" name="Microsoft.Windows.Common-Controls" version="6.0.0.0" processorArchitecture="*" publicKeyToken="6595b64144ccf1df" language="*" />
                </dependentAssembly>
            </dependency>
            <trustInfo xmlns="urn:schemas-microsoft-com:asm.v3">
                <security>
                    <requestedPrivileges>
                        <requestedExecutionLevel level="requireAdministrator" uiAccess="false" />
                    </requestedPrivileges>
                </security>
            </trustInfo>
        </assembly>
    "#;

    windows = windows.app_manifest(manifest);

    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows")
        && std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc")
    {
        // tauri-winres links its manifest only into binary targets. The library
        // harness also imports Common Controls v6 (e.g. TaskDialogIndirect), so
        // embed that dependency in every linked artifact to avoid 0xc0000139.
        // See https://github.com/tauri-apps/tauri/issues/13419.
        windows = tauri_build::WindowsAttributes::new_without_app_manifest();
        let common_controls_manifest = std::path::PathBuf::from(
            std::env::var_os("CARGO_MANIFEST_DIR").expect("missing CARGO_MANIFEST_DIR"),
        )
        .join("windows-common-controls.manifest");
        println!("cargo:rerun-if-changed=windows-common-controls.manifest");
        println!("cargo:rustc-link-arg=/MANIFEST:EMBED");
        println!(
            "cargo:rustc-link-arg=/MANIFESTINPUT:{}",
            common_controls_manifest.display()
        );
        // Only the application requires elevation; library harnesses do not.
        println!(
            "cargo:rustc-link-arg-bin=d2rhub=/MANIFESTUAC:level='requireAdministrator' uiAccess='false'"
        );
    }

    let app_manifest = tauri_build::AppManifest::new().commands(APP_COMMANDS);
    tauri_build::try_build(
        tauri_build::Attributes::new()
            .windows_attributes(windows)
            .app_manifest(app_manifest),
    )
    .expect("failed to run build script");
}

fn validate_command_surfaces() {
    use std::collections::BTreeSet;

    println!("cargo:rerun-if-changed=src/lib.rs");
    println!("cargo:rerun-if-changed=permissions/window-commands.toml");
    println!("cargo:rerun-if-changed=../src/platform/tauri/contracts.ts");

    let declared = APP_COMMANDS
        .iter()
        .map(|command| (*command).to_string())
        .collect::<BTreeSet<_>>();

    let lib_source = std::fs::read_to_string("src/lib.rs")
        .expect("failed to read src/lib.rs while validating Tauri commands");
    let handler_block = delimited_block(
        &lib_source,
        "tauri::generate_handler![",
        "])",
        "tauri::generate_handler!",
    );
    let registered = handler_block
        .lines()
        .filter_map(|line| {
            let candidate = line.trim().trim_end_matches(',');
            if candidate.is_empty() || candidate.starts_with("//") {
                return None;
            }
            let command = candidate.rsplit("::").next()?;
            command
                .chars()
                .all(|character| character == '_' || character.is_ascii_alphanumeric())
                .then(|| command.to_string())
        })
        .collect::<BTreeSet<_>>();
    assert_same_commands("invoke handler and APP_COMMANDS", &registered, &declared);

    let permission_source = std::fs::read_to_string("permissions/window-commands.toml")
        .expect("failed to read permissions/window-commands.toml while validating Tauri commands");
    let main_permission = permission_source
        .split_once("identifier = \"main-window-commands\"")
        .map(|(_, section)| section)
        .expect("main-window-commands permission is missing");
    let main_acl = quoted_commands(delimited_block(
        main_permission,
        "commands.allow = [",
        "]",
        "main-window-commands allow list",
    ));
    assert_same_commands(
        "APP_COMMANDS and main-window-commands ACL",
        &declared,
        &main_acl,
    );

    let contract_source = std::fs::read_to_string("../src/platform/tauri/contracts.ts")
        .expect("failed to read frontend Tauri command contract");
    let frontend_commands = quoted_commands(delimited_block(
        &contract_source,
        "export const TAURI_COMMANDS = [",
        "] as const",
        "frontend TAURI_COMMANDS",
    ));
    let unavailable = frontend_commands
        .difference(&declared)
        .cloned()
        .collect::<Vec<_>>();
    if !unavailable.is_empty() {
        panic!(
            "frontend TAURI_COMMANDS contains unavailable commands: {}",
            unavailable.join(", ")
        );
    }
}

fn delimited_block<'a>(source: &'a str, start: &str, end: &str, label: &str) -> &'a str {
    let (_, remainder) = source
        .split_once(start)
        .unwrap_or_else(|| panic!("{label} start marker is missing"));
    remainder
        .split_once(end)
        .map(|(block, _)| block)
        .unwrap_or_else(|| panic!("{label} end marker is missing"))
}

fn quoted_commands(source: &str) -> std::collections::BTreeSet<String> {
    source
        .split('"')
        .skip(1)
        .step_by(2)
        .map(str::to_string)
        .collect()
}

fn assert_same_commands(
    label: &str,
    expected: &std::collections::BTreeSet<String>,
    actual: &std::collections::BTreeSet<String>,
) {
    let missing = expected.difference(actual).cloned().collect::<Vec<_>>();
    let extra = actual.difference(expected).cloned().collect::<Vec<_>>();
    if !missing.is_empty() || !extra.is_empty() {
        panic!(
            "{label} differ; missing: [{}]; extra: [{}]",
            missing.join(", "),
            extra.join(", ")
        );
    }
}

fn get_version_from_config() -> String {
    let content = std::fs::read_to_string("tauri.conf.json").unwrap_or_default();
    if let Some(pos) = content.find("\"version\"") {
        let after_key = &content[pos + 9..];
        if let Some(colon_pos) = after_key.find(':') {
            let after_colon = &after_key[colon_pos + 1..];
            if let Some(quote_start) = after_colon.find('"') {
                let after_quote = &after_colon[quote_start + 1..];
                if let Some(quote_end) = after_quote.find('"') {
                    return after_quote[..quote_end].trim().to_string();
                }
            }
        }
    }
    "0.1.0".to_string()
}
