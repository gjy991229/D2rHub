use super::{
    AccountManager, AccountMeta, AppError, Deserialize, GlobalConfig, Path, PathBuf, Serialize,
};

pub(super) fn path_exists(path: &Path) -> Result<bool, AppError> {
    match std::fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(AppError::FileError(format!(
            "检查路径 {} 失败: {}",
            path.display(),
            error
        ))),
    }
}

pub(crate) fn remove_path_if_exists(path: &Path) -> Result<(), AppError> {
    let metadata = match std::fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => {
            return Err(AppError::FileError(format!(
                "检查待清理路径 {} 失败: {}",
                path.display(),
                error
            )));
        }
    };

    let result = if metadata.file_type().is_dir() {
        std::fs::remove_dir_all(path)
    } else {
        std::fs::remove_file(path)
    };
    result.map_err(|error| {
        AppError::FileError(format!("清理路径 {} 失败: {}", path.display(), error))
    })
}

pub(crate) fn sibling_with_suffix(path: &Path, suffix: &str) -> Result<PathBuf, AppError> {
    let mut file_name = path
        .file_name()
        .ok_or_else(|| AppError::FileError(format!("路径缺少文件名: {}", path.display())))?
        .to_os_string();
    file_name.push(suffix);
    Ok(path.with_file_name(file_name))
}

