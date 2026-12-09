//! Start Steam with the selected credentials, then dispatch its D2R app.
use crate::error::AppError;
use serde::Serialize;
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    process::Command,
    time::{Duration, Instant},
};
use sysinfo::{ProcessesToUpdate, System};
use winreg::{
    enums::{HKEY_CURRENT_USER, KEY_SET_VALUE},
    RegKey,
};

const STEAM_KEY: &str = r"Software\Valve\Steam";
const APP_ID: u32 = 2536520;

type Accounts = BTreeMap<String, BTreeMap<String, String>>;

#[tauri::command(async)]
pub(crate) fn detect_steam_path() -> Option<String> {
    if let Some(exe) = RegKey::predef(HKEY_CURRENT_USER)
        .open_subkey(STEAM_KEY)
        .ok()
        .and_then(|key| key.get_value::<String, _>("SteamPath").ok())
        .map(|dir| PathBuf::from(dir).join("steam.exe"))
        .filter(|exe| exe.is_absolute() && exe.is_file())
    {
        return Some(exe.to_string_lossy().into_owned());
    }
    [
        r"C:\Program Files (x86)\Steam\steam.exe",
        r"C:\Program Files\Steam\steam.exe",
    ]
    .into_iter()
    .map(PathBuf::from)
    .find(|exe| exe.is_file())
    .or_else(|| {
        steamlocate::SteamDir::locate()
            .ok()
            .map(|dir| dir.path().join("steam.exe"))
            .filter(|exe| exe.is_file())
    })
    .map(|exe| exe.to_string_lossy().into_owned())
}

pub(crate) fn installation(configured: &str) -> Result<steamlocate::SteamDir, AppError> {
    let configured = configured.trim().trim_matches('"');
    if !configured.is_empty() {
        let path = Path::new(configured);
        let root = if path.is_file()
            && path
                .file_name()
                .is_some_and(|s| s.eq_ignore_ascii_case("steam.exe"))
        {
            path.parent().unwrap_or(path)
        } else {
            path
        };
        if !root.is_absolute() || !root.join("steam.exe").is_file() {
            return Err(AppError::ConfigReadError(
                "请选择 Steam 安装目录或其中的 steam.exe".into(),
            ));
        }
        return steamlocate::SteamDir::from_dir(root)
            .map_err(|e| AppError::ConfigReadError(format!("无法打开指定 Steam 安装目录：{e}")));
    }
    steamlocate::SteamDir::locate()
        .map_err(|_| AppError::ConfigReadError("未找到 Steam 客户端".into()))
}

pub(crate) fn game_directory(configured: &str) -> Result<PathBuf, AppError> {
    installed_game(&installation(configured)?)
}

fn installed_game(steam: &steamlocate::SteamDir) -> Result<PathBuf, AppError> {
    let (game, library) = steam
        .find_app(APP_ID)
        .map_err(|e| AppError::ConfigReadError(format!("读取 Steam 游戏库失败：{e}")))?
        .ok_or_else(|| AppError::InvalidGamePath("请先在 Steam 安装暗黑 II 重制版".into()))?;
    let directory = library.resolve_app_dir(&game);
    if !directory.join("D2R.exe").is_file() {
        return Err(AppError::InvalidGamePath(
            "Steam 游戏目录缺少 D2R.exe".into(),
        ));
    }
    Ok(directory)
}

fn read_accounts(root: &Path) -> Result<Accounts, AppError> {
    let file = match fs::read_to_string(root.join("config/loginusers.vdf")) {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Accounts::new()),
        Err(e) => {
            return Err(AppError::ConfigReadError(format!(
                "读取 Steam 账号清单失败：{e}"
            )))
        }
    };
    let (accounts, key) =
        keyvalues_serde::from_str_with_key(file.trim_start_matches('\u{feff}'))
            .map_err(|_| AppError::ConfigReadError("无法读取 Steam 已记住的账号".into()))?;
    if !key.eq_ignore_ascii_case("users") {
        return Err(AppError::ConfigReadError("Steam 账号清单格式无效".into()));
    }
    Ok(accounts)
}

