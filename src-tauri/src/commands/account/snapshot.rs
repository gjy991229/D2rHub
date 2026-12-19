use super::{
    backup_registry_to_json, path_exists, read_registry_snapshot_values, remove_path_if_exists,
    replace_path_with_backup, sibling_with_suffix, stage_account_directory, try_read_mod_args,
    update_mod_args, validate_registry_snapshot, write_account_meta_to_directory,
    AccountInitializationKind, AccountManager, AccountMeta, AppError, ClientEdition,
    ContextPurpose, Deserialize, EditionConventions, GameRegion, GlobalConfig, LaunchContext, Path,
    PathBuf, PendingAccountSnapshot, RegistryValueBackup, Serialize,
};

pub(super) fn prepare_battle_net_runtime_directory(
    snapshot: &Path,
    system: &Path,
    kind: AccountInitializationKind,
) -> Result<(), AppError> {
    if kind == AccountInitializationKind::New {
        let staged = sibling_with_suffix(system, ".tmp")?;
        let backup = sibling_with_suffix(system, ".bak")?;
        remove_path_if_exists(&staged)?;
        remove_path_if_exists(&backup)?;
        return remove_path_if_exists(system);
    }

    if path_exists(snapshot)? {
        replace_battle_net_snapshot(snapshot, system)?;
        return Ok(());
    }

    Err(AppError::FileError(format!(
        "账号 Battle.net 快照不存在，无法重新初始化: {}",
        snapshot.display()
    )))
}

/// 准备账号初始化所需的共享 Battle.net Roaming 目录。
/// 新账号必须从干净状态开始；重新初始化必须从该账号自己的快照精确替换。
pub(super) fn restore_account_to_system(
    account_dir: &Path,
    cfg: &GlobalConfig,
    meta: &AccountMeta,
    context: &LaunchContext,
    kind: AccountInitializationKind,
) -> Result<(), AppError> {
    let snapshot = if kind == AccountInitializationKind::Reinitialize {
        resolve_account_runtime_snapshot(account_dir, meta, context.installation.edition)?
            .bnet_directory
    } else {
        // New 分支不会读取快照；该路径只用于保持 helper 接口简单。
        account_dir.join("runtime").join("Battle.net")
    };
    let system = Path::new(&cfg.app_data_roaming_bnet_path);
    prepare_battle_net_runtime_directory(&snapshot, system, kind)
}

/// 在账号目录副本中组装并校验完整状态，真实账号目录保持不变。
pub(super) fn stage_account_snapshot(
    cfg: &GlobalConfig,
    account_id: &str,
    context: &LaunchContext,
) -> Result<PendingAccountSnapshot, AppError> {
    let account_dir = AccountManager::account_dir_checked(&cfg.accounts_dir, account_id)?;
    let account_pending = stage_account_directory(&account_dir)?;
    let build_result = (|| -> Result<(), AppError> {
        let runtime = stage_runtime_snapshot(
            &account_pending.staged_root,
            cfg,
            context.installation.edition,
            || read_auth_for_snapshot(cfg, false),
        )?;
        let mut meta = AccountManager::load_meta(&cfg.accounts_dir, account_id)?;
        meta.initialized = true;
        meta.last_reset_at = Some(chrono::Utc::now().to_rfc3339());
        meta.snapshot_edition = Some(context.installation.edition.canonical().to_string());

        let game_key = context.edition.battle_net_config_game_key;
        if meta.mod_args.is_empty() {
            if let Some(args) = try_read_mod_args(&runtime.staged_bnet_config, game_key) {
                meta.mod_args = args;
            }
        } else {
            update_mod_args(&runtime.staged_bnet_config, game_key, &meta.mod_args)?;
        }
        runtime.commit()?;
        validate_runtime_snapshot_root(
            &account_pending.staged_root.join("runtime"),
            context.installation.edition,
        )?;
        write_account_meta_to_directory(&account_pending.staged_root, &meta)
    })();

    if let Err(error) = build_result {
        account_pending.discard();
        return Err(error);
    }
    Ok(account_pending)
}

pub(super) const ACCOUNT_RUNTIME_SNAPSHOT_SCHEMA: u32 = 1;

#[derive(Debug, Clone, Serialize, Deserialize)]
struct AccountRuntimeSnapshotManifest {
    schema_version: u32,
    edition: String,
    created_at: String,
}

