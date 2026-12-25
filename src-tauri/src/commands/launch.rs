mod battle_net;
#[cfg(test)]
pub(super) use battle_net::settle_game_attempt;
mod direct;
mod game_process;
mod login;
#[cfg(test)]
mod tests;

#[cfg(test)]
use battle_net::{
    battle_net_game_directory_warning, battle_net_launch_argument, cancel_with_cleanup,
    failure_cleanup_with_auth_sync,
};
use battle_net::{launch_single_bnet_only, reopen_battle_net_after_launch};
use direct::launch_game_client;
#[cfg(test)]
use direct::steam_game_arguments;
#[cfg(test)]
use login::LaunchBackgroundTask;
use login::{spawn_mutex_removal, wait_for_game_login, LaunchedAccountGame, MutexRemovalState};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::Ordering;

use serde::{Deserialize, Serialize};
use tauri::Emitter;

use crate::application::multi_instance::{
    launch_queue_can_continue, CancellationTicket, GameWindowIdentity, GameWindowPort,
    InstanceRegistry, LaunchAccountEntry, LaunchBatchPlan, LaunchGraphicsOverride, WindowPosition,
};
use crate::application::task_runtime::{TaskHandle, TaskRequest, TaskState};
use crate::battle_net_config::update_mod_args;
use crate::commands::account::{
    copy_account_settings_to_system, recover_interrupted_replacement, remove_path_if_exists,
    replace_path_with_backup, resolve_account_runtime_snapshot, sibling_with_suffix,
    AccountManager, AccountMeta, RegistrySnapshotPath,
};
use crate::commands::utils::silent_cmd;
use crate::domain::account::{AuthMode, ClientEdition};
use crate::domain::config::GlobalConfig;
use crate::domain::window_layout::{LayoutTarget, WindowLayout};
use crate::error::AppError;
use crate::infrastructure::process::BattleNetProcesses;
use crate::infrastructure::system::{LaunchProcessGuard, LaunchProgress, SystemGameWindowPort};
use crate::launch_context::{
    account_game_executable_identity, ContextPurpose, HostRuntimeLease, LaunchContext,
};
use crate::state::{AccountLifecycleLease, SharedState};
use crate::token_registry_change::{WebTokenChangeMonitor, WEB_TOKEN_VALUE_NAME};

/// 启动进度详情
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LaunchResult {
    pub account_id: String,
    pub success: bool,
    pub d2r_pid: Option<u32>,
    pub error: Option<String>,
    pub mutex_killed: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "operation", rename_all = "kebab-case")]
pub(crate) enum LaunchTaskRetryPayload {
    BattleNetOnly {
        account_ids: Vec<String>,
    },
    Accounts {
        account_ids: Option<Vec<String>>,
        entries: Option<Vec<LaunchAccountEntry>>,
        #[serde(default)]
        session_id: Option<String>,
    },
}

struct LaunchExecutionOptions {
    persist_position_changes: bool,
    preserved_default_mod_args: Option<String>,
    graphics_override: Option<LaunchGraphicsOverride>,
    layout_target: Option<LayoutTarget>,
}

struct GameClientLaunchRequest<'a> {
    cancellation_ticket: CancellationTicket,
    account_id: &'a str,
    meta: &'a AccountMeta,
    context: &'a LaunchContext,
    graphics_override: Option<&'a LaunchGraphicsOverride>,
    layout_target: Option<LayoutTarget>,
}

use crate::infrastructure::launch_settings::{self, TemporarySettingsOverride};

type AccountPositionIdentity = (Option<i32>, Option<i32>, Option<String>);

/// Record ownership before a status scan can discard a still-loading window.
/// The retained OS handle also prevents PID reuse from authorizing title writes.
fn track_launched_process(
    app: &tauri::AppHandle,
    state: &SharedState,
    config: &GlobalConfig,
    account_id: &str,
    pid: u32,
    mod_args: &str,
    executable: &Path,
) {
    let process = crate::infrastructure::system::LaunchProcessGuard::capture(pid, executable)
        .map(std::sync::Arc::new);
    let alive = process.clone().map(|process| {
        std::sync::Arc::new(move || process.is_running())
            as std::sync::Arc<dyn Fn() -> bool + Send + Sync>
    });
    state
        .multi_instance()
        .instances()
        .record_launched_with_process(account_id, pid, mod_args, alive);
    let Some(process) = process else {
        return;
    };
    let state = state.clone();
    let accounts_dir = config.accounts_dir.clone();
    let account_id = account_id.to_string();
    let app = app.clone();
    let executable = executable.to_path_buf();
    let expected_layout = selected_window_layout(config).cloned();
    let session_id = config
        .launch_session
        .as_ref()
        .map(|session| session.id.clone());
    let session_mod_args = mod_args.to_string();
    tauri::async_runtime::spawn(async move {
        let mut frame_probe =
            crate::infrastructure::game_layout_windows::StartupFrameProbe::default();
        let mut frame_lease: Option<crate::application::multi_instance::FrameCalibrationLease> =
            None;
        let started = std::time::Instant::now();
        let mut session_recorded = session_id.is_none();
        loop {
            tokio::time::sleep(std::time::Duration::from_secs(3)).await;
            if !process.is_running()
                || state.multi_instance().instances().pid_for(&account_id) != Some(pid)
            {
                break;
            }
            if !session_recorded {
                let state = state.clone();
                let app = app.clone();
                let account = account_id.clone();
                let session = session_id.clone().unwrap();
                let arguments = session_mod_args.clone();
                session_recorded = tokio::task::spawn_blocking(move || {
                    crate::commands::launch_scheme_recovery::capture_process(
                        &state, &app, &session, &account, pid, &arguments,
                    )
                })
                .await
                .ok()
                .and_then(Result::ok)
                .unwrap_or(false);
            }
            // Only the elected representative measures borders. Other windows
            // wait for or reuse its result; title repair has an independent life.
            if frame_probe.exhausted(started.elapsed()) {
                frame_lease.take();
            }
            if frame_probe.due(started.elapsed()) {
                use crate::application::multi_instance::FrameCalibrationClaim;
                let executable = executable.clone();
                let target = tokio::task::spawn_blocking(move || {
                    crate::infrastructure::game_layout_windows::frame_target(pid, &executable)
                })
                .await
                .ok()
                .flatten();
                if let Some(target) = target {
                    if frame_lease
                        .as_ref()
                        .is_some_and(|lease| lease.key() != &target.key)
                    {
                        frame_lease.take();
                        frame_probe.reset_sample();
                    }
                    if frame_lease.is_none() {
                        match state
                            .multi_instance()
                            .frame_calibrations()
                            .claim(target.key.clone())
                        {
                            FrameCalibrationClaim::Ready => frame_probe.finish(),
                            FrameCalibrationClaim::Busy => {}
                            FrameCalibrationClaim::Representative(lease) => {
                                frame_lease = Some(lease)
                            }
                        }
                    }
                    if let Some(lease) = frame_lease.take() {
                        // Keep the lease inside blocking work, including if this
                        // async supervisor is cancelled while the OS call runs.
                        let measured = tokio::task::spawn_blocking(move || {
                            (
                                crate::infrastructure::game_layout_windows::sample_target(&target),
                                lease,
                            )
                        })
                        .await;
                        if let Ok((sample, lease)) = measured {
                            let stable = frame_probe.observe(started.elapsed(), sample.clone());
                            if let Some(sample) = stable {
                                let state = state.clone();
                                let app = app.clone();
                                let layout = expected_layout.clone();
                                let calibrated = tokio::task::spawn_blocking(move || {
                                    let result =
                                        crate::commands::window_layout::calibrate_game_frame(
                                            &state,
                                            &app,
                                            sample,
                                            layout.as_ref(),
                                        );
                                    if result.is_ok() {
                                        lease.complete();
                                    }
                                    result
                                })
                                .await
                                .is_ok_and(|result| result.is_ok());
                                if calibrated {
                                    frame_probe.finish();
                                } else {
                                    frame_probe.reset_sample();
                                }
                            } else if sample.is_some() {
                                frame_lease = Some(lease);
                            }
                            // None drops the lease so another ready window can
                            // take over rather than waiting for this one's retries.
                        } else {
                            frame_probe.observe(started.elapsed(), None);
                        }
                    }
                } else {
                    frame_lease.take();
                    frame_probe.observe(started.elapsed(), None);
                }
            }
            let state = state.clone();
            let accounts_dir = accounts_dir.clone();
            let account_id = account_id.clone();
            let process = process.clone();
            let _ = tokio::task::spawn_blocking(move || {
                if process.is_running() {
                    let _ = refresh_launch_window_title(
                        state.multi_instance().instances(),
                        &accounts_dir,
                        &account_id,
                        pid,
                        |title| SystemGameWindowPort.rename(pid, title),
                    );
                }
            })
            .await;
        }
    });
}