const ACCOUNT_DELETION_JOURNAL_SCHEMA: u32 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum AccountDeletionPhase {
    Prepared,
    Committed,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct AccountDeletionJournal {
    schema_version: u32,
    account_id: String,
    pub(super) phase: AccountDeletionPhase,
    had_configuration_references: bool,
}

pub(super) struct StagedAccountDeletion {
    account_dir: PathBuf,
    pub(super) staged_dir: PathBuf,
    pub(super) journal_path: PathBuf,
    pub(super) journal: AccountDeletionJournal,
}

pub(super) fn config_references_account(config: &GlobalConfig, account_id: &str) -> bool {
    config
        .rune_audio_target_account
        .trim()
        .eq_ignore_ascii_case(account_id)
        || config
            .keep_battle_net_account_id
            .as_deref()
            .is_some_and(|id| id.trim().eq_ignore_ascii_case(account_id))
        || config.launch_groups.iter().any(|group| {
            group
                .account_ids
                .iter()
                .any(|member_id| member_id.eq_ignore_ascii_case(account_id))
                || group
                    .members
                    .iter()
                    .any(|member| member.account_id.eq_ignore_ascii_case(account_id))
        })
}

fn account_deletion_journal_path(account_dir: &Path) -> Result<PathBuf, AppError> {
    sibling_with_suffix(account_dir, ".delete.json")
}

fn write_account_deletion_journal(
    journal_path: &Path,
    journal: &AccountDeletionJournal,
) -> Result<(), AppError> {
    let temporary = sibling_with_suffix(journal_path, ".tmp")?;
    let backup = sibling_with_suffix(journal_path, ".bak")?;
    remove_path_if_exists(&temporary)?;
    let bytes = serde_json::to_vec_pretty(journal)?;
    std::fs::write(&temporary, bytes).map_err(|error| {
        AppError::FileError(format!(
            "写入账号删除事务 {} 失败: {}",
            temporary.display(),
            error
        ))
    })?;
    std::fs::OpenOptions::new()
        .write(true)
        .open(&temporary)
        .and_then(|file| file.sync_all())
        .map_err(|error| {
            AppError::FileError(format!(
                "同步账号删除事务 {} 失败: {}",
                temporary.display(),
                error
            ))
        })?;
    replace_path_with_backup(&temporary, journal_path, &backup)
}

fn cleanup_account_deletion_journal(journal_path: &Path) -> Result<(), AppError> {
    remove_path_if_exists(journal_path)?;
    remove_path_if_exists(&sibling_with_suffix(journal_path, ".tmp")?)?;
    remove_path_if_exists(&sibling_with_suffix(journal_path, ".bak")?)
}

/// Prepares a recoverable account deletion while the configuration transaction
/// is held. The journal lets startup distinguish rollback from committed cleanup.
pub(super) fn stage_account_directory_for_deletion(
    account_dir: &Path,
    account_id: &str,
    had_configuration_references: bool,
) -> Result<StagedAccountDeletion, AppError> {
    let temporary = sibling_with_suffix(account_dir, ".tmp")?;
    let backup = sibling_with_suffix(account_dir, ".bak")?;
    let staged_deletion = sibling_with_suffix(account_dir, ".deleting")?;
    let journal_path = account_deletion_journal_path(account_dir)?;
    remove_path_if_exists(&temporary)?;
    remove_path_if_exists(&backup)?;
    if path_exists(&staged_deletion)? {
        return Err(AppError::FileError(format!(
            "账号存在未完成的删除事务，请重启 D2RHub 自动恢复后重试: {}",
            staged_deletion.display()
        )));
    }
    if path_exists(&journal_path)? {
        cleanup_account_deletion_journal(&journal_path)?;
    }
    let journal = AccountDeletionJournal {
        schema_version: ACCOUNT_DELETION_JOURNAL_SCHEMA,
        account_id: account_id.to_string(),
        phase: AccountDeletionPhase::Prepared,
        had_configuration_references,
    };
    write_account_deletion_journal(&journal_path, &journal)?;
    if let Err(error) = std::fs::rename(account_dir, &staged_deletion) {
        let _ = cleanup_account_deletion_journal(&journal_path);
        return Err(AppError::FileError(format!(
            "暂存待删除账号 {} 失败: {}",
            account_dir.display(),
            error
        )));
    }
    Ok(StagedAccountDeletion {
        account_dir: account_dir.to_path_buf(),
        staged_dir: staged_deletion,
        journal_path,
        journal,
    })
}

pub(super) fn mark_account_deletion_committed(
    staged_deletion: &mut StagedAccountDeletion,
) -> Result<(), AppError> {
    staged_deletion.journal.phase = AccountDeletionPhase::Committed;
    write_account_deletion_journal(&staged_deletion.journal_path, &staged_deletion.journal)
}

pub(super) struct AccountDeletionCompletion {
    pub(super) should_retire_account_id: bool,
    pub(super) result: Result<(), AppError>,
}

pub(super) fn complete_staged_account_deletion_after_config_commit(
    staged_deletion: &mut StagedAccountDeletion,
) -> AccountDeletionCompletion {
    match mark_account_deletion_committed(staged_deletion) {
        Ok(()) => AccountDeletionCompletion {
            should_retire_account_id: true,
            result: finalize_staged_account_deletion(staged_deletion).map_err(|error| {
                AppError::FileError(format!(
                    "账号配置已提交，但目录清理尚未完成；数据保留在删除事务中，重启 D2RHub 将自动继续: {error}"
                ))
            }),
        },
        Err(error) if !staged_deletion.journal.had_configuration_references => {
            AccountDeletionCompletion {
                should_retire_account_id: false,
                result: Err(rollback_staged_account_deletion(staged_deletion, error)),
            }
        }
        Err(error) => AccountDeletionCompletion {
            should_retire_account_id: true,
            result: Err(AppError::FileError(format!(
                "账号配置已提交，但删除事务标记写入失败；已保留完整账号目录，重启 D2RHub 将根据配置自动恢复: {error}"
            ))),
        },
    }
}

fn finalize_staged_account_deletion(
    staged_deletion: &StagedAccountDeletion,
) -> Result<(), AppError> {
    remove_path_if_exists(&staged_deletion.staged_dir)?;
    if let Err(error) = cleanup_account_deletion_journal(&staged_deletion.journal_path) {
        crate::logger::log_msg(
            "WARN",
            "AccountDelete",
            &format!("账号目录已删除，但事务日志清理失败，将在下次启动重试: {error}"),
        );
    }
    Ok(())
}

pub(super) fn restore_staged_account_deletion(
    staged_deletion: &StagedAccountDeletion,
) -> Result<(), AppError> {
    if path_exists(&staged_deletion.account_dir)? {
        return Err(AppError::FileError(format!(
            "账号删除恢复冲突：正式目录 {} 与暂存目录 {} 同时存在，已保留两者和事务日志等待人工检查",
            staged_deletion.account_dir.display(),
            staged_deletion.staged_dir.display()
        )));
    }
    if !path_exists(&staged_deletion.staged_dir)? {
        return Err(AppError::FileError(format!(
            "待恢复的账号删除暂存目录不存在: {}",
            staged_deletion.staged_dir.display()
        )));
    }
    std::fs::rename(&staged_deletion.staged_dir, &staged_deletion.account_dir).map_err(
        |error| {
            AppError::FileError(format!(
                "恢复待删除账号 {} 失败: {}",
                staged_deletion.account_dir.display(),
                error
            ))
        },
    )?;
    cleanup_account_deletion_journal(&staged_deletion.journal_path)
}

pub(super) fn rollback_staged_account_deletion(
    staged_deletion: &StagedAccountDeletion,
    original_error: AppError,
) -> AppError {
    match restore_staged_account_deletion(staged_deletion) {
        Ok(()) => original_error,
        Err(rollback_error) => AppError::FileError(format!(
            "账号删除事务失败: {original_error}；恢复账号目录也失败: {rollback_error}"
        )),
    }
}

#[cfg(test)]
pub(super) fn remove_account_directory_without_resurrection(
    account_dir: &Path,
    account_id: &str,
) -> Result<(), AppError> {
    let mut staged_deletion = stage_account_directory_for_deletion(account_dir, account_id, false)?;
    mark_account_deletion_committed(&mut staged_deletion)?;
    finalize_staged_account_deletion(&staged_deletion)
}

pub(crate) fn recover_interrupted_replacement(target: &Path) -> Result<(), AppError> {
    if path_exists(target)? {
        return Ok(());
    }
    let backup = sibling_with_suffix(target, ".bak")?;
    let staged = sibling_with_suffix(target, ".tmp")?;
    // `.tmp` 同时存在时可能是另一个线程正在两次 rename 之间；只在无活动暂存时恢复。
    if path_exists(&backup)? && !path_exists(&staged)? {
        std::fs::rename(&backup, target).map_err(|error| {
            AppError::FileError(format!(
                "恢复中断事务失败，无法将 {} 还原到 {}: {}",
                backup.display(),
                target.display(),
                error
            ))
        })?;
    }
    Ok(())
}

pub(super) fn recover_interrupted_account_directories(accounts_dir: &Path) {
    let Ok(entries) = std::fs::read_dir(accounts_dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        let Some(account_id) = name.strip_suffix(".bak") else {
            continue;
        };
        if !AccountManager::is_valid_account_id(account_id) {
            continue;
        }
        let target = accounts_dir.join(account_id);
        let staged = accounts_dir.join(format!("{account_id}.tmp"));
        if target.exists() || staged.exists() || !entry.path().is_dir() {
            continue;
        }
        if let Err(error) = std::fs::rename(entry.path(), &target) {
            crate::logger::log_msg(
                "WARN",
                "AccountSnapshot",
                &format!("恢复账号目录 {} 失败: {error}", target.display()),
            );
        }
    }
}

fn load_account_deletion_journal(
    journal_path: &Path,
    expected_account_id: &str,
) -> Result<AccountDeletionJournal, AppError> {
    let candidates = [
        journal_path.to_path_buf(),
        sibling_with_suffix(journal_path, ".tmp")?,
        sibling_with_suffix(journal_path, ".bak")?,
    ];
    let mut failures = Vec::new();
    for candidate in candidates {
        if !path_exists(&candidate)? {
            continue;
        }
        let parsed = std::fs::read(&candidate)
            .map_err(|error| error.to_string())
            .and_then(|bytes| {
                serde_json::from_slice::<AccountDeletionJournal>(&bytes)
                    .map_err(|error| error.to_string())
            });
        match parsed {
            Ok(journal)
                if journal.schema_version == ACCOUNT_DELETION_JOURNAL_SCHEMA
                    && journal.account_id == expected_account_id =>
            {
                return Ok(journal);
            }
            Ok(_) => failures.push(format!("{}: schema 或账号 ID 不匹配", candidate.display())),
            Err(error) => failures.push(format!("{}: {error}", candidate.display())),
        }
    }
    Err(AppError::ConfigReadError(format!(
        "账号删除事务没有可用日志候选: {}",
        if failures.is_empty() {
            journal_path.display().to_string()
        } else {
            failures.join("；")
        }
    )))
}

fn recover_interrupted_account_deletions(root: &Path, config: Option<&GlobalConfig>) {
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        let Some(account_id) = name.strip_suffix(".deleting") else {
            continue;
        };
        if !AccountManager::is_valid_account_id(account_id) || !entry.path().is_dir() {
            continue;
        }
        let account_dir = root.join(account_id);
        if account_dir.exists() {
            crate::logger::log_msg(
                "WARN",
                "AccountDelete",
                &format!(
                    "账号 {} 同时存在正式目录和删除暂存目录，已保留两者等待人工检查",
                    account_id
                ),
            );
            continue;
        }
        let Ok(journal_path) = account_deletion_journal_path(&account_dir) else {
            continue;
        };
        let loaded_journal = match load_account_deletion_journal(&journal_path, account_id) {
            Ok(journal) => Some(journal),
            Err(error) => {
                crate::logger::log_msg(
                    "WARN",
                    "AccountDelete",
                    &format!("账号删除事务 {account_id} 的日志不可用，将优先恢复账号目录: {error}"),
                );
                None
            }
        };
        let should_finalize = loaded_journal.as_ref().is_some_and(|journal| {
            journal.phase == AccountDeletionPhase::Committed
                || (journal.had_configuration_references
                    && config.is_some_and(|config| !config_references_account(config, account_id)))
        });
        let journal = loaded_journal.unwrap_or(AccountDeletionJournal {
            schema_version: ACCOUNT_DELETION_JOURNAL_SCHEMA,
            account_id: account_id.to_string(),
            phase: AccountDeletionPhase::Prepared,
            had_configuration_references: false,
        });
        let staged_deletion = StagedAccountDeletion {
            account_dir,
            staged_dir: entry.path(),
            journal_path,
            journal,
        };
        let result = if should_finalize {
            finalize_staged_account_deletion(&staged_deletion)
        } else {
            restore_staged_account_deletion(&staged_deletion)
        };
        if let Err(error) = result {
            crate::logger::log_msg(
                "WARN",
                "AccountDelete",
                &format!("恢复账号删除事务 {account_id} 失败: {error}"),
            );
        }
    }

    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        let account_id = name
            .strip_suffix(".delete.json")
            .or_else(|| name.strip_suffix(".delete.json.tmp"))
            .or_else(|| name.strip_suffix(".delete.json.bak"));
        let Some(account_id) = account_id else {
            continue;
        };
        if !AccountManager::is_valid_account_id(account_id)
            || root.join(format!("{account_id}.deleting")).exists()
        {
            continue;
        }
        let _ = cleanup_account_deletion_journal(&root.join(format!("{account_id}.delete.json")));
    }
}

