use ab_camera::{CameraProbeReport, default_camera_backend, sample_ambient_with_backend};
use ab_core::{
    AmbientEstimate, AppConfig, AutoBrightnessEngine, BackendPreference, DisplaySnapshot,
    MonitorRuntimeState, PowerSource, SampleContext, TransitionManager, TransitionRequest,
};
use ab_display::{DisplayProbeReport, OverlayDirective, default_display_controller};
use ab_platform::{
    HotkeyAction, HotkeyBackendStatus, HotkeyController, IpcCommand, SleepWakeDetector,
    is_lid_closed, read_power_source, sync_autostart,
};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{
    Arc, Mutex,
    mpsc::{Receiver, Sender, channel},
};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone)]
pub enum EngineCommand {
    SampleNow,
    TogglePause,
    PauseMinutes(Option<u64>),
    Resume,
    UpdateConfig(Box<AppConfig>),
    RefreshDiagnostics,
    SetManualDisplay { id: String, pct: f32 },
    CaptureCalibrationSample { target_pct: f32 },
    ResetAdaptiveOffsets,
    Shutdown,
}

#[derive(Debug, Clone)]
pub enum UiNotification {
    TelemetryUpdated,
    CalibrationSampleCaptured { ambient: f32, target_pct: f32 },
    ShowSettings,
    QuitRequested,
}

#[derive(Debug, Clone)]
pub struct TelemetrySnapshot {
    pub paused_until_epoch_secs: Option<u64>,
    pub paused_indefinitely: bool,
    pub last_sample_status: String,
    pub last_capture_ms: Option<u64>,
    pub last_estimate: Option<AmbientEstimate>,
    pub smoothed_ambient: Option<f32>,
    pub camera_busy: bool,
    pub lid_closed: bool,
    pub power_source: PowerSource,
    pub os_night_light_active: bool,
    pub displays: Vec<DisplaySnapshot>,
    pub display_diagnostics: Vec<DisplayProbeReport>,
    pub camera_diagnostics: Vec<CameraProbeReport>,
    pub active_overlays: Vec<OverlayDirective>,
    pub monitor_states: HashMap<String, MonitorRuntimeState>,
    pub hotkey_status: HotkeyBackendStatus,
}

impl Default for TelemetrySnapshot {
    fn default() -> Self {
        Self {
            paused_until_epoch_secs: None,
            paused_indefinitely: false,
            last_sample_status: "Initializing...".to_string(),
            last_capture_ms: None,
            last_estimate: None,
            smoothed_ambient: None,
            camera_busy: false,
            lid_closed: false,
            power_source: PowerSource::Ac,
            os_night_light_active: false,
            displays: Vec::new(),
            display_diagnostics: Vec::new(),
            camera_diagnostics: Vec::new(),
            active_overlays: Vec::new(),
            monitor_states: HashMap::new(),
            hotkey_status: HotkeyBackendStatus::Active,
        }
    }
}

pub struct EngineHandle {
    pub cmd_tx: Sender<EngineCommand>,
    pub notify_rx: Receiver<UiNotification>,
    pub telemetry: Arc<Mutex<TelemetrySnapshot>>,
    join: Option<JoinHandle<()>>,
}

impl EngineHandle {
    pub fn send(&self, cmd: EngineCommand) {
        let _ = self.cmd_tx.send(cmd);
    }