/// Read the latest nickname under the same lock as explicit account renames.
/// A detached startup retry must never restore a title captured before a rename.
fn refresh_launch_window_title(
    registry: &InstanceRegistry,
    accounts_dir: &str,
    account_id: &str,
    pid: u32,
    rename: impl FnOnce(&str),
) -> Result<(), AppError> {
    registry.with_account_identity_change(account_id, |current_pid| {
        if current_pid != Some(pid) {
            return Ok(());
        }
        let account = AccountManager::load_meta(accounts_dir, account_id)?;
        rename(if account.display_name.is_empty() {
            &account.id
        } else {
            &account.display_name
        });
        Ok(())
    })
}

fn selected_window_layout(config: &GlobalConfig) -> Option<&WindowLayout> {
    config
        .window_layout_enabled
        .then_some(config.active_window_layout_id.as_deref())
        .flatten()
        .and_then(|id| config.window_layouts.iter().find(|layout| layout.id == id))
}

/// Finite startup retries must yield to a newer layout selection or account
/// position capture instead of moving a window back to an obsolete snapshot.
struct WindowGeometryRequest {
    accounts_dir: String,
    account_id: String,
    layout_slot: Option<usize>,
    layout: Option<WindowLayout>,
    position: Option<AccountPositionIdentity>,
    monitors: Vec<crate::domain::window_layout::LayoutMonitor>,
}

impl WindowGeometryRequest {
    fn capture(config: &GlobalConfig, account_id: &str) -> Self {
        let account = AccountManager::load_meta(&config.accounts_dir, account_id).ok();
        let layout = selected_window_layout(config);
        Self {
            accounts_dir: config.accounts_dir.clone(),
            account_id: account_id.into(),
            monitors: crate::commands::window_layout::configured_monitors(Some(config))
                .unwrap_or_default(),
            layout_slot: account.as_ref().and_then(|account| {
                super::window_layout::slot_for_account(
                    layout?,
                    account_id,
                    &account_window_title(account),
                )
            }),
            layout: layout.cloned(),
            position: account.map(|account| {
                (
                    account.window_x,
                    account.window_y,
                    account.active_position_id,
                )
            }),
        }
    }

    fn calibrated_target(&self, state: &SharedState, original: LayoutTarget) -> LayoutTarget {
        if original.fullscreen {
            return original;
        }
        let Some(layout) = &self.layout else {
            return original;
        };
        let Some(config) = state.configuration().snapshot() else {
            return original;
        };
        let resolved = (|| {
            let index = self.layout_slot?;
            let monitors = crate::infrastructure::game_layout_windows::with_frame_profiles(
                self.monitors.clone(),
                &config.window_frame_profiles,
            );
            layout.resolve_targets(&monitors).ok()?.get(index).copied()
        })();
        resolved.unwrap_or(original)
    }

    fn matches(&self, config: &GlobalConfig, account: &AccountMeta) -> bool {
        selected_window_layout(config) == self.layout.as_ref()
            && self.layout_slot
                == self.layout.as_ref().and_then(|layout| {
                    super::window_layout::slot_for_account(
                        layout,
                        &account.id,
                        &account_window_title(account),
                    )
                })
            && self.position.as_ref().is_some_and(|position| {
                position
                    == &(
                        account.window_x,
                        account.window_y,
                        account.active_position_id.clone(),
                    )
            })
    }

    fn is_current(&self, state: &SharedState) -> bool {
        let Some(config) = state.configuration().snapshot() else {
            return false;
        };
        if selected_window_layout(&config) != self.layout.as_ref() {
            return false;
        }
        AccountManager::load_meta(&self.accounts_dir, &self.account_id)
            .is_ok_and(|account| self.matches(&config, &account))
    }
}

fn battle_net_account_to_keep<'a>(
    configured_account_id: Option<&str>,
    results: &'a [LaunchResult],
    cancelled: bool,
) -> Option<&'a str> {
    if cancelled
        || results
            .iter()
            .any(|result| !launch_queue_can_continue(result.success, result.mutex_killed))
    {
        return None;
    }
    let configured_account_id = configured_account_id?.trim();
    results
        .iter()
        .find(|result| {
            result
                .account_id
                .eq_ignore_ascii_case(configured_account_id)
                && result.d2r_pid.is_some()
        })
        .map(|result| result.account_id.as_str())
}

fn preflight_scheme_mod(meta: &AccountMeta, context: &LaunchContext) -> Result<(), AppError> {
    let name =
        crate::audio_mod::active_mod_name(&meta.mod_args).map_err(AppError::ConfigReadError)?;
    let Some(name) = name else {
        return Ok(());
    };
    let mods_directory = context.installation.game_directory.join("mods");
    if crate::audio_mod::installed_mods(&mods_directory)
        .iter()
        .any(|installed| installed.name.eq_ignore_ascii_case(&name))
    {
        return Ok(());
    }
    Err(AppError::ConfigReadError(format!(
        "账号 {} 的 Mod“{}”在游戏目录 {} 中不存在，请检查该账号的客户端目录和 Mod 文件夹",
        meta.id,
        name,
        mods_directory.display()
    )))
}

pub(super) fn resolve_launch_entry(
    config: &GlobalConfig,
    plan: &LaunchBatchPlan,
    account: &AccountMeta,
    layout_active: bool,
) -> Result<(AccountMeta, Option<LaunchGraphicsOverride>), AppError> {
    let (effective, graphics) = plan.apply_for(&account.id, account.clone(), layout_active)?;
    if plan.override_for(&account.id).is_some() {
        let original_region =
            crate::launch_context::resolve_account_region(config, account.region.as_deref())?;
        let context = LaunchContext::for_account(config, &effective, ContextPurpose::LaunchGame)?;
        if original_region.edition() != context.game_region.edition() {
            return Err(AppError::ConfigReadError(
                "方案区服与账号所属客户端不符".into(),
            ));
        }
        preflight_scheme_mod(&effective, &context)?;
    }
    Ok((effective, graphics))
}

fn prepare_launch_settings(
    config: &GlobalConfig,
    context: &LaunchContext,
    meta: &AccountMeta,
    graphics: Option<&LaunchGraphicsOverride>,
    layout: Option<LayoutTarget>,
    emit: impl Fn(&str, &str, &str),
) -> Option<TemporarySettingsOverride> {
    let result = (|| -> Result<Option<TemporarySettingsOverride>, AppError> {
        let requested = meta.has_customized_settings || graphics.is_some() || layout.is_some();
        if !requested && context.installation.saved_games_directory.is_none() {
            return Ok(None);
        }
        let folder = context.required_saved_games_directory()?;
        let path = folder.join("Settings.json");
        launch_settings::recover(&path)?;
        if !requested {
            return Ok(None);
        }
        let private_settings = if meta.has_customized_settings {
            let private = AccountManager::account_dir_checked(&config.accounts_dir, &meta.id)?
                .join("Settings.json");
            match launch_settings::read_settings(&private) {
                Ok((_, saved)) => Some(saved),
                Err(error) => {
                    emit(
                        "copy",
                        "warning",
                        &format!("已跳过账号画质，继续使用游戏设置：{error}"),
                    );
                    if graphics.is_none() && layout.is_none() {
                        return Ok(None);
                    }
                    None
                }
            }
        } else {
            None
        };
        launch_settings::ensure_template(folder)?;
        let (original, system_settings) = launch_settings::read_settings(&path)?;
        apply_window_settings(
            path,
            original,
            private_settings.unwrap_or(system_settings),
            graphics,
            layout,
        )
        .map(Some)
    })();
    result.unwrap_or_else(|error| {
        emit(
            "copy",
            "warning",
            &format!("已跳过本次游戏配置覆盖，继续启动：{error}"),
        );
        None
    })
}

