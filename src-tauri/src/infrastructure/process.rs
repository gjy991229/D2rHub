use crate::launch_context::paths_have_same_identity;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

#[derive(Debug)]
enum ScanError {
    Unconfirmed(u32, String),
    Stop(String),
}

fn retry_client_scan(
    mut scan: impl FnMut() -> Result<Vec<u32>, ScanError>,
    delay: Duration,
) -> Result<Vec<u32>, String> {
    let mut retries = 4;
    loop {
        match scan() {
            Ok(clients) => return Ok(clients),
            Err(ScanError::Stop(error)) => return Err(error),
            Err(ScanError::Unconfirmed(pid, reason)) if retries == 0 => {
                log::warn!("战网客户端路径复核失败，PID {pid}，{reason}");
                return Err(format!(
                    "多次检查仍无法确认战网客户端路径（PID {pid}），请关闭战网后重试"
                ));
            }
            Err(ScanError::Unconfirmed(..)) => {
                retries -= 1;
                std::thread::sleep(delay);
            }
        }
    }
}

#[cfg(target_os = "windows")]
use std::os::windows::process::CommandExt;

static SHARED_SYSTEM: std::sync::OnceLock<std::sync::Mutex<sysinfo::System>> =
    std::sync::OnceLock::new();

pub(crate) fn shared_system() -> &'static std::sync::Mutex<sysinfo::System> {
    SHARED_SYSTEM.get_or_init(|| std::sync::Mutex::new(sysinfo::System::new()))
}

pub(crate) fn silent_cmd(program: &str) -> Command {
    let mut cmd = Command::new(program);
    #[cfg(target_os = "windows")]
    cmd.creation_flags(0x08000000);
    cmd
}

#[derive(Clone)]
pub(crate) struct BattleNetProcesses {
    client: PathBuf,
    agent_root: Option<PathBuf>,
}

impl BattleNetProcesses {
    pub(crate) fn new(client: &Path, configured_agent: &str) -> Self {
        let configured = Path::new(configured_agent);
        let agent_root = if configured.is_absolute()
            && configured.is_dir()
            && configured
                .file_name()
                .is_some_and(|v| v.eq_ignore_ascii_case("Agent"))
            && configured
                .parent()
                .and_then(Path::file_name)
                .is_some_and(|v| v.eq_ignore_ascii_case("Battle.net"))
        {
            Some(configured.to_owned())
        } else {
            std::env::var_os("ProgramData")
                .map(|p| PathBuf::from(p).join("Battle.net").join("Agent"))
        };
        Self {
            client: client.to_owned(),
            agent_root,
        }
    }

    pub(crate) fn is_agent(&self, path: &Path) -> bool {
        let (Some(root), Some(dir)) = (&self.agent_root, path.parent()) else {
            return false;
        };
        if !path
            .file_name()
            .is_some_and(|v| v.eq_ignore_ascii_case("Agent.exe"))
        {
            return false;
        }
        // Agent.exe can live directly under Agent or under a versioned Agent.N directory.
        paths_have_same_identity(dir, root)
            || (dir.file_name().and_then(|v| v.to_str()).is_some_and(|v| {
                v.to_ascii_lowercase()
                    .strip_prefix("agent.")
                    .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
            }) && dir
                .parent()
                .is_some_and(|p| paths_have_same_identity(p, root)))
    }

    pub(crate) fn stop_agent(&self, pid: u32) -> Result<(), String> {
        terminate(pid, |path| self.is_agent(path))
    }

