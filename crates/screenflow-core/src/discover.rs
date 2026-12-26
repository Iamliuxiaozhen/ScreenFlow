//! Auto-discovery (`discover`) and diagnostics (`doctor`) pure logic.

use crate::config::{Config, DeviceMatch, DisplayCfg, OutputCfg};
use crate::ipc::DaemonState;
use crate::model::{Audio, CardPort, Display, Sink};
use crate::sinks::resolve_sink;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiscoveredDisplay {
    pub display: Display,
    pub unstable_key: bool,
    pub matched_sink: Option<Sink>,
    /// Physically connected card port when no active sink currently exposes this display.
    pub inactive_port: Option<CardPort>,
    pub suggested_output: OutputCfg,
    pub suggested_priority: i32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiscoveryResult {
    pub entries: Vec<DiscoveredDisplay>,
    pub config: Config,
}

fn is_internal_panel(connector: &str) -> bool {
    let c = connector.to_ascii_lowercase();
    c.starts_with("edp") || c.starts_with("lvds") || c.starts_with("dsi")
}

/// Matches KWin outputs against active sinks and sound-card ports to build a ready-to-use `Config`.
pub fn build_discovery(displays: &[Display], audio: &Audio) -> DiscoveryResult {
    let mut entries = Vec::with_capacity(displays.len());
    let mut cfgs = Vec::with_capacity(displays.len());

    for d in displays {
        let model = d.model.trim();
        let matched_sink = (!model.is_empty())
            .then(|| {
                let sel = DeviceMatch {
                    sink_name: None,
                    product_name: Some(model.to_string()),
                };
                resolve_sink(&sel, &audio.sinks).cloned()
            })
            .flatten();

        let inactive_port = if matched_sink.is_none() && !model.is_empty() {
            audio
                .ports
                .iter()
                .find(|p| {
                    p.product_name
                        .as_deref()
                        .is_some_and(|n| n.trim().eq_ignore_ascii_case(model))
                })
                .cloned()
        } else {
            None
        };

        let (suggested_output, suggested_priority) = if matched_sink.is_some() {
            (
                OutputCfg::Device(DeviceMatch {
                    sink_name: None,
                    product_name: Some(model.to_string()),
                }),
                10,
            )
        } else if is_internal_panel(&d.connector) {
            (OutputCfg::Default, 0)
        } else {
            (OutputCfg::Keep, 0)
        };

        let label = if !model.is_empty() && !model.eq_ignore_ascii_case(&d.connector) {
            Some(model.to_string())
        } else {
            Some(d.connector.clone())
        };

        cfgs.push(DisplayCfg {
            id: d.key.0.clone(),
            label,
            output: suggested_output.clone(),
            priority: suggested_priority,
        });
        entries.push(DiscoveredDisplay {
            display: d.clone(),
            unstable_key: d.has_unstable_key(),
            matched_sink,
            inactive_port,
            suggested_output,
            suggested_priority,
        });
    }

    let config = Config {
        displays: cfgs,
        ..Config::default()
    };
    DiscoveryResult { entries, config }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    Ok,
    Warn,
    Error,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DoctorFinding {
    pub severity: Severity,
    pub check: String,
    pub message: String,
    pub hint: Option<String>,
}

/// Evaluates the live daemon state and active configuration for actionable issues.
pub fn diagnose(state: &DaemonState, cfg: &Config) -> Vec<DoctorFinding> {
    let mut out = Vec::new();

    if state.kwin_script_loaded {
        out.push(DoctorFinding {
            severity: Severity::Ok,
            check: "kwin_script".into(),
            message: format!(
                "KWin script is loaded ({} display(s), {} tracked window(s))",
                state.displays.len(),
                state.windows.len()
            ),
            hint: None,
        });
    } else {
        out.push(DoctorFinding {
            severity: Severity::Error,
            check: "kwin_script".into(),
            message: "KWin script is not loaded".into(),
            hint: Some(
                "Ensure KDE Plasma / KWin Wayland is running and restart screenflowd.".into(),
            ),
        });
    }

    if state.displays.is_empty() {
        out.push(DoctorFinding {
            severity: Severity::Warn,
            check: "displays".into(),
            message: "No displays have been reported by KWin yet".into(),
            hint: Some(
                "Wait for the initial KWin Resync event or check KWin D-Bus connectivity.".into(),
            ),
        });
    }

    for d in &state.displays {
        if d.has_unstable_key() {
            out.push(DoctorFinding {
                severity: Severity::Warn,
                check: format!("display_key:{}", d.connector),
                message: format!(
                    "Display '{}' (key '{}') has empty or generic EDID serial ('{}')",
                    d.connector, d.key, d.serial
                ),
                hint: Some(
                    "Connector-based or generic keys may change if you swap video ports.".into(),
                ),
            });
        }
    }

    match &state.audio.default_sink {
        Some(def) => out.push(DoctorFinding {
            severity: Severity::Ok,
            check: "default_sink".into(),
            message: format!(
                "Default audio sink: {def} ({} active sink(s))",
                state.audio.sinks.len()
            ),
            hint: None,
        }),
        None => out.push(DoctorFinding {
            severity: Severity::Error,
            check: "default_sink".into(),
            message: "PipeWire/PulseAudio has no default sink".into(),
            hint: Some(
                "Check `pactl info` and ensure PipeWire / pipewire-pulse is running.".into(),
            ),
        }),
    }

    if cfg.displays.is_empty() {
        out.push(DoctorFinding {
            severity: Severity::Warn,
            check: "config_displays".into(),
            message: "No [[display]] rules are configured yet".into(),
            hint: Some(
                "Run `screenflow discover --write` or open `screenflow-ui` to configure displays."
                    .into(),
            ),
        });
    }

    for dc in &cfg.displays {
        let present = state.displays.iter().any(|d| d.key.0 == dc.id);
        if !present && !state.displays.is_empty() {
            out.push(DoctorFinding {
                severity: Severity::Warn,
                check: format!("display_present:{}", dc.id),
                message: format!("Configured display '{}' is not currently connected", dc.id),
                hint: None,
            });
        }

        if let OutputCfg::Device(m) = &dc.output {
            match resolve_sink(m, &state.audio.sinks) {
                Some(sink) => out.push(DoctorFinding {
                    severity: Severity::Ok,
                    check: format!("sink:{}", dc.id),
                    message: format!(
                        "Display '{}' resolves to active sink '{}'",
                        dc.id, sink.name
                    ),
                    hint: None,
                }),
                None => {
                    let wanted = m
                        .product_name
                        .as_deref()
                        .or(m.sink_name.as_deref())
                        .unwrap_or("unknown");
                    let port_hint = m.product_name.as_deref().and_then(|prod| {
                        state.audio.ports.iter().find(|p| {
                            p.product_name
                                .as_deref()
                                .is_some_and(|n| n.trim().eq_ignore_ascii_case(prod.trim()))
                        })
                    });
                    let hint = if let Some(p) = port_hint {
                        let prof = p
                            .profiles
                            .first()
                            .map(String::as_str)
                            .unwrap_or("<profile>");
                        Some(format!(
                            "Port '{}' ('{}') on card '{}' requires profile '{}' (active profile is '{}'). Run: pactl set-card-profile {} {}",
                            p.port_name, wanted, p.card_name, prof, p.active_profile, p.card_name, prof
                        ))
                    } else {
                        Some(format!(
                            "Check `pactl list sinks` / `pactl list cards` to make sure '{wanted}' is plugged in and its card profile is active."
                        ))
                    };
                    out.push(DoctorFinding {
                        severity: Severity::Error,
                        check: format!("sink:{}", dc.id),
                        message: format!(
                            "Configured audio device '{}' for display '{}' has no active sink",
                            wanted, dc.id
                        ),
                        hint,
                    });
                }
            }
        }
    }

    if state.paused {
        out.push(DoctorFinding {
            severity: Severity::Warn,
            check: "paused".into(),
            message: "Routing is currently paused".into(),
            hint: Some("Run `screenflow resume` or unpause from the system tray.".into()),
        });
    }

    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::DisplayKey;

    fn sample_displays() -> Vec<Display> {
        vec![
            Display {
                key: DisplayKey::new("CIT", "eDP-1", "", "eDP-1"),
                connector: "eDP-1".into(),
                model: "eDP-1".into(),
                manufacturer: "CIT".into(),
                serial: String::new(),
                ..Default::default()
            },
            Display {
                key: DisplayKey::new("Xiaomi Corporation", "Mi Monitor", "6732100024978", "DP-6"),
                connector: "DP-6".into(),
                model: "Mi Monitor".into(),
                manufacturer: "Xiaomi Corporation".into(),
                serial: "6732100024978".into(),
                ..Default::default()
            },
            Display {
                key: DisplayKey::new("HJW", "HDMI TO USB", "1", "HDMI-A-3"),
                connector: "HDMI-A-3".into(),
                model: "HDMI TO USB".into(),
                manufacturer: "HJW".into(),
                serial: "1".into(),
                ..Default::default()
            },
        ]
    }

    fn sample_audio(capture_profile_active: bool) -> Audio {
        let sinks = if capture_profile_active {
            vec![
                Sink {
                    name: "alsa_output.pci-0000_00_1f.3.analog-stereo".into(),
                    description: "Built-in".into(),
                    nick: "ALC285 Analog".into(),
                    product_name: None,
                },
                Sink {
                    name: "alsa_output.pci-0000_01_00.1.hdmi-stereo".into(),
                    description: "TU104".into(),
                    nick: "HDMI TO USB".into(),
                    product_name: Some("HDMI TO USB".into()),
                },
            ]
        } else {
            vec![
                Sink {
                    name: "alsa_output.pci-0000_00_1f.3.analog-stereo".into(),
                    description: "Built-in".into(),
                    nick: "ALC285 Analog".into(),
                    product_name: None,
                },
                Sink {
                    name: "alsa_output.pci-0000_01_00.1.hdmi-stereo-extra1".into(),
                    description: "TU104".into(),
                    nick: "Mi Monitor".into(),
                    product_name: Some("Mi Monitor".into()),
                },
            ]
        };
        let active = if capture_profile_active {
            "output:hdmi-stereo"
        } else {
            "output:hdmi-stereo-extra1"
        };
        Audio {
            streams: vec![],
            sinks,
            default_sink: Some("alsa_output.pci-0000_00_1f.3.analog-stereo".into()),
            ports: vec![
                CardPort {
                    card_name: "alsa_card.pci-0000_01_00.1".into(),
                    active_profile: active.into(),
                    port_name: "hdmi-output-0".into(),
                    product_name: Some("HDMI TO USB".into()),
                    profiles: vec!["output:hdmi-stereo".into()],
                },
                CardPort {
                    card_name: "alsa_card.pci-0000_01_00.1".into(),
                    active_profile: active.into(),
                    port_name: "hdmi-output-1".into(),
                    product_name: Some("Mi Monitor".into()),
                    profiles: vec!["output:hdmi-stereo-extra1".into()],
                },
            ],
        }
    }

    #[test]
    fn discovery_matches_three_monitor_rig() {
        let res = build_discovery(&sample_displays(), &sample_audio(true));
        res.config.validate().unwrap();
        assert_eq!(res.entries.len(), 3);

        // Laptop eDP-1 -> system default, unstable key (empty serial)
        assert_eq!(res.entries[0].suggested_output, OutputCfg::Default);
        assert!(res.entries[0].unstable_key);

        // Redmi DP-6 -> keep (inactive HDMI port detected!), stable serial
        assert_eq!(res.entries[1].suggested_output, OutputCfg::Keep);
        assert!(!res.entries[1].unstable_key);
        assert!(res.entries[1].inactive_port.is_some());

        // Capture card HDMI-A-3 -> device("HDMI TO USB"), priority 10, generic serial "1" flagged
        assert_eq!(
            res.entries[2].suggested_output,
            OutputCfg::Device(DeviceMatch {
                sink_name: None,
                product_name: Some("HDMI TO USB".into()),
            })
        );
        assert_eq!(res.entries[2].suggested_priority, 10);
        assert!(res.entries[2].unstable_key);
    }

    #[test]
    fn doctor_pinpoints_wrong_card_profile() {
        let displays = sample_displays();
        let cfg = build_discovery(&displays, &sample_audio(true)).config;
        // Now simulate the card having switched to hdmi-stereo-extra1 so HDMI TO USB sink vanished!
        let state = DaemonState {
            paused: false,
            all_speakers: false,
            all_speakers_ready: false,
            kwin_script_loaded: true,
            config_path: "/tmp/config.toml".into(),
            displays,
            windows: vec![],
            audio: sample_audio(false),
            reports: vec![],
            last_move: None,
        };
        let findings = diagnose(&state, &cfg);
        let err = findings
            .iter()
            .find(|f| f.severity == Severity::Error && f.check == "sink:HJW|HDMI TO USB|1")
            .expect("doctor must report missing capture-card sink");
        let hint = err.hint.as_deref().unwrap();
        assert!(hint.contains("output:hdmi-stereo"), "hint was: {hint}");
        assert!(
            hint.contains("pactl set-card-profile alsa_card.pci-0000_01_00.1 output:hdmi-stereo")
        );
    }
}