#[cfg(test)]
fn apply_temporary_graphics_override_at_path(
    path: PathBuf,
    graphics: &LaunchGraphicsOverride,
) -> Result<TemporarySettingsOverride, AppError> {
    apply_temporary_window_settings_at_path(path, Some(graphics), None)
}

#[cfg(test)]
fn apply_temporary_window_settings_at_path(
    path: PathBuf,
    graphics: Option<&LaunchGraphicsOverride>,
    layout_target: Option<LayoutTarget>,
) -> Result<TemporarySettingsOverride, AppError> {
    launch_settings::recover(&path)?;
    let (original, settings) = launch_settings::read_settings(&path)?;
    apply_window_settings(path, original, settings, graphics, layout_target)
}

fn apply_window_settings(
    path: PathBuf,
    original: Vec<u8>,
    mut settings: serde_json::Map<String, serde_json::Value>,
    graphics: Option<&LaunchGraphicsOverride>,
    layout_target: Option<LayoutTarget>,
) -> Result<TemporarySettingsOverride, AppError> {
    if let Some(graphics) = graphics {
        if let Some(snapshot) = &graphics.game_settings {
            settings = snapshot.clone();
        }
        settings.insert(
            "Screen Resolution (Windowed)".to_string(),
            serde_json::Value::String(graphics.resolution.clone()),
        );
        settings.insert(
            "Framerate Cap".to_string(),
            serde_json::Value::Number(serde_json::Number::from(graphics.fps)),
        );
        if settings.contains_key("Framerate Target") {
            settings.insert(
                "Framerate Target".to_string(),
                serde_json::Value::Number(serde_json::Number::from(graphics.fps)),
            );
        }
    }
    if let Some(target) = layout_target {
        settings.insert(
            "Window Mode".into(),
            serde_json::json!(u8::from(target.fullscreen)),
        );
        if !target.fullscreen {
            let rect = target.rect;
            settings.insert(
                "Screen Resolution (Windowed)".into(),
                serde_json::json!(format!("{}x{}", rect.width, rect.height)),
            );
        }
    }
    let content = serde_json::to_vec_pretty(&settings)?;
    TemporarySettingsOverride::install(path, original, &content)
}

fn persist_window_position(
    state: &SharedState,
    accounts_dir: &str,
    account_id: &str,
    position: (i32, i32),
) -> bool {
    // A legacy position watcher may still be alive when the user enables a
    // layout. Layout movement must never overwrite the account's saved capsule.
    if state.configuration().snapshot().is_some_and(|config| {
        config.window_layout_enabled && config.active_window_layout_id.is_some()
    }) {
        return true;
    }
    let Ok(_lease) = AccountLifecycleLease::try_acquire(state, account_id) else {
        return false;
    };
    let Ok(mut meta) = AccountManager::load_meta(accounts_dir, account_id) else {
        return false;
    };
    meta.window_x = Some(position.0);
    meta.window_y = Some(position.1);
    if let Some(active_id) = meta.active_position_id.as_deref() {
        if let Some(active) = meta
            .position_presets
            .iter_mut()
            .find(|preset| preset.id == active_id)
        {
            active.x = position.0;
            active.y = position.1;
        }
    }
    AccountManager::save_meta(accounts_dir, &meta).is_ok()
}

// ── 取消启动 ──

/// 前端点「停止」时调用，后端在下一个检查点中止所有未完成的账号
#[tauri::command]
pub fn cancel_launch(state: tauri::State<'_, SharedState>) -> Result<(), AppError> {
    for task in state.tasks().snapshots().into_iter().filter(|task| {
        task.state == TaskState::Running
            && matches!(
                task.kind.as_str(),
                "account-launch"
                    | "battle-net-launch"
                    | "account-initialize"
                    | "account-reinitialize"
            )
    }) {
        let _ = state.tasks().request_cancel(task.task_id);
    }
    state.multi_instance().facade().cancel_current_operation();
    Ok(())
}

fn finish_launch_task(task: TaskHandle, result: &Result<Vec<LaunchResult>, AppError>) {
    let cancellation_requested = task.cancellation_requested();
    match result {
        Ok(_) if cancellation_requested => {
            let _ = task.cancelled("启动已取消");
        }
        Ok(results) => {
            let failures = results.iter().filter(|result| !result.success).count();
            if failures == 0 {
                let _ = task.succeed("启动任务完成");
            } else {
                let _ = task.fail(
                    "account-launch-partial-failure",
                    &format!("启动任务完成，其中 {failures} 个账号未成功"),
                );
            }
        }
        Err(error) if cancellation_requested => {
            let _ = task.cancelled(&error.to_string());
        }
        Err(error) => {
            let _ = task.fail("account-launch-failed", &error.to_string());
        }
    }
}

/// 当前操作票据是否已被后续取消请求作废。
fn is_cancelled(state: &SharedState, ticket: CancellationTicket) -> bool {
    state.multi_instance().facade().is_cancelled(ticket)
}

fn account_path_error(account_id: &str, err: AppError) -> LaunchResult {
    LaunchResult {
        account_id: account_id.to_string(),
        success: false,
        d2r_pid: None,
        error: Some(err.to_string()),
        mutex_killed: false,
    }
}

/// A failed command response alone does not reach the dashboard's event log.
fn failed_before_game(
    account_id: &str,
    error: impl ToString,
    emit: impl FnOnce(&str, &str, &str),
) -> LaunchResult {
    let message = error.to_string();
    emit("done", "error", &message);
    LaunchResult {
        account_id: account_id.to_owned(),
        success: false,
        d2r_pid: None,
        error: Some(message),
        mutex_killed: false,
    }
}

pub(crate) fn account_window_title(meta: &crate::commands::account::AccountMeta) -> String {
    if meta.display_name.trim().is_empty() {
        meta.id.clone()
    } else {
        meta.display_name.clone()
    }
}

fn unique_account_window_executable(
    config: &GlobalConfig,
    meta: &crate::commands::account::AccountMeta,
) -> Option<PathBuf> {
    let title = account_window_title(meta);
    let expected = account_game_executable_identity(config, meta).ok()?;
    let matching_accounts = AccountManager::list_ids(&config.accounts_dir)
        .into_iter()
        .filter_map(|id| AccountManager::load_meta(&config.accounts_dir, &id).ok())
        .filter_map(|candidate| {
            let candidate_title = account_window_title(&candidate);
            let executable = account_game_executable_identity(config, &candidate).ok()?;
            Some((candidate_title, executable))
        })
        .filter(|(candidate_title, executable)| {
            candidate_title.eq_ignore_ascii_case(&title)
                && crate::infrastructure::system::executable_paths_match(executable, &expected)
        })
        .count();
    (matching_accounts == 1).then_some(expected)
}

fn already_running_result(
    app: &tauri::AppHandle,
    state: &SharedState,
    account_id: &str,
    window_title: &str,
    pid: u32,
) -> LaunchResult {
    let message = format!("已检测到同名游戏窗口“{window_title}”(PID: {pid})，已跳过重复启动");
    crate::logger::log_msg(
        "WARN",
        "Launch",
        &format!("[Account {account_id}] {message}"),
    );
    state
        .multi_instance()
        .instances()
        .record_discovered(account_id, pid);
    let _ = app.emit(
        "launch-progress",
        LaunchProgress::new(account_id, "done", "warning", &message),
    );
    LaunchResult {
        account_id: account_id.to_string(),
        success: true,
        d2r_pid: Some(pid),
        // 保留在响应中，前端据此给出非阻断提示；success=true 表明不是启动失败。
        error: Some(message),
        // 已存在的实例不会进入后续队列安全判断，视为无需处理互斥句柄。
        mutex_killed: true,
    }
}

