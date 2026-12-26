use super::{
    commit_account_settings_transaction, complete_staged_account_deletion_after_config_commit,
    config_references_account, copy_account_settings_to_system,
    copy_system_settings_to_account_if_available, ensure_account_display_name_available,
    hydrate_meta_from_runtime_snapshot, mark_account_deletion_committed,
    normalized_account_display_name, prepare_battle_net_runtime_directory,
    recover_account_transactions, remove_account_directory_without_resurrection,
    replace_battle_net_snapshot, replace_path_with_backup, replace_registry_snapshot_with,
    resolve_account_runtime_snapshot, restore_staged_account_deletion, sibling_with_suffix,
    stage_account_directory, stage_account_directory_for_deletion, validate_runtime_snapshot_root,
    AccountDeletionPhase, AccountInitializationKind, AccountManager, AccountMeta,
    RegistryValueBackup, ACCOUNT_RUNTIME_SNAPSHOT_SCHEMA,
};
use crate::domain::account::ClientEdition;
use crate::domain::config::GlobalConfig;
use crate::error::AppError;
use std::path::PathBuf;

fn temp_dir(name: &str) -> PathBuf {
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
fn account_listing_distinguishes_empty_partial_and_unreadable_directories() {
    use super::{AccountCatalog, AccountManagerCatalog};

    let fresh = GlobalConfig {
        accounts_dir: String::new(),
        first_run_complete: false,
        ..GlobalConfig::default()
    };
    assert!(AccountManagerCatalog::new(&fresh)
        .list()
        .unwrap()
        .accounts
        .is_empty());

    let accounts = temp_dir("account_listing");
    let config = GlobalConfig {
        accounts_dir: accounts.to_string_lossy().into_owned(),
        first_run_complete: true,
        ..GlobalConfig::default()
    };
    let catalog = AccountManagerCatalog::new(&config);
    let empty = catalog.list().unwrap();
    assert!(empty.accounts.is_empty());
    assert_eq!(empty.skipped, 0);

    std::fs::create_dir(accounts.join("acount1")).unwrap();
    std::fs::write(accounts.join("acount1/account.json"), b"{").unwrap();
    assert!(catalog.list().is_err());

    std::fs::create_dir(accounts.join("acount2")).unwrap();
    AccountManager::save_meta(&config.accounts_dir, &AccountMeta::new("acount2")).unwrap();
    let partial = catalog.list().unwrap();
    assert_eq!(partial.accounts.len(), 1);
    assert_eq!(partial.accounts[0].id, "acount2");
    assert_eq!(partial.skipped, 1);

    std::fs::remove_dir_all(accounts).unwrap();
    assert!(catalog.list().is_err());
}

#[test]
fn account_query_retains_owned_battle_net_process_from_another_installation() {
    use crate::application::multi_instance::AccountRuntimePort;
    use std::sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    };

    let state = Arc::new(crate::state::AppState::new());
    let account = AccountMeta::new("acount1");
    let alive = Arc::new(AtomicBool::new(true));
    let process_alive = alive.clone();
    state
        .multi_instance()
        .instances()
        .record_launched_with_process(
            &account.id,
            42,
            "",
            Some(Arc::new(move || process_alive.load(Ordering::Acquire))),
        );
    let runtime = super::AccountManagerRuntime::new(&state);
    // No configured game path: only the retained process handle can prove
    // that this is the original Battle.net launch.
    let config = GlobalConfig::default();
    assert!(runtime.is_expected_game_process(&config, &account, 42));
    assert!(!runtime.is_expected_game_process(&config, &account, 43));
    assert!(!runtime.is_expected_game_process(&config, &AccountMeta::new("acount2"), 42));
    alive.store(false, Ordering::Release);
    assert!(!runtime.is_expected_game_process(&config, &account, 42));
}

#[test]
fn legacy_window_coordinates_become_a_position_capsule_without_losing_old_fields() {
    let accounts = temp_dir("legacy_window_position");
    let account_dir = accounts.join("acount1");
    std::fs::create_dir_all(&account_dir).unwrap();
    std::fs::write(
        account_dir.join("account.json"),
        serde_json::to_vec_pretty(&serde_json::json!({
            "id": "acount1",
            "display_name": "旧账号",
            "window_x": 128,
            "window_y": 256
        }))
        .unwrap(),
    )
    .unwrap();

    let meta = AccountManager::load_meta(accounts.to_str().unwrap(), "acount1").unwrap();

    assert_eq!((meta.window_x, meta.window_y), (Some(128), Some(256)));
    assert_eq!(meta.position_presets.len(), 1);
    assert_eq!(meta.position_presets[0].name, "原位置");
    assert_eq!(
        (meta.position_presets[0].x, meta.position_presets[0].y),
        (128, 256)
    );
    assert_eq!(
        meta.active_position_id.as_deref(),
        Some(meta.position_presets[0].id.as_str())
    );

    let _ = std::fs::remove_dir_all(accounts);
}

#[test]
fn legacy_account_without_complete_coordinates_keeps_position_disabled() {
    let accounts = temp_dir("legacy_window_position_disabled");
    let account_dir = accounts.join("acount1");
    std::fs::create_dir_all(&account_dir).unwrap();
    std::fs::write(
        account_dir.join("account.json"),
        serde_json::to_vec_pretty(&serde_json::json!({
            "id": "acount1",
            "window_x": 128
        }))
        .unwrap(),
    )
    .unwrap();

    let meta = AccountManager::load_meta(accounts.to_str().unwrap(), "acount1").unwrap();

    assert!(meta.position_presets.is_empty());
    assert!(meta.active_position_id.is_none());
    assert_eq!((meta.window_x, meta.window_y), (Some(128), None));

    let _ = std::fs::remove_dir_all(accounts);
}

#[test]
fn account_display_names_are_unique_after_trimming_and_case_folding() {
    let root = temp_dir("unique_display_name");
    let accounts = root.join("accounts");
    std::fs::create_dir_all(accounts.join("acount1")).unwrap();
    let mut existing = AccountMeta::new("acount1");
    existing.display_name = "Primary Account".to_string();
    AccountManager::save_meta(accounts.to_str().unwrap(), &existing).unwrap();

    assert!(ensure_account_display_name_available(
        accounts.to_str().unwrap(),
        "  primary account  ",
        None,
    )
    .is_err());
    assert!(ensure_account_display_name_available(
        accounts.to_str().unwrap(),
        "PRIMARY ACCOUNT",
        Some("acount1"),
    )
    .is_ok());
    assert!(ensure_account_display_name_available(
        accounts.to_str().unwrap(),
        "Secondary Account",
        None,
    )
    .is_ok());
    assert_eq!(
        normalized_account_display_name("  Primary Account  "),
        "primary account"
    );

    let _ = std::fs::remove_dir_all(root);
}

