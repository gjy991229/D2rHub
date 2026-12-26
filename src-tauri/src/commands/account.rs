mod registry;
#[cfg(test)]
mod settings_json_tests;
mod snapshot;
mod transactions;

#[cfg(test)]
use registry::replace_registry_snapshot_with;
pub(crate) use registry::restore_registry_from_json;
use registry::RegistryValueBackup;
use registry::{
    backup_registry_to_json, clear_auth_registry_unlocked, read_registry_snapshot_values,
    validate_registry_snapshot,
};
use serde::{Deserialize, Serialize};
pub use snapshot::enforce_single_instance;
use snapshot::{
    hydrate_meta_from_runtime_snapshot, restore_account_to_system, stage_account_snapshot,
};
#[cfg(test)]
use snapshot::{
    prepare_battle_net_runtime_directory, replace_battle_net_snapshot, sync_back_to_account_inner,
    validate_runtime_snapshot_root, ACCOUNT_RUNTIME_SNAPSHOT_SCHEMA,
};
pub(crate) use snapshot::{resolve_account_runtime_snapshot, RegistrySnapshotPath};
pub(super) use snapshot::{sync_after_client_exit, sync_back_to_account};
use std::cell::RefCell;
use std::path::{Path, PathBuf};
use tauri::Emitter;
pub(crate) use transactions::{
    commit_account_settings_transaction, recover_account_transactions,
    recover_interrupted_replacement, remove_path_if_exists, replace_path_with_backup,
    sibling_with_suffix,
};
use transactions::{
    complete_staged_account_deletion_after_config_commit, config_references_account, path_exists,
    recover_interrupted_account_directories, rollback_staged_account_deletion,
    stage_account_directory, stage_account_directory_for_deletion, write_account_meta_to_directory,
    PendingAccountSnapshot,
};
#[cfg(test)]
use transactions::{
    mark_account_deletion_committed, remove_account_directory_without_resurrection,
    restore_staged_account_deletion, AccountDeletionPhase,
};

use crate::application::configuration::ConfigurationMutation;
use crate::application::multi_instance::{
    AccountCatalog, AccountCreationRepository, AccountCreationService, AccountDeletionCleanupPort,
    AccountDeletionService, AccountDeletionTransaction, AccountInitializationKind,
    AccountInitializationService, AccountInitializationTransaction, AccountListing,
    AccountModRepository, AccountModService, AccountNameRepository, AccountNamingService,
    AccountOrderingService, AccountPositionService, AccountProfilePatch, AccountProfilePolicy,
    AccountProfileService, AccountQueryService, AccountRenameTransaction, AccountRepository,
    AccountRuntimePort, AccountSettingsPreferenceRepository, AccountSettingsPreferenceService,
    CancellationTicket, CreateAccountRequest, ResolvedAccountProfile, TimestampProvider,
    TokenProtector, WindowPosition,
};
use crate::application::task_runtime::{TaskRequest, TaskRuntimeError};
use crate::battle_net_config::{try_read_mod_args, update_mod_args};
use crate::commands::utils::shared_system;
use crate::domain::account::{normalize_account_display_name, AuthMode, ClientEdition, GameRegion};
pub use crate::domain::account::{AccountMeta, WindowPositionPreset};
use crate::domain::config::GlobalConfig;
use crate::error::AppError;
use crate::launch_context::{ContextPurpose, EditionConventions, HostRuntimeLease, LaunchContext};
use crate::state::SharedState;

const BNET_INITIALIZATION_LOGIN_TIMEOUT_SECS: u64 = 600;

pub struct AccountManager;

pub(crate) struct AccountManagerCatalog<'a> {
    config: &'a GlobalConfig,
}

impl<'a> AccountManagerCatalog<'a> {
    pub(crate) fn new(config: &'a GlobalConfig) -> Self {
        Self { config }
    }

    fn synchronize_listing_mod_arguments(&self, account: &mut AccountMeta) -> Result<(), AppError> {
        if !account.initialized {
            return Ok(());
        }

        let battle_net_config =
            AccountManager::account_dir_checked(&self.config.accounts_dir, &account.id)?
                .join("Battle.net")
                .join("Battle.net.config");
        if !battle_net_config.exists() {
            return Ok(());
        }

        let Ok(context) =
            LaunchContext::for_account(self.config, account, ContextPurpose::Settings)
        else {
            return Ok(());
        };
        let game_key = context.edition.battle_net_config_game_key;
        if let Some(arguments) = try_read_mod_args(&battle_net_config, game_key) {
            account.mod_args = arguments;
        } else if !account.mod_args.is_empty() {
            account.mod_args.clear();
        }
        Ok(())
    }
}

impl AccountCatalog for AccountManagerCatalog<'_> {
    fn list(&self) -> Result<AccountListing, AppError> {
        let mut accounts = Vec::new();
        let mut skipped = 0;
        let directory = &self.config.accounts_dir;
        // On a fresh installation the wizard has not committed the accounts folder yet.
        if directory.trim().is_empty() {
            if self.config.first_run_complete {
                return Err(AppError::ConfigReadError("账号根目录为空".to_string()));
            }
            return Ok(AccountListing { accounts, skipped });
        }
        for account_id in AccountManager::inspect_ids(directory, |_| skipped += 1) {
            // Keep healthy profiles visible even when an individual account is unreadable.
            match AccountManager::load_meta(directory, &account_id).and_then(|mut account| {
                self.synchronize_listing_mod_arguments(&mut account)?;
                Ok(account)
            }) {
                Ok(account) => accounts.push(account),
                Err(_) => skipped += 1,
            }
        }
        if accounts.is_empty() && skipped > 0 {
            return Err(AppError::ConfigReadError(
                "无法读取账号目录或账号配置，请检查目录权限及配置文件".to_string(),
            ));
        }
        Ok(AccountListing { accounts, skipped })
    }

    fn get(&self, account_id: &str) -> Result<AccountMeta, AppError> {
        AccountManager::load_meta(&self.config.accounts_dir, account_id)
    }
}

impl AccountRepository for AccountManagerCatalog<'_> {
    fn load(&self, account_id: &str) -> Result<AccountMeta, AppError> {
        AccountManager::load_meta(&self.config.accounts_dir, account_id)
    }

    fn save(&self, account: &AccountMeta) -> Result<(), AppError> {
        AccountManager::save_meta(&self.config.accounts_dir, account)
    }
}

impl AccountSettingsPreferenceRepository for AccountManagerCatalog<'_> {
    fn has_complete_snapshot(&self, account_id: &str) -> Result<bool, AppError> {
        let account_dir =
            AccountManager::account_dir_checked(&self.config.accounts_dir, account_id)?;
        let path = account_dir.join("Settings.json");
        if !path_exists(&path)? {
            return Ok(false);
        }
        let settings: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&path)?)?;
        if settings.as_object().is_none_or(|object| object.is_empty()) {
            return Err(AppError::ConfigReadError(format!(
                "账号 Settings.json 为空或根节点不是对象: {}",
                path.display()
            )));
        }
        Ok(true)
    }
}

impl AccountModRepository for AccountManagerCatalog<'_> {
    fn save_mod_configuration(&self, account: AccountMeta) -> Result<AccountMeta, AppError> {
        persist_account_mod_configuration(self.config, account)
    }
}

impl AccountNameRepository for AccountManagerCatalog<'_> {
    fn ensure_display_name_available(
        &self,
        requested_name: &str,
        excluded_account_id: Option<&str>,
    ) -> Result<(), AppError> {
        ensure_account_display_name_available(
            &self.config.accounts_dir,
            requested_name,
            excluded_account_id,
        )
    }
}

