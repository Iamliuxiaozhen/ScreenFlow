//! Audio backend built on the `pactl` command line tool (PipeWire's PulseAudio layer).

use anyhow::{bail, Context, Result};
use screenflow_core::{
    select_combine_slaves, AllSpeakersCfg, Audio, CardPort, Sink, Stream, ALL_SPEAKERS_SINK,
};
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

pub async fn set_default_sink(sink: &str) -> Result<()> {
    run(&["set-default-sink", sink]).await.map(|_| ())
}

pub async fn load_combine_sink(
    sink_name: &str,
    description: &str,
    slaves: &[String],
) -> Result<u32> {
    let sink_arg = format!("sink_name={sink_name}");
    let slaves_arg = format!("slaves={}", slaves.join(","));
    let props_arg = format!("sink_properties=device.description=\"{description}\"");
    let out = run(&[
        "load-module",
        "module-combine-sink",
        &sink_arg,
        &slaves_arg,
        &props_arg,
    ])
    .await?;
    out.trim()
        .parse::<u32>()
        .with_context(|| format!("parse module id from pactl output: {:?}", out.trim()))
}

pub async fn unload_module(module_id: u32) -> Result<()> {
    run(&["unload-module", &module_id.to_string()])
        .await
        .map(|_| ())
}

pub fn parse_combine_modules(modules_json: &str, sink_name: &str) -> Result<Vec<u32>> {
    let modules: Vec<Value> = serde_json::from_str(modules_json).context("modules json")?;
    let needle = format!("sink_name={sink_name}");
    let mut ids = Vec::new();
    for m in modules {
        if m["name"].as_str() != Some("module-combine-sink") {
            continue;
        }
        let arg = m["argument"].as_str().unwrap_or_default();
        if arg.contains(&needle) {
            if let Some(id) = m["index"].as_u64() {
                ids.push(id as u32);
            }
        }
    }
    Ok(ids)
}

pub async fn find_combine_modules(sink_name: &str) -> Result<Vec<u32>> {
    let out = run(&["-f", "json", "list", "modules"]).await?;
    parse_combine_modules(&out, sink_name)
}

/// Manages the lifecycle of ScreenFlow's `module-combine-sink` ("all speakers") virtual sink
/// and temporary default-sink switching when global all-speakers mode is enabled.
#[derive(Debug, Default)]
pub struct CombineManager {
    module_id: Option<u32>,
    active_slaves: Vec<String>,
    saved_default_sink: Option<String>,
}

impl CombineManager {
    pub fn is_ready(&self, audio: &Audio) -> bool {
        self.module_id.is_some() || audio.sinks.iter().any(|s| s.name == ALL_SPEAKERS_SINK)
    }

