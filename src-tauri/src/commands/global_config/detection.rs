use std::path::{Path, PathBuf};

pub(crate) fn repair_auxiliary_path(
    state: &crate::state::SharedState,
    app: &tauri::AppHandle,
    browser: bool,
) -> Result<super::GlobalConfig, crate::error::AppError> {
    use crate::error::AppError;
    let current = state
        .configuration()
        .snapshot()
        .ok_or_else(|| AppError::ConfigReadError("配置尚未加载".into()))?;
    if (browser && Path::new(&current.browser_path).is_file())
        || (!browser
            && Path::new(&current.app_data_roaming_bnet_path)
                .join("Battle.net.config")
                .is_file())
    {
        return Ok(current);
    }
    super::mutate_loaded_global_config(state, app, |config| {
        let (current, detected, label) = if browser {
            let detected = if Path::new(&config.browser_path).is_file() {
                None
            } else {
                detect_browser_path_by_type(config.browser_type.clone())
            };
            (&mut config.browser_path, detected, "隔离浏览器")
        } else {
            let detected = if Path::new(&config.app_data_roaming_bnet_path)
                .join("Battle.net.config")
                .is_file()
            {
                None
            } else {
                detect_app_data_roaming_bnet_path()
            };
            (
                &mut config.app_data_roaming_bnet_path,
                detected,
                "Battle.net 数据目录",
            )
        };
        let valid = if browser {
            Path::new(current).is_file()
        } else {
            Path::new(current).join("Battle.net.config").is_file()
        };
        if valid {
            return Ok(false);
        }
        let path = detected.ok_or_else(|| AppError::ConfigReadError(format!(
            "{label}路径无效（{current}），自动探测未找到可用位置。请在设置 → 运行环境 → 辅助路径与浏览器中重新选择。"
        )))?;
        *current = path;
        Ok(true)
    })?;
    state
        .configuration()
        .snapshot()
        .ok_or_else(|| AppError::ConfigReadError("配置尚未加载".into()))
}

mod ntfs;

fn is_saved_games_name(name: &std::ffi::OsStr) -> bool {
    name.eq_ignore_ascii_case("Saved Games") || name == "保存的游戏"
}

const GAME_NAMES: [&str; 2] = ["Diablo II Resurrected", "Diablo II Resurrected (CN)"];

fn default_saved_games() -> Option<PathBuf> {
    use windows::Win32::{
        System::Com::CoTaskMemFree,
        UI::Shell::{FOLDERID_SavedGames, SHGetKnownFolderPath, KF_FLAG_DONT_VERIFY},
    };
    if let Ok(raw) =
        unsafe { SHGetKnownFolderPath(&FOLDERID_SavedGames, KF_FLAG_DONT_VERIFY, None) }
    {
        let path = unsafe { raw.to_string() };
        unsafe { CoTaskMemFree(Some(raw.0.cast())) };
        if let Ok(path) = path {
            return Some(PathBuf::from(path));
        }
    }
    dirs::home_dir().map(|home| home.join("Saved Games"))
}

fn detect_saved_games_path_for_edition(cn: bool) -> Option<String> {
    let folder = default_saved_games()?.join(GAME_NAMES[usize::from(cn)]);
    folder
        .is_dir()
        .then(|| folder.to_string_lossy().into_owned())
}

#[tauri::command]
pub fn prepare_saved_games_folder(path: String) -> Result<(), crate::error::AppError> {
    let folder = Path::new(&path);
    let matches = folder.file_name().is_some_and(|name| {
        GAME_NAMES
            .iter()
            .any(|game| name.eq_ignore_ascii_case(game))
    });
    if !folder.is_absolute() || !matches || !folder.is_dir() {
        return Err(crate::error::AppError::ConfigReadError(
            "无效的游戏配置目录".into(),
        ));
    }
    crate::infrastructure::launch_settings::ensure_template(folder)
}

#[derive(Clone, serde::Serialize)]
pub struct ScanProgress {
    drive: String,
    completed: usize,
    total: usize,
    directories: usize,
}

static ACTIVE_SCAN: std::sync::Mutex<
    Option<(String, std::sync::Arc<std::sync::atomic::AtomicBool>)>,
> = std::sync::Mutex::new(None);

#[tauri::command]
pub fn cancel_saved_games_scan(id: String) {
    if let Some((active, flag)) = ACTIVE_SCAN
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
    {
        if active == &id {
            flag.store(true, std::sync::atomic::Ordering::Relaxed);
        }
    }
}