fn write_valid_runtime_snapshot(root: &std::path::Path, edition: &str) {
    let bnet = root.join("Battle.net");
    std::fs::create_dir_all(&bnet).unwrap();
    let product_key = if edition == "CN" { "osic" } else { "osi" };
    let games = serde_json::Map::from_iter([(product_key.to_string(), serde_json::json!({}))]);
    std::fs::write(
        bnet.join("Battle.net.config"),
        serde_json::to_vec(&serde_json::json!({
            "Client": {},
            "Games": games
        }))
        .unwrap(),
    )
    .unwrap();
    let registry = vec![RegistryValueBackup {
        name: "account".to_string(),
        value_type: 1,
        value_bytes: vec![1],
    }];
    std::fs::write(
        root.join("unified_auth.json"),
        serde_json::to_string(&registry).unwrap(),
    )
    .unwrap();
    std::fs::write(
        root.join("snapshot.json"),
        serde_json::to_string(&serde_json::json!({
            "schema_version": ACCOUNT_RUNTIME_SNAPSHOT_SCHEMA,
            "edition": edition,
            "created_at": "2026-08-24T00:00:00Z"
        }))
        .unwrap(),
    )
    .unwrap();
}

fn write_legacy_snapshot(root: &std::path::Path, game_keys: &[&str]) {
    let bnet = root.join("Battle.net");
    std::fs::create_dir_all(&bnet).unwrap();
    let games = game_keys
        .iter()
        .map(|key| ((*key).to_string(), serde_json::json!({})))
        .collect::<serde_json::Map<_, _>>();
    std::fs::write(
        bnet.join("Battle.net.config"),
        serde_json::to_vec(&serde_json::json!({ "Games": games })).unwrap(),
    )
    .unwrap();
    let registry = vec![RegistryValueBackup {
        name: "account".to_string(),
        value_type: 1,
        value_bytes: vec![1],
    }];
    std::fs::write(
        root.join("unified_auth.json"),
        serde_json::to_vec(&registry).unwrap(),
    )
    .unwrap();
}

#[test]
fn missing_system_settings_is_optional_for_account_creation() {
    let saved_games = temp_dir("missing_system_settings");
    let account_dir = temp_dir("account_without_settings");

    let copied = copy_system_settings_to_account_if_available(&saved_games, &account_dir).unwrap();

    assert!(!copied);
    assert!(!account_dir.join("Settings.json").exists());
    let _ = std::fs::remove_dir_all(saved_games);
    let _ = std::fs::remove_dir_all(account_dir);
}