struct AccountRenameAdapter<'a> {
    config: &'a GlobalConfig,
    state: &'a SharedState,
}

impl AccountRenameTransaction for AccountRenameAdapter<'_> {
    fn commit(&self, original: &AccountMeta, renamed: &AccountMeta) -> Result<(), AppError> {
        crate::infrastructure::account_rename::commit(
            self.config,
            self.state.multi_instance().instances(),
            original,
            renamed,
            || AccountManager::save_meta(&self.config.accounts_dir, renamed),
        )
    }
}

struct LaunchContextAccountProfilePolicy<'a> {
    config: &'a GlobalConfig,
}

impl AccountProfilePolicy for LaunchContextAccountProfilePolicy<'_> {
    fn resolve(&self, account: &AccountMeta) -> Result<ResolvedAccountProfile, AppError> {
        let context = LaunchContext::for_account(self.config, account, ContextPurpose::LaunchGame)?;
        Ok(ResolvedAccountProfile {
            auth_mode: context.auth_mode,
            game_region: context.game_region,
            client_edition: context.installation.edition,
            default_locale: context.region.default_locale,
        })
    }
}

struct CurrentUserTokenProtector;

impl TokenProtector for CurrentUserTokenProtector {
    fn protect(&self, plaintext: &str) -> Result<String, AppError> {
        let encrypted = crate::commands::crypto::protect_token(plaintext)
            .map_err(|error| AppError::Unknown(format!("Token 加密失败: {error}")))?;
        Ok(crate::commands::crypto::hex_encode(&encrypted))
    }
}

struct SystemTimestampProvider;

impl TimestampProvider for SystemTimestampProvider {
    fn now_rfc3339(&self) -> String {
        chrono::Utc::now().to_rfc3339()
    }
}

struct AccountCreationAdapter<'a> {
    steam_password: Option<&'a str>,
    config: &'a GlobalConfig,
    state: &'a SharedState,
}

impl AccountRepository for AccountCreationAdapter<'_> {
    fn load(&self, account_id: &str) -> Result<AccountMeta, AppError> {
        AccountManager::load_meta(&self.config.accounts_dir, account_id)
    }

    fn save(&self, account: &AccountMeta) -> Result<(), AppError> {
        AccountManager::save_meta(&self.config.accounts_dir, account)
    }
}

impl AccountNameRepository for AccountCreationAdapter<'_> {
    fn ensure_display_name_available(
        &self,
        requested_name: &str,
        excluded_account_id: Option<&str>,
    ) -> Result<(), AppError> {
        ensure_account_display_name_available(
            &self.config.accounts_dir,
            requested_name,
            excluded_account_id,
        )
    }
}

impl AccountCreationRepository for AccountCreationAdapter<'_> {
    fn next_account_id(&self) -> String {
        AccountManager::next_id(&self.config.accounts_dir)
    }

    fn create(&self, account: &AccountMeta) -> Result<(), AppError> {
        let context = LaunchContext::for_account(self.config, account, ContextPurpose::LaunchGame)?;
        let dir = AccountManager::account_dir_checked(&self.config.accounts_dir, &account.id)?;
        if path_exists(&dir)? {
            return Err(AppError::FileError(format!(
                "账号目录已存在: {}",
                dir.display()
            )));
        }
        if context.auth_mode == AuthMode::Steam {
            let login = account.steam_login.as_deref().unwrap_or_default();

            for id in AccountManager::list_ids(&self.config.accounts_dir) {
                let other = AccountManager::load_meta(&self.config.accounts_dir, &id)?;
                if other.auth_mode.as_deref() == Some("steam")
                    && other
                        .steam_login
                        .as_deref()
                        .is_some_and(|name| name.eq_ignore_ascii_case(login))
                {
                    return Err(AppError::ConfigReadError("这个 Steam 账号已添加".into()));
                }
            }
        }
        let host_runtime_lease = match HostRuntimeLease::try_acquire(self.state) {
            Ok(lease) => Some(lease),
            Err(error) if context.auth_mode != AuthMode::BattleNet => {
                crate::logger::log_msg(
                    "WARN",
                    "Account",
                    &format!("宿主正忙，跳过新账号的可选画质快照：{error}"),
                );
                None
            }
            Err(error) => return Err(error),
        };
        let staged = sibling_with_suffix(&dir, ".tmp")?;
        let backup = sibling_with_suffix(&dir, ".bak")?;
        remove_path_if_exists(&staged)?;
        std::fs::create_dir_all(&staged)?;
        let mut account = account.clone();
        if let Some(saved_games_directory) = context
            .installation
            .saved_games_directory
            .as_deref()
            .filter(|_| host_runtime_lease.is_some())
        {
            match copy_system_settings_to_account_if_available(saved_games_directory, &staged) {
                Ok(copied) => account.has_customized_settings = copied,
                Err(error) => crate::logger::log_msg(
                    "WARN",
                    "Account",
                    &format!("创建账号时跳过可选 Settings.json 快照: {error}"),
                ),
            }
        } else if host_runtime_lease.is_some() {
            crate::logger::log_msg(
                "WARN",
                "Account",
                &format!(
                    "创建账号 {} 时未配置可用的存档目录；核心账号已创建，画质快照暂不可用",
                    account.id
                ),
            );
        }
        if let Err(error) = write_account_meta_to_directory(&staged, &account) {
            let _ = remove_path_if_exists(&staged);
            return Err(error);
        }
        if let Some(login) = account
            .steam_login
            .as_deref()
            .filter(|_| context.auth_mode == AuthMode::Steam)
        {
            if let Err(error) = crate::infrastructure::steam_password::save(
                &self.config.accounts_dir,
                &account.id,
                login,
                self.steam_password.unwrap_or_default(),
            ) {
                let _ = remove_path_if_exists(&staged);
                return Err(error);
            }
            if let Err(error) = replace_path_with_backup(&staged, &dir, &backup) {
                crate::infrastructure::steam_password::remove(
                    &self.config.accounts_dir,
                    &account.id,
                )?;
                return Err(error);
            }
            return Ok(());
        }
        replace_path_with_backup(&staged, &dir, &backup)
    }
}

struct AccountManagerRuntime<'a> {
    state: &'a SharedState,
}

impl<'a> AccountManagerRuntime<'a> {
    fn new(state: &'a SharedState) -> Self {
        Self { state }
    }
}

impl AccountRuntimePort for AccountManagerRuntime<'_> {
    fn registered_pid(&self, account_id: &str) -> Option<u32> {
        self.state.multi_instance().instances().pid_for(account_id)
    }

    fn is_expected_game_process(
        &self,
        config: &GlobalConfig,
        account: &AccountMeta,
        pid: u32,
    ) -> bool {
        // Battle.net may select another installation. The original process
        // handle recorded at launch proves ownership even when its path differs
        // from the configured installation; a discovered PID still needs the
        // exact configured executable check below.
        if self
            .state
            .multi_instance()
            .instances()
            .snapshot()
            .owns_live_process(&account.id, pid)
        {
            return true;
        }
        let Some(expected_game_path) =
            LaunchContext::for_account(config, account, ContextPurpose::Settings)
                .ok()
                .map(|context| context.installation.game_executable)
        else {
            return false;
        };

        let mut system = shared_system()
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let system_pid = sysinfo::Pid::from(pid as usize);
        // Selected-PID refreshes in sysinfo 0.31 retain dead cached processes.
        // Reject a PID absent from this refresh before inspecting its metadata.
        if system.refresh_processes(sysinfo::ProcessesToUpdate::Some(&[system_pid])) == 0 {
            return false;
        }
        let Some(process) = system.process(system_pid) else {
            return false;
        };
        process
            .name()
            .to_string_lossy()
            .eq_ignore_ascii_case("D2R.exe")
            && process.exe().is_some_and(|actual| {
                crate::infrastructure::system::executable_paths_match(actual, &expected_game_path)
            })
    }

    fn remove_if_pid(&self, account_id: &str, pid: u32) -> bool {
        self.state
            .multi_instance()
            .instances()
            .remove_if_pid(account_id, pid)
    }
}

