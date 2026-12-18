// ============================================================================
// config.rs — Persistent User Configuration & Playlist State for GTKPlayer
// ============================================================================

use std::fs;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::theme::ThemeMode;

fn default_volume() -> i32 {
    80
}

fn default_headroom() -> bool {
    true
}

fn default_true() -> bool {
    true
}

fn default_eq() -> [f64; 10] {
    [0.0; 10]
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum RepeatMode {
    #[default]
    Off,
    All,
    One,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SavedTrack {
    pub path: PathBuf,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub artist: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct UserConfig {
    #[serde(default)]
    pub theme: ThemeMode,
    #[serde(default = "default_volume")]
    pub volume_pct: i32,
    #[serde(default)]
    pub balance_pct: i32,
    #[serde(default = "default_headroom")]
    pub auto_headroom: bool,
    #[serde(default)]
    pub stereo_width_pct: i32,
    #[serde(default)]
    pub punch_enabled: bool,
    #[serde(default)]
    pub room_reverb_pct: i32,
    #[serde(default = "default_eq")]
    pub eq_bands: [f64; 10],
    #[serde(default)]
    pub show_menubar: bool,
    #[serde(default = "default_true")]
    pub show_spectrum: bool,
    #[serde(default)]
    pub shuffle: bool,
    #[serde(default)]
    pub repeat_mode: RepeatMode,
    #[serde(default)]
    pub playlist: Vec<SavedTrack>,
    #[serde(default)]
    pub current_idx: Option<usize>,
}

impl Default for UserConfig {
    fn default() -> Self {
        Self {
            theme: ThemeMode::FrostLight,
            volume_pct: 80,
            balance_pct: 0,
            auto_headroom: true,
            stereo_width_pct: 0,
            punch_enabled: false,
            room_reverb_pct: 0,
            eq_bands: [0.0; 10],
            show_menubar: false,
            show_spectrum: true,
            shuffle: false,
            repeat_mode: RepeatMode::Off,
            playlist: Vec::new(),
            current_idx: None,
        }
    }
}

impl UserConfig {
    pub fn config_path() -> Option<PathBuf> {
        dirs::config_dir().map(|d| d.join("gtkplayer").join("config.json"))
    }

    pub fn load() -> Self {
        if let Some(p) = Self::config_path() {
            if let Ok(raw) = fs::read_to_string(&p) {
                if let Ok(mut cfg) = serde_json::from_str::<Self>(&raw) {
                    cfg.volume_pct = cfg.volume_pct.clamp(0, 150);
                    cfg.balance_pct = cfg.balance_pct.clamp(-100, 100);
                    return cfg;
                }
            }
        }
        // Fallback: import existing playlist & EQ state from audio_engine_v10 or fltk_player
        for app_dir in ["audio_engine_v10", "fltk_player"] {
            if let Some(legacy) = dirs::config_dir().map(|d| d.join(app_dir).join("config.json")) {
                if let Ok(raw) = fs::read_to_string(&legacy) {
                    if let Ok(mut cfg) = serde_json::from_str::<Self>(&raw) {
                        cfg.theme = ThemeMode::FrostLight;
                        cfg.volume_pct = cfg.volume_pct.clamp(0, 150);
                        cfg.balance_pct = cfg.balance_pct.clamp(-100, 100);
                        return cfg;
                    }
                }
            }
        }
        Self::default()
    }

    pub fn save(&self) {
        let Some(path) = Self::config_path() else {
            return;
        };
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        if let Ok(json) = serde_json::to_string_pretty(self) {
            let tmp = path.with_extension("json.tmp");
            if fs::write(&tmp, json).is_ok() {
                let _ = fs::rename(&tmp, &path);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_config_deserializes_with_v11_defaults() {
        let legacy_json = r#"{
            "volume_pct": 125,
            "balance_pct": -15,
            "auto_headroom": true,
            "eq_bands": [1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0]
        }"#;
        let cfg: UserConfig = serde_json::from_str(legacy_json).expect("deserialize legacy");
        assert_eq!(cfg.volume_pct, 125);
        assert_eq!(cfg.balance_pct, -15);
        assert!(!cfg.show_menubar);
        assert!(cfg.show_spectrum);
        assert!(!cfg.shuffle);
        assert_eq!(cfg.repeat_mode, RepeatMode::Off);
    }
}
