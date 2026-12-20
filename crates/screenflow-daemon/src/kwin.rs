//! KWin bridge: parses what the KWin script reports and loads/unloads the script itself.

use anyhow::{bail, Context, Result};
use screenflow_core::{Display, DisplayKey, Event, Window};
use serde::Deserialize;
use std::path::{Path, PathBuf};

pub const SCRIPT_NAME: &str = "screenflow";
const KWIN: &str = "org.kde.KWin";

#[derive(Deserialize)]
struct DisplayJson {
    name: String,
    #[serde(default)]
    model: String,
    #[serde(default)]
    mfr: String,
    #[serde(default)]
    serial: String,
    #[serde(default)]
    x: i32,
    #[serde(default)]
    y: i32,
    #[serde(default)]
    width: u32,
    #[serde(default)]
    height: u32,
}

impl DisplayJson {
    fn into_display(self) -> Display {
        Display {
            key: DisplayKey::new(&self.mfr, &self.model, &self.serial, &self.name),
            connector: self.name,
            model: self.model,
            manufacturer: self.mfr,
            serial: self.serial,
            x: self.x,
            y: self.y,
            width: self.width,
            height: self.height,
        }
    }
}

#[derive(Deserialize)]
struct WindowJson {
    id: String,
    pid: i32,
    #[serde(default)]
    cls: String,
    #[serde(default)]
    desktop: String,
    #[serde(default)]
    normal: bool,
    #[serde(default)]
    min: bool,
    #[serde(default)]
    out_name: String,
    #[serde(default)]
    out_model: String,
    #[serde(default)]
    out_mfr: String,
    #[serde(default)]
    out_serial: String,
}

impl WindowJson {
    /// Panels, docks, popups and windows without a PID cannot own an audio stream.
    fn eligible(&self) -> bool {
        self.normal && self.pid > 0 && !self.id.is_empty()
    }

    fn into_window(self) -> Window {
        Window {
            display: DisplayKey::new(
                &self.out_mfr,
                &self.out_model,
                &self.out_serial,
                &self.out_name,
            ),
            id: self.id,
            pid: self.pid,
            class: self.cls,
            desktop_file: self.desktop,
            minimized: self.min,
        }
    }
}

#[derive(Deserialize)]
struct ResyncJson {
    #[serde(default)]
    displays: Vec<DisplayJson>,
    #[serde(default)]
    windows: Vec<WindowJson>,
}

pub fn parse_resync(payload: &str) -> Result<Event> {
    let val: serde_json::Value = serde_json::from_str(payload).context("resync payload")?;
    if !val.is_object() {
        bail!("resync payload must be a JSON object");
    }
    let r: ResyncJson = serde_json::from_value(val).context("resync fields")?;
    Ok(Event::Resync {
        displays: r
            .displays
            .into_iter()
            .map(DisplayJson::into_display)
            .collect(),
        windows: r
            .windows
            .into_iter()
            .filter(WindowJson::eligible)
            .map(WindowJson::into_window)
            .collect(),
    })
}

/// A window that stops being eligible is reported as removed.
pub fn parse_window(payload: &str) -> Result<Event> {
    let w: WindowJson = serde_json::from_str(payload).context("window payload")?;
    if w.eligible() {
        Ok(Event::WindowChanged(w.into_window()))
    } else {
        Ok(Event::WindowRemoved(w.id))
    }
}

/// Where the installed (or, during development, the in-tree) script lives.
pub fn find_script(explicit: Option<PathBuf>) -> Option<PathBuf> {
    if let Some(p) = explicit {
        return Some(p);
    }
    if let Ok(p) = std::env::var("SCREENFLOW_KWIN_SCRIPT") {
        return Some(PathBuf::from(p));
    }
    [
        "/usr/share/kwin/scripts/screenflow/contents/code/main.js",
        "kwin-script/screenflow/contents/code/main.js",
    ]
    .iter()
    .map(PathBuf::from)
    .find(|p| p.is_file())
}

/// Loads the script under a fixed name. KWin refuses a second script with the same name
/// (it answers -1), so a stale one from a previous run is unloaded first.
pub async fn load(conn: &zbus::Connection, script: &Path) -> Result<()> {
    let _ = unload(conn).await;
    let path = script
        .canonicalize()
        .with_context(|| format!("script not found: {}", script.display()))?;
    let reply = conn
        .call_method(
            Some(KWIN),
            "/Scripting",
            Some("org.kde.kwin.Scripting"),
            "loadScript",
            &(path.to_string_lossy().as_ref(), SCRIPT_NAME),
        )
        .await
        .context("KWin loadScript")?;
    let id: i32 = reply.body().deserialize().context("loadScript reply")?;
    if id < 0 {
        bail!("KWin refused to load {}", path.display());
    }
    conn.call_method(
        Some(KWIN),
        format!("/Scripting/Script{id}"),
        Some("org.kde.kwin.Script"),
        "run",
        &(),
    )
    .await
    .context("KWin script run")?;
    Ok(())
}

pub async fn unload(conn: &zbus::Connection) -> Result<bool> {
    let reply = conn
        .call_method(
            Some(KWIN),
            "/Scripting",
            Some("org.kde.kwin.Scripting"),
            "unloadScript",
            &(SCRIPT_NAME,),
        )
        .await?;
    Ok(reply.body().deserialize()?)
}

#[cfg(test)]
mod tests {
    use super::*;

    const WIN: &str = r#"{"id":"{abc}","pid":23048,"cls":"google-chrome","desktop":"google-chrome","normal":true,"min":false,
        "out_name":"HDMI-A-3","out_model":"HDMI TO USB","out_mfr":"HJW","out_serial":"1"}"#;

    #[test]
    fn window_event() {
        match parse_window(WIN).unwrap() {
            Event::WindowChanged(w) => {
                assert_eq!(w.pid, 23048);
                assert_eq!(w.display, DisplayKey::from("HJW|HDMI TO USB|1"));
                assert_eq!(w.desktop_file, "google-chrome");
                assert!(!w.minimized);
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn display_without_serial_uses_connector() {
        let p = r#"{"id":"x","pid":5,"normal":true,"out_name":"eDP-1","out_model":"eDP-1","out_mfr":"CIT","out_serial":""}"#;
        match parse_window(p).unwrap() {
            Event::WindowChanged(w) => assert_eq!(w.display, DisplayKey::from("eDP-1")),
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn ineligible_window_becomes_removal() {
        let panel = WIN.replace("\"normal\":true", "\"normal\":false");
        assert!(matches!(parse_window(&panel).unwrap(), Event::WindowRemoved(id) if id == "{abc}"));
        let nopid = WIN.replace("23048", "-1");
        assert!(matches!(
            parse_window(&nopid).unwrap(),
            Event::WindowRemoved(_)
        ));
    }

    #[test]
    fn resync_filters_and_maps() {
        let p = format!(
            r#"{{"displays":[{{"name":"DP-6","model":"Mi Monitor","mfr":"Xiaomi Corporation","serial":"6732100024978"}}],
                "windows":[{WIN},{{"id":"panel","pid":4448,"normal":false}}]}}"#
        );
        match parse_resync(&p).unwrap() {
            Event::Resync { displays, windows } => {
                assert_eq!(displays.len(), 1);
                assert_eq!(
                    displays[0].key,
                    DisplayKey::from("Xiaomi Corporation|Mi Monitor|6732100024978")
                );
                assert_eq!(windows.len(), 1);
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn rejects_garbage() {
        assert!(parse_window("not json").is_err());
        assert!(parse_resync("[]").is_err());
    }
}