impl AccountManager {
    pub fn is_valid_account_id(id: &str) -> bool {
        crate::domain::account::is_valid_account_id(id)
    }

    pub fn validate_account_id(id: &str) -> Result<(), AppError> {
        if Self::is_valid_account_id(id) {
            Ok(())
        } else {
            Err(AppError::FileError(format!("账号 ID 非法: {}", id)))
        }
    }

    /// 获取账号目录路径
    pub fn account_dir_checked(accounts_dir: &str, id: &str) -> Result<PathBuf, AppError> {
        Self::validate_account_id(id)?;
        if accounts_dir.trim().is_empty() {
            return Err(AppError::FileError("账号根目录为空".to_string()));
        }

        let root = Path::new(accounts_dir);
        let root_abs = if root.exists() {
            root.canonicalize()?
        } else if root.is_absolute() {
            root.to_path_buf()
        } else {
            std::env::current_dir()?.join(root)
        };
        let dir = root_abs.join(id);
        if !dir.starts_with(&root_abs) {
            return Err(AppError::FileError(format!("账号目录越界: {}", id)));
        }
        Ok(dir)
    }

    /// 加载单个账号的元信息
    pub fn load_meta(accounts_dir: &str, id: &str) -> Result<AccountMeta, AppError> {
        let account_dir = Self::account_dir_checked(accounts_dir, id)?;
        recover_interrupted_replacement(&account_dir)?;
        let path = account_dir.join("account.json");
        recover_interrupted_replacement(&path)?;
        if !path.exists() {
            return Err(AppError::AccountNotFound(id.to_string()));
        }
        let content = std::fs::read_to_string(&path)?;
        let mut meta: AccountMeta = serde_json::from_str(&content)?;
        if !meta.id.eq_ignore_ascii_case(id) {
            return Err(AppError::ConfigReadError(format!(
                "账号配置 ID 与目录不一致：{id}"
            )));
        }

        // --- 兼容性适配 ---
        // 仅当 mod_list 为空（旧版本单 mod 格式）时，将 mod_args 迁移到 mod_list
        if meta.mod_list.is_empty() && !meta.mod_args.trim().is_empty() {
            meta.mod_list.push(meta.mod_args.clone());
            // 确保 active mod 与列表一致
            if !meta.mod_list.contains(&meta.mod_args) {
                meta.mod_args = meta.mod_list[0].clone();
            }
        }

        meta.normalize_legacy_window_position();

        if let Some(account_dir) = path.parent() {
            hydrate_meta_from_runtime_snapshot(account_dir, &mut meta);
        }

        Ok(meta)
    }

    /// 保存账号元信息
    pub fn save_meta(accounts_dir: &str, meta: &AccountMeta) -> Result<(), AppError> {
        let dir = Self::account_dir_checked(accounts_dir, &meta.id)?;
        if !dir.is_dir() {
            return Err(AppError::AccountNotFound(meta.id.clone()));
        }
        let path = dir.join("account.json");
        let staged = sibling_with_suffix(&path, ".tmp")?;
        let backup = sibling_with_suffix(&path, ".bak")?;
        remove_path_if_exists(&staged)?;
        let content = serde_json::to_string_pretty(meta)?;
        std::fs::write(&staged, content)?;
        replace_path_with_backup(&staged, &path, &backup).inspect_err(|_error| {
            let _ = remove_path_if_exists(&staged);
        })
    }

    /// 列出所有已存在的账号 ID（通过扫描 accounts 目录）
    pub fn list_ids(accounts_dir: &str) -> Vec<String> {
        Self::inspect_ids(accounts_dir, |_| {})
    }

    pub fn inspect_ids(accounts_dir: &str, mut issue: impl FnMut(String)) -> Vec<String> {
        let dir = Path::new(accounts_dir);
        recover_interrupted_account_directories(dir);
        let entries = match std::fs::read_dir(dir) {
            Ok(entries) => entries,
            Err(error) => {
                issue(format!("{}：{error}", dir.display()));
                return Vec::new();
            }
        };
        let mut ids = Vec::new();
        for entry in entries {
            match entry.and_then(|entry| Ok((entry.file_name(), entry.file_type()?))) {
                Ok((name, kind)) if kind.is_dir() => {
                    let id = name.to_string_lossy();
                    if Self::is_valid_account_id(&id) {
                        ids.push(id.into_owned());
                    }
                }
                Ok(_) => {}
                Err(error) => issue(format!("{}：{error}", dir.display())),
            }
        }
        ids.sort();
        ids
    }

    /// 新账号使用不可复用的稳定 ID。旧的 `acountN` 目录继续只读兼容，
    /// 但删除账号后不能让新的浏览器 Profile 继承旧账号 Cookie。
    pub fn next_id(_accounts_dir: &str) -> String {
        uuid::Uuid::new_v4().to_string()
    }
}

pub(crate) fn normalized_account_display_name(name: &str) -> String {
    normalize_account_display_name(name)
}

fn ensure_account_display_name_available(
    accounts_dir: &str,
    requested_name: &str,
    excluded_account_id: Option<&str>,
) -> Result<(), AppError> {
    let requested_identity = normalized_account_display_name(requested_name);
    for id in AccountManager::list_ids(accounts_dir) {
        if excluded_account_id.is_some_and(|excluded| id.eq_ignore_ascii_case(excluded)) {
            continue;
        }
        let Ok(meta) = AccountManager::load_meta(accounts_dir, &id) else {
            continue;
        };
        let existing_name = if meta.display_name.trim().is_empty() {
            meta.id.as_str()
        } else {
            meta.display_name.as_str()
        };
        if normalized_account_display_name(existing_name) == requested_identity {
            return Err(AppError::AccountAlreadyExists(
                requested_name.trim().to_string(),
            ));
        }
    }
    Ok(())
}

pub(crate) fn copy_system_settings_to_account_if_available(
    saved_games_path: &Path,
    account_dir: &Path,
) -> Result<bool, AppError> {
    let src = saved_games_path.join("Settings.json");
    crate::infrastructure::launch_settings::recover(&src)?;
    if !src.is_file() {
        return Ok(false);
    }

    let (content, _) = crate::infrastructure::launch_settings::read_settings(&src)?;
    std::fs::create_dir_all(account_dir)?;
    std::fs::write(account_dir.join("Settings.json"), content)?;
    Ok(true)
}

pub(crate) fn copy_account_settings_to_system(
    account_dir: &Path,
    saved_games_path: &Path,
) -> Result<(), AppError> {
    let src = account_dir.join("Settings.json");
    if !src.is_file() {
        return Err(AppError::FileError(format!(
            "账号 Settings.json 不存在: {}。请先在画质配置中从系统配置创建账号独立配置",
            src.display()
        )));
    }
    if !saved_games_path.is_dir() {
        return Err(AppError::FileError(format!(
            "存档目录无效: {}。请在设置中修正存档目录",
            saved_games_path.display()
        )));
    }

    crate::infrastructure::launch_settings::copy_private_to_system(
        &src,
        &saved_games_path.join("Settings.json"),
    )
}