fn skip_existing_account_window(
    app: &tauri::AppHandle,
    state: &SharedState,
    config: &GlobalConfig,
    account_id: &str,
    meta: &crate::commands::account::AccountMeta,
) -> Option<LaunchResult> {
    let window_title = account_window_title(meta);
    let expected_executable = unique_account_window_executable(config, meta)?;
    let windows = SystemGameWindowPort;
    let pid = windows.find_unique_process(&GameWindowIdentity {
        title: window_title.clone(),
        executable: expected_executable,
    })?;
    if config.separate_game_taskbar_icons {
        let app_id = format!("D2RHub.Account.{account_id}");
        if let Err(error) = windows.set_taskbar_identity(pid, &app_id) {
            crate::logger::log_msg("WARN", "Launch", &format!("[Account {account_id}] {error}"));
            let _ = app.emit(
                "launch-progress",
                LaunchProgress::new(account_id, "window", "warning", &error),
            );
        }
    }
    Some(already_running_result(
        app,
        state,
        account_id,
        &window_title,
        pid,
    ))
}

fn checked_account_dir(
    config: &GlobalConfig,
    account_id: &str,
) -> Result<std::path::PathBuf, LaunchResult> {
    AccountManager::account_dir_checked(&config.accounts_dir, account_id)
        .map_err(|e| account_path_error(account_id, e))
}

const UNIFIED_AUTH_SUBKEY: &str = r"Software\Blizzard Entertainment\Battle.net\UnifiedAuth";
const UNIFIED_AUTH_REG_SECTION: &str =
    r"HKEY_CURRENT_USER\Software\Blizzard Entertainment\Battle.net\UnifiedAuth";

fn validate_legacy_reg_sections(content: &str) -> Result<(), String> {
    let mut section_count = 0usize;
    for (line_index, line) in content.lines().enumerate() {
        let trimmed = line.trim();
        if !trimmed.starts_with('[') {
            continue;
        }
        if !trimmed.ends_with(']') {
            return Err(format!(
                "注册表文件第 {} 行包含未闭合的 section",
                line_index + 1
            ));
        }
        let section = trimmed[1..trimmed.len() - 1].trim();
        if !section.eq_ignore_ascii_case(UNIFIED_AUTH_REG_SECTION) {
            return Err(format!("注册表文件包含不允许的 section: [{section}]"));
        }
        section_count += 1;
    }
    if section_count == 0 {
        return Err("注册表文件不包含 UnifiedAuth section".to_string());
    }
    Ok(())
}

fn clear_unified_auth_registry_strict() -> Result<(), AppError> {
    use winreg::enums::HKEY_CURRENT_USER;
    use winreg::RegKey;

    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    match hkcu.delete_subkey_all(UNIFIED_AUTH_SUBKEY) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(AppError::RegistryError(format!(
            "清空 UnifiedAuth 注册表失败: {error}"
        ))),
    }
}

fn replace_bnet_roaming_snapshot(source: &Path, target: &Path) -> Result<(), AppError> {
    if !source.is_dir() {
        return Err(AppError::FileError(format!(
            "Battle.net 快照目录不存在: {}",
            source.display()
        )));
    }
    let staged = sibling_with_suffix(target, ".tmp")?;
    let backup = sibling_with_suffix(target, ".bak")?;

    // 此处已持有 HostRuntimeLease；遗留 `.tmp` 必然来自中断事务，可安全丢弃。
    // 先恢复 `.bak`，保证后续复制失败时宿主仍保有上一份完整状态。
    remove_path_if_exists(&staged)?;
    recover_interrupted_replacement(target)?;
    crate::commands::utils::copy_dir_recursive(source, &staged).map_err(|error| {
        let _ = remove_path_if_exists(&staged);
        AppError::FileError(format!(
            "暂存 Battle.net 配置失败: {} -> {} ({error})",
            source.display(),
            staged.display()
        ))
    })?;
    replace_path_with_backup(&staged, target, &backup)
}

fn validate_bnet_snapshot(
    config: &GlobalConfig,
    meta: &crate::commands::account::AccountMeta,
    expected_edition: ClientEdition,
) -> Result<(), AppError> {
    let account_dir = AccountManager::account_dir_checked(&config.accounts_dir, &meta.id)?;
    let snapshot = resolve_account_runtime_snapshot(&account_dir, meta, expected_edition)?;
    if let RegistrySnapshotPath::LegacyReg(reg_path) = snapshot.registry {
        let bytes = std::fs::read(&reg_path)?;
        if bytes.is_empty() {
            return Err(AppError::ConfigReadError(format!(
                "账号 {} 的注册表快照为空",
                meta.id
            )));
        }
        let content = decode_reg_file(&bytes).ok_or_else(|| {
            AppError::ConfigReadError(format!("账号 {} 的注册表快照编码无法识别", meta.id))
        })?;
        validate_legacy_reg_sections(&content).map_err(|error| {
            AppError::ConfigReadError(format!("账号 {} 的注册表快照无效: {error}", meta.id))
        })?;
    }
    Ok(())
}

fn preflight_accounts(
    config: &GlobalConfig,
    account_ids: &[String],
    purpose: ContextPurpose,
) -> Result<(), AppError> {
    for account_id in account_ids {
        AccountManager::validate_account_id(account_id)?;
        let meta = AccountManager::load_meta(&config.accounts_dir, account_id)?;
        preflight_account_meta(config, &meta, purpose)?;
    }
    Ok(())
}

pub(crate) fn preflight_account_meta(
    config: &GlobalConfig,
    meta: &AccountMeta,
    purpose: ContextPurpose,
) -> Result<(), AppError> {
    let account_id = &meta.id;
    AccountManager::validate_account_id(account_id)?;
    let auth_mode = AuthMode::parse(meta.auth_mode.as_deref())?;
    if purpose == ContextPurpose::BattleNetOnly && auth_mode != AuthMode::BattleNet {
        let mode = if auth_mode == AuthMode::Token {
            "Token"
        } else {
            "Steam"
        };
        return Err(AppError::ConfigReadError(format!(
            "{mode} 认证账号不支持仅启动 Battle.net: {account_id}"
        )));
    }
    if !meta.initialized {
        return Err(AppError::ConfigReadError(format!(
            "账号 {account_id} 尚未初始化"
        )));
    }

    let context = LaunchContext::for_account(config, meta, purpose)?;
    // Settings.json 是可选能力。缺失、损坏或存档目录不可用时，具体启动流程
    // 会跳过画质覆盖并发出 warning，不能在这里阻断核心认证和 D2R.exe 启动。
    match auth_mode {
        AuthMode::Token => {
            let token = meta
                .token
                .as_deref()
                .filter(|value| !value.trim().is_empty())
                .ok_or_else(|| {
                    AppError::ConfigReadError(format!("账号 {account_id} 缺少 Token"))
                })?;
            let bytes = crate::commands::crypto::hex_decode(token).map_err(|error| {
                AppError::ConfigReadError(format!("账号 {account_id} 的 Token 数据损坏: {error}"))
            })?;
            if bytes.is_empty() {
                return Err(AppError::ConfigReadError(format!(
                    "账号 {account_id} 的 Token 数据为空"
                )));
            }
            if purpose == ContextPurpose::LaunchGame && !meta.mod_args.trim().is_empty() {
                parse_windows_command_line(&meta.mod_args).map_err(|error| {
                    AppError::ConfigReadError(format!(
                        "账号 {account_id} 的 Mod 启动参数无效: {error}"
                    ))
                })?;
            }
        }
        AuthMode::Steam => {
            preflight_scheme_mod(meta, &context)?;
            let login = meta.steam_login.as_deref().unwrap_or_default();
            crate::infrastructure::steam_password::read(&config.accounts_dir, account_id, login)?;
            parse_windows_command_line(&meta.mod_args).map_err(AppError::ConfigReadError)?;
        }
        AuthMode::BattleNet => {
            validate_bnet_snapshot(config, meta, context.installation.edition)?;
        }
    }
    if purpose == ContextPurpose::LaunchGame {
        crate::mpq_mod::ensure_no_pending_conversion(
            &context.installation.game_directory.join("mods"),
            &meta.mod_args,
        )
        .map_err(AppError::ConfigReadError)?;
    }
    Ok(())
}

