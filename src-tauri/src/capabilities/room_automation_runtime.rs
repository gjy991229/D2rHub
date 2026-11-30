//! Tauri/Windows adapter for the optional room-automation capability.
//!
//! The sidecar controller is the only configuration authority. This adapter
//! owns every shortcut, account lease, cancellation signal
//! and worker thread for exactly the capability's running lifetime.

use super::room_automation::{
    FollowerJoinMode, RoomAutomationConfig, WaitingMode, WorkflowPhase, WorkflowRecoveryAction,
    WorkflowStateError, WorkflowStatus, WorkflowTaskId, WorkflowTaskState,
};
use super::room_automation_config::{
    RoomAutomationConfigController, RoomAutomationConfigControllerError,
    RoomAutomationConfigSnapshot, ROOM_AUTOMATION_MODULE_ID,
};
use super::supervisor::CapabilitySupervisor;
use crate::application::capability::{
    CapabilityDriver, CapabilityFailure, CapabilityHealth, CapabilityId,
};
use crate::application::multi_instance::{
    AccountLeaseManager, AccountOperationLeases, RunningInstance,
};
use crate::application::task_runtime::{TaskHandle, TaskRequest};
use crate::commands::account::AccountManager;
use crate::domain::config::GlobalConfig;
use crate::domain::room_automation::CollaborationMode;
use crate::error::AppError;
use crate::input_listener::{
    register_unbounded_capability_shortcuts, replace_unbounded_capability_shortcuts,
    CapabilityShortcutRegistration,
};
use crate::state::SharedState;
use parking_lot::{Mutex, RwLock};
use serde::Serialize;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
#[cfg(test)]
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Weak};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use tauri::{Emitter, Manager};

#[cfg(target_os = "windows")]
use super::room_automation_windows::{self as windows, CancellationCheck};

pub(crate) const ROOM_AUTOMATION_ID: CapabilityId = CapabilityId::new(ROOM_AUTOMATION_MODULE_ID);
pub(crate) const STATUS_EVENT: &str = "room-automation://status-changed";
pub(crate) const CONFIG_EVENT: &str = "room-automation://config-committed";

const PRIMARY_ACTION: &str = "start-primary";
const FOLLOWERS_ACTION: &str = "start-followers";

type PreparedWorkflow = (
    RoomAutomationConfig,
    RunningInstance,
    Vec<(String, RunningInstance)>,
);

type PreparedPrimaryWorkflow = (RoomAutomationConfig, RunningInstance);

struct CancellationSignal {
    task_id: Option<WorkflowTaskId>,
    cancelled: AtomicBool,
    state: std::sync::Mutex<()>,
    changed: Condvar,
}

impl CancellationSignal {
    fn new() -> Self {
        Self {
            task_id: None,
            cancelled: AtomicBool::new(false),
            state: std::sync::Mutex::new(()),
            changed: Condvar::new(),
        }
    }

    fn for_task(task_id: WorkflowTaskId) -> Self {
        Self {
            task_id: Some(task_id),
            ..Self::new()
        }
    }

    fn cancel(&self) {
        let _guard = self.state.lock().unwrap_or_else(|error| error.into_inner());
        self.cancelled.store(true, Ordering::Release);
        self.changed.notify_all();
    }

    fn check_active(&self) -> Result<(), String> {
        if self.cancelled.load(Ordering::Acquire) {
            Err("自动跟房流程已取消".to_string())
        } else {
            Ok(())
        }
    }

    fn wait(&self, duration: Duration) -> bool {
        if self.cancelled.load(Ordering::Acquire) {
            return true;
        }
        let guard = self.state.lock().unwrap_or_else(|error| error.into_inner());
        let (_guard, _) = self
            .changed
            .wait_timeout_while(guard, duration, |_| !self.cancelled.load(Ordering::Acquire))
            .unwrap_or_else(|error| error.into_inner());
        self.cancelled.load(Ordering::Acquire)
    }
}

#[cfg(target_os = "windows")]
impl CancellationCheck for CancellationSignal {
    fn task_id(&self) -> Option<u64> {
        self.task_id.map(|task_id| task_id.0)
    }

    fn check(&self) -> Result<(), String> {
        self.check_active()
    }

    fn wait_cancelled(&self, duration: Duration) -> bool {
        self.wait(duration)
    }
}

trait RuntimeHost: Send + Sync {
    fn prepare_background_room(
        &self,
        _config: &RoomAutomationConfig,
        _primary_pid: u32,
        _follower_pids: &[u32],
        _room_name: &str,
        _cancel: &CancellationSignal,
    ) -> Result<(), String> {
        Err("当前运行环境不支持后台同步粘贴".to_string())
    }
    fn account_shortcuts(&self) -> Result<Vec<String>, String>;
    fn existing_account_ids(&self) -> Result<Vec<String>, String>;
    fn canonicalize_and_validate_accounts(
        &self,
        config: &mut RoomAutomationConfig,
    ) -> Result<(), String>;
    fn running_instance(&self, account_id: &str) -> Result<RunningInstance, String>;
    fn room_creation_instance(&self, account_id: &str) -> Result<RunningInstance, String> {
        self.running_instance(account_id)
    }
    fn foreground_is_game(&self) -> bool;

    /// Restore a participant window. Only `focus` may change foreground, and
    /// the caller focuses the workflow's designated account last.
    fn restore_participant(&self, _pid: u32, _focus: bool) -> bool {
        false
    }

    /// Minimize a participant window after its join command was delivered.
    fn minimize_participant(&self, _pid: u32) -> bool {
        false
    }

    fn validate_prepared_follower(&self, account_id: &str, room_name: &str) -> Result<(), String>;

    fn run_follower(
        &self,
        config: &RoomAutomationConfig,
        account_id: &str,
        pid: u32,
        room_name: &str,
        cancel: &CancellationSignal,
    ) -> Result<(), String>;
}

struct WindowsRuntimeHost {
    state: SharedState,
}

impl WindowsRuntimeHost {
    fn global_config(&self) -> Result<GlobalConfig, String> {
        self.state
            .configuration()
            .snapshot()
            .ok_or_else(|| "尚未加载全局配置".to_string())
    }

    fn account_map<'a>(
        &self,
        requested: impl IntoIterator<Item = &'a str>,
    ) -> Result<BTreeMap<String, crate::domain::account::AccountMeta>, String> {
        let config = self.global_config()?;
        let requested: BTreeSet<_> = requested.into_iter().map(str::to_ascii_lowercase).collect();
        let mut accounts = BTreeMap::new();
        for id in AccountManager::list_ids(&config.accounts_dir) {
            let key = id.to_ascii_lowercase();
            if !requested.contains(&key) {
                continue;
            }
            let account = match AccountManager::load_meta(&config.accounts_dir, &id) {
                Ok(account) => account,
                Err(AppError::AccountNotFound(_)) => {
                    crate::logger::log_msg(
                        "WARN",
                        "RoomAutomation",
                        &format!("忽略缺少 account.json 的残留账号目录：{id}"),
                    );
                    continue;
                }
                Err(error) => return Err(format!("读取账号 {id}/account.json 失败：{error}")),
            };
            accounts.insert(key, account);
        }
        Ok(accounts)
    }
}

impl RuntimeHost for WindowsRuntimeHost {
    fn validate_prepared_follower(&self, account_id: &str, room_name: &str) -> Result<(), String> {
        let instance = self.running_instance(account_id)?;
        #[cfg(target_os = "windows")]
        {
            windows::validate_prepared_follower(instance.pid, room_name)
        }
        #[cfg(not(target_os = "windows"))]
        {
            let _ = (instance, room_name);
            Err("自动跟房仅支持 Windows".to_string())
        }
    }

    fn prepare_background_room(
        &self,
        config: &RoomAutomationConfig,
        primary_pid: u32,
        follower_pids: &[u32],
        room_name: &str,
        cancel: &CancellationSignal,
    ) -> Result<(), String> {
        #[cfg(target_os = "windows")]
        {
            windows::prepare_background_room(config, primary_pid, follower_pids, room_name, cancel)
        }
        #[cfg(not(target_os = "windows"))]
        {
            let _ = (config, primary_pid, follower_pids, room_name, cancel);
            Err("自动跟房仅支持 Windows".to_string())
        }
    }
    fn account_shortcuts(&self) -> Result<Vec<String>, String> {
        let config = self.global_config()?;
        let mut shortcuts = self
            .state
            .shortcut_map
            .read()
            .keys()
            .cloned()
            .collect::<BTreeSet<_>>();
        if let Ok(Value::Object(bindings)) =
            serde_json::from_str::<Value>(&config.shortcut_bindings_json)
        {
            shortcuts.extend(
                bindings
                    .values()
                    .filter_map(Value::as_str)
                    .map(|shortcut| shortcut.trim().to_ascii_lowercase())
                    .filter(|shortcut| !shortcut.is_empty()),
            );
        }
        Ok(shortcuts.into_iter().collect())
    }

    fn existing_account_ids(&self) -> Result<Vec<String>, String> {
        let config = self.global_config()?;
        let root = std::path::Path::new(&config.accounts_dir);
        Ok(AccountManager::list_ids(&config.accounts_dir)
            .into_iter()
            .filter(|id| {
                let directory = root.join(id);
                directory.join("account.json").exists()
                    || directory.join("account.json.bak").exists()
            })
            .collect())
    }

    fn canonicalize_and_validate_accounts(
        &self,
        config: &mut RoomAutomationConfig,
    ) -> Result<(), String> {
        let accounts = self.account_map(
            std::iter::once(config.primary_account_id.as_str())
                .chain(config.follower_account_ids.iter().map(String::as_str)),
        )?;
        canonicalize_account_references(config, &accounts)?;
        let shortcuts = self.account_shortcuts()?;
        config
            .validate(shortcuts.iter().map(String::as_str))
            .map_err(|error| error.to_string())
    }

    fn running_instance(&self, account_id: &str) -> Result<RunningInstance, String> {
        let account = self
            .account_map([account_id])?
            .remove(&account_id.to_ascii_lowercase())
            .ok_or_else(|| format!("账号“{account_id}”不存在"))?;
        if let Some(instance) = self
            .state
            .multi_instance()
            .facade()
            .instance(account_id)
            .filter(|instance| instance.launch.is_some())
        {
            if crate::infrastructure::system::find_game_hwnd(instance.pid).is_some() {
                return Ok(instance);
            }
        }

        let window_title = if account.display_name.trim().is_empty() {
            account.id.as_str()
        } else {
            account.display_name.as_str()
        };
        let pid = crate::infrastructure::system::find_unique_d2r_pid_by_exact_title(window_title)
            .ok_or_else(|| {
                format!(
                    "账号“{account_id}”没有可用的启动快照，且未找到标题为“{window_title}”的唯一 D2R 窗口"
                )
            })?;
        crate::logger::log_msg(
            "WARN",
            "RoomAutomation",
            &format!(
                "账号“{account_id}”没有可用的启动快照；已按精确窗口标题“{window_title}”兼容匹配 PID {pid}"
            ),
        );
        Ok(RunningInstance {
            account_id: account.id,
            pid,
            launch: None,
        })
    }

    fn foreground_is_game(&self) -> bool {
        #[cfg(target_os = "windows")]
        {
            windows::foreground_is_game()
        }
        #[cfg(not(target_os = "windows"))]
        {
            false
        }
    }

    fn restore_participant(&self, pid: u32, focus: bool) -> bool {
        #[cfg(target_os = "windows")]
        {
            let Some(hwnd) = crate::infrastructure::system::restore_game_window_by_pid(pid) else {
                return false;
            };
            if focus {
                crate::infrastructure::system::bring_window_to_foreground_raw(hwnd);
            }
            true
        }
        #[cfg(not(target_os = "windows"))]
        {
            let _ = (pid, focus);
            false
        }
    }

    fn minimize_participant(&self, pid: u32) -> bool {
        #[cfg(target_os = "windows")]
        {
            crate::infrastructure::system::minimize_game_window_by_pid(pid)
        }
        #[cfg(not(target_os = "windows"))]
        {
            let _ = pid;
            false
        }
    }

    fn room_creation_instance(&self, account_id: &str) -> Result<RunningInstance, String> {
        let instance = self.running_instance(account_id)?;
        #[cfg(target_os = "windows")]
        windows::validate_room_window(instance.pid)?;
        Ok(instance)
    }

    fn run_follower(
        &self,
        config: &RoomAutomationConfig,
        account_id: &str,
        pid: u32,
        room_name: &str,
        cancel: &CancellationSignal,
    ) -> Result<(), String> {
        #[cfg(target_os = "windows")]
        {
            windows::submit_prepared_follower(config, account_id, pid, room_name, cancel)
        }
        #[cfg(not(target_os = "windows"))]
        {
            let _ = (config, account_id, pid, room_name, cancel);
            Err("自动跟房仅支持 Windows".to_string())
        }
    }
}

fn canonicalize_account_references(
    config: &mut RoomAutomationConfig,
    accounts: &BTreeMap<String, crate::domain::account::AccountMeta>,
) -> Result<(), String> {
    let enabled = config.enabled;
    let canonical = |account_id: &str| -> Result<Option<String>, String> {
        let Some(account) = accounts.get(&account_id.trim().to_ascii_lowercase()) else {
            return if enabled {
                Err(format!("账号“{account_id}”不存在"))
            } else {
                Ok(None)
            };
        };
        if enabled && !account.initialized {
            return Err(format!("账号“{}”尚未初始化", account.id));
        }
        Ok(Some(account.id.clone()))
    };

    if !config.primary_account_id.is_empty() {
        config.primary_account_id = canonical(&config.primary_account_id)?.unwrap_or_default();
    }
    config.follower_account_ids = config
        .follower_account_ids
        .iter()
        .filter_map(|account_id| canonical(account_id).transpose())
        .collect::<Result<Vec<_>, _>>()?;
    Ok(())
}

trait RuntimeBridge: Send + Sync {
    fn publish_status(&self, status: &WorkflowStatus);
    fn publish_config(&self, snapshot: &RoomAutomationConfigSnapshot);
    fn apply_requested(&self, enabled: bool) -> Result<(), String>;
}

struct TauriRuntimeBridge {
    app: tauri::AppHandle,
    state: SharedState,
    unified_task: Mutex<Option<UnifiedWorkflowTask>>,
}

struct UnifiedWorkflowTask {
    workflow_id: WorkflowTaskId,
    handle: TaskHandle,
}