struct AccountDeletionTransactionAdapter<'a> {
    app: &'a tauri::AppHandle,
    state: &'a SharedState,
}

impl AccountDeletionTransaction for AccountDeletionTransactionAdapter<'_> {
    fn delete(&self, requested_account_id: &str) -> Result<String, AppError> {
        let staged_deletion = RefCell::new(None);
        let post_commit_outcome = RefCell::new(None);
        let deleted_account_id = RefCell::new(None);
        let mutation_result =
            crate::commands::global_config::mutate_loaded_global_config_with_post_commit(
                self.state,
                self.app,
                |cfg| {
                    let stored_account_id = AccountManager::list_ids(&cfg.accounts_dir)
                        .into_iter()
                        .find(|stored_id| stored_id.eq_ignore_ascii_case(requested_account_id))
                        .ok_or_else(|| {
                            AppError::AccountNotFound(requested_account_id.to_string())
                        })?;
                    let dir =
                        AccountManager::account_dir_checked(&cfg.accounts_dir, &stored_account_id)?;
                    let had_configuration_references =
                        config_references_account(cfg, &stored_account_id);
                    *staged_deletion.borrow_mut() = Some(stage_account_directory_for_deletion(
                        &dir,
                        &stored_account_id,
                        had_configuration_references,
                    )?);
                    *deleted_account_id.borrow_mut() = Some(stored_account_id.clone());
                    let cleared_audio_target = cfg
                        .rune_audio_target_account
                        .trim()
                        .eq_ignore_ascii_case(&stored_account_id);
                    if cleared_audio_target {
                        if cfg.rune_audio_external_target.is_none() {
                            cfg.rune_audio_enabled = false;
                        }
                        cfg.rune_audio_target_account.clear();
                    }
                    let removed_from_launch_group =
                        cfg.remove_account_from_launch_groups(&stored_account_id);
                    let cleared_battle_net_target = cfg
                        .keep_battle_net_account_id
                        .as_deref()
                        .is_some_and(|id| id.trim().eq_ignore_ascii_case(&stored_account_id));
                    if cleared_battle_net_target {
                        cfg.keep_battle_net_account_id = None;
                    }
                    Ok(cleared_audio_target
                        || removed_from_launch_group
                        || cleared_battle_net_target)
                },
                |_| {
                    let mut staged_deletion = staged_deletion.borrow_mut();
                    let outcome = match staged_deletion.as_mut() {
                        None => Err(AppError::FileError(
                            "账号删除事务未能创建目录暂存记录".to_string(),
                        )),
                        Some(staged_deletion) => {
                            let completion = complete_staged_account_deletion_after_config_commit(
                                staged_deletion,
                            );
                            if completion.should_retire_account_id {
                                if let Some(account_id) = deleted_account_id.borrow().as_deref() {
                                    self.state.retire_account_id(account_id);
                                }
                            }
                            completion.result
                        }
                    };
                    *post_commit_outcome.borrow_mut() = Some(outcome);
                },
            );
        let staged_deletion = staged_deletion.into_inner();
        let mutation = match mutation_result {
            Ok(mutation) => mutation,
            Err(error) => {
                return Err(match staged_deletion.as_ref() {
                    Some(staged_deletion) => {
                        rollback_staged_account_deletion(staged_deletion, error)
                    }
                    None => error,
                });
            }
        };
        match mutation {
            ConfigurationMutation::Missing => {
                return Err(AppError::ConfigReadError("尚未完成首次配置".to_string()));
            }
            ConfigurationMutation::Unchanged | ConfigurationMutation::Updated => {}
        }
        let deleted_account_id = deleted_account_id
            .into_inner()
            .ok_or_else(|| AppError::FileError("账号删除事务未记录实际账号 ID".to_string()))?;

        post_commit_outcome
            .into_inner()
            .ok_or_else(|| AppError::FileError("账号删除事务未执行提交后目录处理".to_string()))??;
        Ok(deleted_account_id)
    }
}

struct AccountDeletionCleanupAdapter<'a> {
    state: &'a SharedState,
}

impl AccountDeletionCleanupPort for AccountDeletionCleanupAdapter<'_> {
    fn remove_browser_profiles(&self, account_id: &str) -> Result<(), String> {
        crate::commands::browser::remove_browser_profiles_for_account(account_id)
            .map_err(|error| error.to_string())
    }

    fn remove_runtime_instance(&self, account_id: &str) {
        self.state.multi_instance().instances().remove(account_id);
    }

    fn notify_account_removed(&self, account_id: &str) -> Vec<(String, String)> {
        let mut warnings: Vec<_> = self
            .state
            .capabilities()
            .notify_account_removed(account_id)
            .into_iter()
            .map(|(capability_id, failure)| (capability_id.to_string(), failure.message))
            .collect();
        if let Some(cfg) = self.state.configuration().snapshot() {
            if let Err(error) =
                crate::infrastructure::steam_password::remove(&cfg.accounts_dir, account_id)
            {
                warnings.push(("Steam 凭据".into(), error.to_string()));
            }
        }
        warnings
    }
}

// ── Tauri Commands ──

/// 获取所有账号列表
#[tauri::command]
pub fn list_accounts(state: tauri::State<'_, SharedState>) -> Result<AccountListing, AppError> {
    let cfg = state
        .configuration()
        .snapshot()
        .ok_or_else(|| AppError::ConfigReadError("尚未完成首次配置".to_string()))?;

    let account_catalog = AccountManagerCatalog::new(&cfg);
    let account_runtime = AccountManagerRuntime::new(state.inner());
    AccountQueryService::new(&account_catalog, &account_runtime).list(&cfg)
}

/// 重新排序账号（更新 order 字段）。校验、冲突控制与回滚由核心应用用例负责。
#[tauri::command]
pub fn reorder_accounts(
    state: tauri::State<'_, SharedState>,
    ordered_ids: Vec<String>,
) -> Result<(), AppError> {
    let cfg = state
        .configuration()
        .snapshot()
        .ok_or_else(|| AppError::ConfigReadError("尚未完成首次配置".to_string()))?;
    let repository = AccountManagerCatalog::new(&cfg);
    AccountOrderingService::new(&repository, state.multi_instance().account_leases())
        .reorder(&ordered_ids)
}

/// 打开账号配置目录（直接用 Explorer 打开）
#[tauri::command]
pub fn open_account_dir(
    state: tauri::State<'_, SharedState>,
    account_id: String,
) -> Result<(), AppError> {
    let cfg = state
        .configuration()
        .snapshot()
        .ok_or_else(|| AppError::ConfigReadError("尚未完成首次配置".to_string()))?;
    let dir = AccountManager::account_dir_checked(&cfg.accounts_dir, &account_id)?;

    if !dir.exists() {
        return Err(AppError::AccountNotFound(account_id));
    }

    #[cfg(target_os = "windows")]
    {
        std::process::Command::new("explorer")
            .arg(&dir)
            .spawn()
            .map_err(|e| AppError::FileError(format!("打开目录失败: {}", e)))?;
    }
    #[cfg(not(target_os = "windows"))]
    {
        std::process::Command::new("open")
            .arg(&dir)
            .spawn()
            .map_err(|e| AppError::FileError(format!("打开目录失败: {}", e)))?;
    }
    Ok(())
}

/// 获取账号配置目录路径
#[tauri::command]
pub fn get_account_dir_path(
    state: tauri::State<'_, SharedState>,
    account_id: String,
) -> Result<String, AppError> {
    let cfg = state
        .configuration()
        .snapshot()
        .ok_or_else(|| AppError::ConfigReadError("尚未完成首次配置".to_string()))?;
    let dir = AccountManager::account_dir_checked(&cfg.accounts_dir, &account_id)?;
    Ok(dir.to_string_lossy().to_string())
}

