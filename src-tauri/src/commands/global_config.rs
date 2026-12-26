use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use tauri::{Emitter, Manager};

use crate::application::configuration::{
    ConfigurationMutation, ConfigurationObserver, ConfigurationPolicy, ConfigurationRepository,
};
use crate::commands::account::{recover_account_transactions, AccountManager, AccountMeta};
use crate::domain::config::{
    default_enable_bongo_cat, default_enable_overlay, CURRENT_CONFIG_VERSION,
    OPTIONAL_MODULE_AUTOMATION, OPTIONAL_MODULE_OVERLAYS, OPTIONAL_MODULE_PET,
    OPTIONAL_MODULE_ROOM_AUTOMATION,
};
use crate::error::AppError;
use crate::state::SharedState;

// Keep the former command-module paths valid for in-flight feature branches
// while core/application code migrates to `domain::config`.
#[allow(unused_imports)]
pub use crate::domain::config::{
    GlobalConfig, LaunchGroup, LaunchGroupMember, LegacyPathMigration,
};

pub mod detection;

#[derive(Debug, Clone, PartialEq, Eq)]
enum LegacyRegionPathMigration {
    NotNeeded,
    Migrated,
    Pending(LegacyPathMigration),
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct LegacyBattleNetPathMigration {
    changed: bool,
    pending_path: Option<String>,
}

fn app_accounts_dir(app_data_dir: &str) -> PathBuf {
    Path::new(app_data_dir).join("accounts")
}

fn sync_configuration_staging(path: &Path) -> Result<(), AppError> {
    let file = std::fs::OpenOptions::new()
        .write(true)
        .open(path)
        .map_err(|error| AppError::ConfigWriteError(error.to_string()))?;
    file.sync_all()
        .map_err(|error| AppError::ConfigWriteError(error.to_string()))
}

struct GlobalConfigRepository<'a> {
    app_data_dir: &'a str,
}

impl<'a> GlobalConfigRepository<'a> {
    fn new(app_data_dir: &'a str) -> Self {
        Self { app_data_dir }
    }
}

impl ConfigurationRepository for GlobalConfigRepository<'_> {
    fn load(&self) -> Result<GlobalConfig, AppError> {
        GlobalConfig::load(self.app_data_dir)
    }

    fn save(&self, config: &GlobalConfig) -> Result<(), AppError> {
        config.save(self.app_data_dir)
    }

    fn artifacts_exist(&self) -> bool {
        GlobalConfig::config_path(self.app_data_dir).exists()
            || GlobalConfig::config_backup_path(self.app_data_dir).exists()
            || GlobalConfig::config_staging_path(self.app_data_dir).exists()
    }

    fn ensure_directories(&self, config: &GlobalConfig) -> Result<(), AppError> {
        config.ensure_dirs()
    }
}

struct GlobalConfigPolicy<'a> {
    state: &'a SharedState,
    profile_transition: bool,
    preserve_schemes: bool,
    expected_session: Option<Option<String>>,
}

impl<'a> GlobalConfigPolicy<'a> {
    fn new(state: &'a SharedState) -> Self {
        Self {
            state,
            profile_transition: false,
            preserve_schemes: false,
            expected_session: None,
        }
    }
}

impl ConfigurationPolicy for GlobalConfigPolicy<'_> {
    fn apply_patch(
        &self,
        current: &GlobalConfig,
        patch: serde_json::Value,
    ) -> Result<GlobalConfig, AppError> {
        current.apply_user_patch(patch)
    }

    fn prepare(
        &self,
        previous: Option<&GlobalConfig>,
        mut candidate: GlobalConfig,
    ) -> Result<GlobalConfig, AppError> {
        if self.preserve_schemes {
            candidate.launch_groups = previous
                .map(|config| config.launch_groups.clone())
                .unwrap_or_default();
            candidate.launch_session = previous.and_then(|config| config.launch_session.clone());
        }
        if self.profile_transition {
            // This private policy is used only by the mode-only mutation below.
            // Unrelated stale paths/module drafts must not block a safe pause.
            return Ok(candidate);
        }
        if self
            .state
            .restart_pending
            .load(std::sync::atomic::Ordering::Acquire)
        {
            return Err(AppError::ConfigWriteError(
                "模式已保存，D2RHub 正在重新启动".to_string(),
            ));
        }
        if previous.is_some_and(|previous| {
            previous.feature_profile != candidate.feature_profile
                || previous.feature_profile_prompt_revision
                    != candidate.feature_profile_prompt_revision
        }) {
            return Err(AppError::ConfigWriteError(
                "使用模式已变化，请使用模式切换操作并重新加载设置".to_string(),
            ));
        }
        let retired_account_ids = self.state.retired_account_ids_snapshot();
        let prepared = prepare_global_config_with_retired_accounts(
            &self.state.app_data_dir,
            previous,
            candidate,
            &retired_account_ids,
        )?;
        let bindings = serde_json::from_str::<std::collections::HashMap<String, String>>(
            &prepared.shortcut_bindings_json,
        )
        .unwrap_or_default();
        if previous.is_none_or(|previous| {
            previous.shortcut_bindings_json != prepared.shortcut_bindings_json
                || previous.launch_scheme_shortcuts != prepared.launch_scheme_shortcuts
                || previous.show_main_window_shortcut != prepared.show_main_window_shortcut
                || previous.hide_main_window_shortcut != prepared.hide_main_window_shortcut
        }) {
            // In Pure mode no room manager has populated the in-memory route
            // registry. Read only its persisted key projection on key edits.
            if previous.is_some()
                && prepared.optional_module_installed(OPTIONAL_MODULE_ROOM_AUTOMATION)
            {
                let reserved = crate::capabilities::room_automation_config::persisted_shortcuts(
                    &self.state.app_data_dir,
                    prepared.preserved_unknown_fields.get("room_rotation"),
                )
                .map_err(|error| AppError::ConfigWriteError(error.to_string()))?;
                for key in bindings
                    .values()
                    .map(String::as_str)
                    .chain([prepared.main_window_shortcut()])
                    .chain(
                        prepared
                            .launch_scheme_shortcuts
                            .iter()
                            .map(|binding| binding.shortcut.as_str()),
                    )
                {
                    if let Ok(key) =
                        crate::capabilities::room_automation::canonicalize_shortcut(key)
                    {
                        if reserved
                            .iter()
                            .any(|saved| saved.eq_ignore_ascii_case(&key))
                        {
                            return Err(AppError::ConfigWriteError(format!(
                                "快捷键 {key} 已被自动跟房的原配置保留，请选择其他组合"
                            )));
                        }
                    }
                }
            }
            crate::input_listener::validate_core_shortcut_reservations_for_modules(
                bindings
                    .values()
                    .map(String::as_str)
                    .chain([prepared.main_window_shortcut()])
                    .chain(
                        prepared
                            .launch_scheme_shortcuts
                            .iter()
                            .map(|binding| binding.shortcut.as_str()),
                    ),
                &prepared.installed_optional_modules,
            )
            .map_err(AppError::ConfigWriteError)?;
        }
        Ok(prepared)
    }
}

struct RuntimeConfigurationObserver<'a> {
    state: &'a SharedState,
    app: Option<&'a tauri::AppHandle>,
}

impl ConfigurationObserver for RuntimeConfigurationObserver<'_> {
    fn apply(&self, config: &GlobalConfig) {
        update_shortcut_map(self.state, config);
        if !config.optional_features_runtime_allowed() {
            crate::input_listener::set_bongo_cat_input_enabled(false);
            crate::input_listener::set_bongo_cat_input_visible_state(false);
        }
        if !config.optional_module_runtime_allowed(OPTIONAL_MODULE_AUTOMATION) {
            crate::stats::stop_stats_api();
        }
        crate::capabilities::apply_configuration(self.state, self.app, config);
    }

    fn publish(&self, config: &GlobalConfig) {
        if let Some(app) = self.app {
            crate::tray::schedule_menu_update(app);
            if let Err(error) = app.emit("global-config-updated", config) {
                crate::logger::log_msg(
                    "WARN",
                    "Config",
                    &format!("发布全局配置提交事件失败: {error}"),
                );
            }
        }
    }
}

fn saved_games_settings_exists(path: &Path) -> bool {
    path.join("Settings.json").is_file()
}

/// Only the selected leaf is fixed; installation prefixes are user controlled.
#[tauri::command]
pub fn validate_config_path_selection(field: String, path: String) -> Result<(), AppError> {
    let (label, expected, executable) = match field.as_str() {
        "cn_battle_net_path" => ("国服战网客户端", "Battle.net.exe", true),
        "cn_game_path" => ("国服游戏安装目录", "Diablo II Resurrected", false),
        "global_game_path" => ("国际服游戏安装目录", "Diablo II Resurrected", false),
        "cn_saved_games_path" => ("国服配置目录", "Diablo II Resurrected (CN)", false),
        "global_saved_games_path" => ("国际服配置目录", "Diablo II Resurrected", false),
        _ => return Ok(()),
    };
    if path.trim().is_empty() {
        return Ok(()); // Unused editions and optional configuration remain skippable.
    }
    let selected = Path::new(path.trim());
    if executable
        && !selected
            .file_name()
            .is_some_and(|name| name.to_string_lossy().eq_ignore_ascii_case(expected))
    {
        return Err(AppError::ConfigWriteError(format!(
            "{label}应选择 {expected} 文件，所在文件夹名称不限"
        )));
    }
    if executable {
        if !selected.is_file() {
            return Err(AppError::ConfigWriteError(format!(
                "{label}文件不存在或不可访问: {}",
                selected.display()
            )));
        }
    } else if !selected.is_dir() {
        return Err(AppError::ConfigWriteError(format!(
            "{label}不存在或不可访问: {}",
            selected.display()
        )));
    }
    if matches!(field.as_str(), "cn_game_path" | "global_game_path")
        && !selected.join("D2R.exe").is_file()
    {
        return Err(AppError::ConfigWriteError(format!(
            "{label}中必须存在 D2R.exe"
        )));
    }
    Ok(())
}

fn validate_installation_paths(config: &GlobalConfig) -> Result<(), AppError> {
    // 核心启动只依赖 D2R.exe。存档目录与 Settings.json 属于可选的画质覆盖能力，
    // Battle.net、另一客户端版本及重复安装档案都在真正使用对应账号时精确校验，
    // 不能因为一项备用配置失效而阻断已经可用的最小启动路径。
    let game_paths = [&config.cn_game_path, &config.global_game_path];
    if (!config.steam_path.trim().is_empty()
        && crate::infrastructure::steam::game_directory(&config.steam_path).is_ok())
        || game_paths.iter().any(|game_path| {
            let directory = Path::new(game_path.trim());
            directory.is_dir() && directory.join("D2R.exe").is_file()
        })
    {
        return Ok(());
    }

    Err(AppError::ConfigWriteError(
        "请至少配置一个包含 D2R.exe 的国服、国际服或 Steam 安装".to_string(),
    ))
}

/// 全局保存只验证核心游戏安装路径；浏览器、Battle.net 与存档目录在实际使用
/// 对应功能时校验，避免可选能力阻断账号创建或启动所需的最小路径。
fn should_validate_installation_paths(
    previous: Option<&GlobalConfig>,
    next: &GlobalConfig,
) -> bool {
    if !next.first_run_complete {
        return false;
    }

    let Some(previous) = previous else {
        return true;
    };
    if !previous.first_run_complete {
        return true;
    }

    previous.steam_path != next.steam_path
        || previous.cn_battle_net_path != next.cn_battle_net_path
        || previous.cn_game_path != next.cn_game_path
        || previous.cn_saved_games_path != next.cn_saved_games_path
        || previous.global_game_path != next.global_game_path
        || previous.global_saved_games_path != next.global_saved_games_path
}

fn normalize_and_validate_main_window_shortcuts(config: &mut GlobalConfig) -> Result<(), AppError> {
    let normalize = |value: &str, label: &str| -> Result<String, AppError> {
        if value.trim().is_empty() {
            return Ok(String::new());
        }
        let shortcut = crate::capabilities::room_automation::canonicalize_shortcut(value)
            .map_err(|error| AppError::ConfigWriteError(format!("{label}快捷键无效：{error}")))?;
        let function_key = shortcut
            .strip_prefix('F')
            .and_then(|number| number.parse::<u8>().ok())
            .is_some_and(|number| (1..=24).contains(&number));
        if !shortcut.starts_with("Ctrl+")
            && !shortcut.starts_with("Alt+")
            && !shortcut.starts_with("Shift+")
            && !function_key
        {
            return Err(AppError::ConfigWriteError(format!(
                "{label}快捷键必须包含 Ctrl、Alt、Shift，或使用 F1-F24 功能键"
            )));
        }
        Ok(shortcut)
    };

    config.normalize_main_window_shortcut();
    config.show_main_window_shortcut = normalize(&config.show_main_window_shortcut, "切换主面板")?;

    let account_bindings = serde_json::from_str::<std::collections::BTreeMap<String, String>>(
        &config.shortcut_bindings_json,
    )
    .unwrap_or_default();
    let mut assigned = std::collections::HashMap::new();
    for (position, value) in &account_bindings {
        if value.trim().is_empty() {
            continue;
        }
        let normalized = crate::capabilities::room_automation::canonicalize_shortcut(value)
            .map_err(|error| {
                AppError::ConfigWriteError(format!("账号位置 #{position} 的快捷键无效：{error}"))
            })?;
        if let Some(previous) = assigned.insert(normalized.to_ascii_lowercase(), position) {
            return Err(AppError::ConfigWriteError(format!(
                "快捷键 {normalized} 同时用于账号位置 #{previous} 和 #{position}，请选择不同组合"
            )));
        }
    }
    let shortcut = &config.show_main_window_shortcut;
    if !shortcut.is_empty() {
        if let Some(position) = assigned.get(&shortcut.to_ascii_lowercase()) {
            return Err(AppError::ConfigWriteError(format!(
                "切换主面板快捷键 {shortcut} 与账号位置 #{position} 的快捷键冲突"
            )));
        }
    }
    if config.launch_scheme_shortcuts.len() > 3 {
        return Err(AppError::ConfigWriteError(
            "最多配置三个启动方案快捷键".into(),
        ));
    }
    let mut assigned: std::collections::HashSet<String> = assigned.into_keys().collect();
    assigned.insert(config.show_main_window_shortcut.to_ascii_lowercase());
    let mut groups = std::collections::HashSet::new();
    for binding in &mut config.launch_scheme_shortcuts {
        if binding.group_id.is_empty() {
            binding.shortcut.clear();
            continue;
        }
        if !config
            .launch_groups
            .iter()
            .any(|group| group.id == binding.group_id)
        {
            return Err(AppError::ConfigWriteError(
                "快捷键关联的启动方案已删除，请重新选择".into(),
            ));
        }
        if !groups.insert(binding.group_id.clone()) {
            return Err(AppError::ConfigWriteError(
                "请为快捷配置选择不同的启动方案".into(),
            ));
        }
        binding.shortcut = normalize(&binding.shortcut, "启动方案")?;
        if !binding.shortcut.is_empty() && !assigned.insert(binding.shortcut.to_ascii_lowercase()) {
            return Err(AppError::ConfigWriteError(format!(
                "启动方案快捷键 {} 与其他动作冲突",
                binding.shortcut
            )));
        }
    }
    Ok(())
}

#[cfg(test)]
mod validation_tests {
    use super::{
        prepare_global_config, prepare_global_config_with_retired_accounts,
        saved_games_settings_exists, should_validate_installation_paths,
        sync_configuration_staging, validate_installation_paths, GlobalConfig, GlobalConfigPolicy,
        LaunchGroup, LaunchGroupMember, LegacyPathMigration, CURRENT_CONFIG_VERSION,
        OPTIONAL_MODULE_AUTOMATION, OPTIONAL_MODULE_OVERLAYS,
    };
    use crate::application::configuration::ConfigurationPolicy;
    use crate::commands::account::{AccountManager, AccountMeta};

    #[test]
    fn scheme_shortcuts_validate_limit_targets_and_collisions() {
        use crate::domain::config::LaunchSchemeShortcut;
        let mut config = GlobalConfig {
            launch_groups: (0..4)
                .map(|index| LaunchGroup {
                    id: format!("scheme-{index}"),
                    name: format!("Scheme {index}"),
                    ..Default::default()
                })
                .collect(),
            launch_scheme_shortcuts: (0..3)
                .map(|index| LaunchSchemeShortcut {
                    group_id: format!("scheme-{index}"),
                    shortcut: format!("Ctrl+Alt+F{}", index + 1),
                })
                .collect(),
            ..Default::default()
        };
        assert!(super::normalize_and_validate_main_window_shortcuts(&mut config).is_ok());
        let valid = config.clone();
        config.launch_scheme_shortcuts.push(LaunchSchemeShortcut {
            group_id: "scheme-3".into(),
            shortcut: "Ctrl+Alt+F4".into(),
        });
        assert!(super::normalize_and_validate_main_window_shortcuts(&mut config).is_err());
        config = valid.clone();
        config.launch_scheme_shortcuts[0].shortcut = "Ctrl+1".into();
        assert!(super::normalize_and_validate_main_window_shortcuts(&mut config).is_err());
        config = valid.clone();
        config.show_main_window_shortcut = "Ctrl+Alt+F1".into();
        assert!(super::normalize_and_validate_main_window_shortcuts(&mut config).is_err());
        config = valid.clone();
        config.launch_scheme_shortcuts[1].shortcut = "Ctrl+Alt+F1".into();
        assert!(super::normalize_and_validate_main_window_shortcuts(&mut config).is_err());
        config = valid.clone();
        config.launch_scheme_shortcuts[0].group_id = "deleted".into();
        assert!(super::normalize_and_validate_main_window_shortcuts(&mut config).is_err());
        config = valid;
        config.launch_scheme_shortcuts[0].group_id.clear();
        super::normalize_and_validate_main_window_shortcuts(&mut config).unwrap();
        assert!(config.launch_scheme_shortcuts[0].shortcut.is_empty());
    }

