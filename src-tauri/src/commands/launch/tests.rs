use super::{
    apply_temporary_graphics_override_at_path, battle_net_account_to_keep,
    battle_net_launch_argument, parse_windows_command_line, persist_window_position,
    preflight_accounts, replace_bnet_roaming_snapshot, unique_account_window_executable,
    validate_legacy_reg_sections, LaunchGraphicsOverride,
};
use crate::commands::account::{AccountManager, AccountMeta};
use crate::domain::config::GlobalConfig;
use crate::launch_context::ContextPurpose;
use crate::state::{AccountLifecycleLease, AppState};

#[test]
fn steam_forwards_bohub_arguments_with_one_region_address() {
    let mods = "-mod BoHub -txt -assettestmode 1";
    let expected =
        parse_windows_command_line(&format!("-address kr.actual.battle.net {mods}")).unwrap();
    assert_eq!(
        super::steam_game_arguments("KR", parse_windows_command_line(mods).unwrap()),
        expected
    );
    assert_eq!(
        super::steam_game_arguments("EU", expected.clone()),
        expected
    );
}

#[test]
fn battle_net_game_uses_new_pid_and_actual_path_even_when_directory_differs() {
    let configured = std::path::PathBuf::from(r"C:\configured\D2R.exe");
    let actual = std::path::PathBuf::from(r"D:\battle-net-game\D2R.exe");
    let games = vec![(10, Some(configured.clone())), (20, Some(actual.clone()))];
    let mut tracker = super::game_process::BattleNetGameTracker::default();
    tracker.submitted(vec![10]);
    assert_eq!(tracker.observe(&games), Ok(Some((20, actual.clone()))));
    let warning = super::battle_net_game_directory_warning(&actual, &configured).unwrap();
    assert!(warning.contains("本次启动将继续"));
    assert!(warning.contains("当前战网运行的游戏目录与软件配置目录不一致"));
    assert!(super::battle_net_game_directory_warning(&actual, &actual).is_none());
    let mut next = super::game_process::BattleNetGameTracker::default();
    next.submitted(vec![10, 20]);
    assert_eq!(next.observe(&games), Ok(None));
}

fn successful_game_launch(id: &str) -> super::LaunchResult {
    super::LaunchResult {
        account_id: id.into(),
        success: true,
        d2r_pid: Some(123),
        error: None,
        mutex_killed: true,
    }
}

#[test]
fn retained_battle_net_uses_the_selected_account_even_when_it_was_not_last() {
    let results = vec![
        successful_game_launch("acount1"),
        successful_game_launch("acount2"),
    ];
    assert_eq!(
        battle_net_account_to_keep(Some("  ACOUNT1  "), &results, false),
        Some("acount1")
    );
    assert_eq!(battle_net_account_to_keep(None, &results, false), None);
    assert_eq!(battle_net_account_to_keep(Some(""), &results, false), None);
    assert_eq!(
        battle_net_account_to_keep(Some("acount3"), &results, false),
        None
    );
    assert_eq!(
        battle_net_account_to_keep(Some("acount1"), &[], false),
        None
    );
}

#[test]
fn retained_battle_net_is_skipped_for_cancelled_failed_or_unsafe_batches() {
    let mut results = vec![
        successful_game_launch("acount1"),
        successful_game_launch("acount2"),
    ];
    assert_eq!(
        battle_net_account_to_keep(Some("acount1"), &results, true),
        None
    );
    results[1].success = false;
    assert_eq!(
        battle_net_account_to_keep(Some("acount1"), &results, false),
        None
    );
    results[1].success = true;
    results[1].mutex_killed = false;
    assert_eq!(
        battle_net_account_to_keep(Some("acount1"), &results, false),
        None
    );
    results[1].mutex_killed = true;
    results[0].d2r_pid = None;
    assert_eq!(
        battle_net_account_to_keep(Some("acount1"), &results, false),
        None
    );
}

