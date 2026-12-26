//! ScreenFlow Slint UI (`screenflow-ui`).
//!
//! Spawned on demand from the tray or desktop launcher; exits cleanly when the window closes.

mod viewmodel;

use anyhow::{Context, Result};
use futures_util::StreamExt;
use screenflow_core::{
    AllSpeakersMode, Arbitration, Config, DaemonState, DBUS_INTERFACE, DBUS_PATH, DBUS_SERVICE,
};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::mpsc;
use viewmodel::{
    build_app_rule_views, build_display_views, build_pin_options, build_speaker_device_views,
    build_stream_views, merge_discovered_displays, parse_rule_input, set_all_speakers_mode,
    set_display_output, set_display_priority, toggle_speaker_member, DisplayView,
    SpeakerDeviceView,
};

slint::include_modules!();

enum BackendReq {
    Refresh,
    SaveConfig(Config),
    SetPaused(bool),
    SetAllSpeakers(bool),
}

enum BackendUpdate {
    Snapshot {
        online: bool,
        state: Box<DaemonState>,
        config: Config,
    },
    Feedback {
        text: String,
        is_error: bool,
    },
}

struct UiController {
    online: bool,
    state: DaemonState,
    config: Config,
    display_views: Vec<DisplayView>,
    speaker_views: Vec<SpeakerDeviceView>,
    pin_options: Vec<(Option<String>, String)>,
}

fn load_local_config() -> Config {
    let path = Config::default_path();
    std::fs::read_to_string(&path)
        .ok()
        .and_then(|t| Config::parse(&t).ok())
        .unwrap_or_default()
}

fn save_local_config(path: &Path, cfg: &Config) -> Result<()> {
    cfg.validate()?;
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension("toml.tmp");
    std::fs::write(&tmp, cfg.to_toml())?;
    std::fs::rename(&tmp, path)?;
    Ok(())
}

async fn fetch_daemon(conn: &zbus::Connection) -> Result<(DaemonState, Config)> {
    let s_reply = conn
        .call_method(
            Some(DBUS_SERVICE),
            DBUS_PATH,
            Some(DBUS_INTERFACE),
            "GetState",
            &(),
        )
        .await?;
    let s_raw: String = s_reply.body().deserialize()?;
    let state: DaemonState = serde_json::from_str(&s_raw).context("decode DaemonState")?;

    let c_reply = conn
        .call_method(
            Some(DBUS_SERVICE),
            DBUS_PATH,
            Some(DBUS_INTERFACE),
            "GetConfig",
            &(),
        )
        .await?;
    let c_raw: String = c_reply.body().deserialize()?;
    let cfg = Config::parse(&c_raw).unwrap_or_default();
    Ok((state, cfg))
}

async fn snapshot_from(conn: Option<&zbus::Connection>) -> BackendUpdate {
    if let Some(c) = conn {
        if let Ok((state, config)) = fetch_daemon(c).await {
            return BackendUpdate::Snapshot {
                online: true,
                state: Box::new(state),
                config,
            };
        }
    }
    BackendUpdate::Snapshot {
        online: false,
        state: Box::new(DaemonState {
            config_path: Config::default_path().display().to_string(),
            ..DaemonState::default()
        }),
        config: load_local_config(),
    }
}

