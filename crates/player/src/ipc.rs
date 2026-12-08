use serde_json::{Value, json};
use thiserror::Error;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

#[derive(Debug, Error)]
pub enum IpcError {
    #[error("IPC I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("IPC JSON error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("mpv returned error: {0}")]
    Mpv(String),
}

pub struct MpvIpc {
    ipc_path: String,
}

impl MpvIpc {
    pub fn new(ipc_path: String) -> Self {
        Self { ipc_path }
    }

    pub async fn send_command(&self, command: Value) -> Result<Value, IpcError> {
        let payload = format!("{}\n", json!({ "command": command }));
        self.round_trip(&payload).await
    }

    pub async fn toggle_pause(&self) -> Result<(), IpcError> {
        self.send_command(json!(["cycle", "pause"])).await?;
        Ok(())
    }

    pub async fn toggle_mute(&self) -> Result<(), IpcError> {
        self.send_command(json!(["cycle", "mute"])).await?;
        Ok(())
    }

    pub async fn adjust_volume(&self, delta: f64) -> Result<(), IpcError> {
        self.send_command(json!(["add", "volume", delta])).await?;
        Ok(())
    }

    pub async fn set_volume(&self, volume: f64) -> Result<(), IpcError> {
        self.send_command(json!(["set_property", "volume", volume.clamp(0.0, 130.0)]))
            .await?;
        Ok(())
    }

    pub async fn set_ontop(&self, enabled: bool) -> Result<(), IpcError> {
        self.send_command(json!(["set_property", "ontop", enabled]))
            .await?;
        Ok(())
    }

    pub async fn set_video_zoom(&self, zoom: f64) -> Result<(), IpcError> {
        self.send_command(json!(["set_property", "video-zoom", zoom.clamp(-0.5, 2.5)]))
            .await?;
        Ok(())
    }

    /// Seamlessly switches stream quality/URL without restarting mpv.
    pub async fn load_url(&self, url: &str) -> Result<(), IpcError> {
        self.send_command(json!(["loadfile", url, "replace"]))
            .await?;
        Ok(())
    }

    pub async fn get_property(&self, name: &str) -> Result<Value, IpcError> {
        let resp = self.send_command(json!(["get_property", name])).await?;
        Ok(resp.get("data").cloned().unwrap_or(Value::Null))
    }

    pub async fn quit(&self) -> Result<(), IpcError> {
        let _ = self.send_command(json!(["quit"])).await;
        Ok(())
    }

    #[cfg(windows)]
    async fn round_trip(&self, payload: &str) -> Result<Value, IpcError> {
        use tokio::net::windows::named_pipe::ClientOptions;

        let mut pipe = ClientOptions::new().open(&self.ipc_path)?;
        pipe.write_all(payload.as_bytes()).await?;
        pipe.flush().await?;

        let mut reader = BufReader::new(pipe);
        let mut line = String::new();
        loop {
            line.clear();
            let n = reader.read_line(&mut line).await?;
            if n == 0 {
                return Ok(Value::Null);
            }
            let val: Value = serde_json::from_str(line.trim())?;
            // Skip asynchronous mpv event notifications and return the command response.
            if val.get("event").is_some() {
                continue;
            }
            if let Some(err) = val.get("error").and_then(|v| v.as_str())
                && err != "success"
            {
                return Err(IpcError::Mpv(err.to_string()));
            }
            return Ok(val);
        }
    }

    #[cfg(unix)]
    async fn round_trip(&self, payload: &str) -> Result<Value, IpcError> {
        use tokio::net::UnixStream;

        let mut stream = UnixStream::connect(&self.ipc_path).await?;
        stream.write_all(payload.as_bytes()).await?;
        stream.flush().await?;

        let mut reader = BufReader::new(stream);
        let mut line = String::new();
        loop {
            line.clear();
            let n = reader.read_line(&mut line).await?;
            if n == 0 {
                return Ok(Value::Null);
            }
            let val: Value = serde_json::from_str(line.trim())?;
            if val.get("event").is_some() {
                continue;
            }
            if let Some(err) = val.get("error").and_then(|v| v.as_str())
                && err != "success"
            {
                return Err(IpcError::Mpv(err.to_string()));
            }
            return Ok(val);
        }
    }
}
