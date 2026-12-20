//! Configuração salva em %APPDATA%\MultiAudio\config.json

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize, Clone)]
#[serde(default)]
pub struct MasterCfg {
    pub volume: f32,
    pub muted: bool,
    pub balance: f32,
    pub bass_db: f32,
    pub mid_db: f32,
    pub treble_db: f32,
    pub mono: bool,
    pub limiter: bool,
    pub base_buffer_ms: f32,
}

impl Default for MasterCfg {
    fn default() -> Self {
        Self {
            volume: 1.0,
            muted: false,
            balance: 0.0,
            bass_db: 0.0,
            mid_db: 0.0,
            treble_db: 0.0,
            mono: false,
            limiter: true,
            base_buffer_ms: 40.0,
        }
    }
}

#[derive(Serialize, Deserialize, Clone)]
#[serde(default)]
pub struct OutputCfg {
    pub name: String,
    pub enabled: bool,
    pub volume: f32,
    pub delay_ms: f32,
    pub muted: bool,
    pub balance: f32,
}

impl Default for OutputCfg {
    fn default() -> Self {
        Self { name: String::new(), enabled: false, volume: 1.0, delay_ms: 0.0, muted: false, balance: 0.0 }
    }
}

#[derive(Serialize, Deserialize, Clone, Default)]
#[serde(default)]
pub struct Config {
    pub source: Option<String>,
    pub source_loopback: bool,
    pub running: bool,
    pub master: MasterCfg,
    pub outputs: Vec<OutputCfg>,
}

fn path() -> Option<PathBuf> {
    std::env::var_os("APPDATA").map(|p| PathBuf::from(p).join("MultiAudio").join("config.json"))
}

impl Config {
    pub fn load() -> Self {
        path()
            .and_then(|p| std::fs::read_to_string(p).ok())
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }

    pub fn save(&self) {
        if let Some(p) = path() {
            if let Some(dir) = p.parent() {
                let _ = std::fs::create_dir_all(dir);
            }
            if let Ok(s) = serde_json::to_string_pretty(self) {
                let _ = std::fs::write(p, s);
            }
        }
    }
}
