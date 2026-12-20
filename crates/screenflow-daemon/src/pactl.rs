//! Audio backend built on the `pactl` command line tool (PipeWire's PulseAudio layer).

use anyhow::{bail, Context, Result};
use screenflow_core::{Audio, CardPort, Sink, Stream};
use serde_json::Value;
use std::collections::HashMap;
use std::process::Stdio;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;
use tokio::sync::mpsc::UnboundedSender;

/// Builds a snapshot from the JSON that `pactl -f json list ...` prints.
pub fn parse_snapshot(
    sink_inputs: &str,
    sinks: &str,
    cards: &str,
    default_sink: &str,
) -> Result<Audio> {
    let sink_inputs: Vec<Value> = serde_json::from_str(sink_inputs).context("sink-inputs json")?;
    let sinks_json: Vec<Value> = serde_json::from_str(sinks).context("sinks json")?;
    let cards: Vec<Value> = serde_json::from_str(cards).context("cards json")?;

    // card index -> port name -> monitor product name (e.g. "HDMI TO USB")
    let mut ports: HashMap<u64, HashMap<String, String>> = HashMap::new();
    let mut card_ports: Vec<CardPort> = Vec::new();
    for c in &cards {
        let Some(idx) = c["index"].as_u64() else {
            continue;
        };
        let card_name = c["name"].as_str().unwrap_or_default().to_string();
        let active_profile = c["active_profile"].as_str().unwrap_or_default().to_string();
        let mut m = HashMap::new();
        if let Some(obj) = c["ports"].as_object() {
            for (name, p) in obj {
                let prod = p["properties"]["device.product.name"]
                    .as_str()
                    .map(str::to_string);
                if let Some(ref pr) = prod {
                    m.insert(name.clone(), pr.clone());
                }
                if p["availability"].as_str() != Some("not available") {
                    let profiles = p["profiles"]
                        .as_array()
                        .map(|arr| {
                            arr.iter()
                                .filter_map(|v| v.as_str().map(str::to_string))
                                .collect()
                        })
                        .unwrap_or_default();
                    card_ports.push(CardPort {
                        card_name: card_name.clone(),
                        active_profile: active_profile.clone(),
                        port_name: name.clone(),
                        product_name: prod,
                        profiles,
                    });
                }
            }
        }
        ports.insert(idx, m);
    }

    let mut names: HashMap<u64, String> = HashMap::new();
    let mut sinks = Vec::new();
    for s in &sinks_json {
        let (Some(idx), Some(name)) = (s["index"].as_u64(), s["name"].as_str()) else {
            continue;
        };
        let props = &s["properties"];
        let card = props["device.id"]
            .as_str()
            .and_then(|v| v.parse::<u64>().ok());
        let product_name = card
            .zip(s["active_port"].as_str())
            .and_then(|(c, p)| ports.get(&c).and_then(|m| m.get(p)).cloned());
        names.insert(idx, name.to_string());
        sinks.push(Sink {
            name: name.to_string(),
            description: props["node.description"]
                .as_str()
                .unwrap_or_default()
                .to_string(),
            nick: props["node.nick"].as_str().unwrap_or_default().to_string(),
            product_name,
        });
    }

    let mut streams = Vec::new();
    for s in &sink_inputs {
        let Some(id) = s["index"].as_u64() else {
            continue;
        };
        let Some(sink) = s["sink"].as_u64().and_then(|i| names.get(&i)) else {
            continue;
        };
        let p = &s["properties"];
        streams.push(Stream {
            id: id as u32,
            pid: p["application.process.id"]
                .as_str()
                .and_then(|v| v.parse().ok()),
            app_name: p["application.name"]
                .as_str()
                .unwrap_or_default()
                .to_string(),
            binary: p["application.process.binary"]
                .as_str()
                .unwrap_or_default()
                .to_string(),
            sink: sink.clone(),
        });
    }

    let default_sink = default_sink.trim();
    Ok(Audio {
        streams,
        sinks,
        default_sink: (!default_sink.is_empty()).then(|| default_sink.to_string()),
        ports: card_ports,
    })
}

/// Is this `pactl subscribe` line worth refreshing the snapshot for?
pub fn is_relevant_event(line: &str) -> bool {
    line.contains("on sink-input")
        || line.contains("on sink #")
        || line.contains("on card")
        || line.contains("on server")
}