    #[test]
    fn ordinary_full_save_cannot_replace_saved_schemes() {
        let state = std::sync::Arc::new(crate::state::AppState::new());
        let mut policy = GlobalConfigPolicy::new(&state);
        policy.preserve_schemes = true;
        let mut current = GlobalConfig::default();
        current.launch_groups.push(LaunchGroup {
            id: "saved".into(),
            name: "Saved".into(),
            ..Default::default()
        });
        let mut stale = current.clone();
        stale.launch_groups.clear();
        stale.theme = "forest".into();
        let saved = policy.prepare(Some(&current), stale).unwrap();
        assert_eq!(saved.launch_groups, current.launch_groups);
        assert_eq!(saved.theme, "forest");
        assert!(policy
            .apply_patch(&current, serde_json::json!({ "launch_groups": [] }))
            .is_err());
    }

    #[test]
    fn working_settings_are_independent_of_launch_recipe() {
        let state = std::sync::Arc::new(crate::state::AppState::new());
        let mut policy = GlobalConfigPolicy::new(&state);
        policy.expected_session = Some(Some("old-run".into()));
        let current = GlobalConfig::default();
        assert!(policy
            .apply_patch(
                &current,
                serde_json::json!({ "rune_audio_target_account": "a" })
            )
            .is_ok());
        assert!(policy
            .apply_patch(
                &current,
                serde_json::json!({ "rune_audio_enabled": false, "agent_delay_secs": 4.5 })
            )
            .is_ok());
        assert!(policy
            .apply_patch(&current, serde_json::json!({ "theme": "forest" }))
            .is_ok());
    }