#[test]
fn retained_battle_net_rechecks_auth_mode_before_restoring_the_environment() {
    let root = temp_dir("retained_bnet_token");
    let config = configure_global_install(&root, false);
    save_account(&config, "acount1", "token", Some("00"));
    let error = preflight_accounts(&config, &["acount1".into()], ContextPurpose::BattleNetOnly)
        .unwrap_err();
    assert!(error
        .to_string()
        .contains("Token 认证账号不支持仅启动 Battle.net"));
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn dropping_launch_scope_aborts_background_mutex_worker() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    runtime.block_on(async {
        let task = super::LaunchBackgroundTask(tokio::spawn(std::future::pending::<()>()));
        let abort = task.0.abort_handle();
        drop(task);
        tokio::task::yield_now().await;
        assert!(abort.is_finished());
    });
}

#[test]
fn token_change_and_closed_mutex_are_both_required_for_launch() {
    use super::login::LoginStage;
    assert_eq!(
        LoginStage::observe(false, false),
        LoginStage::WaitingForBoth
    );
    assert_eq!(
        LoginStage::observe(false, true),
        LoginStage::WaitingForLogin
    );
    assert_eq!(
        LoginStage::observe(true, false),
        LoginStage::WaitingForMutex
    );
    assert_eq!(LoginStage::observe(true, true), LoginStage::Ready);
}

