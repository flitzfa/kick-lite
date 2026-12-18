use std::fs;
use std::path::PathBuf;

use directories::ProjectDirs;
use kick_api::oauth::OAuthTokens;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    pub favorites: Vec<String>,
    pub recent_channels: Vec<String>,
    pub default_quality: String,
    pub max_cache_mb: u32,
    pub low_latency: bool,
    pub no_osc: bool,
    pub audio_only: bool,
    pub last_volume: f64,
    pub kick_client_id: String,
    pub kick_client_secret: String,
    pub oauth_tokens: Option<OAuthTokens>,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            favorites: Vec::new(),
            recent_channels: Vec::new(),
            default_quality: "720p".to_string(),
            max_cache_mb: 8,
            low_latency: true,
            no_osc: true,
            audio_only: false,
            last_volume: 100.0,
            kick_client_id: String::new(),
            kick_client_secret: String::new(),
            oauth_tokens: None,
        }
    }
}

impl AppConfig {
    pub fn config_path() -> PathBuf {
        if let Some(proj) = ProjectDirs::from("com", "kick-lite", "kick-lite") {
            proj.config_dir().join("config.toml")
        } else {
            PathBuf::from("kick-lite.toml")
        }
    }

    pub fn load() -> Self {
        let path = Self::config_path();
        let Ok(raw) = fs::read_to_string(&path) else {
            return Self::default();
        };
        toml::from_str(&raw).unwrap_or_default()
    }

    pub fn save(&self) {
        let path = Self::config_path();
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        if let Ok(serialized) = toml::to_string_pretty(self) {
            let tmp = path.with_extension("toml.tmp");
            if fs::write(&tmp, &serialized).is_ok() && fs::rename(&tmp, &path).is_err() {
                // Windows rename fails if destination already exists on older FS layers
                let _ = fs::write(&path, &serialized);
                let _ = fs::remove_file(&tmp);
            }
        }
    }

    pub fn add_favorite(&mut self, slug: &str) -> bool {
        let clean = slug.trim().to_ascii_lowercase();
        if clean.is_empty() || self.favorites.iter().any(|f| f == &clean) {
            return false;
        }
        self.favorites.push(clean);
        self.save();
        true
    }

    pub fn remove_favorite(&mut self, slug: &str) {
        let before = self.favorites.len();
        self.favorites.retain(|f| f != slug);
        if self.favorites.len() != before {
            self.save();
        }
    }

    pub fn record_recent(&mut self, slug: &str) {
        let clean = slug.trim().to_ascii_lowercase();
        if clean.is_empty() || clean == "direct" {
            return;
        }
        self.recent_channels.retain(|c| c != &clean);
        self.recent_channels.insert(0, clean);
        self.recent_channels.truncate(15);
        self.save();
    }

    pub fn clear_recent(&mut self) {
        if !self.recent_channels.is_empty() {
            self.recent_channels.clear();
            self.save();
        }
    }

    /// Returns deduplicated list of favorites + recent channels for live preview lookups.
    pub fn tracked_channels(&self) -> Vec<String> {
        let mut out = Vec::new();
        for s in self.favorites.iter().chain(self.recent_channels.iter()) {
            if !out.contains(s) {
                out.push(s.clone());
            }
            if out.len() >= 30 {
                break;
            }
        }
        out
    }
}
