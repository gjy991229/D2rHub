use std::collections::HashSet;
use std::path::PathBuf;

/// Battle.net starts the game indirectly. Only a unique game first seen after
/// a successful command can be associated with this launch.
#[derive(Default)]
pub(super) struct BattleNetGameTracker {
    excluded: HashSet<u32>,
    submitted: bool,
    pending: Option<u32>,
}

impl BattleNetGameTracker {
    pub(super) fn submitted(&mut self, baseline: Vec<u32>) {
        if !self.submitted {
            self.excluded.extend(baseline);
            self.submitted = true;
        }
    }

    pub(super) fn may_submit(&self, clients: usize) -> bool {
        clients > 5 && self.pending.is_none()
    }

    pub(super) fn timeout_error(&self, last_error: Option<String>) -> String {
        last_error.unwrap_or_else(|| {
            if self.submitted {
                "等待游戏进程启动超时".into()
            } else {
                "战网客户端加载超时，尚未发送游戏启动指令".into()
            }
        })
    }

    pub(super) fn observe(
        &mut self,
        games: &[(u32, Option<PathBuf>)],
    ) -> Result<Option<(u32, PathBuf)>, &'static str> {
        if !self.submitted {
            self.excluded.extend(games.iter().map(|(pid, _)| *pid));
            return Ok(None);
        }
        let mut candidates = games.iter().filter(|(pid, _)| !self.excluded.contains(pid));
        let candidate = candidates.next();
        if candidates.next().is_some() {
            return Err("同时检测到多个新游戏进程，无法确认账号归属，已停止启动");
        }
        if self.pending.is_some() && self.pending != candidate.map(|(pid, _)| *pid) {
            return Err("新游戏进程在确认路径前已退出，已停止启动");
        }
        let Some((pid, executable)) = candidate else {
            return Ok(None);
        };
        // Startup can precede permission to query the executable. Do not send
        // another command, guess a path, or switch to a different process.
        self.pending = Some(*pid);
        Ok(executable.clone().map(|path| (*pid, path)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preexisting_and_pre_submission_games_are_never_claimed() {
        let mut tracker = BattleNetGameTracker::default();
        let game = |pid| (pid, Some(PathBuf::from("D2R.exe")));
        assert_eq!(tracker.observe(&[game(1)]), Ok(None));
        // The first command failed. Another process appeared before the retry.
        assert_eq!(tracker.observe(&[game(1), game(2)]), Ok(None));
        tracker.submitted(vec![2, 3]);
        assert_eq!(tracker.observe(&[game(1), game(2), game(3)]), Ok(None));
        tracker.submitted(vec![1, 2, 3, 4]);
        assert_eq!(tracker.observe(&[game(4)]), Ok(Some((4, "D2R.exe".into()))));
    }

    #[test]
    fn multiple_new_games_are_ambiguous_even_if_only_one_path_is_readable() {
        let mut tracker = BattleNetGameTracker::default();
        tracker.submitted(vec![]);
        let first = (11, Some(PathBuf::from("D2R.exe")));
        assert!(tracker.observe(&[first.clone(), (12, None)]).is_err());
        assert!(tracker
            .observe(&[first, (12, Some("other/D2R.exe".into()))])
            .is_err());
    }

    #[test]
    fn missing_path_waits_for_the_same_pid_without_resubmitting() {
        let mut tracker = BattleNetGameTracker::default();
        tracker.submitted(vec![]);
        assert!(tracker.may_submit(6));
        assert_eq!(tracker.observe(&[(8, None)]), Ok(None));
        assert!(!tracker.may_submit(6));
        assert!(tracker.observe(&[(9, Some("D2R.exe".into()))]).is_err());
        assert!(tracker.observe(&[]).is_err());
        assert_eq!(
            tracker.observe(&[(8, Some("D2R.exe".into()))]),
            Ok(Some((8, "D2R.exe".into())))
        );
    }
}
