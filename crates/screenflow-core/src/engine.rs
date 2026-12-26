//! The routing state machine.
//!
//! The engine is synchronous and has no I/O. The daemon feeds it [`Event`]s, calls [`Engine::tick`]
//! when [`Engine::next_wakeup`] is due, and applies the returned [`Action`]s.

use crate::arbiter::{self, Hold, View};
use crate::config::{Arbitration, Config, DeviceMatch, OutputCfg};
use crate::matcher::{self, ProcTree};
use crate::model::{Audio, Display, DisplayKey, Ms, Stream, Window};
use crate::sinks::{resolve_sink, ALL_SPEAKERS_SINK};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};

/// A move we just issued may not be visible in the next audio snapshot yet. Within this window
/// a stream still sitting on its previous sink is not treated as a manual change.
const IN_FLIGHT_MS: Ms = 2000;

#[derive(Clone, Debug)]
pub enum Event {
    /// Complete window list from the compositor.
    Resync {
        displays: Vec<Display>,
        windows: Vec<Window>,
    },
    WindowChanged(Window),
    WindowRemoved(String),
    WindowActivated(String),
    /// Complete audio server snapshot.
    Audio(Audio),
    Config(Config),
    Paused(bool),
    AllSpeakers(bool),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    Move {
        stream: u32,
        sink: String,
        reason: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", content = "detail", rename_all = "snake_case")]
pub enum RouteState {
    /// No window of any application matched this stream.
    NoWindow,
    /// An app rule disabled routing for this application.
    Disabled,
    /// The target display's output is "keep".
    Keep,
    InSync,
    Moved,
    /// The wanted device does not exist right now.
    NoSink(String),
    /// The user moved the stream manually; ScreenFlow is staying out of the way.
    Grace,
    /// Waiting for the minimum interval between two moves of the same stream.
    Throttled,
    /// A move was just issued and is not visible yet.
    InFlight,
    Paused,
    /// Global "all speakers" mode is active and the stream is on the combined sink.
    AllSpeakers,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StreamReport {
    pub stream: u32,
    pub app: String,
    pub pid: Option<i32>,
    pub group_pid: Option<i32>,
    pub display: Option<DisplayKey>,
    pub wanted_sink: Option<String>,
    pub actual_sink: String,
    pub state: RouteState,
}

#[derive(Clone, Debug)]
struct Managed {
    sink: String,
    moved_at: Option<Ms>,
    prev: Option<String>,
}

pub struct Engine {
    cfg: Config,
    displays: Vec<Display>,
    windows: BTreeMap<String, Window>,
    active: HashMap<String, Ms>,
    audio: Option<Audio>,
    paused: bool,
    all_speakers: bool,
    holds: HashMap<i32, Hold>,
    managed: HashMap<u32, Managed>,
    manual_until: HashMap<u32, Ms>,
    due: Option<Ms>,
    report: Vec<StreamReport>,
}

impl Engine {
    pub fn new(cfg: Config) -> Self {
        Engine {
            cfg,
            displays: Vec::new(),
            windows: BTreeMap::new(),
            active: HashMap::new(),
            audio: None,
            paused: false,
            all_speakers: false,
            holds: HashMap::new(),
            managed: HashMap::new(),
            manual_until: HashMap::new(),
            due: None,
            report: Vec::new(),
        }
    }

    pub fn config(&self) -> &Config {
        &self.cfg
    }
    pub fn displays(&self) -> &[Display] {
        &self.displays
    }
    pub fn windows(&self) -> impl Iterator<Item = &Window> {
        self.windows.values()
    }
    pub fn report(&self) -> &[StreamReport] {
        &self.report
    }
    pub fn is_paused(&self) -> bool {
        self.paused
    }
    pub fn is_all_speakers(&self) -> bool {
        self.all_speakers
    }
    /// True when the daemon should keep the combined "all speakers" sink loaded.
    pub fn needs_all_speakers_sink(&self) -> bool {
        self.all_speakers || self.cfg.uses_all_speakers_output()
    }

    /// When [`tick`](Self::tick) needs to be called next, if at all.
    pub fn next_wakeup(&self) -> Option<Ms> {
        self.due
    }

    pub fn handle(&mut self, ev: Event, now: Ms) {
        let settle = self.cfg.general.settle_ms;
        match ev {
            Event::Resync { displays, windows } => {
                self.displays = displays;
                self.windows = windows
                    .into_iter()
                    .filter(|w| w.pid > 0)
                    .map(|w| (w.id.clone(), w))
                    .collect();
                let ids: HashSet<&String> = self.windows.keys().collect();
                self.active.retain(|k, _| ids.contains(k));
                self.touch(now.saturating_add(settle));
            }
            Event::WindowChanged(w) => {
                if w.pid > 0 {
                    self.windows.insert(w.id.clone(), w);
                    self.touch(now.saturating_add(settle));
                }
            }
            Event::WindowRemoved(id) => {
                self.windows.remove(&id);
                self.active.remove(&id);
                self.touch(now.saturating_add(settle));
            }
            Event::WindowActivated(id) => {
                if self.windows.contains_key(&id) {
                    self.active.insert(id, now.max(1));
                    self.touch(now.saturating_add(settle));
                }
            }
            Event::Audio(a) => {
                self.audio = Some(a);
                self.touch(now);
            }
            Event::Config(c) => {
                self.cfg = c;
                self.touch(now);
            }
            Event::Paused(p) => {
                self.paused = p;
                self.touch(now);
            }
            Event::AllSpeakers(on) => {
                if self.all_speakers != on {
                    self.all_speakers = on;
                    self.manual_until.clear();
                    self.managed.clear();
                }
                self.touch(now);
            }
        }
    }

    fn touch(&mut self, at: Ms) {
        self.due = Some(self.due.map_or(at, |d| d.min(at)));
    }

    pub fn tick(&mut self, now: Ms, tree: &dyn ProcTree) -> Vec<Action> {
        match self.due {
            Some(d) if now >= d => {
                self.due = None;
                self.evaluate(now, tree)
            }
            _ => Vec::new(),
        }
    }

    /// Tell the engine that a [`Action::Move`] could not be carried out, so that it is not
    /// mistaken for a manual change and is tried again after `retry_in` ms.
    pub fn move_failed(&mut self, stream: u32, now: Ms, retry_in: Ms) {
        self.managed.remove(&stream);
        self.touch(now.saturating_add(retry_in));
    }

    /// Moves that put every stream we manage back on the default sink. Used on clean exit.
    pub fn restore_actions(&self) -> Vec<Action> {
        if !self.cfg.general.restore_on_exit {
            return Vec::new();
        }
        let Some(audio) = self.audio.as_ref() else {
            return Vec::new();
        };
        let Some(default) = &audio.default_sink else {
            return Vec::new();
        };
        let mut ids: Vec<u32> = self.managed.keys().copied().collect();
        ids.sort_unstable();
        ids.into_iter()
            .filter_map(|id| audio.streams.iter().find(|s| s.id == id))
            .filter(|s| &s.sink != default)
            .map(|s| Action::Move {
                stream: s.id,
                sink: default.clone(),
                reason: "restore on exit".into(),
            })
            .collect()
    }

    fn evaluate(&mut self, now: Ms, tree: &dyn ProcTree) -> Vec<Action> {
        let mut actions = Vec::new();
        let mut reports = Vec::new();
        let mut wake: Option<Ms> = None;

        let Some(audio) = self.audio.clone() else {
            self.report = reports;
            return actions;
        };

        let all_windows: Vec<Window> = self.windows.values().cloned().collect();
        let mut groups: BTreeMap<i32, Vec<Window>> = BTreeMap::new();
        for w in &all_windows {
            groups.entry(w.pid).or_default().push(w.clone());
        }

        let mut seen_groups = HashSet::new();
        for s in &audio.streams {
            let (action, rep) = self.route_stream(
                s,
                &audio,
                &all_windows,
                &groups,
                now,
                tree,
                &mut wake,
                &mut seen_groups,
            );
            if let Some(a) = action {
                actions.push(a);
            }
            reports.push(rep);
        }

        let live: HashSet<u32> = audio.streams.iter().map(|s| s.id).collect();
        self.managed.retain(|k, _| live.contains(k));
        self.manual_until.retain(|k, _| live.contains(k));
        self.holds.retain(|k, _| seen_groups.contains(k));

        self.report = reports;
        if let Some(w) = wake {
            self.touch(w);
        }
        actions
    }

    #[allow(clippy::too_many_arguments)]
    fn route_stream(
        &mut self,
        s: &Stream,
        audio: &Audio,
        all_windows: &[Window],
        groups: &BTreeMap<i32, Vec<Window>>,
        now: Ms,
        tree: &dyn ProcTree,
        wake: &mut Option<Ms>,
        seen_groups: &mut HashSet<i32>,
    ) -> (Option<Action>, StreamReport) {
        let mut rep = StreamReport {
            stream: s.id,
            app: if s.app_name.is_empty() {
                s.binary.clone()
            } else {
                s.app_name.clone()
            },
            pid: s.pid,
            group_pid: None,
            display: None,
            wanted_sink: None,
            actual_sink: s.sink.clone(),
            state: RouteState::NoWindow,
        };
        let mut bump = |t: Ms| *wake = Some(wake.map_or(t, |w| w.min(t)));

        if self.paused {
            rep.state = RouteState::Paused;
            return (None, rep);
        }
        if self.all_speakers {
            return self.route_all_speakers(s, audio, now, wake, rep);
        }
        let Some((gpid, _)) = matcher::match_stream(s, all_windows, tree) else {
            return (None, rep);
        };
        let Some(wins) = groups.get(&gpid) else {
            return (None, rep);
        };
        rep.group_pid = Some(gpid);

        let rule = self.cfg.rule_for(&s.binary, wins).cloned();
        if rule.as_ref().is_some_and(|r| !r.enabled) {
            rep.state = RouteState::Disabled;
            return (None, rep);
        }
        let general = self.cfg.general.clone();
        let strategy = rule
            .as_ref()
            .and_then(|r| r.arbitration)
            .unwrap_or(general.arbitration);
        let pinned = rule
            .as_ref()
            .and_then(|r| r.pin_display.as_ref())
            .map(|p| DisplayKey(p.clone()));

        let target = match pinned {
            Some(p) => Some(p),
            None => {
                let views: Vec<View> = wins
                    .iter()
                    .map(|w| View {
                        window: w,
                        last_active: self.active.get(&w.id).copied().unwrap_or(0),
                    })
                    .collect();
                let cand = arbiter::pick(strategy, &views, &self.cfg);
                if strategy == Arbitration::Focus {
                    let valid: HashSet<DisplayKey> =
                        wins.iter().map(|w| w.display.clone()).collect();
                    let hold = self.holds.entry(gpid).or_default();
                    let t = hold.update(cand, &valid, now, general.focus_hysteresis_ms);
                    if let Some(d) = hold.deadline(general.focus_hysteresis_ms) {
                        bump(d);
                    }
                    seen_groups.insert(gpid);
                    t
                } else {
                    cand
                }
            }
        };
        let Some(target) = target else {
            return (None, rep);
        };
        rep.display = Some(target.clone());

        let desired = match self.cfg.output_for(&target) {
            OutputCfg::Keep => {
                rep.state = RouteState::Keep;
                return (None, rep);
            }
            OutputCfg::Default => match &audio.default_sink {
                Some(d) => d.clone(),
                None => {
                    rep.state = RouteState::NoSink("no default sink".into());
                    return (None, rep);
                }
            },
            OutputCfg::All => {
                if audio.sinks.iter().any(|k| k.name == ALL_SPEAKERS_SINK) {
                    ALL_SPEAKERS_SINK.to_string()
                } else {
                    rep.state = RouteState::NoSink("all speakers sink not ready".into());
                    return (None, rep);
                }
            }
            OutputCfg::Device(m) => match resolve_sink(&m, &audio.sinks) {
                Some(k) => k.name.clone(),
                None => {
                    rep.state = RouteState::NoSink(describe(&m));
                    return (None, rep);
                }
            },
        };
        rep.wanted_sink = Some(desired.clone());

        // Did someone else move a stream we manage?
        if let Some(m) = self.managed.get(&s.id).cloned() {
            if s.sink != m.sink {
                let in_flight = m.prev.as_deref() == Some(s.sink.as_str())
                    && m.moved_at
                        .is_some_and(|t| now < t.saturating_add(IN_FLIGHT_MS));
                if in_flight {
                    rep.state = RouteState::InFlight;
                    bump(m.moved_at.unwrap_or(now).saturating_add(IN_FLIGHT_MS));
                    return (None, rep);
                }
                self.managed.remove(&s.id);
                self.manual_until
                    .insert(s.id, now.saturating_add(general.manual_grace_ms));
            }
        }
        if let Some(&until) = self.manual_until.get(&s.id) {
            if now < until {
                rep.state = RouteState::Grace;
                bump(until);
                return (None, rep);
            }
            self.manual_until.remove(&s.id);
        }

        if s.sink == desired {
            let e = self.managed.entry(s.id).or_insert(Managed {
                sink: desired.clone(),
                moved_at: None,
                prev: None,
            });
            e.sink = desired;
            e.prev = None;
            rep.state = RouteState::InSync;
            return (None, rep);
        }

        if let Some(t) = self.managed.get(&s.id).and_then(|m| m.moved_at) {
            let ready = t.saturating_add(general.min_move_interval_ms);
            if now < ready {
                rep.state = RouteState::Throttled;
                bump(ready);
                return (None, rep);
            }
        }

        self.managed.insert(
            s.id,
            Managed {
                sink: desired.clone(),
                moved_at: Some(now),
                prev: Some(s.sink.clone()),
            },
        );
        rep.state = RouteState::Moved;
        let reason = format!("{} -> {} ({})", rep.app, desired, target);
        (
            Some(Action::Move {
                stream: s.id,
                sink: desired,
                reason,
            }),
            rep,
        )
    }

    fn route_all_speakers(
        &mut self,
        s: &Stream,
        audio: &Audio,
        now: Ms,
        wake: &mut Option<Ms>,
        mut rep: StreamReport,
    ) -> (Option<Action>, StreamReport) {
        let mut bump = |t: Ms| *wake = Some(wake.map_or(t, |w| w.min(t)));
        if !audio.sinks.iter().any(|k| k.name == ALL_SPEAKERS_SINK) {
            rep.state = RouteState::NoSink("all speakers sink not ready".into());
            return (None, rep);
        }
        let desired = ALL_SPEAKERS_SINK.to_string();
        rep.wanted_sink = Some(desired.clone());

        if s.sink == desired {
            let e = self.managed.entry(s.id).or_insert(Managed {
                sink: desired.clone(),
                moved_at: None,
                prev: None,
            });
            e.sink = desired;
            e.prev = None;
            rep.state = RouteState::AllSpeakers;
            return (None, rep);
        }

        if let Some(m) = self.managed.get(&s.id) {
            let in_flight = m.sink == desired
                && m.prev.as_deref() == Some(s.sink.as_str())
                && m.moved_at
                    .is_some_and(|t| now < t.saturating_add(IN_FLIGHT_MS));
            if in_flight {
                rep.state = RouteState::InFlight;
                bump(m.moved_at.unwrap_or(now).saturating_add(IN_FLIGHT_MS));
                return (None, rep);
            }
        }

        self.managed.insert(
            s.id,
            Managed {
                sink: desired.clone(),
                moved_at: Some(now),
                prev: Some(s.sink.clone()),
            },
        );
        rep.state = RouteState::Moved;
        let reason = format!("{} -> {} (all speakers)", rep.app, desired);
        (
            Some(Action::Move {
                stream: s.id,
                sink: desired,
                reason,
            }),
            rep,
        )
    }
}

fn describe(m: &DeviceMatch) -> String {
    m.sink_name
        .clone()
        .or_else(|| m.product_name.clone())
        .unwrap_or_else(|| "unknown device".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{AppMatch, AppRule, DisplayCfg};
    use crate::matcher::FakeProcTree;
    use crate::model::Sink;

    const CAP: &str = "HJW|HDMI TO USB|1";
    const REDMI: &str = "Xiaomi|Mi Monitor|1";
    const LAPTOP: &str = "eDP-1";
    const ANALOG: &str = "alsa_output.pci-0000_00_1f.3.analog-stereo";
    const HDMI: &str = "alsa_output.pci-0000_01_00.1.hdmi-stereo";

    fn cfg() -> Config {
        Config {
            displays: vec![
                DisplayCfg {
                    id: CAP.into(),
                    label: None,
                    output: OutputCfg::Device(DeviceMatch {
                        product_name: Some("HDMI TO USB".into()),
                        ..Default::default()
                    }),
                    priority: 10,
                },
                DisplayCfg {
                    id: REDMI.into(),
                    label: None,
                    output: OutputCfg::Keep,
                    priority: 0,
                },
                DisplayCfg {
                    id: LAPTOP.into(),
                    label: None,
                    output: OutputCfg::Default,
                    priority: 0,
                },
            ],
            ..Config::default()
        }
    }

    fn sinks(with_hdmi: bool) -> Vec<Sink> {
        let mut v = vec![Sink {
            name: ANALOG.into(),
            description: "Built-in".into(),
            nick: "ALC285 Analog".into(),
            product_name: None,
        }];
        if with_hdmi {
            v.push(Sink {
                name: HDMI.into(),
                description: "TU104".into(),
                nick: "HDMI TO USB".into(),
                product_name: Some("HDMI TO USB".into()),
            });
        }
        v
    }

    fn audio(streams: Vec<Stream>, with_hdmi: bool) -> Audio {
        Audio {
            streams,
            sinks: sinks(with_hdmi),
            default_sink: Some(ANALOG.into()),
            ports: Vec::new(),
        }
    }

    fn st(id: u32, pid: i32, binary: &str, sink: &str) -> Stream {
        Stream {
            id,
            pid: Some(pid),
            app_name: binary.into(),
            binary: binary.into(),
            sink: sink.into(),
        }
    }

    fn win(id: &str, pid: i32, display: &str) -> Window {
        Window {
            id: id.into(),
            pid,
            class: format!("cls-{pid}"),
            desktop_file: String::new(),
            display: display.into(),
            minimized: false,
        }
    }

    fn resync(e: &mut Engine, ws: Vec<Window>, now: Ms) {
        e.handle(
            Event::Resync {
                displays: vec![],
                windows: ws,
            },
            now,
        );
    }

    fn no_tree() -> FakeProcTree {
        FakeProcTree::default()
    }

    fn mv(stream: u32, sink: &str) -> Vec<Action> {
        vec![Action::Move {
            stream,
            sink: sink.into(),
            reason: String::new(),
        }]
    }

    /// Compare actions ignoring the human readable reason.
    fn strip(a: Vec<Action>) -> Vec<Action> {
        a.into_iter()
            .map(|x| match x {
                Action::Move { stream, sink, .. } => Action::Move {
                    stream,
                    sink,
                    reason: String::new(),
                },
            })
            .collect()
    }

    fn state(e: &Engine, stream: u32) -> RouteState {
        e.report()
            .iter()
            .find(|r| r.stream == stream)
            .unwrap()
            .state
            .clone()
    }

    #[test]
    fn window_on_capture_display_moves_stream_to_hdmi() {
        let mut e = Engine::new(cfg());
        resync(&mut e, vec![win("w1", 100, CAP)], 0);
        e.handle(
            Event::Audio(audio(vec![st(1, 100, "mpv", ANALOG)], true)),
            0,
        );
        let a = strip(e.tick(0, &no_tree()));
        assert_eq!(a, mv(1, HDMI));
        assert_eq!(state(&e, 1), RouteState::Moved);
    }

    #[test]
    fn dragging_back_returns_to_default_sink() {
        let mut e = Engine::new(cfg());
        resync(&mut e, vec![win("w1", 100, CAP)], 0);
        e.handle(
            Event::Audio(audio(vec![st(1, 100, "mpv", ANALOG)], true)),
            0,
        );
        e.tick(0, &no_tree());
        e.handle(
            Event::Audio(audio(vec![st(1, 100, "mpv", HDMI)], true)),
            100,
        );
        e.tick(100, &no_tree());
        assert_eq!(state(&e, 1), RouteState::InSync);

        e.handle(Event::WindowChanged(win("w1", 100, LAPTOP)), 2000);
        assert!(e.tick(2000, &no_tree()).is_empty(), "settle delay");
        assert_eq!(e.next_wakeup(), Some(2250));
        assert_eq!(strip(e.tick(2250, &no_tree())), mv(1, ANALOG));
    }

    #[test]
    fn keep_display_leaves_stream_alone() {
        let mut e = Engine::new(cfg());
        resync(&mut e, vec![win("w1", 100, REDMI)], 0);
        e.handle(Event::Audio(audio(vec![st(1, 100, "mpv", HDMI)], true)), 0);
        assert!(e.tick(0, &no_tree()).is_empty());
        assert_eq!(state(&e, 1), RouteState::Keep);
    }

    #[test]
    fn unconfigured_display_is_keep() {
        let mut e = Engine::new(cfg());
        resync(&mut e, vec![win("w1", 100, "unknown-display")], 0);
        e.handle(Event::Audio(audio(vec![st(1, 100, "mpv", HDMI)], true)), 0);
        assert!(e.tick(0, &no_tree()).is_empty());
    }

    #[test]
    fn new_stream_is_routed_immediately() {
        let mut e = Engine::new(cfg());
        resync(&mut e, vec![win("w1", 100, CAP)], 0);
        e.handle(Event::Audio(audio(vec![], true)), 0);
        assert!(e.tick(500, &no_tree()).is_empty());
        e.handle(
            Event::Audio(audio(vec![st(7, 100, "mpv", ANALOG)], true)),
            5000,
        );
        assert_eq!(
            strip(e.tick(5000, &no_tree())),
            mv(7, HDMI),
            "no settle delay for audio events"
        );
    }

    #[test]
    fn chrome_child_process_stream_follows_window_pid() {
        let tree = FakeProcTree::with(&[(24100, 23048), (23048, 1)]);
        let mut e = Engine::new(cfg());
        resync(&mut e, vec![win("w1", 23048, CAP)], 0);
        e.handle(
            Event::Audio(audio(vec![st(1, 24100, "chrome", ANALOG)], true)),
            0,
        );
        assert_eq!(strip(e.tick(0, &tree)), mv(1, HDMI));
    }

    #[test]
    fn stream_without_window_is_ignored() {
        let mut e = Engine::new(cfg());
        resync(&mut e, vec![win("w1", 100, CAP)], 0);
        e.handle(
            Event::Audio(audio(vec![st(1, 999, "daemon", ANALOG)], true)),
            0,
        );
        assert!(e.tick(0, &no_tree()).is_empty());
        assert_eq!(state(&e, 1), RouteState::NoWindow);
    }

    fn chrome_two_screens(strategy: Arbitration) -> Engine {
        let mut c = cfg();
        c.general.arbitration = strategy;
        let mut e = Engine::new(c);
        resync(
            &mut e,
            vec![win("music", 100, CAP), win("docs", 100, LAPTOP)],
            0,
        );
        e.handle(
            Event::Audio(audio(vec![st(1, 100, "chrome", ANALOG)], true)),
            0,
        );
        e
    }

    #[test]
    fn priority_strategy_keeps_audio_on_capture_regardless_of_focus() {
        let mut e = chrome_two_screens(Arbitration::Priority);
        e.handle(Event::WindowActivated("docs".into()), 10);
        assert_eq!(strip(e.tick(10, &no_tree())), mv(1, HDMI));
        e.handle(
            Event::Audio(audio(vec![st(1, 100, "chrome", HDMI)], true)),
            20,
        );
        e.handle(Event::WindowActivated("docs".into()), 3000);
        assert!(e.tick(3250, &no_tree()).is_empty());
        assert_eq!(state(&e, 1), RouteState::InSync);
    }

    #[test]
    fn focus_strategy_follows_focus_with_hysteresis() {
        let mut e = chrome_two_screens(Arbitration::Focus);
        e.handle(Event::WindowActivated("music".into()), 0);
        assert_eq!(strip(e.tick(0, &no_tree())), mv(1, HDMI));
        e.handle(
            Event::Audio(audio(vec![st(1, 100, "chrome", HDMI)], true)),
            50,
        );
        e.tick(50, &no_tree());

        e.handle(Event::WindowActivated("docs".into()), 3000);
        assert!(
            e.tick(3250, &no_tree()).is_empty(),
            "candidate changed, hysteresis starts"
        );
        assert_eq!(e.next_wakeup(), Some(3650));
        assert!(e.tick(3649, &no_tree()).is_empty());
        assert_eq!(strip(e.tick(3650, &no_tree())), mv(1, ANALOG));
    }

    #[test]
    fn focus_flapping_does_not_move_audio() {
        let mut e = chrome_two_screens(Arbitration::Focus);
        e.handle(Event::WindowActivated("music".into()), 0);
        e.tick(0, &no_tree());
        e.handle(
            Event::Audio(audio(vec![st(1, 100, "chrome", HDMI)], true)),
            50,
        );
        e.tick(50, &no_tree());
        e.handle(Event::WindowActivated("docs".into()), 3000);
        e.tick(3250, &no_tree());
        e.handle(Event::WindowActivated("music".into()), 3400);
        assert!(e.tick(3650, &no_tree()).is_empty());
        assert!(e.tick(4000, &no_tree()).is_empty());
        assert_eq!(state(&e, 1), RouteState::InSync);
    }

    #[test]
    fn manual_move_is_respected_for_the_grace_period() {
        let mut e = Engine::new(cfg());
        resync(&mut e, vec![win("w1", 100, CAP)], 0);
        e.handle(
            Event::Audio(audio(vec![st(1, 100, "mpv", ANALOG)], true)),
            0,
        );
        e.tick(0, &no_tree()); // we move to HDMI
        e.handle(
            Event::Audio(audio(vec![st(1, 100, "mpv", HDMI)], true)),
            100,
        );
        e.tick(100, &no_tree());

        // user drags it back to the speakers in pavucontrol
        e.handle(
            Event::Audio(audio(vec![st(1, 100, "mpv", ANALOG)], true)),
            6000,
        );
        assert!(e.tick(6000, &no_tree()).is_empty());
        assert_eq!(state(&e, 1), RouteState::Grace);
        assert_eq!(e.next_wakeup(), Some(11_000));
        assert!(e.tick(10_999, &no_tree()).is_empty());
        assert_eq!(strip(e.tick(11_000, &no_tree())), mv(1, HDMI));
    }

    #[test]
    fn our_own_move_in_flight_is_not_mistaken_for_manual() {
        let mut e = Engine::new(cfg());
        resync(&mut e, vec![win("w1", 100, CAP)], 0);
        e.handle(
            Event::Audio(audio(vec![st(1, 100, "mpv", ANALOG)], true)),
            0,
        );
        e.tick(0, &no_tree());
        // snapshot taken before the move landed
        e.handle(
            Event::Audio(audio(vec![st(1, 100, "mpv", ANALOG)], true)),
            300,
        );
        assert!(e.tick(300, &no_tree()).is_empty());
        assert_eq!(state(&e, 1), RouteState::InFlight);
        e.handle(
            Event::Audio(audio(vec![st(1, 100, "mpv", HDMI)], true)),
            400,
        );
        e.tick(400, &no_tree());
        assert_eq!(state(&e, 1), RouteState::InSync);
    }

    #[test]
    fn missing_sink_is_reported_and_picked_up_later() {
        let mut e = Engine::new(cfg());
        resync(&mut e, vec![win("w1", 100, CAP)], 0);
        e.handle(
            Event::Audio(audio(vec![st(1, 100, "mpv", ANALOG)], false)),
            0,
        );
        assert!(e.tick(0, &no_tree()).is_empty());
        assert_eq!(state(&e, 1), RouteState::NoSink("HDMI TO USB".into()));
        e.handle(
            Event::Audio(audio(vec![st(1, 100, "mpv", ANALOG)], true)),
            100,
        );
        assert_eq!(strip(e.tick(100, &no_tree())), mv(1, HDMI));
    }

    #[test]
    fn moves_of_one_stream_are_rate_limited() {
        let mut e = Engine::new(cfg());
        resync(&mut e, vec![win("w1", 100, CAP)], 0);
        e.handle(
            Event::Audio(audio(vec![st(1, 100, "mpv", ANALOG)], true)),
            0,
        );
        e.tick(0, &no_tree());
        e.handle(Event::Audio(audio(vec![st(1, 100, "mpv", HDMI)], true)), 50);
        e.tick(50, &no_tree());
        e.handle(Event::WindowChanged(win("w1", 100, LAPTOP)), 300);
        assert!(e.tick(550, &no_tree()).is_empty());
        assert_eq!(state(&e, 1), RouteState::Throttled);
        assert_eq!(e.next_wakeup(), Some(1000));
        assert_eq!(strip(e.tick(1000, &no_tree())), mv(1, ANALOG));
    }

    #[test]
    fn pause_disables_routing() {
        let mut e = Engine::new(cfg());
        e.handle(Event::Paused(true), 0);
        resync(&mut e, vec![win("w1", 100, CAP)], 0);
        e.handle(
            Event::Audio(audio(vec![st(1, 100, "mpv", ANALOG)], true)),
            0,
        );
        assert!(e.tick(0, &no_tree()).is_empty());
        assert_eq!(state(&e, 1), RouteState::Paused);
        e.handle(Event::Paused(false), 10);
        assert_eq!(strip(e.tick(10, &no_tree())), mv(1, HDMI));
    }

    #[test]
    fn app_rule_can_disable_override_and_pin() {
        let mut c = cfg();
        c.apps.push(AppRule {
            matcher: AppMatch {
                binary: Some("skype".into()),
                ..Default::default()
            },
            arbitration: None,
            pin_display: None,
            enabled: false,
        });
        c.apps.push(AppRule {
            matcher: AppMatch {
                binary: Some("mpv".into()),
                ..Default::default()
            },
            arbitration: None,
            pin_display: Some(CAP.into()),
            enabled: true,
        });
        let mut e = Engine::new(c);
        resync(
            &mut e,
            vec![
                win("a", 100, CAP),
                win("b", 200, LAPTOP),
                win("c", 300, LAPTOP),
            ],
            0,
        );
        e.handle(
            Event::Audio(audio(
                vec![
                    st(1, 100, "skype", ANALOG),
                    st(2, 200, "mpv", ANALOG),
                    st(3, 300, "other", HDMI),
                ],
                true,
            )),
            0,
        );
        let a = strip(e.tick(0, &no_tree()));
        assert_eq!(state(&e, 1), RouteState::Disabled);
        assert_eq!(
            state(&e, 3),
            RouteState::Moved,
            "unpinned app on the laptop goes to default"
        );
        assert!(
            a.contains(&Action::Move {
                stream: 2,
                sink: HDMI.into(),
                reason: String::new()
            }),
            "pinned to capture although its window is on the laptop"
        );
        assert!(a.contains(&Action::Move {
            stream: 3,
            sink: ANALOG.into(),
            reason: String::new()
        }));
        assert!(!a
            .iter()
            .any(|x| matches!(x, Action::Move { stream: 1, .. })));
    }

    #[test]
    fn per_app_strategy_overrides_global() {
        let mut c = cfg();
        c.general.arbitration = Arbitration::Focus;
        c.apps.push(AppRule {
            matcher: AppMatch {
                binary: Some("chrome".into()),
                ..Default::default()
            },
            arbitration: Some(Arbitration::Priority),
            pin_display: None,
            enabled: true,
        });
        let mut e = Engine::new(c);
        resync(
            &mut e,
            vec![win("music", 100, CAP), win("docs", 100, LAPTOP)],
            0,
        );
        e.handle(Event::WindowActivated("docs".into()), 0);
        e.handle(
            Event::Audio(audio(vec![st(1, 100, "chrome", ANALOG)], true)),
            0,
        );
        assert_eq!(strip(e.tick(0, &no_tree())), mv(1, HDMI));
    }

    #[test]
    fn restore_on_exit_moves_managed_streams_to_default() {
        let mut e = Engine::new(cfg());
        resync(&mut e, vec![win("w1", 100, CAP)], 0);
        e.handle(
            Event::Audio(audio(
                vec![st(1, 100, "mpv", ANALOG), st(2, 555, "other", HDMI)],
                true,
            )),
            0,
        );
        e.tick(0, &no_tree());
        e.handle(
            Event::Audio(audio(
                vec![st(1, 100, "mpv", HDMI), st(2, 555, "other", HDMI)],
                true,
            )),
            100,
        );
        e.tick(100, &no_tree());
        assert_eq!(
            strip(e.restore_actions()),
            mv(1, ANALOG),
            "unmanaged streams are left alone"
        );

        let mut c = cfg();
        c.general.restore_on_exit = false;
        e.handle(Event::Config(c), 200);
        assert!(e.restore_actions().is_empty());
    }

    #[test]
    fn vanished_streams_are_forgotten() {
        let mut e = Engine::new(cfg());
        resync(&mut e, vec![win("w1", 100, CAP)], 0);
        e.handle(
            Event::Audio(audio(vec![st(1, 100, "mpv", ANALOG)], true)),
            0,
        );
        e.tick(0, &no_tree());
        e.handle(Event::Audio(audio(vec![], true)), 100);
        e.tick(100, &no_tree());
        assert!(e.report().is_empty());
        assert!(e.restore_actions().is_empty());
        // a new stream reusing the id starts clean
        e.handle(
            Event::Audio(audio(vec![st(1, 100, "mpv", ANALOG)], true)),
            200,
        );
        assert_eq!(strip(e.tick(200, &no_tree())), mv(1, HDMI));
    }

    #[test]
    fn windows_without_pid_are_dropped() {
        let mut e = Engine::new(cfg());
        resync(&mut e, vec![win("x", -1, CAP), win("y", 0, CAP)], 0);
        assert_eq!(e.windows().count(), 0);
        e.handle(Event::WindowChanged(win("z", -1, CAP)), 1);
        assert_eq!(e.windows().count(), 0);
    }

    #[test]
    fn failed_move_is_retried_and_not_taken_for_manual() {
        let mut e = Engine::new(cfg());
        resync(&mut e, vec![win("w1", 100, CAP)], 0);
        e.handle(
            Event::Audio(audio(vec![st(1, 100, "mpv", ANALOG)], true)),
            0,
        );
        assert_eq!(strip(e.tick(0, &no_tree())), mv(1, HDMI));
        e.move_failed(1, 0, 1000);
        e.handle(
            Event::Audio(audio(vec![st(1, 100, "mpv", ANALOG)], true)),
            100,
        );
        assert_eq!(
            strip(e.tick(100, &no_tree())),
            mv(1, HDMI),
            "retried without waiting for a grace period"
        );
    }

    #[test]
    fn config_reload_reroutes() {
        let mut e = Engine::new(cfg());
        resync(&mut e, vec![win("w1", 100, REDMI)], 0);
        e.handle(
            Event::Audio(audio(vec![st(1, 100, "mpv", ANALOG)], true)),
            0,
        );
        assert!(e.tick(0, &no_tree()).is_empty());
        let mut c = cfg();
        c.displays[1].output = OutputCfg::Device(DeviceMatch {
            sink_name: Some(HDMI.into()),
            ..Default::default()
        });
        e.handle(Event::Config(c), 10);
        assert_eq!(strip(e.tick(10, &no_tree())), mv(1, HDMI));
    }

    fn audio_with_all(streams: Vec<Stream>) -> Audio {
        let mut a = audio(streams, true);
        a.sinks.push(Sink {
            name: ALL_SPEAKERS_SINK.into(),
            description: "ScreenFlow All Speakers".into(),
            nick: "ScreenFlow All Speakers".into(),
            product_name: None,
        });
        a
    }

    #[test]
    fn global_all_speakers_routes_all_streams_and_restores_on_off() {
        let mut e = Engine::new(cfg());
        resync(&mut e, vec![win("w1", 100, CAP)], 0);
        // Stream 1 has a window on CAP; stream 2 has no window at all.
        e.handle(
            Event::Audio(audio_with_all(vec![
                st(1, 100, "mpv", HDMI),
                st(2, 999, "daemon-sfx", ANALOG),
            ])),
            0,
        );
        e.handle(Event::AllSpeakers(true), 10);
        assert!(e.needs_all_speakers_sink());
        let acts = strip(e.tick(10, &no_tree()));
        assert_eq!(
            acts,
            vec![
                Action::Move {
                    stream: 1,
                    sink: ALL_SPEAKERS_SINK.into(),
                    reason: String::new(),
                },
                Action::Move {
                    stream: 2,
                    sink: ALL_SPEAKERS_SINK.into(),
                    reason: String::new(),
                },
            ]
        );

        // Once streams arrive on the combined sink, they report RouteState::AllSpeakers.
        e.handle(
            Event::Audio(audio_with_all(vec![
                st(1, 100, "mpv", ALL_SPEAKERS_SINK),
                st(2, 999, "daemon-sfx", ALL_SPEAKERS_SINK),
            ])),
            20,
        );
        assert!(e.tick(20, &no_tree()).is_empty());
        assert_eq!(e.report()[0].state, RouteState::AllSpeakers);
        assert_eq!(e.report()[1].state, RouteState::AllSpeakers);

        // Paused takes precedence over global all-speakers mode.
        e.handle(Event::Paused(true), 30);
        assert!(e.tick(30, &no_tree()).is_empty());
        assert_eq!(e.report()[0].state, RouteState::Paused);
        e.handle(Event::Paused(false), 40);
        let _ = e.tick(40, &no_tree());

        // Turning global all-speakers off restores per-display routing for stream 1.
        e.handle(Event::AllSpeakers(false), 50);
        assert!(!e.needs_all_speakers_sink());
        assert_eq!(strip(e.tick(50, &no_tree())), mv(1, HDMI));
    }

    #[test]
    fn display_output_all_routes_only_that_display() {
        let mut c = cfg();
        c.displays[1].output = OutputCfg::All; // REDMI -> all speakers
        let mut e = Engine::new(c);
        assert!(e.needs_all_speakers_sink());

        resync(
            &mut e,
            vec![win("w1", 100, REDMI), win("w2", 200, LAPTOP)],
            0,
        );
        e.handle(
            Event::Audio(audio_with_all(vec![
                st(1, 100, "mpv", ANALOG),
                st(2, 200, "vlc", ANALOG),
            ])),
            0,
        );
        assert_eq!(strip(e.tick(0, &no_tree())), mv(1, ALL_SPEAKERS_SINK));
    }
}
