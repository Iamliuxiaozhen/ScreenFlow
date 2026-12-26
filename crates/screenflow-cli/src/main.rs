//! `screenflow` CLI: `status`, `discover`, `doctor`, `pause`, `resume`.

use anyhow::{bail, Context, Result};
use screenflow_core::{
    diagnose, Config, DaemonState, DiscoveryResult, DoctorFinding, OutputCfg, RouteState, Severity,
    DBUS_INTERFACE, DBUS_PATH, DBUS_SERVICE,
};
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, PartialEq, Eq)]
enum Cmd {
    Status {
        json: bool,
    },
    Discover {
        write: bool,
        force: bool,
        config: Option<PathBuf>,
    },
    Doctor {
        json: bool,
        config: Option<PathBuf>,
    },
    Pause,
    Resume,
    AllSpeakers {
        action: AllSpeakersAction,
    },
    Help,
    Version,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AllSpeakersAction {
    On,
    Off,
    Toggle,
}

const USAGE: &str = "\
Usage: screenflow <COMMAND> [OPTIONS]

Commands:
  status [--json]                          Show displays, streams, and active routing state
  discover [--write] [--force] [--config P] Auto-match KWin displays to audio sinks
  doctor [--json] [--config P]             Diagnose daemon, KWin script, and sink/profile health
  pause                                    Temporarily pause automatic audio routing
  resume                                   Resume automatic audio routing
  all-speakers [on|off|toggle]             Enable, disable, or toggle simultaneous output to all speakers

Options:
  -h, --help                               Print help
  -V, --version                            Print version";

fn parse_cli<I: IntoIterator<Item = String>>(args: I) -> Result<Cmd> {
    let mut it = args.into_iter();
    let Some(sub) = it.next() else {
        return Ok(Cmd::Status { json: false });
    };
    match sub.as_str() {
        "-h" | "--help" | "help" => Ok(Cmd::Help),
        "-V" | "--version" | "version" => Ok(Cmd::Version),
        "status" => {
            let mut json = false;
            for a in it {
                match a.as_str() {
                    "--json" => json = true,
                    "-h" | "--help" => return Ok(Cmd::Help),
                    other => bail!("unknown option for status: '{other}'"),
                }
            }
            Ok(Cmd::Status { json })
        }
        "discover" => {
            let mut write = false;
            let mut force = false;
            let mut config = None;
            while let Some(a) = it.next() {
                match a.as_str() {
                    "--write" => write = true,
                    "--force" => force = true,
                    "--config" => {
                        let p = it.next().context("--config requires a path")?;
                        config = Some(PathBuf::from(p));
                    }
                    "-h" | "--help" => return Ok(Cmd::Help),
                    other => bail!("unknown option for discover: '{other}'"),
                }
            }
            Ok(Cmd::Discover {
                write,
                force,
                config,
            })
        }
        "doctor" => {
            let mut json = false;
            let mut config = None;
            while let Some(a) = it.next() {
                match a.as_str() {
                    "--json" => json = true,
                    "--config" => {
                        let p = it.next().context("--config requires a path")?;
                        config = Some(PathBuf::from(p));
                    }
                    "-h" | "--help" => return Ok(Cmd::Help),
                    other => bail!("unknown option for doctor: '{other}'"),
                }
            }
            Ok(Cmd::Doctor { json, config })
        }
        "pause" => Ok(Cmd::Pause),
        "resume" => Ok(Cmd::Resume),
        "all-speakers" => {
            let action = match it.next().as_deref() {
                None | Some("toggle") => AllSpeakersAction::Toggle,
                Some("on") | Some("enable") | Some("true") => AllSpeakersAction::On,
                Some("off") | Some("disable") | Some("false") => AllSpeakersAction::Off,
                Some("-h") | Some("--help") => return Ok(Cmd::Help),
                Some(other) => bail!(
                    "unknown argument for all-speakers: '{other}' (expected on, off, or toggle)"
                ),
            };
            Ok(Cmd::AllSpeakers { action })
        }
        other => bail!("unknown command '{other}'\n\n{USAGE}"),
    }
}

async fn connect() -> Result<zbus::Connection> {
    zbus::Connection::session()
        .await
        .context("cannot connect to session D-Bus")
}

async fn call_str(conn: &zbus::Connection, method: &str) -> Result<String> {
    let reply = conn
        .call_method(Some(DBUS_SERVICE), DBUS_PATH, Some(DBUS_INTERFACE), method, &())
        .await
        .with_context(|| {
            format!(
                "cannot reach {DBUS_SERVICE} on session D-Bus (is `screenflowd` running? Try `systemctl --user start screenflow.service`)"
            )
        })?;
    reply
        .body()
        .deserialize()
        .with_context(|| format!("decode {method} reply"))
}

fn format_output_cfg(o: &OutputCfg) -> String {
    match o {
        OutputCfg::Keep => "keep (do not change)".into(),
        OutputCfg::Default => "system default".into(),
        OutputCfg::All => "all speakers (combined)".into(),
        OutputCfg::Device(m) => {
            if let Some(p) = &m.product_name {
                format!("device (product_name = \"{p}\")")
            } else if let Some(s) = &m.sink_name {
                format!("device (sink_name = \"{s}\")")
            } else {
                "device (<unset>)".into()
            }
        }
    }
}

fn format_route_state(s: &RouteState) -> String {
    match s {
        RouteState::NoWindow => "no matching window".into(),
        RouteState::Disabled => "disabled by app rule".into(),
        RouteState::Keep => "keep (ignored display)".into(),
        RouteState::InSync => "in sync".into(),
        RouteState::Moved => "moved".into(),
        RouteState::NoSink(d) => format!("missing sink ({d})"),
        RouteState::Grace => "manual override grace period".into(),
        RouteState::Throttled => "throttled (min move interval)".into(),
        RouteState::InFlight => "move in flight".into(),
        RouteState::Paused => "paused".into(),
        RouteState::AllSpeakers => "all speakers (combined)".into(),
    }
}

fn render_status(state: &DaemonState, cfg: &Config) -> String {
    let mut out = String::new();
    let mode = if state.paused {
        "PAUSED"
    } else if state.all_speakers {
        "ALL SPEAKERS"
    } else {
        "RUNNING"
    };
    let kwin = if state.kwin_script_loaded {
        "loaded"
    } else {
        "NOT loaded"
    };
    let all_spk = if state.all_speakers {
        if state.all_speakers_ready {
            "ON (combined sink active)"
        } else {
            "ON (combined sink unavailable)"
        }
    } else if cfg.uses_all_speakers_output() {
        if state.all_speakers_ready {
            "PER-DISPLAY (combined sink active)"
        } else {
            "PER-DISPLAY (combined sink unavailable)"
        }
    } else {
        "OFF"
    };
    out.push_str(&format!(
        "Daemon:       {mode} (KWin script: {kwin})\n\
         All speakers: {all_spk}\n\
         Config:       {}\n\
         Arbitration:  {:?} (focus hysteresis: {} ms, settle: {} ms, grace: {} ms)\n\
         Default:      {}\n",
        state.config_path,
        cfg.general.arbitration,
        cfg.general.focus_hysteresis_ms,
        cfg.general.settle_ms,
        cfg.general.manual_grace_ms,
        state.audio.default_sink.as_deref().unwrap_or("<none>"),
    ));
    if let Some(m) = &state.last_move {
        out.push_str(&format!(
            "Last move:   {} (stream #{})\n",
            m.summary, m.stream
        ));
    }

    out.push_str("\nDisplays:\n");
    if state.displays.is_empty() {
        out.push_str("  (no displays reported by KWin)\n");
    }
    for d in &state.displays {
        let output = cfg.output_for(&d.key);
        let prio = cfg.priority_of(&d.key);
        let warn = if d.has_unstable_key() {
            " [unstable EDID serial]"
        } else {
            ""
        };
        let geo = if d.width > 0 && d.height > 0 {
            format!(" {}x{}+{},{}", d.width, d.height, d.x, d.y)
        } else {
            String::new()
        };
        out.push_str(&format!(
            "  - {} ({}){} key=\"{}\"{}\n      output: {} (priority {})\n",
            d.connector,
            if d.model.is_empty() { "?" } else { &d.model },
            geo,
            d.key,
            warn,
            format_output_cfg(&output),
            prio
        ));
    }

    out.push_str("\nAudio Streams:\n");
    if state.reports.is_empty() {
        out.push_str("  (no active playback streams)\n");
    }
    for r in &state.reports {
        let disp = r.display.as_ref().map(|d| d.as_str()).unwrap_or("-");
        let wanted = r.wanted_sink.as_deref().unwrap_or("-");
        out.push_str(&format!(
            "  - #{} {} (pid {:?} -> window pid {:?})\n      display: {} | actual: {} | wanted: {} | {}\n",
            r.stream,
            r.app,
            r.pid,
            r.group_pid,
            disp,
            r.actual_sink,
            wanted,
            format_route_state(&r.state)
        ));
    }
    out
}

fn render_discovery(res: &DiscoveryResult) -> String {
    let mut out = String::from("# Discovered Displays:\n");
    if res.entries.is_empty() {
        out.push_str("#   (no displays reported by KWin)\n");
    }
    for e in &res.entries {
        let stability = if e.unstable_key {
            " [note: generic/empty EDID serial]"
        } else {
            ""
        };
        let detail = if let Some(s) = &e.matched_sink {
            format!("matched active sink '{}'", s.name)
        } else if let Some(p) = &e.inactive_port {
            let prof = p.profiles.first().map(String::as_str).unwrap_or("?");
            format!(
                "inactive port '{}' on '{}' (needs profile '{}', active '{}')",
                p.port_name, p.card_name, prof, p.active_profile
            )
        } else {
            "no dedicated HDMI audio sink".into()
        };
        out.push_str(&format!(
            "#   {} ({}) -> {}{}\n",
            e.display.connector, e.display.key, detail, stability
        ));
    }
    out.push('\n');
    out.push_str(&res.config.to_toml());
    out
}

fn inspect_disk_config(path: &Path) -> Option<DoctorFinding> {
    match std::fs::read_to_string(path) {
        Ok(text) => match Config::parse(&text) {
            Ok(_) => Some(DoctorFinding {
                severity: Severity::Ok,
                check: "config_file".into(),
                message: format!("Configuration file {} is valid", path.display()),
                hint: None,
            }),
            Err(e) => Some(DoctorFinding {
                severity: Severity::Error,
                check: "config_file".into(),
                message: format!("Configuration file {} is invalid: {e}", path.display()),
                hint: Some("Fix the syntax error or regenerate with `screenflow discover --write --force`.".into()),
            }),
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Some(DoctorFinding {
            severity: Severity::Warn,
            check: "config_file".into(),
            message: format!("Configuration file {} does not exist yet", path.display()),
            hint: Some("Run `screenflow discover --write` to create an initial configuration.".into()),
        }),
        Err(e) => Some(DoctorFinding {
            severity: Severity::Error,
            check: "config_file".into(),
            message: format!("Cannot read {}: {e}", path.display()),
            hint: None,
        }),
    }
}

fn print_findings(findings: &[DoctorFinding]) {
    for f in findings {
        let tag = match f.severity {
            Severity::Ok => "[OK]  ",
            Severity::Warn => "[WARN]",
            Severity::Error => "[ERR] ",
        };
        println!("{tag} {}: {}", f.check, f.message);
        if let Some(h) = &f.hint {
            println!("       hint: {h}");
        }
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    let cmd = parse_cli(std::env::args().skip(1))?;
    match cmd {
        Cmd::Help => {
            println!("{USAGE}");
            Ok(())
        }
        Cmd::Version => {
            println!("screenflow {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        Cmd::Status { json } => {
            let conn = connect().await?;
            let state_raw = call_str(&conn, "GetState").await?;
            if json {
                println!("{state_raw}");
                return Ok(());
            }
            let state: DaemonState =
                serde_json::from_str(&state_raw).context("parse DaemonState")?;
            let cfg_raw = call_str(&conn, "GetConfig").await?;
            let cfg = Config::parse(&cfg_raw).unwrap_or_default();
            print!("{}", render_status(&state, &cfg));
            Ok(())
        }
        Cmd::Discover {
            write,
            force,
            config,
        } => {
            let conn = connect().await?;
            let raw = call_str(&conn, "Discover").await?;
            let res: DiscoveryResult =
                serde_json::from_str(&raw).context("parse DiscoveryResult")?;
            let rendered = render_discovery(&res);
            if !write {
                print!("{rendered}");
                return Ok(());
            }
            let target = config.unwrap_or_else(Config::default_path);
            if target.exists() && !force {
                bail!(
                    "{} already exists (pass --force to overwrite)",
                    target.display()
                );
            }
            let toml_text = res.config.to_toml();
            if target == Config::default_path() {
                conn.call_method(
                    Some(DBUS_SERVICE),
                    DBUS_PATH,
                    Some(DBUS_INTERFACE),
                    "SetConfig",
                    &(toml_text.as_str(),),
                )
                .await
                .context("apply discovered config via SetConfig")?;
            } else {
                if let Some(parent) = target.parent().filter(|p| !p.as_os_str().is_empty()) {
                    std::fs::create_dir_all(parent)?;
                }
                std::fs::write(&target, &toml_text)?;
            }
            println!("Wrote discovered configuration to {}", target.display());
            Ok(())
        }
        Cmd::Doctor { json, config } => {
            let mut findings = Vec::new();
            let cfg_path = config.unwrap_or_else(Config::default_path);
            if let Some(f) = inspect_disk_config(&cfg_path) {
                findings.push(f);
            }

            match connect().await {
                Ok(conn) => match (
                    call_str(&conn, "GetState").await,
                    call_str(&conn, "GetConfig").await,
                ) {
                    (Ok(s_raw), Ok(c_raw)) => {
                        findings.push(DoctorFinding {
                            severity: Severity::Ok,
                            check: "daemon".into(),
                            message: format!("Connected to {DBUS_SERVICE} on session D-Bus"),
                            hint: None,
                        });
                        let state: DaemonState =
                            serde_json::from_str(&s_raw).context("parse DaemonState")?;
                        let active_cfg = Config::parse(&c_raw).unwrap_or_default();
                        findings.extend(diagnose(&state, &active_cfg));
                    }
                    (Err(e), _) | (_, Err(e)) => {
                        findings.push(DoctorFinding {
                            severity: Severity::Error,
                            check: "daemon".into(),
                            message: format!("screenflowd is not responding on D-Bus: {e}"),
                            hint: Some("Start it with `systemctl --user enable --now screenflow.service` or run `screenflowd`.".into()),
                        });
                    }
                },
                Err(e) => findings.push(DoctorFinding {
                    severity: Severity::Error,
                    check: "dbus".into(),
                    message: format!("Cannot connect to session D-Bus: {e}"),
                    hint: Some("Run screenflow inside a graphical desktop session.".into()),
                }),
            }

            if json {
                println!("{}", serde_json::to_string_pretty(&findings)?);
            } else {
                print_findings(&findings);
            }
            if findings.iter().any(|f| f.severity == Severity::Error) {
                std::process::exit(1);
            }
            Ok(())
        }
        Cmd::Pause | Cmd::Resume => {
            let paused = matches!(cmd, Cmd::Pause);
            let conn = connect().await?;
            conn.call_method(
                Some(DBUS_SERVICE),
                DBUS_PATH,
                Some(DBUS_INTERFACE),
                "SetPaused",
                &(paused,),
            )
            .await
            .context("call SetPaused")?;
            println!(
                "{}",
                if paused {
                    "Routing paused."
                } else {
                    "Routing resumed."
                }
            );
            Ok(())
        }
        Cmd::AllSpeakers { action } => {
            let conn = connect().await?;
            let enabled = match action {
                AllSpeakersAction::On => true,
                AllSpeakersAction::Off => false,
                AllSpeakersAction::Toggle => {
                    let state_raw = call_str(&conn, "GetState").await?;
                    let state: DaemonState =
                        serde_json::from_str(&state_raw).context("parse DaemonState")?;
                    !state.all_speakers
                }
            };
            conn.call_method(
                Some(DBUS_SERVICE),
                DBUS_PATH,
                Some(DBUS_INTERFACE),
                "SetAllSpeakers",
                &(enabled,),
            )
            .await
            .context("call SetAllSpeakers")?;
            println!(
                "{}",
                if enabled {
                    "All-speakers mode enabled."
                } else {
                    "All-speakers mode disabled."
                }
            );
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use screenflow_core::{build_discovery, Audio, CardPort, Display, DisplayKey, Sink};

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| (*x).to_string()).collect()
    }

    #[test]
    fn cli_argument_parsing() {
        assert_eq!(parse_cli(s(&[])).unwrap(), Cmd::Status { json: false });
        assert_eq!(
            parse_cli(s(&["status", "--json"])).unwrap(),
            Cmd::Status { json: true }
        );
        assert_eq!(
            parse_cli(s(&[
                "discover",
                "--write",
                "--force",
                "--config",
                "/tmp/a.toml"
            ]))
            .unwrap(),
            Cmd::Discover {
                write: true,
                force: true,
                config: Some(PathBuf::from("/tmp/a.toml"))
            }
        );
        assert_eq!(
            parse_cli(s(&["doctor", "--json"])).unwrap(),
            Cmd::Doctor {
                json: true,
                config: None
            }
        );
        assert_eq!(parse_cli(s(&["pause"])).unwrap(), Cmd::Pause);
        assert_eq!(parse_cli(s(&["resume"])).unwrap(), Cmd::Resume);
        assert_eq!(
            parse_cli(s(&["all-speakers"])).unwrap(),
            Cmd::AllSpeakers {
                action: AllSpeakersAction::Toggle
            }
        );
        assert_eq!(
            parse_cli(s(&["all-speakers", "on"])).unwrap(),
            Cmd::AllSpeakers {
                action: AllSpeakersAction::On
            }
        );
        assert_eq!(
            parse_cli(s(&["all-speakers", "off"])).unwrap(),
            Cmd::AllSpeakers {
                action: AllSpeakersAction::Off
            }
        );
        assert!(parse_cli(s(&["all-speakers", "bogus"])).is_err());
        assert_eq!(parse_cli(s(&["--help"])).unwrap(), Cmd::Help);
        assert_eq!(parse_cli(s(&["-V"])).unwrap(), Cmd::Version);
        assert!(parse_cli(s(&["bogus"])).is_err());
        assert!(parse_cli(s(&["discover", "--config"])).is_err());
    }

    #[test]
    fn renders_status_and_discovery_cleanly() {
        let disp = Display {
            key: DisplayKey::new("HJW", "HDMI TO USB", "1", "HDMI-A-3"),
            connector: "HDMI-A-3".into(),
            model: "HDMI TO USB".into(),
            manufacturer: "HJW".into(),
            serial: "1".into(),
            width: 1920,
            height: 1080,
            x: 3539,
            y: 551,
        };
        let audio = Audio {
            streams: vec![],
            sinks: vec![Sink {
                name: "alsa_output.pci-0000_01_00.1.hdmi-stereo".into(),
                description: "TU104".into(),
                nick: "HDMI TO USB".into(),
                product_name: Some("HDMI TO USB".into()),
            }],
            default_sink: Some("alsa_output.pci-0000_00_1f.3.analog-stereo".into()),
            ports: vec![CardPort {
                card_name: "alsa_card.pci-0000_01_00.1".into(),
                active_profile: "output:hdmi-stereo".into(),
                port_name: "hdmi-output-0".into(),
                product_name: Some("HDMI TO USB".into()),
                profiles: vec!["output:hdmi-stereo".into()],
            }],
        };
        let disc = build_discovery(std::slice::from_ref(&disp), &audio);
        let text = render_discovery(&disc);
        assert!(text.contains("HDMI TO USB"));
        assert!(text.contains("[[display]]"));

        let state = DaemonState {
            paused: false,
            all_speakers: false,
            all_speakers_ready: false,
            kwin_script_loaded: true,
            config_path: "/home/user/.config/screenflow/config.toml".into(),
            displays: vec![disp],
            windows: vec![],
            audio,
            reports: vec![],
            last_move: None,
        };
        let status = render_status(&state, &disc.config);
        assert!(status.contains("RUNNING"));
        assert!(status.contains("HDMI-A-3"));
    }
}