    fn temp_dir(name: &str) -> std::path::PathBuf {
        let unique = format!(
            "d2rhub_{name}_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        );
        let dir = std::env::temp_dir().join(unique);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn invalid_saved_games_path_does_not_block_core_configuration() {
        let root = temp_dir("config_without_saved_games");
        let battle_net = root.join("Battle.net.exe");
        let game_dir = root.join("game");
        std::fs::write(&battle_net, b"").unwrap();
        std::fs::create_dir_all(&game_dir).unwrap();
        std::fs::write(game_dir.join("D2R.exe"), b"").unwrap();

        let config = GlobalConfig {
            cn_battle_net_path: battle_net.to_string_lossy().to_string(),
            cn_game_path: game_dir.to_string_lossy().to_string(),
            cn_saved_games_path: root.join("missing").to_string_lossy().to_string(),
            ..GlobalConfig::default()
        };

        assert!(validate_installation_paths(&config).is_ok());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn global_save_rejects_a_core_shortcut_reserved_by_an_active_capability() {
        let state = std::sync::Arc::new(crate::state::AppState::new());
        let (sender, _receiver) = std::sync::mpsc::sync_channel(1);
        let registration = crate::input_listener::register_capability_shortcuts(
            "global-config-shortcut-collision-test",
            [("Ctrl+F24".to_string(), "optional-action")],
            sender,
        )
        .unwrap();
        let candidate = GlobalConfig {
            shortcut_bindings_json: r#"{"1":"Ctrl+F24"}"#.to_string(),
            ..GlobalConfig::default()
        };

        let error = GlobalConfigPolicy::new(&state)
            .prepare(None, candidate)
            .unwrap_err()
            .to_string();
        assert!(error.contains("global-config-shortcut-collision-test"));

        drop(registration);
    }

    #[test]
    fn staging_sync_open_failure_is_not_treated_as_a_successful_commit() {
        let root = temp_dir("config_staging_sync_failure");
        let directory_instead_of_file = root.join("global_config.json.tmp");
        std::fs::create_dir_all(&directory_instead_of_file).unwrap();

        assert!(sync_configuration_staging(&directory_instead_of_file).is_err());

        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn game_path_without_saved_games_is_a_valid_configuration() {
        let root = temp_dir("token_only_config");
        let game_dir = root.join("game");
        std::fs::create_dir_all(&game_dir).unwrap();
        std::fs::write(game_dir.join("D2R.exe"), b"").unwrap();

        let config = GlobalConfig {
            global_game_path: game_dir.to_string_lossy().to_string(),
            ..GlobalConfig::default()
        };

        assert!(validate_installation_paths(&config).is_ok());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn selected_path_leaves_are_enforced_without_requiring_settings_json() {
        let root = temp_dir("selected_path_rules");
        let game = root.join("arbitrary-prefix").join("Diablo II Resurrected");
        let cn_config = root
            .join("custom-config-prefix")
            .join("Diablo II Resurrected (CN)");
        std::fs::create_dir_all(&game).unwrap();
        std::fs::create_dir_all(&cn_config).unwrap();
        let validate = |field: &str, path: &std::path::Path| {
            super::validate_config_path_selection(
                field.to_string(),
                path.to_string_lossy().to_string(),
            )
        };
        assert!(validate("cn_game_path", &game).is_err());
        std::fs::write(game.join("D2R.exe"), b"").unwrap();
        assert!(validate("cn_game_path", &game).is_ok());
        assert!(validate("global_game_path", &game).is_ok());
        assert!(validate("cn_saved_games_path", &cn_config).is_ok());
        assert!(!cn_config.join("Settings.json").exists());
        assert!(validate("global_saved_games_path", &cn_config).is_ok());
        assert!(validate("global_saved_games_path", &game).is_ok());
        assert!(validate("cn_game_path", &cn_config).is_err());
        let bnet = root.join("battle.NET.EXE");
        std::fs::write(&bnet, b"").unwrap();
        assert!(validate("cn_battle_net_path", &bnet).is_ok());
        assert!(validate("cn_battle_net_path", &game.join("D2R.exe")).is_err());
        assert!(validate(
            "cn_battle_net_path",
            &root.join("missing").join("Battle.net.exe")
        )
        .is_err());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn at_least_one_existing_d2r_executable_is_required() {
        let root = temp_dir("partial_token_config");
        let game_dir = root.join("game");
        std::fs::create_dir_all(&game_dir).unwrap();

        let config = GlobalConfig {
            cn_game_path: game_dir.to_string_lossy().to_string(),
            ..GlobalConfig::default()
        };

        assert!(validate_installation_paths(&config).is_err());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn incomplete_cn_paths_do_not_block_a_complete_global_edition() {
        let root = temp_dir("complete_global_partial_cn");
        let global_game = root.join("global-game");
        std::fs::create_dir_all(&global_game).unwrap();
        std::fs::write(global_game.join("D2R.exe"), b"").unwrap();

        let config = GlobalConfig {
            cn_battle_net_path: root
                .join("missing-battle-net.exe")
                .to_string_lossy()
                .to_string(),
            cn_game_path: root.join("missing-cn-game").to_string_lossy().to_string(),
            global_game_path: global_game.to_string_lossy().to_string(),
            global_saved_games_path: root.join("global-saves").to_string_lossy().to_string(),
            ..GlobalConfig::default()
        };

        assert!(validate_installation_paths(&config).is_ok());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn incomplete_global_paths_do_not_block_a_complete_cn_edition() {
        let root = temp_dir("complete_cn_partial_global");
        let cn_game = root.join("cn-game");
        std::fs::create_dir_all(&cn_game).unwrap();
        std::fs::write(cn_game.join("D2R.exe"), b"").unwrap();

        let config = GlobalConfig {
            cn_game_path: cn_game.to_string_lossy().to_string(),
            cn_saved_games_path: root.join("cn-saves").to_string_lossy().to_string(),
            global_game_path: root
                .join("missing-global-game")
                .to_string_lossy()
                .to_string(),
            ..GlobalConfig::default()
        };

        assert!(validate_installation_paths(&config).is_ok());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn appearance_only_changes_do_not_revalidate_installation_paths() {
        let previous = GlobalConfig {
            first_run_complete: true,
            cn_game_path: r"Z:\missing\D2R-CN".to_string(),
            cn_saved_games_path: r"Z:\missing\Saved Games\D2R-CN".to_string(),
            ..GlobalConfig::default()
        };
        let next = GlobalConfig {
            theme: "onyx".to_string(),
            overlay_opacity: 82,
            ..previous.clone()
        };

        assert!(!should_validate_installation_paths(Some(&previous), &next));
    }

    #[test]
    fn installation_path_changes_still_require_validation() {
        let previous = GlobalConfig {
            first_run_complete: true,
            global_game_path: r"C:\Games\D2R".to_string(),
            global_saved_games_path: r"C:\Saved Games\D2R".to_string(),
            ..GlobalConfig::default()
        };
        let next = GlobalConfig {
            global_game_path: r"D:\Games\D2R".to_string(),
            ..previous.clone()
        };

        assert!(should_validate_installation_paths(Some(&previous), &next));
        assert!(should_validate_installation_paths(None, &next));
    }

    #[test]
    fn optional_browser_changes_do_not_revalidate_offline_game_installations() {
        let previous = GlobalConfig {
            first_run_complete: true,
            cn_game_path: r"Z:\offline\D2R-CN".to_string(),
            cn_saved_games_path: r"Z:\offline\Saved Games\D2R-CN".to_string(),
            browser_path: r"C:\Browser\old.exe".to_string(),
            ..GlobalConfig::default()
        };
        let next = GlobalConfig {
            browser_path: r"C:\Browser\new.exe".to_string(),
            ..previous.clone()
        };

        assert!(!should_validate_installation_paths(Some(&previous), &next));
    }

    #[test]
    fn settings_availability_requires_the_actual_file() {
        let saved_games = temp_dir("settings_availability");
        assert!(!saved_games_settings_exists(&saved_games));

        std::fs::write(saved_games.join("Settings.json"), b"{}").unwrap();

        assert!(saved_games_settings_exists(&saved_games));
        let _ = std::fs::remove_dir_all(saved_games);
    }

    #[test]
    fn launch_groups_are_trimmed_and_deduplicated_without_changing_member_order() {
        let mut config = GlobalConfig {
            launch_groups: vec![LaunchGroup {
                revision: 0,
                environment: None,
                id: "  primary  ".to_string(),
                name: "  主力队  ".to_string(),
                account_ids: vec![
                    " account-b ".to_string(),
                    "account-a".to_string(),
                    "account-b".to_string(),
                    " ".to_string(),
                ],
                members: Vec::new(),
            }],
            ..GlobalConfig::default()
        };

        assert!(config.normalize_launch_groups());
        assert_eq!(config.launch_groups[0].id, "primary");
        assert_eq!(config.launch_groups[0].name, "主力队");
        assert_eq!(
            config.launch_groups[0].account_ids,
            vec!["account-b".to_string(), "account-a".to_string()]
        );
        assert!(config.validate_launch_groups().is_ok());
    }

    #[test]
    fn launch_group_members_are_authoritative_and_keep_the_legacy_id_mirror() {
        let mut config = GlobalConfig {
            launch_groups: vec![LaunchGroup {
                revision: 0,
                environment: None,
                id: " plan ".to_string(),
                name: " 方案 ".to_string(),
                account_ids: vec!["stale-account".to_string()],
                members: vec![
                    LaunchGroupMember {
                        account_id: " account-b ".to_string(),
                        mod_args: Some(" -mod b ".to_string()),
                        position_preset_id: Some(" right ".to_string()),
                        position_configured: true,
                        ..LaunchGroupMember::default()
                    },
                    LaunchGroupMember {
                        account_id: "account-b".to_string(),
                        mod_args: Some("ignored duplicate".to_string()),
                        position_preset_id: None,
                        position_configured: true,
                        ..LaunchGroupMember::default()
                    },
                    LaunchGroupMember {
                        account_id: "account-a".to_string(),
                        mod_args: Some(String::new()),
                        position_preset_id: None,
                        position_configured: true,
                        ..LaunchGroupMember::default()
                    },
                ],
            }],
            ..GlobalConfig::default()
        };

        assert!(config.normalize_launch_groups());
        let group = &config.launch_groups[0];
        assert_eq!(group.account_ids, ["account-b", "account-a"]);
        assert_eq!(group.members[0].mod_args.as_deref(), Some("-mod b"));
        assert_eq!(
            group.members[0].position_preset_id.as_deref(),
            Some("right")
        );
        assert!(config.validate_launch_groups().is_ok());
    }

    #[test]
    fn launch_group_names_and_ids_must_be_unique() {
        let mut config = GlobalConfig {
            launch_groups: vec![
                LaunchGroup {
                    revision: 0,
                    environment: None,
                    id: "group-1".to_string(),
                    name: "Farm".to_string(),
                    account_ids: vec!["account-a".to_string()],
                    members: Vec::new(),
                },
                LaunchGroup {
                    revision: 0,
                    environment: None,
                    id: "group-2".to_string(),
                    name: "farm".to_string(),
                    account_ids: vec!["account-b".to_string()],
                    members: Vec::new(),
                },
            ],
            ..GlobalConfig::default()
        };
        config.normalize_launch_groups();
        assert!(config.validate_launch_groups().is_err());

        config.launch_groups[1].name = "副队".to_string();
        config.launch_groups[1].id = "group-1".to_string();
        assert!(config.validate_launch_groups().is_err());
    }

    #[test]
    fn deleting_an_account_removes_it_from_every_group_but_keeps_empty_groups() {
        let mut config = GlobalConfig {
            launch_groups: vec![
                LaunchGroup {
                    revision: 0,
                    environment: None,
                    id: "only".to_string(),
                    name: "单账号组".to_string(),
                    account_ids: vec!["account-a".to_string()],
                    members: Vec::new(),
                },
                LaunchGroup {
                    revision: 0,
                    environment: None,
                    id: "mixed".to_string(),
                    name: "混合组".to_string(),
                    account_ids: vec!["account-a".to_string(), "account-b".to_string()],
                    members: vec![
                        LaunchGroupMember {
                            account_id: "account-a".to_string(),
                            mod_args: Some("-mod a".to_string()),
                            position_preset_id: None,
                            position_configured: true,
                            ..LaunchGroupMember::default()
                        },
                        LaunchGroupMember {
                            account_id: "account-b".to_string(),
                            mod_args: Some(String::new()),
                            position_preset_id: None,
                            position_configured: true,
                            ..LaunchGroupMember::default()
                        },
                    ],
                },
            ],
            ..GlobalConfig::default()
        };

        assert!(config.remove_account_from_launch_groups("ACCOUNT-A"));
        assert_eq!(config.launch_groups.len(), 2);
        assert!(config.launch_groups[0].account_ids.is_empty());
        assert_eq!(
            config.launch_groups[1].account_ids,
            vec!["account-b".to_string()]
        );
        assert_eq!(config.launch_groups[1].members.len(), 1);
        assert_eq!(config.launch_groups[1].members[0].account_id, "account-b");
        assert!(!config.remove_account_from_launch_groups("missing"));
    }

    #[test]
    fn stale_full_save_cannot_reintroduce_a_retired_account() {
        let root = temp_dir("retired_account_stale_save");
        let retired_id = "acount1".to_string();
        let previous = GlobalConfig::default();
        let stale_candidate = GlobalConfig {
            rune_audio_enabled: true,
            rune_audio_target_account: retired_id.clone(),
            keep_battle_net_account_id: Some(retired_id.to_ascii_uppercase()),
            launch_groups: vec![LaunchGroup {
                revision: 0,
                environment: None,
                id: "stale".to_string(),
                name: "陈旧方案".to_string(),
                account_ids: vec![retired_id.clone()],
                members: vec![LaunchGroupMember {
                    account_id: retired_id.clone(),
                    ..LaunchGroupMember::default()
                }],
            }],
            ..GlobalConfig::default()
        };

        let prepared = prepare_global_config_with_retired_accounts(
            root.to_str().unwrap(),
            Some(&previous),
            stale_candidate,
            &[retired_id],
        )
        .unwrap();

        assert!(!prepared.rune_audio_enabled);
        assert!(prepared.rune_audio_target_account.is_empty());
        assert!(prepared.keep_battle_net_account_id.is_none());
        assert!(prepared.launch_groups[0].account_ids.is_empty());
        assert!(prepared.launch_groups[0].members.is_empty());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn favorite_launch_groups_are_ordered_unique_and_must_exist() {
        let mut config = GlobalConfig {
            launch_groups: vec![
                LaunchGroup {
                    revision: 0,
                    environment: None,
                    id: "group-a".to_string(),
                    name: "A".to_string(),
                    account_ids: Vec::new(),
                    members: Vec::new(),
                },
                LaunchGroup {
                    revision: 0,
                    environment: None,
                    id: "group-b".to_string(),
                    name: "B".to_string(),
                    account_ids: Vec::new(),
                    members: Vec::new(),
                },
            ],
            favorite_launch_group_ids: vec![
                " group-b ".to_string(),
                "group-b".to_string(),
                "missing".to_string(),
                "group-a".to_string(),
                " ".to_string(),
            ],
            ..GlobalConfig::default()
        };

        assert!(config.normalize_favorite_launch_group_ids());
        assert_eq!(config.favorite_launch_group_ids, ["group-b", "group-a"]);
    }

    #[test]
    fn user_patch_changes_only_requested_fields_on_the_latest_config() {
        let latest = GlobalConfig {
            theme: "light".to_string(),
            font_scale: "large".to_string(),
            ..GlobalConfig::default()
        };

        let patched = latest
            .apply_user_patch(serde_json::json!({ "theme": "onyx" }))
            .unwrap();

        assert_eq!(patched.theme, "onyx");
        assert_eq!(patched.font_scale, "large");
    }

    #[test]
    fn roster_view_round_trips_and_defaults_to_unspecified_for_legacy_configs() {
        use crate::domain::config::AccountRosterView;

        let mut legacy = serde_json::to_value(GlobalConfig::default()).unwrap();
        legacy
            .as_object_mut()
            .unwrap()
            .remove("account_roster_view");
        let legacy: GlobalConfig = serde_json::from_value(legacy).unwrap();
        assert_eq!(legacy.account_roster_view, None);

        let updated = legacy
            .apply_user_patch(serde_json::json!({ "account_roster_view": "list" }))
            .unwrap();
        let stored = serde_json::to_value(updated).unwrap();
        let reopened: GlobalConfig = serde_json::from_value(stored).unwrap();
        assert_eq!(reopened.account_roster_view, Some(AccountRosterView::List));
    }

    #[test]
    fn user_patch_rejects_unknown_and_server_managed_fields() {
        let config = GlobalConfig::default();

        assert!(config
            .apply_user_patch(serde_json::json!({ "unknown_field": true }))
            .is_err());
        assert!(config
            .apply_user_patch(serde_json::json!({ "accounts_dir": "stale" }))
            .is_err());
    }

    #[test]
    fn enabled_rune_audio_without_an_account_stays_dormant() {
        let config = GlobalConfig {
            rune_audio_enabled: true,
            ..GlobalConfig::default()
        };

        assert!(config
            .resolve_rune_audio_target_account()
            .unwrap()
            .is_none());
    }

    #[test]
    fn disabled_rune_audio_does_not_require_a_target_account() {
        let config = GlobalConfig::default();

        assert!(config
            .resolve_rune_audio_target_account()
            .unwrap()
            .is_none());
    }

    #[test]
    fn external_recognition_requires_no_account_authentication_or_saved_games_path() {
        let root = temp_dir("external_recognition");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("D2R.exe"), []).unwrap();
        let mut config = GlobalConfig {
            cn_game_path: root.to_string_lossy().into_owned(),
            rune_audio_enabled: true,
            rune_audio_target_account: "keep-my-account".into(),
            rune_audio_external_target: Some(crate::domain::config::ExternalAudioTarget {
                edition: "CN".into(),
                mod_name: "LocalAudio".into(),
            }),
            ..GlobalConfig::default()
        };
        assert!(config
            .resolve_rune_audio_target_account()
            .unwrap()
            .is_none());
        config.normalize_rune_audio_configuration();
        assert!(config.rune_audio_enabled);
        assert_eq!(config.rune_audio_target_account, "keep-my-account");
        assert!(!root.join("accounts").exists());
        config.rune_audio_external_target.as_mut().unwrap().mod_name = "../invalid".into();
        assert!(config.resolve_rune_audio_target_account().is_err());
        config.rune_audio_external_target = None;
        assert!(config.resolve_rune_audio_target_account().is_err());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn enabled_rune_audio_requires_an_initialized_account() {
        let accounts_dir = temp_dir("rune_audio_uninitialized_account");
        let account = AccountMeta::new("acount1");
        std::fs::create_dir_all(accounts_dir.join(&account.id)).unwrap();
        AccountManager::save_meta(accounts_dir.to_str().unwrap(), &account).unwrap();

        let config = GlobalConfig {
            accounts_dir: accounts_dir.to_string_lossy().to_string(),
            rune_audio_enabled: true,
            rune_audio_target_account: account.id,
            ..GlobalConfig::default()
        };

        assert!(config.resolve_rune_audio_target_account().is_err());
        let _ = std::fs::remove_dir_all(accounts_dir);
    }

    #[test]
    fn enabled_rune_audio_accepts_an_initialized_account() {
        let accounts_dir = temp_dir("rune_audio_initialized_account");
        let mut account = AccountMeta::new("acount1");
        account.initialized = true;
        std::fs::create_dir_all(accounts_dir.join(&account.id)).unwrap();
        AccountManager::save_meta(accounts_dir.to_str().unwrap(), &account).unwrap();

        let config = GlobalConfig {
            accounts_dir: accounts_dir.to_string_lossy().to_string(),
            rune_audio_enabled: true,
            rune_audio_target_account: account.id.clone(),
            ..GlobalConfig::default()
        };

        let resolved = config.resolve_rune_audio_target_account().unwrap().unwrap();
        assert_eq!(resolved.id, account.id);
        let _ = std::fs::remove_dir_all(accounts_dir);
    }

    #[test]
    fn invalid_rune_audio_configuration_is_disabled() {
        let mut config = GlobalConfig {
            rune_audio_enabled: true,
            rune_audio_target_account: "missing-account".into(),
            ..GlobalConfig::default()
        };

        assert!(config.normalize_rune_audio_configuration());
        assert!(!config.rune_audio_enabled);
    }

    #[test]
    fn empty_recognition_selection_preserves_common_enablement_after_normalization() {
        let mut config = GlobalConfig {
            rune_audio_enabled: true,
            ..Default::default()
        };
        config.normalize_rune_audio_configuration();
        assert!(config.rune_audio_enabled);
        assert!(config
            .resolve_rune_audio_target_account()
            .unwrap()
            .is_none());
    }

    #[test]
    fn migrating_saved_schemes_keeps_an_original_backup_and_current_public_settings() {
        let root = temp_dir("shared_scheme_migration");
        let mut raw = serde_json::to_value(GlobalConfig::default()).unwrap();
        raw["agent_delay_secs"] = serde_json::json!(4.5);
        raw["launch_groups"] = serde_json::json!([{
            "id": "daily", "name": "daily", "account_ids": ["a"],
            "members": [{"account_id": "a", "snapshot": {
                "game_settings": {"Quality": 1}, "position": null, "region": "KR", "language": null, "voicelanguage": null
            }}],
            "environment": {
                "settings": {"rune_audio_enabled": false, "rune_audio_target_account": "a", "agent_delay_secs": 9},
                "room": {"enabled": false, "primary_account_id": "a", "follower_account_ids": ["b"], "next_sequence": 1},
                "layout": null
            }
        }]);
        let content = serde_json::to_string_pretty(&raw).unwrap();
        std::fs::write(root.join("global_config.json"), &content).unwrap();
        let loaded = GlobalConfig::load(root.to_str().unwrap()).unwrap();
        assert_eq!(loaded.agent_delay_secs, 4.5);
        assert_eq!(
            loaded.launch_groups[0]
                .environment
                .as_ref()
                .unwrap()
                .schema_version,
            crate::domain::launch_scheme::SCHEME_SCHEMA_VERSION
        );
        assert!(loaded.launch_groups[0].members[0]
            .snapshot
            .as_ref()
            .unwrap()
            .game_settings
            .is_empty());
        let backup = root.join("global_config.before-saved-layout-schemes.json");
        assert_eq!(std::fs::read_to_string(&backup).unwrap(), content);
        GlobalConfig::load(root.to_str().unwrap()).unwrap();
        assert_eq!(std::fs::read_to_string(&backup).unwrap(), content);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn missing_tracking_categories_use_the_full_default_catalog() {
        let mut value = serde_json::to_value(GlobalConfig::default()).unwrap();
        value
            .as_object_mut()
            .unwrap()
            .remove("rune_audio_tracked_categories");

        let config: GlobalConfig = serde_json::from_value(value).unwrap();

        assert_eq!(
            config.rune_audio_tracked_categories,
            crate::rune_audio::item_catalog::default_tracked_categories()
        );
    }

    #[test]
    fn missing_minimum_rune_number_records_all_runes_for_backward_compatibility() {
        let mut value = serde_json::to_value(GlobalConfig::default()).unwrap();
        value
            .as_object_mut()
            .unwrap()
            .remove("rune_audio_min_rune_number");

        let config: GlobalConfig = serde_json::from_value(value).unwrap();

        assert_eq!(config.rune_audio_min_rune_number, 1);
    }

    #[test]
    fn minimum_rune_number_is_normalized_to_the_protocol_range() {
        let mut below = GlobalConfig {
            rune_audio_min_rune_number: 0,
            ..GlobalConfig::default()
        };
        assert!(below.normalize_rune_audio_configuration());
        assert_eq!(below.rune_audio_min_rune_number, 1);

        let mut above = GlobalConfig {
            rune_audio_min_rune_number: 99,
            ..GlobalConfig::default()
        };
        assert!(above.normalize_rune_audio_configuration());
        assert_eq!(above.rune_audio_min_rune_number, 33);
    }

    #[test]
    fn missing_detailed_item_filters_preserve_legacy_recording_behavior() {
        let mut value = serde_json::to_value(GlobalConfig::default()).unwrap();
        let object = value.as_object_mut().unwrap();
        object.remove("rune_audio_min_gem_level");
        object.remove("rune_audio_tracked_charm_codes");

        let config: GlobalConfig = serde_json::from_value(value).unwrap();

        assert_eq!(config.rune_audio_min_gem_level, 1);
        assert_eq!(
            config.rune_audio_tracked_charm_codes,
            crate::rune_audio::item_catalog::default_tracked_charm_codes()
        );
    }

    #[test]
    fn detailed_item_filters_are_normalized() {
        let mut config = GlobalConfig {
            rune_audio_min_gem_level: 99,
            rune_audio_tracked_charm_codes: vec![
                " CM3 ".to_string(),
                "unknown".to_string(),
                "cm1".to_string(),
            ],
            ..GlobalConfig::default()
        };

        assert!(config.normalize_rune_audio_configuration());
        assert_eq!(config.rune_audio_min_gem_level, 5);
        assert_eq!(config.rune_audio_tracked_charm_codes, ["cm1", "cm3"]);
    }

    #[test]
    fn tracking_categories_are_normalized_before_use() {
        let mut config = GlobalConfig {
            rune_audio_tracked_categories: vec![
                " keys ".to_string(),
                "unknown".to_string(),
                "runes".to_string(),
                "KEYS".to_string(),
            ],
            ..GlobalConfig::default()
        };

        assert!(config.normalize_rune_audio_configuration());
        assert_eq!(config.rune_audio_tracked_categories, ["runes", "keys"]);
    }

    #[test]
    fn legacy_overlay_switch_is_split_without_changing_user_intent() {
        for enabled in [false, true] {
            let root = temp_dir(if enabled {
                "legacy_overlay_enabled"
            } else {
                "legacy_overlay_disabled"
            });
            let mut legacy = serde_json::to_value(GlobalConfig::default()).unwrap();
            let object = legacy.as_object_mut().unwrap();
            object.insert("version".to_string(), serde_json::json!(5));
            object.insert("enable_overlay".to_string(), serde_json::json!(enabled));
            object.remove("enable_tz_overlay");
            object.remove("enable_stats_overlay");
            object.remove("installed_optional_modules");
            std::fs::write(
                root.join("global_config.json"),
                serde_json::to_vec_pretty(&legacy).unwrap(),
            )
            .unwrap();

            let config = GlobalConfig::load(root.to_str().unwrap()).unwrap();

            assert_eq!(config.version, CURRENT_CONFIG_VERSION);
            assert_eq!(config.enable_tz_overlay, enabled);
            assert_eq!(config.enable_stats_overlay, enabled);
            assert_eq!(config.enable_overlay, enabled);

            let saved: serde_json::Value =
                serde_json::from_slice(&std::fs::read(root.join("global_config.json")).unwrap())
                    .unwrap();
            assert_eq!(saved["enable_tz_overlay"], enabled);
            assert_eq!(saved["enable_stats_overlay"], enabled);
            let _ = std::fs::remove_dir_all(root);
        }
    }

    #[test]
    fn legacy_paths_are_migrated_to_the_detected_edition() {
        let root = temp_dir("legacy_region_path_migration");
        let mut legacy = serde_json::to_value(GlobalConfig::default()).unwrap();
        let object = legacy.as_object_mut().unwrap();
        object.remove("cn_game_path");
        object.remove("cn_saved_games_path");
        object.remove("cn_battle_net_path");
        object.remove("global_game_path");
        object.remove("global_saved_games_path");
        object.insert("version".to_string(), serde_json::json!(1));
        object.insert("game_path".to_string(), serde_json::json!(r"D:\Games\D2R"));
        object.insert(
            "battle_net_path".to_string(),
            serde_json::json!(r"D:\Battle.net\Battle.net.exe"),
        );
        object.insert(
            "saved_games_path".to_string(),
            serde_json::json!(r"C:\Users\Tester\Saved Games\Diablo II Resurrected"),
        );
        std::fs::write(
            root.join("global_config.json"),
            serde_json::to_string_pretty(&legacy).unwrap(),
        )
        .unwrap();

        let config = GlobalConfig::load(root.to_str().unwrap()).unwrap();

        assert_eq!(config.version, CURRENT_CONFIG_VERSION);
        assert!(config.cn_game_path.is_empty());
        assert!(config.cn_battle_net_path.is_empty());
        assert_eq!(config.global_game_path, r"D:\Games\D2R");
        assert_eq!(
            config.global_saved_games_path,
            r"C:\Users\Tester\Saved Games\Diablo II Resurrected"
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn legacy_cn_paths_keep_the_single_battle_net_executable() {
        let root = temp_dir("legacy_cn_battle_net_path");
        let config_path = root.join("global_config.json");
        let mut legacy = serde_json::to_value(GlobalConfig::default()).unwrap();
        let object = legacy.as_object_mut().unwrap();
        object.remove("cn_game_path");
        object.remove("cn_saved_games_path");
        object.remove("cn_battle_net_path");
        object.remove("global_game_path");
        object.remove("global_saved_games_path");
        object.insert("version".to_string(), serde_json::json!(1));
        object.insert(
            "game_path".to_string(),
            serde_json::json!(r"D:\Games\D2R-CN"),
        );
        object.insert(
            "battle_net_path".to_string(),
            serde_json::json!(r"C:\Battle.net\Battle.net.exe"),
        );
        object.insert(
            "saved_games_path".to_string(),
            serde_json::json!(r"C:\Users\Tester\Saved Games\Diablo II Resurrected (CN)"),
        );
        std::fs::write(&config_path, serde_json::to_vec_pretty(&legacy).unwrap()).unwrap();

        let config = GlobalConfig::load(root.to_str().unwrap()).unwrap();
        let persisted: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&config_path).unwrap()).unwrap();

        assert_eq!(config.cn_battle_net_path, r"C:\Battle.net\Battle.net.exe");
        assert_eq!(config.cn_game_path, r"D:\Games\D2R-CN");
        assert!(config.global_game_path.is_empty());
        assert!(persisted.get("battle_net_path").is_none());
        assert!(persisted.get("global_battle_net_path").is_none());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn ambiguous_custom_legacy_paths_are_preserved_for_user_confirmation() {
        let root = temp_dir("ambiguous_legacy_region_path");
        let config_path = root.join("global_config.json");
        let mut legacy = serde_json::to_value(GlobalConfig {
            first_run_complete: true,
            theme: "onyx".to_string(),
            auto_close_browser: false,
            ..GlobalConfig::default()
        })
        .unwrap();
        let object = legacy.as_object_mut().unwrap();
        for key in [
            "cn_game_path",
            "cn_saved_games_path",
            "cn_battle_net_path",
            "global_game_path",
            "global_saved_games_path",
        ] {
            object.remove(key);
        }
        object.insert("version".to_string(), serde_json::json!(1));
        object.insert("game_path".to_string(), serde_json::json!(r"D:\Games\D2R"));
        object.insert(
            "battle_net_path".to_string(),
            serde_json::json!(r"D:\Battle.net\Battle.net.exe"),
        );
        object.insert(
            "saved_games_path".to_string(),
            serde_json::json!(r"D:\Saves\D2R"),
        );
        std::fs::write(&config_path, serde_json::to_vec_pretty(&legacy).unwrap()).unwrap();

        let config = GlobalConfig::load(root.to_str().unwrap()).unwrap();

        assert!(!config.first_run_complete);
        assert!(config.cn_game_path.is_empty());
        assert!(config.global_game_path.is_empty());
        assert_eq!(config.theme, "onyx");
        assert!(!config.auto_close_browser);
        assert_eq!(
            config.legacy_path_migration,
            Some(LegacyPathMigration {
                game_path: r"D:\Games\D2R".to_string(),
                saved_games_path: r"D:\Saves\D2R".to_string(),
                battle_net_path: r"D:\Battle.net\Battle.net.exe".to_string(),
            })
        );
        assert!(config.save(root.to_str().unwrap()).is_err());
        let preserved: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&config_path).unwrap()).unwrap();
        assert_eq!(preserved["version"], 1);
        assert_eq!(preserved["saved_games_path"], r"D:\Saves\D2R");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn steam_only_configuration_keeps_setup_complete_after_restart() {
        let root = temp_dir("steam_only_setup");
        let config = GlobalConfig {
            accounts_dir: root.join("accounts").to_string_lossy().to_string(),
            steam_path: root.join("Steam").to_string_lossy().to_string(),
            first_run_complete: true,
            ..GlobalConfig::default()
        };
        config.save(root.to_str().unwrap()).unwrap();
        let loaded = GlobalConfig::load(root.to_str().unwrap()).unwrap();
        assert!(loaded.first_run_complete);
        assert_eq!(loaded.steam_path, config.steam_path);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn load_recovers_account_transaction_before_normalizing_rune_audio_target() {
        let root = temp_dir("rune_audio_after_account_recovery");
        let accounts = root.join("accounts");
        let backup = accounts.join("acount1.bak");
        let staged = accounts.join("acount1.tmp");
        std::fs::create_dir_all(&backup).unwrap();
        std::fs::create_dir_all(&staged).unwrap();
        let mut account = AccountMeta::new("acount1");
        account.initialized = true;
        std::fs::write(
            backup.join("account.json"),
            serde_json::to_vec_pretty(&account).unwrap(),
        )
        .unwrap();
        let config = GlobalConfig {
            accounts_dir: accounts.to_string_lossy().to_string(),
            first_run_complete: true,
            rune_audio_enabled: true,
            rune_audio_target_account: account.id,
            installed_optional_modules: vec![
                OPTIONAL_MODULE_OVERLAYS.to_string(),
                OPTIONAL_MODULE_AUTOMATION.to_string(),
            ],
            ..GlobalConfig::default()
        };
        config.save(root.to_str().unwrap()).unwrap();

        let loaded = GlobalConfig::load(root.to_str().unwrap()).unwrap();

        assert!(loaded.rune_audio_enabled);
        assert!(accounts.join("acount1").is_dir());
        assert!(!backup.exists());
        assert!(!staged.exists());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn ambiguous_legacy_battle_net_path_is_returned_for_confirmation() {
        let mut legacy = serde_json::to_value(GlobalConfig::default()).unwrap();
        let object = legacy.as_object_mut().unwrap();
        object.remove("cn_battle_net_path");
        object.insert(
            "battle_net_path".to_string(),
            serde_json::json!(r"C:\Battle.net\Battle.net.exe"),
        );
        object.insert(
            "cn_game_path".to_string(),
            serde_json::json!(r"C:\Games\D2R-CN"),
        );
        object.insert(
            "cn_saved_games_path".to_string(),
            serde_json::json!(r"C:\Saves\D2R-CN"),
        );
        object.insert(
            "global_game_path".to_string(),
            serde_json::json!(r"D:\Games\D2R-Global"),
        );
        object.insert(
            "global_saved_games_path".to_string(),
            serde_json::json!(r"D:\Saves\D2R-Global"),
        );

        let migration = GlobalConfig::migrate_legacy_battle_net_paths(&mut legacy);
        assert!(legacy.get("battle_net_path").is_some());
        let config: GlobalConfig = serde_json::from_value(legacy).unwrap();

        assert!(config.cn_battle_net_path.is_empty());
        assert_eq!(
            migration.pending_path.as_deref(),
            Some(r"C:\Battle.net\Battle.net.exe")
        );
    }

    #[test]
    fn mixed_legacy_and_empty_new_keys_fill_the_new_profile() {
        let root = temp_dir("mixed_empty_new_keys");
        let config_path = root.join("global_config.json");
        let mut mixed = serde_json::to_value(GlobalConfig::default()).unwrap();
        let object = mixed.as_object_mut().unwrap();
        object.insert("version".to_string(), serde_json::json!(1));
        object.insert(
            "game_path".to_string(),
            serde_json::json!(r"D:\Games\D2R-CN"),
        );
        object.insert(
            "saved_games_path".to_string(),
            serde_json::json!(r"C:\Users\Tester\Saved Games\Diablo II Resurrected (CN)"),
        );
        object.insert(
            "battle_net_path".to_string(),
            serde_json::json!(r"C:\Battle.net\Battle.net.exe"),
        );
        std::fs::write(&config_path, serde_json::to_vec_pretty(&mixed).unwrap()).unwrap();

        let config = GlobalConfig::load(root.to_str().unwrap()).unwrap();
        let persisted: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&config_path).unwrap()).unwrap();

        assert_eq!(config.cn_game_path, r"D:\Games\D2R-CN");
        assert_eq!(config.cn_battle_net_path, r"C:\Battle.net\Battle.net.exe");
        assert!(config.legacy_path_migration.is_none());
        assert!(persisted.get("game_path").is_none());
        assert!(persisted.get("battle_net_path").is_none());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn conflicting_mixed_paths_stay_pending_instead_of_dropping_the_legacy_value() {
        let root = temp_dir("mixed_conflicting_keys");
        let config_path = root.join("global_config.json");
        let mut mixed = serde_json::to_value(GlobalConfig {
            global_game_path: r"E:\Current\D2R".to_string(),
            global_saved_games_path: r"C:\Users\Tester\Saved Games\Diablo II Resurrected"
                .to_string(),
            ..GlobalConfig::default()
        })
        .unwrap();
        let object = mixed.as_object_mut().unwrap();
        object.insert("version".to_string(), serde_json::json!(1));
        object.insert("game_path".to_string(), serde_json::json!(r"D:\Legacy\D2R"));
        object.insert(
            "saved_games_path".to_string(),
            serde_json::json!(r"C:\Users\Tester\Saved Games\Diablo II Resurrected"),
        );
        std::fs::write(&config_path, serde_json::to_vec_pretty(&mixed).unwrap()).unwrap();

        let config = GlobalConfig::load(root.to_str().unwrap()).unwrap();
        let preserved: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&config_path).unwrap()).unwrap();

        assert_eq!(config.global_game_path, r"E:\Current\D2R");
        assert_eq!(
            config
                .legacy_path_migration
                .as_ref()
                .map(|candidate| candidate.game_path.as_str()),
            Some(r"D:\Legacy\D2R")
        );
        assert_eq!(preserved["game_path"], r"D:\Legacy\D2R");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn version_three_global_battle_net_path_is_removed_on_load() {
        let root = temp_dir("remove_global_battle_net_path");
        let config_path = root.join("global_config.json");
        let mut legacy = serde_json::to_value(GlobalConfig::default()).unwrap();
        let object = legacy.as_object_mut().unwrap();
        object.insert("version".to_string(), serde_json::json!(3));
        object.insert(
            "cn_battle_net_path".to_string(),
            serde_json::json!(r"C:\Battle.net-CN\Battle.net.exe"),
        );
        object.insert(
            "global_battle_net_path".to_string(),
            serde_json::json!(r"D:\Battle.net\Battle.net.exe"),
        );
        std::fs::write(&config_path, serde_json::to_vec_pretty(&legacy).unwrap()).unwrap();

        let config = GlobalConfig::load(root.to_str().unwrap()).unwrap();
        let persisted: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&config_path).unwrap()).unwrap();

        assert_eq!(config.version, CURRENT_CONFIG_VERSION);
        assert_eq!(
            config.cn_battle_net_path,
            r"C:\Battle.net-CN\Battle.net.exe"
        );
        assert!(persisted.get("global_battle_net_path").is_none());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn config_save_rotates_the_previous_primary_into_a_backup() {
        let root = temp_dir("global_config_backup_rotation");
        let first = GlobalConfig {
            theme: "light".to_string(),
            ..GlobalConfig::default()
        };
        first.save(root.to_str().unwrap()).unwrap();
        let second = GlobalConfig {
            theme: "onyx".to_string(),
            ..first.clone()
        };
        second.save(root.to_str().unwrap()).unwrap();

        let primary: GlobalConfig =
            serde_json::from_slice(&std::fs::read(root.join("global_config.json")).unwrap())
                .unwrap();
        let backup: GlobalConfig =
            serde_json::from_slice(&std::fs::read(root.join("global_config.json.bak")).unwrap())
                .unwrap();
        assert_eq!(primary.theme, "onyx");
        assert_eq!(backup.theme, "light");
        assert!(!root.join("global_config.json.tmp").exists());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn malformed_primary_recovers_the_last_good_backup_and_archives_the_bad_file() {
        let root = temp_dir("malformed_primary_recovery");
        let first = GlobalConfig {
            theme: "light".to_string(),
            ..GlobalConfig::default()
        };
        first.save(root.to_str().unwrap()).unwrap();
        GlobalConfig {
            theme: "onyx".to_string(),
            ..first
        }
        .save(root.to_str().unwrap())
        .unwrap();
        std::fs::write(root.join("global_config.json"), "{broken").unwrap();

        let recovered = GlobalConfig::load(root.to_str().unwrap()).unwrap();

        assert_eq!(recovered.theme, "light");
        assert!(root.join("global_config.json.bak").is_file());
        let corrupt = std::fs::read_dir(&root)
            .unwrap()
            .flatten()
            .map(|entry| entry.path())
            .find(|path| {
                path.file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.starts_with("global_config.corrupt-"))
            })
            .unwrap();
        assert_eq!(std::fs::read_to_string(corrupt).unwrap(), "{broken");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn wrong_field_type_also_recovers_from_the_last_good_backup() {
        let root = temp_dir("wrong_field_type_recovery");
        let first = GlobalConfig::default();
        first.save(root.to_str().unwrap()).unwrap();
        GlobalConfig {
            theme: "onyx".to_string(),
            ..first
        }
        .save(root.to_str().unwrap())
        .unwrap();
        let mut invalid: serde_json::Value =
            serde_json::from_slice(&std::fs::read(root.join("global_config.json")).unwrap())
                .unwrap();
        invalid["enable_overlay"] = serde_json::json!("not-a-boolean");
        std::fs::write(
            root.join("global_config.json"),
            serde_json::to_vec_pretty(&invalid).unwrap(),
        )
        .unwrap();

        let recovered = GlobalConfig::load(root.to_str().unwrap()).unwrap();

        assert_eq!(recovered.theme, GlobalConfig::default().theme);
        assert!(std::fs::read_dir(&root).unwrap().flatten().any(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .starts_with("global_config.corrupt-")
        }));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn corrupt_primary_without_a_backup_fails_closed_and_stays_untouched() {
        let root = temp_dir("corrupt_without_backup");
        let config_path = root.join("global_config.json");
        std::fs::write(&config_path, "{broken").unwrap();

        assert!(GlobalConfig::load(root.to_str().unwrap()).is_err());
        assert_eq!(std::fs::read_to_string(&config_path).unwrap(), "{broken");
        assert!(!root.join("global_config.json.bak").exists());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn wrong_legacy_path_type_fails_closed_instead_of_becoming_an_empty_path() {
        let root = temp_dir("wrong_legacy_path_type");
        let config_path = root.join("global_config.json");
        let invalid = serde_json::json!({
            "version": 1,
            "game_path": 42,
            "saved_games_path": r"C:\Saved Games\Diablo II Resurrected",
            "battle_net_path": r"C:\Battle.net\Battle.net.exe",
            "program_data_agent_path": r"C:\ProgramData\Battle.net\Agent",
            "app_data_roaming_bnet_path": r"C:\Roaming\Battle.net",
            "accounts_dir": r"C:\D2RHub\accounts",
            "first_run_complete": true
        });
        let bytes = serde_json::to_vec_pretty(&invalid).unwrap();
        std::fs::write(&config_path, &bytes).unwrap();

        assert!(GlobalConfig::load(root.to_str().unwrap()).is_err());
        assert_eq!(std::fs::read(&config_path).unwrap(), bytes);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn completed_marker_without_any_game_path_returns_to_setup_without_losing_settings() {
        let root = temp_dir("completed_without_game_path");
        let config_path = root.join("global_config.json");
        let broken = GlobalConfig {
            first_run_complete: true,
            theme: "onyx".to_string(),
            font_scale: "large".to_string(),
            ..GlobalConfig::default()
        };
        std::fs::write(&config_path, serde_json::to_vec_pretty(&broken).unwrap()).unwrap();

        let loaded = GlobalConfig::load(root.to_str().unwrap()).unwrap();

        assert!(!loaded.first_run_complete);
        assert_eq!(loaded.theme, "onyx");
        assert_eq!(loaded.font_scale, "large");
        let persisted: GlobalConfig =
            serde_json::from_slice(&std::fs::read(&config_path).unwrap()).unwrap();
        assert!(!persisted.first_run_complete);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn missing_primary_is_restored_from_the_last_good_backup() {
        let root = temp_dir("missing_primary_recovery");
        let first = GlobalConfig {
            theme: "light".to_string(),
            ..GlobalConfig::default()
        };
        first.save(root.to_str().unwrap()).unwrap();
        GlobalConfig {
            theme: "onyx".to_string(),
            ..first
        }
        .save(root.to_str().unwrap())
        .unwrap();
        std::fs::remove_file(root.join("global_config.json")).unwrap();

        let recovered = GlobalConfig::load(root.to_str().unwrap()).unwrap();

        assert_eq!(recovered.theme, "light");
        assert!(root.join("global_config.json").is_file());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn synced_staging_file_wins_when_save_was_interrupted_after_primary_rotation() {
        let root = temp_dir("interrupted_after_primary_rotation");
        let original = GlobalConfig {
            theme: "light".to_string(),
            ..GlobalConfig::default()
        };
        original.save(root.to_str().unwrap()).unwrap();
        let latest = GlobalConfig {
            theme: "onyx".to_string(),
            ..original
        };
        std::fs::write(
            root.join("global_config.json.tmp"),
            serde_json::to_vec_pretty(&latest).unwrap(),
        )
        .unwrap();
        std::fs::rename(
            root.join("global_config.json"),
            root.join("global_config.json.bak"),
        )
        .unwrap();

        let recovered = GlobalConfig::load(root.to_str().unwrap()).unwrap();

        assert_eq!(recovered.theme, "onyx");
        assert!(root.join("global_config.json").is_file());
        assert!(!root.join("global_config.json.tmp").exists());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn unreadable_backup_without_a_primary_fails_closed_instead_of_returning_defaults() {
        let root = temp_dir("unreadable_backup_only");
        let backup = root.join("global_config.json.bak");
        std::fs::write(&backup, "{broken-backup").unwrap();

        assert!(GlobalConfig::load(root.to_str().unwrap()).is_err());
        assert_eq!(std::fs::read_to_string(&backup).unwrap(), "{broken-backup");
        assert!(!root.join("global_config.json").exists());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn one_damaged_launch_preference_preserves_the_other_accounts_and_settings() {
        let root = temp_dir("damaged-optional-launch-preferences");
        let mut raw = serde_json::to_value(GlobalConfig::default()).unwrap();
        raw["global_game_path"] = "D:/Games/D2R".into();
        raw["global_saved_games_path"] = serde_json::json!([]);
        raw["window_layouts"] = serde_json::json!([{"id": "damaged"}]);
        raw["launch_groups"] = serde_json::json!([
            {"id":"first","name":"First","account_ids":["acount1"]},
            {"id":"second","name":"Second","environment":42,"members":[{"account_id":"acount2","fps":"broken"}]}
        ]);
        let saved = serde_json::to_vec(&raw).unwrap();
        std::fs::write(root.join("global_config.json"), &saved).unwrap();
        let loaded = GlobalConfig::load(root.to_str().unwrap()).unwrap();
        assert_eq!(loaded.global_game_path, "D:/Games/D2R");
        assert!(loaded.global_saved_games_path.is_empty() && loaded.window_layouts.is_empty());
        assert_eq!(loaded.launch_groups[0].account_ids, ["acount1"]);
        assert_eq!(loaded.launch_groups[1].account_ids, ["acount2"]);
        assert!(loaded.launch_groups[1].environment.is_none());
        assert!(std::fs::read_dir(&root).unwrap().flatten().any(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .starts_with("global_config.corrupt-")
                && std::fs::read(entry.path()).unwrap() == saved
        }));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn future_config_version_fails_closed_even_when_an_older_backup_exists() {
        let root = temp_dir("future_version");
        let first = GlobalConfig::default();
        first.save(root.to_str().unwrap()).unwrap();
        GlobalConfig {
            theme: "onyx".to_string(),
            ..first
        }
        .save(root.to_str().unwrap())
        .unwrap();
        let config_path = root.join("global_config.json");
        let mut future: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&config_path).unwrap()).unwrap();
        future["version"] = serde_json::json!(CURRENT_CONFIG_VERSION + 1);
        future["future_only_setting"] = serde_json::json!("must-survive");
        std::fs::write(&config_path, serde_json::to_vec_pretty(&future).unwrap()).unwrap();

        assert!(GlobalConfig::load(root.to_str().unwrap()).is_err());
        let preserved: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&config_path).unwrap()).unwrap();
        assert_eq!(preserved["version"], CURRENT_CONFIG_VERSION + 1);
        assert_eq!(preserved["future_only_setting"], "must-survive");
        assert!(root.join("global_config.json.bak").is_file());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn v6_launch_groups_load_unchanged_and_gain_the_v7_member_field() {
        let root = temp_dir("v6_launch_groups");
        let config_path = root.join("global_config.json");
        let mut legacy = serde_json::to_value(GlobalConfig::default()).unwrap();
        legacy["version"] = serde_json::json!(6);
        legacy["launch_groups"] = serde_json::json!([{
            "id": "legacy-plan",
            "name": "旧多选",
            "account_ids": ["acount1", "acount2"]
        }]);
        std::fs::write(&config_path, serde_json::to_vec_pretty(&legacy).unwrap()).unwrap();

        let loaded = GlobalConfig::load(root.to_str().unwrap()).unwrap();

        assert_eq!(loaded.version, CURRENT_CONFIG_VERSION);
        assert_eq!(loaded.launch_groups.len(), 1);
        assert_eq!(loaded.launch_groups[0].account_ids, ["acount1", "acount2"]);
        assert!(loaded.launch_groups[0].members.is_empty());
        let persisted: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&config_path).unwrap()).unwrap();
        assert_eq!(persisted["version"], CURRENT_CONFIG_VERSION);
        assert_eq!(
            persisted["launch_groups"][0]["members"],
            serde_json::json!([])
        );

        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn v7_scheme_members_migrate_to_v8_without_inventing_graphics_overrides() {
        let root = temp_dir("v7_launch_scheme_graphics");
        let config_path = root.join("global_config.json");
        let mut legacy = serde_json::to_value(GlobalConfig::default()).unwrap();
        legacy["version"] = serde_json::json!(7);
        legacy["launch_groups"] = serde_json::json!([{
            "id": "legacy-scheme",
            "name": "旧方案",
            "account_ids": ["acount1"],
            "members": [{
                "account_id": "acount1",
                "mod_args": "-mod legacy",
                "position_preset_id": null,
                "position_configured": true
            }]
        }]);
        std::fs::write(&config_path, serde_json::to_vec_pretty(&legacy).unwrap()).unwrap();

        let loaded = GlobalConfig::load(root.to_str().unwrap()).unwrap();
        let member = &loaded.launch_groups[0].members[0];
        assert_eq!(loaded.version, CURRENT_CONFIG_VERSION);
        assert!(!member.graphics_configured);
        assert_eq!(member.resolution, None);
        assert_eq!(member.fps, None);

        let persisted: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&config_path).unwrap()).unwrap();
        assert_eq!(persisted["version"], CURRENT_CONFIG_VERSION);
        assert_eq!(
            persisted["launch_groups"][0]["members"][0]["graphics_configured"],
            false
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn released_v0_9_8_v8_fixture_migrates_without_losing_user_settings() {
        let root = temp_dir("released_v0_9_8_v8_fixture");
        let config_path = root.join("global_config.json");
        std::fs::write(
            &config_path,
            include_bytes!("fixtures/v0.9.8-global-config-v8.json"),
        )
        .unwrap();

        let loaded = GlobalConfig::load(root.to_str().unwrap()).unwrap();

        assert_eq!(loaded.version, CURRENT_CONFIG_VERSION);
        assert_eq!(loaded.theme, "onyx");
        assert_eq!(loaded.theme_overlay, "light");
        assert_eq!(loaded.app_language, "en-US");
        assert_eq!(loaded.overlay_opacity, 88);
        assert_eq!(loaded.main_opacity, 92);
        assert_eq!(loaded.rune_audio_min_rune_number, 20);
        assert_eq!(loaded.rune_audio_tracked_categories, ["runes", "charms"]);
        assert_eq!(loaded.launch_groups.len(), 1);
        assert_eq!(
            loaded.launch_groups[0].members[0].resolution.as_deref(),
            Some("1920x1080")
        );
        assert_eq!(loaded.launch_groups[0].members[0].fps, Some(60));
        assert!(loaded.favorite_launch_group_ids.is_empty());

        let persisted: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&config_path).unwrap()).unwrap();
        assert_eq!(persisted["version"], CURRENT_CONFIG_VERSION);
        assert_eq!(persisted["theme"], "onyx");
        assert_eq!(persisted["launch_groups"][0]["members"][0]["fps"], 60);
        assert_eq!(
            persisted["favorite_launch_group_ids"],
            serde_json::json!([])
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn same_version_branch_extensions_survive_unrelated_patch_and_full_save() {
        let root = temp_dir("same_version_branch_extensions");
        let config_path = root.join("global_config.json");
        let room_extension = serde_json::json!({
            "enabled": true,
            "primary_account_id": "account-a",
            "follower_account_ids": ["account-b"],
            "shortcut": "Ctrl+Alt+R",
            "name_prefix": "run-",
            "next_sequence": 17,
            "strategy_version": 6,
            "standard_flow": {
                "character_delay_ms": 10,
                "ui_profile": { "create_tab": { "x": 730, "y": 20 } }
            }
        });
        let standby_extension = serde_json::json!(["account-b"]);
        let mut branch_config = serde_json::to_value(GlobalConfig::default()).unwrap();
        branch_config["version"] = serde_json::json!(CURRENT_CONFIG_VERSION);
        branch_config["room_rotation"] = room_extension.clone();
        branch_config["standby_account_ids"] = standby_extension.clone();
        std::fs::write(
            &config_path,
            serde_json::to_vec_pretty(&branch_config).unwrap(),
        )
        .unwrap();

        let loaded = GlobalConfig::load(root.to_str().unwrap()).unwrap();
        assert_eq!(
            loaded.preserved_unknown_fields["room_rotation"],
            room_extension
        );
        assert_eq!(
            loaded.preserved_unknown_fields["standby_account_ids"],
            standby_extension
        );

        let patched = loaded
            .apply_user_patch(serde_json::json!({ "theme": "onyx" }))
            .unwrap();
        assert_eq!(
            patched.preserved_unknown_fields,
            loaded.preserved_unknown_fields
        );

        // Simulate a typed frontend that sends only fields it understands. The
        // backend policy must restore opaque fields from the latest snapshot.
        let mut frontend_candidate = patched;
        frontend_candidate.preserved_unknown_fields.clear();
        frontend_candidate.preserved_unknown_fields.insert(
            "untrusted_extension".to_string(),
            serde_json::json!({ "enabled": true }),
        );
        let prepared =
            prepare_global_config(root.to_str().unwrap(), Some(&loaded), frontend_candidate)
                .unwrap();
        prepared.save(root.to_str().unwrap()).unwrap();
        let persisted: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&config_path).unwrap()).unwrap();

        assert_eq!(persisted["room_rotation"], room_extension);
        assert_eq!(persisted["standby_account_ids"], standby_extension);
        assert_eq!(persisted["theme"], "onyx");
        assert!(persisted.get("untrusted_extension").is_none());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn real_v1_shape_migrates_without_requiring_modern_fields() {
        let root = temp_dir("real_v1_shape");
        let config_path = root.join("global_config.json");
        let legacy = serde_json::json!({
            "version": 1,
            "battle_net_path": r"C:\Battle.net\Battle.net.exe",
            "game_path": r"D:\Games\D2R-CN",
            "saved_games_path": r"C:\Users\Tester\Saved Games\Diablo II Resurrected (CN)",
            "program_data_agent_path": r"C:\ProgramData\Battle.net\Agent",
            "app_data_roaming_bnet_path": r"C:\Users\Tester\AppData\Roaming\Battle.net",
            "accounts_dir": r"D:\Portable\config\accounts",
            "first_run_complete": true,
            "theme": "onyx",
            "enable_overlay": false,
            "ocr_enabled": true,
            "ocr_target_account": "acount1"
        });
        std::fs::write(&config_path, serde_json::to_vec_pretty(&legacy).unwrap()).unwrap();

        let config = GlobalConfig::load(root.to_str().unwrap()).unwrap();

        assert_eq!(config.version, CURRENT_CONFIG_VERSION);
        assert_eq!(config.cn_game_path, r"D:\Games\D2R-CN");
        assert_eq!(config.cn_battle_net_path, r"C:\Battle.net\Battle.net.exe");
        assert_eq!(config.theme, "onyx");
        assert!(!config.enable_tz_overlay);
        assert!(!config.enable_stats_overlay);
        assert!(config.legacy_path_migration.is_none());
        let persisted: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&config_path).unwrap()).unwrap();
        assert!(persisted.get("game_path").is_none());
        assert!(persisted.get("ocr_enabled").is_none());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn hypothetical_v2_single_path_shape_uses_the_same_safe_migration() {
        let root = temp_dir("v2_single_path_shape");
        let config_path = root.join("global_config.json");
        let legacy = serde_json::json!({
            "version": 2,
            "battle_net_path": r"C:\Battle.net\Battle.net.exe",
            "game_path": r"D:\Games\D2R-Global",
            "saved_games_path": r"C:\Users\Tester\Saved Games\Diablo II Resurrected",
            "program_data_agent_path": r"C:\ProgramData\Battle.net\Agent",
            "app_data_roaming_bnet_path": r"C:\Roaming\Battle.net",
            "accounts_dir": r"D:\Portable\config\accounts",
            "first_run_complete": true
        });
        std::fs::write(&config_path, serde_json::to_vec_pretty(&legacy).unwrap()).unwrap();

        let config = GlobalConfig::load(root.to_str().unwrap()).unwrap();

        assert_eq!(config.version, CURRENT_CONFIG_VERSION);
        assert_eq!(config.global_game_path, r"D:\Games\D2R-Global");
        assert!(config.cn_game_path.is_empty());
        assert!(config.cn_battle_net_path.is_empty());
        assert!(config.legacy_path_migration.is_none());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn real_v3_shape_removes_only_the_deprecated_global_battle_net_path() {
        let root = temp_dir("real_v3_shape");
        let config_path = root.join("global_config.json");
        let legacy = serde_json::json!({
            "version": 3,
            "cn_battle_net_path": r"C:\Battle.net-CN\Battle.net.exe",
            "cn_game_path": r"C:\Games\D2R-CN",
            "cn_saved_games_path": r"C:\Saves\D2R-CN",
            "global_battle_net_path": r"D:\Battle.net\Battle.net.exe",
            "global_game_path": r"D:\Games\D2R-Global",
            "global_saved_games_path": r"D:\Saves\D2R-Global",
            "program_data_agent_path": r"C:\ProgramData\Battle.net\Agent",
            "app_data_roaming_bnet_path": r"C:\Roaming\Battle.net",
            "accounts_dir": r"D:\Portable\config\accounts",
            "first_run_complete": true,
            "enable_overlay": true,
            "theme": "light"
        });
        std::fs::write(&config_path, serde_json::to_vec_pretty(&legacy).unwrap()).unwrap();

        let config = GlobalConfig::load(root.to_str().unwrap()).unwrap();
        let persisted: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&config_path).unwrap()).unwrap();

        assert_eq!(config.version, CURRENT_CONFIG_VERSION);
        assert_eq!(
            config.cn_battle_net_path,
            r"C:\Battle.net-CN\Battle.net.exe"
        );
        assert_eq!(config.global_game_path, r"D:\Games\D2R-Global");
        assert!(persisted.get("global_battle_net_path").is_none());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn v4_and_v5_shapes_gain_later_defaults_and_overlay_split_idempotently() {
        for version in [4, 5] {
            let root = temp_dir(&format!("real_v{version}_shape"));
            let config_path = root.join("global_config.json");
            let legacy = serde_json::json!({
                "version": version,
                "cn_battle_net_path": "",
                "cn_game_path": "",
                "cn_saved_games_path": "",
                "global_game_path": r"D:\Games\D2R-Global",
                "global_saved_games_path": r"D:\Saves\D2R-Global",
                "program_data_agent_path": r"C:\ProgramData\Battle.net\Agent",
                "app_data_roaming_bnet_path": r"C:\Roaming\Battle.net",
                "accounts_dir": r"D:\Portable\config\accounts",
                "first_run_complete": true,
                "enable_overlay": false,
                "theme": "light"
            });
            std::fs::write(&config_path, serde_json::to_vec_pretty(&legacy).unwrap()).unwrap();

            let first = GlobalConfig::load(root.to_str().unwrap()).unwrap();
            let first_bytes = std::fs::read(&config_path).unwrap();
            let second = GlobalConfig::load(root.to_str().unwrap()).unwrap();
            let second_bytes = std::fs::read(&config_path).unwrap();

            assert_eq!(first.version, CURRENT_CONFIG_VERSION);
            assert!(!first.enable_tz_overlay);
            assert!(!first.enable_stats_overlay);
            assert_eq!(first.global_game_path, second.global_game_path);
            assert_eq!(first_bytes, second_bytes);
            let _ = std::fs::remove_dir_all(root);
        }
    }

    #[test]
    fn persisted_pending_marker_survives_restart_until_the_user_resolves_it() {
        let root = temp_dir("persisted_pending_marker");
        let config_path = root.join("global_config.json");
        let pending = LegacyPathMigration {
            game_path: r"D:\Unknown\D2R".to_string(),
            saved_games_path: r"D:\Unknown\Saves".to_string(),
            battle_net_path: r"D:\Unknown\Battle.net.exe".to_string(),
        };
        let config = GlobalConfig {
            first_run_complete: true,
            legacy_path_migration: Some(pending.clone()),
            ..GlobalConfig::default()
        };
        std::fs::write(&config_path, serde_json::to_vec_pretty(&config).unwrap()).unwrap();

        let loaded = GlobalConfig::load(root.to_str().unwrap()).unwrap();

        assert!(!loaded.first_run_complete);
        assert_eq!(loaded.legacy_path_migration, Some(pending));
        assert!(loaded.save(root.to_str().unwrap()).is_err());
        let _ = std::fs::remove_dir_all(root);
    }
}

#[cfg(test)]
mod contract_tests {
    use super::{GlobalConfig, LegacyPathMigration};

    #[test]
    fn battle_net_retention_defaults_off_and_supports_global_config_patches() {
        let mut old_config = serde_json::to_value(GlobalConfig::default()).unwrap();
        old_config
            .as_object_mut()
            .unwrap()
            .remove("keep_battle_net_account_id");
        let config: GlobalConfig = serde_json::from_value(old_config).unwrap();
        assert!(config.keep_battle_net_account_id.is_none());
        let selected = config
            .apply_user_patch(serde_json::json!({
                "keep_battle_net_account_id": "acount1"
            }))
            .unwrap();
        let round_trip: GlobalConfig =
            serde_json::from_slice(&serde_json::to_vec(&selected).unwrap()).unwrap();
        assert_eq!(
            round_trip.keep_battle_net_account_id.as_deref(),
            Some("acount1")
        );
        let disabled = selected
            .apply_user_patch(serde_json::json!({
                "keep_battle_net_account_id": null
            }))
            .unwrap();
        assert!(disabled.keep_battle_net_account_id.is_none());
    }

    #[test]
    fn rust_and_typescript_global_config_fields_stay_in_sync() {
        let typescript_contract = include_str!("../../../src/store/globalConfigContract.ts");
        let declaration = typescript_contract
            .split_once("export const GLOBAL_CONFIG_FIELDS = ")
            .expect("TypeScript config field declaration is missing")
            .1;
        let end = declaration
            .find("] as const")
            .expect("TypeScript config field declaration has an unexpected format");
        let mut typescript_fields: Vec<String> =
            serde_json::from_str(&declaration[..=end]).expect("config field list must be JSON");

        let config = GlobalConfig {
            // This compatibility marker is normally omitted when absent. Set
            // it here so the serialized schema exposes every supported field.
            legacy_path_migration: Some(LegacyPathMigration::default()),
            ..GlobalConfig::default()
        };
        let serialized = serde_json::to_value(config).expect("default config must serialize");
        let mut rust_fields: Vec<String> = serialized
            .as_object()
            .expect("global config must serialize as an object")
            .keys()
            .cloned()
            .collect();

        typescript_fields.sort();
        rust_fields.sort();
        assert_eq!(rust_fields, typescript_fields);
    }
}

/// 窗口几何信息（位置+尺寸持久化）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WindowGeometry {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

fn validate_scheme_resolution(resolution: &str) -> Result<(), &'static str> {
    let Some((width, height)) = resolution.split_once('x') else {
        return Err("分辨率格式无效");
    };
    let Ok(width) = width.parse::<u32>() else {
        return Err("分辨率格式无效");
    };
    let Ok(height) = height.parse::<u32>() else {
        return Err("分辨率格式无效");
    };
    if !(800..=7680).contains(&width) || !(600..=4320).contains(&height) {
        return Err("分辨率超出支持范围");
    }
    Ok(())
}

impl GlobalConfig {
    fn apply_user_patch(&self, patch: serde_json::Value) -> Result<Self, AppError> {
        let patch = patch
            .as_object()
            .ok_or_else(|| AppError::ConfigWriteError("配置补丁必须是 JSON 对象".to_string()))?;
        let mut merged = serde_json::to_value(self)?;
        let merged_object = merged.as_object_mut().ok_or_else(|| {
            AppError::ConfigWriteError("当前配置无法转换为 JSON 对象".to_string())
        })?;

        for (key, value) in patch {
            if matches!(
                key.as_str(),
                "version"
                    | "launch_groups"
                    | "launch_session"
                    | "accounts_dir"
                    | "legacy_path_migration"
                    | "feature_profile"
                    | "feature_profile_prompt_revision"
            ) {
                return Err(AppError::ConfigWriteError(format!(
                    "配置字段 {key} 由程序管理，不能通过补丁修改"
                )));
            }
            if self.preserved_unknown_fields.contains_key(key) {
                return Err(AppError::ConfigWriteError(format!(
                    "配置字段 {key} 由兼容层保留，当前版本不能修改"
                )));
            }
            if !merged_object.contains_key(key) {
                return Err(AppError::ConfigWriteError(format!(
                    "未知的全局配置字段: {key}"
                )));
            }
            merged_object.insert(key.clone(), value.clone());
        }

        serde_json::from_value(merged).map_err(Into::into)
    }

    pub(crate) fn remove_account_from_launch_groups(&mut self, account_id: &str) -> bool {
        let mut removed = false;
        for group in &mut self.launch_groups {
            if group.environment.is_some() {
                continue;
            }
            let previous_len = group.account_ids.len();
            group
                .account_ids
                .retain(|member_id| !member_id.eq_ignore_ascii_case(account_id));
            removed |= group.account_ids.len() != previous_len;
            let previous_member_len = group.members.len();
            group
                .members
                .retain(|member| !member.account_id.eq_ignore_ascii_case(account_id));
            removed |= group.members.len() != previous_member_len;
        }
        removed
    }

    fn normalize_favorite_launch_group_ids(&mut self) -> bool {
        let original = self.favorite_launch_group_ids.clone();
        let launch_group_ids: std::collections::HashSet<&str> = self
            .launch_groups
            .iter()
            .map(|group| group.id.as_str())
            .collect();
        let mut seen = std::collections::HashSet::new();
        self.favorite_launch_group_ids = self
            .favorite_launch_group_ids
            .iter()
            .map(|group_id| group_id.trim())
            .filter(|group_id| launch_group_ids.contains(group_id))
            .filter(|group_id| seen.insert((*group_id).to_string()))
            .map(str::to_string)
            .take(3)
            .collect();
        original != self.favorite_launch_group_ids
    }

    fn normalize_launch_groups(&mut self) -> bool {
        let original = self.launch_groups.clone();
        for group in &mut self.launch_groups {
            group.id = group.id.trim().to_string();
            group.name = group.name.trim().to_string();
            let mut seen = std::collections::HashSet::new();
            group.account_ids = group
                .account_ids
                .iter()
                .map(|account_id| account_id.trim())
                .filter(|account_id| !account_id.is_empty())
                .filter(|account_id| seen.insert((*account_id).to_string()))
                .map(str::to_string)
                .collect();

            let mut seen_members = std::collections::HashSet::new();
            group.members = group
                .members
                .iter()
                .cloned()
                .filter_map(|mut member| {
                    member.account_id = member.account_id.trim().to_string();
                    if member.account_id.is_empty()
                        || !seen_members.insert(member.account_id.clone())
                    {
                        return None;
                    }
                    member.mod_args = member.mod_args.map(|args| args.trim().to_string());
                    member.position_preset_id = member
                        .position_preset_id
                        .map(|id| id.trim().to_string())
                        .filter(|id| !id.is_empty());
                    member.resolution = member
                        .resolution
                        .map(|resolution| resolution.trim().to_string())
                        .filter(|resolution| !resolution.is_empty());
                    Some(member)
                })
                .collect();

            // 新版成员是权威来源；同步 account_ids 让旧版字段始终可读。
            if !group.members.is_empty() {
                group.account_ids = group
                    .members
                    .iter()
                    .map(|member| member.account_id.clone())
                    .collect();
            }
        }
        original != self.launch_groups
    }

    fn validate_launch_groups(&self) -> Result<(), AppError> {
        let mut group_ids = std::collections::HashSet::new();
        let mut group_names = std::collections::HashSet::new();
        for group in &self.launch_groups {
            if group.id.is_empty() {
                return Err(AppError::ConfigWriteError(
                    "启动方案缺少唯一标识".to_string(),
                ));
            }
            if !group_ids.insert(group.id.clone()) {
                return Err(AppError::ConfigWriteError(format!(
                    "启动方案唯一标识重复: {}",
                    group.id
                )));
            }
            if group.name.is_empty() {
                return Err(AppError::ConfigWriteError(
                    "启动方案名称不能为空".to_string(),
                ));
            }
            let comparable_name = group.name.to_lowercase();
            if !group_names.insert(comparable_name) {
                return Err(AppError::ConfigWriteError(format!(
                    "启动方案名称重复: {}",
                    group.name
                )));
            }
            if group
                .members
                .iter()
                .any(|member| member.account_id.is_empty())
            {
                return Err(AppError::ConfigWriteError(format!(
                    "启动方案“{}”包含无效账号",
                    group.name
                )));
            }
            for member in &group.members {
                if !member.graphics_configured {
                    continue;
                }
                let resolution = member.resolution.as_deref().ok_or_else(|| {
                    AppError::ConfigWriteError(format!(
                        "启动方案“{}”的账号 {} 缺少分辨率",
                        group.name, member.account_id
                    ))
                })?;
                validate_scheme_resolution(resolution).map_err(|message| {
                    AppError::ConfigWriteError(format!(
                        "启动方案“{}”的账号 {} {message}",
                        group.name, member.account_id
                    ))
                })?;
                if member.fps.is_none_or(|fps| fps > 500) {
                    return Err(AppError::ConfigWriteError(format!(
                        "启动方案“{}”的账号 {} FPS 必须在 0 到 500 之间",
                        group.name, member.account_id
                    )));
                }
            }
        }
        Ok(())
    }

    /// 解析并验证当前声纹识别目标。识别关闭时不要求配置目标账号。
    pub(crate) fn resolve_rune_audio_target_account(
        &self,
    ) -> Result<Option<AccountMeta>, AppError> {
        if !self.rune_audio_enabled && !self.hostile_auto_restart_enabled {
            return Ok(None);
        }

        if let Some(target) = self.rune_audio_external_target.as_ref() {
            crate::rune_audio::external::validate_target(self, target)
                .map_err(AppError::ConfigWriteError)?;
            return Ok(None);
        }

        let account_id = self.rune_audio_target_account.trim();
        if account_id.is_empty() {
            // A scheme without a recognition account remains dormant while
            // preserving the common enable switch for the next scheme.
            return Ok(None);
        }

        let account = AccountManager::load_meta(&self.accounts_dir, account_id)
            .map_err(|_| AppError::ConfigWriteError(format!("声纹目标账号不存在: {account_id}")))?;
        if !account.initialized {
            return Err(AppError::ConfigWriteError(format!(
                "声纹目标账号尚未初始化: {account_id}"
            )));
        }

        Ok(Some(account))
    }

    /// 兼容旧配置：无效目标不能保持声纹识别启用状态。
    fn normalize_rune_audio_configuration(&mut self) -> bool {
        let normalized = crate::rune_audio::item_catalog::normalize_tracked_categories(
            &self.rune_audio_tracked_categories,
        );
        let mut changed = normalized != self.rune_audio_tracked_categories;
        self.rune_audio_tracked_categories = normalized;
        let minimum_rune = self.rune_audio_min_rune_number.clamp(1, 33);
        if minimum_rune != self.rune_audio_min_rune_number {
            self.rune_audio_min_rune_number = minimum_rune;
            changed = true;
        }
        let minimum_gem = self.rune_audio_min_gem_level.clamp(1, 5);
        if minimum_gem != self.rune_audio_min_gem_level {
            self.rune_audio_min_gem_level = minimum_gem;
            changed = true;
        }
        let charm_codes = crate::rune_audio::item_catalog::normalize_tracked_charm_codes(
            &self.rune_audio_tracked_charm_codes,
        );
        if charm_codes != self.rune_audio_tracked_charm_codes {
            self.rune_audio_tracked_charm_codes = charm_codes;
            changed = true;
        }
        if self.rune_audio_enabled && self.resolve_rune_audio_target_account().is_err() {
            self.rune_audio_enabled = false;
            changed = true;
        }
        changed
    }

    fn config_path(app_data_dir: &str) -> PathBuf {
        Path::new(app_data_dir).join("global_config.json")
    }

    fn config_backup_path(app_data_dir: &str) -> PathBuf {
        Path::new(app_data_dir).join("global_config.json.bak")
    }

    fn config_staging_path(app_data_dir: &str) -> PathBuf {
        Path::new(app_data_dir).join("global_config.json.tmp")
    }

    fn unique_corrupt_config_path(app_data_dir: &str) -> PathBuf {
        let dir = Path::new(app_data_dir);
        let stem = format!("global_config.corrupt-{}", std::process::id());
        for suffix in 0..1000 {
            let name = if suffix == 0 {
                format!("{stem}.json")
            } else {
                format!("{stem}-{suffix}.json")
            };
            let candidate = dir.join(name);
            if !candidate.exists() {
                return candidate;
            }
        }
        dir.join(format!("{stem}-overflow.json"))
    }

    fn config_file_is_readable(path: &Path) -> bool {
        std::fs::read_to_string(path)
            .ok()
            .and_then(|content| serde_json::from_str::<GlobalConfig>(&content).ok())
            .is_some()
    }

    fn restore_missing_primary_from_backup(app_data_dir: &str) -> bool {
        let path = Self::config_path(app_data_dir);
        let backup = Self::config_backup_path(app_data_dir);
        let staging = Self::config_staging_path(app_data_dir);
        if path.exists() {
            return false;
        }

        for candidate in [&staging, &backup] {
            if !candidate.is_file() || !Self::config_file_is_readable(candidate) {
                continue;
            }
            match std::fs::rename(candidate, &path) {
                Ok(()) => {
                    log::warn!("主配置缺失，已从 {} 恢复", candidate.display());
                    return true;
                }
                Err(error) => {
                    log::error!("从配置候选 {} 恢复失败: {error}", candidate.display());
                }
            }
        }
        false
    }

    fn archive_corrupt_primary_and_restore_backup(app_data_dir: &str) -> bool {
        let path = Self::config_path(app_data_dir);
        let backup = Self::config_backup_path(app_data_dir);
        let staging = Self::config_staging_path(app_data_dir);
        if !path.exists() {
            return false;
        }

        let recovery = if backup.is_file() && Self::config_file_is_readable(&backup) {
            &backup
        } else if staging.is_file() && Self::config_file_is_readable(&staging) {
            &staging
        } else {
            return false;
        };

        let corrupt = Self::unique_corrupt_config_path(app_data_dir);
        if let Err(error) = std::fs::rename(&path, &corrupt) {
            log::error!("归档损坏配置 {} 失败: {error}", path.display());
            return false;
        }
        if let Err(error) = std::fs::rename(recovery, &path) {
            let _ = std::fs::rename(&corrupt, &path);
            log::error!("安装配置恢复候选 {} 失败: {error}", recovery.display());
            return false;
        }
        log::warn!(
            "主配置无法读取，已恢复可用候选；损坏文件保留在 {}",
            corrupt.display()
        );
        true
    }

    fn geometry_path(app_data_dir: &str) -> PathBuf {
        Path::new(app_data_dir).join("window_geometry.json")
    }

    /// 从磁盘加载配置
    pub fn load(app_data_dir: &str) -> Result<Self, AppError> {
        Self::load_inner(app_data_dir, true)
    }

    fn load_inner(app_data_dir: &str, allow_backup_recovery: bool) -> Result<Self, AppError> {
        let path = Self::config_path(app_data_dir);
        if allow_backup_recovery {
            Self::restore_missing_primary_from_backup(app_data_dir);
        }
        if !path.exists() {
            let backup = Self::config_backup_path(app_data_dir);
            let staging = Self::config_staging_path(app_data_dir);
            if backup.exists() || staging.exists() {
                return Err(AppError::ConfigReadError(
                    "主配置缺失，且遗留的备份或暂存配置无法安全读取".to_string(),
                ));
            }
            return Ok(Self::default());
        }
        let content =
            std::fs::read_to_string(&path).map_err(|e| AppError::ConfigReadError(e.to_string()))?;
        let mut value: serde_json::Value = match serde_json::from_str(&content) {
            Ok(value) => value,
            Err(_error)
                if allow_backup_recovery
                    && Self::archive_corrupt_primary_and_restore_backup(app_data_dir) =>
            {
                return Self::load_inner(app_data_dir, false);
            }
            Err(error) => return Err(error.into()),
        };
        if value
            .get("version")
            .and_then(serde_json::Value::as_u64)
            .is_some_and(|version| version > u64::from(CURRENT_CONFIG_VERSION))
        {
            return Err(AppError::ConfigReadError(format!(
                "配置版本高于当前程序支持的 v{CURRENT_CONFIG_VERSION}，请使用更新版本的 D2RHub 打开"
            )));
        }
        let had_optional_module_state = value.get("installed_optional_modules").is_some();
        let legacy_combined_overlay_enabled = value
            .get("enable_overlay")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or_else(default_enable_overlay);
        let legacy_tz_overlay_enabled = value
            .get("enable_tz_overlay")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(legacy_combined_overlay_enabled);
        let legacy_stats_overlay_enabled = value
            .get("enable_stats_overlay")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(legacy_combined_overlay_enabled);
        let legacy_audio_enabled = value
            .get("rune_audio_enabled")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false);
        let legacy_pet_enabled = value
            .get("enable_bongo_cat")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or_else(default_enable_bongo_cat);
        let legacy_room_automation_enabled = value
            .get("room_rotation")
            .and_then(|room| room.get("enabled"))
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false);
        if let Some(invalid_key) = [
            "game_path",
            "saved_games_path",
            "battle_net_path",
            "global_battle_net_path",
        ]
        .into_iter()
        .find(|key| value.get(*key).is_some_and(|field| !field.is_string()))
        {
            if allow_backup_recovery
                && Self::archive_corrupt_primary_and_restore_backup(app_data_dir)
            {
                return Self::load_inner(app_data_dir, false);
            }
            return Err(AppError::ConfigReadError(format!(
                "旧版配置字段 {invalid_key} 类型无效，已停止迁移以防数据丢失"
            )));
        }
        let legacy_overlay_enabled = value
            .get("enable_overlay")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or_else(default_enable_overlay);
        let had_raw_legacy_paths = value.get("game_path").is_some()
            || value.get("saved_games_path").is_some()
            || value.get("battle_net_path").is_some();
        let mut overlay_split_migrated = false;
        if let Some(object) = value.as_object_mut() {
            if !object.contains_key("enable_tz_overlay") {
                object.insert(
                    "enable_tz_overlay".to_string(),
                    serde_json::Value::Bool(legacy_overlay_enabled),
                );
                overlay_split_migrated = true;
            }
            if !object.contains_key("enable_stats_overlay") {
                object.insert(
                    "enable_stats_overlay".to_string(),
                    serde_json::Value::Bool(legacy_overlay_enabled),
                );
                overlay_split_migrated = true;
            }
        }
        let region_path_migration = Self::migrate_legacy_region_paths(&mut value);
        let mut pending_legacy_paths = match &region_path_migration {
            LegacyRegionPathMigration::Pending(candidate) => Some(candidate.clone()),
            _ => None,
        };
        let mut migrated = overlay_split_migrated
            || matches!(region_path_migration, LegacyRegionPathMigration::Migrated);
        if pending_legacy_paths.is_none() {
            let battle_net_migration = Self::migrate_legacy_battle_net_paths(&mut value);
            migrated |= battle_net_migration.changed;
            if let Some(battle_net_path) = battle_net_migration.pending_path {
                pending_legacy_paths = Some(LegacyPathMigration {
                    battle_net_path,
                    ..LegacyPathMigration::default()
                });
            }
        }
        let mut schemes_migrated = crate::domain::launch_scheme::migrate_schemes(&mut value);
        let mut config = match <GlobalConfig as serde::Deserialize>::deserialize(&value) {
            Ok(config) => config,
            Err(error) => {
                crate::domain::launch_scheme::recover_preferences(&mut value);
                schemes_migrated |= crate::domain::launch_scheme::migrate_schemes(&mut value);
                match serde_json::from_value::<GlobalConfig>(value) {
                    Ok(config) => {
                        use std::io::Write;
                        let path = Self::unique_corrupt_config_path(app_data_dir);
                        let mut backup = std::fs::OpenOptions::new()
                            .write(true)
                            .create_new(true)
                            .open(&path)?;
                        backup.write_all(content.as_bytes())?;
                        backup.sync_all()?;
                        crate::logger::report_background_error(
                            "Config",
                            &format!(
                                "已跳过损坏的启动配置，原始文件已保存在 {}：{error}",
                                path.display()
                            ),
                        );
                        migrated = true;
                        config
                    }
                    Err(_)
                        if allow_backup_recovery
                            && Self::archive_corrupt_primary_and_restore_backup(app_data_dir) =>
                    {
                        return Self::load_inner(app_data_dir, false);
                    }
                    Err(_) => return Err(error.into()),
                }
            }
        };
        migrated |= schemes_migrated;
        if schemes_migrated {
            use std::io::Write;
            let backup =
                Path::new(app_data_dir).join("global_config.before-saved-layout-schemes.json");
            match std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&backup)
            {
                Ok(mut file) => {
                    if let Err(error) = file
                        .write_all(content.as_bytes())
                        .and_then(|_| file.sync_all())
                    {
                        drop(file);
                        let _ = std::fs::remove_file(&backup);
                        return Err(AppError::ConfigWriteError(format!(
                            "备份旧方案失败：{error}"
                        )));
                    }
                }
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(error) => {
                    return Err(AppError::ConfigWriteError(format!(
                        "备份旧方案失败：{error}"
                    )))
                }
            }
        }
        let persisted_pending_paths = config.legacy_path_migration.take();
        config.legacy_path_migration = pending_legacy_paths.or({
            if had_raw_legacy_paths {
                None
            } else {
                persisted_pending_paths
            }
        });

        if config.version != CURRENT_CONFIG_VERSION {
            // Historical unknown fields belonged to removed legacy features.
            // Same-version extensions are preserved below, but older envelopes
            // continue through their explicit migrations without retaining
            // obsolete keys forever.
            if config.version < 12 {
                config
                    .preserved_unknown_fields
                    .retain(|key, _| key == "room_rotation");
            }
            config.version = CURRENT_CONFIG_VERSION;
            migrated = true;
        }
        if config.normalize_main_window_shortcut() {
            migrated = true;
        }
        if config.normalize_feature_profile() {
            migrated = true;
        }
        if !had_optional_module_state {
            // Before v10 the feature switches were the only durable evidence
            // that a user had opted into an optional capability. Promote those
            // active features to installed modules instead of hiding their UI.
            let recognition_installed = legacy_audio_enabled || legacy_stats_overlay_enabled;
            let overlays_installed = legacy_tz_overlay_enabled || recognition_installed;
            config.installed_optional_modules = [
                overlays_installed.then_some(OPTIONAL_MODULE_OVERLAYS),
                legacy_pet_enabled.then_some(OPTIONAL_MODULE_PET),
                recognition_installed.then_some(OPTIONAL_MODULE_AUTOMATION),
                legacy_room_automation_enabled.then_some(OPTIONAL_MODULE_ROOM_AUTOMATION),
            ]
            .into_iter()
            .flatten()
            .map(str::to_string)
            .collect();
            migrated = true;
        }
        if config.normalize_optional_module_configuration() {
            migrated = true;
        }
        let combined_overlay_enabled = config.enable_tz_overlay || config.enable_stats_overlay;
        if config.enable_overlay != combined_overlay_enabled {
            config.enable_overlay = combined_overlay_enabled;
            migrated = true;
        }

        let accounts_dir = app_accounts_dir(app_data_dir).to_string_lossy().to_string();
        if config.accounts_dir != accounts_dir {
            config.accounts_dir = accounts_dir;
            migrated = true;
        }

        // 声纹目标依赖账号目录。必须先回滚中断的账号目录交换，再判断目标是否有效。
        recover_account_transactions(&config.accounts_dir, Some(&config));

        // 迁移：从未配置过快捷键的旧用户，自动写入默认值
        if config.shortcut_bindings_json.is_empty() {
            config.shortcut_bindings_json =
                r#"{"1":"Ctrl+1","2":"Ctrl+2","3":"Ctrl+3"}"#.to_string();
            migrated = true;
        }
        // 迁移：去除旧版本可能存在的 Win/Meta/Cmd 修饰键（v0.6.6 起不再支持）
        migrated |= Self::strip_win_modifiers(&mut config.shortcut_bindings_json);

        if config.normalize_rune_audio_configuration() {
            log::warn!("检测到无效的声纹目标配置，已自动关闭自动识别");
            migrated = true;
        }

        if config.normalize_launch_groups() {
            migrated = true;
        }
        if config.normalize_favorite_launch_group_ids() {
            migrated = true;
        }

        if config.first_run_complete
            && config.cn_game_path.trim().is_empty()
            && config.global_game_path.trim().is_empty()
            && config.steam_path.trim().is_empty()
        {
            config.first_run_complete = false;
            migrated = true;
            log::warn!("配置标记为已完成但没有任何游戏目录，已要求重新确认设置");
        }

        if config.legacy_path_migration.is_some() {
            config.first_run_complete = false;
            log::warn!("旧版路径无法无歧义迁移，保留原始配置并等待用户确认归属");
        } else if migrated {
            config.save(app_data_dir)?;
        }
        Ok(config)
    }

    fn migrate_legacy_region_paths(value: &mut serde_json::Value) -> LegacyRegionPathMigration {
        let Some(object) = value.as_object_mut() else {
            return LegacyRegionPathMigration::NotNeeded;
        };
        if !object.contains_key("game_path") && !object.contains_key("saved_games_path") {
            return LegacyRegionPathMigration::NotNeeded;
        }

        let legacy_string = |key: &str| {
            object
                .get(key)
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default()
                .to_string()
        };
        let game_path = legacy_string("game_path");
        let saved_games_path = legacy_string("saved_games_path");
        let battle_net_path = legacy_string("battle_net_path");

        if game_path.trim().is_empty() && saved_games_path.trim().is_empty() {
            object.remove("game_path");
            object.remove("saved_games_path");
            return LegacyRegionPathMigration::Migrated;
        }

        let Some(edition) = Self::infer_legacy_saved_games_edition(&saved_games_path) else {
            return LegacyRegionPathMigration::Pending(LegacyPathMigration {
                game_path,
                saved_games_path,
                battle_net_path,
            });
        };
        let is_cn = edition == crate::domain::account::ClientEdition::Cn;
        let (game_key, saves_key) = if is_cn {
            ("cn_game_path", "cn_saved_games_path")
        } else {
            ("global_game_path", "global_saved_games_path")
        };

        let conflicts_with_new_value = |key: &str, legacy: &str| {
            !legacy.trim().is_empty()
                && object
                    .get(key)
                    .and_then(serde_json::Value::as_str)
                    .is_some_and(|current| {
                        !current.trim().is_empty() && !current.eq_ignore_ascii_case(legacy)
                    })
        };
        if conflicts_with_new_value(game_key, &game_path)
            || conflicts_with_new_value(saves_key, &saved_games_path)
        {
            return LegacyRegionPathMigration::Pending(LegacyPathMigration {
                game_path,
                saved_games_path,
                battle_net_path,
            });
        }

        object.remove("game_path");
        object.remove("saved_games_path");
        for (key, legacy) in [(game_key, game_path), (saves_key, saved_games_path)] {
            let current_is_empty = object
                .get(key)
                .and_then(serde_json::Value::as_str)
                .is_none_or(|current| current.trim().is_empty());
            if current_is_empty {
                object.insert(key.to_string(), serde_json::Value::String(legacy));
            }
        }
        object
            .entry(
                if is_cn {
                    "global_game_path"
                } else {
                    "cn_game_path"
                }
                .to_string(),
            )
            .or_insert_with(|| serde_json::Value::String(String::new()));
        object
            .entry(
                if is_cn {
                    "global_saved_games_path"
                } else {
                    "cn_saved_games_path"
                }
                .to_string(),
            )
            .or_insert_with(|| serde_json::Value::String(String::new()));
        LegacyRegionPathMigration::Migrated
    }

    fn infer_legacy_saved_games_edition(
        saved_games_path: &str,
    ) -> Option<crate::domain::account::ClientEdition> {
        let directory_name = saved_games_path
            .trim_end_matches(['\\', '/'])
            .rsplit(['\\', '/'])
            .next()?;
        if directory_name.eq_ignore_ascii_case("Diablo II Resurrected (CN)") {
            Some(crate::domain::account::ClientEdition::Cn)
        } else if directory_name.eq_ignore_ascii_case("Diablo II Resurrected") {
            Some(crate::domain::account::ClientEdition::Global)
        } else {
            None
        }
    }

    fn migrate_legacy_battle_net_paths(
        value: &mut serde_json::Value,
    ) -> LegacyBattleNetPathMigration {
        let Some(object) = value.as_object_mut() else {
            return LegacyBattleNetPathMigration {
                changed: false,
                pending_path: None,
            };
        };
        let changed = object.remove("global_battle_net_path").is_some();
        if !object.contains_key("battle_net_path") {
            return LegacyBattleNetPathMigration {
                changed,
                pending_path: None,
            };
        }

        let battle_net_path = object
            .get("battle_net_path")
            .and_then(|value| value.as_str().map(str::to_string))
            .unwrap_or_default();
        if battle_net_path.trim().is_empty() {
            object.remove("battle_net_path");
            return LegacyBattleNetPathMigration {
                changed: true,
                pending_path: None,
            };
        }
        let cn_configured = ["cn_game_path", "cn_saved_games_path"].iter().any(|key| {
            object
                .get(*key)
                .and_then(serde_json::Value::as_str)
                .is_some_and(|path| !path.trim().is_empty())
        });
        let global_configured = ["global_game_path", "global_saved_games_path"]
            .iter()
            .any(|key| {
                object
                    .get(*key)
                    .and_then(serde_json::Value::as_str)
                    .is_some_and(|path| !path.trim().is_empty())
            });

        let current_cn_battle_net = object
            .get("cn_battle_net_path")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default();

        if !current_cn_battle_net.trim().is_empty() {
            object.remove("battle_net_path");
            return LegacyBattleNetPathMigration {
                changed: true,
                pending_path: None,
            };
        }

        if cn_configured && !global_configured {
            object.remove("battle_net_path");
            object.insert(
                "cn_battle_net_path".to_string(),
                serde_json::Value::String(battle_net_path),
            );
            return LegacyBattleNetPathMigration {
                changed: true,
                pending_path: None,
            };
        }

        if global_configured && !cn_configured {
            // 国际服从 v4 起仅支持 Token，旧 Battle.net 路径不再参与启动。
            object.remove("battle_net_path");
            return LegacyBattleNetPathMigration {
                changed: true,
                pending_path: None,
            };
        }

        LegacyBattleNetPathMigration {
            changed,
            pending_path: Some(battle_net_path),
        }
    }

    /// 保存配置到磁盘
    pub fn save(&self, app_data_dir: &str) -> Result<(), AppError> {
        if self.legacy_path_migration.is_some() {
            return Err(AppError::ConfigWriteError(
                "旧版路径尚未确认归属，已阻止覆盖原配置".to_string(),
            ));
        }
        let dir = Path::new(app_data_dir);
        if !dir.exists() {
            std::fs::create_dir_all(dir).map_err(|e| AppError::ConfigWriteError(e.to_string()))?;
        }
        let path = Self::config_path(app_data_dir);
        let backup = Self::config_backup_path(app_data_dir);
        let staging = Self::config_staging_path(app_data_dir);
        let content = serde_json::to_string_pretty(self)?;
        if staging.exists() {
            std::fs::remove_file(&staging)
                .map_err(|e| AppError::ConfigWriteError(e.to_string()))?;
        }
        std::fs::write(&staging, content).map_err(|e| AppError::ConfigWriteError(e.to_string()))?;
        sync_configuration_staging(&staging)?;

        let had_primary = path.exists();
        if had_primary {
            if backup.exists() {
                std::fs::remove_file(&backup)
                    .map_err(|e| AppError::ConfigWriteError(e.to_string()))?;
            }
            std::fs::rename(&path, &backup)
                .map_err(|e| AppError::ConfigWriteError(e.to_string()))?;
        }
        if let Err(error) = std::fs::rename(&staging, &path) {
            if had_primary {
                let _ = std::fs::rename(&backup, &path);
            }
            let _ = std::fs::remove_file(&staging);
            return Err(AppError::ConfigWriteError(error.to_string()));
        }
        Ok(())
    }

    /// 规范化所有快捷键绑定：去除 Win/Meta/Cmd 修饰键，统一首字母大写格式
    /// 返回 true 表示发生了修改，调用方应持久化
    fn strip_win_modifiers(json: &mut String) -> bool {
        let bindings: std::collections::HashMap<String, String> = match serde_json::from_str(json) {
            Ok(b) => b,
            Err(_) => return false,
        };
        let mut changed = false;
        let cleaned: std::collections::HashMap<String, String> = bindings
            .into_iter()
            .filter_map(|(pos, combo)| {
                let lower = combo.to_lowercase();
                // 剥离 Win/Meta/Cmd 修饰键
                let stripped_parts: Vec<&str> = lower
                    .split('+')
                    .filter(|p| !matches!(*p, "win" | "meta" | "cmd" | "command"))
                    .collect();
                if stripped_parts.is_empty() {
                    log::warn!(
                        "快捷键位置 {} 的原绑定 \"{}\" 仅包含 Win 修饰键，已自动清除",
                        pos,
                        combo
                    );
                    changed = true;
                    return None;
                }
                let had_win = stripped_parts.len() < lower.split('+').count();
                // 对所有部分进行规范化（统一首字母大写格式）
                let normalized = stripped_parts
                    .iter()
                    .map(|p| Self::capitalize_key_part(p))
                    .collect::<Vec<_>>()
                    .join("+");
                if normalized != combo {
                    if had_win {
                        log::warn!(
                            "快捷键位置 {} 的原绑定 \"{}\" 包含 Win/Meta/Cmd，已自动迁移为 \"{}\"",
                            pos,
                            combo,
                            normalized
                        );
                    } else {
                        log::warn!(
                            "快捷键位置 {} 的原绑定 \"{}\" 格式不规范，已自动规范化为 \"{}\"",
                            pos,
                            combo,
                            normalized
                        );
                    }
                    changed = true;
                    Some((pos, normalized))
                } else {
                    Some((pos, combo))
                }
            })
            .collect();
        if changed {
            *json = serde_json::to_string(&cleaned).unwrap_or_else(|_| "{}".to_string());
        }
        changed
    }

    /// 将小写键名转为标准格式：Ctrl, Alt, Shift, F1-F24, A-Z, 0-9, Space, Enter 等
    fn capitalize_key_part(p: &str) -> String {
        match p {
            "ctrl" => "Ctrl".to_string(),
            "alt" => "Alt".to_string(),
            "shift" => "Shift".to_string(),
            "space" => "Space".to_string(),
            "enter" => "Enter".to_string(),
            "tab" => "Tab".to_string(),
            "escape" => "Escape".to_string(),
            "backspace" => "Backspace".to_string(),
            "delete" => "Delete".to_string(),
            "insert" => "Insert".to_string(),
            "home" => "Home".to_string(),
            "end" => "End".to_string(),
            "pageup" => "PageUp".to_string(),
            "pagedown" => "PageDown".to_string(),
            "up" => "Up".to_string(),
            "down" => "Down".to_string(),
            "left" => "Left".to_string(),
            "right" => "Right".to_string(),
            _ if p.len() == 1 => p.to_uppercase(),
            _ => p.to_string(),
        }
    }

    /// 保存窗口几何
    pub fn save_geometry(app_data_dir: &str, geo: &WindowGeometry) -> Result<(), AppError> {
        let dir = Path::new(app_data_dir);
        if !dir.exists() {
            std::fs::create_dir_all(dir).map_err(|e| AppError::ConfigWriteError(e.to_string()))?;
        }
        let path = Self::geometry_path(app_data_dir);
        let content = serde_json::to_string_pretty(geo)?;
        std::fs::write(&path, content).map_err(|e| AppError::ConfigWriteError(e.to_string()))?;
        Ok(())
    }

    /// 加载窗口几何
    pub fn load_geometry(app_data_dir: &str) -> Option<WindowGeometry> {
        let path = Self::geometry_path(app_data_dir);
        if !path.exists() {
            return None;
        }
        let content = std::fs::read_to_string(&path).ok()?;
        serde_json::from_str::<WindowGeometry>(&content).ok()
    }

    fn overlay_geometry_path(app_data_dir: &str) -> PathBuf {
        Path::new(app_data_dir).join("overlay_geometry.json")
    }

    fn stats_overlay_geometry_path(app_data_dir: &str) -> PathBuf {
        Path::new(app_data_dir).join("stats_overlay_geometry.json")
    }

    /// 保存悬浮窗几何
    pub fn save_overlay_geometry_fn(
        app_data_dir: &str,
        geo: &WindowGeometry,
    ) -> Result<(), AppError> {
        let dir = Path::new(app_data_dir);
        if !dir.exists() {
            std::fs::create_dir_all(dir).map_err(|e| AppError::ConfigWriteError(e.to_string()))?;
        }
        let path = Self::overlay_geometry_path(app_data_dir);
        let content = serde_json::to_string_pretty(geo)?;
        std::fs::write(&path, content).map_err(|e| AppError::ConfigWriteError(e.to_string()))?;
        Ok(())
    }

    /// 加载悬浮窗几何
    pub fn load_overlay_geometry_fn(app_data_dir: &str) -> Option<WindowGeometry> {
        let path = Self::overlay_geometry_path(app_data_dir);
        if !path.exists() {
            return None;
        }
        let content = std::fs::read_to_string(&path).ok()?;
        serde_json::from_str::<WindowGeometry>(&content).ok()
    }

    pub fn save_stats_overlay_geometry_fn(
        app_data_dir: &str,
        geo: &WindowGeometry,
    ) -> Result<(), AppError> {
        let dir = Path::new(app_data_dir);
        if !dir.exists() {
            std::fs::create_dir_all(dir).map_err(|e| AppError::ConfigWriteError(e.to_string()))?;
        }
        let content = serde_json::to_string_pretty(geo)?;
        std::fs::write(Self::stats_overlay_geometry_path(app_data_dir), content)
            .map_err(|e| AppError::ConfigWriteError(e.to_string()))?;
        Ok(())
    }

    pub fn load_stats_overlay_geometry_fn(app_data_dir: &str) -> Option<WindowGeometry> {
        let path = Self::stats_overlay_geometry_path(app_data_dir);
        if !path.exists() {
            return None;
        }
        let content = std::fs::read_to_string(path).ok()?;
        serde_json::from_str::<WindowGeometry>(&content).ok()
    }

    /// 确保必要的目录存在
    pub fn ensure_dirs(&self) -> Result<(), AppError> {
        if !self.accounts_dir.is_empty() {
            std::fs::create_dir_all(&self.accounts_dir).map_err(|e| {
                AppError::ConfigWriteError(format!("无法创建目录 {}: {}", self.accounts_dir, e))
            })?;
        }
        Ok(())
    }
}

pub fn update_shortcut_map(state: &SharedState, cfg: &GlobalConfig) {
    let bindings: std::collections::HashMap<String, String> =
        serde_json::from_str(&cfg.shortcut_bindings_json).unwrap_or_default();
    let mut normalized = bindings
        .iter()
        .filter_map(|(pos_str, shortcut)| {
            pos_str
                .parse::<usize>()
                .ok()
                .filter(|position| *position >= 1)
                .map(|position| {
                    (
                        shortcut.to_lowercase(),
                        crate::state::CoreShortcutAction::FocusAccount(position),
                    )
                })
        })
        .collect::<std::collections::HashMap<_, _>>();
    let shortcut = cfg.main_window_shortcut();
    if !shortcut.is_empty() {
        normalized
            .entry(shortcut.to_ascii_lowercase())
            .or_insert(crate::state::CoreShortcutAction::ToggleMainWindow);
    }
    for (slot, binding) in cfg.launch_scheme_shortcuts.iter().take(3).enumerate() {
        if !binding.shortcut.is_empty()
            && cfg
                .launch_groups
                .iter()
                .any(|group| group.id == binding.group_id)
        {
            normalized
                .entry(binding.shortcut.to_ascii_lowercase())
                .or_insert(crate::state::CoreShortcutAction::LaunchScheme(slot));
        }
    }
    crate::input_listener::replace_core_shortcut_routes(
        normalized
            .iter()
            .map(|(shortcut, action)| (shortcut.clone(), *action)),
    );
    let mut map = state.shortcut_map.write();
    map.clear();
    map.extend(normalized);
}

/// Loads the global configuration through the shared application transaction
/// runtime. Startup and command callers therefore publish the same snapshot.
pub(crate) fn load_global_config_into_state(state: &SharedState) -> Result<GlobalConfig, AppError> {
    crate::input_listener::with_shortcut_routing_transaction(|| {
        let repository = GlobalConfigRepository::new(&state.app_data_dir);
        let observer = RuntimeConfigurationObserver { state, app: None };
        let loaded = state.configuration().get_or_load(&repository, &observer)?;
        Ok(loaded.config)
    })
}

/// Applies a copy-on-write mutation only when configuration is already loaded.
/// `Missing` remains observable so account lifecycle callers can preserve their
/// historical no-configuration behavior without triggering an implicit load.
pub(crate) fn mutate_loaded_global_config<F>(
    state: &SharedState,
    app: &tauri::AppHandle,
    mutate: F,
) -> Result<ConfigurationMutation, AppError>
where
    F: FnOnce(&mut GlobalConfig) -> Result<bool, AppError>,
{
    let repository = GlobalConfigRepository::new(&state.app_data_dir);
    let policy = GlobalConfigPolicy::new(state);
    let observer = RuntimeConfigurationObserver {
        state,
        app: Some(app),
    };
    let mutation =
        state
            .configuration()
            .mutate_if_loaded(&repository, &policy, &observer, |config| {
                let shortcuts = config.shortcut_bindings_json.clone();
                let changed = mutate(config)?;
                if config.shortcut_bindings_json != shortcuts {
                    return Err(AppError::ConfigWriteError(
                        "内部配置变更不得绕过快捷键路由事务".to_string(),
                    ));
                }
                Ok(changed)
            })?;
    Ok(mutation)
}

pub(crate) fn mutate_loaded_global_config_with_post_commit<F, P>(
    state: &SharedState,
    app: &tauri::AppHandle,
    mutate: F,
    post_commit: P,
) -> Result<ConfigurationMutation, AppError>
where
    F: FnOnce(&mut GlobalConfig) -> Result<bool, AppError>,
    P: FnOnce(&GlobalConfig),
{
    let repository = GlobalConfigRepository::new(&state.app_data_dir);
    let policy = GlobalConfigPolicy::new(state);
    let observer = RuntimeConfigurationObserver {
        state,
        app: Some(app),
    };
    state.configuration().mutate_if_loaded_with_post_commit(
        &repository,
        &policy,
        &observer,
        |config| {
            let shortcuts = config.shortcut_bindings_json.clone();
            let changed = mutate(config)?;
            if config.shortcut_bindings_json != shortcuts {
                return Err(AppError::ConfigWriteError(
                    "内部配置变更不得绕过快捷键路由事务".to_string(),
                ));
            }
            Ok(changed)
        },
        post_commit,
    )
}

// ── Tauri Commands ──

/// A failed transition restores the latest committed intent, never a stale
/// full-config snapshot. Already canceled automation is deliberately not replayed.
struct ProfileSuspension<'a> {
    state: &'a SharedState,
    app: &'a tauri::AppHandle,
}

impl Drop for ProfileSuspension<'_> {
    fn drop(&mut self) {
        if self
            .state
            .restart_pending
            .load(std::sync::atomic::Ordering::Acquire)
        {
            return;
        }
        self.state.configuration().project_current(|config| {
            self.state
                .optional_features_suspended
                .store(false, std::sync::atomic::Ordering::Release);
            if let Some(config) = config {
                crate::capabilities::apply_configuration(self.state, Some(self.app), config);
            }
        });
        crate::tray::schedule_menu_update(self.app);
    }
}

#[derive(Serialize)]
pub struct FeatureProfileSwitchOutcome {
    config: GlobalConfig,
    restarting: bool,
}

struct ProfileConfigurationObserver<'a> {
    runtime: RuntimeConfigurationObserver<'a>,
    restarting: bool,
}

impl ConfigurationObserver for ProfileConfigurationObserver<'_> {
    fn apply(&self, config: &GlobalConfig) {
        if !self.restarting {
            self.runtime.apply(config);
        }
    }

    fn publish(&self, config: &GlobalConfig) {
        if self.restarting {
            // Do not publish the next process's mode to the old WebViews.
            // It would mount optional consumers before their runtime exists.
            self.runtime
                .state
                .restart_pending
                .store(true, std::sync::atomic::Ordering::Release);
        } else {
            self.runtime.publish(config);
        }
    }
}

fn commit_feature_profile(
    state: &SharedState,
    app: &tauri::AppHandle,
    profile: String,
    restarting: bool,
) -> Result<FeatureProfileSwitchOutcome, AppError> {
    crate::input_listener::with_shortcut_routing_transaction(|| {
        let repository = GlobalConfigRepository::new(&state.app_data_dir);
        let policy = GlobalConfigPolicy {
            state,
            profile_transition: true,
            preserve_schemes: false,
            expected_session: None,
        };
        let observer = ProfileConfigurationObserver {
            runtime: RuntimeConfigurationObserver {
                state,
                app: Some(app),
            },
            restarting,
        };
        state
            .configuration()
            .mutate_if_loaded(&repository, &policy, &observer, |config| {
                config.feature_profile = profile;
                config.feature_profile_prompt_revision = config
                    .feature_profile_prompt_revision
                    .max(crate::domain::config::CURRENT_FEATURE_PROFILE_PROMPT_REVISION);
                Ok(true)
            })?;
        let config = state
            .configuration()
            .snapshot()
            .ok_or_else(|| AppError::ConfigWriteError("全局配置尚未加载".to_string()))?;
        Ok(FeatureProfileSwitchOutcome { config, restarting })
    })
}

#[tauri::command(async)]
pub fn switch_feature_profile(
    app: tauri::AppHandle,
    state: tauri::State<'_, SharedState>,
    profile: String,
) -> Result<FeatureProfileSwitchOutcome, AppError> {
    use crate::domain::config::{FEATURE_PROFILE_MINIMAL, FEATURE_PROFILE_NORMAL};
    use std::sync::atomic::Ordering;
    if !matches!(
        profile.as_str(),
        FEATURE_PROFILE_NORMAL | FEATURE_PROFILE_MINIMAL
    ) {
        return Err(AppError::ConfigWriteError("不支持的使用模式".to_string()));
    }
    let _transition = state.runtime_activation_lock.try_lock().ok_or_else(|| {
        AppError::ConfigWriteError("正在激活服务或切换模式，请稍后重试".to_string())
    })?;
    if state.restart_pending.load(Ordering::Acquire) {
        return Err(AppError::ConfigWriteError(
            "D2RHub 正在重新启动，请稍候".to_string(),
        ));
    }
    let current = state
        .configuration()
        .snapshot()
        .ok_or_else(|| AppError::ConfigWriteError("全局配置尚未加载".to_string()))?;
    if current.legacy_path_migration.is_some() {
        return Err(AppError::ConfigWriteError(
            "请先完成旧版路径迁移".to_string(),
        ));
    }
    if current.feature_profile == profile && current.feature_profile_decided() {
        return Ok(FeatureProfileSwitchOutcome {
            config: current,
            restarting: false,
        });
    }
    // First choice happens before runtime activation; nothing needs unloading.
    if !state.runtime_activated.load(Ordering::Acquire) {
        return commit_feature_profile(state.inner(), &app, profile, false);
    }
    let _suspension = ProfileSuspension {
        state: state.inner(),
        app: &app,
    };
    state.configuration().project_current(|config| {
        state
            .optional_features_suspended
            .store(true, Ordering::Release);
        crate::input_listener::set_optional_shortcuts_allowed(false);
        if let Some(config) = config {
            crate::capabilities::apply_configuration(state.inner(), Some(&app), config);
        }
    });
    if state.runtime_activated.load(Ordering::Acquire) {
        crate::capabilities::wait_until_disabled(&app).map_err(|error| {
            AppError::ConfigWriteError(format!(
                "模式未修改，模块未能安全停止：{error}。原配置已保留；已取消的跟房任务不会自动重跑"
            ))
        })?;
    }
    crate::capabilities::stop_explicit_optional_activity(&app).map_err(|error| {
        AppError::ConfigWriteError(format!("模式未修改，附加任务清理失败：{error}"))
    })?;
    // Drain manual window/API operations that passed their gate before us.
    // Never hold this lock while waiting for capability lifecycle hooks.
    let _windows = state
        .optional_window_operations
        .try_lock_for(std::time::Duration::from_secs(5))
        .ok_or_else(|| {
            AppError::ConfigWriteError("窗口操作尚未结束，模式未修改，请稍后重试".to_string())
        })?;
    crate::stats::stop_stats_api_and_wait().map_err(AppError::ConfigWriteError)?;
    for label in [
        crate::auxiliary_windows::TERROR_ZONE_OVERLAY_LABEL,
        crate::auxiliary_windows::STATS_OVERLAY_LABEL,
        crate::auxiliary_windows::DESKTOP_PET_LABEL,
    ] {
        crate::auxiliary_windows::destroy_window(&app, label)?;
    }
    // Preserve the established catalog -> account -> configuration lock order.
    // A failed preparation drops every guard; the old process remains usable.
    let mod_catalog =
        crate::mod_catalog::freeze_for_restart().map_err(AppError::ConfigWriteError)?;
    let catalog = state
        .multi_instance()
        .catalog_leases()
        .freeze_for_restart()
        .map_err(AppError::ConfigWriteError)?;
    let accounts = state
        .multi_instance()
        .account_leases()
        .freeze_for_restart()
        .map_err(AppError::ConfigWriteError)?;
    let writers = crate::runtime_restart::RuntimeWriteReservation::acquire(state.inner())
        .map_err(AppError::ConfigWriteError)?;
    let tasks = state
        .tasks()
        .freeze_for_restart()
        .map_err(AppError::ConfigWriteError)?;
    let geometry = crate::runtime_restart::WindowWriteReservation::acquire(state.inner())
        .map_err(AppError::ConfigWriteError)?;
    let replacement = crate::runtime_restart::PreparedRestart::prepare(&app)
        .map_err(AppError::ConfigWriteError)?;
    let outcome = commit_feature_profile(state.inner(), &app, profile, true)?;
    // Keep admission closed until exit, without retaining any mutex guard.
    // Queued old commands can return instead of blocking the event loop.
    std::mem::forget(mod_catalog);
    std::mem::forget(catalog);
    std::mem::forget(accounts);
    std::mem::forget(writers);
    std::mem::forget(tasks);
    std::mem::forget(geometry);
    replacement.commit();
    Ok(outcome)
}

#[tauri::command]
pub fn get_global_config(state: tauri::State<'_, SharedState>) -> Result<GlobalConfig, AppError> {
    load_global_config_into_state(state.inner())
}

#[tauri::command]
pub fn save_global_config(
    app: tauri::AppHandle,
    state: tauri::State<'_, SharedState>,
    config: GlobalConfig,
) -> Result<GlobalConfig, AppError> {
    let _activation = state
        .runtime_activation_lock
        .try_lock()
        .ok_or_else(|| AppError::ConfigWriteError("启动配置正在应用，请稍后重试".into()))?;
    crate::input_listener::with_shortcut_routing_transaction(|| {
        let repository = GlobalConfigRepository::new(&state.app_data_dir);
        let mut policy = GlobalConfigPolicy::new(state.inner());
        policy.preserve_schemes = true;
        let observer = RuntimeConfigurationObserver {
            state: state.inner(),
            app: Some(&app),
        };
        state
            .configuration()
            .save_candidate(&repository, &policy, &observer, config)
    })
}

#[tauri::command]
pub fn patch_global_config(
    app: tauri::AppHandle,
    state: tauri::State<'_, SharedState>,
    patch: serde_json::Value,
    expected_session_id: Option<String>,
) -> Result<GlobalConfig, AppError> {
    let _activation = state
        .runtime_activation_lock
        .try_lock()
        .ok_or_else(|| AppError::ConfigWriteError("启动配置正在应用，请稍后重试".into()))?;
    crate::input_listener::with_shortcut_routing_transaction(|| {
        let repository = GlobalConfigRepository::new(&state.app_data_dir);
        let mut policy = GlobalConfigPolicy::new(state.inner());
        policy.preserve_schemes = true;
        policy.expected_session = Some(expected_session_id);
        let observer = RuntimeConfigurationObserver {
            state: state.inner(),
            app: Some(&app),
        };
        state
            .configuration()
            .patch_current(&repository, &policy, &observer, patch)
    })
}

#[tauri::command]
pub fn patch_desktop_pet_settings(
    app: tauri::AppHandle,
    state: tauri::State<'_, SharedState>,
    patch: serde_json::Value,
) -> Result<GlobalConfig, AppError> {
    const ALLOWED_FIELDS: [&str; 5] = [
        "enable_bongo_cat",
        "bongo_cat_chatterbox",
        "bongo_cat_scale",
        "bongo_cat_skin",
        "bongo_cat_unlocked_skins",
    ];
    let object = patch
        .as_object()
        .ok_or_else(|| AppError::ConfigWriteError("桌宠设置补丁必须是对象".to_string()))?;
    if let Some(field) = object
        .keys()
        .find(|field| !ALLOWED_FIELDS.contains(&field.as_str()))
    {
        return Err(AppError::ConfigWriteError(format!(
            "桌宠窗口无权修改全局配置字段: {field}"
        )));
    }
    patch_global_config(app, state, patch, None)
}

#[cfg(test)]
fn prepare_global_config(
    app_data_dir: &str,
    previous: Option<&GlobalConfig>,
    cfg: GlobalConfig,
) -> Result<GlobalConfig, AppError> {
    prepare_global_config_with_retired_accounts(app_data_dir, previous, cfg, &[])
}

fn prepare_global_config_with_retired_accounts(
    app_data_dir: &str,
    previous: Option<&GlobalConfig>,
    mut cfg: GlobalConfig,
    retired_account_ids: &[String],
) -> Result<GlobalConfig, AppError> {
    if cfg.legacy_path_migration.is_some() {
        return Err(AppError::ConfigWriteError(
            "请先确认旧版路径属于国服还是国际服".to_string(),
        ));
    }
    cfg.version = CURRENT_CONFIG_VERSION;
    // Opaque same-version extensions are never owned by this build. A full save
    // must keep exactly the latest committed values: callers may neither erase,
    // replace nor inject fields that only a future module can interpret.
    cfg.preserved_unknown_fields = previous
        .map(|previous| previous.preserved_unknown_fields.clone())
        .unwrap_or_default();
    cfg.normalize_feature_profile();
    normalize_and_validate_main_window_shortcuts(&mut cfg)?;
    // 模块安装状态是可选能力的上层权限；旧开关只能在模块存在时生效。
    cfg.normalize_optional_module_configuration();
    cfg.accounts_dir = app_accounts_dir(app_data_dir).to_string_lossy().to_string();
    cfg.rune_audio_tracked_categories =
        crate::rune_audio::item_catalog::normalize_tracked_categories(
            &cfg.rune_audio_tracked_categories,
        );
    cfg.rune_audio_min_rune_number = cfg.rune_audio_min_rune_number.clamp(1, 33);
    cfg.rune_audio_min_gem_level = cfg.rune_audio_min_gem_level.clamp(1, 5);
    cfg.rune_audio_tracked_charm_codes =
        crate::rune_audio::item_catalog::normalize_tracked_charm_codes(
            &cfg.rune_audio_tracked_charm_codes,
        );
    cfg.normalize_launch_groups();
    cfg.keep_battle_net_account_id = cfg
        .keep_battle_net_account_id
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .map(str::to_string);
    for account_id in retired_account_ids {
        if cfg
            .rune_audio_target_account
            .trim()
            .eq_ignore_ascii_case(account_id)
        {
            cfg.rune_audio_target_account.clear();
            if cfg.rune_audio_external_target.is_none() {
                cfg.rune_audio_enabled = false;
            }
        }
        cfg.remove_account_from_launch_groups(account_id);
        if cfg
            .keep_battle_net_account_id
            .as_deref()
            .is_some_and(|id| id.eq_ignore_ascii_case(account_id))
        {
            cfg.keep_battle_net_account_id = None;
        }
    }
    if let Some(account_id) = &cfg.keep_battle_net_account_id {
        AccountManager::validate_account_id(account_id)?;
    }
    if previous.is_none_or(|old| old.launch_groups != cfg.launch_groups) {
        cfg.validate_launch_groups()?;
    }
    if previous.is_none_or(|old| old.window_frame_profiles != cfg.window_frame_profiles)
        && (cfg.window_frame_profiles.len() > 64
            || cfg.window_frame_profiles.iter().any(|profile| {
                profile.monitor_id.is_empty()
                    || !profile.scale_factor.is_finite()
                    || !(0.5..=8.0).contains(&profile.scale_factor)
                    || !profile.metrics.valid()
            }))
    {
        return Err(AppError::ConfigWriteError("窗口边框校准参数无效".into()));
    }
    // Migrated schemes can add layouts to a previously full library. Existing
    // layouts remain usable while the library is at or above the creation limit.
    if cfg.window_layouts.len() > crate::domain::window_layout::MAX_SAVED_LAYOUTS
        && previous.is_none_or(|config| config.window_layouts.len() < cfg.window_layouts.len())
    {
        return Err(AppError::ConfigWriteError("最多保存 64 个窗口布局".into()));
    }
    let library_changed = previous.is_none_or(|old| old.window_layouts != cfg.window_layouts);
    if library_changed {
        crate::domain::window_layout::validate_layout_configuration(
            &cfg.window_layouts,
            cfg.active_window_layout_id.as_deref(),
        )?;
    } else if previous.is_some_and(|old| old.active_window_layout_id != cfg.active_window_layout_id)
    {
        if let Some(id) = &cfg.active_window_layout_id {
            cfg.window_layouts
                .iter()
                .find(|layout| &layout.id == id)
                .ok_or_else(|| AppError::ConfigWriteError("所选窗口布局不存在".into()))?
                .validate()?;
        }
    }
    for group in &cfg.launch_groups {
        let layout_id = group
            .environment
            .as_ref()
            .and_then(|env| env.layout_id.as_ref());
        if let Some(id) =
            layout_id.filter(|id| !cfg.window_layouts.iter().any(|layout| &layout.id == *id))
        {
            let already_missing = previous.is_some_and(|old| {
                !old.window_layouts.iter().any(|layout| &layout.id == id)
                    && old.launch_groups.iter().any(|prior| {
                        prior.id == group.id
                            && prior
                                .environment
                                .as_ref()
                                .and_then(|env| env.layout_id.as_ref())
                                == Some(id)
                    })
            });
            if !already_missing {
                return Err(AppError::ConfigWriteError(format!(
                    "启动方案“{}”绑定的窗口布局不存在，请先调整该方案的布局绑定",
                    group.name
                )));
            }
        }
    }
    cfg.normalize_favorite_launch_group_ids();

    if !cfg.steam_path.trim().is_empty()
        && previous.is_none_or(|old| old.steam_path != cfg.steam_path)
    {
        crate::infrastructure::steam::installation(&cfg.steam_path)?;
    }
    if should_validate_installation_paths(previous, &cfg) {
        for (field, value, old_value) in [
            (
                "cn_battle_net_path",
                &cfg.cn_battle_net_path,
                previous.map(|c| &c.cn_battle_net_path),
            ),
            (
                "cn_game_path",
                &cfg.cn_game_path,
                previous.map(|c| &c.cn_game_path),
            ),
            (
                "global_game_path",
                &cfg.global_game_path,
                previous.map(|c| &c.global_game_path),
            ),
            (
                "cn_saved_games_path",
                &cfg.cn_saved_games_path,
                previous.map(|c| &c.cn_saved_games_path),
            ),
            (
                "global_saved_games_path",
                &cfg.global_saved_games_path,
                previous.map(|c| &c.global_saved_games_path),
            ),
        ] {
            if old_value != Some(value) || previous.is_some_and(|c| !c.first_run_complete) {
                validate_config_path_selection(field.to_string(), value.clone())?;
            }
        }
        validate_installation_paths(&cfg)?;
        for (path, previous_path) in [
            (
                &cfg.cn_saved_games_path,
                previous.map(|c| &c.cn_saved_games_path),
            ),
            (
                &cfg.global_saved_games_path,
                previous.map(|c| &c.global_saved_games_path),
            ),
        ] {
            if !path.is_empty() && previous_path != Some(path) {
                crate::infrastructure::launch_settings::ensure_template(Path::new(path))?;
            }
        }
    }
    cfg.resolve_rune_audio_target_account()?;

    Ok(cfg)
}

#[tauri::command(async)]
pub fn check_saved_games_settings(path: String) -> bool {
    saved_games_settings_exists(Path::new(&path))
}

/// 保存窗口几何信息（位置+尺寸）
#[tauri::command(async)]
pub fn save_window_geometry(
    state: tauri::State<'_, SharedState>,
    geometry: WindowGeometry,
) -> Result<(), AppError> {
    let _geometry = state.window_placement_io.lock();
    if state
        .window_writes_suspended
        .load(std::sync::atomic::Ordering::Acquire)
    {
        return Ok(());
    }
    GlobalConfig::save_geometry(&state.app_data_dir, &geometry)
}

/// 加载窗口几何信息（返回 None 表示从未保存过）
#[tauri::command]
pub fn load_window_geometry(
    state: tauri::State<'_, SharedState>,
) -> Result<Option<WindowGeometry>, AppError> {
    Ok(GlobalConfig::load_geometry(&state.app_data_dir))
}

/// 保存悬浮窗几何信息（位置+尺寸）
#[tauri::command(async)]
pub fn save_overlay_geometry(
    state: tauri::State<'_, SharedState>,
    geometry: WindowGeometry,
) -> Result<(), AppError> {
    let _geometry = state.window_placement_io.lock();
    if state
        .window_writes_suspended
        .load(std::sync::atomic::Ordering::Acquire)
    {
        return Ok(());
    }
    GlobalConfig::save_overlay_geometry_fn(&state.app_data_dir, &geometry)
}

/// 加载悬浮窗几何信息
#[tauri::command]
pub fn load_overlay_geometry(
    state: tauri::State<'_, SharedState>,
) -> Result<Option<WindowGeometry>, AppError> {
    Ok(GlobalConfig::load_overlay_geometry_fn(&state.app_data_dir))
}

#[tauri::command(async)]
pub fn save_stats_overlay_geometry(
    state: tauri::State<'_, SharedState>,
    geometry: WindowGeometry,
) -> Result<(), AppError> {
    let _geometry = state.window_placement_io.lock();
    if state
        .window_writes_suspended
        .load(std::sync::atomic::Ordering::Acquire)
    {
        return Ok(());
    }
    GlobalConfig::save_stats_overlay_geometry_fn(&state.app_data_dir, &geometry)
}

#[tauri::command]
pub fn load_stats_overlay_geometry(
    state: tauri::State<'_, SharedState>,
) -> Result<Option<WindowGeometry>, AppError> {
    Ok(GlobalConfig::load_stats_overlay_geometry_fn(
        &state.app_data_dir,
    ))
}

/// 保存当前选中的主题
#[tauri::command]
pub fn save_theme(
    state: tauri::State<'_, SharedState>,
    theme: String,
    window: tauri::Window,
) -> Result<(), AppError> {
    let is_overlay = window.label() == "overlay";
    let _ = mutate_loaded_global_config(state.inner(), window.app_handle(), move |cfg| {
        if is_overlay {
            cfg.theme_overlay = theme;
        } else {
            cfg.theme = theme;
        }
        Ok(true)
    })?;
    Ok(())
}
