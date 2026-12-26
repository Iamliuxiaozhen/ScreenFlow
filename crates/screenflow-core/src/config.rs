//! Configuration model (`~/.config/screenflow/config.toml`).

use crate::model::{DisplayKey, Window};
use serde::{Deserialize, Serialize};
use thiserror::Error;

pub const CONFIG_VERSION: u32 = 1;

#[derive(Debug, Error, PartialEq)]
pub enum ConfigError {
    #[error("invalid TOML: {0}")]
    Parse(String),
    #[error("unsupported config version {0} (expected {CONFIG_VERSION})")]
    Version(u32),
    #[error("duplicate display id: {0}")]
    DuplicateDisplay(String),
    #[error("display '{0}': device output needs sink_name or product_name")]
    EmptyDevice(String),
    #[error("app rule #{0}: match must set at least one of binary, class, desktop_file")]
    EmptyMatch(usize),
    #[error("app rule #{0}: pin_display '{1}' is not a configured display")]
    UnknownPin(usize, String),
    #[error("{0} must be between {1} and {2} ms")]
    Range(&'static str, u64, u64),
}

/// How a window position is turned into one target display when several candidates exist.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Arbitration {
    /// The most recently focused window wins.
    #[default]
    Focus,
    /// The configured display priority wins; only displays with a device output compete.
    Priority,
}

/// Selects a playback device. Resolved against the live sink list every time.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceMatch {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sink_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub product_name: Option<String>,
}

/// What happens to an app's audio when its window is on a given display.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum OutputCfg {
    /// Do not touch the stream.
    Keep,
    /// Send the stream to the current system default sink.
    Default,
    /// Send the stream to the combined "all speakers" virtual sink.
    All,
    /// Send the stream to a specific device.
    Device(DeviceMatch),
}

/// How the "all speakers" combined sink chooses its member devices.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AllSpeakersMode {
    /// Automatically include every active physical output sink.
    #[default]
    Auto,
    /// Only include the sinks explicitly listed in `sinks`.
    Selected,
}

/// Configuration for the combined "all speakers" virtual sink.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AllSpeakersCfg {
    #[serde(default)]
    pub mode: AllSpeakersMode,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sinks: Vec<String>,
}