/// 获取单个账号信息
#[tauri::command]
pub fn get_account(
    state: tauri::State<'_, SharedState>,
    account_id: String,
) -> Result<AccountMeta, AppError> {
    let cfg = state
        .configuration()
        .snapshot()
        .ok_or_else(|| AppError::ConfigReadError("尚未完成首次配置".to_string()))?;
    let account_catalog = AccountManagerCatalog::new(&cfg);
    let account_runtime = AccountManagerRuntime::new(state.inner());
    AccountQueryService::new(&account_catalog, &account_runtime).get(&account_id)
}

/// 创建新账号目录并返回 ID
#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub fn create_account(
    app: tauri::AppHandle,
    state: tauri::State<'_, SharedState>,
    nickname: String,
    auth_mode: Option<String>,
    steam_login: Option<String>,
    steam_password: Option<String>,
    region: Option<String>,
    token: Option<String>,
    allow_pending_token: Option<bool>,
    language: Option<String>,
    voicelanguage: Option<String>,
) -> Result<String, AppError> {
    let cfg = state
        .configuration()
        .snapshot()
        .ok_or_else(|| AppError::ConfigReadError("尚未完成首次配置".to_string()))?;

    let context = LaunchContext::for_draft(
        &cfg,
        region.as_deref(),
        auth_mode.as_deref(),
        ContextPurpose::LaunchGame,
    )?;
    let edition = context.installation.edition;
    let cn = edition == crate::domain::account::ClientEdition::Cn;
    if cn {
        if cfg.cn_battle_net_path.trim().is_empty() {
            return Err(AppError::ConfigReadError(
                "新增国服账号前请先配置国服战网客户端 Battle.net.exe".into(),
            ));
        }
        super::global_config::validate_config_path_selection(
            "cn_battle_net_path".into(),
            cfg.cn_battle_net_path.clone(),
        )?;
    }
    let saved = if cn {
        &cfg.cn_saved_games_path
    } else {
        &cfg.global_saved_games_path
    };
    let detected_saved = if saved.trim().is_empty() {
        if cn {
            super::global_config::detection::detect_saved_games_path()
        } else {
            super::global_config::detection::detect_global_saved_games_path()
        }
    } else {
        None
    };
    let cfg = if detected_saved.is_some() {
        super::global_config::mutate_loaded_global_config(state.inner(), &app, |current| {
            let mut changed = false;
            if let Some(path) = detected_saved {
                let saved = if cn {
                    &mut current.cn_saved_games_path
                } else {
                    &mut current.global_saved_games_path
                };
                if saved.trim().is_empty() {
                    *saved = path;
                    changed = true;
                }
            }
            Ok(changed)
        })?;
        state
            .configuration()
            .snapshot()
            .ok_or_else(|| AppError::ConfigReadError("全局配置尚未加载".into()))?
    } else {
        cfg
    };

    let repository = AccountCreationAdapter {
        steam_password: steam_password.as_deref(),
        config: &cfg,
        state: state.inner(),
    };
    let policy = LaunchContextAccountProfilePolicy { config: &cfg };
    AccountCreationService::new(
        &repository,
        state.multi_instance().catalog_leases(),
        state.multi_instance().account_leases(),
        &policy,
        &CurrentUserTokenProtector,
        &SystemTimestampProvider,
    )
    .create(CreateAccountRequest {
        display_name: nickname,
        auth_mode,
        steam_login,
        token,
        allow_pending_token: allow_pending_token.unwrap_or(false),
        region,
        language,
        voice_language: voicelanguage,
    })
}

/// 更新已创建的账号的 Token / 语言 / 区服等字段
#[tauri::command]
pub fn update_account_meta(
    state: tauri::State<'_, SharedState>,
    account_id: String,
    auth_mode: Option<String>,
    token: Option<String>,
    region: Option<String>,
    language: Option<String>,
    voicelanguage: Option<String>,
) -> Result<(), AppError> {
    let cfg = state
        .configuration()
        .snapshot()
        .ok_or_else(|| AppError::ConfigReadError("尚未完成首次配置".to_string()))?;
    let repository = AccountManagerCatalog::new(&cfg);
    let policy = LaunchContextAccountProfilePolicy { config: &cfg };
    AccountProfileService::new(
        &repository,
        state.multi_instance().account_leases(),
        &policy,
        &CurrentUserTokenProtector,
    )
    .update(
        &account_id,
        AccountProfilePatch {
            auth_mode,
            token,
            region,
            language,
            voice_language: voicelanguage,
        },
    )
}

#[tauri::command]
pub fn save_steam_password(
    state: tauri::State<'_, SharedState>,
    account_id: String,
    steam_login: Option<String>,
    password: String,
) -> Result<(), AppError> {
    let _lease = state
        .multi_instance()
        .account_leases()
        .try_acquire(&account_id)?;
    let cfg = state
        .configuration()
        .snapshot()
        .ok_or_else(|| AppError::ConfigReadError("全局配置尚未加载".into()))?;
    let account = AccountManager::load_meta(&cfg.accounts_dir, &account_id)?;
    let login = account
        .steam_login
        .as_deref()
        .filter(|_| account.auth_mode.as_deref() == Some("steam"))
        .ok_or_else(|| AppError::ConfigReadError("请选择 Steam 账号".into()))?;
    let new_login = steam_login.as_deref().unwrap_or(login).trim();
    if new_login.is_empty() || new_login.contains('\0') {
        return Err(AppError::ConfigReadError("请选择 Steam 登录账号".into()));
    }
    if new_login.eq_ignore_ascii_case(login) {
        if password.is_empty() {
            crate::infrastructure::steam_password::read(&cfg.accounts_dir, &account_id, login)?;
            return Ok(());
        }
        return crate::infrastructure::steam_password::save(
            &cfg.accounts_dir,
            &account_id,
            login,
            &password,
        );
    }
    let mut updated = account.clone();
    updated.steam_login = Some(new_login.to_owned());
    crate::infrastructure::steam_password::save(
        &cfg.accounts_dir,
        &account_id,
        new_login,
        &password,
    )?;
    if let Err(error) = AccountManager::save_meta(&cfg.accounts_dir, &updated) {
        crate::infrastructure::steam_password::remove_login(
            &cfg.accounts_dir,
            &account_id,
            new_login,
        )?;
        return Err(error);
    }
    if let Err(error) = crate::infrastructure::steam_password::remove_previous(
        &cfg.accounts_dir,
        &account_id,
        login,
    ) {
        crate::logger::report_background_error(
            "Steam",
            &format!("新登录名已保存，清理旧凭据失败：{error}"),
        );
    }
    Ok(())
}

/// 在共用同一套客户端与 Token 的国际服服务器之间切换。
#[tauri::command]
pub fn update_account_region(
    _app: tauri::AppHandle,
    state: tauri::State<'_, SharedState>,
    account_id: String,
    region: String,
) -> Result<(), AppError> {
    let cfg = state
        .configuration()
        .snapshot()
        .ok_or_else(|| AppError::ConfigReadError("尚未完成首次配置".to_string()))?;
    let repository = AccountManagerCatalog::new(&cfg);
    let mut account = AccountManager::load_meta(&cfg.accounts_dir, &account_id)?;
    account.switch_international_region(&region)?;

    let policy = LaunchContextAccountProfilePolicy { config: &cfg };
    AccountProfileService::new(
        &repository,
        state.multi_instance().account_leases(),
        &policy,
        &CurrentUserTokenProtector,
    )
    .switch_international_region(&account_id, &region)
}

