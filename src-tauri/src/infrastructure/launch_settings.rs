//! Restores the shared game settings after launch, including an interrupted launch.
use super::durable_fs::{durable_sibling_rename, durable_sibling_replace};
use crate::error::AppError;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
};

pub(crate) fn read_settings(
    path: &Path,
) -> Result<(Vec<u8>, serde_json::Map<String, serde_json::Value>), AppError> {
    let bytes = fs::read(path)
        .map_err(|error| AppError::FileError(format!("读取 {} 失败：{error}", path.display())))?;
    let json = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes);
    let settings: serde_json::Map<String, serde_json::Value> = serde_json::from_slice(json)
        .map_err(|error| {
            AppError::ConfigReadError(format!("{} 格式无效：{error}", path.display()))
        })?;
    if settings.is_empty() {
        return Err(AppError::ConfigReadError(format!(
            "{} 为空",
            path.display()
        )));
    }
    Ok((bytes, settings))
}

pub(super) fn atomic_write(path: &Path, bytes: &[u8], replace: bool) -> Result<(), AppError> {
    let staged = path.with_extension(format!("{}.tmp", uuid::Uuid::new_v4()));
    let mut file = fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(&staged)?;
    let result = (|| {
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        if replace {
            durable_sibling_replace(&staged, path)
        } else {
            durable_sibling_rename(&staged, path)
        }
    })();
    if result.is_err() {
        let _ = fs::remove_file(&staged);
    }
    Ok(result?)
}

#[derive(Deserialize, Serialize)]
struct Backup {
    original: String,
    applied_sha256: String,
}

fn journal(path: &Path) -> PathBuf {
    path.with_file_name(".d2rhub-launch-settings.json")
}

/// Called under the host runtime lease. A game/user edit made after the
/// override wins over the old backup.
pub(crate) fn recover(path: &Path) -> Result<(), AppError> {
    let journal = journal(path);
    let bytes = match fs::read(&journal) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e.into()),
    };
    let backup: Backup = serde_json::from_slice(&bytes)?;
    match fs::read(path) {
        Ok(current) if format!("{:x}", Sha256::digest(&current)) == backup.applied_sha256 => {
            atomic_write(path, backup.original.as_bytes(), true)?;
        }
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e.into()),
    }
    fs::remove_file(journal)?;
    Ok(())
}

pub(crate) struct TemporarySettingsOverride(PathBuf);

impl TemporarySettingsOverride {
    pub(crate) fn install(
        path: PathBuf,
        original: Vec<u8>,
        settings: &[u8],
    ) -> Result<Self, AppError> {
        let backup = Backup {
            original: String::from_utf8(original)
                .map_err(|e| AppError::ConfigReadError(e.to_string()))?,
            applied_sha256: format!("{:x}", Sha256::digest(settings)),
        };
        atomic_write(&journal(&path), &serde_json::to_vec(&backup)?, false)?;
        let guard = Self(path);
        atomic_write(&guard.0, settings, true)?;
        Ok(guard)
    }
}

impl Drop for TemporarySettingsOverride {
    fn drop(&mut self) {
        if let Err(error) = recover(&self.0) {
            crate::logger::log_msg(
                "WARN",
                "Launch",
                &format!("恢复 {} 失败，将在下次启动重试：{error}", self.0.display()),
            );
        }
    }
}

pub(crate) fn copy_private_to_system(source: &Path, destination: &Path) -> Result<(), AppError> {
    recover(destination)?;
    read_settings(destination)?;
    let (bytes, _) = read_settings(source)?;
    atomic_write(destination, &bytes, true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recovery_restores_only_the_bytes_installed_by_the_interrupted_launch() {
        let root = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        fs::create_dir(&root).unwrap();
        let path = root.join("Settings.json");
        let original = br#"{ "VSync": true }"#;
        let temporary = br#"{"VSync":false}"#;
        for external_edit in [false, true] {
            fs::write(&path, original).unwrap();
            let guard =
                TemporarySettingsOverride::install(path.clone(), original.to_vec(), temporary)
                    .unwrap();
            std::mem::forget(guard);
            assert_eq!(fs::read(&path).unwrap(), temporary);
            if external_edit {
                fs::write(&path, br#"{"Framerate Cap":90}"#).unwrap();
            }
            recover(&path).unwrap();
            let expected: &[u8] = if external_edit {
                br#"{"Framerate Cap":90}"#
            } else {
                original
            };
            assert_eq!(fs::read(&path).unwrap(), expected);
            assert!(!journal(&path).exists());
        }
        fs::remove_dir_all(root).unwrap();
    }
}
