//! ScreenFlow core: pure routing logic with no I/O.
//!
//! * [`model`] - displays, windows, streams, sinks
//! * [`config`] - the TOML configuration
//! * [`matcher`] - stream to application matching (follows parent processes)
//! * [`sinks`] - device selector resolution
//! * [`arbiter`] - focus / priority arbitration and hysteresis
//! * [`engine`] - the state machine that turns events into move actions

pub mod arbiter;
pub mod config;
pub mod discover;
pub mod engine;
pub mod ipc;
pub mod matcher;
pub mod model;
pub mod sinks;

pub use config::{
    AllSpeakersCfg, AllSpeakersMode, Arbitration, Config, ConfigError, DeviceMatch, OutputCfg,
};
pub use discover::{
    build_discovery, diagnose, DiscoveredDisplay, DiscoveryResult, DoctorFinding, Severity,
};
pub use engine::{Action, Engine, Event, RouteState, StreamReport};
pub use ipc::{DaemonState, MoveRecord, DBUS_INTERFACE, DBUS_PATH, DBUS_SERVICE};
pub use model::{Audio, CardPort, Display, DisplayKey, Ms, Sink, Stream, Window};
pub use sinks::{
    eligible_speaker_sinks, is_excluded_from_all_speakers, select_combine_slaves, ALL_SPEAKERS_SINK,
};