impl TauriRuntimeBridge {
    fn publish_unified_task(&self, status: &WorkflowStatus) {
        let Some(workflow_id) = status.task_id else {
            return;
        };
        let mut active = self.unified_task.lock();
        if active
            .as_ref()
            .is_some_and(|task| task.workflow_id != workflow_id)
        {
            if let Some(previous) = active.take() {
                let _ = previous.handle.cancelled("房间工作流已由新的重试任务替代");
            }
        }

        if active.is_none() && !status.phase.is_terminal() {
            let request = TaskRequest::new("room-automation")
                .with_conflict_key("room-automation-workflow")
                .non_retryable()
                .with_initial_status("primary", "自动跟房工作流已启动");
            match self.state.tasks().begin(match status.room_name.as_deref() {
                Some(room_name) => request.for_subject(room_name),
                None => request,
            }) {
                Ok(handle) => {
                    *active = Some(UnifiedWorkflowTask {
                        workflow_id,
                        handle,
                    });
                }
                Err(error) => {
                    crate::logger::log_msg(
                        "WARN",
                        "RoomAutomation",
                        &format!("登记统一任务失败，工作流继续按原状态机运行: {error}"),
                    );
                    return;
                }
            }
        }

        let Some(current) = active.as_ref() else {
            return;
        };
        if current.workflow_id != workflow_id {
            return;
        }
        match status.phase {
            WorkflowPhase::Primary => {
                let message = if status
                    .primary_account_id
                    .as_deref()
                    .is_none_or(str::is_empty)
                {
                    "正在准备本机账号加入房间"
                } else {
                    "主号正在创建房间"
                };
                let _ = current.handle.update(20, "primary", message);
            }
            WorkflowPhase::Waiting => {
                let message = match status.waiting_mode {
                    Some(WaitingMode::Automatic { .. }) => "等待自动启动小号跟进",
                    _ => "等待确认并启动小号跟进",
                };
                let _ = current.handle.update(45, "waiting", message);
            }
            WorkflowPhase::Followers => {
                let total = status.follower_account_ids.len().max(1);
                let completed = status.completed_follower_account_ids.len().min(total);
                let progress = 50 + ((completed * 45) / total) as u8;
                let undelivered = status.undelivered_follower_account_ids.len();
                let message = if undelivered > 0 {
                    format!("小号指令已派发 {completed}/{total}，{undelivered} 个窗口未送达")
                } else {
                    format!("小号指令已派发 {completed}/{total}")
                };
                let _ = current.handle.update(progress, "followers", &message);
            }
            WorkflowPhase::Complete => {
                if let Some(completed) = active.take() {
                    let undelivered = status.undelivered_follower_account_ids.len();
                    let message = if undelivered > 0 {
                        format!("跟房指令已全部派发，{undelivered} 个窗口未送达")
                    } else {
                        "跟房指令已全部派发".to_string()
                    };
                    let _ = completed.handle.succeed(&message);
                }
            }
            WorkflowPhase::Cancelled => {
                if let Some(cancelled) = active.take() {
                    let _ = cancelled.handle.cancelled("自动跟房工作流已取消");
                }
            }
            WorkflowPhase::Error => {
                if let Some(failed) = active.take() {
                    let message = status.last_error.as_deref().unwrap_or("自动跟房工作流失败");
                    let _ = failed.handle.fail("room-automation-failed", message);
                }
            }
            WorkflowPhase::Idle => {}
        }
    }
}

impl RuntimeBridge for TauriRuntimeBridge {
    fn publish_status(&self, status: &WorkflowStatus) {
        self.publish_unified_task(status);
        if let Err(error) = self.app.emit(STATUS_EVENT, status) {
            crate::logger::log_msg(
                "WARN",
                "RoomAutomation",
                &format!("发布任务状态失败: {error}"),
            );
        }
    }

    fn publish_config(&self, snapshot: &RoomAutomationConfigSnapshot) {
        if let Err(error) = self.app.emit(CONFIG_EVENT, snapshot) {
            crate::logger::log_msg(
                "WARN",
                "RoomAutomation",
                &format!("发布配置提交失败: {error}"),
            );
        }
    }

    fn apply_requested(&self, enabled: bool) -> Result<(), String> {
        self.state.configuration().project_current(|config| {
            let installed = self.state.optional_runtime_ready()
                && config.is_some_and(|config| {
                    config.optional_module_runtime_allowed(
                        crate::domain::config::OPTIONAL_MODULE_ROOM_AUTOMATION,
                    )
                });
            self.state
                .capabilities()
                .set_requested(ROOM_AUTOMATION_ID, installed && enabled)
                .map_err(|error| error.to_string())
        })?;
        crate::vision::refresh_room_mode(&self.app)?;
        if let Some(supervisor) = self.app.try_state::<CapabilitySupervisor>() {
            supervisor.schedule_reconcile();
        }
        Ok(())
    }
}

struct WorkflowWorker {
    task_id: WorkflowTaskId,
    cancel: Arc<CancellationSignal>,
    handle: JoinHandle<()>,
}

struct ShortcutWorker {
    registration: CapabilityShortcutRegistration,
    handle: JoinHandle<()>,
}

#[derive(Default)]
struct Lifecycle {
    started: bool,
    shortcut: Option<ShortcutWorker>,
    workflow: Option<WorkflowWorker>,
    leases: Option<AccountOperationLeases>,
    last_error: Option<CapabilityFailure>,
}

/// Concrete capability manager shared by the lifecycle registry and commands.
pub(crate) struct RoomAutomationManager {
    controller: RoomAutomationConfigController,
    snapshot: RwLock<RoomAutomationConfigSnapshot>,
    workflow: Mutex<WorkflowTaskState>,
    lifecycle: Mutex<Lifecycle>,
    operation: Mutex<()>,
    /// Linearizes a durable configuration commit with its requested-intent
    /// application without holding `operation` across supervisor callbacks.
    config_apply: Mutex<()>,
    leases: AccountLeaseManager,
    host: Arc<dyn RuntimeHost>,
    bridge: Arc<dyn RuntimeBridge>,
    self_reference: Weak<RoomAutomationManager>,
}

type ManagerInitialization = Result<Arc<RoomAutomationManager>, CapabilityFailure>;

/// A shared, lazy manager slot. Registering an uninstalled module performs no I/O.
/// Initialization and explicit retry share one slot across IPC and the supervisor.
#[derive(Clone, Default)]
pub(crate) struct RoomAutomationCommandState {
    initialization: Arc<Mutex<()>>,
    manager: Arc<RwLock<Option<ManagerInitialization>>>,
}

/// A successful save means the sidecar commit is durable. Runtime application
/// is reported separately so callers never have to infer a partial success
/// from generation changes or a later reload.
#[derive(Clone, Debug, Serialize)]
pub(crate) struct RoomAutomationSaveOutcome {
    pub snapshot: RoomAutomationConfigSnapshot,
    pub apply_warning: Option<String>,
}

impl RoomAutomationCommandState {
    fn initialize_with(
        &self,
        initialize: impl FnOnce() -> ManagerInitialization,
    ) -> ManagerInitialization {
        let _initialization = self.initialization.lock();
        if let Some(result) = self.manager.read().as_ref() {
            return result.clone();
        }
        let result = initialize();
        *self.manager.write() = Some(result.clone());
        result
    }

    pub(crate) fn initialize(&self, app: &tauri::AppHandle) {
        let _ = self.initialize_with(|| {
            RoomAutomationManager::install(app).inspect_err(|failure| {
                crate::logger::log_msg(
                    "ERROR",
                    "RoomAutomation",
                    &format!("自动跟房 capability 安装失败: {}", failure.message),
                );
            })
        });
    }

    pub(crate) fn is_initialized(&self) -> bool {
        self.manager.read().is_some()
    }

    pub(crate) fn clear_initialization_failure(&self) {
        let _initialization = self.initialization.lock();
        let mut slot = self.manager.write();
        if matches!(slot.as_ref(), Some(Err(_))) {
            *slot = None;
        }
    }

    pub(crate) fn manager(&self) -> Result<Arc<RoomAutomationManager>, String> {
        match self.manager.read().as_ref() {
            Some(Ok(manager)) => Ok(manager.clone()),
            Some(Err(failure)) => Err(failure.message.clone()),
            None => Err("自动跟房模块尚未加载".to_string()),
        }
    }
}

impl CapabilityDriver for RoomAutomationCommandState {
    fn start(&self) -> Result<(), CapabilityFailure> {
        let slot = self.manager.read().clone();
        match slot {
            Some(Ok(manager)) => manager.start(),
            Some(Err(failure)) => Err(failure),
            None => Err(CapabilityFailure::new(
                "module-not-loaded",
                "自动跟房模块尚未加载",
            )),
        }
    }

    fn stop(&self) -> Result<(), CapabilityFailure> {
        let slot = self.manager.read().clone();
        match slot {
            Some(Ok(manager)) => manager.stop(),
            _ => Ok(()),
        }
    }

    fn health(&self) -> CapabilityHealth {
        let slot = self.manager.read().clone();
        match slot {
            Some(Ok(manager)) => manager.health(),
            Some(Err(failure)) => CapabilityHealth::Failed(failure),
            None => CapabilityHealth::Healthy,
        }
    }

    fn account_removed(&self, account_id: &str) -> Result<(), CapabilityFailure> {
        let slot = self.manager.read().clone();
        match slot {
            Some(Ok(manager)) => manager.account_removed(account_id),
            // Initialization prunes persisted references before the module can start.
            _ => Ok(()),
        }
    }
}

impl RoomAutomationManager {
    pub(crate) fn install(app: &tauri::AppHandle) -> Result<Arc<Self>, CapabilityFailure> {
        #[cfg(not(target_os = "windows"))]
        return Err(CapabilityFailure::new(
            "platform-unsupported",
            "room automation is only available on Windows",
        ));

        #[cfg(target_os = "windows")]
        {
            let state = app.state::<SharedState>().inner().clone();
            let global = state
                .configuration()
                .snapshot()
                .ok_or_else(|| CapabilityFailure::new("config-unavailable", "尚未加载全局配置"))?;
            let host: Arc<dyn RuntimeHost> = Arc::new(WindowsRuntimeHost {
                state: state.clone(),
            });
            let shortcuts = host
                .account_shortcuts()
                .map_err(|error| CapabilityFailure::new("shortcut-config-invalid", error))?;
            let controller =
                RoomAutomationConfigController::new(&state.app_data_dir).map_err(config_failure)?;
            let legacy = global
                .preserved_unknown_fields
                .get("room_rotation")
                .cloned();
            let mut snapshot = controller
                // Cross-module key conflicts must not make the settings
                // manager inaccessible. Activation checks the current keys.
                .load_or_initialize(legacy, &[])
                .map_err(config_failure)?;
            crate::input_listener::with_shortcut_routing_transaction(|| {
                crate::input_listener::replace_saved_capability_shortcuts(
                    ROOM_AUTOMATION_MODULE_ID,
                    [
                        snapshot.config.shortcut.as_str(),
                        snapshot.config.join_shortcut.as_str(),
                    ],
                );
            });
            snapshot = prune_missing_accounts(&controller, snapshot, host.as_ref())?;
            if !global
                .optional_module_installed(crate::domain::config::OPTIONAL_MODULE_ROOM_AUTOMATION)
                && snapshot.config.enabled
            {
                let mut disabled = snapshot.config.clone();
                disabled.enabled = false;
                snapshot = controller
                    .save(snapshot.generation, disabled, &shortcuts)
                    .map_err(config_failure)?;
            }

            let mut validated = snapshot.config.clone();
            match host.canonicalize_and_validate_accounts(&mut validated) {
                Ok(()) if validated != snapshot.config => {
                    snapshot = controller
                        .save(snapshot.generation, validated, &shortcuts)
                        .map_err(config_failure)?;
                }
                Ok(()) => {}
                Err(error) => crate::logger::log_msg(
                    "WARN",
                    "RoomAutomation",
                    &format!("配置需要修正，保留设置入口；启动时将阻止无效配置：{error}"),
                ),
            }

            let bridge: Arc<dyn RuntimeBridge> = Arc::new(TauriRuntimeBridge {
                app: app.clone(),
                state: state.clone(),
                unified_task: Mutex::new(None),
            });
            let leases = state.multi_instance().account_leases().clone();
            Ok(Self::new(controller, snapshot, leases, host, bridge))
        }
    }

    fn new(
        controller: RoomAutomationConfigController,
        snapshot: RoomAutomationConfigSnapshot,
        leases: AccountLeaseManager,
        host: Arc<dyn RuntimeHost>,
        bridge: Arc<dyn RuntimeBridge>,
    ) -> Arc<Self> {
        Arc::new_cyclic(|self_reference| Self {
            controller,
            snapshot: RwLock::new(snapshot),
            workflow: Mutex::new(WorkflowTaskState::default()),
            lifecycle: Mutex::new(Lifecycle::default()),
            operation: Mutex::new(()),
            config_apply: Mutex::new(()),
            leases,
            host,
            bridge,
            self_reference: self_reference.clone(),
        })
    }

    pub(crate) fn requested_enabled(&self) -> bool {
        self.snapshot.read().config.runtime_enabled()
    }

    pub(crate) fn get_config(&self) -> RoomAutomationConfigSnapshot {
        self.snapshot.read().clone()
    }

    /// Wait until the follower client has had time to load the room, then trim
    /// its working set and minimize it. The join-command ack is not a loading
    /// signal: minimizing at that point can cut off texture streaming.
    fn schedule_post_join_window_cleanup(
        &self,
        account_id: &str,
        pid: u32,
        delay_secs: f64,
        cancel: &Arc<CancellationSignal>,
    ) {
        let delay = if delay_secs.is_finite() {
            Duration::from_secs_f64(delay_secs.clamp(0.0, 120.0))
        } else {
            Duration::from_secs(20)
        };
        if delay.is_zero() {
            Self::post_join_window_cleanup(&self.host, account_id, pid);
            return;
        }
        let cancel = Arc::clone(cancel);
        let host = Arc::clone(&self.host);
        let account_id = account_id.to_string();
        std::thread::spawn(move || {
            if cancel.wait(delay) {
                return;
            }
            Self::post_join_window_cleanup(&host, &account_id, pid);
        });
    }

    fn post_join_window_cleanup(host: &Arc<dyn RuntimeHost>, account_id: &str, pid: u32) {
        #[cfg(target_os = "windows")]
        crate::infrastructure::memory_trim::trim_working_set_by_pid(pid, account_id);
        #[cfg(not(target_os = "windows"))]
        let _ = account_id;
        host.minimize_participant(pid);
    }

    pub(crate) fn get_status(&self) -> WorkflowStatus {
        self.workflow.lock().snapshot()
    }

    pub(crate) fn save_config(
        &self,
        expected_generation: u64,
        candidate: RoomAutomationConfig,
    ) -> Result<RoomAutomationSaveOutcome, String> {
        self.save_config_with_chat_reset(expected_generation, candidate, false)
    }

    pub(crate) fn save_config_with_chat_reset(
        &self,
        expected_generation: u64,
        mut candidate: RoomAutomationConfig,
        reset_chat_history: bool,
    ) -> Result<RoomAutomationSaveOutcome, String> {
        let _config_apply = self.config_apply.lock();
        // Check while owning the same lock as shortcut/chat dispatch. A task
        // can otherwise start between the cancellation check and the save.
        let operation = loop {
            self.join_finished_workflow();
            let operation = self.operation.lock();
            if !self.workflow_is_reserved() {
                break operation;
            }
            drop(operation);
            self.cancel()?;
        };
        let previous = self.get_config();

        candidate
            .normalize_legacy()
            .map_err(|error| error.to_string())?;
        let saved = crate::input_listener::with_shortcut_routing_transaction(|| {
            self.host
                .canonicalize_and_validate_accounts(&mut candidate)?;
            // Reject conflicts before durable save, even when routes are dormant.
            // Unchanged disabled drafts remain editable/recoverable.
            if candidate.enabled
                || candidate.shortcut != previous.config.shortcut
                || candidate.join_shortcut != previous.config.join_shortcut
            {
                crate::input_listener::validate_saved_capability_shortcuts(
                    ROOM_AUTOMATION_MODULE_ID,
                    [
                        candidate.shortcut.as_str(),
                        candidate.join_shortcut.as_str(),
                    ],
                )?;
            }
            let shortcuts = self.host.account_shortcuts()?;
            // Commit the reset with the configuration, so failed saves cannot
            // erase history. Automatic sequence advancement bypasses this path.
            candidate.chat_signal_epoch = if reset_chat_history
                || candidate.collaboration_mode != previous.config.collaboration_mode
                || candidate.primary_account_id != previous.config.primary_account_id
                || candidate.follower_account_ids != previous.config.follower_account_ids
                || candidate.name_prefix != previous.config.name_prefix
                || candidate.password != previous.config.password
                || candidate.next_sequence != previous.config.next_sequence
                || candidate.sequence_width != previous.config.sequence_width
            {
                expected_generation.checked_add(1).ok_or("配置版本已耗尽")?
            } else {
                previous.config.chat_signal_epoch
            };
            let saved = self
                .controller
                .save(expected_generation, candidate, &shortcuts)
                .map_err(|error| error.to_string())?;
            crate::input_listener::replace_saved_capability_shortcuts(
                ROOM_AUTOMATION_MODULE_ID,
                [
                    saved.config.shortcut.as_str(),
                    saved.config.join_shortcut.as_str(),
                ],
            );
            *self.snapshot.write() = saved.clone();
            Ok::<_, String>(saved)
        })?;
        self.bridge.publish_config(&saved);

        let old_shortcut = if previous.config.runtime_enabled()
            && saved.config.runtime_enabled()
            && self.lifecycle.lock().started
        {
            match self.replace_shortcuts(&saved.config) {
                Ok(old) => old,
                Err(error) => {
                    self.lifecycle.lock().last_error = Some(CapabilityFailure::new(
                        "shortcut-reload-failed",
                        error.clone(),
                    ));
                    drop(operation);
                    let warning = self
                        .pause_after_committed_apply_failure(format!("快捷键重载失败：{error}"));
                    return Ok(RoomAutomationSaveOutcome {
                        snapshot: saved,
                        apply_warning: Some(warning),
                    });
                }
            }
        } else {
            None
        };
        drop(operation);
        join_shortcut(old_shortcut);
        let apply_warning = self
            .bridge
            .apply_requested(saved.config.runtime_enabled())
            .err()
            .map(|error| {
                self.pause_after_committed_apply_failure(format!("配置生命周期应用失败：{error}"))
            });
        Ok(RoomAutomationSaveOutcome {
            snapshot: saved,
            apply_warning,
        })
    }

