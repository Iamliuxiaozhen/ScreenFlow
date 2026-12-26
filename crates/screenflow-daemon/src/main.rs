//! ScreenFlow background daemon (`screenflowd`).

mod ipc;
mod kwin;
mod log;
mod pactl;
mod proc;
mod tray;

use anyhow::{bail, Context, Result};
use ipc::{emit_state_changed, DaemonCmd, DaemonIpc, SharedSnapshot};
use proc::ProcFs;
use screenflow_core::{
    Action, Audio, Config, DaemonState, Engine, Event, MoveRecord, Ms, DBUS_PATH, DBUS_SERVICE,
};
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::signal::unix::{signal, SignalKind};
use tokio::sync::mpsc;
use tray::TrayAction;

struct Args {
    config_path: PathBuf,
    kwin_script: Option<PathBuf>,
    no_tray: bool,
    no_kwin: bool,
}

fn parse_args() -> Result<Args> {
    let mut config_path = Config::default_path();
    let mut kwin_script = None;
    let mut no_tray = false;
    let mut no_kwin = false;

    let mut it = std::env::args().skip(1);
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "-h" | "--help" => {
                println!(
                    "Usage: screenflowd [OPTIONS]\n\n\
                     Options:\n  \
                       --config <PATH>       Configuration file (default: ~/.config/screenflow/config.toml)\n  \
                       --kwin-script <PATH>  Explicit path to KWin main.js\n  \
                       --no-tray             Disable StatusNotifierItem system tray\n  \
                       --no-kwin             Do not load KWin window-tracking script\n  \
                       -V, --version         Print version\n  \
                       -h, --help            Print help"
                );
                std::process::exit(0);
            }
            "-V" | "--version" => {
                println!("screenflowd {}", env!("CARGO_PKG_VERSION"));
                std::process::exit(0);
            }
            "--config" => {
                let p = it.next().context("--config requires a path")?;
                config_path = PathBuf::from(p);
            }
            "--kwin-script" => {
                let p = it.next().context("--kwin-script requires a path")?;
                kwin_script = Some(PathBuf::from(p));
            }
            "--no-tray" => no_tray = true,
            "--no-kwin" => no_kwin = true,
            other => bail!("unknown option '{other}' (try --help)"),
        }
    }

    Ok(Args {
        config_path,
        kwin_script,
        no_tray,
        no_kwin,
    })
}

type FileStamp = Option<(SystemTime, u64)>;

fn file_stamp(path: &Path) -> FileStamp {
    let meta = std::fs::metadata(path).ok()?;
    Some((meta.modified().ok()?, meta.len()))
}

