use super::{AppError, Deserialize, Path, Serialize};

#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct RegistryValueBackup {
    pub name: String,
    pub value_type: u32,
    pub value_bytes: Vec<u8>,
}

pub(super) fn backup_registry_to_json(
    json_path: &Path,
    read_registry: impl FnOnce() -> Result<Vec<RegistryValueBackup>, AppError>,
) -> Result<(), AppError> {
    let backups = read_registry()?;
    validate_registry_snapshot(&backups)?;

    let serialized = serde_json::to_string_pretty(&backups)
        .map_err(|e| AppError::FileError(format!("序列化注册表备份失败: {}", e)))?;
    std::fs::write(json_path, serialized)?;

    Ok(())
}

pub(super) fn read_registry_snapshot_values() -> Result<Vec<RegistryValueBackup>, AppError> {
    use winreg::enums::*;
    use winreg::RegKey;

    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    let key = match hkcu.open_subkey_with_flags(
        r"Software\Blizzard Entertainment\Battle.net\UnifiedAuth",
        KEY_READ,
    ) {
        Ok(key) => key,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => {
            return Err(AppError::RegistryError(format!(
                "打开 UnifiedAuth 注册表键失败: {error}"
            )))
        }
    };

    let mut backups = Vec::new();
    for value in key.enum_values() {
        let (name, raw_val) = value.map_err(|e| {
            AppError::RegistryError(format!("枚举 UnifiedAuth 注册表值失败: {}", e))
        })?;
        backups.push(RegistryValueBackup {
            name,
            value_type: raw_val.vtype as u32,
            value_bytes: raw_val.bytes,
        });
    }

    validate_registry_values(&backups, false)?;
    Ok(backups)
}

pub(super) fn validate_registry_snapshot(backups: &[RegistryValueBackup]) -> Result<(), AppError> {
    validate_registry_values(backups, true)?;
    // Preserve optional empty fields and raw rollback data. Never commit only placeholders.
    if !backups.iter().any(|item| match item.value_type {
        1 | 2 | 7 => item.value_bytes.iter().any(|byte| *byte != 0),
        3 => !item.value_bytes.is_empty(),
        // Integer flags alone cannot establish that authentication data was exported.
        _ => false,
    }) {
        return Err(AppError::RegistryError(
            "UnifiedAuth 快照没有有效数据，保留原备份".into(),
        ));
    }
    Ok(())
}

fn validate_registry_values(
    backups: &[RegistryValueBackup],
    require_nonempty: bool,
) -> Result<(), AppError> {
    if require_nonempty && backups.is_empty() {
        return Err(AppError::RegistryError(
            "UnifiedAuth 注册表快照为空，拒绝精确替换".to_string(),
        ));
    }

    let mut names = std::collections::HashSet::new();
    for item in backups {
        if !matches!(item.value_type, 1 | 2 | 3 | 4 | 5 | 7) {
            return Err(AppError::RegistryError(format!(
                "UnifiedAuth 快照包含不支持的注册表类型 {}（键 {}）",
                item.value_type, item.name
            )));
        }
        if !names.insert(item.name.to_ascii_lowercase()) {
            return Err(AppError::RegistryError(format!(
                "UnifiedAuth 快照包含重复键名: {}",
                item.name
            )));
        }
    }
    Ok(())
}

