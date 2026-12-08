pub mod hls;
pub mod oauth;

use std::time::Duration;

use serde::{Deserialize, Serialize};
use thiserror::Error;
use tokio::process::Command;
use tracing::debug;

pub use hls::{StreamQuality, parse_master_playlist, select_quality};

#[derive(Debug, Error)]
pub enum KickError {
    #[error("invalid channel name or URL: {0}")]
    InvalidChannel(String),
    #[error("channel '{0}' is currently offline")]
    Offline(String),
    #[error("Kick API request failed: {0}")]
    Http(#[from] reqwest::Error),
    #[error("blocked by Cloudflare and fallback resolver (yt-dlp) failed: {0}")]
    CloudflareBlocked(String),
    #[error("failed to parse response: {0}")]
    Parse(String),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChannelInfo {
    pub slug: String,
    pub username: String,
    pub channel_id: Option<u64>,
    pub user_id: Option<u64>,
    pub is_live: bool,
    pub title: Option<String>,
    pub category: Option<String>,
    pub viewers: Option<u64>,
    pub started_at_unix: Option<u64>,
    pub chatroom_id: Option<u64>,
    pub playback_url: Option<String>,
}

#[derive(Clone)]
pub struct KickClient {
    http: reqwest::Client,
}

impl KickClient {
    pub fn new() -> Result<Self, KickError> {
        let http = reqwest::Client::builder()
            .user_agent("Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36")
            .timeout(Duration::from_secs(12))
            .pool_max_idle_per_host(2)
            .build()?;
        Ok(Self { http })
    }

    /// Resolves a Kick channel slug, Kick URL, or direct `.m3u8` URL.
    pub async fn resolve_channel(&self, input: &str) -> Result<ChannelInfo, KickError> {
        let trimmed = input.trim();
        if trimmed.is_empty() {
            return Err(KickError::InvalidChannel(input.to_string()));
        }

        // Allow direct HLS URLs for quick testing or custom streams.
        if (trimmed.starts_with("http://") || trimmed.starts_with("https://"))
            && trimmed.contains(".m3u8")
        {
            return Ok(ChannelInfo {
                slug: "direct".to_string(),
                username: "Direct HLS".to_string(),
                channel_id: None,
                user_id: None,
                is_live: true,
                title: Some("Direct HLS Stream".to_string()),
                category: None,
                viewers: None,
                started_at_unix: None,
                chatroom_id: None,
                playback_url: Some(trimmed.to_string()),
            });
        }

        let slug = normalize_slug(trimmed)?;
        if let Ok(info) = self.fetch_v2_api(&slug).await {
            return Ok(info);
        }
        debug!("Direct Kick API v2 blocked for '{slug}'; trying system curl");
        if let Ok(info) = self.fetch_v2_via_curl(&slug).await {
            return Ok(info);
        }
        debug!("System curl failed for '{slug}'; falling back to yt-dlp");
        self.resolve_via_ytdlp(&slug).await
    }

    /// Fetches and parses available qualities from a Kick HLS master playlist.
    pub async fn fetch_qualities(
        &self,
        playback_url: &str,
    ) -> Result<Vec<StreamQuality>, KickError> {
        let resp = self
            .http
            .get(playback_url)
            .header("Accept", "application/vnd.apple.mpegurl, */*")
            .send()
            .await?
            .error_for_status()?;

        let body = resp.text().await?;
        let mut qualities = parse_master_playlist(playback_url, &body);
        if qualities.is_empty() {
            // Single-rendition playlist fallback.
            qualities.push(StreamQuality {
                label: "source".to_string(),
                width: None,
                height: None,
                fps: None,
                bandwidth: 0,
                url: playback_url.to_string(),
            });
        }
        Ok(qualities)
    }

    async fn fetch_v2_api(&self, slug: &str) -> Result<ChannelInfo, KickError> {
        let url = format!("https://kick.com/api/v2/channels/{slug}");
        let resp = self
            .http
            .get(&url)
            .header("Accept", "application/json, text/plain, */*")
            .header("Referer", format!("https://kick.com/{slug}"))
            .send()
            .await?;

        let status = resp.status();
        if status.as_u16() == 403 || status.as_u16() == 503 {
            return Err(KickError::CloudflareBlocked(format!("HTTP {status}")));
        }

        let resp = resp.error_for_status()?;
        let raw: KickV2Channel = resp
            .json()
            .await
            .map_err(|e| KickError::Parse(e.to_string()))?;

        Ok(map_v2_channel(&slug, raw))
    }

    async fn fetch_v2_via_curl(&self, slug: &str) -> Result<ChannelInfo, KickError> {
        let url = format!("https://kick.com/api/v2/channels/{slug}");
        let curl_bin = if cfg!(windows) { "curl.exe" } else { "curl" };
        let mut cmd = Command::new(curl_bin);
        cmd.args([
            "-sS",
            "--max-time",
            "10",
            "-H",
            "Accept: application/json",
            "-A",
            "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36",
            &url,
        ]);
        #[cfg(windows)]
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW

        let output = cmd
            .output()
            .await
            .map_err(|e| KickError::CloudflareBlocked(format!("curl failed: {e}")))?;

        if !output.status.success() || output.stdout.is_empty() {
            return Err(KickError::CloudflareBlocked("curl returned empty/error".into()));
        }

        let raw: KickV2Channel = serde_json::from_slice(&output.stdout)
            .map_err(|e| KickError::Parse(e.to_string()))?;

        Ok(map_v2_channel(slug, raw))
    }

    async fn resolve_via_ytdlp(&self, slug: &str) -> Result<ChannelInfo, KickError> {
        let channel_url = format!("https://kick.com/{slug}");
        debug!("Running ephemeral yt-dlp lookup for {channel_url}");

        let mut cmd = Command::new("yt-dlp");
        cmd.args([
            "--dump-single-json",
            "--no-warnings",
            "--no-playlist",
            &channel_url,
        ]);
        #[cfg(windows)]
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW

        let output = cmd
            .output()
            .await
            .map_err(|e| {
                KickError::CloudflareBlocked(format!("could not spawn yt-dlp: {e}"))
            })?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
            if stderr.to_ascii_lowercase().contains("offline")
                || stderr.to_ascii_lowercase().contains("not live")
            {
                return Err(KickError::Offline(slug.to_string()));
            }
            return Err(KickError::CloudflareBlocked(if stderr.is_empty() {
                format!("yt-dlp exited with {}", output.status)
            } else {
                stderr
            }));
        }

        let json: serde_json::Value = serde_json::from_slice(&output.stdout)
            .map_err(|e| KickError::Parse(e.to_string()))?;

        // Prefer manifest_url (master .m3u8) so we can list all qualities cleanly.
        let playback_url = json
            .get("manifest_url")
            .and_then(|v| v.as_str())
            .or_else(|| json.get("url").and_then(|v| v.as_str()))
            .map(ToString::to_string);

        let is_live = json
            .get("is_live")
            .and_then(|v| v.as_bool())
            .unwrap_or(playback_url.is_some());

        Ok(ChannelInfo {
            slug: slug.to_string(),
            username: json
                .get("uploader")
                .or_else(|| json.get("channel"))
                .and_then(|v| v.as_str())
                .unwrap_or(slug)
                .to_string(),
            channel_id: None,
            user_id: None,
            is_live,
            title: json
                .get("title")
                .and_then(|v| v.as_str())
                .map(ToString::to_string),
            category: json
                .get("categories")
                .and_then(|v| v.as_array())
                .and_then(|arr| arr.first())
                .and_then(|v| v.as_str())
                .map(ToString::to_string),
            viewers: json.get("concurrent_view_count").and_then(|v| v.as_u64()),
            started_at_unix: json.get("release_timestamp").and_then(|v| v.as_u64()),
            chatroom_id: None,
            playback_url,
        })
    }
}

pub fn normalize_slug(input: &str) -> Result<String, KickError> {
    let s = input.trim();
    let stripped = s
        .strip_prefix("https://kick.com/")
        .or_else(|| s.strip_prefix("http://kick.com/"))
        .or_else(|| s.strip_prefix("https://www.kick.com/"))
        .or_else(|| s.strip_prefix("kick.com/"))
        .unwrap_or(s);

    let slug = stripped
        .split(['/', '?', '#'])
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();

    if slug.is_empty()
        || !slug
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
    {
        return Err(KickError::InvalidChannel(input.to_string()));
    }
    Ok(slug)
}

fn map_v2_channel(slug: &str, raw: KickV2Channel) -> ChannelInfo {
    let is_live = raw
        .livestream
        .as_ref()
        .is_some_and(|ls| ls.is_live.unwrap_or(true));

    let category = raw
        .livestream
        .as_ref()
        .and_then(|ls| ls.categories.as_ref())
        .and_then(|cats| cats.first())
        .map(|c| c.name.clone());

    let started_at_unix = raw.livestream.as_ref().and_then(|ls| {
        ls.start_time
            .as_deref()
            .or(ls.created_at.as_deref())
            .and_then(parse_utc_timestamp)
    });

    ChannelInfo {
        slug: raw.slug.unwrap_or_else(|| slug.to_string()),
        username: raw
            .user
            .and_then(|u| u.username)
            .unwrap_or_else(|| slug.to_string()),
        channel_id: raw.id,
        user_id: raw.user_id,
        is_live,
        title: raw.livestream.as_ref().and_then(|ls| ls.session_title.clone()),
        category,
        viewers: raw.livestream.as_ref().and_then(|ls| ls.viewer_count),
        started_at_unix,
        chatroom_id: raw.chatroom.and_then(|c| c.id),
        playback_url: raw.playback_url,
    }
}

/// Parses UTC datetime strings like `"2026-12-07 16:28:16"` or `"2026-12-07T16:28:16Z"` into Unix seconds.
pub fn parse_utc_timestamp(s: &str) -> Option<u64> {
    let trimmed = s.trim().trim_end_matches('Z');
    let (date_part, time_part) = trimmed.split_once('T').or_else(|| trimmed.split_once(' '))?;
    let mut d = date_part.split('-');
    let year: i64 = d.next()?.parse().ok()?;
    let month: u32 = d.next()?.parse().ok()?;
    let day: u32 = d.next()?.parse().ok()?;

    let time_clean = time_part.split('.').next().unwrap_or(time_part);
    let mut t = time_clean.split(':');
    let hour: u64 = t.next()?.parse().ok()?;
    let min: u64 = t.next()?.parse().ok()?;
    let sec: u64 = t.next()?.parse().ok()?;

    if !(1..=12).contains(&month) || !(1..=31).contains(&day) || hour > 23 || min > 59 || sec > 59 {
        return None;
    }

    // Howard Hinnant's civil_from_days inverse (days since 1970-01-01).
    let y = year - if month <= 2 { 1 } else { 0 };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = (y - era * 400) as u64;
    let m = month as u64;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + (day as u64) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + (doe as i64) - 719_468;
    if days < 0 {
        return None;
    }
    Some((days as u64) * 86_400 + hour * 3600 + min * 60 + sec)
}

#[derive(Debug, Deserialize)]
struct KickV2Channel {
    id: Option<u64>,
    slug: Option<String>,
    user_id: Option<u64>,
    playback_url: Option<String>,
    user: Option<KickUser>,
    chatroom: Option<KickChatroom>,
    livestream: Option<KickLivestream>,
}

#[derive(Debug, Deserialize)]
struct KickUser {
    username: Option<String>,
}

#[derive(Debug, Deserialize)]
struct KickChatroom {
    id: Option<u64>,
}

#[derive(Debug, Deserialize)]
struct KickLivestream {
    is_live: Option<bool>,
    session_title: Option<String>,
    viewer_count: Option<u64>,
    start_time: Option<String>,
    created_at: Option<String>,
    categories: Option<Vec<KickCategory>>,
}

#[derive(Debug, Deserialize)]
struct KickCategory {
    name: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_channel_inputs() {
        assert_eq!(normalize_slug("xQc").unwrap(), "xqc");
        assert_eq!(normalize_slug("https://kick.com/WestCOL/").unwrap(), "westcol");
        assert_eq!(normalize_slug("kick.com/spreen?ref=1").unwrap(), "spreen");
        assert!(normalize_slug("   ").is_err());
    }
}