// ── 一键启动 ──

/// 只启动战网（不走游戏、互斥、连接等后续步骤）
#[tauri::command]
pub async fn launch_battle_net_only(
    app: tauri::AppHandle,
    state: tauri::State<'_, SharedState>,
    account_ids: Vec<String>,
) -> Result<Vec<LaunchResult>, AppError> {
    let shared = state.inner().clone();
    let _admission = shared
        .launch_admission
        .try_lock()
        .map_err(|_| AppError::ConfigReadError("另一个启动任务正在执行".into()))?;
    launch_battle_net_only_task(app, state, account_ids, None).await
}

async fn launch_battle_net_only_task(
    app: tauri::AppHandle,
    state: tauri::State<'_, SharedState>,
    account_ids: Vec<String>,
    retry_of: Option<u64>,
) -> Result<Vec<LaunchResult>, AppError> {
    let cancellation_ticket = state.multi_instance().facade().cancellation_ticket();
    crate::mod_catalog::recover_before_launch(state.inner(), &app)
        .map_err(AppError::ConfigReadError)?;
    let cancel_state = state.inner().clone();
    let retry_payload = serde_json::to_string(&LaunchTaskRetryPayload::BattleNetOnly {
        account_ids: account_ids.clone(),
    })
    .map_err(|error| AppError::Unknown(format!("创建任务重试数据失败: {error}")))?;
    let mut request = TaskRequest::new("battle-net-launch")
        .with_conflict_key("host-runtime-launch")
        .with_retry_payload(retry_payload)
        .with_cancel_hook(move || {
            cancel_state
                .multi_instance()
                .facade()
                .cancel(cancellation_ticket);
        })
        .with_initial_status("preflight", "正在检查 Battle.net 启动请求");
    if let Some(retry_of) = retry_of {
        request = request.with_retry_of(retry_of);
    }
    let task = state
        .tasks()
        .begin(request)
        .map_err(|error| AppError::Unknown(error.to_string()))?;
    let completion_state = state.inner().clone();
    let result = LaunchProgress::in_task(
        task.task_id(),
        launch_battle_net_only_impl(app, state, account_ids, cancellation_ticket),
    )
    .await;
    completion_state
        .multi_instance()
        .facade()
        .complete(cancellation_ticket);
    finish_launch_task(task, &result);
    result
}

async fn launch_battle_net_only_impl(
    app: tauri::AppHandle,
    state: tauri::State<'_, SharedState>,
    account_ids: Vec<String>,
    cancellation_ticket: CancellationTicket,
) -> Result<Vec<LaunchResult>, AppError> {
    let plan = LaunchBatchPlan::from_request(Some(account_ids), None)?;
    if plan.is_empty() {
        return Ok(Vec::new());
    }
    let account_ids = plan.account_ids();
    let config = state
        .configuration()
        .snapshot()
        .ok_or_else(|| AppError::ConfigReadError("尚未完成首次配置".to_string()))?;
    let mut results = Vec::new();
    let total = account_ids.len();
    let mut host_runtime_lease: Option<HostRuntimeLease> = None;

    for (i, account_id) in account_ids.iter().enumerate() {
        // 批次创建时已取得取消票据；只有之后发生的取消请求会使其失效。
        // 新批次不会继承旧取消状态，也不能清除另一个仍在运行批次的取消结果。
        if host_runtime_lease.is_some() && is_cancelled(&state, cancellation_ticket) {
            emit_cancelled(&app, account_id);
            results.push(LaunchResult {
                account_id: account_id.to_string(),
                success: false,
                d2r_pid: None,
                error: Some("启动已被用户取消".to_string()),
                mutex_killed: false,
            });
            for remaining in &account_ids[i + 1..] {
                emit_cancelled(&app, remaining);
                results.push(LaunchResult {
                    account_id: remaining.to_string(),
                    success: false,
                    d2r_pid: None,
                    error: Some("启动已被用户取消".to_string()),
                    mutex_killed: false,
                });
            }
            return Ok(results);
        }

        let _account_lease = match AccountLifecycleLease::try_acquire(state.inner(), account_id) {
            Ok(lease) => lease,
            Err(error) => {
                let message = error.to_string();
                let _ = app.emit(
                    "launch-progress",
                    LaunchProgress::new(account_id, "done", "error", &message),
                );
                results.push(account_path_error(account_id, error));
                continue;
            }
        };
        if let Err(error) = preflight_accounts(
            &config,
            std::slice::from_ref(account_id),
            ContextPurpose::BattleNetOnly,
        ) {
            let message = error.to_string();
            let _ = app.emit(
                "launch-progress",
                LaunchProgress::new(account_id, "done", "error", &message),
            );
            results.push(account_path_error(account_id, error));
            continue;
        }

        if host_runtime_lease.is_none() {
            match HostRuntimeLease::try_acquire_for_launch(state.inner().as_ref()) {
                Ok(lease) => {
                    host_runtime_lease = Some(lease);
                }
                Err(error) => {
                    let message = error.to_string();
                    let _ = app.emit(
                        "launch-progress",
                        LaunchProgress::new(account_id, "done", "error", &message),
                    );
                    results.push(account_path_error(account_id, error));
                    continue;
                }
            }
        }

        if is_cancelled(&state, cancellation_ticket) {
            emit_cancelled(&app, account_id);
            results.push(LaunchResult {
                account_id: account_id.to_string(),
                success: false,
                d2r_pid: None,
                error: Some("启动已被用户取消".to_string()),
                mutex_killed: false,
            });
            for remaining in &account_ids[i + 1..] {
                emit_cancelled(&app, remaining);
                results.push(LaunchResult {
                    account_id: remaining.to_string(),
                    success: false,
                    d2r_pid: None,
                    error: Some("启动已被用户取消".to_string()),
                    mutex_killed: false,
                });
            }
            return Ok(results);
        }

        let msg = format!("[{}/{}] 仅启动战网", i + 1, total);
        crate::logger::log_msg(
            "INFO",
            "Launch",
            &format!("[Account {}] [queue] [running]: {}", account_id, msg),
        );
        let _ = app.emit(
            "launch-progress",
            LaunchProgress::new(account_id, "queue", "running", &msg),
        );

        let result =
            launch_single_bnet_only(&app, &config, &state, cancellation_ticket, account_id).await;
        crate::logger::log_msg(
            if result.success { "INFO" } else { "ERROR" },
            "Launch",
            &format!(
                "[Account {}] 仅启动战网结果: success={}, error={:?}",
                account_id, result.success, result.error
            ),
        );
        results.push(result);

        if i + 1 < total && !is_cancelled(&state, cancellation_ticket) {
            tokio::time::sleep(std::time::Duration::from_secs(2)).await;
        }
    }

    Ok(results)
}

/// 一键启动选中的账号列表
/// 逐个串行启动：一个账号完整走完（清理→覆盖→启动战网→游戏→清互斥→连接→关战网）
/// 再开始下一个。两个账号之间留 2 秒缓冲。
#[tauri::command]
pub async fn launch_accounts(
    app: tauri::AppHandle,
    state: tauri::State<'_, SharedState>,
    account_ids: Option<Vec<String>>,
    entries: Option<Vec<LaunchAccountEntry>>,
) -> Result<Vec<LaunchResult>, AppError> {
    let shared = state.inner().clone();
    let _admission = shared
        .launch_admission
        .try_lock()
        .map_err(|_| AppError::ConfigReadError("另一个启动任务正在执行".into()))?;
    launch_accounts_task(
        app,
        state,
        account_ids,
        entries,
        None,
        None,
        LaunchPreflight::new(&shared),
    )
    .await
}

