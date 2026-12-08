mod cli;
mod engine;
mod macos_dock;
mod tray;
mod ui;

use crate::cli::{AppAction, parse_args, print_help};
use crate::engine::spawn_engine;
use crate::ui::AutoBrightnessApp;
use ab_camera::{default_camera_backend, sample_ambient_with_backend};
use ab_core::{AppConfig, AutoBrightnessEngine, SampleContext};
use ab_display::default_display_controller;
use ab_platform::{IpcCommand, read_power_source, start_ipc_server, try_send_command};
use std::sync::{Arc, Mutex, mpsc};
use tracing_subscriber::EnvFilter;

fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    let parsed = match parse_args(std::env::args()) {
        Ok(args) => args,
        Err(msg) => {
            eprintln!("error: {msg}");
            print_help();
            std::process::exit(2);
        }
    };

    let config_path = match parsed.config_path {
        Some(p) => p,
        None => AppConfig::default_path()?,
    };
    let cfg = AppConfig::load_or_create(&config_path)?;

    match parsed.action {
        AppAction::ShowHelp => {
            print_help();
            Ok(())
        }
        AppAction::SendIpc(cmd) => {
            let resp = try_send_command(&cmd)?;
            println!("{resp}");
            Ok(())
        }
        AppAction::ProbeCameras { json } => {
            let backend = default_camera_backend();
            let reports = backend.probe_cameras()?;
            if json {
                println!("{}", serde_json::to_string_pretty(&reports)?);
            } else if reports.is_empty() {
                println!("No capture webcams detected.");
            } else {
                for r in reports {
                    println!(
                        "{} [{}] (backend={}, busy={}, auto_exp={}, manual_exp={:?}, gain={:?})",
                        r.info.name,
                        r.info.id,
                        r.info.backend,
                        r.busy,
                        r.controls.supports_auto_exposure,
                        r.controls.exposure_range,
                        r.controls.gain_range
                    );
                }
            }
            Ok(())
        }
        AppAction::ProbeDisplays { json } => {
            let mut ctrl = default_display_controller();
            let reports = ctrl.probe_diagnostics();
            if json {
                println!("{}", serde_json::to_string_pretty(&reports)?);
            } else {
                for r in reports {
                    println!(
                        "{} [{}] -> {} (current_hw={:?}, builtin={}, ddc={}, gamma={})",
                        r.snapshot.name,
                        r.snapshot.id,
                        r.active_method,
                        r.snapshot.current_hardware_pct,
                        r.snapshot.capabilities.supports_builtin_backlight,
                        r.snapshot.capabilities.supports_ddc,
                        r.snapshot.capabilities.supports_gamma_ramp
                    );
                    for note in r.notes {
                        println!("  note: {note}");
                    }
                }
            }
            Ok(())
        }
        AppAction::SampleOnce { dry_run } => {
            let cam = default_camera_backend();
            let mut disp = default_display_controller();
            let snapshots = disp.refresh_displays()?;
            let (burst, estimate) = sample_ambient_with_backend(cam.as_ref(), &cfg.camera)?;
            let power = read_power_source();
            let night_light = disp.is_os_night_light_active();
            let mut engine = AutoBrightnessEngine::default();
            let decision = engine.process_sample(SampleContext {
                cfg: &cfg,
                estimate: &estimate,
                displays: &snapshots,
                power,
                os_night_light_active: night_light,
                now_secs: 0.0,
                force_apply: true,
            });
            println!(
                "Camera '{}' ({} ms): source={:?}, linear_luma={:.4}, ambient={:.1}%",
                burst.device.name,
                burst.capture_ms,
                estimate.source,
                estimate.raw_linear_luma,
                decision.smoothed_ambient * 100.0
            );
            for md in decision.monitor_decisions {
                println!(
                    "  Monitor {}: hw={:?}, sw_factor={:.2}, kelvin={}K, skip={:?}",
                    md.monitor_id,
                    md.target_hardware_pct,
                    md.target_software_factor,
                    md.target_kelvin,
                    md.skip_reason
                );
                if !dry_run && md.skip_reason.is_none() {
                    disp.apply_display(
                        &md.monitor_id,
                        md.generation,
                        md.target_hardware_pct,
                        md.target_software_factor,
                        md.target_kelvin,
                        md.preferred_backend,
                    )?;
                }
            }
            Ok(())
        }
        AppAction::RunGui { start_minimized } => {
            // Single-instance check: if daemon is already listening, ask it to show settings and exit.
            if !start_minimized && try_send_command(&IpcCommand::ShowSettings).is_ok() {
                return Ok(());
            }

            let effective_minimized = start_minimized;
            let (ipc_tx, ipc_rx) = mpsc::channel();
            if let Err(err) = start_ipc_server(ipc_tx) {
                tracing::warn!("IPC listener disabled: {err}");
            }

            let repaint_hook = Arc::new(Mutex::new(None));
            let engine = spawn_engine(
                cfg.clone(),
                config_path.clone(),
                ipc_rx,
                Arc::clone(&repaint_hook),
            );

            let native_options = eframe::NativeOptions {
                viewport: egui::ViewportBuilder::default()
                    .with_app_id("io.auto-brightness.app")
                    .with_title("Auto-Brightness")
                    .with_inner_size([800.0, 580.0])
                    .with_min_inner_size([620.0, 420.0])
                    .with_visible(!effective_minimized),
                ..Default::default()
            };

            let res = eframe::run_native(
                "Auto-Brightness",
                native_options,
                Box::new(move |_cc| {
                    Ok(Box::new(AutoBrightnessApp::new(
                        cfg,
                        config_path,
                        engine,
                        repaint_hook,
                        effective_minimized,
                    )))
                }),
            );
            if let Err(err) = res {
                anyhow::bail!("UI runtime error: {err}");
            }
            Ok(())
        }
    }
}
