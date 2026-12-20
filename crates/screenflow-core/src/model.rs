//! Core data types shared by every ScreenFlow component.

use serde::{Deserialize, Serialize};
use std::fmt;

/// Monotonic milliseconds. The caller supplies the clock, which keeps the engine testable.
pub type Ms = u64;

/// Stable identity of a display.
///
/// `"<manufacturer>|<model>|<serial>"` when the EDID serial is known, otherwise the
/// connector name (for example `eDP-1`). Connector names can change when cables are
/// replugged, so the serial form is preferred.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct DisplayKey(pub String);

impl DisplayKey {
    pub fn new(manufacturer: &str, model: &str, serial: &str, connector: &str) -> Self {
        let serial = serial.trim();
        if serial.is_empty() {
            DisplayKey(connector.trim().to_string())
        } else {
            DisplayKey(format!(
                "{}|{}|{}",
                manufacturer.trim(),
                model.trim(),
                serial
            ))
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for DisplayKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl From<&str> for DisplayKey {
    fn from(s: &str) -> Self {
        DisplayKey(s.to_string())
    }
}

/// A physical output as reported by the compositor.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Display {
    pub key: DisplayKey,
    pub connector: String,
    pub model: String,
    pub manufacturer: String,
    pub serial: String,
    #[serde(default)]
    pub x: i32,
    #[serde(default)]
    pub y: i32,
    #[serde(default)]
    pub width: u32,
    #[serde(default)]
    pub height: u32,
}

impl Display {
    /// True when the EDID serial is missing or a generic placeholder (`"1"`), meaning
    /// the key falls back to the connector name or may collide across identical dongles.
    pub fn has_unstable_key(&self) -> bool {
        let s = self.serial.trim();
        s.is_empty() || s == "1"
    }
}

/// A normal application window.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Window {
    pub id: String,
    pub pid: i32,
    #[serde(default)]
    pub class: String,
    #[serde(default)]
    pub desktop_file: String,
    pub display: DisplayKey,
    #[serde(default)]
    pub minimized: bool,
}

/// A playback stream (PipeWire/PulseAudio sink input).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Stream {
    pub id: u32,
    pub pid: Option<i32>,
    #[serde(default)]
    pub app_name: String,
    #[serde(default)]
    pub binary: String,
    /// Name of the sink the stream is currently connected to.
    pub sink: String,
}

/// A playback device.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Sink {
    pub name: String,
    #[serde(default)]
    pub description: String,
    /// `node.nick`, for HDMI sinks this is usually the monitor name.
    #[serde(default)]
    pub nick: String,
    /// `device.product.name` of the active card port, if any (the monitor name for HDMI).
    #[serde(default)]
    pub product_name: Option<String>,
}

/// An available port on a sound card (used by `discover` and `doctor` to explain why a
/// physically connected HDMI monitor currently has no active sink).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CardPort {
    pub card_name: String,
    pub active_profile: String,
    pub port_name: String,
    #[serde(default)]
    pub product_name: Option<String>,
    #[serde(default)]
    pub profiles: Vec<String>,
}

/// Snapshot of the audio server state.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Audio {
    pub streams: Vec<Stream>,
    pub sinks: Vec<Sink>,
    pub default_sink: Option<String>,
    #[serde(default)]
    pub ports: Vec<CardPort>,
}