    /// Reconciles the live PulseAudio/PipeWire server state with whether the combined sink
    /// is needed (`needed`) and whether global all-speakers mode is active (`global_mode`).
    /// Returns `true` if any server-side mutation occurred and a fresh snapshot should be taken.
    pub async fn reconcile(
        &mut self,
        needed: bool,
        global_mode: bool,
        audio: &Audio,
        cfg: &AllSpeakersCfg,
    ) -> bool {
        let mut changed = false;

        if !needed {
            changed |= self.restore_default_sink(audio).await;
            changed |= self.unload_all(audio).await;
            return changed;
        }

        let slaves = select_combine_slaves(&audio.sinks, cfg);
        if slaves.is_empty() {
            if self.module_id.is_some() || audio.sinks.iter().any(|s| s.name == ALL_SPEAKERS_SINK) {
                changed |= self.restore_default_sink(audio).await;
                changed |= self.unload_all(audio).await;
            }
            return changed;
        }

        let sink_present = audio.sinks.iter().any(|s| s.name == ALL_SPEAKERS_SINK);
        if !sink_present || self.module_id.is_none() || self.active_slaves != slaves {
            // Preserve the original physical default sink before replacing the combined module.
            if global_mode && self.saved_default_sink.is_none() {
                if let Some(ref def) = audio.default_sink {
                    if def != ALL_SPEAKERS_SINK {
                        self.saved_default_sink = Some(def.clone());
                    }
                }
            }
            changed |= self.unload_all(audio).await;
            match load_combine_sink(ALL_SPEAKERS_SINK, "ScreenFlow All Speakers", &slaves).await {
                Ok(id) => {
                    crate::log::info(&format!(
                        "loaded {ALL_SPEAKERS_SINK} (module #{id}) with {} speaker(s)",
                        slaves.len()
                    ));
                    self.module_id = Some(id);
                    self.active_slaves = slaves;
                    changed = true;
                }
                Err(e) => {
                    crate::log::warn(&format!("failed to load {ALL_SPEAKERS_SINK}: {e}"));
                    return changed;
                }
            }
        }

        if global_mode {
            if self.saved_default_sink.is_none() {
                if let Some(ref def) = audio.default_sink {
                    if def != ALL_SPEAKERS_SINK {
                        self.saved_default_sink = Some(def.clone());
                    }
                }
            }
            if audio.default_sink.as_deref() != Some(ALL_SPEAKERS_SINK) {
                match set_default_sink(ALL_SPEAKERS_SINK).await {
                    Ok(()) => changed = true,
                    Err(e) => crate::log::warn(&format!(
                        "failed to set default sink to {ALL_SPEAKERS_SINK}: {e}"
                    )),
                }
            }
        } else {
            changed |= self.restore_default_sink(audio).await;
        }

        changed
    }

    pub async fn shutdown(&mut self, audio: &Audio) {
        let _ = self
            .reconcile(false, false, audio, &AllSpeakersCfg::default())
            .await;
    }

    async fn restore_default_sink(&mut self, audio: &Audio) -> bool {
        let Some(prev) = self.saved_default_sink.take() else {
            return false;
        };
        if audio.default_sink.as_deref() == Some(prev.as_str()) {
            return false;
        }
        if !audio.sinks.iter().any(|s| s.name == prev) {
            return false;
        }
        match set_default_sink(&prev).await {
            Ok(()) => {
                crate::log::info(&format!("restored default sink to {prev}"));
                true
            }
            Err(e) => {
                crate::log::warn(&format!("failed to restore default sink to {prev}: {e}"));
                false
            }
        }
    }

    async fn unload_all(&mut self, audio: &Audio) -> bool {
        let mut ids = Vec::new();
        if let Some(id) = self.module_id.take() {
            ids.push(id);
        }
        let has_sink = audio.sinks.iter().any(|s| s.name == ALL_SPEAKERS_SINK);
        if has_sink || !ids.is_empty() {
            if let Ok(found) = find_combine_modules(ALL_SPEAKERS_SINK).await {
                for id in found {
                    if !ids.contains(&id) {
                        ids.push(id);
                    }
                }
            }
        }
        self.active_slaves.clear();
        let mut unloaded = false;
        for id in ids {
            match unload_module(id).await {
                Ok(()) => {
                    crate::log::info(&format!("unloaded {ALL_SPEAKERS_SINK} (module #{id})"));
                    unloaded = true;
                }
                Err(e) => {
                    crate::log::warn(&format!(
                        "failed to unload {ALL_SPEAKERS_SINK} (module #{id}): {e}"
                    ));
                }
            }
        }
        unloaded
    }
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

    #[test]
    fn parses_combine_sink_modules() {
        let json = r#"[
            {"index": 12, "name": "module-always-sink", "argument": ""},
            {"index": 42, "name": "module-combine-sink", "argument": "sink_name=screenflow_all_speakers slaves=a,b"},
            {"index": 55, "name": "module-combine-sink", "argument": "sink_name=other_combined slaves=a,b"}
        ]"#;
        assert_eq!(
            parse_combine_modules(json, ALL_SPEAKERS_SINK).unwrap(),
            vec![42]
        );
    }
}