#[derive(Debug, Clone)]
pub(crate) enum RegistrySnapshotPath {
    Json(PathBuf),
    LegacyReg(PathBuf),
}

#[derive(Debug, Clone)]
pub(crate) struct AccountRuntimeSnapshotPaths {
    pub bnet_directory: PathBuf,
    pub registry: RegistrySnapshotPath,
}

pub(super) fn validate_runtime_snapshot_root(
    root: &Path,
    expected_edition: ClientEdition,
) -> Result<AccountRuntimeSnapshotPaths, AppError> {
    let manifest_path = root.join("snapshot.json");
    if !manifest_path.is_file() {
        return Err(AppError::FileError(format!(
            "账号运行时快照缺少来源清单: {}",
            manifest_path.display()
        )));
    }
    let manifest: AccountRuntimeSnapshotManifest =
        serde_json::from_str(&std::fs::read_to_string(&manifest_path)?)
            .map_err(|error| AppError::FileError(format!("快照来源清单无效: {error}")))?;
    if manifest.schema_version != ACCOUNT_RUNTIME_SNAPSHOT_SCHEMA {
        return Err(AppError::FileError(format!(
            "不支持的账号快照版本: {}",
            manifest.schema_version
        )));
    }
    if manifest.edition != expected_edition.canonical() {
        return Err(AppError::ConfigReadError(format!(
            "账号快照属于{}，当前账号属于{}，拒绝跨版本恢复",
            manifest.edition,
            expected_edition.canonical()
        )));
    }

    let bnet_directory = root.join("Battle.net");
    let bnet_config = bnet_directory.join("Battle.net.config");
    if !bnet_config.is_file() {
        return Err(AppError::FileError(format!(
            "账号快照缺少 Battle.net.config: {}",
            bnet_directory.display()
        )));
    }
    validate_battle_net_config_for_edition(&bnet_config, expected_edition)?;
    let registry_path = root.join("unified_auth.json");
    if !registry_path.is_file() {
        return Err(AppError::FileError(format!(
            "账号快照缺少 UnifiedAuth JSON: {}",
            registry_path.display()
        )));
    }
    let backups: Vec<RegistryValueBackup> =
        serde_json::from_str(&std::fs::read_to_string(&registry_path)?)
            .map_err(|error| AppError::FileError(format!("账号 UnifiedAuth 快照无效: {error}")))?;
    validate_registry_snapshot(&backups)?;

    Ok(AccountRuntimeSnapshotPaths {
        bnet_directory,
        registry: RegistrySnapshotPath::Json(registry_path),
    })
}

fn validate_battle_net_config_for_edition(
    config_path: &Path,
    expected_edition: ClientEdition,
) -> Result<(), AppError> {
    let content = std::fs::read_to_string(config_path)?;
    let config: serde_json::Value = serde_json::from_str(&content).map_err(|error| {
        AppError::ConfigReadError(format!("账号 Battle.net.config JSON 无效: {error}"))
    })?;
    let root = config.as_object().ok_or_else(|| {
        AppError::ConfigReadError("账号 Battle.net.config 根节点不是 JSON 对象".to_string())
    })?;
    let games = root
        .get("Games")
        .and_then(serde_json::Value::as_object)
        .ok_or_else(|| {
            AppError::ConfigReadError("账号 Battle.net.config 缺少有效的 Games 对象".to_string())
        })?;
    let expected_key = EditionConventions::for_edition(expected_edition).battle_net_config_game_key;
    let game = games
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case(expected_key))
        .map(|(_, value)| value)
        .ok_or_else(|| {
            AppError::ConfigReadError(format!(
                "账号 Battle.net.config 缺少{}产品键 {expected_key}",
                expected_edition.display_name()
            ))
        })?;
    if !game.is_object() {
        return Err(AppError::ConfigReadError(format!(
            "账号 Battle.net.config 的 Games.{expected_key} 不是 JSON 对象"
        )));
    }
    Ok(())
}