/// Capture cancellation at admission, before scheme preparation and recovery.
/// Warnings become events only once the task exists and has an ID.
pub(super) struct LaunchPreflight {
    pub(super) once_mods: std::collections::HashMap<String, String>,
    ticket: CancellationTicket,
    warnings: Vec<(String, &'static str, String)>,
}

impl LaunchPreflight {
    fn new(state: &SharedState) -> Self {
        Self {
            once_mods: Default::default(),
            ticket: state.multi_instance().facade().cancellation_ticket(),
            warnings: Vec::new(),
        }
    }

    pub(super) fn warn(&mut self, id: &str, step: &'static str, message: impl Into<String>) {
        self.warnings.push((id.to_owned(), step, message.into()));
    }

    fn emit_warnings(self, mut emit: impl FnMut(LaunchProgress)) {
        for (id, step, message) in self.warnings {
            emit(LaunchProgress::new(&id, step, "warning", &message));
        }
    }
}

#[tauri::command]
pub(crate) async fn launch_saved_scheme(
    app: tauri::AppHandle,
    state: tauri::State<'_, SharedState>,
    id: String,
    revision: u64,
    account_ids: Option<Vec<String>>,
    mod_choices: Option<std::collections::HashMap<String, Option<String>>>,
) -> Result<Vec<LaunchResult>, AppError> {
    let shared = state.inner().clone();
    let _admission = shared
        .launch_admission
        .try_lock()
        .map_err(|_| AppError::ConfigReadError("另一个启动任务正在执行".into()))?;
    use super::launch_scheme::PreparedScheme;
    let mut preflight = LaunchPreflight::new(&shared);
    if let Some(choices) = mod_choices {
        preflight.once_mods = crate::mod_catalog::launch_mod_choices(&shared, &app, &choices)
            .map_err(AppError::ConfigReadError)?;
    }
    match super::launch_scheme::prepare_scheme_launch(
        &app,
        &state,
        &id,
        revision,
        account_ids.as_deref(),
        &mut preflight,
    )? {
        PreparedScheme::Defaults {
            account_ids,
            reason,
        } => {
            preflight.warn(
                &account_ids[0],
                "scheme",
                format!("方案设置未应用，按账号默认设置继续启动：{reason}"),
            );
            launch_accounts_task(app, state, Some(account_ids), None, None, None, preflight).await
        }
        PreparedScheme::Saved {
            entries,
            session_id,
        } => {
            let result = launch_accounts_task(
                app.clone(),
                state.clone(),
                None,
                Some(entries),
                Some(session_id.clone()),
                None,
                preflight,
            )
            .await;
            if matches!(super::account::list_accounts(state.clone()), Ok(accounts) if !accounts.iter().any(|a| a.is_running))
            {
                if let Err(error) = super::global_config::mutate_loaded_global_config(
                    state.inner(),
                    &app,
                    |config| {
                        if config
                            .launch_session
                            .as_ref()
                            .is_none_or(|session| session.id != session_id)
                        {
                            return Ok(false);
                        }
                        config.launch_session = None;
                        Ok(true)
                    },
                ) {
                    crate::logger::log_msg("WARN", "Launch", &error.to_string());
                }
            }
            result
        }
    }
}

fn launch_warning(app: &tauri::AppHandle, id: &str, step: &str, message: &str) {
    progress_emitter(app, id)(step, "warning", message);
}

async fn launch_accounts_task(
    app: tauri::AppHandle,
    state: tauri::State<'_, SharedState>,
    account_ids: Option<Vec<String>>,
    entries: Option<Vec<LaunchAccountEntry>>,
    session_id: Option<String>,
    retry_of: Option<u64>,
    preflight: LaunchPreflight,
) -> Result<Vec<LaunchResult>, AppError> {
    crate::mod_catalog::recover_before_launch(state.inner(), &app)
        .map_err(AppError::ConfigReadError)?;
    let cancellation_ticket = preflight.ticket;
    let cancel_state = state.inner().clone();
    let retry_payload = serde_json::to_string(&LaunchTaskRetryPayload::Accounts {
        session_id: session_id.clone(),
        account_ids: account_ids.clone(),
        entries: entries.clone(),
    })
    .map_err(|error| AppError::Unknown(format!("创建任务重试数据失败: {error}")))?;
    // A retry should use the saved recipe. Only modify this invocation after serializing it.
    let mut entries = entries;
    if let Some(items) = entries.as_mut() {
        super::launch_scheme::apply_once_mods(items, &preflight.once_mods)?;
    }
    let once_mods = preflight
        .once_mods
        .keys()
        .cloned()
        .collect::<std::collections::HashSet<_>>();
    let mut request = TaskRequest::new("account-launch")
        .with_conflict_key("host-runtime-launch")
        .with_retry_payload(retry_payload)
        .with_cancel_hook(move || {
            cancel_state
                .multi_instance()
                .facade()
                .cancel(cancellation_ticket);
        })
        .with_initial_status("preflight", "正在检查账号启动请求");
    if let Some(retry_of) = retry_of {
        request = request.with_retry_of(retry_of);
    }
    let task = state
        .tasks()
        .begin(request)
        .map_err(|error| AppError::Unknown(error.to_string()))?;
    let completion_state = state.inner().clone();
    let events = app.clone();
    let result = LaunchProgress::in_task(task.task_id(), async {
        preflight.emit_warnings(|event| {
            crate::logger::log_msg("WARN", "Launch", &event.message);
            let _ = app.emit("launch-progress", event);
        });
        launch_accounts_impl(
            app,
            state,
            account_ids,
            entries,
            session_id.as_deref(),
            cancellation_ticket,
            &once_mods,
        )
        .await
    })
    .await;
    if let Ok(results) = &result {
        for result in results {
            let _ = events.emit(
                "account-settings-updated",
                serde_json::json!({ "accountId": result.account_id }),
            );
        }
    }
    completion_state
        .multi_instance()
        .facade()
        .complete(cancellation_ticket);
    finish_launch_task(task, &result);
    result
}

pub(crate) async fn retry_launch_task(
    app: tauri::AppHandle,
    state: tauri::State<'_, SharedState>,
    retry_of: u64,
    payload: LaunchTaskRetryPayload,
) -> Result<Vec<LaunchResult>, AppError> {
    let shared = state.inner().clone();
    let _admission = shared
        .launch_admission
        .try_lock()
        .map_err(|_| AppError::ConfigReadError("另一个启动任务正在执行".into()))?;
    match payload {
        LaunchTaskRetryPayload::BattleNetOnly { account_ids } => {
            launch_battle_net_only_task(app, state, account_ids, Some(retry_of)).await
        }
        LaunchTaskRetryPayload::Accounts {
            account_ids,
            entries,
            session_id,
        } => {
            launch_accounts_task(
                app,
                state,
                if entries.is_some() { None } else { account_ids },
                entries,
                session_id,
                Some(retry_of),
                LaunchPreflight::new(&shared),
            )
            .await
        }
    }
}

async fn launch_accounts_impl(
    app: tauri::AppHandle,
    state: tauri::State<'_, SharedState>,
    account_ids: Option<Vec<String>>,
    entries: Option<Vec<LaunchAccountEntry>>,
    session_id: Option<&str>,
    cancellation_ticket: CancellationTicket,
    once_mods: &std::collections::HashSet<String>,
) -> Result<Vec<LaunchResult>, AppError> {
    let plan = LaunchBatchPlan::from_request(account_ids, entries)?;
    if plan.is_empty() {
        return Ok(Vec::new());
    }
    let account_ids = plan.account_ids();
    let mut config = state
        .configuration()
        .snapshot()
        .ok_or_else(|| AppError::ConfigReadError("尚未完成首次配置".to_string()))?;

    config.launch_session = config
        .launch_session
        .take()
        .filter(|session| Some(session.id.as_str()) == session_id);

    crate::hub_mod_settings::synchronize_installed(state.inner());
    if config.rune_audio_enabled {
        for account_id in account_ids {
            // A one-shot selection must not trigger a persistent Mod upgrade.
            if once_mods.contains(account_id) {
                continue;
            }
            let Ok(original) = AccountManager::load_meta(&config.accounts_dir, account_id) else {
                continue;
            };
            let (account, _) =
                resolve_launch_entry(&config, &plan, &original, false).unwrap_or((original, None));
            if preflight_account_meta(&config, &account, ContextPurpose::LaunchGame).is_err() {
                continue;
            }
            let Ok(context) =
                LaunchContext::for_account(&config, &account, ContextPurpose::LaunchGame)
            else {
                continue;
            };
            if let Err(error) = crate::audio_mod::upgrade_activity_if_needed(
                &app,
                account_id,
                &context.installation.game_directory,
                &account.mod_args,
            )
            .await
            {
                let _ = app.emit(
                    "launch-progress",
                    LaunchProgress::new(account_id, "mod", "warning", &error),
                );
            }
        }
    }

    // Resolve optional layout once. Account and authentication checks run separately for each member.
    let layout_config = config.clone();
    let layout_state = state.inner().clone();
    let layout_ids = account_ids.to_vec();
    let layout_plan = tokio::task::spawn_blocking(move || {
        crate::commands::window_layout::prepare_launch_layout(
            &layout_config,
            &layout_state,
            &layout_ids,
        )
    })
    .await
    .map_err(|e| AppError::FileError(e.to_string()))
    .and_then(|plan| plan)
    .unwrap_or_else(|error| {
        launch_warning(
            &app,
            &account_ids[0],
            "layout",
            &format!("本次跳过窗口布局，使用账号位置继续启动：{error}"),
        );
        None
    });
    let mut results = Vec::new();
    let total = account_ids.len();
    #[cfg(target_os = "windows")]
    let mut memory_trim = crate::infrastructure::memory_trim::BatchMemoryTrim::new(total);
    // 同名窗口检查不修改共享状态，因此不应被宿主运行时租约阻断。直到确实有账号
    // 要启动时才取得租约，并一直持有到本批次结束。
    let mut host_runtime_lease: Option<HostRuntimeLease> = None;

    for (i, account_id) in account_ids.iter().enumerate() {
        // 先按精确窗口标题检查。命中后不执行注册表、Settings、Battle.net 或 D2R
        // 的任何启动步骤，且不会阻断同一批次中的其他账号。
        let meta = match AccountManager::load_meta(&config.accounts_dir, account_id) {
            Ok(meta) => meta,
            Err(error) => {
                let result = account_path_error(account_id, error);
                let message = result
                    .error
                    .clone()
                    .unwrap_or_else(|| "账号配置无效".to_string());
                let _ = app.emit(
                    "launch-progress",
                    LaunchProgress::new(account_id, "done", "error", &message),
                );
                results.push(result);
                continue;
            }
        };
        if let Some(result) =
            skip_existing_account_window(&app, state.inner(), &config, account_id, &meta)
        {
            results.push(result);
            continue;
        }

        // 同名窗口检查是只读的，优先执行；只有确实需要启动时才取得该账号的生命周期
        // 租约。账号编辑/导入占用只影响当前账号，不阻断同批次的其他账号。
        let _account_lease = match AccountLifecycleLease::try_acquire(state.inner(), account_id) {
            Ok(lease) => lease,
            Err(error) => {
                let message = error.to_string();
                let _ = app.emit(
                    "launch-progress",
                    LaunchProgress::new(account_id, "done", "error", &message),
                );
                results.push(account_path_error(account_id, error));
                continue;
            }
        };
        // 关闭首次只读检查与取得租约之间的竞态窗口，租约内重新读取一次元数据。
        let meta = match AccountManager::load_meta(&config.accounts_dir, account_id) {
            Ok(meta) => meta,
            Err(error) => {
                results.push(failed_before_game(
                    account_id,
                    error,
                    progress_emitter(&app, account_id),
                ));
                continue;
            }
        };
        let preserved_default_mod_args =
            plan.override_for(account_id).map(|_| meta.mod_args.clone());
        let layout_target = layout_plan.as_ref().and_then(|layout| layout.target(&meta));
        let effective = resolve_launch_entry(&config, &plan, &meta, layout_target.is_some());
        if once_mods.contains(account_id) {
            if let Err(error) = &effective {
                results.push(failed_before_game(
                    account_id,
                    error,
                    progress_emitter(&app, account_id),
                ));
                continue;
            }
        }
        let (meta, graphics_override) = effective.unwrap_or_else(|error| {
            launch_warning(
                &app,
                account_id,
                "scheme",
                &format!("本账号的方案覆盖无效，按账号默认设置启动：{error}"),
            );
            (meta, None)
        });
        if let Some(result) =
            skip_existing_account_window(&app, state.inner(), &config, account_id, &meta)
        {
            results.push(result);
            continue;
        }

        // 单个账号的只读预检失败只影响该账号；未触碰共享宿主状态，可以继续下一项。
        if let Err(error) = preflight_account_meta(&config, &meta, ContextPurpose::LaunchGame) {
            let message = error.to_string();
            let _ = app.emit(
                "launch-progress",
                LaunchProgress::new(account_id, "done", "error", &message),
            );
            results.push(account_path_error(account_id, error));
            continue;
        }
        if host_runtime_lease.is_none() {
            // Token 启动同样会覆盖机器级 Launch Options\OSI 与 Settings.json；只在
            // 真正启动前取得宿主租约，避免并发流程串号或串配置。
            match HostRuntimeLease::try_acquire_for_launch(state.inner().as_ref()) {
                Ok(lease) => {
                    host_runtime_lease = Some(lease);
                }
                Err(error) => {
                    let message = error.to_string();
                    let _ = app.emit(
                        "launch-progress",
                        LaunchProgress::new(account_id, "done", "error", &message),
                    );
                    results.push(account_path_error(account_id, error));
                    continue;
                }
            }
        }

        // 每个真正需要启动的账号开始前检查取消标志；已存在的同名窗口仍按上方
        // 逻辑直接跳过并提示，不会被取消状态误报为失败。
        if is_cancelled(&state, cancellation_ticket) {
            emit_cancelled(&app, account_id);
            results.push(LaunchResult {
                account_id: account_id.to_string(),
                success: false,
                d2r_pid: None,
                error: Some("启动已被用户取消".to_string()),
                mutex_killed: false,
            });
            // 剩余未启动的账号也标记为取消
            for remaining in &account_ids[i + 1..] {
                emit_cancelled(&app, remaining);
                results.push(LaunchResult {
                    account_id: remaining.to_string(),
                    success: false,
                    d2r_pid: None,
                    error: Some("启动已被用户取消".to_string()),
                    mutex_killed: false,
                });
            }
            break;
        }

        let msg = format!("[{}/{}] 开始启动账号", i + 1, total);
        crate::logger::log_msg(
            "INFO",
            "Launch",
            &format!("[Account {}] [queue] [running]: {}", account_id, msg),
        );
        let _ = app.emit(
            "launch-progress",
            LaunchProgress::new(account_id, "queue", "running", &msg),
        );

        // 当前账号的生命周期租约保证本次启动期间元数据稳定。
        // 只有默认启动且明确选择了位置胶囊时，才把用户后续拖动写回该胶囊。
        let persist_position_changes =
            layout_target.is_none() && plan.should_persist_position_changes_for(account_id, &meta);
        let result = launch_single(
            &app,
            &config,
            &state,
            cancellation_ticket,
            account_id,
            meta,
            LaunchExecutionOptions {
                persist_position_changes,
                preserved_default_mod_args,
                graphics_override,
                layout_target,
            },
            #[cfg(target_os = "windows")]
            &mut memory_trim,
        )
        .await;
        let killed = result.mutex_killed;
        let success = result.success;
        let can_continue = launch_queue_can_continue(success, killed);
        let result_level = if success { "INFO" } else { "ERROR" };
        let pid = result.d2r_pid;
        let err = result.error.clone();
        crate::logger::log_msg(
            result_level,
            "Launch",
            &format!(
                "[Account {}] 启动结果: success={}, pid={:?}, error={:?}, mutex_killed={}",
                account_id, success, pid, err, killed
            ),
        );
        results.push(result);
        #[cfg(target_os = "windows")]
        if success {
            memory_trim.trim_halfway(&state, cancellation_ticket).await;
        }

        // 必须确认 WEB_TOKEN 变化并清除互斥句柄，失败或超时停止队列。
        if !can_continue && i + 1 < total {
            let (queue_message, remaining_error) =
                stopped_queue_messages(is_cancelled(&state, cancellation_ticket), success);
            let _ = app.emit(
                "launch-progress",
                LaunchProgress::new(account_id, "queue", "warning", queue_message),
            );
            for remaining in &account_ids[i + 1..] {
                progress_emitter(&app, remaining)("done", "error", remaining_error);
                results.push(LaunchResult {
                    account_id: remaining.to_string(),
                    success: false,
                    d2r_pid: None,
                    error: Some(remaining_error.to_string()),
                    mutex_killed: false,
                });
            }
            break;
        }

        // 如果还有下一个账号，等 2 秒让系统稳定
        if i + 1 < total && !is_cancelled(&state, cancellation_ticket) {
            tokio::time::sleep(std::time::Duration::from_secs(2)).await;
        }
    }

    #[cfg(target_os = "windows")]
    memory_trim.trim(&state, cancellation_ticket).await;

    let restore_config = state
        .configuration()
        .snapshot()
        .unwrap_or_else(|| config.clone());
    if layout_plan.is_some()
        && selected_window_layout(&restore_config).is_some()
        && !is_cancelled(&state, cancellation_ticket)
    {
        let restore_state = state.inner().clone();
        if let Ok(Err(error)) = tokio::task::spawn_blocking(move || {
            crate::commands::window_layout::restore_layout(&restore_config, &restore_state)
        })
        .await
        {
            crate::logger::log_msg("WARN", "Layout", &error.to_string());
        }
    }

    // This runs inside the same task and host lease, after every game's cleanup,
    // the final memory trim, and window arrangement. Only reopen the client.
    let retained_account_id = battle_net_account_to_keep(
        config.keep_battle_net_account_id.as_deref(),
        &results,
        is_cancelled(&state, cancellation_ticket),
    )
    .map(str::to_string);
    if let Some(account_id) = retained_account_id {
        let retained = reopen_battle_net_after_launch(
            &app,
            &config,
            &state,
            cancellation_ticket,
            &account_id,
            &mut host_runtime_lease,
        )
        .await;
        let (status, message) = if retained.success {
            ("ok", "多开完成，所选账号的战网已保留".to_string())
        } else {
            let warning = format!(
                "游戏启动已完成，但保留战网失败: {}",
                retained.error.as_deref().unwrap_or("未知错误"),
            );
            // Keep the original game's success, PID, and mutex result. The
            // frontend presents success + error as a nonblocking warning.
            if let Some(result) = results
                .iter_mut()
                .find(|result| result.account_id == account_id)
            {
                result.error = Some(match result.error.take() {
                    Some(previous) => format!("{previous}；{warning}"),
                    None => warning.clone(),
                });
            }
            ("warning", warning)
        };
        crate::logger::log_msg(
            if retained.success { "INFO" } else { "WARN" },
            "Launch",
            &format!("[Account {account_id}] [keep-battle-net] [{status}]: {message}"),
        );
        let _ = app.emit(
            "launch-progress",
            LaunchProgress::new(&account_id, "done", status, &message),
        );
    }

    Ok(results)
}

fn stopped_queue_messages(cancelled: bool, success: bool) -> (&'static str, &'static str) {
    if cancelled {
        ("已取消后续账号启动", "启动已被用户取消")
    } else if success {
        ("互斥句柄未清除，后续账号暂停启动", "互斥句柄未清除，已暂停")
    } else {
        (
            "当前账号启动失败，后续账号暂停启动",
            "前序账号启动失败，已暂停",
        )
    }
}

fn emit_cancelled(app: &tauri::AppHandle, account_id: &str) {
    crate::logger::log_msg(
        "INFO",
        "Launch",
        &format!("[Account {}] 启动已被用户取消", account_id),
    );
    let _ = app.emit(
        "launch-progress",
        LaunchProgress::new(account_id, "done", "error", "已取消"),
    );
}

/// Runs one account launch. `memory_trim` stays a separate `&mut` borrow that
/// outlives this call, so the arguments are passed flat.
#[allow(clippy::too_many_arguments)]
async fn launch_single(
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
    let preflight_context =
        match LaunchContext::for_account(config, &meta, ContextPurpose::LaunchGame) {
            Ok(context) => context,
            Err(error) => {
                return failed_before_game(account_id, error, progress_emitter(app, account_id))
            }
        };

    if preflight_context.auth_mode != AuthMode::BattleNet {
        let LaunchExecutionOptions {
            graphics_override,
            layout_target,
            ..
        } = options;
        return launch_game_client(
            app,
            config,
            state,
            GameClientLaunchRequest {
                cancellation_ticket,
                account_id,
                meta: &meta,
                context: &preflight_context,
                graphics_override: graphics_override.as_ref(),
                layout_target,
            },
            #[cfg(target_os = "windows")]
            memory_trim,
        )
        .await;
    }

    battle_net::launch_bnet_game(
        app,
        config,
        state,
        cancellation_ticket,
        account_id,
        meta,
        options,
        #[cfg(target_os = "windows")]
        memory_trim,
    )
    .await
}

fn progress_emitter<'a>(
    app: &'a tauri::AppHandle,
    account_id: &'a str,
) -> impl Fn(&str, &str, &str) + Copy + 'a {
    move |step, status, msg| {
        crate::logger::log_msg(
            match status {
                "error" => "ERROR",
                "warning" => "WARN",
                _ => "INFO",
            },
            "Launch",
            &format!("[Account {account_id}] [{step}] [{status}]: {msg}"),
        );
        let _ = app.emit(
            "launch-progress",
            LaunchProgress::new(account_id, step, status, msg),
        );
    }
}

