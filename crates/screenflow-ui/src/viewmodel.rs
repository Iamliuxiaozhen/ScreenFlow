//! Pure view-model transformations between [`DaemonState`] / [`Config`] and the Slint UI rows.

use screenflow_core::config::{AllSpeakersMode, AppMatch, AppRule, DisplayCfg};
use screenflow_core::sinks::{eligible_speaker_sinks, resolve_sink, ALL_SPEAKERS_SINK};
use screenflow_core::{
    build_discovery, Arbitration, Config, DaemonState, DeviceMatch, Display, OutputCfg, RouteState,
    Sink,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DisplayChoice {
    pub label: String,
    pub output: OutputCfg,
}

#[derive(Clone, Debug)]
pub struct DisplayView {
    pub id: String,
    pub title: String,
    pub subtitle: String,
    pub position_tag: String,
    pub notice: String,
    pub notice_kind: i32,
    pub choices: Vec<DisplayChoice>,
    pub selected_index: usize,
    pub priority: i32,
    pub is_device: bool,
    pub active_streams: i32,
}

#[derive(Clone, Debug)]
pub struct StreamView {
    pub title: String,
    pub detail: String,
    pub badge: String,
    pub kind: i32,
}

#[derive(Clone, Debug)]
pub struct AppRuleView {
    pub target: String,
    pub enabled: bool,
    pub strategy_index: i32,
    pub pin_index: i32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SpeakerDeviceView {
    pub sink_name: String,
    pub label: String,
    pub checked: bool,
}

pub fn sink_label(sink: &Sink) -> String {
    let primary = sink
        .product_name
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| (!sink.nick.trim().is_empty()).then_some(sink.nick.trim()))
        .or_else(|| (!sink.description.trim().is_empty()).then_some(sink.description.trim()))
        .unwrap_or(&sink.name);
    let short_name = sink.name.rsplit('.').next().unwrap_or(&sink.name);
    if primary == sink.name {
        sink.name.clone()
    } else {
        format!("{primary} ({short_name})")
    }
}

pub fn sink_to_device_match(sink: &Sink) -> DeviceMatch {
    if let Some(prod) = sink
        .product_name
        .as_deref()
        .filter(|s| !s.trim().is_empty())
    {
        DeviceMatch {
            sink_name: None,
            product_name: Some(prod.trim().to_string()),
        }
    } else {
        DeviceMatch {
            sink_name: Some(sink.name.clone()),
            product_name: None,
        }
    }
}

pub fn build_choices_for_display(
    current: &OutputCfg,
    sinks: &[Sink],
) -> (Vec<DisplayChoice>, usize) {
    let visible_sinks: Vec<&Sink> = sinks
        .iter()
        .filter(|s| s.name != ALL_SPEAKERS_SINK)
        .collect();
    let mut choices = vec![
        DisplayChoice {
            label: "不改变 (忽略此屏)".into(),
            output: OutputCfg::Keep,
        },
        DisplayChoice {
            label: "系统默认输出".into(),
            output: OutputCfg::Default,
        },
        DisplayChoice {
            label: "全部扬声器 (同时输出)".into(),
            output: OutputCfg::All,
        },
    ];
    for s in &visible_sinks {
        choices.push(DisplayChoice {
            label: sink_label(s),
            output: OutputCfg::Device(sink_to_device_match(s)),
        });
    }

    let selected = match current {
        OutputCfg::Keep => 0,
        OutputCfg::Default => 1,
        OutputCfg::All => 2,
        OutputCfg::Device(m) => {
            if let Some(hit) = resolve_sink(m, sinks) {
                visible_sinks
                    .iter()
                    .position(|s| s.name == hit.name)
                    .map(|idx| idx + 3)
                    .unwrap_or(0)
            } else {
                let missing_name = m
                    .product_name
                    .as_deref()
                    .or(m.sink_name.as_deref())
                    .unwrap_or("未知设备");
                choices.push(DisplayChoice {
                    label: format!("{missing_name} (当前无可用 sink)"),
                    output: current.clone(),
                });
                choices.len() - 1
            }
        }
    };
    (choices, selected)
}

fn position_tags(count: usize) -> Vec<String> {
    match count {
        0 => vec![],
        1 => vec!["主屏幕".into()],
        2 => vec!["左侧屏".into(), "右侧屏".into()],
        3 => vec!["最左".into(), "中间".into(), "最右".into()],
        n => (1..=n).map(|i| format!("屏幕 {i}")).collect(),
    }
}

pub fn build_display_views(state: &DaemonState, cfg: &Config) -> Vec<DisplayView> {
    // Order live displays left-to-right by x coordinate (then y, then connector),
    // followed by any configured displays that are currently unplugged.
    let mut live: Vec<Display> = state.displays.clone();
    live.sort_by_key(|d| (d.x, d.y, d.connector.clone()));
    let tags = position_tags(live.len());

    let mut out = Vec::new();
    let mut seen_ids = std::collections::HashSet::new();

    for (idx, d) in live.iter().enumerate() {
        seen_ids.insert(d.key.0.clone());
        let dc = cfg.display(&d.key);
        let output = cfg.output_for(&d.key);
        let priority = cfg.priority_of(&d.key);
        let (choices, selected_index) = build_choices_for_display(&output, &state.audio.sinks);
        let is_device = matches!(output, OutputCfg::Device(_) | OutputCfg::All);

        let friendly = dc
            .and_then(|c| c.label.as_deref())
            .filter(|l| !l.trim().is_empty())
            .or_else(|| (!d.model.trim().is_empty()).then_some(d.model.trim()))
            .unwrap_or(&d.connector);
        let title = if friendly.eq_ignore_ascii_case(&d.connector) {
            d.connector.clone()
        } else {
            format!("{} · {}", d.connector, friendly)
        };
        let geo = if d.width > 0 && d.height > 0 {
            format!("{}×{} · 坐标 ({}, {})", d.width, d.height, d.x, d.y)
        } else {
            format!("ID: {}", d.key)
        };
        let pos_tag = tags
            .get(idx)
            .cloned()
            .unwrap_or_else(|| d.connector.clone());
        let subtitle = format!("{pos_tag} · {geo}");

        let active_streams = state
            .reports
            .iter()
            .filter(|r| r.display.as_ref() == Some(&d.key))
            .count() as i32;

        let (notice, notice_kind) = display_notice(d, &output, state);

        out.push(DisplayView {
            id: d.key.0.clone(),
            title,
            subtitle,
            position_tag: pos_tag,
            notice,
            notice_kind,
            choices,
            selected_index,
            priority,
            is_device,
            active_streams,
        });
    }

    for dc in &cfg.displays {
        if seen_ids.contains(&dc.id) {
            continue;
        }
        let (choices, selected_index) = build_choices_for_display(&dc.output, &state.audio.sinks);
        let is_device = matches!(dc.output, OutputCfg::Device(_) | OutputCfg::All);
        let title = dc.label.clone().unwrap_or_else(|| dc.id.clone());
        out.push(DisplayView {
            id: dc.id.clone(),
            title,
            subtitle: format!("当前未连接 · ID: {}", dc.id),
            position_tag: "离线".into(),
            notice: "该配置项对应的显示器当前未连接（或守护进程未上报）。".into(),
            notice_kind: 2,
            choices,
            selected_index,
            priority: dc.priority,
            is_device,
            active_streams: 0,
        });
    }

    out
}

fn display_notice(d: &Display, output: &OutputCfg, state: &DaemonState) -> (String, i32) {
    if let OutputCfg::Device(m) = output {
        if resolve_sink(m, &state.audio.sinks).is_none() {
            let wanted = m
                .product_name
                .as_deref()
                .or(m.sink_name.as_deref())
                .unwrap_or("目标设备");
            if let Some(port) = state.audio.ports.iter().find(|p| {
                p.product_name
                    .as_deref()
                    .is_some_and(|n| n.trim().eq_ignore_ascii_case(wanted.trim()))
            }) {
                let prof = port
                    .profiles
                    .first()
                    .map(String::as_str)
                    .unwrap_or("<profile>");
                return (
                    format!(
                        "设备“{wanted}”当前无活跃 sink：声卡 {} 当前配置为 {}，需切换至 {} 才可向此屏发声。",
                        port.card_name, port.active_profile, prof
                    ),
                    3,
                );
            }
            return (
                format!("设备“{wanted}”当前无可用音频输出 sink，请检查连接或声卡配置。"),
                3,
            );
        }
    }

    let mut notes = Vec::new();
    let mut kind = 0;

    if matches!(output, OutputCfg::Keep) && !d.model.trim().is_empty() {
        if let Some(port) = state.audio.ports.iter().find(|p| {
            p.product_name
                .as_deref()
                .is_some_and(|n| n.trim().eq_ignore_ascii_case(d.model.trim()))
        }) {
            let has_sink = state.audio.sinks.iter().any(|s| {
                s.product_name
                    .as_deref()
                    .is_some_and(|n| n.trim().eq_ignore_ascii_case(d.model.trim()))
            });
            if !has_sink {
                let prof = port
                    .profiles
                    .first()
                    .map(String::as_str)
                    .unwrap_or("<profile>");
                notes.push(format!(
                    "HDMI 端口已物理连接，因声卡独占当前激活 {}，此屏未暴露音频 sink（需 {}）。",
                    port.active_profile, prof
                ));
                kind = 2;
            }
        }
    }

    if d.has_unstable_key() {
        notes.push(format!(
            "提示：EDID 序列号为空或通用值（\"{}\"），更换视频接口后可能需重新匹配。",
            d.serial
        ));
        if kind == 0 {
            kind = 2;
        }
    }

    (notes.join(" "), kind)
}

pub fn build_stream_views(state: &DaemonState) -> Vec<StreamView> {
    state
        .reports
        .iter()
        .map(|r| {
            let title = format!("#{}  {}", r.stream, r.app);
            let disp = r
                .display
                .as_ref()
                .map(|d| d.as_str())
                .unwrap_or("无匹配窗口");
            let wanted = r.wanted_sink.as_deref().unwrap_or("-");
            let detail = format!(
                "屏幕: {disp}  |  当前输出: {}  |  目标: {wanted}",
                r.actual_sink
            );
            let (badge, kind) = match &r.state {
                RouteState::InSync => ("已同步".into(), 1),
                RouteState::Moved => ("已迁移".into(), 1),
                RouteState::Keep => ("保持不变".into(), 0),
                RouteState::Disabled => ("规则已禁用".into(), 0),
                RouteState::NoWindow => ("无窗口进程".into(), 0),
                RouteState::Grace => ("手动静默保护".into(), 2),
                RouteState::Throttled => ("防抖冷却中".into(), 2),
                RouteState::InFlight => ("迁移执行中".into(), 1),
                RouteState::Paused => ("已暂停".into(), 2),
                RouteState::AllSpeakers => ("全部扬声器".into(), 1),
                RouteState::NoSink(s) => (format!("缺少 sink: {s}"), 3),
            };
            StreamView {
                title,
                detail,
                badge,
                kind,
            }
        })
        .collect()
}

pub fn build_pin_options(cfg: &Config) -> Vec<(Option<String>, String)> {
    let mut v = vec![(None, "不固定 (跟随窗口所在屏幕)".to_string())];
    for d in &cfg.displays {
        let label = match &d.label {
            Some(l) if !l.trim().is_empty() => format!("{l} ({})", d.id),
            _ => d.id.clone(),
        };
        v.push((Some(d.id.clone()), label));
    }
    v
}

pub fn build_app_rule_views(
    cfg: &Config,
    pin_opts: &[(Option<String>, String)],
) -> Vec<AppRuleView> {
    cfg.apps
        .iter()
        .map(|r| {
            let mut parts = Vec::new();
            if let Some(b) = &r.matcher.binary {
                parts.push(format!("binary: {b}"));
            }
            if let Some(c) = &r.matcher.class {
                parts.push(format!("class: {c}"));
            }
            if let Some(d) = &r.matcher.desktop_file {
                parts.push(format!("desktop: {d}"));
            }
            let strategy_index = match r.arbitration {
                None => 0,
                Some(Arbitration::Focus) => 1,
                Some(Arbitration::Priority) => 2,
            };
            let pin_index = r
                .pin_display
                .as_ref()
                .and_then(|p| pin_opts.iter().position(|(id, _)| id.as_ref() == Some(p)))
                .unwrap_or(0) as i32;
            AppRuleView {
                target: parts.join(", "),
                enabled: r.enabled,
                strategy_index,
                pin_index,
            }
        })
        .collect()
}

pub fn set_display_output(
    cfg: &mut Config,
    display_id: &str,
    default_label: Option<String>,
    output: OutputCfg,
) {
    if let Some(existing) = cfg.displays.iter_mut().find(|d| d.id == display_id) {
        let was_device = matches!(existing.output, OutputCfg::Device(_) | OutputCfg::All);
        let now_device = matches!(output, OutputCfg::Device(_) | OutputCfg::All);
        existing.output = output;
        if !was_device && now_device && existing.priority == 0 {
            existing.priority = 10;
        }
    } else {
        let priority = if matches!(output, OutputCfg::Device(_) | OutputCfg::All) {
            10
        } else {
            0
        };
        cfg.displays.push(DisplayCfg {
            id: display_id.to_string(),
            label: default_label,
            output,
            priority,
        });
    }
}

pub fn set_display_priority(
    cfg: &mut Config,
    display_id: &str,
    default_label: Option<String>,
    priority: i32,
) {
    if let Some(existing) = cfg.displays.iter_mut().find(|d| d.id == display_id) {
        existing.priority = priority;
    } else {
        cfg.displays.push(DisplayCfg {
            id: display_id.to_string(),
            label: default_label,
            output: OutputCfg::Keep,
            priority,
        });
    }
}

pub fn parse_rule_input(raw: &str) -> Option<AppRule> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let matcher = if let Some(cls) = trimmed.strip_prefix("class:") {
        let cls = cls.trim();
        if cls.is_empty() {
            return None;
        }
        AppMatch {
            class: Some(cls.to_string()),
            ..Default::default()
        }
    } else if let Some(desk) = trimmed.strip_prefix("desktop:") {
        let desk = desk.trim();
        if desk.is_empty() {
            return None;
        }
        AppMatch {
            desktop_file: Some(desk.to_string()),
            ..Default::default()
        }
    } else {
        AppMatch {
            binary: Some(trimmed.to_string()),
            ..Default::default()
        }
    };
    Some(AppRule {
        matcher,
        arbitration: None,
        pin_display: None,
        enabled: true,
    })
}