pub(super) fn hydrate_meta_from_runtime_snapshot(account_dir: &Path, meta: &mut AccountMeta) {
    let runtime_root = account_dir.join("runtime");
    if !runtime_root.exists() {
        if meta.snapshot_edition.is_some() {
            meta.initialized = false;
            crate::logger::log_msg(
                "WARN",
                "AccountSnapshot",
                "新版 runtime 快照缺失，拒绝回退可能过期的旧版认证数据",
            );
        }
        return;
    }

    let expected_edition = (|| -> Result<ClientEdition, AppError> {
        let region = meta.region.as_deref().ok_or_else(|| {
            AppError::ConfigReadError("账号缺少区服，无法校验 runtime 快照".to_string())
        })?;
        Ok(GameRegion::parse(region)?.edition())
    })();
    let expected_edition = match expected_edition {
        Ok(edition) => edition,
        Err(error) => {
            meta.initialized = false;
            crate::logger::log_msg(
                "WARN",
                "AccountSnapshot",
                &format!("忽略无效 runtime 快照: {error}"),
            );
            return;
        }
    };

    let validation = (|| -> Result<AccountRuntimeSnapshotManifest, AppError> {
        validate_runtime_snapshot_root(&runtime_root, expected_edition)?;
        let manifest: AccountRuntimeSnapshotManifest = serde_json::from_str(
            &std::fs::read_to_string(runtime_root.join("snapshot.json"))?,
        )
        .map_err(|error| AppError::FileError(format!("快照来源清单无效: {error}")))?;
        Ok(manifest)
    })();

    match validation {
        Ok(manifest) => {
            meta.initialized = true;
            meta.last_reset_at = Some(manifest.created_at);
            meta.snapshot_edition = Some(manifest.edition);
        }
        Err(runtime_error) => {
            let legacy_fallback = can_use_legacy_snapshot_as_runtime_fallback(meta);
            match legacy_fallback.then(|| {
                resolve_legacy_account_runtime_snapshot(account_dir, meta, expected_edition)
            }) {
                Some(Ok(_)) => {
                    // 没有新版来源标记说明该账号仍以旧布局为权威；继续保留 None，
                    // 让每次使用旧快照时都重新按产品键证明版区。
                    meta.initialized = true;
                    crate::logger::log_msg(
                        "WARN",
                        "AccountSnapshot",
                        &format!("runtime 快照无效，已回退到通过校验的纯旧版快照: {runtime_error}"),
                    );
                }
                Some(Err(legacy_error)) => {
                    meta.initialized = false;
                    meta.snapshot_edition = None;
                    crate::logger::log_msg(
                        "WARN",
                        "AccountSnapshot",
                        &format!(
                            "忽略无效 runtime 快照，旧版快照也不可用: {runtime_error}; {legacy_error}"
                        ),
                    );
                }
                None => {
                    // 有 snapshot_edition 表示新版 runtime 曾成功提交；顶层旧快照可能已经
                    // 过期，不能为了绕过损坏而恢复错误的认证数据。
                    meta.initialized = false;
                    crate::logger::log_msg(
                        "WARN",
                        "AccountSnapshot",
                        &format!(
                            "忽略无效 runtime 快照且拒绝回退可能过期的旧版快照: {runtime_error}"
                        ),
                    );
                }
            }
        }
    }
}

pub(crate) fn resolve_account_runtime_snapshot(
    account_dir: &Path,
    meta: &AccountMeta,
    expected_edition: ClientEdition,
) -> Result<AccountRuntimeSnapshotPaths, AppError> {
    let runtime_root = account_dir.join("runtime");
    if runtime_root.exists() {
        match validate_runtime_snapshot_root(&runtime_root, expected_edition) {
            Ok(snapshot) => return Ok(snapshot),
            Err(runtime_error) => {
                if !can_use_legacy_snapshot_as_runtime_fallback(meta) {
                    return Err(AppError::ConfigReadError(format!(
                        "runtime 快照无效，且旧版快照不是可证明的当前权威来源，拒绝回退: {runtime_error}"
                    )));
                }
                return match resolve_legacy_account_runtime_snapshot(
                    account_dir,
                    meta,
                    expected_edition,
                ) {
                    Ok(snapshot) => {
                        crate::logger::log_msg(
                            "WARN",
                            "AccountSnapshot",
                            &format!(
                                "runtime 快照无效，恢复时回退到通过校验的纯旧版快照: {runtime_error}"
                            ),
                        );
                        Ok(snapshot)
                    }
                    Err(legacy_error) => Err(AppError::ConfigReadError(format!(
                        "runtime 快照无效: {runtime_error}; 旧版快照也不可用: {legacy_error}"
                    ))),
                };
            }
        }
    }

    if meta.snapshot_edition.is_some() {
        return Err(AppError::ConfigReadError(
            "新版 runtime 快照不存在，拒绝回退可能过期的旧版认证数据；请重新初始化账号".to_string(),
        ));
    }
    resolve_legacy_account_runtime_snapshot(account_dir, meta, expected_edition)
}

