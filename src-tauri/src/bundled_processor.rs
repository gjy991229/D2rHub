//! The installed processor is an application resource, never a downloaded asset.
//! The verified binary is embedded into this executable, so a copied or partially
//! installed Hub repairs its own resource instead of reporting a false
//! "damaged processor" error caused by a stale file left by an older install.
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use tauri::Manager;

#[derive(serde::Serialize)]
pub struct ProcessorStatus {
    ready: bool,
    capabilities: Vec<String>,
    blocking_reason: Option<String>,
}

#[derive(serde::Deserialize, Clone)]
struct ProcessorManifest {
    sha256: String,
    #[serde(default)]
    capabilities: Vec<String>,
}

/// Built from the pinned d2r-audio-mod source during CI (see build:processor).
/// Embedding makes the processor genuinely built in: the Hub can always restore
/// the exact binary the compile-time manifest describes.
const EMBEDDED_PROCESSOR: &[u8] = include_bytes!("../processor/d2r-audio-mod.exe");

fn hash_bytes(bytes: &[u8]) -> String {
    let mut hash = Sha256::new();
    hash.update(bytes);
    format!("{:x}", hash.finalize())
}

fn hash_file(path: &Path) -> Result<String, String> {
    let mut file =
        std::fs::File::open(path).map_err(|error| format!("{}：{error}", path.display()))?;
    let mut hash = Sha256::new();
    std::io::copy(&mut file, &mut hash).map_err(|error| format!("{}：{error}", path.display()))?;
    Ok(format!("{:x}", hash.finalize()))
}

fn write_atomically(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let temp = path.with_extension(format!("tmp-{}", std::process::id()));
    std::fs::write(&temp, bytes)?;
    match std::fs::rename(&temp, path) {
        Ok(()) => Ok(()),
        // Windows cannot rename over an existing file; replace it explicitly.
        Err(_) => {
            std::fs::remove_file(path)?;
            std::fs::rename(&temp, path)
        }
    }
}

/// Candidate locations, in priority order. The canonical resource directory is
/// checked first; the app data cache is the writable fallback when the install
/// directory cannot be modified (or a stale exe there is locked by another game).
fn processor_paths(app: &tauri::AppHandle) -> Result<Vec<PathBuf>, String> {
    let resource = app.path().resource_dir().map_err(|e| e.to_string())?;
    let local_data = app.path().app_local_data_dir().map_err(|e| e.to_string())?;
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|path| path.parent().map(Path::to_path_buf));

    let mut bases = vec![resource, local_data];
    if let Some(exe_dir) = exe_dir {
        if !bases.contains(&exe_dir) {
            bases.push(exe_dir);
        }
    }

    let mut paths = Vec::new();
    for base in bases {
        for relative in [
            "processor/d2r-audio-mod.exe",
            "_up_/processor/d2r-audio-mod.exe",
        ] {
            let path = base.join(relative);
            if !paths.contains(&path) {
                paths.push(path);
            }
        }
    }
    Ok(paths)
}

async fn verified_processor(
    app: &tauri::AppHandle,
) -> Result<(PathBuf, ProcessorManifest), String> {
    let paths = processor_paths(app)?;
    tokio::task::spawn_blocking(move || {
        let manifest: ProcessorManifest =
            serde_json::from_str(include_str!("../processor/d2r-audio-mod.json"))
                .map_err(|_| "内置 Mod 加工器构建清单无效，请修复 D2RHub")?;
        let embedded_hash = hash_bytes(EMBEDDED_PROCESSOR);
        if embedded_hash != manifest.sha256 {
            return Err("内置 Mod 加工器构建产物与清单不一致，请重新安装 D2RHub".into());
        }

        // Reuse an already correct resource without touching the disk.
        let mut inspected = Vec::new();
        for path in &paths {
            if !path.is_file() {
                continue;
            }
            match hash_file(path) {
                Ok(actual) if actual == manifest.sha256 => {
                    return Ok((path.clone(), manifest));
                }
                Ok(actual) => {
                    inspected.push(format!("{}（实际 SHA-256: {actual}）", path.display()))
                }
                Err(error) => inspected.push(format!("{}（读取失败: {error}）", path.display())),
            }
        }

        // A stale or missing resource is repaired from the embedded binary.
        for path in &paths {
            match write_atomically(path, EMBEDDED_PROCESSOR) {
                Ok(()) => match hash_file(path) {
                    Ok(actual) if actual == manifest.sha256 => {
                        return Ok((path.clone(), manifest));
                    }
                    Ok(actual) => inspected.push(format!(
                        "{}（写入后校验失败，实际 SHA-256: {actual}）",
                        path.display()
                    )),
                    Err(error) => {
                        inspected.push(format!("{}（写入后读取失败: {error}）", path.display()))
                    }
                },
                Err(error) => {
                    inspected.push(format!("{}（无法写入: {error}）", path.display()));
                }
            }
        }

        Err(format!(
            "内置 Mod 加工器文件损坏，请修复或重新安装 D2RHub（已检查：{}）",
            inspected.join("；")
        ))
    })
    .await
    .map_err(|error| error.to_string())?
}

pub(crate) async fn resolve_processor(app: &tauri::AppHandle) -> Result<PathBuf, String> {
    verified_processor(app).await.map(|(path, _)| path)
}

#[tauri::command]
pub async fn get_bundled_processor_status(app: tauri::AppHandle) -> ProcessorStatus {
    match verified_processor(&app).await {
        Ok((_, manifest)) => ProcessorStatus {
            ready: true,
            capabilities: manifest.capabilities,
            blocking_reason: None,
        },
        Err(error) => ProcessorStatus {
            ready: false,
            capabilities: Vec::new(),
            blocking_reason: Some(error),
        },
    }
}