pub fn build_speaker_device_views(state: &DaemonState, cfg: &Config) -> Vec<SpeakerDeviceView> {
    eligible_speaker_sinks(&state.audio.sinks)
        .into_iter()
        .map(|s| {
            let checked = match cfg.all_speakers.mode {
                AllSpeakersMode::Auto => true,
                AllSpeakersMode::Selected => cfg.all_speakers.sinks.iter().any(|x| x == &s.name),
            };
            SpeakerDeviceView {
                sink_name: s.name.clone(),
                label: sink_label(s),
                checked,
            }
        })
        .collect()
}

pub fn set_all_speakers_mode(cfg: &mut Config, state: &DaemonState, mode: AllSpeakersMode) {
    cfg.all_speakers.mode = mode;
    if mode == AllSpeakersMode::Selected && cfg.all_speakers.sinks.is_empty() {
        cfg.all_speakers.sinks = eligible_speaker_sinks(&state.audio.sinks)
            .into_iter()
            .map(|s| s.name.clone())
            .collect();
    }
}

pub fn toggle_speaker_member(
    cfg: &mut Config,
    state: &DaemonState,
    sink_name: &str,
    checked: bool,
) {
    if cfg.all_speakers.mode == AllSpeakersMode::Auto {
        cfg.all_speakers.mode = AllSpeakersMode::Selected;
        cfg.all_speakers.sinks = eligible_speaker_sinks(&state.audio.sinks)
            .into_iter()
            .map(|s| s.name.clone())
            .collect();
    }
    if checked {
        if !cfg.all_speakers.sinks.iter().any(|x| x == sink_name) {
            cfg.all_speakers.sinks.push(sink_name.to_string());
        }
    } else {
        cfg.all_speakers.sinks.retain(|x| x != sink_name);
    }
}

