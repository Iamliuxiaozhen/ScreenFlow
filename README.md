# ScreenFlow

**Per-display, single-application audio routing for KDE Plasma 6 (Wayland) and PipeWire.**

Drag an application window onto a specific monitor (such as an HDMI capture card routed to a second PC, or an external speaker-equipped display) and **only that application's audio stream** automatically follows it to the display's bound audio output — **without changing your system's global default audio device**.

---

## Features

- **Per-Application Stream Routing**: Moves individual PipeWire/PulseAudio playback streams (`pactl move-sink-input`), leaving system notifications and apps on other monitors on your default speakers/headphones.
- **Simultaneous All-Speakers Output**: Toggle a global **Use All Speakers** switch (tray, UI, or `screenflow all-speakers`) or bind any individual display to `output = { kind = "all" }`. Dynamically manages a PipeWire `module-combine-sink` (`screenflow_all_speakers`) on demand, adapts to hot-plugged devices, supports custom device selection, and cleans up automatically on disable or exit.
- **Parent-Process Tree Matching**: Automatically walks `/proc/<pid>/stat` PPID chains so multi-process apps (such as Chromium/Electron `AudioService` utility child processes) match their main window PID reliably.
- **Two Multi-Window Arbitration Strategies** (selectable globally and per-app):
  - **A (`focus`)**: Follows the most recently focused window of the application, with configurable focus hysteresis (`focus_hysteresis_ms`, default `400 ms`) so quick `Alt+Tab` glances don't bounce audio back and forth.
  - **B (`priority`)**: Displays bound to concrete audio devices compete by priority (`priority`, larger wins). Ideal when keeping a media window (e.g. YouTube Music) on a capture/TV display while browsing in other windows of the same browser on your main monitor.
- **Hardware Auto-Discovery (`screenflow discover`)**: Matches KWin's `output.model` against PipeWire/ALSA port `device.product.name` / `node.nick` to generate `~/.config/screenflow/config.toml` automatically.
- **Live Diagnostics (`screenflow doctor`)**: Verifies D-Bus, KWin script status, EDID serial stability, and active card profiles (including exact `pactl set-card-profile` hints when dual-HDMI codecs share mutually exclusive profiles).
- **Zero `kwinrc` Pollution**: `screenflowd` loads and unloads its ultra-thin KWin script dynamically over `/Scripting` in user space and optionally restores managed streams to the default sink on clean exit.
- **Lightweight Tray + On-Demand Slint UI**: `screenflowd` holds a lightweight `ksni` (StatusNotifierItem) tray icon; `screenflow-ui` launches only when you open Settings and exits cleanly when closed.

---

## Quick Start

### 1. Build `.deb` Packages

```bash
dpkg-buildpackage -us -uc -b
sudo apt install ../screenflow_0.1.0_amd64.deb ../screenflow-ui_0.1.0_amd64.deb
```

Two packages are produced:
- `screenflow`: `screenflowd` daemon, `screenflow` CLI, KWin script, `systemd --user` service, manpages (pure MIT + permissive dependencies, no Slint).
- `screenflow-ui`: `screenflow-ui` graphical settings app and `.desktop` entry.

### 2. Enable User Service & Auto-Discover Displays

```bash
systemctl --user enable --now screenflow.service
screenflow discover --write
screenflow status
```

Or click the **ScreenFlow** tray icon → **Settings…** (or run `screenflow-ui`) to configure each monitor visually.

---

## CLI Reference

```bash
screenflow status              # Show displays, configured outputs, and live stream states
screenflow discover            # Preview auto-matched config.toml for connected monitors
screenflow discover --write    # Save discovered configuration (~/.config/screenflow/config.toml)
screenflow doctor              # Diagnose KWin script, sinks, and sound-card profiles
screenflow pause               # Temporarily pause automatic routing
screenflow resume              # Resume automatic routing
screenflow all-speakers [on|off|toggle]  # Simultaneous output to all speakers
```

---

## Configuration (`~/.config/screenflow/config.toml`)

```toml
version = 1

[general]
arbitration = "focus"          # "focus" | "priority"
focus_hysteresis_ms = 400      # Delay before focus switches move audio (strategy A)
settle_ms = 250                # Window drag / event debounce
min_move_interval_ms = 1000    # Cooldown between two moves of the same stream
manual_grace_ms = 5000         # Respect manual moves in pavucontrol / system mixer
restore_on_exit = true         # Return managed streams to default sink when daemon exits

[[display]]
id = "HJW|HDMI TO USB|1"
label = "Capture Card"
output = { kind = "device", product_name = "HDMI TO USB" }
priority = 10

[[display]]
id = "Xiaomi Corporation|Mi Monitor|6732100024978"
label = "Center Monitor"
output = { kind = "keep" }     # Leave streams unchanged on this screen

[[display]]
id = "eDP-1"
label = "Laptop Display"
output = { kind = "default" }  # Return streams to system default sink when dragged back

[[app]]
match = { binary = "chrome" }
arbitration = "priority"
enabled = true
```

### Display Output Modes

| `output.kind` | Behavior |
|---|---|
| `keep` | Do not modify the application's audio output when its window is on this display |
| `default` | Route the application's audio stream back to the current system default sink |
| `all` | Route to the dynamically managed `screenflow_all_speakers` combined sink |
| `device` | Route to the sink matching `product_name` (or `sink_name`), resolved live on every move |

---

## Known Boundaries & Notes

1. **Process-Level PipeWire Streams**: PipeWire streams carry process IDs (`application.process.id`), not window IDs. Single-window apps (`mpv`, games, standalone players) and separate-process browser profiles (`--user-data-dir=...`) route per window independently; multi-window apps sharing a single process follow your chosen arbitration strategy (`focus` or `priority`).
2. **Dual-HDMI Card Profiles**: Some GPUs allow only one HDMI audio PCM active at a time in standard ALSA profiles (`output:hdmi-stereo` vs `output:hdmi-stereo-extra1`). v1 intentionally does not auto-switch card profiles (avoiding global audio dropouts); `screenflow doctor` and `screenflow-ui` pinpoint the exact profile if a configured HDMI sink is inactive.
3. **WirePlumber Stream Memory**: WirePlumber remembers per-application stream targets in `~/.local/state/wireplumber/stream-properties`. When an app restarts, it may briefly start on its last sink before `screenflowd` immediately routes the new stream; moving a stream back to `default` clears WirePlumber's pinned target.

---

## Development

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

## License

All ScreenFlow source code is licensed under the [MIT License](LICENSE).
`screenflow-ui` links the Slint UI framework under the **Slint Royalty-free Desktop, Mobile, and Web Applications License, Version 2.0**; see [THIRD-PARTY-NOTICES.md](THIRD-PARTY-NOTICES.md).