    fn validate_clients<'a>(
        &self,
        clients: impl Iterator<Item = (u32, Option<&'a Path>)>,
        probe: impl Fn(u32) -> Result<PathBuf, String>,
    ) -> Result<Vec<u32>, ScanError> {
        let mut verified = Vec::new();
        let mut pending = None;
        for (pid, path) in clients {
            // sysinfo can cache an empty image path when a process is starting or exiting.
            match path.filter(|p| !p.as_os_str().is_empty()) {
                Some(path) => self.check_client(Some(path)),
                None => match probe(pid) {
                    Ok(path) => self.check_client(Some(&path)),
                    Err(reason) => {
                        // Still check every other client. A known conflict is always terminal.
                        pending = Some(ScanError::Unconfirmed(pid, reason));
                        continue;
                    }
                },
            }
            .map_err(ScanError::Stop)?;
            verified.push(pid);
        }
        match pending {
            Some(error) => Err(error),
            None => Ok(verified),
        }
    }

    pub(crate) fn refresh_clients(&self, system: &mut sysinfo::System) -> Result<Vec<u32>, String> {
        retry_client_scan(
            || {
                if system.refresh_processes(sysinfo::ProcessesToUpdate::All) == 0 {
                    return Err(ScanError::Stop("无法确认战网进程状态".into()));
                }
                let clients = system
                    .processes()
                    .values()
                    .filter(|p| p.name().eq_ignore_ascii_case("Battle.net.exe"))
                    .map(|p| (p.pid().as_u32(), p.exe()));
                self.validate_clients(clients, live_image_path)
            },
            Duration::from_millis(100),
        )
    }

    pub(crate) fn close(&self) -> Result<(), String> {
        use std::time::Instant;
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut system = sysinfo::System::new();
        loop {
            let clients = self.refresh_clients(&mut system)?;
            let mut agents = Vec::new();
            for process in system.processes().values() {
                if process.name().eq_ignore_ascii_case("Agent.exe")
                    && process.exe().is_some_and(|p| self.is_agent(p))
                {
                    agents.push(process.pid().as_u32());
                }
            }
            if agents.is_empty() && clients.is_empty() {
                return Ok(());
            }
            if Instant::now() >= deadline {
                return Err("未确认战网或其 Agent 退出，已停止操作".into());
            }
            // Processes may exit between enumeration and opening a handle. Verify by rescanning.
            for pid in agents {
                let _ = self.stop_agent(pid);
            }
            for pid in clients {
                let _ = terminate(pid, |path| paths_have_same_identity(path, &self.client));
            }
            std::thread::sleep(Duration::from_millis(150));
        }
    }

    pub(crate) fn count_clients(&self) -> Result<usize, String> {
        Ok(self.refresh_clients(&mut sysinfo::System::new())?.len())
    }

    // Snapshot staging can take seconds. Check again just before reading the shared registry.
    pub(crate) fn verify_auth_source(&self, require_closed: bool) -> Result<(), String> {
        match (require_closed, self.count_clients()?) {
            (true, 0) | (false, 1..) => Ok(()),
            (true, _) => Err("战网已重新启动，已停止认证回写".into()),
            (false, 0) => Err("战网已退出，已停止认证回写".into()),
        }
    }

    pub(crate) fn check_client(&self, path: Option<&Path>) -> Result<(), String> {
        if path.is_some_and(|p| paths_have_same_identity(p, &self.client)) {
            Ok(())
        } else {
            Err("检测到与配置路径不符的战网客户端，请关闭后重试".into())
        }
    }
}

