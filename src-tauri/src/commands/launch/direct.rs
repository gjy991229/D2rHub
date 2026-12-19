use super::{
    failed_before_game, is_cancelled, parse_windows_command_line, prepare_launch_settings,
    progress_emitter, refresh_launch_window_title, spawn_mutex_removal, track_launched_process,
    wait_for_game_login, AccountMeta, AppError, AuthMode, Command, Emitter,
    GameClientLaunchRequest, GameWindowPort, GlobalConfig, LaunchContext, LaunchProgress,
    LaunchResult, LaunchedAccountGame, MutexRemovalState, SharedState, SystemGameWindowPort,
    WebTokenChangeMonitor, WindowGeometryRequest, WindowPosition, WEB_TOKEN_VALUE_NAME,
};

fn prepare_token_login(
    context: &LaunchContext,
    meta: &AccountMeta,
) -> Result<WebTokenChangeMonitor, AppError> {
    let encrypted = meta
        .token
        .as_deref()
        .ok_or_else(|| AppError::ConfigReadError("账号缺少 Token".into()))?;
    let protected_bytes =
        crate::commands::crypto::hex_decode(encrypted).map_err(AppError::ConfigReadError)?;
    let token_registry_path = context.token_registry_path();
    use winreg::enums::*;
    use winreg::RegKey;
    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    let (key, _) = hkcu
        .create_subkey(&token_registry_path)
        .map_err(|error| AppError::RegistryError(format!("打开 Token 注册表路径失败: {error}")))?;
    key.set_value("REGION", &context.region.registry_region)
        .map_err(|error| AppError::RegistryError(format!("写入 REGION 失败: {error}")))?;
    let locale = meta
        .language
        .as_deref()
        .unwrap_or(context.region.default_locale);
    let audio = meta
        .voicelanguage
        .as_deref()
        .unwrap_or(context.region.default_locale);
    key.set_value("LOCALE", &locale)
        .map_err(|error| AppError::RegistryError(format!("写入 LOCALE 失败: {error}")))?;
    key.set_value("LOCALE_AUDIO", &audio)
        .map_err(|error| AppError::RegistryError(format!("写入 LOCALE_AUDIO 失败: {error}")))?;

    let val = winreg::RegValue {
        bytes: protected_bytes.clone(),
        vtype: RegType::REG_BINARY,
    };
    key.set_raw_value(WEB_TOKEN_VALUE_NAME, &val)
        .map_err(|error| {
            AppError::RegistryError(format!("写入 {WEB_TOKEN_VALUE_NAME} 失败: {error}"))
        })?;
    Ok(WebTokenChangeMonitor::start(
        token_registry_path,
        protected_bytes,
        &meta.id,
    ))
}

/// Candidates have already passed the executable check and, for Steam, the
/// per-launch marker check. Token launches must match the child we started.
fn select_direct_game(
    child_pid: Option<u32>,
    existing: &[u32],
    candidates: &[u32],
) -> Result<Option<u32>, &'static str> {
    if let Some(pid) = child_pid {
        return Ok(candidates.contains(&pid).then_some(pid));
    }
    let mut new = candidates
        .iter()
        .copied()
        .filter(|pid| !existing.contains(pid));
    let pid = new.next();
    if new.next().is_some() {
        return Err("检测到多个具有相同启动标记的游戏进程，无法确认账号归属");
    }
    Ok(pid)
}

