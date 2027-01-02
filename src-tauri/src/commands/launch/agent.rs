use super::GlobalConfig;
use std::time::Duration;

/// One target per game launch. Battle.net can start a replacement Agent to
/// finish loading. The pre-launch and authentication cleanup are independent.
#[derive(Default)]
pub(super) enum AgentControl {
    #[default]
    Waiting,
    Locked {
        pid: u32,
        since: Duration,
    },
    Retry(u32),
    Observe,
    Done,
}

impl AgentControl {
    pub(super) async fn poll<F: std::future::Future<Output = Result<(), String>>>(
        &mut self,
        config: &GlobalConfig,
        elapsed: Duration,
        agents: &[u32],
        clients: usize,
        stop: impl FnOnce(u32) -> F,
        mut emit: impl FnMut(&str, &str, &str),
    ) {
        if config.agent_mode == 3 {
            return;
        }

        let (pid, retry) = match *self {
            Self::Done => return,
            Self::Observe => {
                if let Some(pid) = agents.first() {
                    emit(
                        "game",
                        "running",
                        &format!("检测到战网 Agent 再次运行，已保留 (PID: {pid})"),
                    );
                    *self = Self::Done;
                }
                return;
            }
            Self::Retry(pid) => {
                // A failed stop can race with a natural exit. Never transfer
                // the retry to a replacement or wait for a PID to reappear.
                if !agents.contains(&pid)
                    || (config.agent_mode == 2 && clients < config.agent_threshold as usize)
                {
                    *self = Self::Done;
                    return;
                }
                (pid, true)
            }
            Self::Waiting | Self::Locked { .. } => {
                let (pid, since) = match *self {
                    Self::Locked { pid, since } if agents.contains(&pid) => (pid, since),
                    _ => {
                        let Some(&pid) = agents.first() else {
                            *self = Self::Waiting;
                            return;
                        };
                        *self = Self::Locked {
                            pid,
                            since: elapsed,
                        };
                        emit(
                            "game",
                            "running",
                            &format!("已锁定战网 Agent 进程 (PID: {pid})"),
                        );
                        (pid, elapsed)
                    }
                };
                let due = match config.agent_mode {
                    2 => clients >= config.agent_threshold as usize,
                    _ => elapsed.saturating_sub(since).as_secs_f64() >= config.agent_delay_secs,
                };
                if !due {
                    return;
                }
                (pid, false)
            }
        };

        match stop(pid).await {
            Ok(()) => {
                *self = Self::Observe;
                emit(
                    "game",
                    "running",
                    &format!("已确认战网 Agent 退出 (PID: {pid})"),
                );
            }
            Err(error) => {
                let next = if retry {
                    *self = Self::Done;
                    "已停止重试"
                } else {
                    *self = Self::Retry(pid);
                    "下一轮仅复查原进程"
                };
                emit(
                    "game",
                    "warning",
                    &format!("未确认战网 Agent 退出，{next} (PID: {pid}): {error}"),
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::game_process::BattleNetGameTracker;
    use super::*;
    use std::future::ready;

    #[tokio::test]
    async fn issue_42_replacement_can_finish_loading_with_existing_games() {
        // Synthetic dependency: the client needs two seconds with the
        // replacement alive. A stop at +17s would prevent reaching 6 clients.
        let config = GlobalConfig {
            agent_delay_secs: 1.5,
            ..Default::default()
        };
        let mut agent = AgentControl::default();
        let mut games = BattleNetGameTracker::default();
        let mut stops = Vec::new();
        let mut sent_at = None;
        let mut found = None;
        let mut replacement_alive = false;
        for tick in 0..120 {
            let ms = tick * 500;
            if ms == 17_000 {
                replacement_alive = true;
            }
            let clients = match ms {
                0..5_000 => 1,
                5_000..7_000 => 4,
                19_000.. if replacement_alive => 6,
                _ => 5,
            };
            let agents: &[u32] = if replacement_alive {
                &[10212]
            } else if ms >= 2_500 && stops.is_empty() {
                &[12060]
            } else {
                &[]
            };
            let game = |pid| (pid, Some("D2R.exe".into()));
            let mut running = vec![game(5460), game(9920)];
            if sent_at.is_some() && ms >= 20_000 {
                running.push(game(12444));
            }
            if let Some((pid, _)) = games.observe(&running).unwrap() {
                found = Some(pid);
                break;
            }
            agent
                .poll(
                    &config,
                    Duration::from_millis(ms),
                    agents,
                    clients,
                    |pid| {
                        stops.push((ms, pid));
                        if pid == 10212 {
                            replacement_alive = false;
                        }
                        ready(Ok(()))
                    },
                    |_, _, _| {},
                )
                .await;
            if games.may_submit(clients) && sent_at.is_none() {
                games.submitted(vec![5460, 9920]);
                sent_at = Some(ms);
            }
        }
        assert_eq!(stops, [(4000, 12060)]);
        assert_eq!(sent_at, Some(19_000));
        assert_eq!(found, Some(12444));
    }

    #[tokio::test]
    async fn issue_42_full_timeout_never_targets_later_agents() {
        let config = GlobalConfig {
            agent_delay_secs: 1.5,
            ..Default::default()
        };
        let mut agent = AgentControl::default();
        let mut games = BattleNetGameTracker::default();
        let mut stops = Vec::new();
        let mut notices = 0;
        for tick in 0..120 {
            let ms = tick * 500;
            let pids: &[u32] = match ms {
                2500..=4000 => &[15636],
                18000 => &[15396],
                33000 => &[15568],
                48000.. => &[16292, 12248],
                _ => &[],
            };
            agent
                .poll(
                    &config,
                    Duration::from_millis(ms),
                    pids,
                    5,
                    |pid| {
                        stops.push(pid);
                        ready(Ok(()))
                    },
                    |_, _, msg| notices += usize::from(msg.contains("已保留")),
                )
                .await;
            assert!(!games.may_submit(5));
        }
        assert_eq!(stops, [15636]);
        assert_eq!(notices, 1);
        assert_eq!(
            games.timeout_error(None),
            "战网客户端加载超时，尚未发送游戏启动指令"
        );
        assert_eq!(games.timeout_error(Some("发送失败".into())), "发送失败");
        games.submitted(vec![]);
        assert_eq!(games.timeout_error(None), "等待游戏进程启动超时");
    }

    // Each row is one process snapshot. Failed stops leave the target's
    // subsequent presence entirely up to the next snapshot.
    async fn simulate(
        config: GlobalConfig,
        scans: &[(u64, usize, &[u32])],
        failures: usize,
    ) -> Vec<(u64, u32)> {
        let mut agent = AgentControl::default();
        let mut stops = Vec::new();
        for &(ms, clients, pids) in scans {
            agent
                .poll(
                    &config,
                    Duration::from_millis(ms),
                    pids,
                    clients,
                    |pid| {
                        stops.push((ms, pid));
                        ready(if stops.len() <= failures {
                            Err("busy".into())
                        } else {
                            Ok(())
                        })
                    },
                    |_, _, _| {},
                )
                .await;
        }
        stops
    }

    #[tokio::test]
    async fn modes_preserve_delay_threshold_and_keep_semantics() {
        let scans: &[(u64, usize, &[u32])] = &[
            (0, 1, &[1]),
            (500, 4, &[2]),
            (1000, 5, &[2]),
            (1500, 6, &[2]),
            (2000, 7, &[2]),
            (2500, 7, &[3, 4]),
        ];
        for (mode, threshold, expected) in [
            (1, 5, vec![(1500, 2)]),
            (2, 5, vec![(1000, 2)]),
            (2, 7, vec![(2000, 2)]),
            (3, 5, vec![]),
        ] {
            let config = GlobalConfig {
                agent_mode: mode,
                agent_threshold: threshold,
                ..Default::default()
            };
            assert_eq!(simulate(config, scans, 0).await, expected);
        }
    }

    #[tokio::test]
    async fn failed_stop_retries_only_once_on_the_same_eligible_target() {
        let immediate = || GlobalConfig {
            agent_delay_secs: 0.0,
            ..Default::default()
        };
        let scans: &[(u64, usize, &[u32])] = &[
            (0, 5, &[1]),
            (500, 5, &[2, 1]),
            (1000, 6, &[1]),
            (1500, 6, &[3]),
        ];
        for failures in [1, 2] {
            assert_eq!(
                simulate(immediate(), scans, failures).await,
                [(0, 1), (500, 1)]
            );
        }
        for next in [&[][..], &[2][..]] {
            let scans = [(0, 5, &[1][..]), (500, 5, next), (1000, 6, &[1][..])];
            assert_eq!(simulate(immediate(), &scans, 1).await, [(0, 1)]);
        }
        let threshold = GlobalConfig {
            agent_mode: 2,
            agent_threshold: 5,
            ..Default::default()
        };
        assert_eq!(
            simulate(
                threshold,
                &[(0, 5, &[1]), (500, 4, &[1]), (1000, 5, &[1])],
                1
            )
            .await,
            [(0, 1)]
        );
    }
}