async fn backend_loop(
    mut rx: mpsc::UnboundedReceiver<BackendReq>,
    push: impl Fn(BackendUpdate) + Send + 'static,
) {
    let conn = zbus::Connection::session().await.ok();
    push(snapshot_from(conn.as_ref()).await);

    let mut sig_stream = if let Some(ref c) = conn {
        let rule = zbus::MatchRule::builder()
            .msg_type(zbus::message::Type::Signal)
            .sender(DBUS_SERVICE)
            .ok()
            .and_then(|b| b.interface(DBUS_INTERFACE).ok())
            .and_then(|b| b.path(DBUS_PATH).ok())
            .and_then(|b| b.member("StateChanged").ok())
            .map(|b| b.build());
        match rule {
            Some(r) => zbus::MessageStream::for_match_rule(r, c, Some(32))
                .await
                .ok(),
            None => None,
        }
    } else {
        None
    };

    let mut retry_tick = tokio::time::interval(Duration::from_secs(3));
    retry_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

    loop {
        tokio::select! {
            Some(req) = rx.recv() => {
                match req {
                    BackendReq::Refresh => {
                        push(snapshot_from(conn.as_ref()).await);
                    }
                    BackendReq::SaveConfig(cfg) => {
                        if let Err(e) = cfg.validate() {
                            push(BackendUpdate::Feedback {
                                text: format!("配置校验未通过: {e}"),
                                is_error: true,
                            });
                            continue;
                        }
                        let toml_text = cfg.to_toml();
                        let saved_via_daemon = if let Some(ref c) = conn {
                            c.call_method(
                                Some(DBUS_SERVICE),
                                DBUS_PATH,
                                Some(DBUS_INTERFACE),
                                "SetConfig",
                                &(toml_text.as_str(),),
                            )
                            .await
                            .is_ok()
                        } else {
                            false
                        };
                        if saved_via_daemon {
                            push(BackendUpdate::Feedback {
                                text: "已保存并实时应用至 screenflowd".into(),
                                is_error: false,
                            });
                            push(snapshot_from(conn.as_ref()).await);
                        } else {
                            match save_local_config(&Config::default_path(), &cfg) {
                                Ok(()) => {
                                    push(BackendUpdate::Feedback {
                                        text: "已写入本地配置文件（screenflowd 启动后生效）".into(),
                                        is_error: false,
                                    });
                                    push(BackendUpdate::Snapshot {
                                        online: false,
                                        state: Box::new(DaemonState {
                                            config_path: Config::default_path().display().to_string(),
                                            ..DaemonState::default()
                                        }),
                                        config: cfg,
                                    });
                                }
                                Err(e) => push(BackendUpdate::Feedback {
                                    text: format!("保存配置失败: {e}"),
                                    is_error: true,
                                }),
                            }
                        }
                    }
                    BackendReq::SetPaused(paused) => {
                        if let Some(ref c) = conn {
                            if let Err(e) = c
                                .call_method(
                                    Some(DBUS_SERVICE),
                                    DBUS_PATH,
                                    Some(DBUS_INTERFACE),
                                    "SetPaused",
                                    &(paused,),
                                )
                                .await
                            {
                                push(BackendUpdate::Feedback {
                                    text: format!("切换暂停状态失败: {e}"),
                                    is_error: true,
                                });
                            } else {
                                push(snapshot_from(conn.as_ref()).await);
                            }
                        }
                    }
                    BackendReq::SetAllSpeakers(enabled) => {
                        if let Some(ref c) = conn {
                            if let Err(e) = c
                                .call_method(
                                    Some(DBUS_SERVICE),
                                    DBUS_PATH,
                                    Some(DBUS_INTERFACE),
                                    "SetAllSpeakers",
                                    &(enabled,),
                                )
                                .await
                            {
                                push(BackendUpdate::Feedback {
                                    text: format!("切换全部扬声器模式失败: {e}"),
                                    is_error: true,
                                });
                            } else {
                                push(snapshot_from(conn.as_ref()).await);
                            }
                        }
                    }
                }
            }
            Some(_) = async {
                match sig_stream.as_mut() {
                    Some(s) => s.next().await,
                    None => std::future::pending().await,
                }
            } => {
                push(snapshot_from(conn.as_ref()).await);
            }
            _ = retry_tick.tick() => {
                push(snapshot_from(conn.as_ref()).await);
            }
        }
    }
}