pub(crate) use crate::domain::mod_arguments::parse_windows_command_line;

/// 解码 .reg 注册表文件内容为 String。
/// Windows regedit 导出默认 UTF-16LE（BOM 0xFF 0xFE），也兼容 UTF-8（含或不含 BOM）。
/// 返回 None 表示文件编码无法识别或解码失败——调用方应拒绝导入（Fail-Safe）。
fn decode_reg_file(raw: &[u8]) -> Option<String> {
    if raw.len() >= 2 && raw[0] == 0xFF && raw[1] == 0xFE {
        // UTF-16LE with BOM
        let u16_bytes = &raw[2..];
        if !u16_bytes.len().is_multiple_of(2) {
            return None;
        }
        let u16_words: Vec<u16> = u16_bytes
            .as_chunks::<2>()
            .0
            .iter()
            .map(|bytes| u16::from_le_bytes(*bytes))
            .collect();
        String::from_utf16(&u16_words).ok()
    } else if raw.len() >= 3 && raw[0] == 0xEF && raw[1] == 0xBB && raw[2] == 0xBF {
        // UTF-8 with BOM
        String::from_utf8(raw[3..].to_vec()).ok()
    } else {
        // Assume UTF-8 without BOM (or plain ASCII)
        String::from_utf8(raw.to_vec()).ok()
    }
}