#[cfg(windows)]
use super::account_process::{live_image_path, terminate_matching as terminate};
#[cfg(not(windows))]
fn live_image_path(_: u32) -> Result<PathBuf, String> {
    Err("仅支持 Windows".into())
}
#[cfg(not(windows))]
fn terminate(_: u32, _: impl FnOnce(&Path) -> bool) -> Result<(), String> {
    Err("仅支持 Windows".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_and_empty_paths_use_native_identity() {
        let scope = BattleNetProcesses::new(Path::new("client/Battle.net.exe"), "");
        let clients = [
            (1, None),
            (2, Some(Path::new(""))),
            (3, Some(scope.client.as_path())),
        ];
        let verified = scope
            .validate_clients(clients.into_iter(), |pid| {
                assert_ne!(pid, 3);
                Ok(scope.client.clone())
            })
            .unwrap();
        assert_eq!(verified, [1, 2, 3]);
        assert!(matches!(
            scope.validate_clients([(1, None)].into_iter(), |_| Ok(
                "other/Battle.net.exe".into()
            )),
            Err(ScanError::Stop(_))
        ));
    }

    #[test]
    fn rescan_uses_only_the_latest_clients_after_exit_or_recovery() {
        let scope = BattleNetProcesses::new(Path::new("client/Battle.net.exe"), "");
        for exited in [true, false] {
            let mut scans = 0;
            let verified = retry_client_scan(
                || {
                    scans += 1;
                    let mut clients = vec![(1, None)];
                    if scans == 1 {
                        clients.push((2, Some(scope.client.as_path())));
                    } else if exited {
                        clients.clear();
                    }
                    scope.validate_clients(clients.into_iter(), |_| {
                        if scans == 1 {
                            Err("进程状态未知".into())
                        } else {
                            Ok(scope.client.clone())
                        }
                    })
                },
                Duration::ZERO,
            )
            .unwrap();
            assert_eq!(scans, 2);
            assert_eq!(verified, if exited { vec![] } else { vec![1] });
        }
    }

    #[test]
    fn unresolved_client_cannot_hide_a_conflict_in_the_same_scan() {
        let scope = BattleNetProcesses::new(Path::new("client/Battle.net.exe"), "");
        let mut scans = 0;
        let error = retry_client_scan(
            || {
                scans += 1;
                let clients = [(1, None), (2, Some(Path::new("other/Battle.net.exe")))];
                scope.validate_clients(clients.into_iter(), |_| Err("进程已退出".into()))
            },
            Duration::ZERO,
        )
        .unwrap_err();
        assert_eq!(scans, 1);
        assert!(error.contains("路径不符"));
    }

    #[test]
    fn persistent_unknown_path_blocks_after_bounded_retries() {
        let scope = BattleNetProcesses::new(Path::new("client/Battle.net.exe"), "");
        let mut scans = 0;
        let error = retry_client_scan(
            || {
                scans += 1;
                scope.validate_clients([(42, None)].into_iter(), |_| Err("拒绝访问".into()))
            },
            Duration::ZERO,
        )
        .unwrap_err();
        assert_eq!(scans, 5);
        assert!(error.contains("PID 42"));
    }

    #[cfg(windows)]
    #[test]
    fn native_probe_recognizes_current_process_and_rejects_exited_child() {
        let actual = live_image_path(std::process::id()).unwrap();
        assert!(paths_have_same_identity(
            &actual,
            &std::env::current_exe().unwrap()
        ));
        let mut child = silent_cmd("cmd.exe")
            .args(["/d", "/c", "exit 0"])
            .spawn()
            .unwrap();
        child.wait().unwrap();
        assert!(live_image_path(child.id()).is_err());
    }

    #[test]
    fn restricts_clients_and_agents_to_their_own_paths() {
        let scope = BattleNetProcesses {
            client: "client/Battle.net.exe".into(),
            agent_root: Some("Battle.net/Agent".into()),
        };
        assert!(scope
            .check_client(Some(Path::new("client/Battle.net.exe")))
            .is_ok());
        assert!(scope.check_client(None).is_err());
        assert!(scope
            .check_client(Some(Path::new("other/Battle.net.exe")))
            .is_err());
        for name in [
            "Battle.net/Agent/Agent.exe",
            "Battle.net/Agent/Agent.123/AGENT.EXE",
        ] {
            assert!(scope.is_agent(Path::new(name)));
        }
        for name in [
            "other/Agent.exe",
            "Battle.net/Agent2/Agent.exe",
            "Battle.net/Agent/other/Agent.exe",
            "Battle.net/Agent/Agent.123/helper.exe",
        ] {
            assert!(!scope.is_agent(Path::new(name)));
        }
    }
}
