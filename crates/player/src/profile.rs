use std::path::PathBuf;

#[derive(Debug, Clone)]
pub struct LowRamProfile {
    pub mpv_binary: PathBuf,
    pub demuxer_max_bytes_mib: u32,
    pub demuxer_max_back_bytes_mib: u32,
    pub cache_secs: u32,
    pub hwdec: String,
    pub low_latency: bool,
    pub audio_only: bool,
    pub disable_osc: bool,
    pub initial_volume: f64,
    pub embed_wid: Option<isize>,
    pub window_title: Option<String>,
}

impl Default for LowRamProfile {
    fn default() -> Self {
        Self {
            mpv_binary: detect_mpv_binary(),
            demuxer_max_bytes_mib: 8,
            demuxer_max_back_bytes_mib: 1,
            cache_secs: 4,
            hwdec: default_hwdec().to_string(),
            low_latency: true,
            audio_only: false,
            disable_osc: false,
            initial_volume: 100.0,
            embed_wid: None,
            window_title: None,
        }
    }
}

fn default_hwdec() -> &'static str {
    #[cfg(windows)]
    {
        "d3d11va"
    }
    #[cfg(not(windows))]
    {
        "auto-safe"
    }
}

/// Resolves `mpv` with portable-first priority:
/// 1. Adjacent `mpv.exe` next to our executable (portable folder).
/// 2. Bundled `mpv.exe` auto-extracted into `%LOCALAPPDATA%\kick-lite\bin\mpv.exe` (when `bundled-mpv` feature is enabled).
/// 3. `mpv` in `PATH` or common Windows install directories.
pub fn detect_mpv_binary() -> PathBuf {
    #[cfg(windows)]
    {
        // 1. Portable adjacent mpv.exe
        if let Ok(exe) = std::env::current_exe()
            && let Some(dir) = exe.parent()
        {
            for rel in ["mpv.exe", r"bin\mpv.exe"] {
                let candidate = dir.join(rel);
                if candidate.is_file() {
                    return candidate;
                }
            }
        }

        // 2. Bundled standalone mpv.exe (extracted once on first run)
        #[cfg(feature = "bundled-mpv")]
        if let Some(bundled) = ensure_bundled_mpv() {
            return bundled;
        }

        // 3. System PATH or standard install locations
        if is_in_path("mpv.exe") {
            return PathBuf::from("mpv");
        }
        let mut candidates = vec![
            PathBuf::from(r"C:\Program Files\MPV Player\mpv.exe"),
            PathBuf::from(r"C:\Program Files\mpv\mpv.exe"),
            PathBuf::from(r"C:\Program Files (x86)\MPV Player\mpv.exe"),
        ];
        if let Ok(local) = std::env::var("LOCALAPPDATA") {
            candidates.push(PathBuf::from(&local).join(r"kick-lite\bin\mpv.exe"));
            candidates.push(PathBuf::from(&local).join(r"Programs\mpv.net\mpv.exe"));
            candidates.push(PathBuf::from(&local).join(r"Programs\mpv\mpv.exe"));
        }
        if let Ok(profile) = std::env::var("USERPROFILE") {
            candidates.push(PathBuf::from(profile).join(r"scoop\shims\mpv.exe"));
        }
        for path in candidates {
            if path.is_file() {
                return path;
            }
        }
    }
    PathBuf::from("mpv")
}

#[cfg(all(windows, feature = "bundled-mpv"))]
fn ensure_bundled_mpv() -> Option<PathBuf> {
    use std::fs;
    use std::io;

    static BUNDLED_MPV_GZ: &[u8] = include_bytes!("../assets/mpv.exe.gz");

    let base_dir = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    let bin_dir = base_dir.join("kick-lite").join("bin");
    let target = bin_dir.join("mpv.exe");

    // Reuse already-extracted binary if valid (> 10 MiB).
    if let Ok(meta) = fs::metadata(&target)
        && meta.is_file()
        && meta.len() > 10 * 1024 * 1024
    {
        return Some(target);
    }

    fs::create_dir_all(&bin_dir).ok()?;
    let tmp = bin_dir.join(format!("mpv.{}.tmp", std::process::id()));
    {
        let mut decoder = flate2::read::GzDecoder::new(BUNDLED_MPV_GZ);
        let mut out = fs::File::create(&tmp).ok()?;
        io::copy(&mut decoder, &mut out).ok()?;
    }
    if fs::rename(&tmp, &target).is_err() {
        let _ = fs::remove_file(&tmp);
        if target.is_file() {
            return Some(target);
        }
        return None;
    }
    Some(target)
}