pub(super) async fn launch_game_client(
    app: &tauri::AppHandle,
    config: &GlobalConfig,
    state: &SharedState,
    request: GameClientLaunchRequest<'_>,
    #[cfg(target_os = "windows")]
    memory_trim: &mut crate::infrastructure::memory_trim::BatchMemoryTrim,
) -> LaunchResult {
    let GameClientLaunchRequest {
        cancellation_ticket,
        account_id,
        meta,
        context,
        graphics_override,
        layout_target,
    } = request;
    let emit = progress_emitter(app, account_id);

    let cancelled = || failed_before_game(account_id, "启动已被用户取消", emit);

    emit("clean", "running", "正在清理环境变量...");
    if is_cancelled(state, cancellation_ticket) {
        return cancelled();
    }

    emit("copy", "running", "正在准备注册表与 Settings.json...");
    let _settings_override = prepare_launch_settings(
        config,
        context,
        meta,
        graphics_override,
        layout_target,
        emit,
    );

    let expected_game_path = context.installation.game_executable.clone();
    let args = match parse_windows_command_line(&meta.mod_args) {
        Ok(args) => args,
        Err(error) => {
            return failed_before_game(account_id, AppError::ConfigReadError(error), emit)
        }
    };
    let (mut child, steam_marker, before_pids, token_change_monitor) =
        if context.auth_mode == AuthMode::Steam {
            let login = meta.steam_login.as_deref().unwrap_or_default();
            emit(
                "launch",
                "running",
                "等待目标 Steam 账号登录；如有提示，请在 Steam 窗口完成验证",
            );
            let marker = format!("--d2rhub-instance-{}", uuid::Uuid::new_v4());
            let steam_args = steam_game_arguments(context.region.registry_region, args);
            let password = match crate::infrastructure::steam_password::read(
                &config.accounts_dir,
                account_id,
                login,
            ) {
                Ok(value) => value,
                Err(error) => return failed_before_game(account_id, error, emit),
            };
            let client = match crate::infrastructure::steam::login_client(
                &config.steam_path,
                login,
                &password,
                || is_cancelled(state, cancellation_ticket),
            )
            .await
            {
                Ok(client) => client,
                Err(error) => return failed_before_game(account_id, error, emit),
            };
            let baseline = crate::infrastructure::system::snapshot_processes("D2R.exe".into());
            if is_cancelled(state, cancellation_ticket) {
                return cancelled();
            }
            if let Err(error) = client.start_game(&steam_args, &marker) {
                return failed_before_game(account_id, error, emit);
            }
            emit(
                "game",
                "running",
                "已确认 Steam 账号，正在启动暗黑 II 重制版",
            );
            (None, Some(marker), baseline, None)
        } else {
            let monitor = match prepare_token_login(context, meta) {
                Ok(monitor) => monitor,
                Err(error) => return failed_before_game(account_id, error, emit),
            };
            if is_cancelled(state, cancellation_ticket) {
                return cancelled();
            }
            emit("copy", "ok", "已建立本次启动的 WEB_TOKEN 基线");
            emit("game", "running", "正在直接启动 D2R.exe...");
            let game = match Command::new(&expected_game_path)
                .current_dir(&context.installation.game_directory)
                .arg("-uid")
                .arg(context.edition.token_auth_app)
                .args(args)
                .spawn()
            {
                Ok(child) => child,
                Err(error) => return failed_before_game(account_id, AppError::from(error), emit),
            };
            (Some(game), None, Vec::new(), Some(monitor))
        };

    // 5. 等待进程
    let mut d2r_pid_opt: Option<u32> = None;
    let mut sys = sysinfo::System::new();
    let wait_start = std::time::Instant::now();
    let timeout_secs = 60;

    while wait_start.elapsed().as_secs() < timeout_secs {
        if is_cancelled(state, cancellation_ticket) {
            return cancelled();
        }

        if let Some(child) = &mut child {
            match child.try_wait() {
                Ok(None) => {}
                Ok(Some(_)) => {
                    return failed_before_game(account_id, "游戏进程在确认启动前已退出", emit)
                }
                Err(error) => return failed_before_game(account_id, error, emit),
            }
        }
        let child_pid = child.as_ref().map(std::process::Child::id);
        let monitored_game_path = expected_game_path.clone();
        let marker = steam_marker.clone();
        let process_refresh = tokio::task::spawn_blocking(move || {
            let mut refresh =
                sysinfo::ProcessRefreshKind::new().with_exe(sysinfo::UpdateKind::OnlyIfNotSet);
            if marker.is_some() {
                refresh = refresh.with_cmd(sysinfo::UpdateKind::OnlyIfNotSet);
            }
            if let Some(pid) = child_pid {
                sys.refresh_processes_specifics(
                    sysinfo::ProcessesToUpdate::Some(&[sysinfo::Pid::from_u32(pid)]),
                    refresh,
                );
            } else {
                sys.refresh_processes_specifics(sysinfo::ProcessesToUpdate::All, refresh);
            }
            let mut pids = Vec::new();
            for (pid, proc) in sys.processes() {
                if proc
                    .name()
                    .to_string_lossy()
                    .eq_ignore_ascii_case("D2R.exe")
                    && marker.as_ref().is_none_or(|tag| {
                        proc.cmd()
                            .iter()
                            .any(|arg| arg == std::ffi::OsStr::new(tag))
                    })
                    && proc.exe().is_some_and(|actual| {
                        crate::infrastructure::system::executable_paths_match(
                            actual,
                            &monitored_game_path,
                        )
                    })
                {
                    pids.push(pid.as_u32());
                }
            }
            (pids, sys)
        })
        .await;
        let (d2r_pids, sys_ret) = match process_refresh {
            Ok(result) => result,
            Err(error) => {
                return failed_before_game(
                    account_id,
                    format!("刷新游戏进程列表失败: {error}"),
                    emit,
                );
            }
        };
        sys = sys_ret;

        d2r_pid_opt = match select_direct_game(child_pid, &before_pids, &d2r_pids) {
            Ok(pid) => pid,
            Err(reason) => return failed_before_game(account_id, reason, emit),
        };
        if d2r_pid_opt.is_some() {
            break;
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
                &context.installation.game_executable,
            );
            crate::audio_mod::emit_runtime_compatibility_warning(
                app,
                state,
                config,
                meta,
                pid,
                &meta.mod_args,
            );

            let accounts_dir = config.accounts_dir.clone();
            let win_x = meta.window_x;
            let win_y = meta.window_y;
            let pid_copy = pid;
            let separate_taskbar_icon = config.separate_game_taskbar_icons;
            let app_user_model_id = format!("D2RHub.Account.{account_id}");
            let app_for_window = app.clone();
            // Blocking window work can complete after the next launch begins.
            let window_warning = LaunchProgress::new(account_id, "window", "warning", "");
            let account_id_for_window = account_id.to_string();
            let layout_executable = context.installation.game_executable.clone();
            let geometry_request = WindowGeometryRequest::capture(config, account_id);
            let state_for_geometry = state.clone();
            tokio::task::spawn_blocking(move || {
                let Some(process) = crate::infrastructure::system::LaunchProcessGuard::capture(
                    pid_copy,
                    &layout_executable,
                ) else {
                    return;
                };
                let mut taskbar_configured = !separate_taskbar_icon;
                let mut taskbar_error = None;
                for _ in 0..10 {
                    std::thread::sleep(std::time::Duration::from_millis(800));
                    if !process.is_running() {
                        return;
                    }
                    let windows = SystemGameWindowPort;
                    let _ = refresh_launch_window_title(
                        state_for_geometry.multi_instance().instances(),
                        &accounts_dir,
                        &account_id_for_window,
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
                        || state_for_geometry
                            .multi_instance()
                            .instances()
                            .initial_window_geometry_superseded(&account_id_for_window, pid_copy)
                        || !geometry_request.is_current(&state_for_geometry)
                    {
                        continue;
                    }
                    let calibrated_target = layout_target
                        .map(|rect| geometry_request.calibrated_target(&state_for_geometry, rect));
                    state_for_geometry
                        .multi_instance()
                        .instances()
                        .apply_initial_window_geometry(&account_id_for_window, pid_copy, || {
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
            });
            pid
        }
        None => return failed_before_game(account_id, "等待游戏进程启动超时", emit),
    };

    // 延迟 2 秒发送登录按键，达到该模式的变化次数后停止。
    let d2r_started_at = std::time::Instant::now();

    let game =
        LaunchedAccountGame::capture(account_id, d2r_pid, &context.installation.game_executable);

    #[cfg(target_os = "windows")]
    let pending_memory_trim = crate::infrastructure::memory_trim::PendingMemoryTrim::prepare(
        config,
        &context.installation.game_executable,
        account_id,
        d2r_pid,
    );

    // ── 杀 Mutex ──
    let mutex_state = std::sync::Arc::new(MutexRemovalState::default());
    let mutex_task = spawn_mutex_removal(
        state,
        cancellation_ticket,
        d2r_pid,
        &context.installation.game_executable,
        mutex_state.clone(),
    );

    emit("connect", "running", "等待游戏登录信号");
    emit("mutex", "running", "后台清除互斥句柄中（必须成功）...");
    let readiness = wait_for_game_login(
        state,
        cancellation_ticket,
        &game,
        token_change_monitor.as_ref(),
        &mutex_state,
        d2r_started_at,
        emit,
    )
    .await;
    mutex_task.stop().await;
    let readiness = if is_cancelled(state, cancellation_ticket) {
        Err("启动已被用户取消".to_owned())
    } else {
        readiness
    };
    if let Err(error) = readiness {
        emit("done", "error", &error);
        return LaunchResult {
            account_id: account_id.to_string(),
            success: false,
            d2r_pid: Some(d2r_pid),
            error: Some(error),
            mutex_killed: mutex_state.is_closed(),
        };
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

// ── 工具函数 ──

// Compatibility path for existing command consumers.
pub(super) fn steam_game_arguments(region: &str, mut args: Vec<String>) -> Vec<String> {
    if !args.iter().any(|arg| arg.eq_ignore_ascii_case("-address")) {
        args.splice(
            0..0,
            [
                "-address".into(),
                format!("{}.actual.battle.net", region.to_ascii_lowercase()),
            ],
        );
    }
    args
}

#[cfg(test)]
mod tests {
    use super::select_direct_game;

    #[test]
    fn token_launch_never_substitutes_another_game_in_the_same_directory() {
        assert_eq!(select_direct_game(Some(42), &[], &[11, 42]), Ok(Some(42)));
        assert_eq!(select_direct_game(Some(42), &[], &[11]), Ok(None));
        assert_eq!(select_direct_game(Some(42), &[], &[]), Ok(None));
    }

    #[test]
    fn steam_needs_one_new_game_with_the_launch_marker() {
        assert_eq!(select_direct_game(None, &[11], &[11]), Ok(None));
        assert_eq!(select_direct_game(None, &[11], &[11, 42]), Ok(Some(42)));
        assert!(select_direct_game(None, &[11], &[11, 42, 43]).is_err());
    }
}