fn account_id(accounts: &Accounts, login: &str) -> Result<u32, AppError> {
    accounts
        .iter()
        .find(|(_, fields)| {
            fields
                .get("AccountName")
                .is_some_and(|name| name.eq_ignore_ascii_case(login))
        })
        .and_then(|(id, _)| id.parse::<u64>().ok())
        .and_then(|id| id.checked_sub(76561197960265728))
        .and_then(|id| u32::try_from(id).ok())
        .filter(|id| *id != 0)
        .ok_or_else(|| {
            AppError::ConfigReadError("请先在本机 Steam 登录此账号并勾选记住我，再试一次".into())
        })
}

#[tauri::command(async)]
pub(crate) fn get_steam_game_directory(steam_path: String) -> Result<PathBuf, AppError> {
    game_directory(&steam_path)
}

#[derive(Serialize)]
pub(crate) struct SteamInstallation {
    game_directory: Option<PathBuf>,
    accounts: Vec<String>,
}

#[tauri::command(async)]
pub(crate) fn get_steam_installation(
    steam_path: Option<String>,
    state: tauri::State<'_, crate::state::SharedState>,
) -> Result<SteamInstallation, AppError> {
    let configured = steam_path.unwrap_or_else(|| {
        state
            .configuration()
            .snapshot()
            .map(|c| c.steam_path.clone())
            .unwrap_or_default()
    });
    inspect_installation(&installation(&configured)?)
}

fn inspect_installation(steam: &steamlocate::SteamDir) -> Result<SteamInstallation, AppError> {
    let mut accounts: Vec<_> = read_accounts(steam.path())?
        .into_values()
        .filter_map(|mut entry| entry.remove("AccountName"))
        .collect();
    accounts.sort_by_key(|name| name.to_ascii_lowercase());
    Ok(SteamInstallation {
        game_directory: installed_game(steam).ok(),
        accounts,
    })
}

fn active_session() -> Option<(u32, u32)> {
    let active = RegKey::predef(HKEY_CURRENT_USER)
        .open_subkey(r"Software\Valve\Steam\ActiveProcess")
        .ok()?;
    Some((
        active.get_value("pid").ok()?,
        active.get_value("ActiveUser").ok()?,
    ))
}

fn select_account(root: &Path, login: &str) -> Result<(), AppError> {
    let accounts = read_accounts(root)?;
    let text = preferred_accounts(accounts, login)?;
    let registry = RegKey::predef(HKEY_CURRENT_USER)
        .open_subkey_with_flags(STEAM_KEY, KEY_SET_VALUE | winreg::enums::KEY_QUERY_VALUE)?;
    let previous = match registry.get_value::<String, _>("AutoLoginUser") {
        Ok(name) => Some(name),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(e.into()),
    };
    registry.set_value("AutoLoginUser", &login)?;
    let Some(text) = text else {
        return Ok(());
    };
    if let Err(error) = super::launch_settings::atomic_write(
        &root.join("config/loginusers.vdf"),
        text.as_bytes(),
        true,
    ) {
        match previous {
            Some(value) => registry.set_value("AutoLoginUser", &value)?,
            None => registry.delete_value("AutoLoginUser")?,
        }
        return Err(error);
    }
    Ok(())
}

fn preferred_accounts(mut accounts: Accounts, login: &str) -> Result<Option<String>, AppError> {
    if !accounts.values().any(|fields| {
        fields
            .get("AccountName")
            .is_some_and(|name| name.eq_ignore_ascii_case(login))
    }) {
        return Ok(None);
    }
    for fields in accounts.values_mut() {
        let selected = fields
            .get("AccountName")
            .is_some_and(|name| name.eq_ignore_ascii_case(login));
        let key = fields
            .keys()
            .find(|k| k.eq_ignore_ascii_case("MostRecent"))
            .cloned()
            .unwrap_or_else(|| "MostRecent".into());
        fields.insert(key, if selected { "1" } else { "0" }.into());
    }
    keyvalues_serde::to_string_with_key(&accounts, "users")
        .map(Some)
        .map_err(|_| AppError::ConfigWriteError("无法更新 Steam 账号选择".into()))
}

pub(crate) struct SteamClient {
    root: PathBuf,
    pid: u32,
    user: u32,
    guard: super::system::LaunchProcessGuard,
}