#[test]
fn temporary_scheme_graphics_restore_the_exact_system_settings() {
    let root = std::env::temp_dir().join(format!(
        "d2rhub_scheme_settings_{}_{}",
        std::process::id(),
        chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default()
    ));
    std::fs::create_dir_all(&root).unwrap();
    let path = root.join("Settings.json");
    let original = br#"{
  "Screen Resolution (Windowed)": "1280x720",
  "Framerate Cap": 60,
  "Framerate Target": 30,
  "VSync": true
}"#;
    std::fs::write(&path, original).unwrap();

    {
        let _guard = apply_temporary_graphics_override_at_path(
            path.clone(),
            &LaunchGraphicsOverride {
                game_settings: None,
                display: Some(("2560x1440".into(), 144)),
            },
        )
        .unwrap();
        let temporary: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(temporary["Screen Resolution (Windowed)"], "2560x1440");
        assert_eq!(temporary["Framerate Cap"], 144);
        assert_eq!(temporary["Framerate Target"], 144);
        assert_eq!(temporary["VSync"], true);
    }

    assert_eq!(std::fs::read(&path).unwrap(), original);
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn complete_scheme_settings_replace_mutable_defaults_and_restore_exact_bytes() {
    let root = temp_dir("complete_scheme_settings");
    let path = root.join("Settings.json");
    let original = br#"{"Texture Quality":0,"Master Volume":10}"#;
    std::fs::write(&path, original).unwrap();
    let graphics = LaunchGraphicsOverride {
        game_settings: Some(
            serde_json::from_value(
                serde_json::json!({ "Texture Quality": 3, "Master Volume": 80 }),
            )
            .unwrap(),
        ),
        display: Some(("1920x1080".into(), 60)),
    };
    {
        let _guard = apply_temporary_graphics_override_at_path(path.clone(), &graphics).unwrap();
        let effective: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(effective["Texture Quality"], 3);
        assert_eq!(effective["Master Volume"], 80);
        assert_eq!(effective["Framerate Cap"], 60);
    }
    assert_eq!(std::fs::read(&path).unwrap(), original);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn snapshot_without_display_overrides_applies_and_restores_account_defaults() {
    let root = temp_dir("snapshot_without_display");
    let path = root.join("Settings.json");
    let original = br#"{"Master Volume":10,"Texture Quality":0}"#;
    std::fs::write(&path, original).unwrap();
    let mut account = AccountMeta::new("acount1");
    account.region = Some("NA".into());
    account.has_customized_settings = true;
    let plan = |settings: serde_json::Value| {
        let entry = serde_json::from_value(serde_json::json!({
            "account_id": account.id,
            "overrides": {
                "mod_args": "",
                "snapshot": { "region": "NA", "game_settings": settings }
            }
        }))
        .unwrap();
        super::LaunchBatchPlan::from_request(None, Some(vec![entry])).unwrap()
    };
    let (default, graphics) = plan(serde_json::json!({}))
        .apply_for(&account.id, account.clone(), false)
        .unwrap();
    assert!(default.has_customized_settings);
    assert!(graphics.is_none());
    let snapshot = serde_json::json!({"Master Volume":80, "Texture Quality":3});
    let (effective, graphics) = plan(snapshot.clone())
        .apply_for(&account.id, account.clone(), false)
        .unwrap();
    assert!(!effective.has_customized_settings);
    let graphics = graphics.unwrap();
    assert!(graphics.display.is_none());
    {
        let _guard = apply_temporary_graphics_override_at_path(path.clone(), &graphics).unwrap();
        let temporary: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(temporary, snapshot);
    }
    assert_eq!(std::fs::read(&path).unwrap(), original);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn layout_game_resolution_is_temporary_and_preserves_fps_intent() {
    let root = temp_dir("layout_window_settings");
    let path = root.join("Settings.json");
    let original = br#"{"Window Mode":1,"Screen Resolution (Windowed)":"2560x1440","Framerate Cap":75,"VSync":true}"#;
    let graphics = LaunchGraphicsOverride {
        game_settings: None,
        display: Some(("3840x2160".into(), 144)),
    };
    let rect = crate::domain::window_layout::LayoutRect {
        x: -1600,
        y: 200,
        width: 1280,
        height: 720,
    };
    for override_graphics in [None, Some(&graphics)] {
        std::fs::write(&path, original).unwrap();
        {
            let _guard = super::apply_temporary_window_settings_at_path(
                path.clone(),
                override_graphics,
                Some(super::LayoutTarget {
                    rect,
                    fullscreen: false,
                }),
            )
            .unwrap();
            let temporary: serde_json::Value =
                serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
            assert_eq!(temporary["Window Mode"], 0);
            assert_eq!(temporary["Screen Resolution (Windowed)"], "1280x720");
            assert_eq!(
                temporary["Framerate Cap"],
                if override_graphics.is_some() { 144 } else { 75 }
            );
            assert_eq!(temporary["VSync"], true);
        }
        assert_eq!(std::fs::read(&path).unwrap(), original);
    }
    {
        let _guard = super::apply_temporary_window_settings_at_path(
            path.clone(),
            None,
            Some(super::LayoutTarget {
                rect,
                fullscreen: true,
            }),
        )
        .unwrap();
        let temporary: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(temporary["Window Mode"], 1);
        assert_eq!(temporary["Screen Resolution (Windowed)"], "2560x1440");
    }
    assert_eq!(std::fs::read(&path).unwrap(), original);
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn startup_geometry_yields_to_new_account_positions_and_layout_enablement() {
    let mut account = AccountMeta::new("acount1");
    account.window_x = Some(120);
    account.window_y = Some(240);
    account.active_position_id = Some("original".into());
    let config = GlobalConfig::default();
    let request = super::WindowGeometryRequest {
        monitors: Vec::new(),
        accounts_dir: String::new(),
        account_id: account.id.clone(),
        layout_slot: None,
        layout: None,
        position: Some((
            account.window_x,
            account.window_y,
            account.active_position_id.clone(),
        )),
    };
    assert!(request.matches(&config, &account));
    account.active_position_id = Some("captured".into());
    assert!(!request.matches(&config, &account));
    account.active_position_id = Some("original".into());
    let mut changed = config.clone();
    changed.window_layout_enabled = true;
    changed.active_window_layout_id = Some("layout".into());
    changed
        .window_layouts
        .push(crate::domain::window_layout::WindowLayout {
            id: "layout".into(),
            name: "Layout".into(),
            monitors: vec![],
            windows: vec![],
        });
    assert!(!request.matches(&changed, &account));
    let layout_request = super::WindowGeometryRequest {
        layout: changed.window_layouts.first().cloned(),
        ..request
    };
    assert!(layout_request.matches(&changed, &account));
    changed.window_layouts[0].name = "Updated".into();
    assert!(!layout_request.matches(&changed, &account));
}

#[test]
fn battle_net_launch_argument_quotes_only_the_exec_value() {
    assert_eq!(battle_net_launch_argument("OSI"), r#"--exec="launch OSI""#);
}

#[test]
fn startup_title_retry_waits_for_rename_and_reads_committed_name() {
    let root = temp_dir("startup_title_rename");
    let config = configure_global_install(&root, false);
    save_account(&config, "acount1", "token", Some("00"));
    let registry = super::InstanceRegistry::default();
    registry.record_launched("acount1", 42, "");
    let title = std::sync::Mutex::new(String::new());

    std::thread::scope(|scope| {
        let (started, waiting) = std::sync::mpsc::channel();
        registry
            .with_account_identity_change("acount1", |_| {
                let registry = &registry;
                let accounts_dir = &config.accounts_dir;
                let title = &title;
                scope.spawn(move || {
                    started.send(()).unwrap();
                    super::refresh_launch_window_title(
                        registry,
                        accounts_dir,
                        "acount1",
                        42,
                        |current| *title.lock().unwrap() = current.into(),
                    )
                    .unwrap();
                });
                waiting.recv().unwrap();
                let mut account =
                    AccountManager::load_meta(&config.accounts_dir, "acount1").unwrap();
                account.display_name = "Renamed while startup retries".into();
                *title.lock().unwrap() = account.display_name.clone();
                AccountManager::save_meta(&config.accounts_dir, &account)
            })
            .unwrap();
    });
    assert_eq!(*title.lock().unwrap(), "Renamed while startup retries");

    registry.record_launched("acount1", 43, "");
    super::refresh_launch_window_title(&registry, &config.accounts_dir, "acount1", 42, |_| {
        panic!("an old startup worker must not rename a replacement instance")
    })
    .unwrap();
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn window_position_retries_after_account_lease_is_released() {
    let root = temp_dir("window_position_retry");
    let config = configure_global_install(&root, false);
    save_account(&config, "acount1", "token", Some("00"));
    let state = std::sync::Arc::new(AppState::new());
    let blocking_lease = AccountLifecycleLease::try_acquire(&state, "acount1").unwrap();

    assert!(!persist_window_position(
        &state,
        &config.accounts_dir,
        "acount1",
        (120, 240),
    ));
    drop(blocking_lease);
    assert!(persist_window_position(
        &state,
        &config.accounts_dir,
        "acount1",
        (120, 240),
    ));

    let meta = AccountManager::load_meta(&config.accounts_dir, "acount1").unwrap();
    assert_eq!((meta.window_x, meta.window_y), (Some(120), Some(240)));
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn duplicate_window_identities_are_not_assigned_to_an_account() {
    let root = temp_dir("duplicate_window_identity");
    let config = configure_global_install(&root, false);
    save_account(&config, "acount1", "token", Some("00"));
    let first = AccountManager::load_meta(&config.accounts_dir, "acount1").unwrap();
    assert!(unique_account_window_executable(&config, &first).is_some());

    save_account(&config, "acount2", "token", Some("00"));
    for id in ["acount1", "acount2"] {
        let mut meta = AccountManager::load_meta(&config.accounts_dir, id).unwrap();
        meta.display_name = "同名账号".to_string();
        AccountManager::save_meta(&config.accounts_dir, &meta).unwrap();
    }
    let first = AccountManager::load_meta(&config.accounts_dir, "acount1").unwrap();
    assert!(unique_account_window_executable(&config, &first).is_none());

    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn windows_mod_arguments_preserve_quoted_spaces() {
    assert_eq!(
        parse_windows_command_line(r#"-mod "My Mod" -txt"#).unwrap(),
        vec!["-mod", "My Mod", "-txt"]
    );
}

#[test]
fn windows_mod_arguments_preserve_escaped_quotes_and_backslashes() {
    assert_eq!(
        parse_windows_command_line(r#"--label "say \"hello\"" C:\Mods\D2RMM"#).unwrap(),
        vec!["--label", "say \"hello\"", r"C:\Mods\D2RMM"]
    );
}

#[test]
fn windows_mod_arguments_reject_unclosed_quotes() {
    assert!(parse_windows_command_line(r#"-mod "unfinished"#).is_err());
}

#[test]
fn legacy_reg_accepts_only_the_unified_auth_section() {
    let content = concat!(
        "Windows Registry Editor Version 5.00\n\n",
        "[HKEY_CURRENT_USER\\Software\\Blizzard Entertainment\\Battle.net\\UnifiedAuth]\n",
        "\"US\"=hex:01,02\n",
        "[hkey_current_user\\software\\blizzard entertainment\\battle.NET\\unifiedauth]\n",
        "\"EU\"=hex:03,04\n"
    );
    assert!(validate_legacy_reg_sections(content).is_ok());
}

#[test]
fn legacy_reg_rejects_any_additional_or_nested_section() {
    let additional = concat!(
        "[HKEY_CURRENT_USER\\Software\\Blizzard Entertainment\\Battle.net\\UnifiedAuth]\n",
        "[HKEY_CURRENT_USER\\Software\\Microsoft\\Windows\\CurrentVersion\\Run]\n"
    );
    let nested =
        "[HKEY_CURRENT_USER\\Software\\Blizzard Entertainment\\Battle.net\\UnifiedAuth\\Child]\n";
    assert!(validate_legacy_reg_sections(additional).is_err());
    assert!(validate_legacy_reg_sections(nested).is_err());
    assert!(validate_legacy_reg_sections("Windows Registry Editor Version 5.00").is_err());
}

#[test]
fn replacing_bnet_snapshot_removes_stale_target_files() {
    let root = temp_dir("replace_bnet");
    let source = root.join("source");
    let target = root.join("target");
    std::fs::create_dir_all(&source).unwrap();
    std::fs::create_dir_all(&target).unwrap();
    std::fs::write(source.join("new.json"), b"new").unwrap();
    std::fs::write(target.join("stale.json"), b"stale").unwrap();

    replace_bnet_roaming_snapshot(&source, &target).unwrap();

    assert!(target.join("new.json").is_file());
    assert!(!target.join("stale.json").exists());
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn replacing_bnet_snapshot_repairs_a_non_directory_target() {
    let root = temp_dir("replace_bnet_repairs_target");
    let source = root.join("source");
    let target = root.join("target");
    std::fs::create_dir_all(&source).unwrap();
    std::fs::write(source.join("new.json"), b"new").unwrap();
    std::fs::write(&target, b"not a directory").unwrap();

    replace_bnet_roaming_snapshot(&source, &target).unwrap();

    assert!(target.is_dir());
    assert_eq!(std::fs::read(target.join("new.json")).unwrap(), b"new");
    assert!(!root.join("target.tmp").exists());
    assert!(!root.join("target.bak").exists());
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn replacing_bnet_snapshot_recovers_an_interrupted_host_swap() {
    let root = temp_dir("replace_bnet_recovers_host");
    let source = root.join("source");
    let target = root.join("target");
    let staged = root.join("target.tmp");
    let backup = root.join("target.bak");
    std::fs::create_dir_all(&source).unwrap();
    std::fs::create_dir_all(&staged).unwrap();
    std::fs::create_dir_all(&backup).unwrap();
    std::fs::write(source.join("new.json"), b"new").unwrap();
    std::fs::write(staged.join("partial.json"), b"partial").unwrap();
    std::fs::write(backup.join("old.json"), b"old").unwrap();

    replace_bnet_roaming_snapshot(&source, &target).unwrap();

    assert_eq!(std::fs::read(target.join("new.json")).unwrap(), b"new");
    assert!(!target.join("old.json").exists());
    assert!(!staged.exists());
    assert!(!backup.exists());
    let _ = std::fs::remove_dir_all(root);
}

fn temp_dir(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "d2rhub_launch_preflight_{name}_{}_{}",
        std::process::id(),
        chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn configure_global_install(root: &std::path::Path, with_bnet: bool) -> GlobalConfig {
    let game = root.join("game");
    let saves = root.join("saves");
    std::fs::create_dir_all(&game).unwrap();
    std::fs::create_dir_all(&saves).unwrap();
    std::fs::write(game.join("D2R.exe"), b"test").unwrap();

    let cn_battle_net_path = if with_bnet {
        let bnet = root.join("Battle.net.exe");
        std::fs::write(&bnet, b"test").unwrap();
        bnet.to_string_lossy().to_string()
    } else {
        String::new()
    };
    GlobalConfig {
        accounts_dir: root.join("accounts").to_string_lossy().to_string(),
        cn_battle_net_path,
        cn_game_path: if with_bnet {
            game.to_string_lossy().to_string()
        } else {
            String::new()
        },
        cn_saved_games_path: if with_bnet {
            saves.to_string_lossy().to_string()
        } else {
            String::new()
        },
        global_game_path: if with_bnet {
            String::new()
        } else {
            game.to_string_lossy().to_string()
        },
        global_saved_games_path: if with_bnet {
            String::new()
        } else {
            saves.to_string_lossy().to_string()
        },
        ..GlobalConfig::default()
    }
}

fn save_account(config: &GlobalConfig, id: &str, auth_mode: &str, token: Option<&str>) {
    let mut meta = AccountMeta::new(id);
    meta.region = Some(if auth_mode == "bnet" { "CN" } else { "NA" }.to_string());
    meta.auth_mode = Some(auth_mode.to_string());
    meta.token = token.map(str::to_string);
    meta.initialized = true;
    meta.last_reset_at = Some(chrono::Utc::now().to_rfc3339());
    let account_dir = AccountManager::account_dir_checked(&config.accounts_dir, id).unwrap();
    std::fs::create_dir_all(account_dir).unwrap();
    AccountManager::save_meta(&config.accounts_dir, &meta).unwrap();
}

#[test]
fn default_and_scheme_launch_preflights_exclude_source_backups() {
    let root = temp_dir("backup_source");
    let config = configure_global_install(&root, false);
    save_account(&config, "acount1", "token", Some("00"));
    let mut meta = AccountManager::load_meta(&config.accounts_dir, "acount1").unwrap();
    let name = format!("Sample_backup_{}", "a".repeat(32));
    let backup = root.join("game/mods").join(&name);
    std::fs::create_dir_all(backup.join("Sample.mpq")).unwrap();
    meta.mod_args = format!("-mod {name} -txt");
    let purpose = ContextPurpose::LaunchGame;
    let context = super::LaunchContext::for_account(&config, &meta, purpose).unwrap();
    assert!(super::preflight_scheme_mod(&meta, &context).is_err());
    let error = super::preflight_account_meta(&config, &meta, purpose).unwrap_err();
    assert!(error.to_string().contains("备份"));
    std::fs::create_dir_all(backup.join(format!("{name}.mpq"))).unwrap();
    assert!(super::preflight_scheme_mod(&meta, &context).is_ok());
    assert!(super::preflight_account_meta(&config, &meta, purpose).is_ok());
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn batch_preflight_rejects_a_later_account_before_launch_side_effects() {
    let root = temp_dir("token_batch");
    let config = configure_global_install(&root, false);
    save_account(&config, "acount1", "token", Some("00"));
    save_account(&config, "acount2", "token", None);

    let result = preflight_accounts(
        &config,
        &["acount1".to_string(), "acount2".to_string()],
        ContextPurpose::LaunchGame,
    );
    assert!(result.is_err());
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn unavailable_game_settings_warn_without_creating_or_overwriting_a_target() {
    let root = temp_dir("optional-settings-launch");
    let mut config = configure_global_install(&root, false);
    save_account(&config, "acount1", "token", Some("00"));
    let mut account = AccountManager::load_meta(&config.accounts_dir, "acount1").unwrap();
    account.has_customized_settings = true;
    let saved = root.join("saves");
    let file = saved.join("Settings.json");
    for (directory, content) in [
        (String::new(), None),
        (root.join("absent").to_string_lossy().into_owned(), None),
        (saved.to_string_lossy().into_owned(), None),
        (saved.to_string_lossy().into_owned(), Some("broken")),
        (file.to_string_lossy().into_owned(), Some("broken")),
    ] {
        if let Some(text) = content {
            std::fs::write(&file, text).unwrap();
        }
        config.global_saved_games_path = directory;
        let context = crate::launch_context::LaunchContext::for_account(
            &config,
            &account,
            ContextPurpose::LaunchGame,
        )
        .unwrap();
        super::preflight_account_meta(&config, &account, ContextPurpose::LaunchGame).unwrap();
        let warned = std::cell::Cell::new(false);
        assert!(super::prepare_launch_settings(
            &config,
            &context,
            &account,
            None,
            None,
            |step, status, _| {
                warned.set(step == "copy" && status == "warning");
            }
        )
        .is_none());
        assert!(warned.get());
        assert_eq!(std::fs::read_to_string(&file).ok().as_deref(), content);
    }
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn batch_preflight_allows_missing_customized_settings() {
    let root = temp_dir("missing_custom_settings");
    let config = configure_global_install(&root, false);
    save_account(&config, "acount1", "token", Some("00"));
    let mut meta = AccountManager::load_meta(&config.accounts_dir, "acount1").unwrap();
    meta.has_customized_settings = true;
    AccountManager::save_meta(&config.accounts_dir, &meta).unwrap();

    let result = preflight_accounts(
        &config,
        &["acount1".to_string()],
        ContextPurpose::LaunchGame,
    );

    assert!(result.is_ok());
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn batch_preflight_rejects_invalid_token_mod_arguments() {
    let root = temp_dir("invalid_mod_args");
    let config = configure_global_install(&root, false);
    save_account(&config, "acount1", "token", Some("00"));
    let mut meta = AccountManager::load_meta(&config.accounts_dir, "acount1").unwrap();
    meta.mod_args = r#"-mod "unterminated"#.to_string();
    AccountManager::save_meta(&config.accounts_dir, &meta).unwrap();

    let error = preflight_accounts(
        &config,
        &["acount1".to_string()],
        ContextPurpose::LaunchGame,
    )
    .unwrap_err();

    assert!(error.to_string().contains("Mod 启动参数无效"));
    let _ = std::fs::remove_dir_all(root);
}

#[tokio::test]
async fn failed_cleanup_keeps_the_launch_reason_and_finishes_progress() {
    let root = temp_dir("bnet_cleanup_error");
    let config = configure_global_install(&root, true);
    let mut meta = AccountMeta::new("acount1");
    meta.region = Some("CN".into());
    meta.auth_mode = Some("bnet".into());
    let mut context =
        super::LaunchContext::for_account(&config, &meta, ContextPurpose::LaunchGame).unwrap();
    // 无法确定目标路径，必须在触碰真实进程和注册表前停止。
    context.installation.battle_net_executable = None;
    for (reason, game) in [
        ("启动已被用户取消", None),
        ("战网客户端加载超时，尚未发送游戏启动指令", None),
        ("等待游戏进程启动超时", None),
        ("发送游戏启动指令失败", None),
        ("启动已被用户取消", Some((123, true))),
        ("等待登录与互斥清除超时", Some((123, false))),
        ("游戏进程已退出", Some((123, true))),
    ] {
        let events = std::cell::RefCell::new(Vec::new());
        let emit = |step: &str, status: &str, _: &str| {
            events.borrow_mut().push(format!("{step}/{status}"))
        };
        let result = if reason == "启动已被用户取消" && game.is_none() {
            super::cancel_with_cleanup(emit, &config, &context, &meta.id, None).await
        } else {
            super::failure_cleanup_with_auth_sync(
                emit, &config, &context, &meta.id, None, reason, game,
            )
            .await
        };
        assert!(!result.success);
        assert_eq!(result.error.as_deref(), Some(reason));
        assert_eq!(result.d2r_pid, game.map(|v| v.0));
        assert_eq!(result.mutex_killed, game.is_some_and(|v| v.1));
        assert_eq!(
            events.into_inner(),
            ["cleanup/running", "cleanup/warning", "done/error"]
        );
    }
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn bnet_preflight_rejects_an_empty_auth_snapshot() {
    let root = temp_dir("bnet_snapshot");
    let config = configure_global_install(&root, true);
    save_account(&config, "acount3", "bnet", None);
    let account_dir = AccountManager::account_dir_checked(&config.accounts_dir, "acount3").unwrap();
    let bnet_dir = account_dir.join("Battle.net");
    std::fs::create_dir_all(&bnet_dir).unwrap();
    std::fs::write(bnet_dir.join("Battle.net.config"), b"{}").unwrap();
    std::fs::write(account_dir.join("unified_auth.json"), b"[]").unwrap();
    std::fs::write(
        account_dir.join("unified_auth.reg"),
        "[HKEY_CURRENT_USER\\Software\\Blizzard Entertainment\\Battle.net\\UnifiedAuth]\n\"US\"=hex:01",
    )
    .unwrap();

    assert!(preflight_accounts(
        &config,
        &["acount3".to_string()],
        ContextPurpose::LaunchGame,
    )
    .is_err());
    let _ = std::fs::remove_dir_all(root);
}

#[tokio::test]
async fn preflight_warnings_belong_only_to_the_admitted_task_and_keep_their_reason() {
    let state = std::sync::Arc::new(AppState::new());
    let mut preflight = super::LaunchPreflight::new(&state);
    preflight.warn("one", "scheme", "已跳过无效或重复的方案成员");
    preflight.warn("one", "layout", "方案布局不可用");
    preflight.warn("two", "scheme", "账号缺少方案快照");
    preflight.warn("one", "scheme", "旧方案未保存运行配置");
    let mut logs = Vec::new();
    super::LaunchProgress::in_task(71, async {
        preflight.emit_warnings(|warning| logs.push(warning));
    })
    .await;
    assert_eq!(logs.len(), 4);
    assert!(logs
        .iter()
        .all(|log| log.task_id == Some(71) && log.status == "warning"));
    assert_eq!(logs[1].step, "layout");
    assert_eq!(logs[2].account_id, "two");
    assert_eq!(logs[3].message, "旧方案未保存运行配置");
    let retry = super::LaunchPreflight::new(&state);
    super::LaunchProgress::in_task(72, async {
        retry.emit_warnings(|warning| logs.push(warning));
    })
    .await;
    assert_eq!(logs.len(), 4);
}

#[test]
fn cancellation_during_scheme_preflight_does_not_carry_over_to_the_next_launch() {
    let state = std::sync::Arc::new(AppState::new());
    let preflight = super::LaunchPreflight::new(&state);
    state.multi_instance().facade().cancel_current_operation();
    assert!(super::is_cancelled(&state, preflight.ticket));
    let retry = super::LaunchPreflight::new(&state);
    assert!(!super::is_cancelled(&state, retry.ticket));
}

#[tokio::test]
async fn direct_failures_end_the_current_task_with_the_original_error_once() {
    use super::LaunchProgress;
    for reason in [
        "Steam 登录失败",
        "Token 准备失败",
        "启动进程失败",
        "等待游戏进程启动超时",
    ] {
        let mut logs = Vec::new();
        let result = LaunchProgress::in_task(8, async {
            logs.push(LaunchProgress::new("one", "game", "running", "正在启动"));
            super::failed_before_game("one", reason, |step, status, message| {
                logs.push(LaunchProgress::new("one", step, status, message));
            })
        })
        .await;
        assert!(!result.success);
        assert_eq!(result.error.as_deref(), Some(reason));
        assert_eq!(logs.len(), 2);
        assert_eq!(logs[1].task_id, Some(8));
        assert_eq!(logs[1].step, "done");
        assert_eq!(logs[1].status, "error");
        assert_eq!(logs[1].message, reason);
    }
}

#[tokio::test]
async fn progress_is_scoped_to_the_launch_task_and_retries_are_distinct() {
    use super::LaunchProgress;
    let event = || LaunchProgress::new("a", "game", "running", "start");
    let (first, retry) = tokio::join!(
        LaunchProgress::in_task(21, async {
            tokio::task::yield_now().await;
            event()
        }),
        LaunchProgress::in_task(22, async { event() })
    );
    assert_eq!(first.task_id, Some(21));
    assert_eq!(retry.task_id, Some(22));
    assert_eq!(event().task_id, None);
    assert!(serde_json::to_value(event())
        .unwrap()
        .get("task_id")
        .is_none());
}

#[test]
fn queue_reports_why_unstarted_accounts_were_skipped() {
    assert_eq!(
        super::stopped_queue_messages(false, false).1,
        "前序账号启动失败，已暂停"
    );
    assert_eq!(
        super::stopped_queue_messages(false, true).1,
        "互斥句柄未清除，已暂停"
    );
    assert_eq!(
        super::stopped_queue_messages(true, false).1,
        "启动已被用户取消"
    );
}