    /// The sidecar has already committed when this is called, so every error
    /// becomes a warning. Stop locally as a fail-safe as well as clearing the
    /// requested intent; this prevents stale shortcuts or workers surviving if
    /// supervisor scheduling itself is the failing component.
    fn pause_after_committed_apply_failure(&self, initial: String) -> String {
        let mut details = vec![initial];
        self.lifecycle.lock().last_error = Some(CapabilityFailure::new(
            "config-apply-failed",
            details[0].clone(),
        ));
        if let Err(error) = self.bridge.apply_requested(false) {
            details.push(format!("请求暂停失败：{error}"));
        }
        if let Err(error) = <Self as CapabilityDriver>::stop(self) {
            details.push(format!("本地安全停止失败：{}", error.message));
        }
        format!("配置已保存，但模块已安全暂停：{}", details.join("；"))
    }

    /// Restore every configured participant before the hotkey foreground guard
    /// and before window-message validation. The designated foreground account
    /// is restored/focused last so it wins the activation race; other windows
    /// are only restored, never brought forward.
    fn restore_workflow_windows(&self, config: &RoomAutomationConfig, focus_account: &str) {
        let participants: BTreeSet<String> = config
            .follower_account_ids
            .iter()
            .chain(std::iter::once(&config.primary_account_id))
            .filter(|account_id| !account_id.trim().is_empty())
            .cloned()
            .collect();
        let focus_key = focus_account.trim().to_ascii_lowercase();
        for account_id in &participants {
            if !account_id.eq_ignore_ascii_case(&focus_key) {
                self.restore_participant_by_account(account_id, false);
            }
        }
        if !focus_key.is_empty() {
            if let Some(account_id) = participants
                .iter()
                .find(|account_id| account_id.eq_ignore_ascii_case(&focus_key))
            {
                self.restore_participant_by_account(account_id, true);
                return;
            }
        }
        if let Some(account_id) = participants.iter().next() {
            self.restore_participant_by_account(account_id, true);
        }
    }

    fn restore_participant_by_account(&self, account_id: &str, focus: bool) {
        let instance = match self.host.running_instance(account_id) {
            Ok(instance) => instance,
            Err(error) => {
                crate::logger::log_msg(
                    "WARN",
                    "RoomAutomation",
                    &format!("恢复窗口时跳过账号“{account_id}”：{error}"),
                );
                return;
            }
        };
        if !self.host.restore_participant(instance.pid, focus) {
            crate::logger::log_msg(
                "WARN",
                "RoomAutomation",
                &format!("账号“{account_id}”的窗口恢复失败或窗口已关闭"),
            );
        }
    }

    fn dispatch_shortcut(&self, action: &str) -> Result<Option<WorkflowStatus>, String> {
        if action == PRIMARY_ACTION || action == FOLLOWERS_ACTION {
            let config = self.get_config().config;
            let focus_account = if action == FOLLOWERS_ACTION {
                config
                    .follower_account_ids
                    .first()
                    .cloned()
                    .unwrap_or_default()
            } else {
                config.primary_account_id.clone()
            };
            self.restore_workflow_windows(&config, &focus_account);
        }
        if !self.host.foreground_is_game() {
            return Ok(None);
        }
        match action {
            PRIMARY_ACTION => self.start_primary().map(Some),
            FOLLOWERS_ACTION => self.start_followers().map(Some),
            _ => Ok(None),
        }
    }

    pub(crate) fn start_primary(&self) -> Result<WorkflowStatus, String> {
        self.start_room_workflow(false)
    }

    fn start_room_workflow(&self, join_only: bool) -> Result<WorkflowStatus, String> {
        let _operation = self.operation.lock();
        self.start_room_workflow_locked(join_only)
    }