/// 仅在应用启动、尚无账号事务运行时调用；先恢复或完成删除日志，再回滚
/// 账号快照的 `.bak` 并丢弃未提交的 `.tmp`。
pub(crate) fn recover_account_transactions(accounts_dir: &str, config: Option<&GlobalConfig>) {
    let root = Path::new(accounts_dir);
    recover_interrupted_account_deletions(root, config);

    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        let Some(account_id) = name.strip_suffix(".bak") else {
            continue;
        };
        if !AccountManager::is_valid_account_id(account_id) || !entry.path().is_dir() {
            continue;
        }
        let target = root.join(account_id);
        if target.exists() {
            continue;
        }
        let staged = root.join(format!("{account_id}.tmp"));
        // Never discard the staged copy before the backup has been restored.
        if let Err(error) = std::fs::rename(entry.path(), &target) {
            crate::logger::log_msg(
                "WARN",
                "AccountSnapshot",
                &format!("启动时回滚账号目录 {} 失败: {error}", target.display()),
            );
        } else {
            let _ = remove_path_if_exists(&staged);
        }
    }

    for account_id in AccountManager::list_ids(accounts_dir) {
        let Ok(account_dir) = AccountManager::account_dir_checked(accounts_dir, &account_id) else {
            continue;
        };
        let meta = account_dir.join("account.json");
        if meta.exists() {
            continue;
        }
        let Ok(backup) = sibling_with_suffix(&meta, ".bak") else {
            continue;
        };
        let Ok(staged) = sibling_with_suffix(&meta, ".tmp") else {
            continue;
        };
        if backup.is_file() {
            match std::fs::rename(&backup, &meta) {
                Ok(()) => {
                    let _ = remove_path_if_exists(&staged);
                }
                Err(error) => crate::logger::log_msg(
                    "WARN",
                    "AccountSnapshot",
                    &format!("恢复账号元数据 {} 失败: {error}", meta.display()),
                ),
            }
        }
    }
}

