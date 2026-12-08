use std::fs;
use std::path::PathBuf;

use directories::ProjectDirs;
use kick_api::oauth::OAuthTokens;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    pub favorites: Vec<String>,
    pub default_quality: String,
    pub max_cache_mb: u32,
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
            default_quality: "720p".to_string(),
            max_cache_mb: 8,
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
            let _ = fs::write(path, serialized);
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
}
