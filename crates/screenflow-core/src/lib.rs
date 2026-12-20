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
pub mod engine;
pub mod matcher;
pub mod model;
pub mod sinks;

pub use config::{Arbitration, Config, ConfigError, DeviceMatch, OutputCfg};
pub use engine::{Action, Engine, Event, RouteState, StreamReport};
pub use model::{Audio, Display, DisplayKey, Ms, Sink, Stream, Window};