/// 删除账号
#[tauri::command]
pub fn delete_account(
    app: tauri::AppHandle,
    state: tauri::State<'_, SharedState>,
    account_id: String,
) -> Result<(), AppError> {
    let transaction = AccountDeletionTransactionAdapter {
        app: &app,
        state: state.inner(),
    };
    let cleanup = AccountDeletionCleanupAdapter {
        state: state.inner(),
    };
    let outcome = AccountDeletionService::new(
        &transaction,
        &cleanup,
        state.multi_instance().catalog_leases(),
        state.multi_instance().account_leases(),
    )
    .delete(&account_id)?;
    for warning in outcome.warnings {
        log::warn!(
            "账号 {} 已删除，但 {} 的提交后清理失败: {}",
            outcome.account_id,
            warning.component,
            warning.message
        );
    }
    Ok(())
}

/// Synchronizes live window identity and the display name under account leases.
#[tauri::command(async)]
pub fn rename_account(
    state: tauri::State<'_, SharedState>,
    account_id: String,
    new_name: String,
) -> Result<AccountMeta, AppError> {
    let cfg = state
        .configuration()
        .snapshot()
        .ok_or_else(|| AppError::ConfigReadError("尚未完成首次配置".to_string()))?;

    let repository = AccountManagerCatalog::new(&cfg);
    let transaction = AccountRenameAdapter {
        config: &cfg,
        state: state.inner(),
    };
    let renamed = AccountNamingService::new(
        &repository,
        state.multi_instance().catalog_leases(),
        state.multi_instance().account_leases(),
        &transaction,
    )
    .rename(&account_id, &new_name)?;

    // 昵称只影响浏览器 Profile 的可见名称，Profile 目录始终由稳定 account_id 决定。
    // 同步失败不影响改名结果，只记录警告；未用浏览器的账号不会被创建出 Profile。
    if let Err(error) = crate::commands::browser::sync_browser_profile_name(&cfg, &renamed.id) {
        log::warn!(
            "账号 {} 昵称已更新，但浏览器 Profile 名称同步失败: {}",
            renamed.id,
            error
        );
    }
    Ok(renamed)
}

fn persist_account_mod_configuration(
    cfg: &GlobalConfig,
    meta: AccountMeta,
) -> Result<AccountMeta, AppError> {
    let context = LaunchContext::for_account(cfg, &meta, ContextPurpose::LaunchGame)?;

    let account_dir = AccountManager::account_dir_checked(&cfg.accounts_dir, &meta.id)?;
    let pending = stage_account_directory(&account_dir)?;
    let update_result = (|| -> Result<(), AppError> {
        if context.auth_mode == AuthMode::BattleNet && meta.initialized {
            let snapshot = resolve_account_runtime_snapshot(
                &pending.staged_root,
                &meta,
                context.installation.edition,
            )?;
            update_mod_args(
                &snapshot.bnet_directory.join("Battle.net.config"),
                context.edition.battle_net_config_game_key,
                &meta.mod_args,
            )?;
        }
        write_account_meta_to_directory(&pending.staged_root, &meta)
    })();
    if let Err(error) = update_result {
        pending.discard();
        return Err(error);
    }
    pending.commit()?;

    Ok(meta)
}

/// 新增一条 Mod 胶囊配置。完全相同的配置会被安全跳过，而不是作为错误返回。
pub(crate) fn update_account_mods_inner(
    state: &SharedState,
    account_id: String,
    active_mod: String,
    mod_list: Vec<String>,
) -> Result<AccountMeta, AppError> {
    let cfg = state
        .configuration()
        .snapshot()
        .ok_or_else(|| AppError::ConfigReadError("尚未完成首次配置".to_string()))?;
    let repository = AccountManagerCatalog::new(&cfg);
    AccountModService::new(&repository, state.multi_instance().account_leases()).replace(
        &account_id,
        active_mod,
        mod_list,
    )
}

/// Persists a Mod selection while the caller owns the account operation lease.
/// Cross-account transactions use this entry point so they can reserve the
/// complete account set before changing the first profile.
pub(crate) fn update_account_mods_with_lease_held(
    config: &GlobalConfig,
    mut account: AccountMeta,
    active_mod: String,
    mod_list: Vec<String>,
) -> Result<AccountMeta, AppError> {
    account.replace_mod_configurations(active_mod, mod_list);
    let mut account = persist_account_mod_configuration(config, account)?;
    account.token = None;
    Ok(account)
}

/// 标记账号已自定义过设置（用于前端引导提示）
#[tauri::command]
pub fn mark_settings_customized(
    state: tauri::State<'_, SharedState>,
    account_id: String,
) -> Result<(), AppError> {
    let cfg = state
        .configuration()
        .snapshot()
        .ok_or_else(|| AppError::ConfigReadError("尚未完成首次配置".to_string()))?;
    let repository = AccountManagerCatalog::new(&cfg);
    AccountSettingsPreferenceService::new(&repository, state.multi_instance().account_leases())
        .set_customized(&account_id, true)
}

/// 设置账号是否使用独立 Settings.json 覆盖系统游戏配置
#[tauri::command]
pub fn set_settings_customized(
    state: tauri::State<'_, SharedState>,
    account_id: String,
    customized: bool,
) -> Result<(), AppError> {
    let cfg = state
        .configuration()
        .snapshot()
        .ok_or_else(|| AppError::ConfigReadError("尚未完成首次配置".to_string()))?;
    let repository = AccountManagerCatalog::new(&cfg);
    AccountSettingsPreferenceService::new(&repository, state.multi_instance().account_leases())
        .set_or_initialize(&account_id, customized, |account| {
            crate::commands::settings::initialize_account_snapshot(state.inner(), &cfg, account)
        })
}

/// 设置账号的窗口位置（持久化到 account.json）
#[tauri::command]
pub fn set_account_window_position(
    _app: tauri::AppHandle,
    state: tauri::State<'_, SharedState>,
    account_id: String,
    window_x: Option<i32>,
    window_y: Option<i32>,
) -> Result<AccountMeta, AppError> {
    let cfg = state
        .configuration()
        .snapshot()
        .ok_or_else(|| AppError::ConfigReadError("尚未完成首次配置".to_string()))?;

    let repository = AccountManagerCatalog::new(&cfg);
    AccountPositionService::new(&repository, state.multi_instance().account_leases())
        .set_window_position(&account_id, window_x, window_y)
}

/// 保存账号的位置胶囊库与主界面默认选择，并同步旧版 window_x/window_y 字段。
#[tauri::command]
pub fn update_account_positions(
    _app: tauri::AppHandle,
    state: tauri::State<'_, SharedState>,
    account_id: String,
    active_position_id: Option<String>,
    position_presets: Vec<WindowPositionPreset>,
) -> Result<AccountMeta, AppError> {
    let cfg = state
        .configuration()
        .snapshot()
        .ok_or_else(|| AppError::ConfigReadError("尚未完成首次配置".to_string()))?;
    let mut candidate = AccountManager::load_meta(&cfg.accounts_dir, &account_id)?;
    candidate
        .replace_position_presets(active_position_id.clone(), position_presets.clone())
        .map_err(|error| AppError::ConfigWriteError(error.to_string()))?;

    let repository = AccountManagerCatalog::new(&cfg);
    AccountPositionService::new(&repository, state.multi_instance().account_leases())
        .replace_positions(&account_id, active_position_id, position_presets)
}