fn scan_drive(
    root: &Path,
    cancelled: &std::sync::atomic::AtomicBool,
    mut progress: impl FnMut(),
    found: &mut [Vec<String>; 2],
) -> Result<(), String> {
    use std::os::windows::fs::MetadataExt;
    let mut pending = vec![root.to_owned()];
    while let Some(folder) = pending.pop() {
        if cancelled.load(std::sync::atomic::Ordering::Relaxed) {
            return Err("检索已取消".into());
        }
        progress();
        let saved = folder.file_name().is_some_and(is_saved_games_name);
        let Ok(entries) = std::fs::read_dir(folder) else {
            continue;
        };
        for entry in entries.flatten() {
            if cancelled.load(std::sync::atomic::Ordering::Relaxed) {
                return Err("检索已取消".into());
            }
            if !entry.file_type().is_ok_and(|t| t.is_dir()) {
                continue;
            }
            let Ok(meta) = entry.metadata() else { continue };
            if meta.file_attributes() & 0x400 != 0 {
                continue;
            }
            if saved {
                if let Some(index) = GAME_NAMES
                    .iter()
                    .position(|name| entry.file_name().eq_ignore_ascii_case(name))
                {
                    found[index].push(entry.path().to_string_lossy().into_owned());
                }
            } else {
                pending.push(entry.path());
            }
        }
    }
    Ok(())
}

#[tauri::command(async)]
pub fn scan_saved_games(
    id: String,
    deep: Option<bool>,
    progress: tauri::ipc::Channel<ScanProgress>,
) -> Result<[Vec<String>; 2], String> {
    use windows::Win32::Storage::FileSystem::{GetDriveTypeW, GetLogicalDrives};
    let cancelled = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    {
        let mut active = ACTIVE_SCAN.lock().unwrap_or_else(|e| e.into_inner());
        if active.is_some() {
            return Err("已有存档检索正在运行".into());
        }
        *active = Some((id, cancelled.clone()));
    }
    let result = (|| {
        let mask = unsafe { GetLogicalDrives() };
        let roots: Vec<_> = (0u8..26)
            .filter(|i| mask & (1u32 << i) != 0)
            .map(|i| format!("{}:\\", (b'A' + i) as char))
            .filter(
                |root| unsafe { GetDriveTypeW(&windows::core::HSTRING::from(root.as_str())) } == 3,
            )
            .collect();
        let mut found = [Vec::new(), Vec::new()];
        let mut add_folder = |saved: PathBuf| {
            for (index, name) in GAME_NAMES.iter().enumerate() {
                let dir = saved.join(name);
                if dir.is_dir() {
                    found[index].push(dir.to_string_lossy().into_owned());
                }
            }
        };
        if let Some(saved) = default_saved_games() {
            add_folder(saved);
        }
        for drive in &roots {
            for name in ["Saved Games", "保存的游戏"] {
                add_folder(Path::new(drive).join(name));
            }
            if let Ok(profiles) = std::fs::read_dir(Path::new(drive).join("Users")) {
                for profile in profiles.flatten() {
                    add_folder(profile.path().join("Saved Games"));
                }
            }
        }
        let mut count = 0;
        for (completed, drive) in roots.iter().enumerate() {
            let mut last = None;
            if !deep.unwrap_or(false) {
                break;
            }
            let mut report = || {
                count += 1;
                if last.is_none_or(|time: std::time::Instant| time.elapsed().as_millis() >= 200) {
                    if progress
                        .send(ScanProgress {
                            drive: drive.clone(),
                            completed,
                            total: roots.len(),
                            directories: count,
                        })
                        .is_err()
                    {
                        cancelled.store(true, std::sync::atomic::Ordering::Relaxed);
                    }
                    last = Some(std::time::Instant::now());
                }
            };
            if let Some(indexed) = ntfs::scan(Path::new(drive), &cancelled, &mut report) {
                for (target, paths) in found.iter_mut().zip(indexed) {
                    target.extend(paths);
                }
            } else {
                scan_drive(Path::new(drive), &cancelled, report, &mut found)?;
            }
        }
        for paths in &mut found {
            paths.sort_by_key(|p| p.to_lowercase());
            paths.dedup_by(|a, b| a.eq_ignore_ascii_case(b));
        }
        Ok(found)
    })();
    *ACTIVE_SCAN.lock().unwrap_or_else(|e| e.into_inner()) = None;
    result
}

