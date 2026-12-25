use crate::launch_context::paths_have_same_identity;
use std::path::{Path, PathBuf};
use std::process::Command;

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

    pub(crate) fn close(&self) -> Result<(), String> {
        use std::time::{Duration, Instant};
        use sysinfo::{ProcessesToUpdate, System};
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut system = System::new();
        loop {
            if system.refresh_processes(ProcessesToUpdate::All) == 0 {
                return Err("无法获取进程列表，已停止操作".into());
            }
            let mut agents = Vec::new();
            let mut clients = Vec::new();
            for process in system.processes().values() {
                let name = process.name();
                if name.eq_ignore_ascii_case("Battle.net.exe") {
                    self.check_client(process.exe())?;
                    clients.push(process.pid().as_u32());
                } else if name.eq_ignore_ascii_case("Agent.exe")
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
        let mut system = sysinfo::System::new();
        if system.refresh_processes(sysinfo::ProcessesToUpdate::All) == 0 {
            return Err("无法确认战网进程状态".into());
        }
        let mut count = 0;
        for process in system.processes().values() {
            if process.name().eq_ignore_ascii_case("Battle.net.exe") {
                self.check_client(process.exe())?;
                count += 1;
            }
        }
        Ok(count)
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
            Err("检测到其他或路径不明的战网客户端，请关闭后重试".into())
        }
    }
}

#[cfg(windows)]
use super::account_process::terminate_matching as terminate;
#[cfg(not(windows))]
fn terminate(_: u32, _: impl FnOnce(&Path) -> bool) -> Result<(), String> {
    Err("仅支持 Windows".into())
}

#[cfg(test)]
mod tests {
    use super::*;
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