fn can_use_legacy_snapshot_as_runtime_fallback(meta: &AccountMeta) -> bool {
    // snapshot_edition 与新版 runtime 布局在同一迁移中引入。只有已初始化且没有该
    // 来源标记的账号才能证明仍以纯旧布局为权威；否则顶层旧文件可能已经过期。
    meta.initialized && meta.snapshot_edition.is_none()
}

fn resolve_legacy_account_runtime_snapshot(
    account_dir: &Path,
    meta: &AccountMeta,
    expected_edition: ClientEdition,
) -> Result<AccountRuntimeSnapshotPaths, AppError> {
    let bnet_directory = account_dir.join("Battle.net");
    if !bnet_directory.join("Battle.net.config").is_file() {
        return Err(AppError::FileError(format!(
            "账号 Battle.net 快照不存在或不完整: {}",
            bnet_directory.display()
        )));
    }

    // 兼容旧布局；有明确来源标记时必须匹配。无标记旧账号必须能由唯一产品键证明来源。
    if let Some(snapshot_edition) = meta.snapshot_edition.as_deref() {
        if snapshot_edition != expected_edition.canonical() {
            return Err(AppError::ConfigReadError(format!(
                "旧账号快照属于{snapshot_edition}，当前账号属于{}，拒绝跨版本恢复",
                expected_edition.canonical()
            )));
        }
    } else if !meta.initialized {
        return Err(AppError::ConfigReadError(
            "未初始化账号的旧快照没有客户端版本来源，拒绝恢复".to_string(),
        ));
    } else {
        let inferred = infer_legacy_snapshot_edition(&bnet_directory)?;
        if inferred != expected_edition {
            return Err(AppError::ConfigReadError(format!(
                "旧账号快照由产品键识别为{}，当前账号属于{}，拒绝跨版本恢复",
                inferred.canonical(),
                expected_edition.canonical()
            )));
        }
    }

    let json = account_dir.join("unified_auth.json");
    let legacy = account_dir.join("unified_auth.reg");
    let registry = if json.is_file() {
        let backups: Vec<RegistryValueBackup> =
            serde_json::from_str(&std::fs::read_to_string(&json)?).map_err(|error| {
                AppError::FileError(format!("旧 UnifiedAuth JSON 无效: {error}"))
            })?;
        validate_registry_snapshot(&backups)?;
        RegistrySnapshotPath::Json(json)
    } else if legacy.is_file() {
        RegistrySnapshotPath::LegacyReg(legacy)
    } else {
        return Err(AppError::FileError(
            "账号缺少 UnifiedAuth 认证快照".to_string(),
        ));
    };

    Ok(AccountRuntimeSnapshotPaths {
        bnet_directory,
        registry,
    })
}

fn infer_legacy_snapshot_edition(bnet_directory: &Path) -> Result<ClientEdition, AppError> {
    let config_path = bnet_directory.join("Battle.net.config");
    let config: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&config_path)?)
        .map_err(|error| {
        AppError::ConfigReadError(format!(
            "旧 Battle.net.config 无效，无法证明客户端版本: {error}"
        ))
    })?;
    let games = config
        .get("Games")
        .and_then(serde_json::Value::as_object)
        .ok_or_else(|| {
            AppError::ConfigReadError(
                "旧 Battle.net.config 缺少 Games，无法证明客户端版本；请重新初始化账号".to_string(),
            )
        })?;
    let has_cn = games.keys().any(|key| key.eq_ignore_ascii_case("osic"));
    let has_global = games.keys().any(|key| key.eq_ignore_ascii_case("osi"));
    match (has_cn, has_global) {
        (true, false) => Ok(ClientEdition::Cn),
        (false, true) => Ok(ClientEdition::Global),
        _ => Err(AppError::ConfigReadError(
            "旧 Battle.net.config 的产品键来源不唯一，无法安全迁移；请重新初始化账号".to_string(),
        )),
    }
}

#[derive(Debug)]
struct PendingRuntimeSnapshot {
    staged_root: PathBuf,
    target_root: PathBuf,
    backup_root: PathBuf,
    staged_bnet_config: PathBuf,
}

impl PendingRuntimeSnapshot {
    fn commit(self) -> Result<(), AppError> {
        replace_path_with_backup(&self.staged_root, &self.target_root, &self.backup_root)
    }
}

