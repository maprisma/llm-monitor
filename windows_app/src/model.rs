use std::fs;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

pub const APP_VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Snapshot {
    pub time: u64,
    pub gpu: Option<GpuStats>,
    pub system: SystemStats,
    pub runtimes: Vec<RuntimeInfo>,
    pub active: bool,
    pub busy: bool,
    pub llm_vram: u64,
    pub llm_spilled: u64,
    pub other_vram: u64,
    pub other_apps: Vec<OtherGpuApp>,
    pub primary: Option<PrimaryModel>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct GpuStats {
    pub name: String,
    pub backend: String,
    pub vram_total: u64,
    pub vram_used: u64,
    pub busy: Option<u32>,
    pub temp_c: Option<f32>,
    pub power_w: Option<f32>,
}

impl GpuStats {
    pub fn vram_free(&self) -> u64 {
        self.vram_total.saturating_sub(self.vram_used)
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct SystemStats {
    pub cpu_pct: f32,
    pub ram_used: u64,
    pub ram_total: u64,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct OtherGpuApp {
    pub name: String,
    pub vram: u64,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct RuntimeInfo {
    pub id: String,
    pub name: String,
    pub running: bool,
    pub installed: bool,
    pub processes: usize,
    pub cpu: Option<f32>,
    pub memory: u64,
    pub vram: u64,
    pub spilled: u64,
    pub models: Vec<ModelInfo>,
    pub clients: Vec<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ModelInfo {
    pub name: String,
    /// "loaded", "loading", "sleeping", "unloaded"
    pub state: String,
    pub context_used: Option<u64>,
    pub context_total: Option<u64>,
    pub context_vram: Option<u64>,
    pub context_vram_used: Option<u64>,
    pub output_used: Option<u64>,
    pub output_total: Option<u64>,
    pub output_vram: Option<u64>,
    pub generating: bool,
    pub vram: Option<u64>,
    pub speed: Option<SpeedStats>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct SpeedStats {
    pub current: Option<f64>,
    pub min: Option<f64>,
    pub avg: Option<f64>,
    pub max: Option<f64>,
    pub since_load: bool,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct PrimaryModel {
    pub runtime_name: String,
    pub model: ModelInfo,
}

fn default_true() -> bool {
    true
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// "system" or one of the 8 supported language codes.
    pub language: String,
    /// Background polling interval in seconds (2, 5, 10, 30, 60).
    pub refresh_interval: u64,
    /// Runtime HTTP API model-list cache interval in seconds (0 = Off, 30, 60, 120, 300, 600).
    pub api_poll_interval: u64,
    /// "native", "synthwave", "cozy", "terminal", "disco", "zen".
    pub skin: String,
    /// Corner radius preset: "default" (12), "small" (6), "round" (14), "square" (0).
    pub corners: String,
    /// Keep the app icon in the system tray when the window is closed.
    #[serde(default = "default_true")]
    pub permanent_tray: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            language: "system".to_string(),
            refresh_interval: 5,
            api_poll_interval: 60,
            skin: "native".to_string(),
            corners: "default".to_string(),
            permanent_tray: true,
        }
    }
}

impl Config {
    pub fn path() -> Option<PathBuf> {
        dirs::config_dir().map(|d| d.join("maprisma-llm-monitor").join("config.json"))
    }

    pub fn load() -> Self {
        let Some(path) = Self::path() else {
            return Self::default();
        };
        let Ok(raw) = fs::read_to_string(&path) else {
            return Self::default();
        };
        serde_json::from_str::<Self>(&raw).unwrap_or_default().sanitized()
    }

    pub fn save(&self) -> Result<(), String> {
        let Some(path) = Self::path() else {
            return Err("config directory unavailable".to_string());
        };
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        let data = serde_json::to_string_pretty(&self.clone().sanitized())
            .map_err(|e| e.to_string())?;
        let tmp = path.with_extension("json.tmp");
        fs::write(&tmp, data).map_err(|e| e.to_string())?;
        if path.exists() {
            let _ = fs::remove_file(&path);
        }
        fs::rename(&tmp, &path).map_err(|e| e.to_string())
    }

    pub fn sanitized(mut self) -> Self {
        self.refresh_interval = self.refresh_interval.clamp(1, 300);
        if self.api_poll_interval != 0 {
            self.api_poll_interval = self.api_poll_interval.clamp(5, 3600);
        }
        self
    }

    pub fn card_radius(&self) -> f32 {
        match self.corners.as_str() {
            "square" => 0.0,
            "small" => 6.0,
            "round" => 14.0,
            _ => 10.0,
        }
    }
}

pub fn format_gib(bytes: u64) -> String {
    let gib = bytes as f64 / (1024.0 * 1024.0 * 1024.0);
    if gib >= 100.0 {
        format!("{gib:.0}")
    } else {
        format!("{gib:.1}")
    }
}

pub fn format_bytes_human(bytes: u64) -> String {
    let gib = bytes as f64 / (1024.0 * 1024.0 * 1024.0);
    if gib >= 1.0 {
        format!("{gib:.1} GiB")
    } else {
        let mib = bytes as f64 / (1024.0 * 1024.0);
        if mib >= 1.0 {
            format!("{mib:.0} MiB")
        } else {
            format!("{} KiB", bytes / 1024)
        }
    }
}

pub fn format_tokens(n: u64) -> String {
    if n >= 1_000_000 {
        format!("{:.1}M", n as f64 / 1_000_000.0)
    } else if n >= 10_000 {
        format!("{}k", (n as f64 / 1000.0).round() as u64)
    } else if n >= 1_000 {
        format!("{:.1}k", n as f64 / 1000.0)
    } else {
        n.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_tokens_and_bytes() {
        assert_eq!(format_tokens(512), "512");
        assert_eq!(format_tokens(1500), "1.5k");
        assert_eq!(format_tokens(71_200), "71k");
        assert_eq!(format_tokens(1_250_000), "1.2M");
        assert_eq!(format_gib(18 * 1024 * 1024 * 1024), "18.0");
        assert_eq!(format_bytes_human(16 * 1024 * 1024), "16 MiB");
    }

    #[test]
    fn sanitizes_config_bounds() {
        let cfg = Config {
            refresh_interval: 0,
            api_poll_interval: 1,
            ..Default::default()
        }
        .sanitized();
        assert_eq!(cfg.refresh_interval, 1);
        assert_eq!(cfg.api_poll_interval, 5);
    }
}
