//! D-Bus service (`dev.screenflow.Daemon1` at `/dev/screenflow/Daemon1`).

use crate::kwin;
use screenflow_core::{build_discovery, Config, DaemonState, Event, DBUS_PATH};
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};
use tokio::sync::mpsc::UnboundedSender;
use zbus::object_server::SignalEmitter;
use zbus::{fdo, interface, Connection};

#[derive(Clone, Debug)]
pub enum DaemonCmd {
    Engine(Event),
    SetConfig(Config),
    SetPaused(bool),
    SetAllSpeakers(bool),
    Quit,
}

#[derive(Clone, Debug, Default)]
pub struct SharedSnapshot {
    pub state: DaemonState,
    pub config: Config,
}

pub struct DaemonIpc {
    pub shared: Arc<RwLock<SharedSnapshot>>,
    pub config_path: PathBuf,
    pub tx: UnboundedSender<DaemonCmd>,
}

/// Writes `text` atomically to `path` via a sibling temporary file so readers never see partial writes.
pub fn write_config_atomic(path: &Path, text: &str) -> std::io::Result<()> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension("toml.tmp");
    std::fs::write(&tmp, text)?;
    std::fs::rename(&tmp, path)
}

#[interface(name = "dev.screenflow.Daemon1")]
impl DaemonIpc {
    fn window_changed(&self, payload: &str) {
        match kwin::parse_window(payload) {
            Ok(ev) => {
                let _ = self.tx.send(DaemonCmd::Engine(ev));
            }
            Err(e) => crate::log::warn(&format!("bad WindowChanged payload: {e}")),
        }
    }

    fn window_removed(&self, id: &str) {
        let _ = self
            .tx
            .send(DaemonCmd::Engine(Event::WindowRemoved(id.to_string())));
    }

    fn window_activated(&self, id: &str) {
        let _ = self
            .tx
            .send(DaemonCmd::Engine(Event::WindowActivated(id.to_string())));
    }

    fn resync(&self, payload: &str) {
        match kwin::parse_resync(payload) {
            Ok(ev) => {
                let _ = self.tx.send(DaemonCmd::Engine(ev));
            }
            Err(e) => crate::log::warn(&format!("bad Resync payload: {e}")),
        }
    }

    fn get_state(&self) -> String {
        let guard = self.shared.read().expect("shared state lock");
        serde_json::to_string(&guard.state).unwrap_or_else(|_| "{}".into())
    }

    fn get_config(&self) -> String {
        let guard = self.shared.read().expect("shared state lock");
        guard.config.to_toml()
    }

    fn set_config(&self, toml_text: &str) -> fdo::Result<bool> {
        let cfg = Config::parse(toml_text).map_err(|e| fdo::Error::InvalidArgs(e.to_string()))?;
        let formatted = cfg.to_toml();
        write_config_atomic(&self.config_path, &formatted).map_err(|e| {
            fdo::Error::Failed(format!(
                "failed to write {}: {e}",
                self.config_path.display()
            ))
        })?;
        let _ = self.tx.send(DaemonCmd::SetConfig(cfg));
        Ok(true)
    }

    fn list_sinks(&self) -> String {
        let guard = self.shared.read().expect("shared state lock");
        serde_json::to_string(&guard.state.audio.sinks).unwrap_or_else(|_| "[]".into())
    }

    fn discover(&self) -> String {
        let guard = self.shared.read().expect("shared state lock");
        let res = build_discovery(&guard.state.displays, &guard.state.audio);
        serde_json::to_string(&res).unwrap_or_else(|_| "{}".into())
    }

    fn set_paused(&self, paused: bool) {
        let _ = self.tx.send(DaemonCmd::SetPaused(paused));
    }

    fn set_all_speakers(&self, enabled: bool) {
        let _ = self.tx.send(DaemonCmd::SetAllSpeakers(enabled));
    }

    #[zbus(signal)]
    pub async fn state_changed(emitter: &SignalEmitter<'_>) -> zbus::Result<()>;
}

pub async fn emit_state_changed(conn: &Connection) {
    if let Ok(iface_ref) = conn
        .object_server()
        .interface::<_, DaemonIpc>(DBUS_PATH)
        .await
    {
        let _ = DaemonIpc::state_changed(iface_ref.signal_emitter()).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn atomic_config_write_creates_dirs_and_replaces_file() {
        let base = std::env::temp_dir().join(format!("sf-ipc-test-{}", std::process::id()));
        let path = base.join("nested/config.toml");
        write_config_atomic(&path, "version = 1\n").unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "version = 1\n");
        write_config_atomic(&path, "version = 1\n[general]\nsettle_ms = 300\n").unwrap();
        let cfg = Config::parse(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(cfg.general.settle_ms, 300);
        let _ = std::fs::remove_dir_all(&base);
    }
}