    fn start_room_workflow_locked(&self, join_only: bool) -> Result<WorkflowStatus, String> {
        self.join_finished_workflow();
        self.require_started()?;
        let mut status_before = self.workflow.lock().snapshot();
        validate_primary_trigger(&status_before)?;
        self.join_previous_workflow(status_before.task_id)?;
        status_before = self.workflow.lock().snapshot();
        validate_primary_trigger(&status_before)?;

        if self.lifecycle.lock().leases.is_some() {
            return Err("检测到尚未释放的自动跟房账号租约，已拒绝启动".to_string());
        }
        let mut raw_config = self.workflow_config_snapshot()?;
        let independent_rooms = raw_config.collaboration_mode == CollaborationMode::UberDiablo;
        if independent_rooms && join_only {
            return Err("超级迪亚波罗模式请使用创建快捷键".into());
        }
        let shared_follower = raw_config.collaboration_mode == CollaborationMode::Follower;
        let join_only = join_only || shared_follower;
        if shared_follower {
            if raw_config.primary_account_id.is_empty() {
                return Err("拼房跟随需要先配置主号，主号同时负责聊天识别和加入房间".into());
            }
            let primary = raw_config.primary_account_id.clone();
            raw_config
                .follower_account_ids
                .retain(|id| !id.eq_ignore_ascii_case(&primary));
            raw_config.follower_account_ids.insert(0, primary);
        }
        raw_config.join_only = join_only;
        if join_only {
            raw_config.primary_account_id.clear();
        } else if raw_config.primary_account_id.is_empty() && !independent_rooms {
            return Err("创建房间前请选择主账号；直接跟房无需主账号".into());
        }
        if raw_config.join_only && raw_config.next_sequence == u32::MAX {
            return Err("房间序号已耗尽，请修改规则".into());
        }
        let shortcut_focus = if join_only {
            raw_config
                .follower_account_ids
                .first()
                .cloned()
                .unwrap_or_default()
        } else {
            raw_config.primary_account_id.clone()
        };
        self.restore_workflow_windows(&raw_config, &shortcut_focus);
        // Prepare all participating forms before submitting the primary.
        let ((config, primary, followers), primary_lease) = self.prepare_and_reserve_workflow(
            raw_config.clone(),
            !raw_config.join_only && !independent_rooms,
            raw_config.join_only,
        )?;
        if independent_rooms {
            independent_room_last_sequence(&config, config.next_sequence, followers.len())?;
        }
        let task = self
            .workflow
            .lock()
            .begin_primary(&config, Some(chrono::Local::now().to_rfc3339()))
            .map_err(|error| error.to_string())?;
        self.lifecycle.lock().leases = Some(primary_lease);
        self.lifecycle.lock().last_error = None;
        let status = self.workflow.lock().snapshot();
        self.bridge.publish_status(&status);

        let cancel = Arc::new(CancellationSignal::for_task(task.id));
        let manager = self.self_reference.clone();
        let task_id = task.id;
        let room = task.room.clone();
        let retrying = task.retrying;
        let worker_cancel = Arc::clone(&cancel);
        let handle = std::thread::Builder::new()
            .name("room-automation-primary".to_string())
            .spawn(move || {
                if let Some(manager) = manager.upgrade() {
                    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        manager.run_primary_worker(
                            task_id,
                            config,
                            primary,
                            followers,
                            room.name,
                            room.sequence,
                            retrying,
                            worker_cancel,
                        );
                    }));
                    if result.is_err() {
                        manager.handle_worker_panic(task_id, "主号建房 worker");
                    }
                }
            })
            .map_err(|error| {
                let message = format!("创建主号建房线程失败: {error}");
                self.fail_and_release(task_id, &message);
                message
            })?;
        self.lifecycle.lock().workflow = Some(WorkflowWorker {
            task_id,
            cancel,
            handle,
        });
        Ok(status)
    }

    pub(crate) fn start_followers(&self) -> Result<WorkflowStatus, String> {
        self.start_followers_for_chat(None)
    }

    pub(crate) fn start_followers_for_chat(
        &self,
        expected_chat_epoch: Option<u64>,
    ) -> Result<WorkflowStatus, String> {
        let _operation = self.operation.lock();
        if self.get_config().config.collaboration_mode == CollaborationMode::UberDiablo {
            return Err("超级迪亚波罗模式请使用创建快捷键".into());
        }
        if expected_chat_epoch
            .is_some_and(|epoch| epoch != self.get_config().config.chat_signal_epoch)
        {
            return Err("房间规则已更新，旧聊天跟房任务已取消".into());
        }
        if expected_chat_epoch.is_some()
            && self.get_config().config.collaboration_mode != CollaborationMode::Follower
        {
            return Err("当前不是拼房跟随模式，已取消聊天触发".into());
        }
        self.join_finished_workflow();
        self.require_started()?;
        let mut snapshot = self.workflow.lock().snapshot();
        if !snapshot.running
            && matches!(
                snapshot.phase,
                WorkflowPhase::Idle
                    | WorkflowPhase::Complete
                    | WorkflowPhase::Error
                    | WorkflowPhase::Cancelled
            )
            // A failed creator workflow still owns its pending-room recovery.
            // Do not silently turn a consumed join form into a fresh next room.
            && (matches!(snapshot.phase, WorkflowPhase::Idle | WorkflowPhase::Complete)
                || self.get_config().config.collaboration_mode == CollaborationMode::Follower
                || snapshot
                    .primary_account_id
                    .as_deref()
                    .is_none_or(str::is_empty))
        {
            return self.start_room_workflow_locked(true);
        }
        validate_follower_trigger(&snapshot)?;
        self.join_previous_workflow(snapshot.task_id)?;
        snapshot = self.workflow.lock().snapshot();
        validate_follower_trigger(&snapshot)?;

        let previously_completed = snapshot.completed_follower_account_ids.clone();
        let previously_undelivered = snapshot.undelivered_follower_account_ids.clone();
        if let Err(error) = self.validate_pending_forms(&snapshot) {
            if let Some(task_id) = snapshot.task_id {
                if snapshot.phase == WorkflowPhase::Waiting {
                    self.fail_and_release(task_id, &error);
                } else {
                    let status = self.reconcile_follower_recovery(task_id);
                    self.bridge.publish_status(&status);
                }
            }
            return Err(format!("{error}；请检查游戏界面并重新触发创建快捷键"));
        }
        let pending_password = self
            .workflow
            .lock()
            .pending_password()
            .map(str::to_owned)
            .ok_or_else(|| "尚无待跟进房间密码".to_string())?;
        let mut raw_config = self.workflow_config_snapshot()?;
        raw_config.password = pending_password;
        raw_config.follower_account_ids.retain(|account| {
            snapshot
                .follower_account_ids
                .iter()
                .any(|prepared| prepared.eq_ignore_ascii_case(account))
        });
        let focus_account = raw_config
            .follower_account_ids
            .first()
            .cloned()
            .unwrap_or_default();
        self.restore_workflow_windows(&raw_config, &focus_account);
        if self.lifecycle.lock().leases.is_some() {
            return Err("检测到尚未释放的自动跟房账号租约，已拒绝继续".to_string());
        }
        // 快捷键执行只解析当前窗口并取得实际参与账号的租约。Mod 兼容性
        // 在加工和配置阶段报告，不能阻断运行中的原生输入序列。
        let ((config, _primary, mut followers), acquired_leases) =
            self.prepare_and_reserve_workflow(raw_config, false, true)?;
        let (task_id, room) = match snapshot.phase {
            WorkflowPhase::Waiting => {
                let task_id = snapshot
                    .task_id
                    .ok_or_else(|| "等待任务缺少 ID".to_string())?;
                self.workflow
                    .lock()
                    .begin_selected_followers(task_id, config.follower_account_ids.clone())
                    .map_err(|error| error.to_string())?;
                let room = self
                    .workflow
                    .lock()
                    .pending_room()
                    .cloned()
                    .ok_or_else(|| "尚无待跟进房间".to_string())?;
                (task_id, room)
            }
            WorkflowPhase::Error | WorkflowPhase::Cancelled => {
                let task = self
                    .workflow
                    .lock()
                    .resume_followers(&config, Some(chrono::Local::now().to_rfc3339()))
                    .map_err(|error| error.to_string())?;
                (task.id, task.room)
            }
            _ => unreachable!("follower trigger was validated above"),
        };
        self.lifecycle.lock().leases = Some(acquired_leases);
        self.lifecycle.lock().last_error = None;

        // A follower-stage retry resumes the same pending room and skips
        // accounts already confirmed during the failed attempt.
        for account_id in &previously_completed {
            if config
                .follower_account_ids
                .iter()
                .any(|candidate| candidate.eq_ignore_ascii_case(account_id))
            {
                let delivered = !previously_undelivered
                    .iter()
                    .any(|undelivered| undelivered.eq_ignore_ascii_case(account_id));
                let completion = self
                    .workflow
                    .lock()
                    .record_follower_dispatch(task_id, account_id, delivered);
                match completion {
                    Ok(status) => self.bridge.publish_status(&status),
                    Err(error) => {
                        let message = error.to_string();
                        self.fail_and_release(task_id, &message);
                        return Err(message);
                    }
                }
            }
        }
        followers.retain(|(account_id, _)| {
            !previously_completed
                .iter()
                .any(|completed| completed.eq_ignore_ascii_case(account_id))
        });

        let status = self.workflow.lock().snapshot();
        if status.phase == WorkflowPhase::Complete {
            self.lifecycle.lock().leases = None;
            return Ok(status);
        }
        self.bridge.publish_status(&status);
        self.spawn_followers_worker(task_id, config, followers, room.name, room.sequence)?;
        Ok(status)
    }

    pub(crate) fn retry(&self) -> Result<WorkflowStatus, String> {
        match self.get_status().recovery_action {
            Some(WorkflowRecoveryAction::RetryPrimary) => self.start_primary(),
            Some(WorkflowRecoveryAction::ResumeFollowers) => self.start_followers(),
            None => Err("当前任务没有可重试的失败阶段".to_string()),
        }
    }

    pub(crate) fn cancel(&self) -> Result<WorkflowStatus, String> {
        let operation = self.operation.lock();
        let worker = {
            let mut lifecycle = self.lifecycle.lock();
            if let Some(worker) = lifecycle.workflow.as_ref() {
                worker.cancel.cancel();
            }
            lifecycle.workflow.take()
        };
        let current = self.workflow.lock().snapshot();
        let status = if let Some(task_id) = current.task_id {
            if matches!(
                current.phase,
                WorkflowPhase::Primary | WorkflowPhase::Waiting | WorkflowPhase::Followers
            ) {
                self.workflow
                    .lock()
                    .cancel(task_id)
                    .map_err(|error| error.to_string())?
            } else {
                current
            }
        } else {
            current
        };
        self.bridge.publish_status(&status);
        drop(operation);
        join_workflow(worker)?;
        self.lifecycle.lock().leases = None;
        let status = status.task_id.map_or(status.clone(), |task_id| {
            self.reconcile_follower_recovery(task_id)
        });
        self.bridge.publish_status(&status);
        Ok(status)
    }

    /// Optional cleanup hook. Core account deletion must never depend on it.
    pub(crate) fn remove_account_reference(&self, account_id: &str) -> Result<(), String> {
        let _config_apply = self.config_apply.lock();
        let operation = self.operation.lock();
        let snapshot = self
            .controller
            .remove_account(account_id)
            .map_err(|error| error.to_string())?;
        *self.snapshot.write() = snapshot.clone();
        self.bridge.publish_config(&snapshot);
        drop(operation);
        self.bridge
            .apply_requested(snapshot.config.runtime_enabled())
    }

    fn workflow_config_snapshot(&self) -> Result<RoomAutomationConfig, String> {
        let config = self.get_config().config;
        if !config.runtime_enabled() {
            return Err("自动跟房模块尚未启用".to_string());
        }
        Ok(config)
    }

    fn prepare_primary_workflow(
        &self,
        mut config: RoomAutomationConfig,
        require_game_foreground: bool,
    ) -> Result<PreparedPrimaryWorkflow, String> {
        self.host.canonicalize_and_validate_accounts(&mut config)?;
        let foreground_account = if config.join_only {
            config
                .follower_account_ids
                .first()
                .ok_or("请先选择跟随账号")?
        } else {
            &config.primary_account_id
        };
        let primary = self.host.running_instance(foreground_account)?;
        if require_game_foreground && !self.host.foreground_is_game() {
            return Err("请在任意 D2R 游戏窗口中使用创建快捷键".into());
        }
        Ok((config, primary))
    }

    fn prepare_workflow(
        &self,
        config: RoomAutomationConfig,
        require_game_foreground: bool,
        require_followers: bool,
    ) -> Result<PreparedWorkflow, String> {
        if config.collaboration_mode == CollaborationMode::UberDiablo {
            return self.prepare_independent_rooms(config);
        }
        let (config, primary) = self.prepare_primary_workflow(config, require_game_foreground)?;
        let mut config = config;
        let mut followers = Vec::with_capacity(config.follower_account_ids.len());
        let mut skipped = Vec::new();
        for account_id in &config.follower_account_ids {
            let prepared = self.host.running_instance(account_id);
            match prepared {
                Ok(instance) => followers.push((account_id.clone(), instance)),
                Err(error) => {
                    skipped.push(format!("{account_id}: {error}"));
                    crate::logger::log_msg(
                        "WARN",
                        "RoomAutomation",
                        &format!("跳过不可用的跟随账号“{account_id}”：{error}"),
                    );
                }
            }
        }
        if followers.is_empty() && require_followers {
            return Err(format!(
                "没有可加入房间的运行中跟随账号：{}",
                skipped.join("；")
            ));
        }
        // Preserve configured participants when only the primary is online so
        // the primary task remains valid. Joining still requires prepared forms.
        if !followers.is_empty() {
            config.follower_account_ids = followers
                .iter()
                .map(|(account_id, _)| account_id.clone())
                .collect();
        }
        Ok((config, primary, followers))
    }

    fn prepare_independent_rooms(
        &self,
        mut config: RoomAutomationConfig,
    ) -> Result<PreparedWorkflow, String> {
        let mut accounts = std::iter::once(config.primary_account_id.as_str())
            .chain(config.follower_account_ids.iter().map(String::as_str))
            .filter(|id| !id.is_empty())
            .filter_map(|id| match self.host.room_creation_instance(id) {
                Ok(instance) => Some((instance.account_id.clone(), instance)),
                Err(error) => {
                    crate::logger::log_msg(
                        "WARN",
                        "RoomAutomation",
                        &format!("跳过不可用的账号“{id}”：{error}"),
                    );
                    None
                }
            });
        let (account, primary) = accounts
            .next()
            .ok_or("超级迪亚波罗模式没有可用的游戏窗口")?;
        let followers: Vec<_> = accounts.collect();
        config.primary_account_id = account;
        config.follower_account_ids = followers
            .iter()
            .map(|(account, _)| account.clone())
            .collect();
        Ok((config, primary, followers))
    }

    fn acquire_participant_leases(
        &self,
        config: &RoomAutomationConfig,
    ) -> Result<AccountOperationLeases, String> {
        self.leases
            .try_acquire_many(
                std::iter::once(config.primary_account_id.as_str())
                    .chain(config.follower_account_ids.iter().map(String::as_str))
                    .filter(|id| !id.is_empty()),
            )
            .map_err(|error| error.to_string())
    }

    fn prepare_and_reserve_workflow(
        &self,
        config: RoomAutomationConfig,
        require_game_foreground: bool,
        require_followers: bool,
    ) -> Result<(PreparedWorkflow, AccountOperationLeases), String> {
        // 第一次解析筛掉当前没有可用窗口的跟随号，避免它们无意义地参与锁竞争；
        // 取得实际参与者租约后再解析一次，关闭窗口/账号状态变化的竞态。
        let (candidate_config, _, followers) =
            self.prepare_workflow(config, require_game_foreground, require_followers)?;
        let mut leased_config = candidate_config.clone();
        leased_config.follower_account_ids = followers
            .iter()
            .map(|(account_id, _)| account_id.clone())
            .collect();
        let leases = self.acquire_participant_leases(&leased_config)?;
        if followers.is_empty() && leased_config.collaboration_mode != CollaborationMode::UberDiablo
        {
            let (config, primary) =
                self.prepare_primary_workflow(candidate_config, require_game_foreground)?;
            return Ok(((config, primary, Vec::new()), leases));
        }
        // Only resolve participants whose leases were acquired, even if an
        // offline follower appeared between the two snapshots.
        let prepared =
            self.prepare_workflow(leased_config, require_game_foreground, require_followers)?;
        Ok((prepared, leases))
    }

    #[allow(clippy::too_many_arguments)]
    fn run_primary_worker(
        &self,
        task_id: WorkflowTaskId,
        config: RoomAutomationConfig,
        primary: RunningInstance,
        followers: Vec<(String, RunningInstance)>,
        room_name: String,
        sequence: u32,
        _retrying: bool,
        cancel: Arc<CancellationSignal>,
    ) {
        if config.collaboration_mode == CollaborationMode::UberDiablo {
            let result = (|| -> Result<(), String> {
                cancel.check_active()?;
                let last = independent_room_last_sequence(&config, sequence, followers.len())?;
                self.persist_used_sequence(task_id, last)?;
                let mut create_config = config.clone();
                create_config.follower_account_ids.clear();
                create_config.join_only = false;
                self.host.prepare_background_room(
                    &create_config,
                    primary.pid,
                    &[],
                    &room_name,
                    &cancel,
                )?;
                if followers.is_empty() {
                    let status = self
                        .workflow
                        .lock()
                        .complete_primary_only(task_id)
                        .map_err(|error| error.to_string())?;
                    self.bridge.publish_status(&status);
                    return Ok(());
                }
                self.workflow
                    .lock()
                    .primary_ready(task_id, WaitingMode::Automatic { delay_secs: 0.0 })
                    .map_err(|error| error.to_string())?;
                self.workflow
                    .lock()
                    .begin_selected_followers(
                        task_id,
                        followers.iter().map(|(id, _)| id.clone()).collect(),
                    )
                    .map_err(|error| error.to_string())?;
                for (index, (account, instance)) in followers.iter().enumerate() {
                    cancel.check_active()?;
                    create_config.primary_account_id = account.clone();
                    let name = config
                        .generate_room_name(sequence + index as u32 + 1)
                        .map_err(|error| error.to_string())?;
                    self.host
                        .prepare_background_room(&create_config, instance.pid, &[], &name, &cancel)
                        .map_err(|error| format!("{account} 创建 {name} 失败：{error}"))?;
                    let status = self
                        .workflow
                        .lock()
                        .record_follower_complete(task_id, account)
                        .map_err(|error| error.to_string())?;
                    self.bridge.publish_status(&status);
                }
                Ok(())
            })();
            if let Err(error) = result {
                self.fail_and_release(task_id, &error);
            } else {
                self.lifecycle.lock().leases = None;
            }
            return;
        }
        let room_password = config.password.clone();
        if cancel.check_active().is_err() {
            self.fail_and_release(task_id, "自动跟房流程已取消");
            return;
        }
        // Reserve/consume the room sequence durably before the first external
        // keyboard side effect. A failed reservation is therefore safe to
        // retry, while every attempted form submission consumes its name.
        if !config.join_only && self.persist_used_sequence(task_id, sequence).is_err() {
            return;
        }
        let pids = followers
            .iter()
            .map(|(_, instance)| instance.pid)
            .collect::<Vec<_>>();
        let result =
            self.host
                .prepare_background_room(&config, primary.pid, &pids, &room_name, &cancel);
        if let Err(error) = result {
            self.fail_and_release(task_id, &error);
            return;
        }
        if cancel.check_active().is_err() {
            self.fail_and_release(task_id, "自动跟房流程已取消");
            return;
        }

        let waiting_mode = if config.auto_followers_enabled {
            WaitingMode::Automatic {
                delay_secs: config.auto_followers_delay_secs,
            }
        } else {
            WaitingMode::Manual
        };
        let ready = self.workflow.lock().primary_ready(task_id, waiting_mode);
        let Ok(status) = ready else {
            self.lifecycle.lock().leases = None;
            return;
        };
        self.bridge.publish_status(&status);
        if config.join_only {
            let ready = self
                .workflow
                .lock()
                .begin_selected_followers(task_id, config.follower_account_ids.clone());
            match ready {
                Ok(status) => self.bridge.publish_status(&status),
                Err(error) => {
                    self.fail_and_release(task_id, &error.to_string());
                    return;
                }
            }
            self.run_followers(task_id, config, followers, room_name, cancel);
            let status = self.get_status();
            if status.phase == WorkflowPhase::Complete
                && status.undelivered_follower_account_ids.is_empty()
            {
                if let Err(error) = self.persist_used_sequence(task_id, sequence) {
                    if let Ok(status) = self.workflow.lock().completion_commit_failed(
                        task_id,
                        format!("{error}；入房指令已送达，请核对下一序号后再跟房"),
                    ) {
                        self.bridge.publish_status(&status);
                    }
                }
            }
            return;
        }
        // 主号阶段已经结束。无论是人工等待还是自动延时，都不跨等待状态
        // 持有账号租约；进入跟随阶段时会基于最新运行状态重新获取。
        self.lifecycle.lock().leases = None;
        if !config.auto_followers_enabled {
            return;
        }

        if cancel.wait(Duration::from_secs_f64(config.auto_followers_delay_secs)) {
            self.fail_and_release(task_id, "自动跟房流程已取消");
            return;
        }
        let mut raw_config = match self.workflow_config_snapshot() {
            Ok(config) => config,
            Err(error) => {
                self.fail_and_release(task_id, &error);
                return;
            }
        };
        raw_config.password = room_password;
        raw_config.follower_account_ids.retain(|account| {
            config
                .follower_account_ids
                .iter()
                .any(|prepared| prepared.eq_ignore_ascii_case(account))
        });
        let ((fresh_config, _primary, followers), leases) =
            match self.prepare_and_reserve_workflow(raw_config, false, true) {
                Ok(prepared) => prepared,
                Err(error) => {
                    self.fail_and_release(task_id, &error);
                    return;
                }
            };
        self.lifecycle.lock().leases = Some(leases);
        match self
            .workflow
            .lock()
            .begin_selected_followers(task_id, fresh_config.follower_account_ids.clone())
        {
            Ok(status) => self.bridge.publish_status(&status),
            Err(_) => {
                self.lifecycle.lock().leases = None;
                return;
            }
        }
        self.run_followers(task_id, fresh_config, followers, room_name, cancel);
    }

    fn spawn_followers_worker(
        &self,
        task_id: WorkflowTaskId,
        config: RoomAutomationConfig,
        followers: Vec<(String, RunningInstance)>,
        room_name: String,
        _sequence: u32,
    ) -> Result<(), String> {
        let cancel = Arc::new(CancellationSignal::for_task(task_id));
        let worker_cancel = Arc::clone(&cancel);
        let manager = self.self_reference.clone();
        let handle = std::thread::Builder::new()
            .name("room-automation-followers".to_string())
            .spawn(move || {
                if let Some(manager) = manager.upgrade() {
                    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        manager.run_followers(task_id, config, followers, room_name, worker_cancel);
                    }));
                    if result.is_err() {
                        manager.handle_worker_panic(task_id, "小号跟进 worker");
                    }
                }
            })
            .map_err(|error| {
                let message = format!("创建小号跟进线程失败: {error}");
                self.fail_and_release(task_id, &message);
                message
            })?;
        self.lifecycle.lock().workflow = Some(WorkflowWorker {
            task_id,
            cancel,
            handle,
        });
        Ok(())
    }

    fn run_followers(
        &self,
        task_id: WorkflowTaskId,
        config: RoomAutomationConfig,
        followers: Vec<(String, RunningInstance)>,
        room_name: String,
        cancel: Arc<CancellationSignal>,
    ) {
        if config.follower_join_mode == FollowerJoinMode::Interval {
            self.run_interval_followers(task_id, config, followers, room_name, cancel);
            return;
        }

        let host = Arc::clone(&self.host);
        let results = std::thread::scope(|scope| {
            let mut handles = Vec::with_capacity(followers.len());
            for (account_id, instance) in followers {
                let account_config = config.clone();
                let account_room = room_name.clone();
                let account_cancel = Arc::clone(&cancel);
                let account_host = Arc::clone(&host);
                let pid = instance.pid;
                handles.push((
                    account_id.clone(),
                    pid,
                    scope.spawn(move || {
                        account_host.run_follower(
                            &account_config,
                            &account_id,
                            instance.pid,
                            &account_room,
                            &account_cancel,
                        )
                    }),
                ));
            }
            handles
                .into_iter()
                .map(|(account_id, pid, handle)| {
                    let result = handle
                        .join()
                        .unwrap_or_else(|_| Err("小号输入线程异常退出".to_string()));
                    (account_id, pid, result)
                })
                .collect::<Vec<_>>()
        });

        let mut failures = Vec::new();
        for (account_id, pid, result) in results {
            match result {
                Ok(()) => {
                    if config.minimize_followers_after_join {
                        self.schedule_post_join_window_cleanup(
                            &account_id,
                            pid,
                            config.minimize_followers_delay_secs,
                            &cancel,
                        );
                    }
                    match self
                        .workflow
                        .lock()
                        .record_follower_complete(task_id, &account_id)
                    {
                        Ok(status) => self.bridge.publish_status(&status),
                        Err(WorkflowStateError::StaleTask { .. })
                        | Err(WorkflowStateError::InvalidTransition { .. }) => {}
                        Err(error) => failures.push(format!("{account_id}: {error}")),
                    }
                }
                Err(error) => failures.push(format!("{account_id}: {error}")),
            }
        }
        if failures.is_empty() {
            self.lifecycle.lock().leases = None;
        } else {
            self.fail_and_release(
                task_id,
                &format!("部分小号执行失败：{}", failures.join("；")),
            );
        }
    }

    fn run_interval_followers(
        &self,
        task_id: WorkflowTaskId,
        config: RoomAutomationConfig,
        followers: Vec<(String, RunningInstance)>,
        room_name: String,
        cancel: Arc<CancellationSignal>,
    ) {
        let host = Arc::clone(&self.host);
        let interval = Duration::from_secs_f64(config.follower_join_interval_secs);
        let dispatch_started_at = Instant::now();

        std::thread::scope(|scope| {
            let (result_sender, result_receiver) = std::sync::mpsc::channel();
            for (index, (account_id, instance)) in followers.into_iter().enumerate() {
                let account_config = config.clone();
                let account_room = room_name.clone();
                let account_cancel = Arc::clone(&cancel);
                let account_host = Arc::clone(&host);
                let account_result_sender = result_sender.clone();
                let dispatch_at = dispatch_started_at + interval.saturating_mul(index as u32);
                scope.spawn(move || {
                    let wait = dispatch_at.saturating_duration_since(Instant::now());
                    if account_cancel.wait(wait) {
                        return;
                    }
                    let pid = instance.pid;
                    let result = account_host.run_follower(
                        &account_config,
                        &account_id,
                        pid,
                        &account_room,
                        &account_cancel,
                    );
                    let _ = account_result_sender.send((account_id, pid, result));
                });
            }
            drop(result_sender);

            for (account_id, pid, result) in result_receiver {
                let delivered = result.is_ok();
                if delivered && config.minimize_followers_after_join {
                    self.schedule_post_join_window_cleanup(
                        &account_id,
                        pid,
                        config.minimize_followers_delay_secs,
                        &cancel,
                    );
                }
                if let Err(error) = &result {
                    crate::logger::log_msg(
                        "WARN",
                        "RoomAutomation",
                        &format!("跟随账号“{account_id}”的进房指令未送达，队列继续：{error}"),
                    );
                }
                match self
                    .workflow
                    .lock()
                    .record_follower_dispatch(task_id, &account_id, delivered)
                {
                    Ok(status) => self.bridge.publish_status(&status),
                    Err(WorkflowStateError::StaleTask { .. })
                    | Err(WorkflowStateError::InvalidTransition { .. }) => {}
                    Err(error) => crate::logger::log_msg(
                        "WARN",
                        "RoomAutomation",
                        &format!("记录跟随账号“{account_id}”的指令派发结果失败：{error}"),
                    ),
                }
            }
        });

        self.lifecycle.lock().leases = None;
    }

    fn persist_used_sequence(&self, task_id: WorkflowTaskId, sequence: u32) -> Result<(), String> {
        match self.controller.advance_sequence_at_least(sequence) {
            Ok(snapshot) => {
                *self.snapshot.write() = snapshot.clone();
                self.bridge.publish_config(&snapshot);
                Ok(())
            }
            Err(error) => {
                let message = format!("保存下一房间序号失败：{error}");
                self.fail_and_release(task_id, &message);
                Err(message)
            }
        }
    }

    fn validate_pending_forms(&self, status: &WorkflowStatus) -> Result<(), String> {
        let room = status.room_name.as_deref().ok_or("待跟随房间不存在")?;
        for account in &status.follower_account_ids {
            if status
                .completed_follower_account_ids
                .iter()
                .any(|completed| completed.eq_ignore_ascii_case(account))
            {
                continue;
            }
            self.host
                .validate_prepared_follower(account, room)
                .map_err(|error| format!("{account}: {error}"))?;
        }
        Ok(())
    }

    fn reconcile_follower_recovery(&self, task_id: WorkflowTaskId) -> WorkflowStatus {
        let snapshot = self.workflow.lock().snapshot();
        if snapshot.task_id == Some(task_id)
            && snapshot.recovery_action == Some(WorkflowRecoveryAction::ResumeFollowers)
        {
            if let Err(error) = self.validate_pending_forms(&snapshot) {
                let mut workflow = self.workflow.lock();
                let _ = workflow.require_fresh_preparation(task_id, &error);
                return workflow.snapshot();
            }
        }
        self.workflow.lock().snapshot()
    }

    fn fail_and_release(&self, task_id: WorkflowTaskId, error: &str) {
        crate::logger::log_msg(
            "WARN",
            "RoomAutomation",
            &format!("自动跟房任务 {task_id:?} 失败：{error}"),
        );
        let failed = self.workflow.lock().fail(task_id, error).is_ok();
        if failed {
            let status = self.reconcile_follower_recovery(task_id);
            self.bridge.publish_status(&status);
            self.lifecycle.lock().leases = None;
        }
    }

    fn handle_worker_panic(&self, task_id: WorkflowTaskId, worker: &str) {
        if self.workflow.lock().status().task_id != Some(task_id) {
            return;
        }
        let message = format!("{worker} 异常退出");
        self.lifecycle.lock().last_error =
            Some(CapabilityFailure::new("workflow-panicked", message.clone()));
        self.fail_and_release(task_id, &message);
    }

    fn workflow_is_reserved(&self) -> bool {
        let status = self.workflow.lock().snapshot();
        let lifecycle = self.lifecycle.lock();
        lifecycle.leases.is_some()
            || lifecycle
                .workflow
                .as_ref()
                .is_some_and(|worker| !worker.handle.is_finished())
            || matches!(
                status.phase,
                WorkflowPhase::Primary | WorkflowPhase::Waiting | WorkflowPhase::Followers
            )
    }

    fn require_started(&self) -> Result<(), String> {
        if self.lifecycle.lock().started {
            Ok(())
        } else {
            Err("自动跟房 capability 尚未运行".to_string())
        }
    }

    fn join_finished_workflow(&self) {
        let worker = {
            let mut lifecycle = self.lifecycle.lock();
            if lifecycle
                .workflow
                .as_ref()
                .is_some_and(|worker| worker.handle.is_finished())
            {
                lifecycle.workflow.take()
            } else {
                None
            }
        };
        if let Some(worker) = worker {
            let task_id = worker.task_id;
            if worker.handle.join().is_err() {
                self.handle_worker_panic(task_id, "自动跟房 worker");
            }
        }
    }

    /// A terminal/manual-waiting status can become visible just before its
    /// worker returns. Explicitly taking and joining that slot prevents the
    /// next task from overwriting the only JoinHandle and detaching the old
    /// worker.
    fn join_previous_workflow(
        &self,
        expected_task_id: Option<WorkflowTaskId>,
    ) -> Result<(), String> {
        let worker = {
            let mut lifecycle = self.lifecycle.lock();
            match lifecycle.workflow.as_ref() {
                Some(worker) if Some(worker.task_id) != expected_task_id => {
                    return Err("检测到不匹配的自动跟房 worker，已拒绝覆盖".to_string());
                }
                Some(_) => lifecycle.workflow.take(),
                None => None,
            }
        };
        let task_id = worker.as_ref().map(|worker| worker.task_id);
        if let Err(error) = join_workflow(worker) {
            if let Some(task_id) = task_id {
                self.handle_worker_panic(task_id, "自动跟房 worker");
            }
            return Err(error);
        }
        Ok(())
    }

    fn build_shortcuts(
        &self,
        config: &RoomAutomationConfig,
        replace: bool,
    ) -> Result<ShortcutWorker, String> {
        // Shortcut delivery must not share one bounded slot between the primary
        // and follower actions. Key-repeat suppression happens in the keyboard
        // hook; this unbounded channel preserves every distinct physical press.
        let (sender, receiver) = std::sync::mpsc::channel();
        let manager = self.self_reference.clone();
        let handle = std::thread::Builder::new()
            .name("room-automation-shortcuts".to_string())
            .spawn(move || shortcut_dispatch_loop(manager, receiver))
            .map_err(|error| format!("启动快捷键 dispatcher 失败: {error}"))?;
        let routes = [
            (config.shortcut.clone(), PRIMARY_ACTION),
            (config.join_shortcut.clone(), FOLLOWERS_ACTION),
        ];
        let registration = if replace {
            replace_unbounded_capability_shortcuts(ROOM_AUTOMATION_MODULE_ID, routes, sender)
        } else {
            register_unbounded_capability_shortcuts(ROOM_AUTOMATION_MODULE_ID, routes, sender)
        };
        match registration {
            Ok(registration) => Ok(ShortcutWorker {
                registration,
                handle,
            }),
            Err(error) => {
                let _ = handle.join();
                Err(error)
            }
        }
    }

    fn replace_shortcuts(
        &self,
        config: &RoomAutomationConfig,
    ) -> Result<Option<ShortcutWorker>, String> {
        let replacement = self.build_shortcuts(config, true)?;
        let mut lifecycle = self.lifecycle.lock();
        lifecycle.last_error = None;
        Ok(lifecycle.shortcut.replace(replacement))
    }
}