#[cfg(test)]
mod saved_games_tests {
    use super::*;

    #[test]
    fn quick_search_includes_detected_folders_without_walking_the_volume() {
        let start = std::time::Instant::now();
        let results = scan_saved_games(
            "quick-test".into(),
            Some(false),
            tauri::ipc::Channel::new(|_| panic!("quick search started a volume walk")),
        )
        .unwrap();
        for (index, paths) in results.iter().enumerate() {
            if let Some(expected) = detect_saved_games_path_for_edition(index == 1) {
                assert!(paths
                    .iter()
                    .any(|path| path.eq_ignore_ascii_case(&expected)));
            }
        }
        eprintln!(
            "Quick search: {} locations in {:?}",
            results.iter().map(Vec::len).sum::<usize>(),
            start.elapsed()
        );
    }

    #[test]
    fn scan_matches_only_game_directories_directly_under_saved_games() {
        let root = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        let saved = root.join("user").join("Saved Games");
        for name in GAME_NAMES {
            std::fs::create_dir_all(saved.join(name)).unwrap();
            std::fs::create_dir_all(root.join(name)).unwrap();
        }
        let mut found = [Vec::new(), Vec::new()];
        let cancelled = std::sync::atomic::AtomicBool::new(false);
        scan_drive(&root, &cancelled, || {}, &mut found).unwrap();
        for (i, paths) in found.iter().enumerate() {
            assert_eq!(paths, &[saved.join(GAME_NAMES[i]).to_string_lossy()]);
        }
        cancelled.store(true, std::sync::atomic::Ordering::Relaxed);
        assert!(scan_drive(&root, &cancelled, || {}, &mut found).is_err());
        std::fs::remove_dir_all(root).unwrap();
    }
}

/// 自动探测国服游戏存档路径。
#[tauri::command]
pub fn detect_saved_games_path() -> Option<String> {
    detect_saved_games_path_for_edition(true)
}

/// 自动探测国际服游戏存档路径。
#[tauri::command]
pub fn detect_global_saved_games_path() -> Option<String> {
    detect_saved_games_path_for_edition(false)
}

/// 检测 ProgramData 下的 Agent 路径。
#[tauri::command]
pub fn detect_program_data_agent_path() -> Option<String> {
    let path = r"C:\ProgramData\Battle.net\Agent";
    Path::new(path).exists().then(|| path.to_string())
}

/// 检测 AppData\Roaming\Battle.net 路径。
#[tauri::command]
pub fn detect_app_data_roaming_bnet_path() -> Option<String> {
    let battle_net = dirs::config_dir()?.join("Battle.net");
    battle_net
        .exists()
        .then(|| battle_net.to_string_lossy().to_string())
}

fn browser_candidates(browser_type: &str) -> Vec<PathBuf> {
    let mut candidates = match browser_type {
        "edge" => vec![
            PathBuf::from(r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe"),
            PathBuf::from(r"C:\Program Files\Microsoft\Edge\Application\msedge.exe"),
        ],
        "chrome" => vec![
            PathBuf::from(r"C:\Program Files\Google\Chrome\Application\chrome.exe"),
            PathBuf::from(r"C:\Program Files (x86)\Google\Chrome\Application\chrome.exe"),
        ],
        _ => return Vec::new(),
    };

    if let Some(local) = dirs::data_local_dir() {
        let local_path = match browser_type {
            "edge" => local.join("Microsoft/Edge/Application/msedge.exe"),
            "chrome" => local.join("Google/Chrome/Application/chrome.exe"),
            _ => unreachable!(),
        };
        candidates.push(local_path);
    }
    candidates
}

fn detect_browser(browser_type: &str) -> Option<String> {
    browser_candidates(browser_type)
        .into_iter()
        .find(|path| path.exists())
        .map(|path| path.to_string_lossy().to_string())
}

/// 自动探测浏览器路径（Edge 优先，其次 Chrome）。
#[tauri::command]
pub fn detect_browser_path() -> Option<(String, String)> {
    ["edge", "chrome"].into_iter().find_map(|browser_type| {
        detect_browser(browser_type).map(|path| (path, browser_type.to_string()))
    })
}

/// 根据选择的浏览器类型自动探测路径。
#[tauri::command]
pub fn detect_browser_path_by_type(browser_type: String) -> Option<String> {
    detect_browser(&browser_type)
}