fn stage_runtime_snapshot(
    account_dir: &Path,
    cfg: &GlobalConfig,
    edition: ClientEdition,
    read_registry: impl FnOnce() -> Result<Vec<RegistryValueBackup>, AppError>,
) -> Result<PendingRuntimeSnapshot, AppError> {
    let source_bnet = Path::new(&cfg.app_data_roaming_bnet_path);
    let source_config = source_bnet.join("Battle.net.config");
    if !source_bnet.is_dir() || !source_config.is_file() {
        return Err(AppError::FileError(format!(
            "系统 Battle.net 运行目录不完整: {}",
            source_bnet.display()
        )));
    }

    let target_root = account_dir.join("runtime");
    let staged_root = sibling_with_suffix(&target_root, ".tmp")?;
    let backup_root = sibling_with_suffix(&target_root, ".bak")?;
    remove_path_if_exists(&staged_root)?;

    let staged_bnet = staged_root.join("Battle.net");
    let staged_bnet_config = staged_bnet.join("Battle.net.config");
    let stage_result = (|| -> Result<(), AppError> {
        crate::commands::utils::copy_dir_recursive(source_bnet, &staged_bnet).map_err(|error| {
            AppError::FileError(format!("复制系统 Battle.net 目录到暂存快照失败: {error}"))
        })?;
        if !staged_bnet_config.is_file() {
            return Err(AppError::FileError(format!(
                "暂存快照缺少 Battle.net.config: {}",
                staged_bnet_config.display()
            )));
        }
        enforce_single_instance(&staged_bnet_config)?;

        let registry_path = staged_root.join("unified_auth.json");
        backup_registry_to_json(&registry_path, read_registry).map_err(|error| {
            AppError::RegistryError(format!("导出 UnifiedAuth 到暂存快照失败: {error}"))
        })?;

        let manifest = AccountRuntimeSnapshotManifest {
            schema_version: ACCOUNT_RUNTIME_SNAPSHOT_SCHEMA,
            edition: edition.canonical().to_string(),
            created_at: chrono::Utc::now().to_rfc3339(),
        };
        let manifest_json = serde_json::to_string_pretty(&manifest)
            .map_err(|error| AppError::FileError(format!("序列化快照清单失败: {error}")))?;
        std::fs::write(staged_root.join("snapshot.json"), manifest_json)?;
        validate_runtime_snapshot_root(&staged_root, edition)?;
        Ok(())
    })();

    if let Err(error) = stage_result {
        let _ = remove_path_if_exists(&staged_root);
        return Err(error);
    }

    Ok(PendingRuntimeSnapshot {
        staged_root,
        target_root,
        backup_root,
        staged_bnet_config,
    })
}

pub(super) fn replace_battle_net_snapshot(
    source: &Path,
    target: &Path,
) -> Result<PathBuf, AppError> {
    if !source.is_dir() {
        return Err(AppError::FileError(format!(
            "系统 Battle.net 目录不存在或不可用: {}",
            source.display()
        )));
    }

    let source_config = source.join("Battle.net.config");
    if !source_config.is_file() {
        return Err(AppError::FileError(format!(
            "系统 Battle.net.config 不存在或不可用: {}",
            source_config.display()
        )));
    }

    let staged = sibling_with_suffix(target, ".tmp")?;
    let backup = sibling_with_suffix(target, ".bak")?;

    // 上次异常退出留下的临时数据可尽力清理，但绝不能混入本次快照。
    let _ = remove_path_if_exists(&staged);
    if path_exists(&staged)? {
        return Err(AppError::FileError(format!(
            "无法清理 Battle.net 临时目录: {}",
            staged.display()
        )));
    }

    crate::commands::utils::copy_dir_recursive(source, &staged).map_err(|error| {
        AppError::FileError(format!(
            "复制系统 Battle.net 目录到 {} 失败: {}",
            staged.display(),
            error
        ))
    })?;

    let staged_config = staged.join("Battle.net.config");
    if !staged_config.is_file() {
        return Err(AppError::FileError(format!(
            "Battle.net 快照缺少 Battle.net.config: {}",
            staged_config.display()
        )));
    }
    enforce_single_instance(&staged_config)?;

    replace_path_with_backup(&staged, target, &backup)?;
    let installed_config = target.join("Battle.net.config");
    if !installed_config.is_file() {
        return Err(AppError::FileError(format!(
            "Battle.net 快照替换后缺少配置文件: {}",
            installed_config.display()
        )));
    }
    Ok(installed_config)
}