#[test]
fn existing_system_settings_is_copied_to_account() {
    let saved_games = temp_dir("existing_system_settings");
    let account_dir = temp_dir("account_with_settings");
    std::fs::write(saved_games.join("Settings.json"), r#"{"VSync":1}"#).unwrap();

    let copied = copy_system_settings_to_account_if_available(&saved_games, &account_dir).unwrap();

    assert!(copied);
    assert_eq!(
        std::fs::read_to_string(account_dir.join("Settings.json")).unwrap(),
        r#"{"VSync":1}"#
    );
    let _ = std::fs::remove_dir_all(saved_games);
    let _ = std::fs::remove_dir_all(account_dir);
}

#[test]
fn invalid_system_settings_does_not_create_an_account_override_snapshot() {
    let saved_games = temp_dir("invalid_system_settings");
    let account_dir = temp_dir("account_without_valid_settings");
    for content in ["{}", "[]", "invalid JSON"] {
        std::fs::write(saved_games.join("Settings.json"), content).unwrap();
        assert!(copy_system_settings_to_account_if_available(&saved_games, &account_dir).is_err());
        assert!(!account_dir.join("Settings.json").exists());
    }
    let _ = std::fs::remove_dir_all(saved_games);
    let _ = std::fs::remove_dir_all(account_dir);
}

#[test]
fn customized_settings_requires_an_account_settings_file() {
    let saved_games = temp_dir("customized_settings_target");
    let account_dir = temp_dir("customized_settings_source");

    let error = copy_account_settings_to_system(&account_dir, &saved_games).unwrap_err();

    assert!(error.to_string().contains("账号 Settings.json 不存在"));
    let _ = std::fs::remove_dir_all(saved_games);
    let _ = std::fs::remove_dir_all(account_dir);
}

#[test]
fn mod_arguments_are_written_to_the_matching_edition() {
    let root = temp_dir("region_specific_mod_args");
    let config_path = root.join("Battle.net.config");
    std::fs::write(&config_path, r#"{"Games":{"osic":{},"osi":{}}}"#).unwrap();

    crate::battle_net_config::update_mod_args(&config_path, "osi", "-mod global").unwrap();

    let config: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&config_path).unwrap()).unwrap();
    assert_eq!(
        config["Games"]["osi"]["AdditionalLaunchArguments"],
        "-mod global"
    );
    assert!(config["Games"]["osic"]["AdditionalLaunchArguments"].is_null());
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn atomic_replace_replaces_an_existing_file() {
    let root = temp_dir("atomic_file_replace");
    let staged = root.join("unified_auth.json.tmp");
    let target = root.join("unified_auth.json");
    let backup = root.join("unified_auth.json.bak");
    std::fs::write(&staged, "new").unwrap();
    std::fs::write(&target, "old").unwrap();

    replace_path_with_backup(&staged, &target, &backup).unwrap();

    assert_eq!(std::fs::read_to_string(&target).unwrap(), "new");
    assert!(!staged.exists());
    assert!(!backup.exists());
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn atomic_replace_replaces_a_directory_and_cleans_stale_backup() {
    let root = temp_dir("atomic_dir_replace");
    let staged = root.join("Battle.net.tmp");
    let target = root.join("Battle.net");
    let backup = root.join("Battle.net.bak");
    std::fs::create_dir_all(&staged).unwrap();
    std::fs::create_dir_all(&target).unwrap();
    std::fs::create_dir_all(&backup).unwrap();
    std::fs::write(staged.join("new.txt"), "new").unwrap();
    std::fs::write(target.join("old.txt"), "old").unwrap();
    std::fs::write(backup.join("stale.txt"), "stale").unwrap();

    replace_path_with_backup(&staged, &target, &backup).unwrap();

    assert_eq!(
        std::fs::read_to_string(target.join("new.txt")).unwrap(),
        "new"
    );
    assert!(!target.join("old.txt").exists());
    assert!(!backup.exists());
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn atomic_replace_recovers_backup_when_target_is_missing() {
    let root = temp_dir("atomic_replace_interrupted");
    let staged = root.join("runtime.tmp");
    let target = root.join("runtime");
    let backup = root.join("runtime.bak");
    std::fs::create_dir_all(&staged).unwrap();
    std::fs::create_dir_all(&backup).unwrap();
    std::fs::write(staged.join("new.txt"), "new").unwrap();
    std::fs::write(backup.join("old.txt"), "old").unwrap();

    replace_path_with_backup(&staged, &target, &backup).unwrap();

    assert_eq!(
        std::fs::read_to_string(target.join("new.txt")).unwrap(),
        "new"
    );
    assert!(!backup.exists());
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn account_directory_staging_commits_metadata_and_runtime_together() {
    let root = temp_dir("account_directory_transaction");
    let account = root.join("acount1");
    std::fs::create_dir_all(account.join("runtime")).unwrap();
    std::fs::write(account.join("account.json"), "old-meta").unwrap();
    std::fs::write(account.join("runtime").join("old.txt"), "old").unwrap();

    let pending = stage_account_directory(&account).unwrap();
    std::fs::write(pending.staged_root.join("account.json"), "new-meta").unwrap();
    std::fs::write(pending.staged_root.join("runtime").join("new.txt"), "new").unwrap();
    pending.commit().unwrap();

    assert_eq!(
        std::fs::read_to_string(account.join("account.json")).unwrap(),
        "new-meta"
    );
    assert!(account.join("runtime").join("new.txt").is_file());
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn settings_and_customization_flag_commit_in_one_account_transaction() {
    let accounts = temp_dir("settings_account_transaction");
    let account = accounts.join("acount1");
    std::fs::create_dir_all(&account).unwrap();
    let mut meta = AccountMeta::new("acount1");
    AccountManager::save_meta(accounts.to_str().unwrap(), &meta).unwrap();
    std::fs::write(account.join("Settings.json"), r#"{"old":true}"#).unwrap();
    meta.has_customized_settings = true;

    commit_account_settings_transaction(accounts.to_str().unwrap(), &meta, r#"{"new":true}"#)
        .unwrap();

    assert_eq!(
        std::fs::read_to_string(account.join("Settings.json")).unwrap(),
        r#"{"new":true}"#
    );
    assert!(
        AccountManager::load_meta(accounts.to_str().unwrap(), "acount1")
            .unwrap()
            .has_customized_settings
    );
    assert!(!accounts.join("acount1.tmp").exists());
    assert!(!accounts.join("acount1.bak").exists());
    let _ = std::fs::remove_dir_all(accounts);
}

#[test]
fn new_account_ids_are_unique_even_before_a_directory_is_created() {
    let accounts = temp_dir("unique_account_ids");

    let first = AccountManager::next_id(accounts.to_str().unwrap());
    let second = AccountManager::next_id(accounts.to_str().unwrap());

    assert!(AccountManager::is_valid_account_id(&first));
    assert!(AccountManager::is_valid_account_id(&second));
    assert!(!first.starts_with("acount"));
    assert_ne!(first, second);
    let _ = std::fs::remove_dir_all(accounts);
}

#[test]
fn runtime_snapshot_rejects_a_different_client_edition() {
    let root = temp_dir("runtime_edition_mismatch");
    write_valid_runtime_snapshot(&root, "CN");

    let error = validate_runtime_snapshot_root(&root, ClientEdition::Global).unwrap_err();

    assert!(error.to_string().contains("拒绝跨版本恢复"));
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn runtime_snapshot_rejects_corrupt_battle_net_config() {
    let root = temp_dir("runtime_corrupt_bnet_config");
    write_valid_runtime_snapshot(&root, "Global");
    std::fs::write(root.join("Battle.net").join("Battle.net.config"), "{").unwrap();

    let error = validate_runtime_snapshot_root(&root, ClientEdition::Global).unwrap_err();

    assert!(error.to_string().contains("JSON 无效"));
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn runtime_snapshot_requires_the_expected_product_key() {
    let root = temp_dir("runtime_wrong_product_key");
    write_valid_runtime_snapshot(&root, "Global");
    std::fs::write(
        root.join("Battle.net").join("Battle.net.config"),
        r#"{"Games":{"osic":{}}}"#,
    )
    .unwrap();

    let error = validate_runtime_snapshot_root(&root, ClientEdition::Global).unwrap_err();

    assert!(error.to_string().contains("产品键 osi"));
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn legacy_snapshot_without_provenance_requires_a_unique_matching_product_key() {
    let matching = temp_dir("legacy_matching_product");
    write_legacy_snapshot(&matching, &["osi"]);
    let mut meta = AccountMeta::new("acount1");
    meta.initialized = true;
    assert!(resolve_account_runtime_snapshot(&matching, &meta, ClientEdition::Global).is_ok());

    let mismatch = temp_dir("legacy_mismatched_product");
    write_legacy_snapshot(&mismatch, &["osic"]);
    assert!(resolve_account_runtime_snapshot(&mismatch, &meta, ClientEdition::Global).is_err());

    let ambiguous = temp_dir("legacy_ambiguous_product");
    write_legacy_snapshot(&ambiguous, &["osi", "osic"]);
    assert!(resolve_account_runtime_snapshot(&ambiguous, &meta, ClientEdition::Global).is_err());

    let _ = std::fs::remove_dir_all(matching);
    let _ = std::fs::remove_dir_all(mismatch);
    let _ = std::fs::remove_dir_all(ambiguous);
}

#[test]
fn auth_sync_commits_only_valid_snapshots_and_preserves_default_mod() {
    let (root, cfg, meta) = auth_fixture();
    let runtime = root.join("acount1/runtime");
    let account = root.join("acount1");
    let auth_path = runtime.join("unified_auth.json");
    let meta_path = account.join("account.json");
    let original = std::fs::read(&auth_path).unwrap();
    let original_meta = std::fs::read(&meta_path).unwrap();
    let value = |name: &str, value_type| RegistryValueBackup {
        name: name.into(),
        value_type,
        value_bytes: vec![42],
    };
    for values in [
        vec![],
        vec![RegistryValueBackup {
            value_bytes: vec![],
            ..value("CN", 3)
        }],
        vec![RegistryValueBackup {
            value_bytes: vec![0, 0],
            ..value("CN", 1)
        }],
        vec![
            RegistryValueBackup {
                value_bytes: vec![1, 0, 0, 0],
                ..value("flag", 4)
            },
            RegistryValueBackup {
                value_bytes: vec![],
                ..value("CN", 3)
            },
        ],
        vec![value("CN", 99)],
        vec![value("CN", 3), value("cn", 3)],
    ] {
        let error =
            super::sync_back_to_account_inner(&account, &cfg, None, || Ok(values)).unwrap_err();
        assert!(error.to_string().contains("UnifiedAuth"), "{error}");
        assert_eq!(std::fs::read(&auth_path).unwrap(), original);
        assert_eq!(std::fs::read(&meta_path).unwrap(), original_meta);
        assert!(!root.join("acount1.tmp").exists());
    }

    super::sync_back_to_account_inner(&account, &cfg, Some(&meta.mod_args), || {
        Ok(vec![
            value("CN", 3),
            RegistryValueBackup {
                value_bytes: vec![],
                ..value("optional", 3)
            },
        ])
    })
    .unwrap();
    let saved: Vec<RegistryValueBackup> =
        serde_json::from_slice(&std::fs::read(auth_path).unwrap()).unwrap();
    assert_eq!(saved[0].value_bytes, vec![42]);
    assert_eq!(
        super::try_read_mod_args(&runtime.join("Battle.net/Battle.net.config"), "osic"),
        Some(meta.mod_args)
    );
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn valid_runtime_snapshot_is_the_authoritative_initialized_state() {
    let account_dir = temp_dir("runtime_hydrates_meta");
    write_valid_runtime_snapshot(&account_dir.join("runtime"), "Global");
    let mut meta = AccountMeta::new("acount1");
    meta.region = Some("NA".to_string());
    meta.auth_mode = Some("bnet".to_string());

    hydrate_meta_from_runtime_snapshot(&account_dir, &mut meta);

    assert!(meta.initialized);
    assert_eq!(meta.snapshot_edition.as_deref(), Some("Global"));
    assert_eq!(meta.last_reset_at.as_deref(), Some("2026-08-24T00:00:00Z"));
    let _ = std::fs::remove_dir_all(account_dir);
}

#[test]
fn account_listing_recovers_an_interrupted_directory_swap() {
    let accounts = temp_dir("account_list_recovers_backup");
    let backup = accounts.join("acount1.bak");
    std::fs::create_dir_all(&backup).unwrap();
    std::fs::write(backup.join("account.json"), "{}").unwrap();

    let ids = AccountManager::list_ids(accounts.to_str().unwrap());

    assert_eq!(ids, vec!["acount1".to_string()]);
    assert!(accounts.join("acount1").is_dir());
    assert!(!backup.exists());
    let _ = std::fs::remove_dir_all(accounts);
}

#[test]
fn startup_recovery_rolls_back_when_backup_and_staging_both_exist() {
    let accounts = temp_dir("startup_recovers_account_transaction");
    let backup = accounts.join("acount1.bak");
    let staged = accounts.join("acount1.tmp");
    std::fs::create_dir_all(&backup).unwrap();
    std::fs::create_dir_all(&staged).unwrap();
    std::fs::write(backup.join("account.json"), "old").unwrap();
    std::fs::write(staged.join("account.json"), "new").unwrap();

    recover_account_transactions(accounts.to_str().unwrap(), None);

    assert_eq!(
        std::fs::read_to_string(accounts.join("acount1").join("account.json")).unwrap(),
        "old"
    );
    assert!(!backup.exists());
    assert!(!staged.exists());
    let _ = std::fs::remove_dir_all(accounts);
}

#[test]
fn save_meta_never_recreates_a_deleted_account_directory() {
    let accounts = temp_dir("save_meta_no_resurrection");
    let meta = AccountMeta::new("acount1");

    let error = AccountManager::save_meta(accounts.to_str().unwrap(), &meta).unwrap_err();

    assert!(matches!(error, AppError::AccountNotFound(_)));
    assert!(!accounts.join("acount1").exists());
    let _ = std::fs::remove_dir_all(accounts);
}

#[test]
fn permanent_delete_cannot_be_undone_by_startup_recovery() {
    let accounts = temp_dir("delete_no_backup_resurrection");
    let account = accounts.join("acount1");
    let staged = accounts.join("acount1.tmp");
    let backup = accounts.join("acount1.bak");
    for directory in [&account, &staged, &backup] {
        std::fs::create_dir_all(directory).unwrap();
        std::fs::write(directory.join("account.json"), "{}").unwrap();
    }

    remove_account_directory_without_resurrection(&account, "acount1").unwrap();
    recover_account_transactions(accounts.to_str().unwrap(), None);

    assert!(!account.exists());
    assert!(!staged.exists());
    assert!(!backup.exists());
    assert!(AccountManager::list_ids(accounts.to_str().unwrap()).is_empty());
    let _ = std::fs::remove_dir_all(accounts);
}

#[test]
fn staged_account_deletion_can_be_rolled_back_before_commit() {
    let accounts = temp_dir("delete_transaction_rollback");
    let account = accounts.join("acount1");
    std::fs::create_dir_all(&account).unwrap();
    std::fs::write(account.join("account.json"), "recoverable").unwrap();

    let staged = stage_account_directory_for_deletion(&account, "acount1", false).unwrap();
    assert!(!account.exists());
    assert!(staged.staged_dir.is_dir());

    restore_staged_account_deletion(&staged).unwrap();
    assert_eq!(
        std::fs::read_to_string(account.join("account.json")).unwrap(),
        "recoverable"
    );
    assert!(!staged.staged_dir.exists());
    let _ = std::fs::remove_dir_all(accounts);
}

#[test]
fn deletion_rollback_preserves_conflicting_directories_and_journal() {
    let accounts = temp_dir("delete_transaction_conflict");
    let account = accounts.join("acount1");
    std::fs::create_dir_all(&account).unwrap();
    std::fs::write(account.join("account.json"), "original").unwrap();
    let staged = stage_account_directory_for_deletion(&account, "acount1", false).unwrap();
    std::fs::create_dir_all(&account).unwrap();
    std::fs::write(account.join("account.json"), "conflict").unwrap();

    let error = restore_staged_account_deletion(&staged).unwrap_err();

    assert!(error.to_string().contains("恢复冲突"));
    assert!(account.is_dir());
    assert!(staged.staged_dir.is_dir());
    assert!(staged.journal_path.is_file());
    let _ = std::fs::remove_dir_all(accounts);
}

#[test]
fn deletion_reference_matching_accepts_uuid_case_aliases() {
    let stored_id = "550e8400-e29b-41d4-a716-446655440000";
    let requested_id = stored_id.to_ascii_uppercase();
    let audio_config = GlobalConfig {
        rune_audio_target_account: stored_id.to_string(),
        ..GlobalConfig::default()
    };
    assert!(config_references_account(&audio_config, &requested_id));

    let battle_net_config = GlobalConfig {
        keep_battle_net_account_id: Some(format!(" {stored_id} ")),
        ..GlobalConfig::default()
    };
    assert!(config_references_account(&battle_net_config, &requested_id));

    let group_config = GlobalConfig {
        launch_groups: vec![crate::commands::global_config::LaunchGroup {
            revision: 0,
            environment: None,
            id: "group".to_string(),
            name: "Group".to_string(),
            account_ids: Vec::new(),
            members: vec![crate::commands::global_config::LaunchGroupMember {
                account_id: stored_id.to_string(),
                ..crate::commands::global_config::LaunchGroupMember::default()
            }],
        }],
        ..GlobalConfig::default()
    };
    assert!(config_references_account(&group_config, &requested_id));
}

#[test]
fn startup_recovers_an_interrupted_account_deletion() {
    let accounts = temp_dir("delete_transaction_startup_recovery");
    let staged = accounts.join("acount1.deleting");
    std::fs::create_dir_all(&staged).unwrap();
    std::fs::write(staged.join("account.json"), "recoverable").unwrap();

    recover_account_transactions(accounts.to_str().unwrap(), None);

    assert_eq!(
        std::fs::read_to_string(accounts.join("acount1").join("account.json")).unwrap(),
        "recoverable"
    );
    assert!(!staged.exists());
    let _ = std::fs::remove_dir_all(accounts);
}

#[test]
fn startup_cleans_orphaned_deletion_journal_artifacts() {
    let accounts = temp_dir("delete_transaction_orphan_journal");
    let temporary = accounts.join("acount1.delete.json.tmp");
    let backup = accounts.join("acount1.delete.json.bak");
    std::fs::write(&temporary, "prepared").unwrap();
    std::fs::write(&backup, "older").unwrap();

    recover_account_transactions(accounts.to_str().unwrap(), None);

    assert!(!temporary.exists());
    assert!(!backup.exists());
    let _ = std::fs::remove_dir_all(accounts);
}

#[test]
fn committed_deletion_journal_finishes_cleanup_after_restart() {
    let accounts = temp_dir("delete_transaction_committed_recovery");
    let account = accounts.join("acount1");
    std::fs::create_dir_all(&account).unwrap();
    std::fs::write(account.join("account.json"), "delete-me").unwrap();
    let mut staged = stage_account_directory_for_deletion(&account, "acount1", false).unwrap();
    mark_account_deletion_committed(&mut staged).unwrap();

    recover_account_transactions(accounts.to_str().unwrap(), None);
    recover_account_transactions(accounts.to_str().unwrap(), None);

    assert!(!account.exists());
    assert!(!staged.staged_dir.exists());
    assert!(!staged.journal_path.exists());
    let _ = std::fs::remove_dir_all(accounts);
}

#[test]
fn uninstalled_committed_temporary_journal_does_not_cross_commit_point() {
    let accounts = temp_dir("delete_transaction_uninstalled_commit");
    let account = accounts.join("acount1");
    std::fs::create_dir_all(&account).unwrap();
    std::fs::write(account.join("account.json"), "recoverable").unwrap();
    let staged = stage_account_directory_for_deletion(&account, "acount1", false).unwrap();
    let temporary = sibling_with_suffix(&staged.journal_path, ".tmp").unwrap();
    let mut committed = staged.journal.clone();
    committed.phase = AccountDeletionPhase::Committed;
    std::fs::write(&temporary, serde_json::to_vec_pretty(&committed).unwrap()).unwrap();

    // The durable linearization point is installing `.tmp` as the primary
    // journal. While the old Prepared primary still exists, recovery must
    // roll back even if a fully written Committed temporary is present.
    recover_account_transactions(accounts.to_str().unwrap(), None);

    assert_eq!(
        std::fs::read_to_string(account.join("account.json")).unwrap(),
        "recoverable"
    );
    assert!(!staged.staged_dir.exists());
    assert!(!staged.journal_path.exists());
    assert!(!temporary.exists());
    let _ = std::fs::remove_dir_all(accounts);
}

#[test]
fn committed_temporary_journal_wins_after_primary_rotation() {
    let accounts = temp_dir("delete_transaction_rotated_primary");
    let account = accounts.join("acount1");
    std::fs::create_dir_all(&account).unwrap();
    std::fs::write(account.join("account.json"), "delete-me").unwrap();
    let staged = stage_account_directory_for_deletion(&account, "acount1", false).unwrap();
    let temporary = sibling_with_suffix(&staged.journal_path, ".tmp").unwrap();
    let backup = sibling_with_suffix(&staged.journal_path, ".bak").unwrap();
    let mut committed = staged.journal.clone();
    committed.phase = AccountDeletionPhase::Committed;
    std::fs::write(&temporary, serde_json::to_vec_pretty(&committed).unwrap()).unwrap();
    std::fs::rename(&staged.journal_path, &backup).unwrap();

    // Once the Prepared primary has been rotated away, the committed
    // temporary is the leading valid candidate and deletion must finish.
    recover_account_transactions(accounts.to_str().unwrap(), None);

    assert!(!account.exists());
    assert!(!staged.staged_dir.exists());
    assert!(!staged.journal_path.exists());
    assert!(!temporary.exists());
    assert!(!backup.exists());
    let _ = std::fs::remove_dir_all(accounts);
}

#[test]
fn committed_config_with_marker_failure_preserves_staged_account_evidence() {
    let accounts = temp_dir("delete_transaction_marker_failure");
    let account = accounts.join("acount1");
    std::fs::create_dir_all(&account).unwrap();
    std::fs::write(account.join("account.json"), "preserved").unwrap();
    let mut staged = stage_account_directory_for_deletion(&account, "acount1", true).unwrap();
    let original_journal = staged.journal_path.clone();
    staged.journal_path = accounts.join("missing-parent").join("acount1.delete.json");

    let completion = complete_staged_account_deletion_after_config_commit(&mut staged);
    let error = completion.result.unwrap_err();

    assert!(completion.should_retire_account_id);
    assert!(error.to_string().contains("已保留完整账号目录"));
    assert!(!account.exists());
    assert!(staged.staged_dir.is_dir());
    assert!(original_journal.is_file());
    assert_eq!(
        std::fs::read_to_string(staged.staged_dir.join("account.json")).unwrap(),
        "preserved"
    );
    let _ = std::fs::remove_dir_all(accounts);
}

#[test]
fn startup_recovery_preserves_conflicting_account_directories_and_journal() {
    let accounts = temp_dir("delete_transaction_startup_conflict");
    let account = accounts.join("acount1");
    std::fs::create_dir_all(&account).unwrap();
    std::fs::write(account.join("account.json"), "original").unwrap();
    let staged = stage_account_directory_for_deletion(&account, "acount1", false).unwrap();
    std::fs::create_dir_all(&account).unwrap();
    std::fs::write(account.join("account.json"), "conflict").unwrap();

    recover_account_transactions(accounts.to_str().unwrap(), None);

    assert_eq!(
        std::fs::read_to_string(account.join("account.json")).unwrap(),
        "conflict"
    );
    assert_eq!(
        std::fs::read_to_string(staged.staged_dir.join("account.json")).unwrap(),
        "original"
    );
    assert!(staged.journal_path.is_file());
    let _ = std::fs::remove_dir_all(accounts);
}

#[test]
fn valid_committed_backup_survives_a_corrupt_primary_journal() {
    let accounts = temp_dir("delete_transaction_corrupt_primary");
    let account = accounts.join("acount1");
    std::fs::create_dir_all(&account).unwrap();
    std::fs::write(account.join("account.json"), "delete-me").unwrap();
    let mut staged = stage_account_directory_for_deletion(&account, "acount1", false).unwrap();
    mark_account_deletion_committed(&mut staged).unwrap();
    let backup = sibling_with_suffix(&staged.journal_path, ".bak").unwrap();
    std::fs::copy(&staged.journal_path, &backup).unwrap();
    std::fs::write(&staged.journal_path, "corrupt").unwrap();

    recover_account_transactions(accounts.to_str().unwrap(), None);
    recover_account_transactions(accounts.to_str().unwrap(), None);

    assert!(!account.exists());
    assert!(!staged.staged_dir.exists());
    assert!(!staged.journal_path.exists());
    assert!(!backup.exists());
    let _ = std::fs::remove_dir_all(accounts);
}

#[test]
fn valid_committed_backup_survives_a_corrupt_temporary_journal() {
    let accounts = temp_dir("delete_transaction_corrupt_temporary");
    let account = accounts.join("acount1");
    std::fs::create_dir_all(&account).unwrap();
    std::fs::write(account.join("account.json"), "delete-me").unwrap();
    let mut staged = stage_account_directory_for_deletion(&account, "acount1", false).unwrap();
    mark_account_deletion_committed(&mut staged).unwrap();
    let temporary = sibling_with_suffix(&staged.journal_path, ".tmp").unwrap();
    let backup = sibling_with_suffix(&staged.journal_path, ".bak").unwrap();
    std::fs::copy(&staged.journal_path, &backup).unwrap();
    std::fs::remove_file(&staged.journal_path).unwrap();
    std::fs::write(&temporary, "corrupt").unwrap();

    recover_account_transactions(accounts.to_str().unwrap(), None);
    recover_account_transactions(accounts.to_str().unwrap(), None);

    assert!(!account.exists());
    assert!(!staged.staged_dir.exists());
    assert!(!temporary.exists());
    assert!(!backup.exists());
    let _ = std::fs::remove_dir_all(accounts);
}

#[test]
fn prepared_deletion_restores_when_config_still_references_account() {
    let accounts = temp_dir("delete_transaction_precommit_recovery");
    let account = accounts.join("acount1");
    std::fs::create_dir_all(&account).unwrap();
    std::fs::write(account.join("account.json"), "recoverable").unwrap();
    let staged = stage_account_directory_for_deletion(&account, "acount1", true).unwrap();
    let config = GlobalConfig {
        rune_audio_target_account: "acount1".to_string(),
        ..GlobalConfig::default()
    };

    recover_account_transactions(accounts.to_str().unwrap(), Some(&config));

    assert!(account.is_dir());
    assert!(!staged.staged_dir.exists());
    assert!(!staged.journal_path.exists());
    let _ = std::fs::remove_dir_all(accounts);
}

#[test]
fn prepared_deletion_finishes_when_config_commit_removed_references() {
    let accounts = temp_dir("delete_transaction_postcommit_recovery");
    let account = accounts.join("acount1");
    std::fs::create_dir_all(&account).unwrap();
    std::fs::write(account.join("account.json"), "delete-me").unwrap();
    let staged = stage_account_directory_for_deletion(&account, "acount1", true).unwrap();
    let committed_config = GlobalConfig::default();

    recover_account_transactions(accounts.to_str().unwrap(), Some(&committed_config));

    assert!(!account.exists());
    assert!(!staged.staged_dir.exists());
    assert!(!staged.journal_path.exists());
    let _ = std::fs::remove_dir_all(accounts);
}

#[test]
fn atomic_replace_rolls_back_when_installing_staged_path_fails() {
    let root = temp_dir("atomic_replace_rollback");
    let target = root.join("Battle.net");
    let staged = target.join("Battle.net.tmp");
    let backup = root.join("Battle.net.bak");
    std::fs::create_dir_all(&staged).unwrap();
    std::fs::write(target.join("old.txt"), "old").unwrap();
    std::fs::write(staged.join("new.txt"), "new").unwrap();

    let error = replace_path_with_backup(&staged, &target, &backup).unwrap_err();

    assert!(error.to_string().contains("替换"));
    assert_eq!(
        std::fs::read_to_string(target.join("old.txt")).unwrap(),
        "old"
    );
    assert!(target.join("Battle.net.tmp").join("new.txt").is_file());
    assert!(!backup.exists());
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn battle_net_snapshot_requires_config_and_preserves_existing_target() {
    let root = temp_dir("battle_net_snapshot_missing_config");
    let source = root.join("system-battle-net");
    let target = root.join("account").join("Battle.net");
    std::fs::create_dir_all(&source).unwrap();
    std::fs::create_dir_all(&target).unwrap();
    std::fs::write(target.join("old.txt"), "old").unwrap();

    let error = replace_battle_net_snapshot(&source, &target).unwrap_err();

    assert!(error.to_string().contains("Battle.net.config"));
    assert_eq!(
        std::fs::read_to_string(target.join("old.txt")).unwrap(),
        "old"
    );
    assert!(!root.join("account").join("Battle.net.tmp").exists());
    assert!(!root.join("account").join("Battle.net.bak").exists());
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn new_bnet_initialization_clears_shared_roaming_without_a_snapshot() {
    let root = temp_dir("new_bnet_clean_runtime");
    let snapshot = root.join("account").join("Battle.net");
    let system = root.join("system").join("Battle.net");
    std::fs::create_dir_all(&system).unwrap();
    std::fs::write(system.join("previous-account.txt"), "old").unwrap();

    prepare_battle_net_runtime_directory(&snapshot, &system, AccountInitializationKind::New)
        .unwrap();

    assert!(
        !system.exists(),
        "新账号没有快照时必须清空上一账号的共享 Battle.net 目录"
    );
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn new_bnet_initialization_ignores_an_existing_account_snapshot() {
    let root = temp_dir("new_bnet_ignores_snapshot");
    let snapshot = root.join("account").join("Battle.net");
    let system = root.join("system").join("Battle.net");
    std::fs::create_dir_all(&snapshot).unwrap();
    std::fs::create_dir_all(&system).unwrap();
    std::fs::write(snapshot.join("Battle.net.config"), r#"{"Client":{}}"#).unwrap();
    std::fs::write(snapshot.join("wrong-edition.txt"), "old").unwrap();
    std::fs::write(system.join("previous-account.txt"), "old").unwrap();

    prepare_battle_net_runtime_directory(&snapshot, &system, AccountInitializationKind::New)
        .unwrap();

    assert!(!system.exists());
    assert!(snapshot.join("wrong-edition.txt").is_file());
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn existing_bnet_snapshot_replaces_shared_roaming_without_merging() {
    let root = temp_dir("exact_bnet_runtime_replace");
    let snapshot = root.join("account").join("Battle.net");
    let system = root.join("system").join("Battle.net");
    std::fs::create_dir_all(&snapshot).unwrap();
    std::fs::create_dir_all(&system).unwrap();
    std::fs::write(snapshot.join("Battle.net.config"), r#"{"Client":{}}"#).unwrap();
    std::fs::write(snapshot.join("current.txt"), "new").unwrap();
    std::fs::write(system.join("previous-account.txt"), "old").unwrap();

    prepare_battle_net_runtime_directory(
        &snapshot,
        &system,
        AccountInitializationKind::Reinitialize,
    )
    .unwrap();

    assert_eq!(
        std::fs::read_to_string(system.join("current.txt")).unwrap(),
        "new"
    );
    assert!(!system.join("previous-account.txt").exists());
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn exact_registry_restore_clears_before_writing() {
    use std::cell::RefCell;
    let order = RefCell::new(Vec::new());
    let backups = vec![RegistryValueBackup {
        name: "account".to_string(),
        value_type: 1,
        value_bytes: vec![1],
    }];

    replace_registry_snapshot_with(
        &backups,
        || {
            order.borrow_mut().push("read");
            Ok(Vec::new())
        },
        || {
            order.borrow_mut().push("clear");
            Ok(())
        },
        |_| {
            order.borrow_mut().push("write");
            Ok(())
        },
    )
    .unwrap();

    assert_eq!(*order.borrow(), vec!["read", "clear", "write"]);
}

#[test]
fn invalid_registry_type_is_rejected_before_clearing() {
    use std::cell::Cell;
    let backups = vec![RegistryValueBackup {
        name: "account".to_string(),
        value_type: 999,
        value_bytes: vec![1],
    }];
    let cleared = Cell::new(false);

    let error = replace_registry_snapshot_with(
        &backups,
        || Ok(Vec::new()),
        || {
            cleared.set(true);
            Ok(())
        },
        |_| Ok(()),
    )
    .unwrap_err();

    assert!(error.to_string().contains("不支持"));
    assert!(!cleared.get());
}

#[test]
fn exact_registry_restore_rejects_an_empty_snapshot_before_clearing() {
    use std::cell::Cell;
    let cleared = Cell::new(false);
    let error = replace_registry_snapshot_with(
        &[],
        || Ok(Vec::new()),
        || {
            cleared.set(true);
            Ok(())
        },
        |_| Ok(()),
    )
    .unwrap_err();

    assert!(error.to_string().contains("为空"));
    assert!(!cleared.get());
}

#[test]
fn registry_write_failure_clears_partial_values_again() {
    use std::cell::Cell;
    let clear_count = Cell::new(0);
    let backups = vec![RegistryValueBackup {
        name: "account".to_string(),
        value_type: 1,
        value_bytes: vec![1],
    }];

    let error = replace_registry_snapshot_with(
        &backups,
        || Ok(Vec::new()),
        || {
            clear_count.set(clear_count.get() + 1);
            Ok(())
        },
        |_| {
            Err(AppError::RegistryError(
                "injected write failure".to_string(),
            ))
        },
    )
    .unwrap_err();

    assert!(error.to_string().contains("injected write failure"));
    assert_eq!(clear_count.get(), 2);
}

#[test]
fn registry_write_failure_restores_the_original_values() {
    use std::cell::{Cell, RefCell};
    let target = vec![RegistryValueBackup {
        name: "new-account".to_string(),
        value_type: 1,
        value_bytes: vec![2],
    }];
    let original = vec![RegistryValueBackup {
        name: "old-account".to_string(),
        value_type: 1,
        value_bytes: vec![1],
    }];
    let write_count = Cell::new(0);
    let restored = RefCell::new(Vec::new());

    let error = replace_registry_snapshot_with(
        &target,
        || Ok(original.clone()),
        || Ok(()),
        |values| {
            let attempt = write_count.get();
            write_count.set(attempt + 1);
            if attempt == 0 {
                Err(AppError::RegistryError(
                    "injected write failure".to_string(),
                ))
            } else {
                restored.replace(values.to_vec());
                Ok(())
            }
        },
    )
    .unwrap_err();

    assert!(error.to_string().contains("已恢复原注册表状态"));
    assert_eq!(restored.borrow()[0].name, "old-account");
}

#[test]
fn partial_clear_failure_also_restores_the_original_values() {
    use std::cell::{Cell, RefCell};
    let target = vec![RegistryValueBackup {
        name: "new-account".to_string(),
        value_type: 1,
        value_bytes: vec![2],
    }];
    let original = vec![RegistryValueBackup {
        name: "old-account".to_string(),
        value_type: 1,
        value_bytes: vec![1],
    }];
    let clear_count = Cell::new(0);
    let restored = RefCell::new(Vec::new());

    let error = replace_registry_snapshot_with(
        &target,
        || Ok(original.clone()),
        || {
            let attempt = clear_count.get();
            clear_count.set(attempt + 1);
            if attempt == 0 {
                Err(AppError::RegistryError(
                    "injected clear failure".to_string(),
                ))
            } else {
                Ok(())
            }
        },
        |values| {
            restored.replace(values.to_vec());
            Ok(())
        },
    )
    .unwrap_err();

    assert!(error.to_string().contains("已恢复原注册表状态"));
    assert_eq!(restored.borrow()[0].name, "old-account");
}

#[test]
fn recovery_preserves_the_only_metadata_copy_and_retries_when_backup_is_available() {
    let root = temp_dir("retry_meta_recovery");
    let account = root.join("acount1");
    std::fs::create_dir_all(&account).unwrap();
    let meta = account.join("account.json");
    let staged = account.join("account.json.tmp");
    let backup = account.join("account.json.bak");
    std::fs::write(&staged, b"staged").unwrap();
    recover_account_transactions(root.to_str().unwrap(), None);
    assert_eq!(std::fs::read(&staged).unwrap(), b"staged");
    assert!(!meta.exists());
    std::fs::write(&backup, b"original").unwrap();
    for _ in 0..2 {
        recover_account_transactions(root.to_str().unwrap(), None);
    }
    assert_eq!(std::fs::read(&meta).unwrap(), b"original");
    assert!(!staged.exists() && !backup.exists());
    std::fs::remove_dir_all(root).unwrap();
}

#[cfg(windows)]
#[test]
fn busy_account_rejects_commit_and_can_be_retried_without_stale_staging() {
    use std::os::windows::fs::OpenOptionsExt;
    let root = temp_dir("busy_commit");
    let account = root.join("acount1");
    std::fs::create_dir_all(&account).unwrap();
    let meta = AccountMeta::new("acount1");
    let original = serde_json::to_vec(&meta).unwrap();
    std::fs::write(account.join("account.json"), &original).unwrap();
    let settings = account.join("Settings.json");
    std::fs::write(&settings, b"old").unwrap();
    // Hold a Windows directory handle without FILE_SHARE_DELETE.
    let handle = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(3)
        .custom_flags(0x02000000)
        .open(&account)
        .unwrap();
    let commit = || commit_account_settings_transaction(root.to_str().unwrap(), &meta, "{}");
    assert!(commit().is_err());
    assert_eq!(std::fs::read(&settings).unwrap(), b"old");
    assert_eq!(
        std::fs::read(account.join("account.json")).unwrap(),
        original
    );
    assert!(!root.join("acount1.tmp").exists());
    drop(handle);
    commit().unwrap();
    assert_eq!(std::fs::read(&settings).unwrap(), b"{}");
    assert!(!root.join("acount1.bak").exists());
    std::fs::remove_dir_all(root).unwrap();
}

fn auth_fixture() -> (PathBuf, GlobalConfig, AccountMeta) {
    let root = temp_dir("auth_sync");
    let account = root.join("acount1");
    let runtime = account.join("runtime");
    write_valid_runtime_snapshot(&runtime, "CN");
    write_valid_runtime_snapshot(&root, "CN");
    std::fs::write(root.join("D2R.exe"), b"test").unwrap();
    std::fs::write(root.join("Battle.net.exe"), b"test").unwrap();
    let cfg = GlobalConfig {
        accounts_dir: root.to_string_lossy().into_owned(),
        cn_game_path: root.to_string_lossy().into_owned(),
        cn_battle_net_path: root.join("Battle.net.exe").to_string_lossy().into_owned(),
        app_data_roaming_bnet_path: root.join("Battle.net").to_string_lossy().into_owned(),
        ..GlobalConfig::default()
    };
    let mut meta = AccountMeta::new("acount1");
    meta.region = Some("CN".into());
    meta.auth_mode = Some("bnet".into());
    meta.mod_args = "-mod default -txt".into();
    let meta_path = account.join("account.json");
    let original_meta = serde_json::to_vec(&meta).unwrap();
    std::fs::write(&meta_path, &original_meta).unwrap();
    (root, cfg, meta)
}

#[tokio::test]
async fn launch_acceptance_exercises_real_snapshot_commit_and_queue_stop() {
    use crate::application::multi_instance::launch_queue_can_continue;
    use crate::commands::launch::settle_game_attempt;
    for (failure, closed, write_error) in [
        (None, true, false),
        (None, true, true),
        (Some("启动已被用户取消"), false, false),
        (Some("游戏进程已退出"), true, false),
        (Some("等待登录超时"), false, true),
    ] {
        let (root, cfg, meta) = auth_fixture();
        let account = root.join(&meta.id);
        let auth = account.join("runtime/unified_auth.json");
        let before = std::fs::read(&auth).unwrap();
        let sibling = root.join("acount2");
        std::fs::create_dir(&sibling).unwrap();
        std::fs::write(sibling.join("account.json"), b"untouched").unwrap();
        let sync = async {
            super::sync_back_to_account_inner(&account, &cfg, Some(&meta.mod_args), || {
                if write_error {
                    return Err(AppError::RegistryError("模拟导出失败".into()));
                }
                Ok(vec![RegistryValueBackup {
                    name: "CN".into(),
                    value_type: 3,
                    value_bytes: vec![77],
                }])
            })
            .map_err(|e| e.to_string())
        };
        let events = std::cell::RefCell::new(Vec::new());
        let outcome =
            settle_game_attempt(&meta.id, 42, closed, failure, sync, |step, status, _| {
                events.borrow_mut().push(format!("{step}/{status}"))
            })
            .await;
        let success = failure.is_none() && !write_error;
        assert_eq!(outcome.is_ok(), success);
        assert_eq!(launch_queue_can_continue(outcome.is_ok(), closed), success);
        if let Err(result) = outcome {
            assert!(!result.success);
            assert_eq!(result.d2r_pid, Some(42));
            assert_eq!(result.mutex_killed, closed);
            assert!(result
                .error
                .unwrap()
                .contains(failure.unwrap_or("模拟导出失败")));
            assert_eq!(events.borrow().last().unwrap(), "done/error");
        }
        assert_eq!(std::fs::read(&auth).unwrap() == before, write_error);
        assert_eq!(
            std::fs::read(sibling.join("account.json")).unwrap(),
            b"untouched"
        );
        assert!(!root.join("acount1.tmp").exists() && !root.join("acount1.bak").exists());
        let reloaded = AccountManager::load_meta(&cfg.accounts_dir, &meta.id).unwrap();
        assert_eq!(reloaded.mod_args, meta.mod_args);
        std::fs::remove_dir_all(root).unwrap();
    }
}