async fn run(args: &[&str]) -> Result<String> {
    let fut = Command::new("pactl")
        .args(args)
        .env("LC_ALL", "C.UTF-8")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .output();
    let out = tokio::time::timeout(Duration::from_secs(5), fut)
        .await
        .context("pactl timed out")?
        .context("cannot run pactl")?;
    if !out.status.success() {
        bail!("pactl {} failed: {}", args.join(" "), out.status);
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

pub async fn snapshot() -> Result<Audio> {
    let (inputs, sinks, cards, default) = tokio::try_join!(
        run(&["-f", "json", "list", "sink-inputs"]),
        run(&["-f", "json", "list", "sinks"]),
        run(&["-f", "json", "list", "cards"]),
        run(&["get-default-sink"]),
    )?;
    parse_snapshot(&inputs, &sinks, &cards, &default)
}

pub async fn move_stream(stream: u32, sink: &str) -> Result<()> {
    run(&["move-sink-input", &stream.to_string(), sink])
        .await
        .map(|_| ())
}

/// Runs `pactl subscribe` forever and calls `notify` for every relevant event.
/// Restarts with a back-off if the process dies (for example when PipeWire restarts).
pub async fn watch(notify: UnboundedSender<()>) {
    let mut backoff = Duration::from_millis(500);
    loop {
        let child = Command::new("pactl")
            .arg("subscribe")
            .env("LC_ALL", "C.UTF-8")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn();
        match child {
            Ok(mut child) => {
                if let Some(out) = child.stdout.take() {
                    let mut lines = BufReader::new(out).lines();
                    backoff = Duration::from_millis(500);
                    while let Ok(Some(line)) = lines.next_line().await {
                        if is_relevant_event(&line) && notify.send(()).is_err() {
                            return;
                        }
                    }
                }
                let _ = child.wait().await;
            }
            Err(e) => crate::log::warn(&format!("cannot start pactl subscribe: {e}")),
        }
        if notify.send(()).is_err() {
            return;
        }
        tokio::time::sleep(backoff).await;
        backoff = (backoff * 2).min(Duration::from_secs(10));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SINK_INPUTS: &str = include_str!("../tests/fixtures/sink-inputs.json");
    const SINKS: &str = include_str!("../tests/fixtures/sinks.json");
    const CARDS: &str = include_str!("../tests/fixtures/cards.json");

    #[test]
    fn parses_real_pactl_output() {
        let a = parse_snapshot(
            SINK_INPUTS,
            SINKS,
            CARDS,
            "alsa_output.pci-0000_00_1f.3.analog-stereo\n",
        )
        .unwrap();
        assert_eq!(
            a.default_sink.as_deref(),
            Some("alsa_output.pci-0000_00_1f.3.analog-stereo")
        );
        assert_eq!(a.sinks.len(), 2);

        let hdmi = a
            .sinks
            .iter()
            .find(|s| s.name.ends_with("hdmi-stereo"))
            .unwrap();
        assert_eq!(hdmi.nick, "HDMI TO USB");
        assert_eq!(
            hdmi.product_name.as_deref(),
            Some("HDMI TO USB"),
            "taken from the card port"
        );

        let analog = a
            .sinks
            .iter()
            .find(|s| s.name.ends_with("analog-stereo"))
            .unwrap();
        assert_eq!(analog.product_name, None);
        assert_eq!(analog.nick, "ALC285 Analog");

        assert_eq!(a.streams.len(), 1);
        let s = &a.streams[0];
        assert_eq!(s.app_name, "fixture-player");
        assert_eq!(s.binary, "ffmpeg");
        assert_eq!(s.pid, Some(930521));
        assert_eq!(s.sink, "alsa_output.pci-0000_00_1f.3.analog-stereo");
    }

    #[test]
    fn empty_and_broken_input() {
        let a = parse_snapshot("[]", SINKS, CARDS, "").unwrap();
        assert!(a.streams.is_empty());
        assert_eq!(a.default_sink, None);
        assert!(parse_snapshot("nope", SINKS, CARDS, "").is_err());
    }

    #[test]
    fn stream_on_unknown_sink_is_skipped() {
        let inputs = r#"[{"index": 5, "sink": 999999, "properties": {}}]"#;
        let a = parse_snapshot(inputs, SINKS, CARDS, "x").unwrap();
        assert!(a.streams.is_empty());
    }

    #[test]
    fn missing_pid_is_none() {
        let inputs = r#"[{"index": 5, "sink": 61, "properties": {"application.name": "x"}}]"#;
        let a = parse_snapshot(inputs, SINKS, CARDS, "x").unwrap();
        assert_eq!(a.streams[0].pid, None);
    }

    #[test]
    fn relevant_events() {
        assert!(is_relevant_event("Event 'new' on sink-input #2873"));
        assert!(is_relevant_event("Event 'remove' on sink-input #2873"));
        assert!(is_relevant_event("Event 'change' on sink #61"));
        assert!(is_relevant_event("Event 'change' on card #48"));
        assert!(is_relevant_event("Event 'change' on server #1"));
        assert!(!is_relevant_event("Event 'change' on source #3"));
        assert!(!is_relevant_event("Event 'new' on client #97"));
    }
}
