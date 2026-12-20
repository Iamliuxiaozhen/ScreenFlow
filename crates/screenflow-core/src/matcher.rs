//! Map an audio stream to the process that owns a set of windows.

use crate::model::{Stream, Window};
use std::collections::{BTreeSet, HashMap};

/// Parent-process lookup. The daemon reads `/proc`; tests use [`FakeProcTree`].
pub trait ProcTree {
    fn parent(&self, pid: i32) -> Option<i32>;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MatchKind {
    /// The stream's PID, or one of its ancestors, is a window PID.
    Pid,
    /// Fallback on binary / desktop file / class names.
    Name,
}

const MAX_DEPTH: usize = 32;

/// Returns the window-group PID the stream belongs to.
///
/// Chromium plays audio from a child process (`--utility-sub-type=audio.mojom.AudioService`)
/// while its windows belong to the main process, so a plain PID comparison is not enough:
/// the parent chain has to be followed.
pub fn match_stream(
    stream: &Stream,
    windows: &[Window],
    tree: &dyn ProcTree,
) -> Option<(i32, MatchKind)> {
    let window_pids: BTreeSet<i32> = windows
        .iter()
        .filter(|w| w.pid > 0)
        .map(|w| w.pid)
        .collect();
    if window_pids.is_empty() {
        return None;
    }

    if let Some(mut pid) = stream.pid.filter(|p| *p > 1) {
        for _ in 0..MAX_DEPTH {
            if window_pids.contains(&pid) {
                return Some((pid, MatchKind::Pid));
            }
            match tree.parent(pid) {
                Some(p) if p > 1 && p != pid => pid = p,
                _ => break,
            }
        }
    }

    // Name fallback. Ambiguity (several different processes) means we do not guess.
    let names = [norm(&stream.binary), norm(&stream.app_name)];
    let mut hits = BTreeSet::new();
    for w in windows.iter().filter(|w| w.pid > 0) {
        let mut candidates = vec![norm(&w.class), norm(&w.desktop_file)];
        if let Some(last) = w.desktop_file.rsplit('.').next() {
            candidates.push(norm(last));
        }
        if names
            .iter()
            .any(|n| !n.is_empty() && candidates.contains(n))
        {
            hits.insert(w.pid);
        }
    }
    if hits.len() == 1 {
        return hits.into_iter().next().map(|p| (p, MatchKind::Name));
    }
    None
}

fn norm(s: &str) -> String {
    s.chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect::<String>()
        .to_ascii_lowercase()
}

/// In-memory process tree for tests and for the engine's unit tests.
#[derive(Default, Clone, Debug)]
pub struct FakeProcTree(pub HashMap<i32, i32>);

impl FakeProcTree {
    pub fn with(pairs: &[(i32, i32)]) -> Self {
        FakeProcTree(pairs.iter().copied().collect())
    }
}

impl ProcTree for FakeProcTree {
    fn parent(&self, pid: i32) -> Option<i32> {
        self.0.get(&pid).copied()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn win(pid: i32, class: &str, desktop: &str) -> Window {
        Window {
            id: format!("w{pid}{class}"),
            pid,
            class: class.into(),
            desktop_file: desktop.into(),
            display: "d".into(),
            minimized: false,
        }
    }

    fn stream(pid: Option<i32>, binary: &str, app: &str) -> Stream {
        Stream {
            id: 1,
            pid,
            app_name: app.into(),
            binary: binary.into(),
            sink: "s".into(),
        }
    }

    #[test]
    fn direct_pid() {
        let w = [win(100, "mpv", "mpv")];
        let m = match_stream(
            &stream(Some(100), "mpv", "mpv"),
            &w,
            &FakeProcTree::default(),
        );
        assert_eq!(m, Some((100, MatchKind::Pid)));
    }

    #[test]
    fn chrome_audio_service_child() {
        // Measured on the target machine: window pid 23048, stream pid 24100 (AudioService), ppid 23048.
        let w = [win(23048, "google-chrome", "google-chrome")];
        let tree = FakeProcTree::with(&[(24100, 23048), (23048, 3942), (3942, 1)]);
        let m = match_stream(&stream(Some(24100), "chrome", "Google Chrome"), &w, &tree);
        assert_eq!(m, Some((23048, MatchKind::Pid)));
    }

    #[test]
    fn grandchild_and_depth_limit() {
        let w = [win(10, "a", "a")];
        let tree = FakeProcTree::with(&[(30, 20), (20, 10)]);
        assert_eq!(
            match_stream(&stream(Some(30), "x", "x"), &w, &tree),
            Some((10, MatchKind::Pid))
        );
        // a cycle must not loop forever
        let cyc = FakeProcTree::with(&[(30, 20), (20, 30)]);
        assert_eq!(
            match_stream(&stream(Some(30), "zzz", "zzz"), &w, &cyc),
            None
        );
    }

    #[test]
    fn unrelated_pid_without_name_hit() {
        let w = [win(10, "konsole", "org.kde.konsole")];
        let tree = FakeProcTree::with(&[(99, 1)]);
        assert_eq!(
            match_stream(&stream(Some(99), "firefox", "Firefox"), &w, &tree),
            None
        );
    }

    #[test]
    fn name_fallback_when_pid_is_unusable() {
        // e.g. sandboxed app whose pid lives in another namespace
        let w = [win(10, "org.kde.konsole", "org.kde.konsole")];
        let tree = FakeProcTree::default();
        let m = match_stream(&stream(Some(5), "konsole", "Konsole"), &w, &tree);
        assert_eq!(m, Some((10, MatchKind::Name)));
        let m = match_stream(&stream(None, "konsole", ""), &w, &tree);
        assert_eq!(m, Some((10, MatchKind::Name)));
    }

    #[test]
    fn ambiguous_name_is_not_guessed() {
        let w = [win(10, "vlc", "vlc"), win(11, "vlc", "vlc")];
        let m = match_stream(&stream(Some(5), "vlc", "VLC"), &w, &FakeProcTree::default());
        assert_eq!(m, None);
    }

    #[test]
    fn ignores_windows_without_pid() {
        let w = [win(-1, "", ""), win(0, "", "")];
        assert_eq!(
            match_stream(&stream(Some(1), "x", "x"), &w, &FakeProcTree::default()),
            None
        );
    }
}