pub fn merge_discovered_displays(cfg: &mut Config, state: &DaemonState) {
    let disc = build_discovery(&state.displays, &state.audio);
    for d in disc.config.displays {
        if let Some(existing) = cfg.displays.iter_mut().find(|x| x.id == d.id) {
            existing.output = d.output;
            existing.priority = d.priority;
            if existing.label.is_none() {
                existing.label = d.label;
            }
        } else {
            cfg.displays.push(d);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use screenflow_core::{Audio, DisplayKey};

    #[test]
    fn sorts_displays_left_to_right_and_preserves_missing_sink_choice() {
        let state = DaemonState {
            paused: false,
            all_speakers: false,
            all_speakers_ready: false,
            kwin_script_loaded: true,
            config_path: "/tmp/c.toml".into(),
            displays: vec![
                Display {
                    key: DisplayKey::new("HJW", "HDMI TO USB", "1", "HDMI-A-3"),
                    connector: "HDMI-A-3".into(),
                    model: "HDMI TO USB".into(),
                    manufacturer: "HJW".into(),
                    serial: "1".into(),
                    x: 3539,
                    y: 551,
                    width: 1920,
                    height: 1080,
                },
                Display {
                    key: DisplayKey::new("CIT", "eDP-1", "", "eDP-1"),
                    connector: "eDP-1".into(),
                    model: "eDP-1".into(),
                    manufacturer: "CIT".into(),
                    serial: String::new(),
                    x: 0,
                    y: 551,
                    width: 1280,
                    height: 720,
                },
            ],
            windows: vec![],
            audio: Audio {
                streams: vec![],
                sinks: vec![Sink {
                    name: "alsa_output.analog".into(),
                    description: "Built-in".into(),
                    nick: "ALC285 Analog".into(),
                    product_name: None,
                }],
                default_sink: Some("alsa_output.analog".into()),
                ports: vec![],
            },
            reports: vec![],
            last_move: None,
        };

        let mut cfg = Config::default();
        set_display_output(
            &mut cfg,
            "HJW|HDMI TO USB|1",
            Some("采集卡".into()),
            OutputCfg::Device(DeviceMatch {
                sink_name: None,
                product_name: Some("HDMI TO USB".into()),
            }),
        );

        let views = build_display_views(&state, &cfg);
        assert_eq!(views.len(), 2);
        assert_eq!(views[0].id, "eDP-1", "x=0 comes first");
        assert_eq!(views[0].position_tag, "左侧屏");
        assert_eq!(views[1].id, "HJW|HDMI TO USB|1", "x=3539 comes second");
        assert_eq!(views[1].notice_kind, 3, "missing sink raises error notice");
        assert!(
            views[1].choices[views[1].selected_index]
                .label
                .contains("无可用 sink"),
            "missing device preserved in dropdown"
        );
    }

    #[test]
    fn rule_input_variants() {
        let r1 = parse_rule_input("mpv").unwrap();
        assert_eq!(r1.matcher.binary.as_deref(), Some("mpv"));
        let r2 = parse_rule_input("class:org.kde.konsole").unwrap();
        assert_eq!(r2.matcher.class.as_deref(), Some("org.kde.konsole"));
        let r3 = parse_rule_input("desktop:google-chrome").unwrap();
        assert_eq!(r3.matcher.desktop_file.as_deref(), Some("google-chrome"));
        assert!(parse_rule_input("   ").is_none());
        assert!(parse_rule_input("class:   ").is_none());
    }
}