#[derive(Debug)]
pub(super) struct PendingAccountSnapshot {
    pub(super) staged_root: PathBuf,
    target_root: PathBuf,
    backup_root: PathBuf,
}

impl PendingAccountSnapshot {
    pub(super) fn commit(self) -> Result<(), AppError> {
        let result =
            replace_path_with_backup(&self.staged_root, &self.target_root, &self.backup_root);
        // A failed rollback leaves the backup and staging directory for startup recovery.
        if result.is_err() && self.target_root.join("account.json").is_file() {
            self.discard();
        }
        result
    }

    pub(super) fn discard(&self) {
        if let Err(error) = remove_path_if_exists(&self.staged_root) {
            crate::logger::log_msg(
                "WARN",
                "AccountSnapshot",
                &format!(
                    "清理未提交账号事务目录 {} 失败: {error}",
                    self.staged_root.display()
                ),
            );
        }
    }
}

pub(super) fn stage_account_directory(
    account_dir: &Path,
) -> Result<PendingAccountSnapshot, AppError> {
    if !account_dir.join("account.json").is_file() {
        return Err(AppError::FileError(format!(
            "账号目录不完整: {}",
            account_dir.display()
        )));
    }
    let staged_root = sibling_with_suffix(account_dir, ".tmp")?;
    let backup_root = sibling_with_suffix(account_dir, ".bak")?;
    remove_path_if_exists(&staged_root)?;
    crate::commands::utils::copy_dir_recursive(account_dir, &staged_root).map_err(|error| {
        let _ = remove_path_if_exists(&staged_root);
        AppError::FileError(format!("暂存账号目录失败: {error}"))
    })?;
    Ok(PendingAccountSnapshot {
        staged_root,
        target_root: account_dir.to_path_buf(),
        backup_root,
    })
}