/// 初始化/重新初始化完成后：杀战网、清空 UnifiedAuth 注册表
fn cleanup_after_snapshot(
    processes: &crate::infrastructure::process::BattleNetProcesses,
) -> Result<(), AppError> {
    processes.close().map_err(AppError::Unknown)?;
    clear_auth_registry_unlocked()
}

struct BnetInitializationTransactionAdapter<'a> {
    app: &'a tauri::AppHandle,
    state: &'a SharedState,
}

impl AccountInitializationTransaction for BnetInitializationTransactionAdapter<'_> {
    fn execute(
        &self,
        account_id: &str,
        kind: AccountInitializationKind,
        cancellation_ticket: CancellationTicket,
    ) -> Result<(), AppError> {
        run_bnet_initialization_transaction(
            self.app,
            self.state,
            account_id,
            kind,
            cancellation_ticket,
        )
    }
}

fn map_task_runtime_error(error: TaskRuntimeError) -> AppError {
    AppError::Unknown(error.to_string())
}

async fn execute_initialization_task(
    app: tauri::AppHandle,
    state: SharedState,
    account_id: String,
    kind: AccountInitializationKind,
    cancellation_ticket: CancellationTicket,
    retry_of: Option<u64>,
) -> Result<(), AppError> {
    let task_kind = match kind {
        AccountInitializationKind::New => "account-initialize",
        AccountInitializationKind::Reinitialize => "account-reinitialize",
    };
    let mut request = TaskRequest::new(task_kind)
        .for_subject(&account_id)
        .with_conflict_key(format!("account:{account_id}"))
        .with_cancel_hook({
            let cancel_state = state.clone();
            move || {
                cancel_state
                    .multi_instance()
                    .facade()
                    .cancel(cancellation_ticket);
            }
        })
        .with_initial_status("queued", "账号初始化任务已排队");
    if let Some(retry_of) = retry_of {
        request = request.with_retry_of(retry_of);
    }
    let task = state
        .tasks()
        .begin(request)
        .map_err(map_task_runtime_error)?;
    crate::logger::log_msg(
        "INFO",
        "Task",
        &format!("账号初始化已登记为统一任务 {}", task.task_id()),
    );
    let _ = task.update(5, "preflight", "正在检查账号与客户端环境");

    let completion_state = state.clone();
    let result = tokio::task::spawn_blocking(move || {
        let transaction = BnetInitializationTransactionAdapter {
            app: &app,
            state: &state,
        };
        let result = AccountInitializationService::new(
            &transaction,
            state.multi_instance().account_leases(),
        )
        .execute(&account_id, kind, cancellation_ticket);
        let cancellation_requested = task.cancellation_requested();
        match &result {
            Ok(()) => {
                let _ = task.succeed("账号初始化完成");
            }
            Err(error) if cancellation_requested => {
                let _ = task.cancelled(&error.to_string());
            }
            Err(error) => {
                let _ = task.fail("account-initialization-failed", &error.to_string());
            }
        }
        result
    })
    .await
    .map_err(|error| AppError::Unknown(format!("账号初始化任务异常退出: {error}")))?;
    completion_state
        .multi_instance()
        .facade()
        .complete(cancellation_ticket);
    result
}

/// 首次初始化 Battle.net 账号。
#[tauri::command]
pub async fn initialize_bnet_account(
    app: tauri::AppHandle,
    state: tauri::State<'_, SharedState>,
    account_id: String,
) -> Result<(), AppError> {
    let cancellation_ticket = state.multi_instance().facade().cancellation_ticket();
    execute_initialization_task(
        app,
        state.inner().clone(),
        account_id,
        AccountInitializationKind::New,
        cancellation_ticket,
        None,
    )
    .await
}

/// 重新初始化账号；Battle.net 账号复用与首次初始化完全相同的宿主事务。
#[tauri::command]
pub async fn reinitialize_account(
    app: tauri::AppHandle,
    state: tauri::State<'_, SharedState>,
    account_id: String,
) -> Result<(), AppError> {
    let cancellation_ticket = state.multi_instance().facade().cancellation_ticket();
    execute_initialization_task(
        app,
        state.inner().clone(),
        account_id,
        AccountInitializationKind::Reinitialize,
        cancellation_ticket,
        None,
    )
    .await
}

pub(crate) async fn retry_account_initialization(
    app: tauri::AppHandle,
    state: tauri::State<'_, SharedState>,
    account_id: String,
    retry_of: u64,
    reinitialize: bool,
) -> Result<(), AppError> {
    let cancellation_ticket = state.multi_instance().facade().cancellation_ticket();
    execute_initialization_task(
        app,
        state.inner().clone(),
        account_id,
        if reinitialize {
            AccountInitializationKind::Reinitialize
        } else {
            AccountInitializationKind::New
        },
        cancellation_ticket,
        Some(retry_of),
    )
    .await
}