#[cfg(windows)]
fn is_in_path(exe: &str) -> bool {
    std::env::var_os("PATH")
        .map(|paths| std::env::split_paths(&paths).any(|dir| dir.join(exe).is_file()))
        .unwrap_or(false)
}

impl LowRamProfile {
    /// Builds mpv arguments tuned for minimal RAM usage and low-latency HLS streaming.
    pub fn build_args(&self, stream_url: &str, ipc_path: &str) -> Vec<String> {
        let is_local_lhls = stream_url.starts_with("http://127.0.0.1:");

        let mut args = vec![
            // Avoid loading heavy user config, scripts, or shaders.
            "--no-config".to_string(),
            "--ytdl=no".to_string(),
            "--load-scripts=no".to_string(),
            "--load-stats-overlay=no".to_string(),
            "--load-console=no".to_string(),
            "--load-auto-profiles=no".to_string(),
            // Minimal GPU pipeline + zero-copy hardware decoding.
            "--profile=fast".to_string(),
            format!("--hwdec={}", self.hwdec),
            "--vd-lavc-threads=4".to_string(),
            "--swapchain-depth=2".to_string(),
            "--scale=bilinear".to_string(),
            "--dscale=bilinear".to_string(),
            "--cscale=bilinear".to_string(),
            "--dither=no".to_string(),
            "--deband=no".to_string(),
            // Rock-solid A/V sync + pitch-corrected elastic live catch-up.
            "--video-sync=audio".to_string(),
            "--autosync=30".to_string(),
            "--framedrop=vo".to_string(),
            "--audio-pitch-correction=yes".to_string(),
            "--cache=yes".to_string(),
            "--cache-pause=yes".to_string(),
            format!(
                "--cache-pause-wait={}",
                if self.low_latency { "0.35" } else { "1" }
            ),
            format!(
                "--cache-secs={}",
                if self.low_latency { 2 } else { self.cache_secs.max(8) }
            ),
            format!("--demuxer-max-bytes={}MiB", self.demuxer_max_bytes_mib),
            format!(
                "--demuxer-max-back-bytes={}MiB",
                self.demuxer_max_back_bytes_mib
            ),
            format!(
                "--demuxer-readahead-secs={}",
                if self.low_latency { "1" } else { "4" }
            ),
            // Keep UI responsive immediately while stream connects.
            "--force-window=immediate".to_string(),
            "--keep-open=no".to_string(),
            "--msg-level=all=warn".to_string(),
            format!("--input-ipc-server={ipc_path}"),
        ];

        if is_local_lhls {
            // Fast MPEG-TS probing on our local LHLS prefetch feeder (avoids FFmpeg's 5s probe wait).
            args.push("--demuxer-lavf-probesize=262144".to_string());
            args.push("--demuxer-lavf-analyzeduration=0.5".to_string());
        } else {
            args.push("--demuxer-lavf-o=live_start_index=-1,http_persistent=1".to_string());
        }

        #[cfg(windows)]
        {
            args.push("--vo=gpu".to_string());
            args.push("--gpu-api=d3d11".to_string());
        }

        if self.disable_osc {
            args.push("--osc=no".to_string());
        }

        if !self.low_latency {
            args.push("--cache-secs=12".to_string());
        }

        if self.audio_only {
            args.push("--vid=no".to_string());
        }

        args.push(format!("--volume={}", self.initial_volume.clamp(0.0, 130.0).round() as i32));

        if let Some(wid) = self.embed_wid {
            args.push(format!("--wid={wid}"));
            args.push("--keepaspect=yes".to_string());
            args.push("--input-default-bindings=no".to_string());
        }

        if let Some(title) = &self.window_title {
            args.push(format!("--title={title}"));
            args.push(format!("--force-media-title={title}"));
        }

        args.push(stream_url.to_string());
        args
    }
}