impl SteamClient {
    fn for_login(root: &Path, exe: &Path, login: &str) -> Option<Self> {
        let target = account_id(&read_accounts(root).ok()?, login).ok()?;
        let (pid, user) = active_session()?;
        if user != target {
            return None;
        }
        let guard = super::system::LaunchProcessGuard::capture(pid, exe)?;
        Some(Self {
            root: root.to_owned(),
            pid,
            user,
            guard,
        })
    }

    pub(crate) fn start_game(&self, args: &[String], marker: &str) -> Result<(), AppError> {
        if !self.guard.is_running() || active_session() != Some((self.pid, self.user)) {
            return Err(AppError::Unknown("Steam 活动账号已变化，已停止队列".into()));
        }
        Command::new(self.root.join("steam.exe"))
            .current_dir(&self.root)
            .arg("-applaunch")
            .arg(APP_ID.to_string())
            .args(args)
            .arg(marker)
            .spawn()?;
        Ok(())
    }
}

/// Keep the client's own login flow (including Steam Guard). Dispatch the game
/// only after ActiveProcess identifies the selected account and the live client.
pub(crate) async fn login_client(
    configured: &str,
    login: &str,
    password: &str,
    cancelled: impl Fn() -> bool,
) -> Result<SteamClient, AppError> {
    let steam = installation(configured)?;
    let root = steam.path();
    let exe = root.join("steam.exe");

    let mut sys = System::new();
    sys.refresh_processes(ProcessesToUpdate::All);
    if cancelled() {
        return Err(AppError::LaunchCancelled);
    }
    if let Some((pid, _)) = active_session() {
        if sys.process(sysinfo::Pid::from_u32(pid)).is_some_and(|p| {
            p.name().eq_ignore_ascii_case("steam.exe")
                && p.exe()
                    .is_some_and(|running| !super::system::executable_paths_match(running, &exe))
        }) {
            return Err(AppError::ConfigReadError(
                "正在运行的 Steam 来自其他安装目录，请先退出它或修改 Hub 中的 Steam 路径".into(),
            ));
        }
    }
    if let Some(client) = SteamClient::for_login(root, &exe, login) {
        return Ok(client);
    }
    if let Some(previous) = sys.processes().values().find(|p| {
        p.exe()
            .is_some_and(|path| super::system::executable_paths_match(path, &exe))
    }) {
        let session = active_session();
        if session.map(|(pid, _)| pid) != Some(previous.pid().as_u32()) {
            return Err(AppError::ConfigReadError(
                "Steam 会话尚未就绪，已停止切号".into(),
            ));
        }
        let client_guard =
            super::system::LaunchProcessGuard::capture(previous.pid().as_u32(), &exe)
                .ok_or_else(|| AppError::Unknown("无法核对原 Steam 进程".into()))?;
        let game_exe = installed_game(&steam)?.join("D2R.exe");
        let games = sys
            .processes()
            .values()
            .filter(|p| {
                p.exe()
                    .is_some_and(|path| super::system::executable_paths_match(path, &game_exe))
            })
            .map(|p| {
                super::system::LaunchProcessGuard::capture(p.pid().as_u32(), &game_exe)
                    .ok_or_else(|| AppError::Unknown("无法核对已有游戏进程，已停止切号".into()))
            })
            .collect::<Result<Vec<_>, _>>()?;
        if cancelled() {
            return Err(AppError::LaunchCancelled);
        }
        if active_session() != session || !client_guard.is_running() || !previous.kill() {
            return Err(AppError::Unknown(
                "无法结束已核实的 Steam 客户端，已停止切号".into(),
            ));
        }
        let start = Instant::now();
        while !client_guard.has_exited() {
            if cancelled() {
                return Err(AppError::LaunchCancelled);
            }
            if start.elapsed() >= Duration::from_secs(15) {
                return Err(AppError::Unknown("等待 Steam 客户端退出超时".into()));
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        if !games.is_empty() {
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
        if games.iter().any(|g| !g.is_running()) {
            return Err(AppError::Unknown(
                "Steam 退出后已有游戏进程已结束，已停止队列".into(),
            ));
        }
    }
    if cancelled() {
        return Err(AppError::LaunchCancelled);
    }
    select_account(root, login)?;
    Command::new(&exe)
        .current_dir(root)
        .args(["-login", login, password])
        .spawn()?;
    let start = Instant::now();
    let client = loop {
        if cancelled() {
            return Err(AppError::LaunchCancelled);
        }
        if let Some(client) = SteamClient::for_login(root, &exe, login) {
            break client;
        }
        if start.elapsed() > Duration::from_secs(180) {
            return Err(AppError::Unknown(
                "Steam 未切换到目标账号或尚未完成 Steam Guard；已停止队列并保留当前客户端".into(),
            ));
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    };
    if cancelled() {
        return Err(AppError::LaunchCancelled);
    }
    Ok(client)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn custom_client_directory_and_executable_read_the_same_remembered_accounts() {
        let root = std::env::temp_dir().join(format!("steam path {}", uuid::Uuid::new_v4()));
        fs::create_dir_all(root.join("config")).unwrap();
        let exe = root.join("steam.exe");
        fs::write(&exe, []).unwrap();
        fs::write(
            root.join("config/loginusers.vdf"),
            r#""users" {
            "76561197960265730" { "AccountName" "bravo" }
            "76561197960265729" { "AccountName" "alpha" }
        }"#,
        )
        .unwrap();
        for path in [&root, &exe] {
            let source = installation(path.to_str().unwrap()).unwrap();
            assert_eq!(source.path(), root);
            let info = inspect_installation(&source).unwrap();
            assert_eq!(info.accounts, ["alpha", "bravo"]);
            assert!(info.game_directory.is_none());
            assert_eq!(
                account_id(&read_accounts(source.path()).unwrap(), "BRAVO").unwrap(),
                2
            );
        }
        assert!(installation(root.join("missing").to_str().unwrap()).is_err());
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn resolves_game_in_a_second_library_without_a_battle_net_directory() {
        let root = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        let steam = root.join("Steam");
        let library = root.join("CustomLibrary");
        let game = library.join("steamapps/common/D2R Steam");
        fs::create_dir_all(&game).unwrap();
        fs::create_dir_all(steam.join("steamapps")).unwrap();
        fs::write(game.join("D2R.exe"), []).unwrap();
        fs::write(steam.join("steam.exe"), []).unwrap();
        fs::write(
            steam.join("steamapps/libraryfolders.vdf"),
            format!(
                r#""libraryfolders" {{ "0" {{ "path" "{}" }} }}"#,
                library.display().to_string().replace('\\', "/")
            ),
        )
        .unwrap();
        fs::write(
            library.join("steamapps/appmanifest_2536520.acf"),
            r#""AppState" { "appid" "2536520" "installdir" "D2R Steam" }"#,
        )
        .unwrap();
        assert_eq!(game_directory(steam.to_str().unwrap()).unwrap(), game);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn selects_b_by_login_name_and_preserves_the_other_saved_fields() {
        let fixture = r#""users" {
            "76561197960265729" { "AccountName" "alpha" "MostRecent" "1" "PersonaName" "shared" }
            "76561197960265730" { "AccountName" "bravo" "mostrecent" "0" "PersonaName" "shared" "RememberPassword" "1" }
        }"#;
        let before: Accounts = keyvalues_serde::from_str(fixture).unwrap();
        assert_eq!(account_id(&before, "BRAVO").unwrap(), 2);
        assert!(account_id(&before, "shared").is_err());
        assert!(preferred_accounts(before.clone(), "new-login")
            .unwrap()
            .is_none());
        let serialized = preferred_accounts(before.clone(), "BRAVO")
            .unwrap()
            .unwrap();
        let (after, key): (Accounts, _) = keyvalues_serde::from_str_with_key(&serialized).unwrap();
        assert_eq!(key, "users");
        let mut expected = before;
        expected
            .get_mut("76561197960265729")
            .unwrap()
            .insert("MostRecent".into(), "0".into());
        expected
            .get_mut("76561197960265730")
            .unwrap()
            .insert("mostrecent".into(), "1".into());
        assert_eq!(after, expected);
    }
}