fn d_hysteresis() -> u64 {
    400
}
fn d_settle() -> u64 {
    250
}
fn d_min_move() -> u64 {
    1000
}
fn d_grace() -> u64 {
    5000
}
fn d_true() -> bool {
    true
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct General {
    #[serde(default)]
    pub arbitration: Arbitration,
    #[serde(default = "d_hysteresis")]
    pub focus_hysteresis_ms: u64,
    #[serde(default = "d_settle")]
    pub settle_ms: u64,
    #[serde(default = "d_min_move")]
    pub min_move_interval_ms: u64,
    #[serde(default = "d_grace")]
    pub manual_grace_ms: u64,
    #[serde(default = "d_true")]
    pub restore_on_exit: bool,
}

impl Default for General {
    fn default() -> Self {
        General {
            arbitration: Arbitration::default(),
            focus_hysteresis_ms: d_hysteresis(),
            settle_ms: d_settle(),
            min_move_interval_ms: d_min_move(),
            manual_grace_ms: d_grace(),
            restore_on_exit: true,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DisplayCfg {
    /// A [`DisplayKey`] string.
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    pub output: OutputCfg,
    /// Used by the `priority` arbitration; larger wins.
    #[serde(default)]
    pub priority: i32,
}

/// Selects an application. Every field that is set must match (ASCII case-insensitive).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppMatch {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub binary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub class: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub desktop_file: Option<String>,
}

impl AppMatch {
    fn is_empty(&self) -> bool {
        self.binary.is_none() && self.class.is_none() && self.desktop_file.is_none()
    }

    /// `binary` is the audio stream's process binary; windows are the app's windows.
    pub fn matches(&self, binary: &str, windows: &[Window]) -> bool {
        if self.is_empty() {
            return false;
        }
        let eq = |a: &str, b: &str| a.eq_ignore_ascii_case(b);
        if let Some(b) = &self.binary {
            if !eq(b, binary) {
                return false;
            }
        }
        if let Some(c) = &self.class {
            if !windows.iter().any(|w| eq(c, &w.class)) {
                return false;
            }
        }
        if let Some(d) = &self.desktop_file {
            if !windows.iter().any(|w| eq(d, &w.desktop_file)) {
                return false;
            }
        }
        true
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppRule {
    #[serde(rename = "match")]
    pub matcher: AppMatch,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub arbitration: Option<Arbitration>,
    /// Always use this display's output, wherever the windows are.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pin_display: Option<String>,
    #[serde(default = "d_true")]
    pub enabled: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Config {
    #[serde(default = "default_version")]
    pub version: u32,
    #[serde(default)]
    pub general: General,
    #[serde(default)]
    pub all_speakers: AllSpeakersCfg,
    #[serde(default, rename = "display")]
    pub displays: Vec<DisplayCfg>,
    #[serde(default, rename = "app")]
    pub apps: Vec<AppRule>,
}

fn default_version() -> u32 {
    CONFIG_VERSION
}

impl Default for Config {
    fn default() -> Self {
        Config {
            version: CONFIG_VERSION,
            general: General::default(),
            all_speakers: AllSpeakersCfg::default(),
            displays: Vec::new(),
            apps: Vec::new(),
        }
    }
}

impl Config {
    /// Default user configuration file path (`$XDG_CONFIG_HOME/screenflow/config.toml`
    /// or `$HOME/.config/screenflow/config.toml`).
    pub fn default_path() -> std::path::PathBuf {
        if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()) {
            return std::path::PathBuf::from(xdg).join("screenflow/config.toml");
        }
        if let Some(home) = std::env::var_os("HOME").filter(|v| !v.is_empty()) {
            return std::path::PathBuf::from(home).join(".config/screenflow/config.toml");
        }
        std::path::PathBuf::from("config.toml")
    }

    pub fn parse(text: &str) -> Result<Config, ConfigError> {
        let cfg: Config = toml::from_str(text).map_err(|e| ConfigError::Parse(e.to_string()))?;
        cfg.validate()?;
        Ok(cfg)
    }

    pub fn to_toml(&self) -> String {
        toml::to_string_pretty(self).expect("config is always serializable")
    }

    pub fn validate(&self) -> Result<(), ConfigError> {
        if self.version != CONFIG_VERSION {
            return Err(ConfigError::Version(self.version));
        }
        let g = &self.general;
        range("focus_hysteresis_ms", g.focus_hysteresis_ms, 0, 10_000)?;
        range("settle_ms", g.settle_ms, 0, 10_000)?;
        range("min_move_interval_ms", g.min_move_interval_ms, 0, 60_000)?;
        range("manual_grace_ms", g.manual_grace_ms, 0, 600_000)?;
        let mut seen = std::collections::HashSet::new();
        for d in &self.displays {
            if !seen.insert(d.id.as_str()) {
                return Err(ConfigError::DuplicateDisplay(d.id.clone()));
            }
            if let OutputCfg::Device(m) = &d.output {
                if m.sink_name.is_none() && m.product_name.is_none() {
                    return Err(ConfigError::EmptyDevice(d.id.clone()));
                }
            }
        }
        for (i, a) in self.apps.iter().enumerate() {
            if a.matcher.is_empty() {
                return Err(ConfigError::EmptyMatch(i + 1));
            }
            if let Some(p) = &a.pin_display {
                if !seen.contains(p.as_str()) {
                    return Err(ConfigError::UnknownPin(i + 1, p.clone()));
                }
            }
        }
        Ok(())
    }

    pub fn display(&self, key: &DisplayKey) -> Option<&DisplayCfg> {
        self.displays.iter().find(|d| d.id == key.0)
    }

    /// Output behaviour for a display; displays that are not configured are left alone.
    pub fn output_for(&self, key: &DisplayKey) -> OutputCfg {
        self.display(key)
            .map(|d| d.output.clone())
            .unwrap_or(OutputCfg::Keep)
    }

    pub fn priority_of(&self, key: &DisplayKey) -> i32 {
        self.display(key).map(|d| d.priority).unwrap_or(0)
    }

    /// True when any configured display routes to the combined "all speakers" sink.
    pub fn uses_all_speakers_output(&self) -> bool {
        self.displays.iter().any(|d| d.output == OutputCfg::All)
    }

    /// The first rule that matches the application.
    pub fn rule_for(&self, binary: &str, windows: &[Window]) -> Option<&AppRule> {
        self.apps
            .iter()
            .find(|a| a.matcher.matches(binary, windows))
    }
}

fn range(name: &'static str, v: u64, lo: u64, hi: u64) -> Result<(), ConfigError> {
    if v < lo || v > hi {
        Err(ConfigError::Range(name, lo, hi))
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"
version = 1

[general]
arbitration = "priority"
focus_hysteresis_ms = 600

[[display]]
id = "HJW|HDMI TO USB|1"
label = "capture"
output = { kind = "device", product_name = "HDMI TO USB" }
priority = 10

[[display]]
id = "Xiaomi Corporation|Mi Monitor|6732100024978"
output = { kind = "keep" }

[[display]]
id = "eDP-1"
output = { kind = "default" }

[[app]]
match = { binary = "mpv" }
arbitration = "focus"
pin_display = "HJW|HDMI TO USB|1"
"#;

    #[test]
    fn parses_sample() {
        let c = Config::parse(SAMPLE).unwrap();
        assert_eq!(c.general.arbitration, Arbitration::Priority);
        assert_eq!(c.general.focus_hysteresis_ms, 600);
        assert_eq!(c.general.settle_ms, 250, "unset fields use defaults");
        assert!(c.general.restore_on_exit);
        assert_eq!(c.displays.len(), 3);
        assert_eq!(c.priority_of(&"HJW|HDMI TO USB|1".into()), 10);
        assert_eq!(c.output_for(&"eDP-1".into()), OutputCfg::Default);
        assert_eq!(c.apps[0].pin_display.as_deref(), Some("HJW|HDMI TO USB|1"));
    }

    #[test]
    fn unknown_display_is_keep() {
        let c = Config::default();
        assert_eq!(c.output_for(&"nope".into()), OutputCfg::Keep);
        assert_eq!(c.priority_of(&"nope".into()), 0);
    }

    #[test]
    fn roundtrip() {
        let c = Config::parse(SAMPLE).unwrap();
        let again = Config::parse(&c.to_toml()).unwrap();
        assert_eq!(c, again);
    }

    #[test]
    fn empty_file_is_valid_default() {
        assert_eq!(Config::parse("").unwrap(), Config::default());
    }

    #[test]
    fn rejects_bad_input() {
        assert!(matches!(
            Config::parse("version = 2"),
            Err(ConfigError::Version(2))
        ));
        assert!(matches!(
            Config::parse("not toml ["),
            Err(ConfigError::Parse(_))
        ));
        let dup =
            "[[display]]\nid='a'\noutput={kind='keep'}\n[[display]]\nid='a'\noutput={kind='keep'}";
        assert_eq!(
            Config::parse(dup),
            Err(ConfigError::DuplicateDisplay("a".into()))
        );
        let empty_dev = "[[display]]\nid='a'\noutput={kind='device'}";
        assert_eq!(
            Config::parse(empty_dev),
            Err(ConfigError::EmptyDevice("a".into()))
        );
        let empty_match = "[[app]]\nmatch={}";
        assert_eq!(Config::parse(empty_match), Err(ConfigError::EmptyMatch(1)));
        let bad_pin = "[[app]]\nmatch={binary='x'}\npin_display='zzz'";
        assert_eq!(
            Config::parse(bad_pin),
            Err(ConfigError::UnknownPin(1, "zzz".into()))
        );
        let bad_range = "[general]\nfocus_hysteresis_ms = 99999";
        assert!(matches!(
            Config::parse(bad_range),
            Err(ConfigError::Range("focus_hysteresis_ms", 0, 10_000))
        ));
    }

    fn win(class: &str, desktop: &str) -> Window {
        Window {
            id: "w".into(),
            pid: 1,
            class: class.into(),
            desktop_file: desktop.into(),
            display: "d".into(),
            minimized: false,
        }
    }

    #[test]
    fn app_match_rules() {
        let m = AppMatch {
            binary: Some("Chrome".into()),
            ..Default::default()
        };
        assert!(m.matches("chrome", &[]));
        assert!(!m.matches("firefox", &[]));
        let m = AppMatch {
            class: Some("org.kde.konsole".into()),
            ..Default::default()
        };
        assert!(m.matches("x", &[win("org.kde.konsole", "")]));
        assert!(!m.matches("x", &[win("other", "")]));
        let m = AppMatch {
            binary: Some("chrome".into()),
            desktop_file: Some("google-chrome".into()),
            ..Default::default()
        };
        assert!(m.matches("chrome", &[win("", "google-chrome")]));
        assert!(
            !m.matches("chrome", &[win("", "other")]),
            "all set fields must match"
        );
        assert!(
            !AppMatch::default().matches("anything", &[]),
            "empty match never matches"
        );
    }

    #[test]
    fn parses_all_speakers_config_and_display_output() {
        let raw = r#"
version = 1

[all_speakers]
mode = "selected"
sinks = ["alsa_output.a", "alsa_output.b"]

[[display]]
id = "DP-1"
output = { kind = "all" }
priority = 5
"#;
        let cfg = Config::parse(raw).unwrap();
        assert_eq!(cfg.all_speakers.mode, AllSpeakersMode::Selected);
        assert_eq!(
            cfg.all_speakers.sinks,
            vec!["alsa_output.a", "alsa_output.b"]
        );
        assert_eq!(cfg.output_for(&"DP-1".into()), OutputCfg::All);
        assert!(cfg.uses_all_speakers_output());
        let again = Config::parse(&cfg.to_toml()).unwrap();
        assert_eq!(cfg, again);
    }
}