pub(super) fn replace_registry_snapshot_with<R, C, W>(
    backups: &[RegistryValueBackup],
    read_current: R,
    clear: C,
    write: W,
) -> Result<(), AppError>
where
    R: FnOnce() -> Result<Vec<RegistryValueBackup>, AppError>,
    C: Fn() -> Result<(), AppError>,
    W: Fn(&[RegistryValueBackup]) -> Result<(), AppError>,
{
    validate_registry_snapshot(backups)?;
    let original = read_current()?;
    validate_registry_values(&original, false)?;
    let rollback = || {
        clear().and_then(|_| {
            if original.is_empty() {
                Ok(())
            } else {
                write(&original)
            }
        })
    };
    if let Err(clear_error) = clear() {
        // No target values have been written yet. Rewriting the captured values is enough to
        // restore entries removed before the clear operation failed; retry clear only for an
        // originally empty key.
        let restore_result = if original.is_empty() {
            clear()
        } else {
            write(&original)
        };
        return match restore_result {
            Ok(()) => Err(AppError::RegistryError(format!(
                "清空 UnifiedAuth 失败，已恢复原注册表状态: {clear_error}"
            ))),
            Err(rollback_error) => Err(AppError::RegistryError(format!(
                "清空 UnifiedAuth 失败: {clear_error}；恢复原注册表也失败: {rollback_error}"
            ))),
        };
    }
    match write(backups) {
        Ok(()) => Ok(()),
        Err(write_error) => match rollback() {
            Ok(()) => Err(AppError::RegistryError(format!(
                "写入 UnifiedAuth 失败，已恢复原注册表状态: {write_error}"
            ))),
            Err(rollback_error) => Err(AppError::RegistryError(format!(
                "写入 UnifiedAuth 失败: {write_error}；恢复原注册表也失败: {rollback_error}"
            ))),
        },
    }
}

pub(crate) fn restore_registry_from_json(json_path: &Path) -> Result<(), AppError> {
    if !json_path.is_file() {
        return Err(AppError::FileError(format!(
            "UnifiedAuth 注册表快照不存在或不是文件: {}",
            json_path.display()
        )));
    }

    let content = std::fs::read_to_string(json_path)?;
    let backups: Vec<RegistryValueBackup> = serde_json::from_str(&content)
        .map_err(|e| AppError::FileError(format!("反序列化注册表备份失败: {}", e)))?;

    replace_registry_snapshot_with(
        &backups,
        read_registry_snapshot_values,
        clear_auth_registry_unlocked,
        write_registry_snapshot_values,
    )
}

fn write_registry_snapshot_values(backups: &[RegistryValueBackup]) -> Result<(), AppError> {
    use winreg::enums::*;
    use winreg::{RegKey, RegValue};

    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    let (key, _) = hkcu
        .create_subkey(r"Software\Blizzard Entertainment\Battle.net\UnifiedAuth")
        .map_err(|e| AppError::RegistryError(format!("创建/打开注册表键失败: {}", e)))?;

    for item in backups.iter() {
        let val = RegValue {
            bytes: item.value_bytes.clone(),
            vtype: match item.value_type {
                1 => RegType::REG_SZ,
                2 => RegType::REG_EXPAND_SZ,
                3 => RegType::REG_BINARY,
                4 => RegType::REG_DWORD,
                5 => RegType::REG_DWORD_BIG_ENDIAN,
                7 => RegType::REG_MULTI_SZ,
                unsupported => {
                    return Err(AppError::RegistryError(format!(
                        "不支持的注册表值类型: {unsupported}"
                    )))
                }
            },
        };
        key.set_raw_value(&item.name, &val).map_err(|e| {
            AppError::RegistryError(format!("写入注册表值 {} 失败: {}", item.name, e))
        })?;
    }

    Ok(())
}

pub(super) fn clear_auth_registry_unlocked() -> Result<(), AppError> {
    use winreg::enums::*;
    use winreg::RegKey;

    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    let key = match hkcu.open_subkey_with_flags(
        r"Software\Blizzard Entertainment\Battle.net\UnifiedAuth",
        KEY_WRITE | KEY_READ,
    ) {
        Ok(key) => key,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => {
            return Err(AppError::RegistryError(format!(
                "打开 UnifiedAuth 注册表键失败: {}",
                error
            )))
        }
    };

    let names = key
        .enum_values()
        .map(|value| {
            value.map(|(name, _)| name).map_err(|error| {
                AppError::RegistryError(format!("枚举 UnifiedAuth 注册表值失败: {}", error))
            })
        })
        .collect::<Result<Vec<_>, _>>()?;
    for name in names {
        key.delete_value(&name).map_err(|error| {
            AppError::RegistryError(format!(
                "删除 UnifiedAuth 注册表值 {} 失败: {}",
                name, error
            ))
        })?;
    }
    Ok(())
}