fn apply_to_window(win: &MainWindow, ctrl: &mut UiController) {
    win.set_daemon_online(ctrl.online);
    win.set_paused(ctrl.state.paused);
    win.set_all_speakers(ctrl.state.all_speakers);
    win.set_all_speakers_ready(ctrl.state.all_speakers_ready);
    win.set_all_speakers_mode_index(match ctrl.config.all_speakers.mode {
        AllSpeakersMode::Auto => 0,
        AllSpeakersMode::Selected => 1,
    });
    ctrl.speaker_views = build_speaker_device_views(&ctrl.state, &ctrl.config);
    let speaker_rows: Vec<SpeakerDeviceRow> = ctrl
        .speaker_views
        .iter()
        .map(|s| SpeakerDeviceRow {
            sink_name: s.sink_name.as_str().into(),
            label: s.label.as_str().into(),
            checked: s.checked,
        })
        .collect();
    win.set_speaker_devices(ModelRc::new(VecModel::from(speaker_rows)));

    let status = if !ctrl.online {
        "未连接 screenflowd"
    } else if ctrl.state.paused {
        "已暂停自动路由"
    } else if ctrl.state.all_speakers {
        "全部扬声器同时输出"
    } else if !ctrl.state.kwin_script_loaded {
        "运行中 (等待 KWin 脚本)"
    } else {
        "运行中"
    };
    win.set_status_text(status.into());
    win.set_default_sink_text(
        ctrl.state
            .audio
            .default_sink
            .as_deref()
            .and_then(|s| s.rsplit('.').next())
            .unwrap_or("-")
            .into(),
    );
    win.set_last_move_text(
        ctrl.state
            .last_move
            .as_ref()
            .map(|m| format!("最近迁移: {}", m.summary))
            .unwrap_or_else(|| "尚无迁移记录".into())
            .into(),
    );

    ctrl.display_views = build_display_views(&ctrl.state, &ctrl.config);
    let display_rows: Vec<DisplayRow> = ctrl
        .display_views
        .iter()
        .map(|d| {
            let opts: Vec<SharedString> = d
                .choices
                .iter()
                .map(|c| SharedString::from(c.label.as_str()))
                .collect();
            DisplayRow {
                id: d.id.as_str().into(),
                title: d.title.as_str().into(),
                subtitle: d.subtitle.as_str().into(),
                position_tag: d.position_tag.as_str().into(),
                notice: d.notice.as_str().into(),
                notice_kind: d.notice_kind,
                options: ModelRc::new(VecModel::from(opts)),
                selected_index: d.selected_index as i32,
                priority: d.priority,
                is_device: d.is_device,
                active_streams: d.active_streams,
            }
        })
        .collect();
    win.set_displays(ModelRc::new(VecModel::from(display_rows)));

    let stream_rows: Vec<StreamRow> = build_stream_views(&ctrl.state)
        .into_iter()
        .map(|s| StreamRow {
            title: s.title.into(),
            detail: s.detail.into(),
            state_badge: s.badge.into(),
            state_kind: s.kind,
        })
        .collect();
    win.set_streams(ModelRc::new(VecModel::from(stream_rows)));

    ctrl.pin_options = build_pin_options(&ctrl.config);
    let pin_labels: Vec<SharedString> = ctrl
        .pin_options
        .iter()
        .map(|(_, l)| SharedString::from(l.as_str()))
        .collect();
    win.set_pin_display_options(ModelRc::new(VecModel::from(pin_labels)));

    let rule_rows: Vec<AppRuleRow> = build_app_rule_views(&ctrl.config, &ctrl.pin_options)
        .into_iter()
        .map(|r| AppRuleRow {
            target: r.target.into(),
            enabled: r.enabled,
            strategy_index: r.strategy_index,
            pin_index: r.pin_index,
        })
        .collect();
    win.set_app_rules(ModelRc::new(VecModel::from(rule_rows)));

    let g = &ctrl.config.general;
    win.set_global_arbitration_index(match g.arbitration {
        Arbitration::Focus => 0,
        Arbitration::Priority => 1,
    });
    win.set_focus_hysteresis_ms(g.focus_hysteresis_ms as i32);
    win.set_settle_ms(g.settle_ms as i32);
    win.set_min_move_interval_ms(g.min_move_interval_ms as i32);
    win.set_manual_grace_ms(g.manual_grace_ms as i32);
    win.set_restore_on_exit(g.restore_on_exit);
}