fn load_initial_config(path: &Path) -> (Config, FileStamp) {
    let stamp = file_stamp(path);
    match std::fs::read_to_string(path) {
        Ok(text) => match Config::parse(&text) {
            Ok(cfg) => {
                log::info(&format!("loaded config from {}", path.display()));
                (cfg, stamp)
            }
            Err(e) => {
                log::warn(&format!(
                    "invalid config at {} ({e}); starting with defaults",
                    path.display()
                ));
                (Config::default(), stamp)
            }
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            log::info(&format!(
                "no config at {} yet; running with defaults (run `screenflow discover --write` or open settings)",
                path.display()
            ));
            (Config::default(), None)
        }
        Err(e) => {
            log::warn(&format!(
                "cannot read {} ({e}); starting with defaults",
                path.display()
            ));
            (Config::default(), stamp)
        }
    }
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn sync_shared(
    shared: &Arc<RwLock<SharedSnapshot>>,
    engine: &Engine,
    audio: &Audio,
    all_speakers_ready: bool,
    kwin_script_loaded: bool,
    config_path: &Path,
    last_move: &Option<MoveRecord>,
) {
    if let Ok(mut guard) = shared.write() {
        guard.config = engine.config().clone();
        guard.state = DaemonState {
            paused: engine.is_paused(),
            all_speakers: engine.is_all_speakers(),
            all_speakers_ready,
            kwin_script_loaded,
            config_path: config_path.display().to_string(),
            displays: engine.displays().to_vec(),
            windows: engine.windows().cloned().collect(),
            audio: audio.clone(),
            reports: engine.report().to_vec(),
            last_move: last_move.clone(),
        };
    }
}

async fn update_tray(
    tray: &Option<tray::TrayHandle>,
    paused: bool,
    all_speakers: bool,
    kwin_ok: bool,
    last_move: &Option<MoveRecord>,
) {
    let Some(handle) = tray else { return };
    let status_line = if paused {
        "ScreenFlow: Paused".to_string()
    } else if all_speakers {
        "ScreenFlow: All Speakers".to_string()
    } else if !kwin_ok {
        "ScreenFlow: Waiting for KWin".to_string()
    } else {
        "ScreenFlow: Running".to_string()
    };
    let last_summary = last_move.as_ref().map(|m| m.summary.clone());
    let _ = handle
        .update(move |t| {
            t.paused = paused;
            t.all_speakers = all_speakers;
            t.status_line = status_line;
            t.last_move = last_summary;
        })
        .await;
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    let args = parse_args()?;
    let (initial_cfg, mut cfg_stamp) = load_initial_config(&args.config_path);

    let (cmd_tx, mut cmd_rx) = mpsc::unbounded_channel::<DaemonCmd>();
    let shared = Arc::new(RwLock::new(SharedSnapshot {
        config: initial_cfg.clone(),
        state: DaemonState {
            config_path: args.config_path.display().to_string(),
            ..DaemonState::default()
        },
    }));

    let ipc_service = DaemonIpc {
        shared: Arc::clone(&shared),
        config_path: args.config_path.clone(),
        tx: cmd_tx.clone(),
    };
    let conn = zbus::connection::Builder::session()
        .context("connect to session D-Bus")?
        .name(DBUS_SERVICE)
        .context("acquire D-Bus name")?
        .serve_at(DBUS_PATH, ipc_service)
        .context("serve D-Bus object")?
        .build()
        .await
        .with_context(|| {
            format!("claim {DBUS_SERVICE} on session D-Bus (is screenflowd already running?)")
        })?;

    let script_path = if args.no_kwin {
        None
    } else {
        let p = kwin::find_script(args.kwin_script);
        if p.is_none() {
            log::warn("KWin script main.js not found; window tracking disabled until installed");
        }
        p
    };

    let mut kwin_loaded = false;
    if let Some(ref sp) = script_path {
        match kwin::load(&conn, sp).await {
            Ok(()) => {
                kwin_loaded = true;
                log::info(&format!("loaded KWin script from {}", sp.display()));
            }
            Err(e) => log::warn(&format!("failed to load KWin script (will retry): {e}")),
        }
    }

    let tray_handle = if args.no_tray {
        None
    } else {
        let (tray_tx, mut tray_rx) = mpsc::unbounded_channel::<TrayAction>();
        let fwd = cmd_tx.clone();
        tokio::spawn(async move {
            while let Some(act) = tray_rx.recv().await {
                let cmd = match act {
                    TrayAction::SetPaused(p) => DaemonCmd::SetPaused(p),
                    TrayAction::SetAllSpeakers(on) => DaemonCmd::SetAllSpeakers(on),
                    TrayAction::Quit => DaemonCmd::Quit,
                };
                if fwd.send(cmd).is_err() {
                    break;
                }
            }
        });
        tray::spawn(tray_tx).await
    };

    let (audio_tx, mut audio_rx) = mpsc::unbounded_channel::<()>();
    tokio::spawn(pactl::watch(audio_tx));

    let epoch = Instant::now();
    let now_ms = || -> Ms { epoch.elapsed().as_millis() as Ms };

    let mut engine = Engine::new(initial_cfg);
    let mut combine = pactl::CombineManager::default();
    let mut audio = match pactl::snapshot().await {
        Ok(a) => {
            engine.handle(Event::Audio(a.clone()), now_ms());
            a
        }
        Err(e) => {
            log::warn(&format!("initial pactl snapshot failed: {e}"));
            Audio::default()
        }
    };
    if combine
        .reconcile(
            engine.needs_all_speakers_sink(),
            engine.is_all_speakers(),
            &audio,
            &engine.config().all_speakers,
        )
        .await
    {
        if let Ok(snap) = pactl::snapshot().await {
            audio = snap.clone();
            engine.handle(Event::Audio(snap), now_ms());
        }
    }
    let mut last_move: Option<MoveRecord> = None;

    sync_shared(
        &shared,
        &engine,
        &audio,
        combine.is_ready(&audio),
        kwin_loaded,
        &args.config_path,
        &last_move,
    );
    update_tray(
        &tray_handle,
        engine.is_paused(),
        engine.is_all_speakers(),
        kwin_loaded,
        &last_move,
    )
    .await;

    let mut sigint = signal(SignalKind::interrupt()).context("register SIGINT")?;
    let mut sigterm = signal(SignalKind::terminate()).context("register SIGTERM")?;
    let mut sighup = signal(SignalKind::hangup()).context("register SIGHUP")?;
    let mut poll_tick = tokio::time::interval(Duration::from_secs(2));
    poll_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

    loop {
        let cur = now_ms();
        let sleep_dur = engine
            .next_wakeup()
            .map(|due| Duration::from_millis(due.saturating_sub(cur)))
            .unwrap_or_else(|| Duration::from_secs(3600));
        let has_wakeup = engine.next_wakeup().is_some();

        let mut refresh_audio = false;
        let mut check_config = false;
        let mut retry_kwin = false;
        let mut dirty = false;

        tokio::select! {
            _ = sigint.recv() => break,
            _ = sigterm.recv() => break,
            _ = sighup.recv() => check_config = true,
            Some(cmd) = cmd_rx.recv() => {
                match cmd {
                    DaemonCmd::Engine(ev) => {
                        engine.handle(ev, now_ms());
                        dirty = true;
                    }
                    DaemonCmd::SetConfig(cfg) => {
                        cfg_stamp = file_stamp(&args.config_path);
                        engine.handle(Event::Config(cfg), now_ms());
                        dirty = true;
                    }
                    DaemonCmd::SetPaused(p) => {
                        engine.handle(Event::Paused(p), now_ms());
                        dirty = true;
                    }
                    DaemonCmd::SetAllSpeakers(on) => {
                        engine.handle(Event::AllSpeakers(on), now_ms());
                        dirty = true;
                    }
                    DaemonCmd::Quit => break,
                }
            }
            Some(()) = audio_rx.recv() => {
                // Drain queued burst notifications before taking one snapshot.
                while audio_rx.try_recv().is_ok() {}
                refresh_audio = true;
            }
            _ = poll_tick.tick() => {
                check_config = true;
                if !kwin_loaded && script_path.is_some() {
                    retry_kwin = true;
                }
            }
            _ = tokio::time::sleep(sleep_dur), if has_wakeup => {}
        }

        if retry_kwin {
            if let Some(ref sp) = script_path {
                if let Ok(()) = kwin::load(&conn, sp).await {
                    kwin_loaded = true;
                    dirty = true;
                    log::info("KWin script loaded on retry");
                }
            }
        }

        if check_config {
            let new_stamp = file_stamp(&args.config_path);
            if new_stamp != cfg_stamp {
                cfg_stamp = new_stamp;
                if let Ok(text) = std::fs::read_to_string(&args.config_path) {
                    match Config::parse(&text) {
                        Ok(cfg) => {
                            log::info(&format!(
                                "reloaded config from {}",
                                args.config_path.display()
                            ));
                            engine.handle(Event::Config(cfg), now_ms());
                            dirty = true;
                        }
                        Err(e) => {
                            log::warn(&format!(
                                "ignoring invalid config reload from {}: {e}",
                                args.config_path.display()
                            ));
                        }
                    }
                }
            }
        }

        if refresh_audio {
            match pactl::snapshot().await {
                Ok(snap) => {
                    if snap != audio {
                        audio = snap.clone();
                        dirty = true;
                    }
                    engine.handle(Event::Audio(snap), now_ms());
                }
                Err(e) => log::warn(&format!("pactl snapshot failed: {e}")),
            }
        }

        if combine
            .reconcile(
                engine.needs_all_speakers_sink(),
                engine.is_all_speakers(),
                &audio,
                &engine.config().all_speakers,
            )
            .await
        {
            dirty = true;
            if let Ok(snap) = pactl::snapshot().await {
                audio = snap.clone();
                engine.handle(Event::Audio(snap), now_ms());
            }
        }

        let due_now = engine.next_wakeup().is_some_and(|d| now_ms() >= d);
        if due_now {
            let actions = engine.tick(now_ms(), &ProcFs);
            dirty = true;
            let mut moved_any = false;
            for act in actions {
                match act {
                    Action::Move {
                        stream,
                        sink,
                        reason,
                    } => match pactl::move_stream(stream, &sink).await {
                        Ok(()) => {
                            log::info(&format!("moved stream #{stream}: {reason}"));
                            last_move = Some(MoveRecord {
                                unix_secs: unix_now(),
                                stream,
                                sink,
                                summary: reason,
                            });
                            moved_any = true;
                        }
                        Err(e) => {
                            log::warn(&format!("move stream #{stream} -> {sink} failed: {e}"));
                            engine.move_failed(stream, now_ms(), 1000);
                        }
                    },
                }
            }
            if moved_any {
                if let Ok(snap) = pactl::snapshot().await {
                    audio = snap.clone();
                    engine.handle(Event::Audio(snap), now_ms());
                    let _ = engine.tick(now_ms(), &ProcFs);
                }
            }
        }

        if dirty {
            sync_shared(
                &shared,
                &engine,
                &audio,
                combine.is_ready(&audio),
                kwin_loaded,
                &args.config_path,
                &last_move,
            );
            update_tray(
                &tray_handle,
                engine.is_paused(),
                engine.is_all_speakers(),
                kwin_loaded,
                &last_move,
            )
            .await;
            emit_state_changed(&conn).await;
        }
    }

    log::info("shutting down screenflowd");
    if let Ok(snap) = pactl::snapshot().await {
        audio = snap.clone();
        engine.handle(Event::Audio(snap), now_ms());
    }
    combine.shutdown(&audio).await;
    if let Ok(snap) = pactl::snapshot().await {
        engine.handle(Event::Audio(snap), now_ms());
    }
    for act in engine.restore_actions() {
        let Action::Move {
            stream,
            sink,
            reason,
        } = act;
        if let Err(e) = pactl::move_stream(stream, &sink).await {
            log::warn(&format!("restore stream #{stream} -> {sink} failed: {e}"));
        } else {
            log::info(&format!("restored stream #{stream}: {reason}"));
        }
    }
    if kwin_loaded {
        match kwin::unload(&conn).await {
            Ok(_) => log::info("unloaded KWin script"),
            Err(e) => log::warn(&format!("failed to unload KWin script: {e}")),
        }
    }
    Ok(())
}
