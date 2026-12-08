use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System};

#[derive(Debug, Clone, Copy, Default)]
pub struct RamSnapshot {
    pub app_mb: f64,
    pub player_mb: f64,
    pub total_mb: f64,
}

/// Lightweight RAM monitor that refreshes only our app PID and the mpv child PID.
pub struct RamMonitor {
    sys: System,
    app_pid: Pid,
    player_pid: Option<Pid>,
}

impl RamMonitor {
    pub fn new(player_pid: Option<u32>) -> Self {
        Self {
            sys: System::new(),
            app_pid: Pid::from_u32(std::process::id()),
            player_pid: player_pid.map(Pid::from_u32),
        }
    }

    pub fn set_player_pid(&mut self, pid: Option<u32>) {
        self.player_pid = pid.map(Pid::from_u32);
    }

    pub fn sample(&mut self) -> RamSnapshot {
        let mut pids = vec![self.app_pid];
        if let Some(ppid) = self.player_pid {
            pids.push(ppid);
        }

        self.sys.refresh_processes_specifics(
            ProcessesToUpdate::Some(&pids),
            false,
            ProcessRefreshKind::nothing().with_memory(),
        );

        let app_bytes = self
            .sys
            .process(self.app_pid)
            .map(|p| p.memory())
            .unwrap_or(0);
        let player_bytes = self
            .player_pid
            .and_then(|pid| self.sys.process(pid))
            .map(|p| p.memory())
            .unwrap_or(0);

        const MIB: f64 = 1024.0 * 1024.0;
        let app_mb = app_bytes as f64 / MIB;
        let player_mb = player_bytes as f64 / MIB;

        RamSnapshot {
            app_mb,
            player_mb,
            total_mb: app_mb + player_mb,
        }
    }
}