impl CapabilityDriver for RoomAutomationManager {
    fn start(&self) -> Result<(), CapabilityFailure> {
        let _operation = self.operation.lock();
        self.join_finished_workflow();
        if self.lifecycle.lock().started {
            return Ok(());
        }

        let current = self.get_config();
        let pruned = prune_missing_accounts(&self.controller, current, self.host.as_ref())?;
        if pruned != self.get_config() {
            *self.snapshot.write() = pruned.clone();
            self.bridge.publish_config(&pruned);
        }
        if !pruned.config.runtime_enabled() {
            return Err(CapabilityFailure::new(
                "config-disabled-after-prune",
                "自动跟房引用的账号已不存在，配置已安全停用",
            ));
        }
        let mut config = pruned.config.clone();
        self.host
            .canonicalize_and_validate_accounts(&mut config)
            .map_err(|error| CapabilityFailure::new("account-config-invalid", error))?;

        let shortcut = self
            .build_shortcuts(&config, false)
            .map_err(|error| CapabilityFailure::new("shortcut-registration-failed", error))?;
        let mut lifecycle = self.lifecycle.lock();
        lifecycle.started = true;
        lifecycle.shortcut = Some(shortcut);
        lifecycle.last_error = None;
        Ok(())
    }

    fn stop(&self) -> Result<(), CapabilityFailure> {
        let operation = self.operation.lock();
        let (shortcut, workflow) = {
            let mut lifecycle = self.lifecycle.lock();
            lifecycle.started = false;
            if let Some(worker) = lifecycle.workflow.as_ref() {
                worker.cancel.cancel();
            }
            (lifecycle.shortcut.take(), lifecycle.workflow.take())
        };
        let current = self.workflow.lock().snapshot();
        let status = current.task_id.and_then(|task_id| {
            if matches!(
                current.phase,
                WorkflowPhase::Primary | WorkflowPhase::Waiting | WorkflowPhase::Followers
            ) {
                self.workflow.lock().cancel(task_id).ok()
            } else {
                None
            }
        });
        if let Some(status) = status {
            self.bridge.publish_status(&status);
        }
        drop(operation);

        join_shortcut(shortcut);
        join_workflow(workflow)
            .map_err(|error| CapabilityFailure::new("workflow-stop-failed", error))?;
        self.lifecycle.lock().leases = None;
        if let Some(task_id) = current.task_id {
            let status = self.reconcile_follower_recovery(task_id);
            self.bridge.publish_status(&status);
        }
        Ok(())
    }

    fn health(&self) -> CapabilityHealth {
        let lifecycle = self.lifecycle.lock();
        if let Some(failure) = lifecycle.last_error.clone() {
            return CapabilityHealth::Degraded(failure);
        }
        if !lifecycle.started {
            return CapabilityHealth::Failed(CapabilityFailure::new(
                "runtime-stopped",
                "room automation runtime is stopped",
            ));
        }
        if lifecycle
            .shortcut
            .as_ref()
            .is_none_or(|shortcut| shortcut.handle.is_finished())
        {
            return CapabilityHealth::Failed(CapabilityFailure::new(
                "shortcut-dispatcher-stopped",
                "room automation shortcut dispatcher is stopped",
            ));
        }
        drop(lifecycle);
        CapabilityHealth::Healthy
    }

    fn account_removed(&self, account_id: &str) -> Result<(), CapabilityFailure> {
        self.remove_account_reference(account_id)
            .map_err(|error| CapabilityFailure::new("account-reference-cleanup-failed", error))
    }
}

fn validate_primary_trigger(status: &WorkflowStatus) -> Result<(), String> {
    if status.phase == WorkflowPhase::Waiting
        && matches!(status.waiting_mode, Some(WaitingMode::Automatic { .. }))
    {
        return Err("正在自动等待小号跟进；请先取消当前流程，不能人工重试建房".to_string());
    }
    if status.running {
        return Err("已有一轮自动跟房正在运行".to_string());
    }
    let allowed = matches!(
        status.phase,
        WorkflowPhase::Idle
            | WorkflowPhase::Complete
            | WorkflowPhase::Error
            | WorkflowPhase::Cancelled
    ) || (status.phase == WorkflowPhase::Waiting
        && status.waiting_mode == Some(WaitingMode::Manual));
    if allowed {
        Ok(())
    } else {
        Err(format!("当前状态 {:?} 不能启动主号建房", status.phase))
    }
}

fn validate_follower_trigger(status: &WorkflowStatus) -> Result<(), String> {
    if status.phase == WorkflowPhase::Waiting
        && matches!(status.waiting_mode, Some(WaitingMode::Automatic { .. }))
    {
        return Err("正在自动等待小号跟进；无需手动启动，若要接管请先取消当前流程".to_string());
    }
    if status.running {
        return Err("已有一轮自动跟房正在运行".to_string());
    }
    let allowed = (status.phase == WorkflowPhase::Waiting
        && status.waiting_mode == Some(WaitingMode::Manual))
        || (matches!(
            status.phase,
            WorkflowPhase::Error | WorkflowPhase::Cancelled
        ) && status.recovery_action == Some(WorkflowRecoveryAction::ResumeFollowers));
    if allowed {
        Ok(())
    } else {
        Err(format!("当前状态 {:?} 没有可跟进的房间", status.phase))
    }
}

fn shortcut_dispatch_loop(
    manager: Weak<RoomAutomationManager>,
    receiver: std::sync::mpsc::Receiver<&'static str>,
) {
    while let Ok(action) = receiver.recv() {
        let Some(manager) = manager.upgrade() else {
            break;
        };
        crate::logger::log_msg(
            "INFO",
            "RoomAutomation",
            &format!("快捷键 dispatcher 已接收动作：{action}"),
        );
        let result = manager.dispatch_shortcut(action);
        match result {
            Ok(Some(status)) => crate::logger::log_msg(
                "INFO",
                "RoomAutomation",
                &format!(
                    "快捷键动作已启动：{action}，task={:?}，phase={:?}",
                    status.task_id, status.phase
                ),
            ),
            Ok(None) => {}
            Err(error) => crate::logger::log_msg("WARN", "RoomAutomation", &error),
        }
    }
}

fn join_shortcut(worker: Option<ShortcutWorker>) {
    let Some(worker) = worker else {
        return;
    };
    let ShortcutWorker {
        registration,
        handle,
    } = worker;
    drop(registration);
    if handle.join().is_err() {
        crate::logger::log_msg(
            "WARN",
            "RoomAutomation",
            "快捷键 dispatcher 退出时发生 panic",
        );
    }
}

fn join_workflow(worker: Option<WorkflowWorker>) -> Result<(), String> {
    let Some(worker) = worker else {
        return Ok(());
    };
    worker.cancel.cancel();
    worker
        .handle
        .join()
        .map_err(|_| format!("自动跟房任务 {:?} 退出时发生 panic", worker.task_id))
}

fn config_failure(error: RoomAutomationConfigControllerError) -> CapabilityFailure {
    CapabilityFailure::new("module-config-invalid", error.to_string())
}

fn independent_room_last_sequence(
    config: &RoomAutomationConfig,
    first: u32,
    additional_accounts: usize,
) -> Result<u32, String> {
    let last = first
        .checked_add(additional_accounts as u32)
        .filter(|last| *last < u32::MAX)
        .ok_or("房间序号不足以分配运行中的账号")?;
    config
        .generate_room_name(last)
        .map_err(|error| error.to_string())?;
    Ok(last)
}

