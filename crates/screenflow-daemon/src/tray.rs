//! System tray item powered by `ksni` (StatusNotifierItem over D-Bus).

use ksni::menu::{CheckmarkItem, MenuItem, StandardItem};
use ksni::{Icon, ToolTip, Tray, TrayMethods};
use std::process::Stdio;
use tokio::sync::mpsc::UnboundedSender;

#[derive(Clone, Debug)]
pub enum TrayAction {
    SetPaused(bool),
    SetAllSpeakers(bool),
    Quit,
}

pub struct ScreenFlowTray {
    pub paused: bool,
    pub all_speakers: bool,
    pub status_line: String,
    pub last_move: Option<String>,
    pub tx: UnboundedSender<TrayAction>,
}

/// D-Bus menu treats a single `_` as a keyboard accelerator mnemonic; double them for literal text.
fn escape_menu_label(s: &str) -> String {
    s.replace('_', "__")
}

/// Fallback 24x24 ARGB32 icon in case the desktop theme does not provide `audio-card`.
fn fallback_icon() -> Icon {
    let w = 24i32;
    let h = 24i32;
    let mut data = Vec::with_capacity((w * h * 4) as usize);
    for y in 0..h {
        for x in 0..w {
            let border = x == 1 || x == w - 2 || y == 1 || y == h - 2;
            let inside = (1..w - 1).contains(&x) && (1..h - 1).contains(&y);
            let wave = (x == 12 && (7..=16).contains(&y))
                || (x == 15 && (5..=18).contains(&y))
                || (x == 18 && (8..=15).contains(&y))
                || ((5..=9).contains(&x) && (9..=14).contains(&y));
            let argb: [u8; 4] = if wave {
                [0xff, 0xff, 0xff, 0xff]
            } else if border {
                [0xff, 0x1e, 0x88, 0xe5]
            } else if inside {
                [0xff, 0x15, 0x65, 0xc0]
            } else {
                [0x00, 0x00, 0x00, 0x00]
            };
            data.extend_from_slice(&argb);
        }
    }
    Icon {
        width: w,
        height: h,
        data,
    }
}

pub fn launch_settings_ui() {
    let candidate = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|dir| dir.join("screenflow-ui")))
        .filter(|p| p.is_file());
    let bin = candidate
        .as_deref()
        .unwrap_or_else(|| std::path::Path::new("screenflow-ui"));
    match std::process::Command::new(bin)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    {
        Ok(_) => {}
        Err(e) => crate::log::warn(&format!("cannot launch {}: {e}", bin.display())),
    }
}

impl Tray for ScreenFlowTray {
    fn id(&self) -> String {
        "screenflow".into()
    }

    fn title(&self) -> String {
        "ScreenFlow".into()
    }

    fn icon_name(&self) -> String {
        if self.paused {
            "audio-volume-muted".into()
        } else {
            "audio-card".into()
        }
    }

    fn icon_pixmap(&self) -> Vec<Icon> {
        vec![fallback_icon()]
    }

    fn tool_tip(&self) -> ToolTip {
        let description = match &self.last_move {
            Some(last) => format!("{}\nLast: {}", self.status_line, last),
            None => self.status_line.clone(),
        };
        ToolTip {
            icon_name: self.icon_name(),
            icon_pixmap: Vec::new(),
            title: "ScreenFlow".into(),
            description,
        }
    }

    fn activate(&mut self, _x: i32, _y: i32) {
        launch_settings_ui();
    }

    fn menu(&self) -> Vec<MenuItem<Self>> {
        let mut items: Vec<MenuItem<Self>> = Vec::with_capacity(6);
        items.push(
            StandardItem {
                label: escape_menu_label(&self.status_line),
                enabled: false,
                ..Default::default()
            }
            .into(),
        );
        if let Some(last) = &self.last_move {
            items.push(
                StandardItem {
                    label: escape_menu_label(&format!("Last: {last}")),
                    enabled: false,
                    ..Default::default()
                }
                .into(),
            );
        }
        items.push(MenuItem::Separator);
        items.push(
            CheckmarkItem {
                label: "Use All Speakers".into(),
                checked: self.all_speakers,
                activate: Box::new(|this: &mut Self| {
                    let next = !this.all_speakers;
                    this.all_speakers = next;
                    let _ = this.tx.send(TrayAction::SetAllSpeakers(next));
                }),
                ..Default::default()
            }
            .into(),
        );
        items.push(
            CheckmarkItem {
                label: "Pause Routing".into(),
                checked: self.paused,
                activate: Box::new(|this: &mut Self| {
                    let next = !this.paused;
                    this.paused = next;
                    let _ = this.tx.send(TrayAction::SetPaused(next));
                }),
                ..Default::default()
            }
            .into(),
        );
        items.push(
            StandardItem {
                label: "Settings…".into(),
                icon_name: "configure".into(),
                activate: Box::new(|_| launch_settings_ui()),
                ..Default::default()
            }
            .into(),
        );
        items.push(MenuItem::Separator);
        items.push(
            StandardItem {
                label: "Quit".into(),
                icon_name: "application-exit".into(),
                activate: Box::new(|this: &mut Self| {
                    let _ = this.tx.send(TrayAction::Quit);
                }),
                ..Default::default()
            }
            .into(),
        );
        items
    }
}

pub type TrayHandle = ksni::Handle<ScreenFlowTray>;

pub async fn spawn(tx: UnboundedSender<TrayAction>) -> Option<TrayHandle> {
    let tray = ScreenFlowTray {
        paused: false,
        all_speakers: false,
        status_line: "ScreenFlow: Running".into(),
        last_move: None,
        tx,
    };
    match tray.spawn().await {
        Ok(h) => Some(h),
        Err(e) => {
            crate::log::warn(&format!(
                "system tray unavailable (continuing headless): {e}"
            ));
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn menu_escapes_underscores_and_builds_fallback_icon() {
        assert_eq!(
            escape_menu_label("alsa_output.hdmi_0"),
            "alsa__output.hdmi__0"
        );
        let icon = fallback_icon();
        assert_eq!(icon.data.len(), (icon.width * icon.height * 4) as usize);
    }
}
