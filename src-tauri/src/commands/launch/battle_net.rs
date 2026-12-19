use super::{
    account_path_error, checked_account_dir, clear_unified_auth_registry_strict,
    copy_account_settings_to_system, decode_reg_file, is_cancelled, persist_window_position,
    preflight_accounts, prepare_launch_settings, progress_emitter, refresh_launch_window_title,
    replace_bnet_roaming_snapshot, resolve_account_runtime_snapshot, silent_cmd,
    spawn_mutex_removal, track_launched_process, update_mod_args, validate_legacy_reg_sections,
    wait_for_game_login, AccountLifecycleLease, AccountManager, AccountMeta, AppError, AuthMode,
    BattleNetProcesses, CancellationTicket, Command, ContextPurpose, Emitter, GameWindowPort,
    GlobalConfig, HostRuntimeLease, LaunchContext, LaunchExecutionOptions, LaunchProgress,
    LaunchResult, LaunchedAccountGame, MutexRemovalState, Path, PathBuf, RegistrySnapshotPath,
    SharedState, SystemGameWindowPort, WebTokenChangeMonitor, WindowGeometryRequest,
    WindowPosition,
};

pub(super) fn battle_net_game_directory_warning(
    actual: &Path,
    configured: &Path,
) -> Option<String> {
    (!crate::infrastructure::system::executable_paths_match(actual, configured)).then(|| {
        format!(
            "当前战网运行的游戏目录与软件配置目录不一致，建议统一战网游戏目录，保持单游戏目录统一，不需要多份游戏目录。实际游戏目录：{}；软件配置目录：{}。本次启动将继续。",
            actual.parent().unwrap_or(actual).display(),
            configured.parent().unwrap_or(configured).display(),
        )
    })
}

#[derive(Default)]
struct BnetPreparationOptions<'a> {
    meta_override: Option<&'a AccountMeta>,
    preserved_default_mod_args: Option<&'a str>,
}

/// 2026年6月 暴雪更新后常规进程数为7，未来若卡在等待登录需修改此阈值
const BNET_LOGIN_PROCESS_COUNT_THRESHOLD: usize = 7;