fn main() -> Result<()> {
    if let Some(arg) = std::env::args().nth(1) {
        match arg.as_str() {
            "-h" | "--help" => {
                println!("Usage: screenflow-ui\nGraphical settings interface for ScreenFlow.");
                return Ok(());
            }
            "-V" | "--version" => {
                println!("screenflow-ui {}", env!("CARGO_PKG_VERSION"));
                return Ok(());
            }
            other => anyhow::bail!("unknown option '{other}' (try --help)"),
        }
    }

    let win = MainWindow::new().context("initialize Slint MainWindow")?;
    let ctrl = Arc::new(Mutex::new(UiController {
        online: false,
        state: DaemonState::default(),
        config: load_local_config(),
        display_views: Vec::new(),
        speaker_views: Vec::new(),
        pin_options: Vec::new(),
    }));
    apply_to_window(&win, &mut ctrl.lock().expect("controller lock"));

    let (tx, rx) = mpsc::unbounded_channel::<BackendReq>();

    {
        let ctrl = Arc::clone(&ctrl);
        let tx = tx.clone();
        win.on_toggle_paused(move || {
            let next = !ctrl.lock().expect("controller lock").state.paused;
            let _ = tx.send(BackendReq::SetPaused(next));
        });
    }

    {
        let ctrl = Arc::clone(&ctrl);
        let tx = tx.clone();
        win.on_toggle_all_speakers(move || {
            let next = !ctrl.lock().expect("controller lock").state.all_speakers;
            let _ = tx.send(BackendReq::SetAllSpeakers(next));
        });
    }

    {
        let ctrl = Arc::clone(&ctrl);
        let tx = tx.clone();
        let weak = win.as_weak();
        win.on_all_speakers_mode_changed(move |mode_idx| {
            let mut guard = ctrl.lock().expect("controller lock");
            let mode = if mode_idx == 1 {
                AllSpeakersMode::Selected
            } else {
                AllSpeakersMode::Auto
            };
            let state = guard.state.clone();
            set_all_speakers_mode(&mut guard.config, &state, mode);
            let cfg = guard.config.clone();
            if let Some(w) = weak.upgrade() {
                apply_to_window(&w, &mut guard);
            }
            let _ = tx.send(BackendReq::SaveConfig(cfg));
        });
    }

    {
        let ctrl = Arc::clone(&ctrl);
        let tx = tx.clone();
        let weak = win.as_weak();
        win.on_speaker_device_toggled(move |row, checked| {
            let mut guard = ctrl.lock().expect("controller lock");
            let Some(dev) = guard.speaker_views.get(row as usize).cloned() else {
                return;
            };
            let state = guard.state.clone();
            toggle_speaker_member(&mut guard.config, &state, &dev.sink_name, checked);
            let cfg = guard.config.clone();
            if let Some(w) = weak.upgrade() {
                apply_to_window(&w, &mut guard);
            }
            let _ = tx.send(BackendReq::SaveConfig(cfg));
        });
    }

    {
        let tx = tx.clone();
        win.on_refresh_now(move || {
            let _ = tx.send(BackendReq::Refresh);
        });
    }

    {
        let ctrl = Arc::clone(&ctrl);
        let tx = tx.clone();
        let weak = win.as_weak();
        win.on_auto_discover(move || {
            let mut guard = ctrl.lock().expect("controller lock");
            let state = guard.state.clone();
            merge_discovered_displays(&mut guard.config, &state);
            let cfg = guard.config.clone();
            if let Some(w) = weak.upgrade() {
                apply_to_window(&w, &mut guard);
            }
            let _ = tx.send(BackendReq::SaveConfig(cfg));
        });
    }

    {
        let ctrl = Arc::clone(&ctrl);
        let tx = tx.clone();
        let weak = win.as_weak();
        win.on_display_output_changed(move |row, opt_idx| {
            let mut guard = ctrl.lock().expect("controller lock");
            let Some(dv) = guard.display_views.get(row as usize).cloned() else {
                return;
            };
            let Some(choice) = dv.choices.get(opt_idx as usize).cloned() else {
                return;
            };
            let default_label = Some(dv.title.clone());
            set_display_output(&mut guard.config, &dv.id, default_label, choice.output);
            let cfg = guard.config.clone();
            if let Some(w) = weak.upgrade() {
                apply_to_window(&w, &mut guard);
            }
            let _ = tx.send(BackendReq::SaveConfig(cfg));
        });
    }

    {
        let ctrl = Arc::clone(&ctrl);
        let tx = tx.clone();
        let weak = win.as_weak();
        win.on_display_priority_changed(move |row, prio| {
            let mut guard = ctrl.lock().expect("controller lock");
            let Some(dv) = guard.display_views.get(row as usize).cloned() else {
                return;
            };
            set_display_priority(&mut guard.config, &dv.id, Some(dv.title), prio);
            let cfg = guard.config.clone();
            if let Some(w) = weak.upgrade() {
                apply_to_window(&w, &mut guard);
            }
            let _ = tx.send(BackendReq::SaveConfig(cfg));
        });
    }

    {
        let ctrl = Arc::clone(&ctrl);
        let tx = tx.clone();
        let weak = win.as_weak();
        win.on_add_app_rule(move |raw| {
            let Some(rule) = parse_rule_input(raw.as_str()) else {
                return;
            };
            let mut guard = ctrl.lock().expect("controller lock");
            guard.config.apps.push(rule);
            let cfg = guard.config.clone();
            if let Some(w) = weak.upgrade() {
                apply_to_window(&w, &mut guard);
            }
            let _ = tx.send(BackendReq::SaveConfig(cfg));
        });
    }

    {
        let ctrl = Arc::clone(&ctrl);
        let tx = tx.clone();
        let weak = win.as_weak();
        win.on_remove_app_rule(move |row| {
            let mut guard = ctrl.lock().expect("controller lock");
            let idx = row as usize;
            if idx >= guard.config.apps.len() {
                return;
            }
            guard.config.apps.remove(idx);
            let cfg = guard.config.clone();
            if let Some(w) = weak.upgrade() {
                apply_to_window(&w, &mut guard);
            }
            let _ = tx.send(BackendReq::SaveConfig(cfg));
        });
    }

    {
        let ctrl = Arc::clone(&ctrl);
        let tx = tx.clone();
        let weak = win.as_weak();
        win.on_app_rule_updated(move |row, enabled, strat_idx, pin_idx| {
            let mut guard = ctrl.lock().expect("controller lock");
            let pin_display = guard
                .pin_options
                .get(pin_idx as usize)
                .and_then(|(id, _)| id.clone());
            let Some(rule) = guard.config.apps.get_mut(row as usize) else {
                return;
            };
            rule.enabled = enabled;
            rule.arbitration = match strat_idx {
                1 => Some(Arbitration::Focus),
                2 => Some(Arbitration::Priority),
                _ => None,
            };
            rule.pin_display = pin_display;
            let cfg = guard.config.clone();
            if let Some(w) = weak.upgrade() {
                apply_to_window(&w, &mut guard);
            }
            let _ = tx.send(BackendReq::SaveConfig(cfg));
        });
    }

    {
        let ctrl = Arc::clone(&ctrl);
        let tx = tx.clone();
        win.on_general_updated(move |arb_idx, hyst, settle, min_move, grace, restore| {
            let mut guard = ctrl.lock().expect("controller lock");
            guard.config.general.arbitration = if arb_idx == 1 {
                Arbitration::Priority
            } else {
                Arbitration::Focus
            };
            guard.config.general.focus_hysteresis_ms = hyst.max(0) as u64;
            guard.config.general.settle_ms = settle.max(0) as u64;
            guard.config.general.min_move_interval_ms = min_move.max(0) as u64;
            guard.config.general.manual_grace_ms = grace.max(0) as u64;
            guard.config.general.restore_on_exit = restore;
            let cfg = guard.config.clone();
            let _ = tx.send(BackendReq::SaveConfig(cfg));
        });
    }

    let weak_bg = win.as_weak();
    let ctrl_bg = Arc::clone(&ctrl);
    std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("tokio runtime");
        rt.block_on(backend_loop(rx, move |upd| {
            let weak = weak_bg.clone();
            let ctrl = Arc::clone(&ctrl_bg);
            let _ = slint::invoke_from_event_loop(move || {
                let Some(win) = weak.upgrade() else { return };
                match upd {
                    BackendUpdate::Snapshot {
                        online,
                        state,
                        config,
                    } => {
                        let mut guard = ctrl.lock().expect("controller lock");
                        guard.online = online;
                        guard.state = *state;
                        guard.config = config;
                        apply_to_window(&win, &mut guard);
                    }
                    BackendUpdate::Feedback { text, is_error } => {
                        win.set_feedback_text(text.into());
                        win.set_feedback_is_error(is_error);
                    }
                }
            });
        }));
    });

    win.run().context("run Slint event loop")
}
