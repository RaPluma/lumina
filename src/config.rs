//! Persisted settings.
//!
//! Stored next to the executable as `lumina.json`. Load is forgiving: a broken
//! file falls back to defaults and is reported to the caller so the UI can say
//! so instead of silently overwriting what the user edited.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Config {
    pub auto_start: bool,
    pub theme: ThemeConfig,
    pub display: DisplayConfig,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct ThemeConfig {
    /// Master switch for automatic scheduling (PowerToys calls it Light Switch).
    pub enabled: bool,
    /// `auto` follows sunrise/sunset, `custom` uses the two times below.
    pub mode: ThemeMode,
    /// "HH:MM", local time.
    pub sunrise: String,
    pub sunset: String,
    /// Minutes added to the computed (or fixed) switch times; negative = earlier.
    pub offset_sunrise: i32,
    pub offset_sunset: i32,
    /// Optional coordinates; without them `auto` degrades to the fixed times.
    pub latitude: Option<f64>,
    pub longitude: Option<f64>,
    /// `colors` flips the light/dark colours only, `full` applies a .theme file.
    pub apply_mode: ApplyMode,
    pub day_theme: Option<String>,
    pub night_theme: Option<String>,
    /// Test switch: compute and log the decision without touching the system.
    pub dry_run: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct DisplayConfig {
    pub step: u32,
    /// Minimum gap between hardware brightness writes. DDC/CI transactions take
    /// 30-60 ms on the I2C bus and monitors drop commands written faster than
    /// that, so changes are coalesced to this pace (0 = write immediately).
    pub debounce_ms: u32,
    /// Internal panels are written through the display IOCTL (no I2C round
    /// trip), so they can follow the slider much faster.
    pub debounce_internal_ms: u32,
    /// Test switch: log brightness writes instead of sending them to hardware.
    pub dry_run: bool,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum ThemeMode {
    #[default]
    Auto,
    Custom,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum ApplyMode {
    #[default]
    Colors,
    Full,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            auto_start: true,
            theme: ThemeConfig::default(),
            display: DisplayConfig::default(),
        }
    }
}

impl Default for ThemeConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            mode: ThemeMode::Auto,
            sunrise: "07:00".into(),
            sunset: "19:00".into(),
            offset_sunrise: 0,
            offset_sunset: 0,
            latitude: None,
            longitude: None,
            apply_mode: ApplyMode::Colors,
            day_theme: None,
            night_theme: None,
            dry_run: false,
        }
    }
}

impl Default for DisplayConfig {
    fn default() -> Self {
        Self {
            step: 5,
            debounce_ms: 60,
            debounce_internal_ms: 30,
            dry_run: false,
        }
    }
}

pub fn config_path() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()))
        .unwrap_or_else(|| PathBuf::from("."))
        .join("lumina.json")
}

impl Config {
    pub fn load() -> (Self, Option<String>) {
        let path = config_path();
        match std::fs::read_to_string(&path) {
            Ok(text) => match serde_json::from_str::<Config>(&text) {
                Ok(cfg) => (cfg, None),
                Err(e) => (Config::default(), Some(format!("lumina.json 解析失败：{e}"))),
            },
            Err(_) => (Config::default(), None),
        }
    }

    pub fn save(&self) -> Result<(), String> {
        let text = serde_json::to_string_pretty(self).map_err(|e| e.to_string())?;
        std::fs::write(config_path(), text).map_err(|e| e.to_string())
    }
}

/// "HH:MM" -> minutes since midnight.
pub fn parse_hhmm(text: &str) -> Option<u32> {
    let (h, m) = text.trim().split_once(':')?;
    let h: u32 = h.trim().parse().ok()?;
    let m: u32 = m.trim().parse().ok()?;
    if h > 23 || m > 59 {
        return None;
    }
    Some(h * 60 + m)
}

pub fn format_hhmm(minutes: u32) -> String {
    let m = minutes % (24 * 60);
    format!("{:02}:{:02}", m / 60, m % 60)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hhmm_roundtrip() {
        assert_eq!(parse_hhmm("07:05"), Some(7 * 60 + 5));
        assert_eq!(format_hhmm(7 * 60 + 5), "07:05");
        assert_eq!(parse_hhmm("24:00"), None);
        assert_eq!(parse_hhmm("7"), None);
        assert_eq!(parse_hhmm("07:60"), None);
    }

    #[test]
    fn defaults_are_valid() {
        let cfg = Config::default();
        assert_eq!(parse_hhmm(&cfg.theme.sunrise), Some(7 * 60));
        assert_eq!(parse_hhmm(&cfg.theme.sunset), Some(19 * 60));
        assert!(cfg.display.step >= 1);
        // DDC needs a gap between writes or monitors drop commands.
        assert!(cfg.display.debounce_ms >= 40);
        assert!(cfg.display.debounce_internal_ms <= cfg.display.debounce_ms);
    }

    #[test]
    fn partial_json_falls_back_to_defaults() {
        let cfg: Config = serde_json::from_str(r#"{"auto_start":false}"#).unwrap();
        assert!(!cfg.auto_start);
        assert_eq!(cfg.theme.mode, ThemeMode::Auto);
        assert_eq!(cfg.display.step, 5);
    }
}
