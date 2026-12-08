pub mod ipc;
pub mod memory;
pub mod profile;

use std::process::Stdio;
use std::time::Duration;

use thiserror::Error;
use tokio::process::{Child, Command};
use tracing::debug;

pub use ipc::{IpcError, MpvIpc};
pub use memory::{RamMonitor, RamSnapshot};
pub use profile::LowRamProfile;

#[derive(Debug, Error)]
pub enum PlayerError {
    #[error("failed to launch mpv ('{binary}'): {source}. Install mpv or pass --mpv-path.")]
    SpawnFailed {
        binary: String,
        #[source]
        source: std::io::Error,
    },
    #[error("IPC error: {0}")]
    Ipc(#[from] IpcError),
}

pub struct MpvPlayer {
    child: Child,
    ipc: MpvIpc,
    ipc_path: String,
}

impl MpvPlayer {
    pub async fn spawn(stream_url: &str, profile: &LowRamProfile) -> Result<Self, PlayerError> {
        let ipc_path = make_ipc_path();
        let args = profile.build_args(stream_url, &ipc_path);
        debug!("Launching mpv: {:?} {:?}", profile.mpv_binary, args);

        let mut cmd = Command::new(&profile.mpv_binary);
        cmd.args(&args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        #[cfg(windows)]
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW

        let child = cmd
            .spawn()
            .map_err(|source| PlayerError::SpawnFailed {
                binary: profile.mpv_binary.display().to_string(),
                source,
            })?;

        let ipc = MpvIpc::new(ipc_path.clone());

        // Wait briefly for mpv to create its IPC pipe.
        for _ in 0..25 {
            if ipc.get_property("pid").await.is_ok() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(120)).await;
        }

        Ok(Self {
            child,
            ipc,
            ipc_path,
        })
    }

    pub fn pid(&self) -> Option<u32> {
        self.child.id()
    }

    pub fn ipc(&self) -> &MpvIpc {
        &self.ipc
    }

    pub fn ipc_path(&self) -> &str {
        &self.ipc_path
    }

    pub fn is_running(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }

    pub async fn stop(&mut self) {
        let _ = self.ipc.quit().await;
        let _ = tokio::time::timeout(Duration::from_secs(2), self.child.wait()).await;
        let _ = self.child.kill().await;
    }
}

fn make_ipc_path() -> String {
    let pid = std::process::id();
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);

    #[cfg(windows)]
    {
        format!(r"\\.\pipe\kick-lite-{pid}-{ts}")
    }
    #[cfg(unix)]
    {
        format!("/tmp/kick-lite-{pid}-{ts}.sock")
    }
}
