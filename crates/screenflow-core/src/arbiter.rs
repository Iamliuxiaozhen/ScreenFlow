//! Choosing one target display for an application that may have windows on several displays.

use crate::config::{Arbitration, Config, OutputCfg};
use crate::model::{DisplayKey, Ms, Window};
use std::cmp::Reverse;
use std::collections::HashSet;

/// A window together with when it was last focused.
#[derive(Clone, Copy, Debug)]
pub struct View<'a> {
    pub window: &'a Window,
    /// 0 when the window has never been seen focused.
    pub last_active: Ms,
}

/// Instantaneous choice, before hysteresis.
pub fn pick(strategy: Arbitration, views: &[View<'_>], cfg: &Config) -> Option<DisplayKey> {
    match strategy {
        Arbitration::Focus => pick_focus(&pool(views)),
        Arbitration::Priority => pick_priority(&pool(views), cfg),
    }
}

/// Minimized windows are ignored unless every window is minimized.
fn pool<'a>(views: &[View<'a>]) -> Vec<View<'a>> {
    let visible: Vec<View<'a>> = views
        .iter()
        .copied()
        .filter(|v| !v.window.minimized)
        .collect();
    if visible.is_empty() {
        views.to_vec()
    } else {
        visible
    }
}

fn pick_focus(views: &[View<'_>]) -> Option<DisplayKey> {
    views
        .iter()
        .max_by_key(|v| (v.last_active, Reverse(v.window.id.as_str())))
        .map(|v| v.window.display.clone())
}

/// Only displays whose output is a concrete device compete. Highest priority wins, ties go
/// to the most recently focused window. If no window is on such a display, fall back to focus.
fn pick_priority(views: &[View<'_>], cfg: &Config) -> Option<DisplayKey> {
    let best = views
        .iter()
        .filter(|v| {
            matches!(
                cfg.output_for(&v.window.display),
                OutputCfg::Device(_) | OutputCfg::All
            )
        })
        .max_by_key(|v| {
            (
                cfg.priority_of(&v.window.display),
                v.last_active,
                Reverse(v.window.id.as_str()),
            )
        });
    match best {
        Some(v) => Some(v.window.display.clone()),
        None => pick_focus(views),
    }
}

/// Delays a switch of the held target so that quick focus changes do not bounce the audio.
#[derive(Clone, Debug, Default)]
pub struct Hold {
    held: Option<DisplayKey>,
    pending: Option<(DisplayKey, Ms)>,
}

impl Hold {
    pub fn held(&self) -> Option<&DisplayKey> {
        self.held.as_ref()
    }

    /// `valid` are the displays the application currently has windows on. If the held display
    /// is no longer among them there is nothing to hold on to, so the switch is immediate.
    pub fn update(
        &mut self,
        candidate: Option<DisplayKey>,
        valid: &HashSet<DisplayKey>,
        now: Ms,
        delay: Ms,
    ) -> Option<DisplayKey> {
        let Some(cand) = candidate else {
            return self.held.clone();
        };
        let Some(held) = self.held.clone() else {
            self.held = Some(cand);
            self.pending = None;
            return self.held.clone();
        };
        if cand == held {
            self.pending = None;
        } else if delay == 0 || !valid.contains(&held) {
            self.held = Some(cand);
            self.pending = None;
        } else {
            match &self.pending {
                Some((k, since)) if *k == cand => {
                    if now >= since.saturating_add(delay) {
                        self.held = Some(cand);
                        self.pending = None;
                    }
                }
                _ => self.pending = Some((cand, now)),
            }
        }
        self.held.clone()
    }

    /// When the pending switch (if any) becomes effective.
    pub fn deadline(&self, delay: Ms) -> Option<Ms> {
        self.pending
            .as_ref()
            .map(|(_, since)| since.saturating_add(delay))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{DeviceMatch, DisplayCfg};

    const CAP: &str = "HJW|HDMI TO USB|1";
    const REDMI: &str = "Xiaomi|Mi Monitor|1";
    const LAPTOP: &str = "eDP-1";

    fn cfg() -> Config {
        let dev = OutputCfg::Device(DeviceMatch {
            product_name: Some("HDMI TO USB".into()),
            ..Default::default()
        });
        Config {
            displays: vec![
                DisplayCfg {
                    id: CAP.into(),
                    label: None,
                    output: dev,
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

    fn w(id: &str, display: &str, minimized: bool) -> Window {
        Window {
            id: id.into(),
            pid: 1,
            class: String::new(),
            desktop_file: String::new(),
            display: display.into(),
            minimized,
        }
    }

    fn pick_with(strategy: Arbitration, ws: &[(Window, Ms)]) -> Option<DisplayKey> {
        let views: Vec<View> = ws
            .iter()
            .map(|(w, t)| View {
                window: w,
                last_active: *t,
            })
            .collect();
        pick(strategy, &views, &cfg())
    }

    #[test]
    fn focus_picks_most_recent() {
        let ws = [
            (w("a", CAP, false), 100),
            (w("b", REDMI, false), 200),
            (w("c", REDMI, false), 50),
        ];
        assert_eq!(pick_with(Arbitration::Focus, &ws), Some(REDMI.into()));
        let ws = [(w("a", CAP, false), 300), (w("b", REDMI, false), 200)];
        assert_eq!(pick_with(Arbitration::Focus, &ws), Some(CAP.into()));
    }

    #[test]
    fn priority_ignores_focus_when_device_display_present() {
        // Chrome: YouTube Music window on the capture screen, user is working on the other screen.
        let ws = [
            (w("music", CAP, false), 100),
            (w("docs", REDMI, false), 900),
        ];
        assert_eq!(pick_with(Arbitration::Priority, &ws), Some(CAP.into()));
    }

    #[test]
    fn priority_falls_back_to_focus_without_candidates() {
        let ws = [(w("a", LAPTOP, false), 100), (w("b", REDMI, false), 200)];
        assert_eq!(pick_with(Arbitration::Priority, &ws), Some(REDMI.into()));
    }

    #[test]
    fn priority_highest_wins_then_recency() {
        let mut c = cfg();
        c.displays.push(DisplayCfg {
            id: "spk".into(),
            label: None,
            output: OutputCfg::Device(DeviceMatch {
                product_name: Some("x".into()),
                ..Default::default()
            }),
            priority: 10,
        });
        let wa = w("a", CAP, false);
        let wb = w("b", "spk", false);
        let views = [
            View {
                window: &wa,
                last_active: 5,
            },
            View {
                window: &wb,
                last_active: 9,
            },
        ];
        assert_eq!(
            pick(Arbitration::Priority, &views, &c),
            Some("spk".into()),
            "tie goes to the newer window"
        );
        c.displays.last_mut().unwrap().priority = 20;
        let views = [
            View {
                window: &wa,
                last_active: 99,
            },
            View {
                window: &wb,
                last_active: 1,
            },
        ];
        assert_eq!(pick(Arbitration::Priority, &views, &c), Some("spk".into()));
    }

    #[test]
    fn minimized_windows_are_ignored_unless_all_are() {
        let ws = [(w("a", CAP, true), 900), (w("b", REDMI, false), 100)];
        assert_eq!(pick_with(Arbitration::Focus, &ws), Some(REDMI.into()));
        assert_eq!(pick_with(Arbitration::Priority, &ws), Some(REDMI.into()));
        let ws = [(w("a", CAP, true), 900), (w("b", REDMI, true), 100)];
        assert_eq!(pick_with(Arbitration::Focus, &ws), Some(CAP.into()));
    }

    #[test]
    fn deterministic_when_never_focused() {
        let ws = [(w("b", REDMI, false), 0), (w("a", CAP, false), 0)];
        assert_eq!(
            pick_with(Arbitration::Focus, &ws),
            Some(CAP.into()),
            "lowest id wins ties"
        );
        assert_eq!(pick_with(Arbitration::Focus, &[]), None);
    }

    fn set(keys: &[&str]) -> HashSet<DisplayKey> {
        keys.iter().map(|k| DisplayKey::from(*k)).collect()
    }

    #[test]
    fn hold_adopts_first_candidate_immediately() {
        let mut h = Hold::default();
        assert_eq!(
            h.update(Some(CAP.into()), &set(&[CAP]), 0, 400),
            Some(CAP.into())
        );
    }

    #[test]
    fn hold_delays_switch_until_stable() {
        let mut h = Hold::default();
        let both = set(&[CAP, REDMI]);
        h.update(Some(CAP.into()), &both, 0, 400);
        assert_eq!(
            h.update(Some(REDMI.into()), &both, 1000, 400),
            Some(CAP.into())
        );
        assert_eq!(h.deadline(400), Some(1400));
        assert_eq!(
            h.update(Some(REDMI.into()), &both, 1399, 400),
            Some(CAP.into())
        );
        assert_eq!(
            h.update(Some(REDMI.into()), &both, 1400, 400),
            Some(REDMI.into())
        );
        assert_eq!(h.deadline(400), None);
    }

    #[test]
    fn hold_flapping_resets_the_timer() {
        let mut h = Hold::default();
        let both = set(&[CAP, REDMI]);
        h.update(Some(CAP.into()), &both, 0, 400);
        h.update(Some(REDMI.into()), &both, 1000, 400);
        // focus jumps back before the delay elapsed
        assert_eq!(
            h.update(Some(CAP.into()), &both, 1200, 400),
            Some(CAP.into())
        );
        assert_eq!(h.deadline(400), None);
        // a new switch starts a fresh timer
        h.update(Some(REDMI.into()), &both, 1300, 400);
        assert_eq!(
            h.update(Some(REDMI.into()), &both, 1600, 400),
            Some(CAP.into())
        );
        assert_eq!(
            h.update(Some(REDMI.into()), &both, 1700, 400),
            Some(REDMI.into())
        );
    }

    #[test]
    fn hold_switches_immediately_when_held_display_is_gone() {
        let mut h = Hold::default();
        h.update(Some(CAP.into()), &set(&[CAP, REDMI]), 0, 400);
        assert_eq!(
            h.update(Some(REDMI.into()), &set(&[REDMI]), 10, 400),
            Some(REDMI.into())
        );
    }

    #[test]
    fn hold_zero_delay_and_no_candidate() {
        let mut h = Hold::default();
        let both = set(&[CAP, REDMI]);
        h.update(Some(CAP.into()), &both, 0, 0);
        assert_eq!(
            h.update(Some(REDMI.into()), &both, 1, 0),
            Some(REDMI.into())
        );
        assert_eq!(h.update(None, &both, 2, 0), Some(REDMI.into()));
    }
}