pub(super) fn battle_net_launch_argument(product_code: &str) -> String {
    format!(r#"--exec="launch {product_code}""#)
}

fn spawn_battle_net_launch_command(
    battle_net_path: &str,
    product_code: &str,
) -> std::io::Result<std::process::Child> {
    let launch_argument = battle_net_launch_argument(product_code);
    let mut command = Command::new(battle_net_path);

    #[cfg(windows)]
    {
        // Battle.net parses this switch from the raw Windows command line and expects the
        // value, rather than the complete argument, to be quoted: --exec="launch OSI".
        use std::os::windows::process::CommandExt;
        command.raw_arg(&launch_argument);
    }

    #[cfg(not(windows))]
    command.arg(&launch_argument);

    command.spawn()
}

async fn close_and_sync_auth(
    config: &GlobalConfig,
    context: &LaunchContext,
    account_id: &str,
    preserved_default_mod_args: Option<&str>,
) -> Result<(), String> {
    let config = config.clone();
    let context = context.clone();
    let account = account_id.to_owned();
    let default_mod = preserved_default_mod_args.map(str::to_owned);
    tokio::task::spawn_blocking(move || {
        let path = context.battle_net_executable().map_err(|e| e.to_string())?;
        // Allow Battle.net to flush authentication before checking for competing clients.
        std::thread::sleep(std::time::Duration::from_millis(1500));
        BattleNetProcesses::new(path, &config.program_data_agent_path).close()?;
        let dir = checked_account_dir(&config, &account)
            .map_err(|res| res.error.unwrap_or_else(|| "账号目录不可用".into()))?;
        // 在暂存目录校验本次实际导出的 UnifiedAuth，失败时保留原账号快照。
        crate::commands::account::sync_after_client_exit(&dir, &config, default_mod.as_deref())
            .map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| format!("清理线程异常: {e}"))?
}

pub(super) async fn failure_cleanup_with_auth_sync(
    emit: impl Fn(&str, &str, &str),
    config: &GlobalConfig,
    context: &LaunchContext,
    account_id: &str,
    preserved_default_mod_args: Option<&str>,
    reason: &str,
    game: Option<(u32, bool)>,
) -> LaunchResult {
    let sync = close_and_sync_auth(config, context, account_id, preserved_default_mod_args);
    emit("cleanup", "running", "正在关闭战网并检查认证状态…");
    failed_attempt(account_id, game, reason, sync.await, emit)
}

fn failed_attempt(
    account_id: &str,
    game: Option<(u32, bool)>,
    reason: &str,
    sync: Result<(), String>,
    emit: impl Fn(&str, &str, &str),
) -> LaunchResult {
    let (status, message) = match sync {
        Ok(()) => ("ok", "认证状态已回写".to_owned()),
        Err(e) => ("warning", format!("认证状态未回写：{e}")),
    };
    emit("cleanup", status, &message);
    emit("done", "error", reason);
    LaunchResult {
        account_id: account_id.to_owned(),
        success: false,
        d2r_pid: game.map(|(pid, _)| pid),
        error: Some(reason.to_owned()),
        mutex_killed: game.is_some_and(|(_, closed)| closed),
    }
}

fn abort_without_writeback(
    account_id: &str,
    game: Option<(u32, bool)>,
    error: String,
    emit: impl Fn(&str, &str, &str),
) -> LaunchResult {
    failed_attempt(account_id, game, &error, Err(error.clone()), emit)
}

async fn count_clients(processes: &BattleNetProcesses) -> Result<usize, String> {
    let processes = processes.clone();
    tokio::task::spawn_blocking(move || processes.count_clients())
        .await
        .map_err(|e| format!("检查战网进程失败: {e}"))?
}

/// A login failure takes precedence over any secondary error during writeback.
/// Even a confirmed login must not advance the queue if the snapshot could not be committed.
pub(in crate::commands) async fn settle_game_attempt(
    account_id: &str,
    pid: u32,
    mutex_closed: bool,
    failure: Option<&str>,
    sync: impl std::future::Future<Output = Result<(), String>>,
    emit: impl Fn(&str, &str, &str),
) -> Result<(), LaunchResult> {
    emit("cleanup", "running", "正在关闭战网并回写认证状态…");
    let outcome = sync.await;
    if let Some(reason) = failure {
        return Err(failed_attempt(
            account_id,
            Some((pid, mutex_closed)),
            reason,
            outcome,
            emit,
        ));
    }
    if let Err(reason) = outcome {
        let error = format!("回写认证状态失败，已停止队列: {reason}");
        emit("done", "error", &error);
        return Err(LaunchResult {
            account_id: account_id.to_owned(),
            success: false,
            d2r_pid: Some(pid),
            error: Some(error),
            mutex_killed: mutex_closed,
        });
    }
    emit("cleanup", "ok", "战网已关闭，状态已同步");
    Ok(())
}

pub(super) async fn cancel_with_cleanup(
    emit: impl Fn(&str, &str, &str),
    config: &GlobalConfig,
    context: &LaunchContext,
    account_id: &str,
    preserved_default_mod_args: Option<&str>,
) -> LaunchResult {
    failure_cleanup_with_auth_sync(
        emit,
        config,
        context,
        account_id,
        preserved_default_mod_args,
        "启动已被用户取消",
        None,
    )
    .await
}

async fn prepare_bnet_environment(
    app: &tauri::AppHandle,
    config: &GlobalConfig,
    state: &SharedState,
    cancellation_ticket: CancellationTicket,
    account_id: &str,
    wait_login: bool,
    options: BnetPreparationOptions<'_>,
) -> Result<(LaunchContext, GlobalConfig), LaunchResult> {
    let repaired_config =
        crate::commands::global_config::detection::repair_auxiliary_path(state, app, false)
            .map_err(|error| account_path_error(account_id, error))?;
    let mut effective_config = config.clone();
    effective_config.app_data_roaming_bnet_path = repaired_config.app_data_roaming_bnet_path;
    let config = &effective_config;
    let BnetPreparationOptions {
        meta_override,
        preserved_default_mod_args,
    } = options;
    // Resolve the complete account context before any process, file, or registry mutation.
    let meta = match meta_override {
        Some(meta) => meta.clone(),
        None => AccountManager::load_meta(&config.accounts_dir, account_id)
            .map_err(|error| account_path_error(account_id, error))?,
    };
    let auth_mode = AuthMode::parse(meta.auth_mode.as_deref())
        .map_err(|error| account_path_error(account_id, error.into()))?;
    if auth_mode != AuthMode::BattleNet {
        return Err(account_path_error(
            account_id,
            AppError::ConfigReadError("Token 认证账号不能进入 Battle.net 启动流程".to_string()),
        ));
    }
    let purpose = if wait_login {
        ContextPurpose::BattleNetOnly
    } else {
        ContextPurpose::LaunchGame
    };
    let context = LaunchContext::for_account(config, &meta, purpose)
        .map_err(|error| account_path_error(account_id, error))?;
    let battle_net_path = context
        .battle_net_executable()
        .map_err(|error| account_path_error(account_id, error))?
        .to_string_lossy()
        .to_string();
    let saved_games_path = context.installation.saved_games_directory.clone();
    let battle_net_config_game_key = context.edition.battle_net_config_game_key;
    let has_customized_settings = meta.has_customized_settings;
    let mod_args = meta.mod_args.clone();

    let emit = progress_emitter(app, account_id);

    let cancelled = || -> LaunchResult {
        LaunchResult {
            account_id: account_id.to_string(),
            success: false,
            d2r_pid: None,
            error: Some("启动已被用户取消".to_string()),
            mutex_killed: false,
        }
    };

    // ── Step 1: 环境清理 ──
    emit("clean", "running", "正在清理战网和 Agent 进程...");
    let processes =
        BattleNetProcesses::new(Path::new(&battle_net_path), &config.program_data_agent_path);
    let clean_res = tokio::task::spawn_blocking(move || processes.close()).await;

    match clean_res {
        Ok(Ok(())) => {}
        Ok(Err(error)) => {
            let message = format!("清理共享进程失败: {error}");
            emit("clean", "error", &message);
            return Err(LaunchResult {
                account_id: account_id.to_string(),
                success: false,
                d2r_pid: None,
                error: Some(message),
                mutex_killed: false,
            });
        }
        Err(error) => {
            let message = format!("清理环境线程异常: {error}");
            emit("clean", "error", &message);
            return Err(LaunchResult {
                account_id: account_id.to_string(),
                success: false,
                d2r_pid: None,
                error: Some(message),
                mutex_killed: false,
            });
        }
    }

    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    emit("clean", "ok", "环境已清理");

    if is_cancelled(state, cancellation_ticket) {
        emit("done", "error", "已取消");
        return Err(cancelled());
    }

    // ── Step 2: 配置覆盖 ──
    emit("copy", "running", "正在覆盖配置文件...");

    let accounts_dir = config.accounts_dir.clone();
    let app_data_roaming_bnet_path = config.app_data_roaming_bnet_path.clone();
    let account_id_str = account_id.to_string();
    let snapshot_meta = meta.clone();
    let snapshot_edition = context.installation.edition;

    let copy_res = tokio::task::spawn_blocking(move || -> Result<Option<String>, String> {
        let account_dir = AccountManager::account_dir_checked(&accounts_dir, &account_id_str)
            .map_err(|e| e.to_string())?;
        let mut optional_warning = None;

        let snapshot =
            resolve_account_runtime_snapshot(&account_dir, &snapshot_meta, snapshot_edition)
                .map_err(|error| format!("解析账号运行时快照失败: {error}"))?;

        // 2.1 精确替换 Battle.net Roaming 配置
        let bnet_dst = Path::new(&app_data_roaming_bnet_path);
        replace_bnet_roaming_snapshot(&snapshot.bnet_directory, bnet_dst)
            .map_err(|error| error.to_string())?;

        // 2.2 导入注册表（已初始化账号必须成功，否则战网无法自动登录）
        match snapshot.registry {
            RegistrySnapshotPath::Json(json_path) => {
                // JSON 恢复函数在验证完整快照后自行清空并写入，调用方不得重复预清空。
                crate::commands::account::restore_registry_from_json(&json_path)
                    .map_err(|e| format!("恢复注册表失败: {e}"))?;
            }
            RegistrySnapshotPath::LegacyReg(reg_path) => {
                let reg_bytes =
                    std::fs::read(&reg_path).map_err(|e| format!("读取注册表文件失败: {e}"))?;
                if reg_bytes.is_empty() {
                    return Err("注册表文件为空，导入被拒绝".to_string());
                }
                let reg_content = decode_reg_file(&reg_bytes).ok_or_else(|| {
                    "注册表文件编码无法识别（需 UTF-8 或 UTF-16LE），导入被拒绝".to_string()
                })?;
                validate_legacy_reg_sections(&reg_content)?;
                clear_unified_auth_registry_strict().map_err(|error| error.to_string())?;
                let output = silent_cmd("reg")
                    .args(["import", &reg_path.to_string_lossy()])
                    .output()
                    .map_err(|e| format!("执行 reg import 失败: {e}"))?;
                if !output.status.success() {
                    let import_error = format!(
                        "reg import 返回非零退出码: {}",
                        String::from_utf8_lossy(&output.stderr)
                    );
                    return match clear_unified_auth_registry_strict() {
                        Ok(()) => Err(import_error),
                        Err(cleanup_error) => Err(format!(
                            "{import_error}；清理部分导入也失败: {cleanup_error}"
                        )),
                    };
                }
            }
        }

        // 2.3 覆盖 Settings.json
        if wait_login && has_customized_settings {
            match saved_games_path.as_deref() {
                Some(saved_games_path) => {
                    if let Err(error) =
                        copy_account_settings_to_system(&account_dir, saved_games_path)
                    {
                        optional_warning = Some(format!(
                            "独立 Settings.json 覆盖失败，已继续使用系统配置: {error}"
                        ));
                    }
                }
                None => {
                    optional_warning =
                        Some("未配置可用的存档目录，已跳过独立 Settings.json 覆盖".to_string());
                }
            }
        } else if wait_login {
            crate::logger::log_msg(
                "INFO",
                "Launch",
                &format!(
                    "[Account {}] 使用系统 Settings.json，跳过账号画质配置覆盖",
                    account_id_str
                ),
            );
        }

        let bnet_config_path = bnet_dst.join("Battle.net.config");

        // 2.3.5 注入 Mod 参数
        if bnet_config_path.exists() {
            update_mod_args(&bnet_config_path, battle_net_config_game_key, &mod_args)
                .map_err(|error| format!("注入 Mod 参数失败: {error}"))?;
        }

        // 2.4 强制确保 SingleInstance
        if let Err(e) = crate::commands::account::enforce_single_instance(&bnet_config_path) {
            crate::logger::log_msg(
                "WARN",
                "Launch",
                &format!(
                    "[Account {}] SingleInstance 校验失败: {}",
                    account_id_str, e
                ),
            );
        }

        Ok(optional_warning)
    })
    .await;

    match copy_res {
        Ok(Ok(optional_warning)) => {
            if let Some(warning) = optional_warning {
                emit("copy", "warning", &warning);
            }
            emit("copy", "ok", "配置文件覆盖完成");
        }
        Ok(Err(e)) => {
            emit("copy", "error", &e);
            return Err(LaunchResult {
                account_id: account_id.to_string(),
                success: false,
                d2r_pid: None,
                error: Some(e),
                mutex_killed: false,
            });
        }
        Err(_) => {
            let msg = "执行配置覆盖线程异常".to_string();
            emit("copy", "error", &msg);
            return Err(LaunchResult {
                account_id: account_id.to_string(),
                success: false,
                d2r_pid: None,
                error: Some(msg),
                mutex_killed: false,
            });
        }
    }

    if is_cancelled(state, cancellation_ticket) {
        emit("done", "error", "已取消");
        return Err(cancelled());
    }

    // ── Step 3: 启动战网并等待登录 ──
    emit("launch", "running", "正在启动战网客户端...");

    // 基础安全校验：确保路径指向预期的可执行文件
    if !battle_net_path.to_lowercase().ends_with("battle.net.exe") {
        let msg = format!("战网路径异常，预期 Battle.net.exe: {}", battle_net_path);
        emit("launch", "error", &msg);
        return Err(LaunchResult {
            account_id: account_id.to_string(),
            success: false,
            d2r_pid: None,
            error: Some(msg),
            mutex_killed: false,
        });
    }
    let battle_net_spawn_path = battle_net_path.clone();
    let spawn_res =
        tokio::task::spawn_blocking(move || Command::new(&battle_net_spawn_path).spawn()).await;

    match spawn_res {
        Ok(Ok(_)) => {}
        Ok(Err(e)) => {
            let msg = format!("启动战网失败: {}", e);
            emit("launch", "error", &msg);
            return Err(LaunchResult {
                account_id: account_id.to_string(),
                success: false,
                d2r_pid: None,
                error: Some(msg),
                mutex_killed: false,
            });
        }
        Err(_) => {
            let msg = "启动战网线程异常".to_string();
            emit("launch", "error", &msg);
            return Err(LaunchResult {
                account_id: account_id.to_string(),
                success: false,
                d2r_pid: None,
                error: Some(msg),
                mutex_killed: false,
            });
        }
    }

    if !wait_login {
        emit("launch", "ok", "战网客户端已启动，进入进程与 Agent 监控...");
    }

    if is_cancelled(state, cancellation_ticket) {
        return Err(cancel_with_cleanup(
            emit,
            config,
            &context,
            account_id,
            preserved_default_mod_args,
        )
        .await);
    }

    // 收尾必须从本次实际恢复到的目录读取，避免自动修复路径后仍使用旧配置。
    Ok((context, effective_config))
}

#[derive(Debug, PartialEq, Eq)]
enum ClientLaunchError {
    Cancelled,
    Failed(String),
}

// A failed process check or snapshot is terminal. A later clean scan cannot
// establish which client last wrote the shared registry.
async fn finish_client_launch<Count, SyncAuth>(
    mut count: impl FnMut() -> Count,
    mut sync: impl FnMut() -> SyncAuth,
    cancelled: impl Fn() -> bool,
    emit: impl Fn(&str, &str, &str),
    interval: std::time::Duration,
) -> Result<(), ClientLaunchError>
where
    Count: std::future::Future<Output = Result<usize, String>>,
    SyncAuth: std::future::Future<Output = Result<(), String>>,
{
    use ClientLaunchError::{Cancelled, Failed};
    for elapsed in 1..=60 {
        tokio::time::sleep(interval).await;
        let clients = count().await.map_err(Failed)?;
        if cancelled() {
            return Err(Cancelled);
        }
        if clients >= BNET_LOGIN_PROCESS_COUNT_THRESHOLD {
            emit(
                "launch",
                "ok",
                &format!("战网已登录 ({elapsed}s, {clients}进程)"),
            );
            emit("checkpoint", "running", "登录成功，保存认证检查点...");
            sync().await.map_err(Failed)?;
            emit("checkpoint", "ok", "认证检查点已保存");
            if cancelled() {
                return Err(Cancelled);
            }
            break;
        }
        if elapsed == 60 {
            if clients == 0 {
                return Err(Failed(
                    "等待战网启动超时，未检测到运行中的战网客户端".into(),
                ));
            }
            emit("launch", "warning", "战网正在运行，但尚未确认登录");
        } else if elapsed % 5 == 0 {
            emit(
                "launch",
                "running",
                &format!("等待战网登录... ({elapsed}s, {clients}进程)"),
            );
        }
    }

    emit("cleanup", "running", "正在回写认证状态...");
    tokio::time::sleep(interval).await;
    if count().await.map_err(Failed)? == 0 {
        return Err(Failed("战网已退出，停止回写认证状态".into()));
    }
    if cancelled() {
        return Err(Cancelled);
    }
    sync().await.map_err(Failed)?;
    emit("cleanup", "ok", "认证状态已同步");
    let clients = count().await.map_err(Failed)?;
    if cancelled() {
        return Err(Cancelled);
    }
    if clients == 0 {
        return Err(Failed("战网已退出".into()));
    }
    Ok(())
}

pub(super) async fn launch_single_bnet_only(
    app: &tauri::AppHandle,
    config: &GlobalConfig,
    state: &SharedState,
    cancellation_ticket: CancellationTicket,
    account_id: &str,
) -> LaunchResult {
    let emit = progress_emitter(app, account_id);

    let (context, effective_config) = match prepare_bnet_environment(
        app,
        config,
        state,
        cancellation_ticket,
        account_id,
        true,
        BnetPreparationOptions::default(),
    )
    .await
    {
        Ok(prepared) => prepared,
        Err(res) => return res,
    };
    let config = &effective_config;

    let account_dir = match checked_account_dir(config, account_id) {
        Ok(dir) => dir,
        Err(res) => return res,
    };

    let processes = BattleNetProcesses::new(
        Path::new(&config.cn_battle_net_path),
        &config.program_data_agent_path,
    );
    let outcome = finish_client_launch(
        || count_clients(&processes),
        || {
            let config = config.clone();
            let dir = account_dir.clone();
            async move {
                tokio::task::spawn_blocking(move || {
                    crate::commands::account::sync_back_to_account(&dir, &config)
                })
                .await
                .map_err(|error| format!("认证回写线程异常: {error}"))?
                .map_err(|error| format!("回写认证状态失败: {error}"))
            }
        },
        || is_cancelled(state, cancellation_ticket),
        emit,
        std::time::Duration::from_secs(1),
    )
    .await;
    match outcome {
        Err(ClientLaunchError::Cancelled) => {
            return cancel_with_cleanup(emit, config, &context, account_id, None).await;
        }
        Err(ClientLaunchError::Failed(reason)) => {
            return super::failed_before_game(account_id, reason, emit);
        }
        Ok(()) => {}
    }

    emit("done", "ok", "战网启动完成（仅启动战网）");
    LaunchResult {
        account_id: account_id.to_string(),
        success: true,
        d2r_pid: None,
        error: None,
        mutex_killed: false,
    }
}

pub(super) async fn reopen_battle_net_after_launch<'a>(
    app: &tauri::AppHandle,
    config: &GlobalConfig,
    state: &'a SharedState,
    cancellation_ticket: CancellationTicket,
    account_id: &str,
    host_runtime_lease: &mut Option<HostRuntimeLease<'a>>,
) -> LaunchResult {
    // The game's lifecycle lease has been released. Reacquire it and revalidate
    // the saved account before restoring shared Battle.net files and registry.
    let _account_lease = match AccountLifecycleLease::try_acquire(state, account_id) {
        Ok(lease) => lease,
        Err(error) => return account_path_error(account_id, error),
    };
    if let Err(error) = preflight_accounts(
        config,
        &[account_id.to_string()],
        ContextPurpose::BattleNetOnly,
    ) {
        return account_path_error(account_id, error);
    }
    // A batch consisting entirely of existing windows has not acquired the
    // host lease yet; reopening Battle.net still needs exclusive ownership.
    if host_runtime_lease.is_none() {
        match HostRuntimeLease::try_acquire_for_launch(state.as_ref()) {
            Ok(lease) => *host_runtime_lease = Some(lease),
            Err(error) => return account_path_error(account_id, error),
        }
    }
    if is_cancelled(state, cancellation_ticket) {
        return account_path_error(account_id, AppError::Unknown("启动已被用户取消".into()));
    }

    let _ = app.emit(
        "launch-progress",
        LaunchProgress::new(
            account_id,
            "keep-battle-net",
            "running",
            "多开流程已完成，正在重新打开所选账号的战网...",
        ),
    );
    launch_single_bnet_only(app, config, state, cancellation_ticket, account_id).await
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn launch_bnet_game(
    app: &tauri::AppHandle,
    config: &GlobalConfig,
    state: &SharedState,
    cancellation_ticket: CancellationTicket,
    account_id: &str,
    meta: AccountMeta,
    options: LaunchExecutionOptions,
    #[cfg(target_os = "windows")]
    memory_trim: &mut crate::infrastructure::memory_trim::BatchMemoryTrim,
) -> LaunchResult {
    let LaunchExecutionOptions {
        persist_position_changes,
        preserved_default_mod_args,
        graphics_override,
        layout_target,
    } = options;
    let emit = progress_emitter(app, account_id);
    let (context, effective_config) = match prepare_bnet_environment(
        app,
        config,
        state,
        cancellation_ticket,
        account_id,
        false,
        BnetPreparationOptions {
            meta_override: Some(&meta),
            preserved_default_mod_args: preserved_default_mod_args.as_deref(),
        },
    )
    .await
    {
        Ok(prepared) => prepared,
        Err(result) => return result,
    };
    let config = &effective_config;
    let _settings_override = prepare_launch_settings(
        config,
        &context,
        &meta,
        graphics_override.as_ref(),
        layout_target,
        emit,
    );
    let product_code = context.edition.battle_net_launch_product;
    let battle_net_path = match context.battle_net_executable() {
        Ok(path) => path.to_string_lossy().to_string(),
        Err(error) => return account_path_error(account_id, error),
    };
    let expected_game_path = context.installation.game_executable.clone();

    let processes =
        BattleNetProcesses::new(Path::new(&battle_net_path), &config.program_data_agent_path);
    let mut token_change_monitor = None;

    let mut games = super::game_process::BattleNetGameTracker::default();

    // ── Step 5 & 6: 发送游戏启动指令并等待新 D2R 进程 ──
    emit("game", "running", "正在启动游戏进程...");

    let mut locked_agent_pid: Option<u32> = None;
    let mut first_agent_killed = false;
    let mut agent_locked_at: Option<std::time::Instant> = None;
    let mut last_launch_sent: Option<std::time::Instant> = None;
    let mut last_launch_error: Option<String> = None;
    let mut d2r_pid_opt: Option<u32> = None;
    let mut actual_game_path = expected_game_path.clone();
    let mut sys = sysinfo::System::new(); // 优化：复用 System 实例以提高效率
                                          // 跟踪已尝试 kill 的 Agent PID，避免重复日志洪水
    let mut killed_agent_pids: std::collections::HashSet<u32> = std::collections::HashSet::new();

    let wait_start = std::time::Instant::now();
    let timeout_secs = 60;

    while wait_start.elapsed().as_secs() < timeout_secs {
        if is_cancelled(state, cancellation_ticket) {
            return cancel_with_cleanup(
                emit,
                config,
                &context,
                account_id,
                preserved_default_mod_args.as_deref(),
            )
            .await;
        }

        struct SysStatus {
            agent_pids: Vec<u32>,
            bnet_count: usize,
            d2r_games: Vec<(u32, Option<PathBuf>)>,
        }

        let scope = processes.clone();
        let scan = tokio::task::spawn_blocking(move || {
            if sys.refresh_processes(sysinfo::ProcessesToUpdate::All) == 0 {
                return Err("无法确认战网进程状态".to_owned());
            }

            let mut agent_pids = Vec::new();
            let mut bnet_count = 0;
            let mut d2r_games = Vec::new();

            for (pid, proc) in sys.processes() {
                let name = proc.name().to_string_lossy();
                if name.eq_ignore_ascii_case("Agent.exe")
                    && proc.exe().is_some_and(|p| scope.is_agent(p))
                {
                    agent_pids.push(pid.as_u32());
                } else if name.eq_ignore_ascii_case("Battle.net.exe") {
                    scope.check_client(proc.exe())?;
                    bnet_count += 1;
                } else if name.eq_ignore_ascii_case("D2R.exe") {
                    d2r_games.push((pid.as_u32(), proc.exe().map(Path::to_path_buf)));
                }
            }

            Ok((
                SysStatus {
                    agent_pids,
                    bnet_count,
                    d2r_games,
                },
                sys,
            ))
        })
        .await
        .unwrap_or_else(|error| Err(format!("检查战网进程失败: {error}")));
        // A competing client may exit before cleanup. Never retry shared auth after a conflict.
        let (status, sys_ret) = match scan {
            Ok(result) => result,
            Err(error) => return abort_without_writeback(account_id, None, error, emit),
        };
        sys = sys_ret;

        match games.observe(&status.d2r_games) {
            Ok(Some((pid, executable))) => {
                d2r_pid_opt = Some(pid);
                actual_game_path = executable;
                if let Some(warning) =
                    battle_net_game_directory_warning(&actual_game_path, &expected_game_path)
                {
                    emit("game", "warning", &warning);
                }
                break;
            }
            Ok(None) => {}
            Err(reason) => {
                return failure_cleanup_with_auth_sync(
                    emit,
                    config,
                    &context,
                    account_id,
                    preserved_default_mod_args.as_deref(),
                    reason,
                    None,
                )
                .await;
            }
        }

        // 2. 检测 Agent.exe 进程并锁定 (模式3跳过)
        if config.agent_mode != 3 && !first_agent_killed {
            if let Some(pid) = locked_agent_pid {
                if !status.agent_pids.contains(&pid) {
                    locked_agent_pid = None;
                    agent_locked_at = None;
                }
            }
            if locked_agent_pid.is_none() {
                if let Some(&first_pid) = status.agent_pids.first() {
                    locked_agent_pid = Some(first_pid);
                    agent_locked_at = Some(std::time::Instant::now());
                    emit(
                        "game",
                        "running",
                        &format!("已锁定战网 Agent 进程 (PID: {})", first_pid),
                    );
                }
            }
        }

        // 3. Agent 杀一次逻辑：根据多开模式决定何时杀 (模式3跳过)
        if config.agent_mode != 3 {
            if !first_agent_killed {
                if let Some(agent_pid) = locked_agent_pid {
                    let should_kill = match config.agent_mode {
                        2 => status.bnet_count >= config.agent_threshold as usize,
                        _ => {
                            // 模式1 (默认): 从 Agent 被锁定起等待 agent_delay_secs 秒
                            agent_locked_at
                                .map(|t| t.elapsed().as_secs_f64() >= config.agent_delay_secs)
                                .unwrap_or(false)
                        }
                    };
                    if should_kill {
                        let scope = processes.clone();
                        if !matches!(
                            tokio::task::spawn_blocking(move || scope.stop_agent(agent_pid)).await,
                            Ok(Ok(()))
                        ) {
                            emit("game", "warning", "未确认战网 Agent 退出，将重新检查");
                            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
                        } else {
                            first_agent_killed = true;
                            locked_agent_pid = None; // Reset
                            if config.agent_mode == 1 {
                                emit(
                                    "game",
                                    "running",
                                    &format!(
                                        "Agent 存活 {}s 后已终止 (PID: {})",
                                        config.agent_delay_secs, agent_pid
                                    ),
                                );
                            } else {
                                emit(
                                    "game",
                                    "running",
                                    &format!(
                                        "战网进程数达到 {} (≥{})，已终止 Agent (PID: {})",
                                        status.bnet_count, config.agent_threshold, agent_pid
                                    ),
                                );
                            }
                        }
                    }
                }
            } else {
                for &pid in &status.agent_pids {
                    let scope = processes.clone();
                    if matches!(
                        tokio::task::spawn_blocking(move || scope.stop_agent(pid)).await,
                        Ok(Ok(()))
                    ) && killed_agent_pids.insert(pid)
                    {
                        emit(
                            "game",
                            "running",
                            &format!("已关闭重新启动的战网 Agent (PID: {})", pid),
                        );
                    }
                }
            }
        }

        // 4. 判断 Battle.net.exe 数量是否大于 5，只有大于 5 才发送游戏启动指令
        if status.bnet_count > 5 && games.may_submit() {
            let should_send = match last_launch_sent {
                None => true,
                Some(last) => last.elapsed() >= std::time::Duration::from_secs(5),
            };

            if should_send {
                if token_change_monitor.is_none() {
                    token_change_monitor = Some(
                        match WebTokenChangeMonitor::capture(
                            &context.token_registry_path(),
                            account_id,
                            2,
                        ) {
                            Ok(monitor) => monitor,
                            Err(error) => {
                                return failure_cleanup_with_auth_sync(
                                    emit,
                                    config,
                                    &context,
                                    account_id,
                                    preserved_default_mod_args.as_deref(),
                                    &error.to_string(),
                                    None,
                                )
                                .await
                            }
                        },
                    );
                    emit("game", "running", "已在战网启动游戏前建立 WEB_TOKEN 基线");
                }
                let battle_net_path = battle_net_path.clone();
                emit(
                    "game",
                    "running",
                    &format!(
                        "战网进程数达到 {} (>5)，正在发送游戏启动指令 ({})...",
                        status.bnet_count, product_code
                    ),
                );
                let launch_result = tokio::task::spawn_blocking(move || {
                    let baseline =
                        crate::infrastructure::system::snapshot_processes("D2R.exe".into());
                    spawn_battle_net_launch_command(&battle_net_path, product_code)
                        .map(|child| (child, baseline))
                })
                .await;
                match launch_result {
                    Ok(Ok((_child, baseline))) => {
                        games.submitted(baseline);
                        last_launch_error = None;
                        emit(
                            "game",
                            "running",
                            &format!("已向战网提交游戏启动指令 ({})", product_code),
                        );
                    }
                    Ok(Err(error)) => {
                        let message = format!("发送游戏启动指令失败: {error}");
                        last_launch_error = Some(message.clone());
                        emit("game", "warning", &message);
                    }
                    Err(error) => {
                        let message = format!("发送游戏启动指令线程异常: {error}");
                        last_launch_error = Some(message.clone());
                        emit("game", "warning", &message);
                    }
                }
                last_launch_sent = Some(std::time::Instant::now());
            }
        } else {
            if last_launch_sent.is_none() {
                emit(
                    "game",
                    "running",
                    &format!(
                        "等待战网客户端加载... (当前战网进程数: {})",
                        status.bnet_count
                    ),
                );
            }
        }

        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    }

    let d2r_pid = match d2r_pid_opt {
        Some(pid) => {
            emit("game", "ok", &format!("游戏进程已启动 (PID: {})", pid));
            track_launched_process(
                app,
                state,
                config,
                account_id,
                pid,
                &meta.mod_args,
                &actual_game_path,
            );
            crate::audio_mod::emit_runtime_compatibility_warning(
                app,
                state,
                config,
                &meta,
                pid,
                &meta.mod_args,
            );
            // 将游戏窗口标题改为账号昵称，并调整窗口位置（如已配置）。
            // 方案覆盖不允许反向污染账号默认位置，因此关闭位置轮询写回。
            {
                let win_x = meta.window_x;
                let win_y = meta.window_y;
                // 延迟重试 + 位置持续轮询
                let pid_copy = pid;
                let accounts_dir = config.accounts_dir.clone();
                let account_id_owned = account_id.to_string();
                let state_for_position = state.clone();
                let separate_taskbar_icon = config.separate_game_taskbar_icons;
                let app_user_model_id = format!("D2RHub.Account.{account_id}");
                let app_for_window = app.clone();
                // Blocking window work can complete after the next launch begins.
                let window_warning = LaunchProgress::new(account_id, "window", "warning", "");
                let account_id_for_window = account_id.to_string();
                let layout_executable = actual_game_path.clone();
                let geometry_request = WindowGeometryRequest::capture(config, account_id);
                tokio::task::spawn_blocking(move || {
                    let Some(process) = crate::infrastructure::system::LaunchProcessGuard::capture(
                        pid_copy,
                        &layout_executable,
                    ) else {
                        return;
                    };
                    // Phase 1: 10 次重试重命名 + 初始定位
                    let mut taskbar_configured = !separate_taskbar_icon;
                    let mut taskbar_error = None;
                    for _ in 0..10 {
                        std::thread::sleep(std::time::Duration::from_millis(800));
                        if !process.is_running() {
                            return;
                        }
                        let windows = SystemGameWindowPort;
                        let _ = refresh_launch_window_title(
                            state_for_position.multi_instance().instances(),
                            &accounts_dir,
                            &account_id_owned,
                            pid_copy,
                            |title| windows.rename(pid_copy, title),
                        );
                        if !taskbar_configured {
                            match windows.set_taskbar_identity(pid_copy, &app_user_model_id) {
                                Ok(()) => taskbar_configured = true,
                                Err(error) => taskbar_error = Some(error),
                            }
                        }
                        if (layout_target.is_none() && (win_x.is_none() || win_y.is_none()))
                            || state_for_position
                                .multi_instance()
                                .instances()
                                .initial_window_geometry_superseded(&account_id_owned, pid_copy)
                            || !geometry_request.is_current(&state_for_position)
                        {
                            continue;
                        }
                        let calibrated_target = layout_target.map(|rect| {
                            geometry_request.calibrated_target(&state_for_position, rect)
                        });
                        state_for_position
                            .multi_instance()
                            .instances()
                            .apply_initial_window_geometry(&account_id_owned, pid_copy, || {
                                if let Some(rect) = calibrated_target {
                                    crate::infrastructure::game_layout_windows::apply_for_pid(
                                        pid_copy,
                                        &layout_executable,
                                        rect,
                                    );
                                } else if let (Some(x), Some(y)) = (win_x, win_y) {
                                    windows.move_to(pid_copy, WindowPosition { x, y });
                                }
                            });
                    }
                    if !taskbar_configured {
                        let message = taskbar_error
                            .unwrap_or_else(|| "游戏窗口任务栏独立分组设置失败".to_string());
                        crate::logger::log_msg(
                            "WARN",
                            "Launch",
                            &format!("[Account {account_id_for_window}] {message}"),
                        );
                        let _ = app_for_window.emit(
                            "launch-progress",
                            LaunchProgress {
                                message,
                                ..window_warning
                            },
                        );
                    }
                    if !persist_position_changes {
                        return;
                    }
                    // Phase 2: 默认启动时轮询窗口位置，拖动停止后反向写入账号配置
                    let mut last_pos: Option<(i32, i32)> = None;
                    loop {
                        std::thread::sleep(std::time::Duration::from_secs(3));
                        if !process.is_running()
                            || state_for_position
                                .multi_instance()
                                .instances()
                                .pid_for(&account_id_owned)
                                != Some(pid_copy)
                            || state_for_position
                                .multi_instance()
                                .instances()
                                .initial_window_geometry_superseded(&account_id_owned, pid_copy)
                        {
                            break;
                        }
                        let windows = SystemGameWindowPort;
                        if let Some(position) = windows.position(pid_copy) {
                            let pos = (position.x, position.y);
                            // 过滤最小化时的异常坐标（Windows 对最小化窗口返回 ~-32000）
                            if pos.0 > -10000 && pos.1 > -10000 && last_pos != Some(pos) {
                                // 只有真正落盘后才更新 last_pos；租约忙时保留旧值，
                                // 下一轮会在启动事务释放账号租约后自动重试。
                                if persist_window_position(
                                    &state_for_position,
                                    &accounts_dir,
                                    &account_id_owned,
                                    pos,
                                ) {
                                    last_pos = Some(pos);
                                }
                            }
                        }
                    }
                });
            }
            pid
        }
        None => {
            if is_cancelled(state, cancellation_ticket) {
                return cancel_with_cleanup(
                    emit,
                    config,
                    &context,
                    account_id,
                    preserved_default_mod_args.as_deref(),
                )
                .await;
            }
            let error = last_launch_error.unwrap_or_else(|| "等待游戏进程启动超时".to_string());
            return failure_cleanup_with_auth_sync(
                emit,
                config,
                &context,
                account_id,
                preserved_default_mod_args.as_deref(),
                &error,
                None,
            )
            .await;
        }
    };

    if is_cancelled(state, cancellation_ticket) {
        return failure_cleanup_with_auth_sync(
            emit,
            config,
            &context,
            account_id,
            preserved_default_mod_args.as_deref(),
            "启动已被用户取消",
            Some((d2r_pid, false)),
        )
        .await;
    }

    let game = LaunchedAccountGame::capture(account_id, d2r_pid, &actual_game_path);

    #[cfg(target_os = "windows")]
    let pending_memory_trim = crate::infrastructure::memory_trim::PendingMemoryTrim::prepare(
        config,
        &actual_game_path,
        account_id,
        d2r_pid,
    );

    // 延迟 2 秒发送登录按键，达到该模式的变化次数后停止。
    let d2r_started_at = std::time::Instant::now();

    // ── 杀 Mutex ──
    let mutex_state = std::sync::Arc::new(MutexRemovalState::default());
    let mutex_task = spawn_mutex_removal(
        state,
        cancellation_ticket,
        d2r_pid,
        &actual_game_path,
        mutex_state.clone(),
    );

    emit(
        "connect",
        "running",
        "等待 WEB_TOKEN 两次实际变化（首次刷新不放行）...",
    );
    emit("mutex", "running", "后台清除互斥句柄中（必须成功）...");
    let readiness = match token_change_monitor.as_ref() {
        Some(monitor) => {
            let login = wait_for_game_login(
                state,
                cancellation_ticket,
                &game,
                Some(monitor),
                &mutex_state,
                d2r_started_at,
                emit,
            );
            // The game may spend another minute waiting for login after the
            // launch command. Continue checking for competing clients then.
            tokio::pin!(login);
            loop {
                tokio::select! {
                    result = &mut login => break result,
                    _ = tokio::time::sleep(std::time::Duration::from_secs(1)) => {
                        if let Err(reason) = count_clients(&processes).await {
                            mutex_task.stop().await;
                            return abort_without_writeback(
                                account_id, Some((d2r_pid, mutex_state.is_closed())), reason, emit,
                            );
                        }
                    }
                }
            }
        }
        None => Err("未建立启动前 WEB_TOKEN 基线，已停止队列".to_owned()),
    };
    mutex_task.stop().await;
    let failure = if is_cancelled(state, cancellation_ticket) {
        Some("启动已被用户取消".to_owned())
    } else {
        readiness.err()
    };
    if failure.is_none() {
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
    }
    let sync = close_and_sync_auth(
        config,
        &context,
        account_id,
        preserved_default_mod_args.as_deref(),
    );
    if let Err(result) = settle_game_attempt(
        account_id,
        d2r_pid,
        mutex_state.is_closed(),
        failure.as_deref(),
        sync,
        emit,
    )
    .await
    {
        return result;
    }

    game.finish(
        state,
        cancellation_ticket,
        &config.accounts_dir,
        &mutex_state,
        emit,
        || {
            #[cfg(target_os = "windows")]
            memory_trim.confirm(pending_memory_trim);
        },
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use std::future::ready;
    use std::time::Duration;

    #[tokio::test]
    async fn conflict_is_terminal_even_if_the_next_scan_would_be_clean() {
        let processes = BattleNetProcesses::new(Path::new("client/Battle.net.exe"), "");
        for other in [None, Some(Path::new("other/Battle.net.exe"))] {
            let mut scans = [Ok(1), processes.check_client(other).map(|_| 1), Ok(7)].into_iter();
            let outcome = finish_client_launch(
                || ready(scans.next().unwrap()),
                || async { panic!("must not write shared auth") },
                || false,
                |_, _, _| {},
                Duration::ZERO,
            )
            .await;
            assert!(matches!(outcome, Err(ClientLaunchError::Failed(_))));
            assert_eq!(scans.next(), Some(Ok(7)));
        }
    }

    #[tokio::test]
    async fn failed_checkpoint_cannot_be_retried_by_cancellation_cleanup() {
        let cancelled = Cell::new(false);
        let outcome = finish_client_launch(
            || ready(Ok(7)),
            || {
                cancelled.set(true);
                ready(Err("发现其他战网".into()))
            },
            || cancelled.get(),
            |_, _, _| {},
            Duration::ZERO,
        )
        .await;
        assert_eq!(
            outcome,
            Err(ClientLaunchError::Failed("发现其他战网".into()))
        );
    }

    #[tokio::test]
    async fn timeout_distinguishes_a_missing_client_from_an_unconfirmed_login() {
        for clients in [0, 2] {
            let mut writes = 0;
            let outcome = finish_client_launch(
                || ready(Ok(clients)),
                || {
                    writes += 1;
                    ready(Ok(()))
                },
                || false,
                |_, _, _| {},
                Duration::ZERO,
            )
            .await;
            assert_eq!(outcome.is_ok(), clients > 0);
            assert_eq!(writes, usize::from(clients > 0));
        }
    }

    #[tokio::test]
    async fn client_exit_before_or_during_final_writeback_never_reports_success() {
        for (sequence, expected_writes) in [([7, 0, 0], 1), ([7, 7, 0], 2), ([7, 7, 7], 2)] {
            let mut snapshots = sequence.into_iter();
            let mut writes = 0;
            let outcome = finish_client_launch(
                || ready(Ok(snapshots.next().unwrap())),
                || {
                    writes += 1;
                    ready(Ok(()))
                },
                || false,
                |_, _, _| {},
                Duration::ZERO,
            )
            .await;
            assert_eq!(outcome.is_ok(), sequence[2] > 0);
            assert_eq!(writes, expected_writes);
        }
    }

    #[tokio::test]
    async fn cancellation_during_final_wait_or_sync_is_honoured() {
        for cancel_in_sync in [false, true] {
            let cancelled = Cell::new(false);
            let mut calls = 0;
            let mut writes = 0;
            let outcome = finish_client_launch(
                || {
                    calls += 1;
                    if calls == 2 && !cancel_in_sync {
                        cancelled.set(true);
                    }
                    ready(Ok(7))
                },
                || {
                    writes += 1;
                    if writes == 2 && cancel_in_sync {
                        cancelled.set(true);
                    }
                    ready(Ok(()))
                },
                || cancelled.get(),
                |_, _, _| {},
                Duration::ZERO,
            )
            .await;
            assert_eq!(outcome, Err(ClientLaunchError::Cancelled));
            assert_eq!(writes, if cancel_in_sync { 2 } else { 1 });
        }
    }
}
