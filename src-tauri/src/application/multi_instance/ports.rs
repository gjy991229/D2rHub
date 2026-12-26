use std::collections::HashMap;
use std::path::PathBuf;

use serde_json::Value;

use crate::domain::account::AccountMeta;
use crate::domain::config::GlobalConfig;
use crate::error::AppError;

use super::instances::RunningInstance;
use super::{AccountInitializationKind, CancellationTicket};

#[derive(Debug, serde::Serialize)]
pub struct AccountListing {
    pub accounts: Vec<AccountMeta>,
    /// Entries that could not be read. Never send paths or raw account files to the UI.
    pub skipped: usize,
}

pub trait AccountCatalog: Send + Sync {
    fn list(&self) -> Result<AccountListing, AppError>;

    fn get(&self, account_id: &str) -> Result<AccountMeta, AppError> {
        Err(AppError::AccountNotFound(account_id.to_string()))
    }
}

/// Mutable persistence boundary used by core account use cases.
///
/// Capability modules receive read-only account ports; mutation stays behind
/// application services that also own lifecycle leases and rollback policy.
pub trait AccountRepository: Send + Sync {
    fn load(&self, account_id: &str) -> Result<AccountMeta, AppError>;
    fn save(&self, account: &AccountMeta) -> Result<(), AppError>;
}

/// Persistence checks required before an account may opt into its private
/// `Settings.json` snapshot.
pub trait AccountSettingsPreferenceRepository: AccountRepository {
    /// Only a missing file returns false. An unreadable or invalid file is an error.
    fn has_complete_snapshot(&self, account_id: &str) -> Result<bool, AppError>;
}

pub type GameSettings = HashMap<String, Value>;

pub trait AccountGameSettingsRepository: AccountRepository {
    fn read_account_settings(&self, account_id: &str) -> Result<GameSettings, AppError>;
    fn read_system_settings_required(
        &self,
        account: &AccountMeta,
    ) -> Result<GameSettings, AppError>;
    fn read_system_settings_optional(
        &self,
        account: &AccountMeta,
    ) -> Result<GameSettings, AppError>;
    fn save_account_settings(
        &self,
        account: &AccountMeta,
        settings: &GameSettings,
    ) -> Result<(), AppError>;
    fn snapshot_system_settings(&self, account: &AccountMeta) -> Result<GameSettings, AppError>;
}

/// Atomic persistence boundary for account metadata plus any edition-specific
/// Battle.net runtime snapshot that mirrors Mod arguments.
pub trait AccountModRepository: AccountRepository {
    fn save_mod_configuration(&self, account: AccountMeta) -> Result<AccountMeta, AppError>;
}

pub trait AccountNameRepository: AccountRepository {
    fn ensure_display_name_available(
        &self,
        requested_name: &str,
        excluded_account_id: Option<&str>,
    ) -> Result<(), AppError>;
}

/// Coordinates persisted display names with verified live window
/// identity. The caller owns catalog/account leases; the adapter owns rollback.
pub trait AccountRenameTransaction: Send + Sync {
    fn commit(&self, original: &AccountMeta, renamed: &AccountMeta) -> Result<(), AppError>;
}

pub trait AccountCreationRepository: AccountNameRepository {
    fn next_account_id(&self) -> String;
    fn create(&self, account: &AccountMeta) -> Result<(), AppError>;
}

/// Recoverable account directory plus global-reference deletion transaction.
/// The implementation commits or rolls back both resources as one operation
/// and returns the persisted account identity that was actually removed.
pub trait AccountDeletionTransaction: Send + Sync {
    fn delete(&self, requested_account_id: &str) -> Result<String, AppError>;
}

/// Best-effort post-commit cleanup owned by concrete platform/capability
/// adapters. Failures are diagnostic warnings and cannot resurrect an already
/// committed account deletion.
pub trait AccountDeletionCleanupPort: Send + Sync {
    fn remove_browser_profiles(&self, account_id: &str) -> Result<(), String>;
    fn remove_runtime_instance(&self, account_id: &str);
    fn notify_account_removed(&self, account_id: &str) -> Vec<(String, String)>;
}

/// Blocking platform transaction used for account initialization/reset. The
/// caller owns the account lease; the adapter owns host-wide Battle.net and
/// registry serialization plus cancellation checkpoints.
pub trait AccountInitializationTransaction: Send + Sync {
    fn execute(
        &self,
        account_id: &str,
        kind: AccountInitializationKind,
        cancellation_ticket: CancellationTicket,
    ) -> Result<(), AppError>;
}

/// Live runtime facts needed by account queries.
///
/// The port deliberately owns process verification as well as registry access: the application
/// service must not depend on `sysinfo`, Tauri state, or the concrete in-memory registry.
pub trait AccountRuntimePort: Send + Sync {
    fn registered_pid(&self, account_id: &str) -> Option<u32>;

    fn is_expected_game_process(
        &self,
        config: &GlobalConfig,
        account: &AccountMeta,
        pid: u32,
    ) -> bool;

    fn remove_if_pid(&self, account_id: &str, pid: u32) -> bool;
}

/// Read-only view of live multi-instance state exposed to capability modules.
/// Registry mutation remains an adapter concern owned by core launch/recovery use cases.
pub trait InstanceStatusPort: Send + Sync {
    fn find(&self, account_id: &str) -> Option<RunningInstance>;
    fn list(&self) -> Vec<RunningInstance>;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GameWindowIdentity {
    pub title: String,
    pub executable: PathBuf,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
/// Physical desktop position of the visible frame. Reads and moves use the
/// same coordinate space; native invisible-border compensation stays in the adapter.
pub struct WindowPosition {
    pub x: i32,
    pub y: i32,
}

pub trait GameWindowPort: Send + Sync {
    fn find_unique_process(&self, identity: &GameWindowIdentity) -> Option<u32>;
    fn rename(&self, pid: u32, title: &str);
    fn move_to(&self, pid: u32, position: WindowPosition) -> bool;
    fn move_by_title_compat(&self, title: &str, position: WindowPosition) -> bool;
    fn position(&self, pid: u32) -> Option<WindowPosition>;
    fn set_taskbar_identity(&self, pid: u32, app_id: &str) -> Result<(), String>;
    fn focus_by_pid(&self, pid: u32) -> bool;
    fn focus_by_title_compat(&self, title: &str) -> bool;
}