    pub fn shutdown(&mut self) {
        let _ = self.cmd_tx.send(EngineCommand::Shutdown);
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
}

fn now_epoch_secs() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

pub fn spawn_engine(
    initial_cfg: AppConfig,
    config_path: PathBuf,
    ipc_rx: Receiver<IpcCommand>,
    repaint_hook: Arc<Mutex<Option<egui::Context>>>,
) -> EngineHandle {
    let (cmd_tx, cmd_rx) = channel();
    let (notify_tx, notify_rx) = channel();
    let telemetry = Arc::new(Mutex::new(TelemetrySnapshot::default()));
    let tel_clone = Arc::clone(&telemetry);

    let join = thread::Builder::new()
        .name("ab-engine".to_string())
        .spawn(move || {
            run_engine_loop(
                initial_cfg,
                config_path,
                cmd_rx,
                ipc_rx,
                notify_tx,
                tel_clone,
                repaint_hook,
            );
        })
        .expect("failed to spawn engine thread");

    EngineHandle {
        cmd_tx,
        notify_rx,
        telemetry,
        join: Some(join),
    }
}

#[allow(clippy::too_many_arguments)]
fn run_engine_loop(
    mut cfg: AppConfig,
    config_path: PathBuf,
    cmd_rx: Receiver<EngineCommand>,
    ipc_rx: Receiver<IpcCommand>,
    notify_tx: Sender<UiNotification>,
    telemetry: Arc<Mutex<TelemetrySnapshot>>,
    repaint_hook: Arc<Mutex<Option<egui::Context>>>,
) {
    let cam_backend = default_camera_backend();
    let mut disp_ctrl = default_display_controller();
    let mut engine = AutoBrightnessEngine::default();
    let mut transitions = TransitionManager::default();
    let mut sleep_detector = SleepWakeDetector::default();
    let mut hotkeys = HotkeyController::register(
        &cfg.general.hotkey_sample_now,
        &cfg.general.hotkey_toggle_pause,
    );

    let mut paused_indefinitely = !cfg.general.enabled;
    let mut paused_until: Option<f64> = None;
    let mut last_power = read_power_source();
    let mut last_sample_mono = Instant::now() - Duration::from_secs(3600);
    let mut last_diag_refresh = Instant::now() - Duration::from_secs(3600);

    // Initial diagnostic scan.
    let mut cached_cam_diag = cam_backend.probe_cameras().unwrap_or_default();
    let mut cached_disp_diag = disp_ctrl.probe_diagnostics();
    let mut snapshots = disp_ctrl.refresh_displays().unwrap_or_default();

    let emit_notify = |n: UiNotification| {
        let _ = notify_tx.send(n);
        if let Ok(guard) = repaint_hook.lock()
            && let Some(ctx) = guard.as_ref()
        {
            ctx.request_repaint();
        }
    };

    loop {
        let wait_dur = if transitions.has_active() {
            Duration::from_millis(35)
        } else {
            Duration::from_millis(450)
        };

        let mut pending_cmds = Vec::new();
        if let Ok(first) = cmd_rx.recv_timeout(wait_dur) {
            pending_cmds.push(first);
            while let Ok(more) = cmd_rx.try_recv() {
                pending_cmds.push(more);
            }
        }

        // Collect IPC commands.
        while let Ok(ipc) = ipc_rx.try_recv() {
            match ipc {
                IpcCommand::SampleNow => pending_cmds.push(EngineCommand::SampleNow),
                IpcCommand::TogglePause => pending_cmds.push(EngineCommand::TogglePause),
                IpcCommand::PauseMinutes(m) => {
                    pending_cmds.push(EngineCommand::PauseMinutes(Some(m)))
                }
                IpcCommand::Resume => pending_cmds.push(EngineCommand::Resume),
                IpcCommand::ShowSettings => emit_notify(UiNotification::ShowSettings),
                IpcCommand::Quit => pending_cmds.push(EngineCommand::Shutdown),
            }
        }

        // Poll X11/Win/macOS global hotkeys.
        if let Some(hk) = hotkeys.poll_action() {
            match hk {
                HotkeyAction::SampleNow => pending_cmds.push(EngineCommand::SampleNow),
                HotkeyAction::TogglePause => pending_cmds.push(EngineCommand::TogglePause),
            }
        }

        let mut trigger_sample = false;
        let mut force_apply = false;
        let mut should_exit = false;

        for cmd in pending_cmds {
            match cmd {
                EngineCommand::Shutdown => {
                    should_exit = true;
                }
                EngineCommand::SampleNow => {
                    trigger_sample = true;
                    force_apply = true;
                }
                EngineCommand::TogglePause => {
                    if paused_indefinitely || paused_until.is_some() {
                        paused_indefinitely = false;
                        paused_until = None;
                        trigger_sample = true;
                    } else {
                        paused_indefinitely = true;
                    }
                }
                EngineCommand::PauseMinutes(None) => {
                    paused_indefinitely = true;
                    paused_until = None;
                }
                EngineCommand::PauseMinutes(Some(mins)) => {
                    paused_indefinitely = false;
                    paused_until = Some(now_epoch_secs() + (mins as f64) * 60.0);
                }
                EngineCommand::Resume => {
                    paused_indefinitely = false;
                    paused_until = None;
                    trigger_sample = true;
                }
                EngineCommand::UpdateConfig(mut boxed_cfg) => {
                    let _ = boxed_cfg.validate_and_normalize();
                    if boxed_cfg.general.autostart != cfg.general.autostart {
                        let _ = sync_autostart(boxed_cfg.general.autostart);
                    }
                    if boxed_cfg.general.hotkey_sample_now != cfg.general.hotkey_sample_now
                        || boxed_cfg.general.hotkey_toggle_pause != cfg.general.hotkey_toggle_pause
                    {
                        hotkeys = HotkeyController::register(
                            &boxed_cfg.general.hotkey_sample_now,
                            &boxed_cfg.general.hotkey_toggle_pause,
                        );
                    }
                    paused_indefinitely = !boxed_cfg.general.enabled;
                    let _ = boxed_cfg.save_to_path(&config_path);
                    cfg = *boxed_cfg;
                    force_apply = true;
                    trigger_sample = true;
                }
                EngineCommand::RefreshDiagnostics => {
                    cached_cam_diag = cam_backend.probe_cameras().unwrap_or_default();
                    cached_disp_diag = disp_ctrl.probe_diagnostics();
                    snapshots = disp_ctrl.refresh_displays().unwrap_or_default();
                    last_diag_refresh = Instant::now();
                }
                EngineCommand::SetManualDisplay { id, pct } => {
                    if let Some(snap) = snapshots.iter().find(|s| s.id == id) {
                        let pref = cfg
                            .monitors
                            .get(&id)
                            .map(|m| m.backend_preference)
                            .unwrap_or(BackendPreference::Auto);
                        let sw = if snap.capabilities.supports_builtin_backlight
                            || snap.capabilities.supports_ddc
                        {
                            1.0
                        } else {
                            (pct / 100.0).clamp(0.15, 1.0)
                        };
                        let hw = if snap.capabilities.supports_builtin_backlight
                            || snap.capabilities.supports_ddc
                        {
                            Some(pct)
                        } else {
                            None
                        };
                        let _ = disp_ctrl.apply_display(&id, snap.generation, hw, sw, 6500, pref);
                        snapshots = disp_ctrl.refresh_displays().unwrap_or(snapshots);
                    }
                }
                EngineCommand::CaptureCalibrationSample { target_pct } => {
                    if let Ok((_burst, est)) =
                        sample_ambient_with_backend(cam_backend.as_ref(), &cfg.camera)
                    {
                        emit_notify(UiNotification::CalibrationSampleCaptured {
                            ambient: est.ambient,
                            target_pct,
                        });
                    }
                }
                EngineCommand::ResetAdaptiveOffsets => {
                    engine.reset_adaptive_offsets();
                    force_apply = true;
                    trigger_sample = true;
                }
            }
        }

        if should_exit {
            disp_ctrl.restore_all();
            emit_notify(UiNotification::QuitRequested);
            break;
        }

        let now_secs = now_epoch_secs();
        if let Some(until) = paused_until
            && now_secs >= until
        {
            paused_until = None;
        }

        let is_paused = paused_indefinitely || paused_until.is_some();
        let current_power = read_power_source();
        if current_power != last_power {
            last_power = current_power;
            if !is_paused {
                trigger_sample = true;
            }
        }

        if sleep_detector.poll_woke_from_sleep() && !is_paused {
            trigger_sample = true;
            force_apply = true;
        }

        let interval = Duration::from_secs(cfg.profile_for(current_power).sample_interval_secs);
        if !is_paused && last_sample_mono.elapsed() >= interval {
            trigger_sample = true;
        }

        let lid_closed = cfg.camera.skip_when_lid_closed && is_lid_closed();
        let pref_cam_id = cfg
            .camera
            .preferred_device_id
            .as_deref()
            .or_else(|| cached_cam_diag.first().map(|c| c.info.id.as_str()));
        let cam_busy = cfg.camera.skip_when_busy
            && pref_cam_id
                .map(|id| cam_backend.is_camera_busy(id))
                .unwrap_or(false);

        let mut telemetry_dirty = false;

        if trigger_sample {
            last_sample_mono = Instant::now();
            if lid_closed {
                update_status_text(&telemetry, "Skipped sample (laptop lid closed)");
                telemetry_dirty = true;
            } else if cam_busy {
                update_status_text(&telemetry, "Skipped sample (webcam busy in another app)");
                telemetry_dirty = true;
            } else {
                snapshots = disp_ctrl.refresh_displays().unwrap_or(snapshots);
                let night_light = disp_ctrl.is_os_night_light_active();
                let prev_states: HashMap<String, MonitorRuntimeState> = snapshots
                    .iter()
                    .filter_map(|s| {
                        engine
                            .monitor_state(&s.id)
                            .cloned()
                            .map(|st| (s.id.clone(), st))
                    })
                    .collect();
                match sample_ambient_with_backend(cam_backend.as_ref(), &cfg.camera) {
                    Ok((burst, estimate)) => {
                        let decision = engine.process_sample(SampleContext {
                            cfg: &cfg,
                            estimate: &estimate,
                            displays: &snapshots,
                            power: current_power,
                            os_night_light_active: night_light,
                            now_secs,
                            force_apply,
                        });

                        for md in &decision.monitor_decisions {
                            if md.skip_reason.is_some() {
                                continue;
                            }
                            let Some(snap) = snapshots.iter().find(|s| s.id == md.monitor_id)
                            else {
                                continue;
                            };
                            let prev_state =
                                prev_states.get(&md.monitor_id).cloned().unwrap_or_default();
                            let from_hw =
                                snap.current_hardware_pct.or(prev_state.last_applied_hardware_pct);
                            let is_ddc = snap.capabilities.supports_ddc
                                && !snap.capabilities.supports_builtin_backlight;

                            transitions.schedule(TransitionRequest {
                                monitor_id: md.monitor_id.clone(),
                                generation: md.generation,
                                is_ddc,
                                from_hw,
                                to_hw: md.target_hardware_pct,
                                from_sw: prev_state.last_applied_software_factor,
                                to_sw: md.target_software_factor,
                                from_kelvin: prev_state.last_applied_kelvin,
                                to_kelvin: md.target_kelvin,
                                duration_ms: cfg.control.transition_duration_ms,
                                now_secs,
                            });
                        }

                        if let Ok(mut guard) = telemetry.lock() {
                            guard.last_sample_status = format!(
                                "Sampled {:?} in {} ms (ambient {:.0}%)",
                                estimate.source,
                                burst.capture_ms,
                                decision.smoothed_ambient * 100.0
                            );
                            guard.last_capture_ms = Some(burst.capture_ms);
                            guard.last_estimate = Some(estimate);
                            guard.smoothed_ambient = Some(decision.smoothed_ambient);
                            guard.os_night_light_active = night_light;
                        }
                        telemetry_dirty = true;
                    }
                    Err(err) => {
                        update_status_text(&telemetry, &format!("Sample skipped: {err}"));
                        telemetry_dirty = true;
                    }
                }
            }
        }

        // Advance smooth transitions.
        if transitions.has_active() {
            let steps = transitions.tick(
                now_epoch_secs(),
                cfg.control.ddc_step_interval_ms,
                cfg.control.ddc_min_step_pct,
            );
            for step in steps {
                let pref = cfg
                    .monitors
                    .get(&step.monitor_id)
                    .map(|m| m.backend_preference)
                    .unwrap_or(BackendPreference::Auto);
                if let Err(ab_display::DisplayError::StaleTopology(_)) = disp_ctrl.apply_display(
                    &step.monitor_id,
                    step.generation,
                    step.hardware_pct,
                    step.software_factor,
                    step.kelvin,
                    pref,
                ) {
                    snapshots = disp_ctrl.refresh_displays().unwrap_or(snapshots);
                }
            }
            telemetry_dirty = true;
        }

        if last_diag_refresh.elapsed() >= Duration::from_secs(30) {
            last_diag_refresh = Instant::now();
            snapshots = disp_ctrl.refresh_displays().unwrap_or(snapshots);
        }

        if let Ok(mut guard) = telemetry.lock() {
            guard.paused_indefinitely = paused_indefinitely;
            guard.paused_until_epoch_secs = paused_until.map(|u| u.round() as u64);
            guard.camera_busy = cam_busy;
            guard.lid_closed = lid_closed;
            guard.power_source = current_power;
            guard.displays = snapshots.clone();
            guard.display_diagnostics = cached_disp_diag.clone();
            guard.camera_diagnostics = cached_cam_diag.clone();
            guard.active_overlays = disp_ctrl.active_overlays();
            guard.hotkey_status = hotkeys.status.clone();
            guard.monitor_states.clear();
            for snap in &snapshots {
                if let Some(st) = engine.monitor_state(&snap.id) {
                    guard.monitor_states.insert(snap.id.clone(), st.clone());
                }
            }
        }

        if telemetry_dirty {
            emit_notify(UiNotification::TelemetryUpdated);
        }
    }
}

fn update_status_text(telemetry: &Arc<Mutex<TelemetrySnapshot>>, msg: &str) {
    if let Ok(mut guard) = telemetry.lock() {
        guard.last_sample_status = msg.to_string();
    }
}