fn run_bnet_initialization_transaction(
    app: &tauri::AppHandle,
    state: &SharedState,
    account_id: &str,
    kind: AccountInitializationKind,
    cancellation_ticket: CancellationTicket,
) -> Result<(), AppError> {
    crate::commands::global_config::detection::repair_auxiliary_path(state, app, false)?;
    // 只取得不可变配置快照，不能让最长 600 秒的登录等待阻塞设置写入。
    let cfg = state
        .configuration()
        .snapshot()
        .ok_or_else(|| AppError::ConfigReadError("尚未完成首次配置".to_string()))?;

    // Initialization owns only its generation snapshot. It must never clear the
    // shared launch flag before acquiring the host lease, otherwise a rejected
    // concurrent initialization can resurrect a launch the user just cancelled.
    let is_cancelled = || {
        state
            .multi_instance()
            .facade()
            .is_cancelled(cancellation_ticket)
    };
    if is_cancelled() {
        return Err(AppError::Unknown("账号初始化已取消".to_string()));
    }

    let account_dir = AccountManager::account_dir_checked(&cfg.accounts_dir, account_id)?;
    let mut meta = AccountManager::load_meta(&cfg.accounts_dir, account_id)?;
    let auth_mode = AuthMode::parse(meta.auth_mode.as_deref())?;

    let emit = |step: &str, status: &str, message: &str| {
        crate::logger::log_msg(
            "INFO",
            "AccountInit",
            &format!("[Account {account_id}] [{step}] [{status}]: {message}"),
        );
        let _ = app.emit(
            "launch-progress",
            crate::infrastructure::system::LaunchProgress::new(account_id, step, status, message),
        );
    };

    if auth_mode == AuthMode::Token {
        if kind == AccountInitializationKind::New {
            return Err(AppError::ConfigReadError(
                "Token 账号不能调用 Battle.net 初始化事务".to_string(),
            ));
        }
        LaunchContext::for_account(&cfg, &meta, ContextPurpose::LaunchGame)?;
        meta.initialized = true;
        meta.last_reset_at = Some(chrono::Utc::now().to_rfc3339());
        AccountManager::save_meta(&cfg.accounts_dir, &meta)?;
        emit("done", "ok", "Token 账号初始化状态已刷新");
        return Ok(());
    }

    // 在取得主机租约前完成路径与客户端版本预检，避免错误配置长期占用共享环境。
    LaunchContext::for_account(&cfg, &meta, ContextPurpose::BattleNetOnly)?;

    if kind == AccountInitializationKind::New && meta.initialized {
        return Err(AppError::ConfigReadError(format!(
            "账号 {account_id} 已初始化，拒绝重复执行首次初始化"
        )));
    }

    let _host_runtime_lease = HostRuntimeLease::try_acquire(state.as_ref())?;

    // 主机租约取得后重新读取并解析，只使用第二份上下文，消除等待期间的 TOCTOU。
    meta = AccountManager::load_meta(&cfg.accounts_dir, account_id)?;
    if AuthMode::parse(meta.auth_mode.as_deref())? != AuthMode::BattleNet {
        return Err(AppError::ConfigReadError(
            "账号认证方式在初始化期间发生变化".to_string(),
        ));
    }
    let context = LaunchContext::for_account(&cfg, &meta, ContextPurpose::BattleNetOnly)?;
    let effective_kind = if kind == AccountInitializationKind::Reinitialize && !meta.initialized {
        AccountInitializationKind::New
    } else {
        kind
    };
    let battle_net_path = context.battle_net_executable()?.to_path_buf();

    let processes = crate::infrastructure::process::BattleNetProcesses::new(
        &battle_net_path,
        &cfg.program_data_agent_path,
    );
    let mut restore_started = false;
    let mut login_receipt = None;
    let primary_result = (|| -> Result<PendingAccountSnapshot, AppError> {
        emit("clean", "running", "正在清理 Battle.net 与 Agent 进程");
        processes.close().map_err(AppError::Unknown)?;
        std::thread::sleep(std::time::Duration::from_millis(500));
        emit("clean", "ok", "共享进程环境已清理");

        if !cfg.browser_path.is_empty() && !cfg.browser_type.is_empty() {
            emit("browser", "running", "正在启动该账号的独立浏览器配置");
            match super::browser::open_profile_window(
                &cfg,
                &cfg.browser_path,
                account_id,
                None,
                true,
            ) {
                Ok(receipt) => {
                    login_receipt = receipt;
                    emit("browser", "ok", "浏览器已启动");
                }
                Err(error) => {
                    emit(
                        "browser",
                        "error",
                        &format!("浏览器启动失败，不影响 Battle.net 登录: {error}"),
                    );
                }
            }
        } else {
            emit("browser", "ok", "未配置登录辅助浏览器，已跳过");
        }

        if is_cancelled() {
            return Err(AppError::Unknown("账号初始化已取消".to_string()));
        }

        emit("restore", "running", "正在准备账号专属 Battle.net 配置");
        restore_started = true;
        restore_account_to_system(&account_dir, &cfg, &meta, &context, effective_kind)?;
        emit("restore", "ok", "账号配置已精确恢复");

        emit("registry", "running", "正在清空旧 UnifiedAuth 认证状态");
        clear_auth_registry_unlocked()?;
        emit("registry", "ok", "旧认证状态已清空");

        if is_cancelled() {
            return Err(AppError::Unknown("账号初始化已取消".to_string()));
        }

        emit(
            "launch",
            "running",
            "正在启动账号所属版本的 Battle.net 客户端",
        );
        std::process::Command::new(&battle_net_path)
            .spawn()
            .map_err(|error| {
                AppError::FileError(format!(
                    "启动 Battle.net 失败（{}）: {error}",
                    battle_net_path.display()
                ))
            })?;
        crate::infrastructure::system::bring_bnet_to_foreground();
        emit("launch", "ok", "Battle.net 已启动，请完成登录");

        emit("login", "running", "正在等待 Battle.net 登录完成");
        let mut logged_in = false;
        for elapsed in 1..=BNET_INITIALIZATION_LOGIN_TIMEOUT_SECS {
            std::thread::sleep(std::time::Duration::from_secs(1));
            if is_cancelled() {
                emit("login", "error", "账号初始化已取消");
                return Err(AppError::Unknown("账号初始化已取消".to_string()));
            }

            if processes.count_clients().map_err(AppError::Unknown)? >= 7 {
                logged_in = true;
                break;
            }
            if elapsed % 5 == 0 {
                emit(
                    "login",
                    "running",
                    &format!("等待 Battle.net 登录中（{elapsed}s）"),
                );
            }
        }
        if !logged_in {
            emit(
                "login",
                "error",
                &format!("等待登录超时（{BNET_INITIALIZATION_LOGIN_TIMEOUT_SECS} 秒）"),
            );
            return Err(AppError::LoginTimeout(
                BNET_INITIALIZATION_LOGIN_TIMEOUT_SECS,
            ));
        }
        emit("login", "ok", "已检测到登录完成");

        emit("snapshot", "running", "正在采集账号认证快照");
        let pending = stage_account_snapshot(&cfg, account_id, &context)?;
        if is_cancelled() {
            pending.discard();
            return Err(AppError::Unknown("账号初始化已取消".to_string()));
        }
        emit("snapshot", "ok", "完整账号状态已暂存并校验");
        Ok(pending)
    })();

    // 成功、失败、取消都在租约释放前收尾，避免认证状态泄漏给下一个账号。
    let cleanup_result = if restore_started {
        cleanup_after_snapshot(&processes)
    } else {
        Ok(())
    };
    if let Some(receipt) = login_receipt {
        crate::infrastructure::login_window::close(&receipt);
    }

    let result = match (primary_result, cleanup_result) {
        (Ok(pending), Ok(())) => {
            if is_cancelled() {
                pending.discard();
                Err(AppError::Unknown("账号初始化已取消".to_string()))
            } else {
                // 从这里开始视为不可取消提交；认证快照与 account.json 一次生效。
                pending.commit()
            }
        }
        (Err(primary), Ok(())) => Err(primary),
        (Ok(pending), Err(cleanup)) => {
            pending.discard();
            Err(cleanup)
        }
        (Err(primary), Err(cleanup)) => Err(AppError::Unknown(format!(
            "账号初始化失败: {primary}；清理共享认证状态也失败: {cleanup}"
        ))),
    };

    match &result {
        Ok(()) => emit("done", "ok", "账号初始化事务已完成"),
        Err(error) => emit("done", "error", &format!("账号初始化失败: {error}")),
    }
    result
}

#[tauri::command]
pub fn focus_game_window(
    state: tauri::State<'_, SharedState>,
    account_id: String,
) -> Result<(), AppError> {
    let cfg = state
        .configuration()
        .snapshot()
        .ok_or_else(|| AppError::ConfigReadError("尚未完成首次配置".to_string()))?;
    let meta = AccountManager::load_meta(&cfg.accounts_dir, &account_id)?;
    let title = if meta.display_name.is_empty() {
        &meta.id
    } else {
        &meta.display_name
    };
    let windows = crate::infrastructure::system::SystemGameWindowPort;
    state
        .multi_instance()
        .facade()
        .focus_account_window(&windows, &account_id, title)
        .ok_or_else(|| AppError::Unknown("未找到该账号的游戏窗口，请刷新状态后重试".to_string()))?;
    Ok(())
}

#[tauri::command]
pub fn move_game_window(
    state: tauri::State<'_, SharedState>,
    account_id: String,
) -> Result<(), AppError> {
    let cfg = state
        .configuration()
        .snapshot()
        .ok_or_else(|| AppError::ConfigReadError("尚未完成首次配置".to_string()))?;

    let meta = AccountManager::load_meta(&cfg.accounts_dir, &account_id)?;
    if meta.window_x.is_none() && meta.window_y.is_none() {
        return Ok(());
    }

    let x = meta.window_x.unwrap_or(0);
    let y = meta.window_y.unwrap_or(0);

    let display = if meta.display_name.is_empty() {
        &meta.id
    } else {
        &meta.display_name
    };
    let windows = crate::infrastructure::system::SystemGameWindowPort;
    let facade = state.multi_instance().facade();
    facade.move_account_window(&windows, &account_id, display, WindowPosition { x, y });
    Ok(())
}
