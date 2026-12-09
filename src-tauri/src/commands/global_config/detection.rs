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

fn registered_paths(subkey: &str, value: &str) -> std::vec::IntoIter<PathBuf> {
    use winreg::{enums::*, RegKey};
    let mut paths = Vec::new();
    for hive in [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE] {
        for view in [KEY_WOW64_64KEY, KEY_WOW64_32KEY] {
            if let Ok(key) = RegKey::predef(hive).open_subkey_with_flags(subkey, KEY_READ | view) {
                if let Ok(path) = key.get_value::<String, _>(value) {
                    paths.push(PathBuf::from(path.trim().trim_matches('"')));
                }
            }
        }
    }
    paths.into_iter()
}

#[tauri::command(async)]
pub fn detect_blizzard_paths() -> [Option<String>; 2] {
    let installed = |product: &str, exe: &str, directory: bool| {
        let key = format!(r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\{product}");
        registered_paths(&key, "InstallLocation")
            .find(|dir| dir.is_absolute() && dir.join(exe).is_file())
            .map(|dir| {
                if directory { dir } else { dir.join(exe) }
                    .to_string_lossy()
                    .into_owned()
            })
    };
    [
        installed("Battle.net", "Battle.net.exe", false),
        installed("Diablo II Resurrected", "D2R.exe", true),
    ]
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
    let path = PathBuf::from(std::env::var_os("ProgramData")?).join(r"Battle.net\Agent");
    path.is_dir().then(|| path.to_string_lossy().into_owned())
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
    let fallback = match browser_type {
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

    let exe = if browser_type == "edge" {
        "msedge.exe"
    } else {
        "chrome.exe"
    };
    let mut candidates: Vec<_> = registered_paths(
        &format!(r"SOFTWARE\Microsoft\Windows\CurrentVersion\App Paths\{exe}"),
        "",
    )
    .filter(|p| p.is_absolute() && p.file_name().is_some_and(|n| n.eq_ignore_ascii_case(exe)))
    .collect();
    candidates.extend(fallback);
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
#[tauri::command(async)]
pub fn detect_browser_path_by_type(browser_type: String) -> Option<String> {
    detect_browser(&browser_type)
}