fn prune_missing_accounts(
    controller: &RoomAutomationConfigController,
    mut snapshot: RoomAutomationConfigSnapshot,
    host: &dyn RuntimeHost,
) -> Result<RoomAutomationConfigSnapshot, CapabilityFailure> {
    let existing = host
        .existing_account_ids()
        .map_err(|message| CapabilityFailure::new("account-catalog-unavailable", message))?
        .into_iter()
        .map(|account_id| account_id.to_ascii_lowercase())
        .collect::<BTreeSet<_>>();
    let mut referenced = Vec::new();
    if !snapshot.config.primary_account_id.is_empty() {
        referenced.push(snapshot.config.primary_account_id.clone());
    }
    referenced.extend(snapshot.config.follower_account_ids.clone());
    referenced.sort_by_key(|account_id| account_id.to_ascii_lowercase());
    referenced.dedup_by(|left, right| left.eq_ignore_ascii_case(right));
    for account_id in referenced {
        if !existing.contains(&account_id.to_ascii_lowercase()) {
            snapshot = controller
                .remove_account(&account_id)
                .map_err(config_failure)?;
        }
    }
    Ok(snapshot)
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::input_listener::register_capability_shortcuts;
    use std::sync::atomic::AtomicBool;
    use std::sync::mpsc::{Receiver, SyncSender};
    use std::time::Instant;

    static TEST_SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());

    struct TestDirectory(PathBuf);

    impl TestDirectory {
        fn new(label: &str) -> Self {
            let path = std::env::temp_dir().join(format!(
                "d2rhub_room_runtime_{label}_{}",
                uuid::Uuid::new_v4().simple()
            ));
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for TestDirectory {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    struct FakeHost {
        foreground_game: AtomicBool,
        offline_accounts: Mutex<BTreeSet<String>>,
        fail_primary: AtomicBool,
        panic_primary: AtomicBool,
        fail_follower_once: AtomicBool,
        consume_failed_form: AtomicBool,
        prepared_forms: Mutex<BTreeMap<String, String>>,
        primary_calls: Mutex<Vec<String>>,
        follower_calls: Mutex<Vec<(String, String)>>,
        preparation_gate: Mutex<Option<(SyncSender<()>, Receiver<()>)>>,
        submission_gate: Mutex<Option<(SyncSender<()>, Receiver<()>)>>,
    }

    impl FakeHost {
        fn new(fail_primary: bool) -> Self {
            Self {
                foreground_game: AtomicBool::new(true),
                offline_accounts: Mutex::new(BTreeSet::new()),
                fail_primary: AtomicBool::new(fail_primary),
                panic_primary: AtomicBool::new(false),
                fail_follower_once: AtomicBool::new(false),
                consume_failed_form: AtomicBool::new(false),
                prepared_forms: Mutex::new(BTreeMap::new()),
                primary_calls: Mutex::new(Vec::new()),
                follower_calls: Mutex::new(Vec::new()),
                preparation_gate: Mutex::new(None),
                submission_gate: Mutex::new(None),
            }
        }

        fn instance(account_id: &str) -> RunningInstance {
            let pid = if account_id.eq_ignore_ascii_case("main") {
                101
            } else {
                202
            };
            RunningInstance {
                account_id: account_id.to_string(),
                pid,
                launch: None,
            }
        }
    }

    impl RuntimeHost for FakeHost {
        fn validate_prepared_follower(
            &self,
            account_id: &str,
            room_name: &str,
        ) -> Result<(), String> {
            if self
                .prepared_forms
                .lock()
                .get(account_id)
                .map(String::as_str)
                == Some(room_name)
            {
                Ok(())
            } else {
                Err("missing or stale prepared form".to_string())
            }
        }

        fn account_shortcuts(&self) -> Result<Vec<String>, String> {
            Ok(Vec::new())
        }

        fn existing_account_ids(&self) -> Result<Vec<String>, String> {
            Ok(vec![
                "main".to_string(),
                "follower".to_string(),
                "follower-a".to_string(),
                "follower-b".to_string(),
            ])
        }

        fn canonicalize_and_validate_accounts(
            &self,
            config: &mut RoomAutomationConfig,
        ) -> Result<(), String> {
            config
                .validate(std::iter::empty::<&str>())
                .map_err(|error| error.to_string())
        }

        fn running_instance(&self, account_id: &str) -> Result<RunningInstance, String> {
            if self.offline_accounts.lock().contains(account_id) {
                return Err("没有可用的游戏窗口".into());
            }
            Ok(Self::instance(account_id))
        }

        fn foreground_is_game(&self) -> bool {
            self.foreground_game.load(Ordering::Acquire)
        }

        fn prepare_background_room(
            &self,
            config: &RoomAutomationConfig,
            _primary_pid: u32,
            _follower_pids: &[u32],
            room_name: &str,
            cancel: &CancellationSignal,
        ) -> Result<(), String> {
            cancel.check_active()?;
            if let Some((started, release)) = self.preparation_gate.lock().take() {
                let _ = started.send(());
                let _ = release.recv();
            }
            self.primary_calls.lock().push(room_name.to_string());
            assert!(
                !self.panic_primary.load(Ordering::Acquire),
                "injected primary panic"
            );
            if self.fail_primary.load(Ordering::Acquire) {
                Err("injected primary failure".to_string())
            } else {
                for account in &config.follower_account_ids {
                    self.prepared_forms
                        .lock()
                        .insert(account.clone(), room_name.to_string());
                }
                Ok(())
            }
        }

        fn run_follower(
            &self,
            _config: &RoomAutomationConfig,
            account_id: &str,
            _pid: u32,
            room_name: &str,
            cancel: &CancellationSignal,
        ) -> Result<(), String> {
            cancel.check_active()?;
            self.validate_prepared_follower(account_id, room_name)?;
            self.follower_calls
                .lock()
                .push((account_id.to_string(), room_name.to_string()));
            if account_id != "follower-a" && self.fail_follower_once.swap(false, Ordering::AcqRel) {
                if self.consume_failed_form.load(Ordering::Acquire) {
                    self.prepared_forms.lock().remove(account_id);
                }
                Err("injected follower failure".to_string())
            } else {
                self.prepared_forms.lock().remove(account_id);
                if let Some((started, release)) = self.submission_gate.lock().take() {
                    let _ = started.send(());
                    let _ = release.recv();
                    cancel.check_active()?;
                }
                Ok(())
            }
        }
    }

    #[derive(Default)]
    struct FakeBridge {
        requested: AtomicBool,
        fail_apply: AtomicBool,
        statuses: Mutex<Vec<WorkflowStatus>>,
    }

    impl RuntimeBridge for FakeBridge {
        fn publish_status(&self, status: &WorkflowStatus) {
            self.statuses.lock().push(status.clone());
        }

        fn publish_config(&self, _snapshot: &RoomAutomationConfigSnapshot) {}

        fn apply_requested(&self, enabled: bool) -> Result<(), String> {
            if self.fail_apply.load(Ordering::Acquire) {
                return Err("injected lifecycle apply failure".to_string());
            }
            self.requested.store(enabled, Ordering::Release);
            Ok(())
        }
    }

    struct BlockingApplyBridge {
        requested: AtomicBool,
        calls: Mutex<Vec<bool>>,
        first_started: Mutex<Option<SyncSender<()>>>,
        release_first: Mutex<Option<Receiver<()>>>,
    }

    impl RuntimeBridge for BlockingApplyBridge {
        fn publish_status(&self, _status: &WorkflowStatus) {}

        fn publish_config(&self, _snapshot: &RoomAutomationConfigSnapshot) {}

        fn apply_requested(&self, enabled: bool) -> Result<(), String> {
            let is_first = {
                let mut calls = self.calls.lock();
                calls.push(enabled);
                calls.len() == 1
            };
            if is_first {
                if let Some(started) = self.first_started.lock().take() {
                    let _ = started.send(());
                }
                if let Some(release) = self.release_first.lock().take() {
                    let _ = release.recv();
                }
            }
            self.requested.store(enabled, Ordering::Release);
            Ok(())
        }
    }

    struct BlockingWaitingBridge {
        waiting_started: Mutex<Option<SyncSender<()>>>,
        release_waiting: Mutex<Option<Receiver<()>>>,
    }

    impl RuntimeBridge for BlockingWaitingBridge {
        fn publish_status(&self, status: &WorkflowStatus) {
            if status.phase != WorkflowPhase::Waiting {
                return;
            }
            if let Some(started) = self.waiting_started.lock().take() {
                let _ = started.send(());
            }
            if let Some(release) = self.release_waiting.lock().take() {
                let _ = release.recv();
            }
        }

        fn publish_config(&self, _snapshot: &RoomAutomationConfigSnapshot) {}

        fn apply_requested(&self, _enabled: bool) -> Result<(), String> {
            Ok(())
        }
    }

    fn manager(
        label: &str,
        auto_followers: bool,
        fail_primary: bool,
    ) -> (
        TestDirectory,
        Arc<RoomAutomationManager>,
        AccountLeaseManager,
        Arc<FakeHost>,
    ) {
        let root = TestDirectory::new(label);
        let controller = RoomAutomationConfigController::new(&root.0).unwrap();
        let initial = controller.load_or_initialize(None, &[]).unwrap();
        let config = RoomAutomationConfig {
            enabled: true,
            primary_account_id: "main".to_string(),
            follower_account_ids: vec!["follower".to_string()],
            auto_followers_enabled: auto_followers,
            auto_followers_delay_secs: 2.0,
            shortcut: "Ctrl+Alt+F21".to_string(),
            join_shortcut: "Ctrl+Alt+F22".to_string(),
            ..RoomAutomationConfig::default()
        };
        let snapshot = controller.save(initial.generation, config, &[]).unwrap();
        let leases = AccountLeaseManager::default();
        let host = Arc::new(FakeHost::new(fail_primary));
        let manager = RoomAutomationManager::new(
            controller,
            snapshot,
            leases.clone(),
            host.clone(),
            Arc::new(FakeBridge::default()),
        );
        (root, manager, leases, host)
    }

    fn wait_for_phase(manager: &RoomAutomationManager, phase: WorkflowPhase) {
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            if manager.get_status().phase == phase {
                return;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        panic!(
            "timed out waiting for {phase:?}: {:?}",
            manager.get_status()
        );
    }

    #[test]
    fn uber_diablo_creates_separate_rooms_and_reserves_sequence_range() {
        let _serial = TEST_SERIAL.lock().unwrap();
        let (_root, manager, _leases, host) = manager("uber_diablo", false, false);
        let original = manager.get_config();
        let mut config = original.config.clone();
        config.collaboration_mode = CollaborationMode::UberDiablo;
        config.name_prefix = "qwe".into();
        config.next_sequence = 1;
        config.sequence_width = 3;
        config.password = "1".into();
        config.follower_account_ids.push("follower-b".into());
        manager.save_config(original.generation, config).unwrap();
        manager.start().unwrap();
        assert!(manager.start_followers().is_err());
        manager.start_primary().unwrap();
        wait_for_phase(&manager, WorkflowPhase::Complete);
        manager
            .join_previous_workflow(manager.get_status().task_id)
            .unwrap();
        assert_eq!(
            *host.primary_calls.lock(),
            vec!["qwe001", "qwe002", "qwe003"]
        );
        assert!(host.follower_calls.lock().is_empty());
        assert_eq!(manager.get_config().config.next_sequence, 4);
        assert_eq!(manager.get_config().config.password, "1");
    }

    #[test]
    fn uber_diablo_creates_for_only_available_window_without_changing_configured_roles() {
        let _serial = TEST_SERIAL.lock().unwrap();
        let (_root, manager, leases, host) = manager("uber_diablo_offline", false, false);
        let original = manager.get_config();
        let mut config = original.config.clone();
        config.collaboration_mode = CollaborationMode::UberDiablo;
        config.follower_account_ids.push("follower-b".into());
        config.next_sequence = u32::MAX - 1;
        config.sequence_width = 1;
        config.name_prefix = "r".into();
        manager.save_config(original.generation, config).unwrap();
        manager.start().unwrap();
        host.offline_accounts
            .lock()
            .extend(["main".into(), "follower".into()]);
        host.foreground_game.store(false, Ordering::Release);
        let _offline_lease = leases.try_acquire("main").unwrap();

        let started = manager.start_primary().unwrap();
        assert_eq!(started.primary_account_id.as_deref(), Some("follower-b"));
        assert!(started.follower_account_ids.is_empty());
        wait_for_phase(&manager, WorkflowPhase::Complete);
        manager.join_previous_workflow(started.task_id).unwrap();
        assert_eq!(*host.primary_calls.lock(), [format!("r{}", u32::MAX - 1)]);
        let saved = manager.get_config().config;
        assert_eq!(saved.primary_account_id, "main");
        assert_eq!(saved.follower_account_ids, ["follower", "follower-b"]);
        assert_eq!(saved.next_sequence, u32::MAX);
        host.offline_accounts.lock().insert("follower-b".into());
        assert!(manager
            .start_primary()
            .unwrap_err()
            .contains("没有可用的游戏窗口"));
        assert_eq!(manager.get_config().config.next_sequence, u32::MAX);
    }

    #[test]
    fn uber_diablo_failed_creation_consumes_reserved_names() {
        let _serial = TEST_SERIAL.lock().unwrap();
        let (_root, manager, _leases, _host) = manager("uber_diablo_failure", false, true);
        let original = manager.get_config();
        let mut config = original.config.clone();
        config.collaboration_mode = CollaborationMode::UberDiablo;
        config.next_sequence = 1;
        manager.save_config(original.generation, config).unwrap();
        manager.start().unwrap();
        manager.start_primary().unwrap();
        wait_for_phase(&manager, WorkflowPhase::Error);
        manager
            .join_previous_workflow(manager.get_status().task_id)
            .unwrap();
        assert_eq!(manager.get_config().config.next_sequence, 3);
    }

    #[test]
    fn collaboration_follower_joins_primary_and_followers_and_rejects_stale_mode_signals() {
        let _serial = TEST_SERIAL.lock().unwrap();
        let (_root, manager, _leases, host) = manager("collaboration_modes", false, false);
        let original = manager.get_config();
        let mut config = original.config.clone();
        config.collaboration_mode = CollaborationMode::Follower;
        let saved = manager
            .save_config(original.generation, config)
            .unwrap()
            .snapshot;
        assert!(saved.config.chat_signal_epoch > original.config.chat_signal_epoch);
        manager.start().unwrap();
        // The create shortcut in follower mode must become a local group join.
        manager.start_primary().unwrap();
        wait_for_phase(&manager, WorkflowPhase::Complete);
        manager
            .join_previous_workflow(manager.get_status().task_id)
            .unwrap();
        assert_eq!(manager.get_status().primary_account_id.as_deref(), Some(""));
        let calls = host.follower_calls.lock().clone();
        assert!(calls.iter().any(|(id, _)| id == "main"));
        assert!(calls.iter().any(|(id, _)| id == "follower"));
        assert_eq!(manager.get_config().config.primary_account_id, "main");
        assert_eq!(
            manager.get_config().config.follower_account_ids,
            ["follower"]
        );
        let before = manager.get_config();
        let mut config = before.config.clone();
        config.collaboration_mode = CollaborationMode::Host;
        let host_mode = manager
            .save_config(before.generation, config)
            .unwrap()
            .snapshot;
        assert!(manager
            .start_followers_for_chat(Some(before.config.chat_signal_epoch))
            .is_err());
        assert!(manager
            .start_followers_for_chat(Some(host_mode.config.chat_signal_epoch))
            .is_err());
        manager.start_primary().unwrap();
        wait_for_phase(&manager, WorkflowPhase::Waiting);
        // Changing identity cancels an old prepared creator task before joining.
        let mut config = host_mode.config;
        config.collaboration_mode = CollaborationMode::Follower;
        let latest = manager.get_config();
        config.next_sequence = latest.config.next_sequence;
        let follower = manager
            .save_config(latest.generation, config)
            .unwrap()
            .snapshot;
        manager
            .start_followers_for_chat(Some(follower.config.chat_signal_epoch))
            .unwrap();
        wait_for_phase(&manager, WorkflowPhase::Complete);
        manager.stop().unwrap();
    }

    #[test]
    fn shortcuts_ignore_other_apps_and_accept_game_windows_without_primary_focus() {
        let (_root, manager, _leases, host) = manager("game-shortcut-scope", false, false);
        host.foreground_game.store(false, Ordering::Release);
        assert!(manager.dispatch_shortcut(PRIMARY_ACTION).unwrap().is_none());
        assert!(manager
            .dispatch_shortcut(FOLLOWERS_ACTION)
            .unwrap()
            .is_none());
        assert!(host.primary_calls.lock().is_empty());
        host.foreground_game.store(true, Ordering::Release);
        // The trigger may be a follower or an unmanaged D2R instance. Target
        // selection depends only on the recipe, never the foreground PID.
        let config = manager.get_config().config;
        let (_, primary) = manager.prepare_primary_workflow(config, true).unwrap();
        assert_eq!(primary.pid, 101);
        assert_eq!(primary.account_id, "main");
    }

    #[test]
    fn join_only_prepares_all_followers_without_foreground_or_reordering() {
        let (_root, manager, _leases, _host) = manager("background_follower", false, false);
        let mut config = manager.get_config().config;
        config.join_only = true;
        config.primary_account_id.clear();
        // First follower=202; foreground=101. Neither eligibility nor order
        // should depend on which application currently receives keyboard input.
        config.follower_account_ids = vec!["follower".into(), "main".into()];
        let (prepared, primary, followers) = manager.prepare_workflow(config, true, true).unwrap();
        assert_eq!(primary.pid, 202);
        assert_eq!(prepared.follower_account_ids, ["follower", "main"]);
        assert_eq!(followers[0].1.pid, 202);
        assert_eq!(followers[1].1.pid, 101);
        let mut unrelated = prepared;
        unrelated.follower_account_ids = vec!["follower".into()];
        assert!(manager.prepare_primary_workflow(unrelated, true).is_ok());
    }

    #[test]
    fn join_only_joins_without_a_creator_and_advances_only_after_delivery() {
        let _serial = TEST_SERIAL.lock().unwrap();
        let (_root, manager, _leases, host) = manager("join_only", false, false);
        let snapshot = manager.get_config();
        let mut config = snapshot.config;
        config.auto_followers_enabled = true;
        config.primary_account_id.clear();
        config.follower_account_ids = vec!["follower".into()];
        manager.save_config(snapshot.generation, config).unwrap();
        manager.start().unwrap();
        assert!(manager.start_primary().is_err());
        host.fail_follower_once.store(true, Ordering::Release);
        manager.start_followers().unwrap();
        wait_for_phase(&manager, WorkflowPhase::Error);
        manager.join_finished_workflow();
        assert_eq!(manager.get_config().config.next_sequence, 1);
        manager.start_followers().unwrap();
        wait_for_phase(&manager, WorkflowPhase::Complete);
        manager
            .join_previous_workflow(manager.get_status().task_id)
            .unwrap();
        assert_eq!(manager.get_config().config.next_sequence, 2);
        assert!(manager.get_config().config.auto_followers_enabled);
        assert!(!manager.get_config().config.join_only);
        assert_eq!(host.follower_calls.lock().len(), 2);
        manager.start_followers().unwrap();
        wait_for_phase(&manager, WorkflowPhase::Complete);
        manager
            .join_previous_workflow(manager.get_status().task_id)
            .unwrap();
        assert_eq!(manager.get_config().config.next_sequence, 3);
        let module_dir = _root.0.join("modules").join(ROOM_AUTOMATION_MODULE_ID);
        std::fs::write(module_dir.join("config.json"), "{broken-primary").unwrap();
        std::fs::write(module_dir.join("config.json.bak"), "{broken-backup").unwrap();
        manager.start_followers().unwrap();
        wait_for_phase(&manager, WorkflowPhase::Error);
        manager
            .join_previous_workflow(manager.get_status().task_id)
            .unwrap();
        assert_eq!(manager.get_status().phase, WorkflowPhase::Error);
        assert!(manager
            .get_status()
            .last_error
            .unwrap()
            .contains("入房指令已送达"));
        assert_eq!(manager.get_config().config.next_sequence, 3);
        manager.stop().unwrap();
    }

    #[test]
    fn direct_follow_preserves_configured_creator_and_automatic_mode() {
        let _serial = TEST_SERIAL.lock().unwrap();
        let (_root, manager, _leases, _host) = manager("direct_follow_auto", true, false);
        let snapshot = manager.get_config();
        let mut config = snapshot.config;
        config.primary_account_id = "follower".into();
        config.follower_account_ids = vec!["main".into()];
        manager.save_config(snapshot.generation, config).unwrap();
        manager.start().unwrap();
        manager.start_followers().unwrap();
        wait_for_phase(&manager, WorkflowPhase::Complete);
        manager
            .join_previous_workflow(manager.get_status().task_id)
            .unwrap();
        let saved = manager.get_config().config;
        assert_eq!(saved.primary_account_id, "follower");
        assert!(saved.auto_followers_enabled);
        assert_eq!(saved.next_sequence, 2);
        assert_eq!(manager.get_status().primary_account_id.as_deref(), Some(""));
        manager.stop().unwrap();
    }

    #[test]
    fn dormant_room_module_cleanup_does_not_initialize_a_manager() {
        let deferred = RoomAutomationCommandState::default();
        assert!(!deferred.is_initialized());
        assert!(deferred.manager().is_err());
        deferred.stop().unwrap();
        deferred.account_removed("unused-account").unwrap();
        assert!(!deferred.is_initialized());
    }

    #[test]
    fn deferred_room_initialization_is_shared_and_preserves_settings_across_stop() {
        let _serial = TEST_SERIAL.lock().unwrap();
        let (_root, manager, leases, _host) = manager("deferred", false, false);
        let deferred = RoomAutomationCommandState::default();
        let calls = std::sync::atomic::AtomicUsize::new(0);
        std::thread::scope(|scope| {
            for _ in 0..4 {
                let deferred = deferred.clone();
                let manager = manager.clone();
                let calls = &calls;
                scope.spawn(move || {
                    let initialized = deferred
                        .initialize_with(|| {
                            calls.fetch_add(1, Ordering::SeqCst);
                            Ok(manager.clone())
                        })
                        .unwrap();
                    assert!(Arc::ptr_eq(&initialized, &manager));
                });
            }
        });
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        let snapshot = manager.get_config();
        let mut next = snapshot.config.clone();
        next.name_prefix = "saved-".to_string();
        manager.save_config(snapshot.generation, next).unwrap();
        deferred.start().unwrap();
        assert!(manager.lifecycle.lock().started);
        deferred.clone().stop().unwrap();
        assert!(!manager.lifecycle.lock().started);
        assert!(manager.lifecycle.lock().shortcut.is_none());
        assert!(leases.is_empty());
        assert_eq!(
            deferred.manager().unwrap().get_config().config.name_prefix,
            "saved-"
        );
        assert!(deferred
            .initialize_with(|| panic!("must not recreate an initialized manager"))
            .is_ok());
        deferred.start().unwrap();
        deferred.stop().unwrap();
    }

    #[test]
    fn deferred_room_initialization_failure_remains_visible_without_retrying_io() {
        let deferred = RoomAutomationCommandState::default();
        let failure = CapabilityFailure::new("config-unavailable", "unreadable configuration");
        assert!(deferred.initialize_with(|| Err(failure.clone())).is_err());
        assert!(deferred
            .initialize_with(|| panic!("must preserve the original failure"))
            .is_err());
        assert_eq!(deferred.start().unwrap_err(), failure);
        assert_eq!(
            deferred.manager().err().as_deref(),
            Some("unreadable configuration")
        );
        deferred.stop().unwrap();
        deferred.clear_initialization_failure();
        assert!(!deferred.is_initialized());
        assert!(deferred
            .initialize_with(|| Err(CapabilityFailure::new("still-invalid", "second attempt")))
            .is_err());
        assert_eq!(deferred.manager().err().as_deref(), Some("second attempt"));
    }

    #[test]
    fn manual_waiting_releases_leases_until_followers_start_and_stop_owns_shortcuts() {
        let _serial = TEST_SERIAL.lock().unwrap();
        let (root, manager, leases, _host) = manager("manual", false, false);
        manager.start().unwrap();

        let (conflict_sender, _receiver) = std::sync::mpsc::sync_channel(1);
        assert!(register_capability_shortcuts(
            "conflicting-test",
            [("ctrl+alt+f21".to_string(), "conflict")],
            conflict_sender,
        )
        .is_err());

        manager.start_primary().unwrap();
        wait_for_phase(&manager, WorkflowPhase::Waiting);
        assert!(leases.is_empty());
        assert_eq!(manager.get_config().config.next_sequence, 2);
        let reloaded = RoomAutomationConfigController::new(&root.0)
            .unwrap()
            .load_or_initialize(None, &[])
            .unwrap();
        assert_eq!(reloaded.config.next_sequence, 2);
        manager.cancel().unwrap();
        assert!(leases.is_empty());
        manager.stop().unwrap();

        let (sender, _receiver) = std::sync::mpsc::sync_channel(1);
        let registration = register_capability_shortcuts(
            "after-stop-test",
            [("ctrl+alt+f21".to_string(), "available")],
            sender,
        )
        .unwrap();
        drop(registration);
    }

    #[test]
    fn primary_failure_releases_every_account_lease() {
        let _serial = TEST_SERIAL.lock().unwrap();
        let (_root, manager, leases, host) = manager("failure", false, true);
        manager.start().unwrap();
        manager.start_primary().unwrap();
        wait_for_phase(&manager, WorkflowPhase::Error);
        assert!(leases.is_empty());
        assert_eq!(manager.get_config().config.next_sequence, 2);

        host.fail_primary.store(false, Ordering::Release);
        manager.retry().unwrap();
        wait_for_phase(&manager, WorkflowPhase::Waiting);
        assert_eq!(
            host.primary_calls
                .lock()
                .iter()
                .map(String::as_str)
                .collect::<Vec<_>>(),
            ["run-001", "run-002"]
        );
        manager.cancel().unwrap();
        manager.stop().unwrap();
    }

    #[test]
    fn participant_leases_are_held_during_background_room_preparation() {
        let _serial = TEST_SERIAL.lock().unwrap();
        let (_root, manager, leases, host) = manager("leased_preflight", false, false);
        manager.start().unwrap();
        let (preparation_started_tx, preparation_started_rx) = std::sync::mpsc::sync_channel(1);
        let (release_preparation_tx, release_preparation_rx) = std::sync::mpsc::sync_channel(1);
        *host.preparation_gate.lock() = Some((preparation_started_tx, release_preparation_rx));
        let start_manager = manager.clone();
        let start = std::thread::spawn(move || start_manager.start_primary());
        preparation_started_rx
            .recv_timeout(Duration::from_secs(1))
            .unwrap();

        assert!(leases.try_acquire("main").is_err());
        assert!(leases.try_acquire("FOLLOWER").is_err());

        release_preparation_tx.send(()).unwrap();
        start.join().unwrap().unwrap();
        wait_for_phase(&manager, WorkflowPhase::Waiting);
        manager.cancel().unwrap();
        manager.stop().unwrap();
    }

    #[test]
    fn worker_panic_immediately_fails_health_and_releases_leases() {
        let _serial = TEST_SERIAL.lock().unwrap();
        let (_root, manager, leases, host) = manager("worker_panic", false, false);
        manager.start().unwrap();
        host.panic_primary.store(true, Ordering::Release);
        manager.start_primary().unwrap();
        wait_for_phase(&manager, WorkflowPhase::Error);

        assert!(leases.is_empty());
        assert!(matches!(
            manager.health(),
            CapabilityHealth::Degraded(CapabilityFailure { reason_code, .. })
                if reason_code == "workflow-panicked"
        ));
        manager.stop().unwrap();
    }

    #[test]
    fn sequence_persistence_failure_fails_task_before_follower_delivery() {
        let _serial = TEST_SERIAL.lock().unwrap();
        let (root, manager, leases, host) = manager("sequence_failure", false, false);
        manager.start().unwrap();
        let module_dir = root.0.join("modules").join(ROOM_AUTOMATION_MODULE_ID);
        std::fs::write(module_dir.join("config.json"), "{broken-primary").unwrap();
        std::fs::write(module_dir.join("config.json.bak"), "{broken-backup").unwrap();
        manager.start_primary().unwrap();
        wait_for_phase(&manager, WorkflowPhase::Error);

        assert!(manager
            .get_status()
            .last_error
            .as_deref()
            .is_some_and(|error| error.contains("保存下一房间序号失败")));
        assert_eq!(manager.get_status().phase, WorkflowPhase::Error);
        assert!(host.primary_calls.lock().is_empty());
        assert!(leases.is_empty());
        manager.stop().unwrap();
    }

    #[test]
    fn chat_reset_commits_only_with_explicit_rule_edits_or_paste() {
        let _serial = TEST_SERIAL.lock().unwrap();
        let root = TestDirectory::new("chat_reset_save");
        let controller = RoomAutomationConfigController::new(&root.0).unwrap();
        let initial = controller.load_or_initialize(None, &[]).unwrap();
        let manager = RoomAutomationManager::new(
            controller.clone(),
            initial.clone(),
            AccountLeaseManager::default(),
            Arc::new(FakeHost::new(false)),
            Arc::new(FakeBridge::default()),
        );
        let mut current = initial;
        let mut candidate = current.config.clone();
        candidate.auto_followers_delay_secs = 6.0;
        candidate.chat_signal_epoch = 999;
        current = manager
            .save_config(current.generation, candidate)
            .unwrap()
            .snapshot;
        assert_eq!(current.config.chat_signal_epoch, 0);
        for field in 0..4 {
            let mut candidate = current.config.clone();
            match field {
                0 => candidate.name_prefix = "new-".into(),
                1 => candidate.password = "newpw".into(),
                2 => candidate.next_sequence = 2,
                _ => candidate.sequence_width = 4,
            }
            let old_epoch = current.config.chat_signal_epoch;
            current = manager
                .save_config(current.generation, candidate)
                .unwrap()
                .snapshot;
            assert!(current.config.chat_signal_epoch > old_epoch);
        }
        let previous = current.clone();
        current = manager
            .save_config_with_chat_reset(current.generation, current.config.clone(), true)
            .unwrap()
            .snapshot;
        assert!(current.config.chat_signal_epoch > previous.config.chat_signal_epoch);
        assert!(manager
            .save_config_with_chat_reset(previous.generation, previous.config, true)
            .is_err());
        let mut invalid = current.config.clone();
        invalid.strategy_version = u8::MAX;
        assert!(manager
            .save_config_with_chat_reset(current.generation, invalid, true)
            .is_err());
        assert_eq!(
            controller
                .load_or_initialize(None, &[])
                .unwrap()
                .config
                .chat_signal_epoch,
            current.config.chat_signal_epoch
        );
        let advanced = controller
            .advance_sequence_at_least(current.config.next_sequence)
            .unwrap();
        assert_eq!(
            advanced.config.chat_signal_epoch,
            current.config.chat_signal_epoch
        );
        assert!(manager
            .start_followers_for_chat(Some(0))
            .unwrap_err()
            .contains("旧聊天跟房任务已取消"));
    }

    #[test]
    fn durable_save_returns_snapshot_and_warning_when_runtime_apply_fails() {
        let _serial = TEST_SERIAL.lock().unwrap();
        let root = TestDirectory::new("save_apply_warning");
        let controller = RoomAutomationConfigController::new(&root.0).unwrap();
        let initial = controller.load_or_initialize(None, &[]).unwrap();
        let bridge = Arc::new(FakeBridge::default());
        bridge.fail_apply.store(true, Ordering::Release);
        let manager = RoomAutomationManager::new(
            controller.clone(),
            initial.clone(),
            AccountLeaseManager::default(),
            Arc::new(FakeHost::new(false)),
            bridge,
        );
        let mut candidate = initial.config.clone();
        candidate.name_prefix = "saved-".to_string();

        let outcome = manager.save_config(initial.generation, candidate).unwrap();

        assert_eq!(outcome.snapshot.config.name_prefix, "saved-");
        assert!(outcome
            .apply_warning
            .as_deref()
            .is_some_and(|warning| warning.contains("配置已保存")));
        let reloaded = controller.load_or_initialize(None, &[]).unwrap();
        assert_eq!(reloaded.generation, outcome.snapshot.generation);
        assert_eq!(reloaded.config.name_prefix, "saved-");
    }

    #[test]
    fn concurrent_saves_apply_requested_intent_in_commit_order() {
        let _serial = TEST_SERIAL.lock().unwrap();
        let root = TestDirectory::new("save_apply_order");
        let controller = RoomAutomationConfigController::new(&root.0).unwrap();
        let initial = controller.load_or_initialize(None, &[]).unwrap();
        let (first_started_tx, first_started_rx) = std::sync::mpsc::sync_channel(1);
        let (release_first_tx, release_first_rx) = std::sync::mpsc::sync_channel(1);
        let bridge = Arc::new(BlockingApplyBridge {
            requested: AtomicBool::new(false),
            calls: Mutex::new(Vec::new()),
            first_started: Mutex::new(Some(first_started_tx)),
            release_first: Mutex::new(Some(release_first_rx)),
        });
        let manager = RoomAutomationManager::new(
            controller,
            initial.clone(),
            AccountLeaseManager::default(),
            Arc::new(FakeHost::new(false)),
            bridge.clone(),
        );
        let mut first = initial.config.clone();
        first.enabled = true;
        first.primary_account_id = "main".to_string();
        first.follower_account_ids = vec!["follower".to_string()];
        first.name_prefix = "first-".to_string();
        let first_manager = manager.clone();
        let first_save =
            std::thread::spawn(move || first_manager.save_config(initial.generation, first));
        first_started_rx
            .recv_timeout(Duration::from_secs(1))
            .unwrap();

        let first_commit = manager.get_config();
        assert_eq!(first_commit.config.name_prefix, "first-");
        let mut second = first_commit.config.clone();
        second.enabled = false;
        second.name_prefix = "second-".to_string();
        let second_manager = manager.clone();
        let (second_attempted_tx, second_attempted_rx) = std::sync::mpsc::sync_channel(1);
        let second_save = std::thread::spawn(move || {
            let _ = second_attempted_tx.send(());
            second_manager.save_config(first_commit.generation, second)
        });
        second_attempted_rx.recv().unwrap();
        std::thread::sleep(Duration::from_millis(30));
        assert_eq!(manager.get_config().config.name_prefix, "first-");

        release_first_tx.send(()).unwrap();
        assert!(first_save.join().unwrap().unwrap().apply_warning.is_none());
        let second_outcome = second_save.join().unwrap().unwrap();
        assert_eq!(second_outcome.snapshot.config.name_prefix, "second-");
        assert_eq!(*bridge.calls.lock(), [true, false]);
        assert!(!bridge.requested.load(Ordering::Acquire));
    }

    #[test]
    fn capability_stop_cancels_and_joins_automatic_wait_without_delay() {
        let _serial = TEST_SERIAL.lock().unwrap();
        let (_root, manager, leases, _host) = manager("auto_cancel", true, false);
        manager.start().unwrap();
        manager.start_primary().unwrap();
        wait_for_phase(&manager, WorkflowPhase::Waiting);
        let started = Instant::now();
        manager.stop().unwrap();
        assert!(started.elapsed() < Duration::from_secs(1));
        assert_eq!(manager.get_status().phase, WorkflowPhase::Cancelled);
        assert!(leases.is_empty());
    }

    #[test]
    fn automatic_wait_rejects_manual_followers_without_replacing_worker_handle() {
        let _serial = TEST_SERIAL.lock().unwrap();
        let (_root, manager, _leases, _host) = manager("auto_manual_reject", true, false);
        manager.start().unwrap();
        manager.start_primary().unwrap();
        wait_for_phase(&manager, WorkflowPhase::Waiting);
        let task_id = manager.get_status().task_id.unwrap();
        let worker_thread = manager
            .lifecycle
            .lock()
            .workflow
            .as_ref()
            .map(|worker| worker.handle.thread().id())
            .unwrap();

        let error = manager.start_followers().unwrap_err();

        assert!(error.contains("自动等待"));
        let lifecycle = manager.lifecycle.lock();
        let worker = lifecycle.workflow.as_ref().unwrap();
        assert_eq!(worker.task_id, task_id);
        assert_eq!(worker.handle.thread().id(), worker_thread);
        drop(lifecycle);
        manager.cancel().unwrap();
        manager.stop().unwrap();
    }

    #[test]
    fn manual_wait_primary_shortcut_confirms_retry_and_consumes_next_name() {
        let _serial = TEST_SERIAL.lock().unwrap();
        let (_root, manager, leases, host) = manager("manual_primary_retry", false, false);
        manager.start().unwrap();
        manager.start_primary().unwrap();
        wait_for_phase(&manager, WorkflowPhase::Waiting);

        manager.start_primary().unwrap();
        wait_for_phase(&manager, WorkflowPhase::Waiting);

        assert_eq!(
            *host.primary_calls.lock(),
            ["run-001".to_string(), "run-002".to_string()]
        );
        assert_eq!(manager.get_config().config.next_sequence, 3);
        assert!(leases.is_empty());
        manager.cancel().unwrap();
        manager.stop().unwrap();
    }

    #[test]
    fn manual_followers_join_the_visible_primary_worker_before_reusing_its_slot() {
        let _serial = TEST_SERIAL.lock().unwrap();
        let root = TestDirectory::new("manual_worker_handoff");
        let controller = RoomAutomationConfigController::new(&root.0).unwrap();
        let initial = controller.load_or_initialize(None, &[]).unwrap();
        let config = RoomAutomationConfig {
            enabled: true,
            primary_account_id: "main".to_string(),
            follower_account_ids: vec!["follower".to_string()],
            shortcut: "Ctrl+Alt+F21".to_string(),
            join_shortcut: "Ctrl+Alt+F22".to_string(),
            ..RoomAutomationConfig::default()
        };
        let snapshot = controller.save(initial.generation, config, &[]).unwrap();
        let (waiting_started_tx, waiting_started_rx) = std::sync::mpsc::sync_channel(1);
        let (release_waiting_tx, release_waiting_rx) = std::sync::mpsc::sync_channel(1);
        let manager = RoomAutomationManager::new(
            controller,
            snapshot,
            AccountLeaseManager::default(),
            Arc::new(FakeHost::new(false)),
            Arc::new(BlockingWaitingBridge {
                waiting_started: Mutex::new(Some(waiting_started_tx)),
                release_waiting: Mutex::new(Some(release_waiting_rx)),
            }),
        );
        manager.start().unwrap();
        manager.start_primary().unwrap();
        waiting_started_rx
            .recv_timeout(Duration::from_secs(1))
            .unwrap();
        assert_eq!(manager.get_status().phase, WorkflowPhase::Waiting);

        let follower_manager = manager.clone();
        let (attempted_tx, attempted_rx) = std::sync::mpsc::sync_channel(1);
        let (finished_tx, finished_rx) = std::sync::mpsc::sync_channel(1);
        let followers = std::thread::spawn(move || {
            let _ = attempted_tx.send(());
            let result = follower_manager.start_followers();
            let _ = finished_tx.send(());
            result
        });
        attempted_rx.recv().unwrap();
        assert!(finished_rx.recv_timeout(Duration::from_millis(40)).is_err());

        release_waiting_tx.send(()).unwrap();
        assert!(followers.join().unwrap().is_ok());
        wait_for_phase(&manager, WorkflowPhase::Complete);
        manager.stop().unwrap();
    }

    #[test]
    fn disabled_legacy_references_stay_editable_without_initialized_accounts() {
        let mut uninitialized = crate::domain::account::AccountMeta::new("Stored-Account");
        uninitialized.initialized = false;
        let accounts = BTreeMap::from([("stored-account".to_string(), uninitialized)]);
        let mut config = RoomAutomationConfig {
            enabled: false,
            primary_account_id: " stored-account ".to_string(),
            follower_account_ids: vec!["missing-account".to_string()],
            ..RoomAutomationConfig::default()
        };

        canonicalize_account_references(&mut config, &accounts).unwrap();

        assert_eq!(config.primary_account_id, "Stored-Account");
        assert!(config.follower_account_ids.is_empty());
        config.validate(std::iter::empty::<&str>()).unwrap();
    }

    #[test]
    fn consumed_form_failure_withdraws_retry_and_allows_new_creation() {
        let _serial = TEST_SERIAL.lock().unwrap();
        let (_root, manager, leases, host) = manager("consumed_form", false, false);
        host.fail_follower_once.store(true, Ordering::Release);
        host.consume_failed_form.store(true, Ordering::Release);
        manager.start().unwrap();
        manager.start_primary().unwrap();
        wait_for_phase(&manager, WorkflowPhase::Waiting);
        manager.start_followers().unwrap();
        wait_for_phase(&manager, WorkflowPhase::Error);
        manager.join_finished_workflow();
        let failed = manager.get_status();
        assert_eq!(failed.recovery_action, None);
        let error = failed.last_error.unwrap();
        assert!(error.contains("injected follower failure"));
        assert!(error.contains("重新触发创建快捷键"));
        assert!(manager.retry().is_err());
        assert!(manager.start_followers().is_err());
        assert_eq!(host.follower_calls.lock().len(), 1);
        assert!(leases.is_empty());
        manager.start_primary().unwrap();
        wait_for_phase(&manager, WorkflowPhase::Waiting);
        manager.start_followers().unwrap();
        wait_for_phase(&manager, WorkflowPhase::Complete);
        manager.stop().unwrap();
    }

    #[test]
    fn missing_or_stale_form_is_rejected_before_follower_dispatch() {
        let _serial = TEST_SERIAL.lock().unwrap();
        for stale in [false, true] {
            let (_root, manager, leases, host) = manager("invalid_form", false, false);
            manager.start().unwrap();
            manager.start_primary().unwrap();
            wait_for_phase(&manager, WorkflowPhase::Waiting);
            if stale {
                host.prepared_forms
                    .lock()
                    .insert("follower".to_string(), "old-room".to_string());
            } else {
                host.prepared_forms.lock().clear();
            }
            assert!(manager.start_followers().is_err());
            assert_eq!(manager.get_status().recovery_action, None);
            assert_eq!(manager.get_status().phase, WorkflowPhase::Error);
            assert!(host.follower_calls.lock().is_empty());
            assert!(leases.is_empty());
            manager.stop().unwrap();
        }
    }

    #[test]
    fn cancellation_during_submission_does_not_advertise_resume() {
        let _serial = TEST_SERIAL.lock().unwrap();
        let (_root, manager, leases, host) = manager("cancel_submission", false, false);
        let (started_tx, started_rx) = std::sync::mpsc::sync_channel(1);
        let (release_tx, release_rx) = std::sync::mpsc::sync_channel(1);
        *host.submission_gate.lock() = Some((started_tx, release_rx));
        manager.start().unwrap();
        manager.start_primary().unwrap();
        wait_for_phase(&manager, WorkflowPhase::Waiting);
        manager.start_followers().unwrap();
        started_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        let cancel_manager = Arc::clone(&manager);
        let cancel = std::thread::spawn(move || cancel_manager.cancel().unwrap());
        wait_for_phase(&manager, WorkflowPhase::Cancelled);
        release_tx.send(()).unwrap();
        let status = cancel.join().unwrap();
        assert_eq!(status.recovery_action, None);
        assert!(status.last_error.unwrap().contains("重新触发创建快捷键"));
        assert!(manager.retry().is_err());
        assert_eq!(host.follower_calls.lock().len(), 1);
        assert!(leases.is_empty());
        manager.stop().unwrap();
    }

    #[test]
    fn cancel_recovery_requires_unconsumed_forms() {
        let _serial = TEST_SERIAL.lock().unwrap();
        for consumed in [false, true] {
            let (_root, manager, _leases, host) = manager("cancel_form", false, false);
            manager.start().unwrap();
            manager.start_primary().unwrap();
            wait_for_phase(&manager, WorkflowPhase::Waiting);
            if consumed {
                host.prepared_forms.lock().clear();
            }
            let status = manager.cancel().unwrap();
            assert_eq!(status.phase, WorkflowPhase::Cancelled);
            assert_eq!(
                status.recovery_action,
                if consumed {
                    None
                } else {
                    Some(WorkflowRecoveryAction::ResumeFollowers)
                }
            );
            manager.stop().unwrap();
        }
    }

    #[test]
    fn retry_after_follower_failure_resumes_the_same_room_and_skips_completed_accounts() {
        let _serial = TEST_SERIAL.lock().unwrap();
        let root = TestDirectory::new("follower_retry");
        let controller = RoomAutomationConfigController::new(&root.0).unwrap();
        let initial = controller.load_or_initialize(None, &[]).unwrap();
        let config = RoomAutomationConfig {
            enabled: true,
            primary_account_id: "main".to_string(),
            follower_account_ids: vec!["follower-a".to_string(), "follower-b".to_string()],
            next_sequence: 7,
            shortcut: "Ctrl+Alt+F21".to_string(),
            join_shortcut: "Ctrl+Alt+F22".to_string(),
            ..RoomAutomationConfig::default()
        };
        let snapshot = controller.save(initial.generation, config, &[]).unwrap();
        let leases = AccountLeaseManager::default();
        let host = Arc::new(FakeHost::new(false));
        host.fail_follower_once.store(true, Ordering::Release);
        let manager = RoomAutomationManager::new(
            controller,
            snapshot,
            leases.clone(),
            host.clone(),
            Arc::new(FakeBridge::default()),
        );
        manager.start().unwrap();
        manager.start_primary().unwrap();
        wait_for_phase(&manager, WorkflowPhase::Waiting);
        manager.start_followers().unwrap();
        wait_for_phase(&manager, WorkflowPhase::Error);
        let failed = manager.get_status();
        assert_eq!(failed.room_name.as_deref(), Some("run-007"));
        assert_eq!(
            failed.recovery_action,
            Some(WorkflowRecoveryAction::ResumeFollowers)
        );
        assert_eq!(failed.completed_follower_account_ids, ["follower-a"]);
        assert!(leases.is_empty());

        manager.retry().unwrap();
        wait_for_phase(&manager, WorkflowPhase::Complete);
        assert_eq!(manager.get_status().room_name.as_deref(), Some("run-007"));
        assert_eq!(manager.get_config().config.next_sequence, 8);
        let calls = host.follower_calls.lock().clone();
        assert_eq!(
            calls
                .iter()
                .filter(|(account, _)| account == "follower-a")
                .count(),
            1
        );
        assert_eq!(
            calls
                .iter()
                .filter(|(account, _)| account == "follower-b")
                .count(),
            2
        );
        assert!(calls.iter().all(|(_, room)| room == "run-007"));
        manager.stop().unwrap();
    }
}
