pub mod ipc;
pub mod lhls;
pub mod memory;
pub mod profile;

use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use thiserror::Error;
use tokio::process::{Child, Command};
use tokio::task::JoinHandle;
use tracing::{debug, warn};

pub use ipc::{IpcError, MpvIpc};
pub use lhls::{LhlsProxy, spawn_elastic_catchup};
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
    lhls_proxy: Option<Arc<LhlsProxy>>,
    catchup_task: Option<JoinHandle<()>>,
}

impl MpvPlayer {
    pub async fn spawn(stream_url: &str, profile: &LowRamProfile) -> Result<Self, PlayerError> {
        let ipc_path = make_ipc_path();

        // When low-latency mode is enabled for an HLS stream, spin up our native Rust LHLS
        // `#EXT-X-PREFETCH` chunked-streaming feeder so mpv gets bytes in ~66ms instead of
        // waiting 4-8s for full `#EXTINF` segments.
        let (effective_url, lhls_proxy) = if profile.low_latency && stream_url.contains(".m3u8") {
            match LhlsProxy::start(stream_url.to_string()).await {
                Ok(proxy) => {
                    let local_url = proxy.stream_url();
                    debug!("LHLS prefetch proxy started at {local_url}");
                    (local_url, Some(Arc::new(proxy)))
                }
                Err(err) => {
                    warn!("LHLS proxy failed to bind ({err}); falling back to direct HLS");
                    (stream_url.to_string(), None)
                }
            }
        } else {
            (stream_url.to_string(), None)
        };

        let args = profile.build_args(&effective_url, &ipc_path);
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

        let catchup_task = if profile.low_latency {
            Some(spawn_elastic_catchup(ipc_path.clone()))
        } else {
            None
        };

        Ok(Self {
            child,
            ipc,
            ipc_path,
            lhls_proxy,
            catchup_task,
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

    pub fn lhls_proxy(&self) -> Option<Arc<LhlsProxy>> {
        self.lhls_proxy.clone()
    }

    /// Switches to a new quality/variant URL (or resyncs to the bleeding live edge),
    /// routing through the LHLS proxy when active.
    pub async fn switch_url(&self, variant_url: &str) -> Result<(), IpcError> {
        let target = if let Some(proxy) = &self.lhls_proxy {
            proxy.set_target_url(variant_url.to_string())
        } else {
            variant_url.to_string()
        };
        self.ipc.load_url(&target).await
    }

    pub fn is_running(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }

    pub async fn stop(&mut self) {
        if let Some(task) = self.catchup_task.take() {
            task.abort();
        }
        if let Some(proxy) = self.lhls_proxy.take() {
            proxy.stop();
        }
        let _ = self.ipc.quit().await;
        let _ = tokio::time::timeout(Duration::from_secs(2), self.child.wait()).await;
        let _ = self.child.kill().await;
    }
}

impl Drop for MpvPlayer {
    fn drop(&mut self) {
        if let Some(task) = self.catchup_task.take() {
            task.abort();
        }
        if let Some(proxy) = self.lhls_proxy.take() {
            proxy.stop();
        }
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