fn read_auth_for_snapshot(
    cfg: &GlobalConfig,
    require_closed: bool,
) -> Result<Vec<RegistryValueBackup>, AppError> {
    crate::infrastructure::process::BattleNetProcesses::new(
        Path::new(&cfg.cn_battle_net_path),
        &cfg.program_data_agent_path,
    )
    .verify_auth_source(require_closed)
    .map_err(AppError::RegistryError)?;
    read_registry_snapshot_values()
}

/// 仅启动战网时，允许配置路径的客户端继续运行。
pub(in crate::commands) fn sync_back_to_account(
    account_dir: &Path,
    cfg: &GlobalConfig,
) -> Result<(), AppError> {
    sync_back_to_account_inner(account_dir, cfg, None, || {
        read_auth_for_snapshot(cfg, false)
    })
}

/// 游戏启动收尾时再次确认退出，并保留账号默认 Mod。
pub(in crate::commands) fn sync_after_client_exit(
    account_dir: &Path,
    cfg: &GlobalConfig,
    default_mod_args: Option<&str>,
) -> Result<(), AppError> {
    sync_back_to_account_inner(account_dir, cfg, default_mod_args, || {
        read_auth_for_snapshot(cfg, true)
    })
}

pub(super) fn sync_back_to_account_inner(
    account_dir: &std::path::Path,
    cfg: &GlobalConfig,
    preserved_mod_args: Option<&str>,
    read_registry: impl FnOnce() -> Result<Vec<RegistryValueBackup>, AppError>,
) -> Result<(), AppError> {
    let meta_path = account_dir.join("account.json");
    let mut meta: AccountMeta = serde_json::from_str(&std::fs::read_to_string(&meta_path)?)
        .map_err(|error| AppError::FileError(format!("读取 account.json 失败: {error}")))?;
    let context = LaunchContext::for_account(cfg, &meta, ContextPurpose::BattleNetOnly)?;
    let pending = stage_account_directory(account_dir)?;
    let build_result = (|| -> Result<(), AppError> {
        let runtime = stage_runtime_snapshot(
            &pending.staged_root,
            cfg,
            context.installation.edition,
            read_registry,
        )?;
        if let Some(default_mod_args) = preserved_mod_args {
            meta.mod_args = default_mod_args.to_string();
            update_mod_args(
                &runtime.staged_bnet_config,
                context.edition.battle_net_config_game_key,
                default_mod_args,
            )?;
        } else if meta.mod_args.is_empty() {
            if let Some(args) = try_read_mod_args(
                &runtime.staged_bnet_config,
                context.edition.battle_net_config_game_key,
            ) {
                meta.mod_args = args;
            }
        } else {
            update_mod_args(
                &runtime.staged_bnet_config,
                context.edition.battle_net_config_game_key,
                &meta.mod_args,
            )?;
        }
        meta.initialized = true;
        meta.last_reset_at = Some(chrono::Utc::now().to_rfc3339());
        meta.snapshot_edition = Some(context.installation.edition.canonical().to_string());
        runtime.commit()?;
        validate_runtime_snapshot_root(
            &pending.staged_root.join("runtime"),
            context.installation.edition,
        )?;
        write_account_meta_to_directory(&pending.staged_root, &meta)
    })();
    if let Err(error) = build_result {
        pending.discard();
        return Err(error);
    }
    pending.commit()
}

/// 强制确保 Battle.net.config 中 SingleInstance 为 "true"
pub fn enforce_single_instance(config_path: &Path) -> Result<(), AppError> {
    if !config_path.exists() {
        return Ok(());
    }
    let content = std::fs::read_to_string(config_path)?;
    let mut config: serde_json::Value = serde_json::from_str(&content)?;

    if let Some(client) = config.get_mut("Client") {
        if let Some(obj) = client.as_object_mut() {
            let current = obj
                .get("SingleInstance")
                .and_then(|v| v.as_str())
                .unwrap_or("true");
            if current != "true" {
                obj.insert(
                    "SingleInstance".to_string(),
                    serde_json::Value::String("true".to_string()),
                );
                let new_content = serde_json::to_string_pretty(&config)?;
                std::fs::write(config_path, new_content)?;
            }
        }
    }
    Ok(())
}
