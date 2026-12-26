//! D-Bus constants and JSON payload types shared by `screenflowd`, `screenflow`, and `screenflow-ui`.

use crate::engine::StreamReport;
use crate::model::{Audio, Display, Window};
use serde::{Deserialize, Serialize};

pub const DBUS_SERVICE: &str = "dev.screenflow.Daemon1";
pub const DBUS_PATH: &str = "/dev/screenflow/Daemon1";
pub const DBUS_INTERFACE: &str = "dev.screenflow.Daemon1";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MoveRecord {
    /// Seconds since UNIX_EPOCH when the move happened.
    pub unix_secs: u64,
    pub stream: u32,
    pub sink: String,
    pub summary: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DaemonState {
    pub paused: bool,
    #[serde(default)]
    pub all_speakers: bool,
    #[serde(default)]
    pub all_speakers_ready: bool,
    pub kwin_script_loaded: bool,
    pub config_path: String,
    pub displays: Vec<Display>,
    pub windows: Vec<Window>,
    pub audio: Audio,
    pub reports: Vec<StreamReport>,
    pub last_move: Option<MoveRecord>,
}