/// 将 Settings.json 与 `has_customized_settings` 等账号元数据作为一次账号目录事务提交。
pub(crate) fn commit_account_settings_transaction(
    accounts_dir: &str,
    meta: &AccountMeta,
    settings_json: &str,
) -> Result<(), AppError> {
    let account_dir = AccountManager::account_dir_checked(accounts_dir, &meta.id)?;
    let pending = stage_account_directory(&account_dir)?;
    let build_result = (|| -> Result<(), AppError> {
        std::fs::write(pending.staged_root.join("Settings.json"), settings_json)?;
        write_account_meta_to_directory(&pending.staged_root, meta)
    })();
    if let Err(error) = build_result {
        pending.discard();
        return Err(error);
    }
    pending.commit()
}

pub(super) fn write_account_meta_to_directory(
    account_dir: &Path,
    meta: &AccountMeta,
) -> Result<(), AppError> {
    let path = account_dir.join("account.json");
    let content = serde_json::to_string_pretty(meta)
        .map_err(|error| AppError::FileError(format!("序列化 account.json 失败: {error}")))?;
    std::fs::write(&path, content)?;
    let written: AccountMeta = serde_json::from_str(&std::fs::read_to_string(&path)?)
        .map_err(|error| AppError::FileError(format!("校验 account.json 失败: {error}")))?;
    if written.id != meta.id {
        return Err(AppError::FileError(format!(
            "account.json 校验失败：账号 ID {} != {}",
            written.id, meta.id
        )));
    }
    Ok(())
}

pub(crate) fn replace_path_with_backup(
    staged: &Path,
    target: &Path,
    backup: &Path,
) -> Result<(), AppError> {
    if !path_exists(staged)? {
        return Err(AppError::FileError(format!(
            "替换失败，临时路径不存在: {}",
            staged.display()
        )));
    }

    let mut target_exists = path_exists(target)?;
    let backup_exists = path_exists(backup)?;
    if !target_exists && backup_exists {
        std::fs::rename(backup, target).map_err(|error| {
            AppError::FileError(format!(
                "恢复上次中断的替换失败，无法将 {} 还原到 {}: {}",
                backup.display(),
                target.display(),
                error
            ))
        })?;
        target_exists = true;
    } else if backup_exists {
        remove_path_if_exists(backup)?;
    }

    let had_target = target_exists;
    if had_target {
        std::fs::rename(target, backup).map_err(|error| {
            AppError::FileError(format!(
                "替换失败，无法将 {} 移到备份 {}: {}",
                target.display(),
                backup.display(),
                error
            ))
        })?;
    }

    match std::fs::rename(staged, target) {
        Ok(()) => {
            if had_target {
                // 新路径已安装成功后才清理备份；清理失败留待下次容错处理。
                let _ = remove_path_if_exists(backup);
            }
            Ok(())
        }
        Err(install_error) if !had_target => Err(AppError::FileError(format!(
            "替换失败，无法安装 {} 到 {}: {}",
            staged.display(),
            target.display(),
            install_error
        ))),
        Err(install_error) => match std::fs::rename(backup, target) {
            Ok(()) => Err(AppError::FileError(format!(
                "替换失败，已回滚原路径 {}: {}",
                target.display(),
                install_error
            ))),
            Err(rollback_error) => Err(AppError::FileError(format!(
                "替换失败且回滚失败；原数据保留在 {}。安装错误: {}；回滚错误: {}",
                backup.display(),
                install_error,
                rollback_error
            ))),
        },
    }
}
