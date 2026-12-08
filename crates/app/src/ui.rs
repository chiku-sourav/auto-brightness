use crate::engine::{EngineCommand, EngineHandle, TelemetrySnapshot, UiNotification};
use crate::macos_dock::set_dock_visible;
use crate::tray::{TrayAction, TrayController};
use ab_core::{
    AppConfig, BackendPreference, ColorTempMode, CurvePoint, ExposureMode, ManualOverrideMode,
    MonitorConfig, build_calibration_curve, default_brightness_curve, evaluate_brightness,
};
use eframe::egui::{self, Color32, CornerRadius, Pos2, Rect, Sense, Stroke, Vec2, ViewportBuilder, ViewportCommand, ViewportId, WindowLevel};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ActiveTab {
    Overview,
    Calibration,
    Profiles,
    Diagnostics,
}

#[derive(Debug, Clone)]
struct WizardState {
    open: bool,
    step: usize,
    desired_pct: f32,
    samples: Vec<(f32, f32)>,
    pending_capture: bool,
}

impl Default for WizardState {
    fn default() -> Self {
        Self {
            open: false,
            step: 0,
            desired_pct: 25.0,
            samples: Vec::new(),
            pending_capture: false,
        }
    }
}

pub struct AutoBrightnessApp {
    cfg: AppConfig,
    config_path: PathBuf,
    engine: EngineHandle,
    repaint_hook: Arc<Mutex<Option<egui::Context>>>,
    tray: Option<TrayController>,
    tray_init_attempted: bool,
    hidden_to_tray: bool,
    allow_exit: bool,
    dirty: bool,
    status_banner: Option<String>,
    active_tab: ActiveTab,
    telemetry: TelemetrySnapshot,
    dragged_point: Option<usize>,
    wizard: WizardState,
    manual_sliders: std::collections::HashMap<String, f32>,
}

impl AutoBrightnessApp {
    pub fn new(
        cfg: AppConfig,
        config_path: PathBuf,
        engine: EngineHandle,
        repaint_hook: Arc<Mutex<Option<egui::Context>>>,
        start_minimized: bool,
    ) -> Self {
        let initial_tel = engine
            .telemetry
            .lock()
            .map(|g| g.clone())
            .unwrap_or_default();
        if start_minimized {
            set_dock_visible(false);
        }
        Self {
            cfg,
            config_path,
            engine,
            repaint_hook,
            tray: None,
            tray_init_attempted: false,
            hidden_to_tray: start_minimized,
            allow_exit: false,
            dirty: false,
            status_banner: None,
            active_tab: ActiveTab::Overview,
            telemetry: initial_tel,
            dragged_point: None,
            wizard: WizardState::default(),
            manual_sliders: std::collections::HashMap::new(),
        }
    }

    fn hide_to_tray(&mut self, ctx: &egui::Context) {
        self.hidden_to_tray = true;
        ctx.send_viewport_cmd(ViewportCommand::Visible(false));
        set_dock_visible(false);
    }

    fn show_from_tray(&mut self, ctx: &egui::Context) {
        self.hidden_to_tray = false;
        set_dock_visible(true);
        ctx.send_viewport_cmd(ViewportCommand::Visible(true));
        ctx.send_viewport_cmd(ViewportCommand::Focus);
    }

    fn save_and_push_config(&mut self) {
        if let Err(e) = self.cfg.validate_and_normalize() {
            self.status_banner = Some(format!("Validation error: {e}"));
            return;
        }
        if let Err(e) = self.cfg.save_to_path(&self.config_path) {
            self.status_banner = Some(format!("Failed to save config: {e}"));
            return;
        }
        self.engine
            .send(EngineCommand::UpdateConfig(Box::new(self.cfg.clone())));
        self.dirty = false;
        self.status_banner = Some(format!("Saved to {}", self.config_path.display()));
    }

    fn handle_tray_actions(&mut self, ctx: &egui::Context) {
        let Some(tray) = &self.tray else {
            return;
        };
        for action in tray.poll_actions() {
            match action {
                TrayAction::SampleNow => self.engine.send(EngineCommand::SampleNow),
                TrayAction::PauseMinutes(m) => self.engine.send(EngineCommand::PauseMinutes(m)),
                TrayAction::Resume => self.engine.send(EngineCommand::Resume),
                TrayAction::OpenSettings => self.show_from_tray(ctx),
                TrayAction::Quit => {
                    self.allow_exit = true;
                    self.engine.send(EngineCommand::Shutdown);
                    ctx.send_viewport_cmd(ViewportCommand::Close);
                }
            }
        }
    }

    fn sync_overlay_viewports(&self, ctx: &egui::Context) {
        let max_alpha = self
            .telemetry
            .active_overlays
            .iter()
            .map(|o| o.alpha)
            .fold(0.0_f32, f32::max);

        if max_alpha <= 0.01 {
            return;
        }

        let overlay_id = ViewportId::from_hash_of("ab_software_dim_overlay");
        let builder = ViewportBuilder::default()
            .with_title("Auto-Brightness Dimming Overlay")
            .with_decorations(false)
            .with_transparent(true)
            .with_mouse_passthrough(true)
            .with_window_level(WindowLevel::AlwaysOnTop)
            .with_maximized(true);

        ctx.show_viewport_deferred(overlay_id, builder, move |ui, _class| {
            let rect = ui.max_rect();
            let alpha_u8 = (max_alpha.clamp(0.0, 0.88) * 255.0).round() as u8;
            ui.painter()
                .rect_filled(rect, 0.0, Color32::from_rgba_unmultiplied(0, 0, 0, alpha_u8));
        });
    }

    fn render_top_bar(&mut self, ui: &mut egui::Ui) {
        ui.horizontal_wrapped(|ui| {
            ui.heading("Auto-Brightness");
            ui.separator();

            let is_paused = self.telemetry.paused_indefinitely
                || self.telemetry.paused_until_epoch_secs.is_some();
            let badge_color = if is_paused {
                Color32::from_rgb(200, 140, 40)
            } else {
                Color32::from_rgb(65, 175, 95)
            };
            let badge_text = if is_paused { "Paused" } else { "Active" };
            ui.colored_label(badge_color, format!("● {badge_text}"));

            if ui.button("Sample Now").clicked() {
                self.engine.send(EngineCommand::SampleNow);
            }
            if is_paused {
                if ui.button("Resume").clicked() {
                    self.engine.send(EngineCommand::Resume);
                }
            } else if ui.button("Pause 30m").clicked() {
                self.engine.send(EngineCommand::PauseMinutes(Some(30)));
            }

            if ui.button("Hide to Tray").clicked() {
                let ctx = ui.ctx().clone();
                self.hide_to_tray(&ctx);
            }

            if self.dirty {
                if ui.button("Apply & Save").clicked() {
                    self.save_and_push_config();
                }
            } else if ui.button("Save Config").clicked() {
                self.save_and_push_config();
            }

            if ui.button("Quit").clicked() {
                self.allow_exit = true;
                self.engine.send(EngineCommand::Shutdown);
                ui.ctx().send_viewport_cmd(ViewportCommand::Close);
            }
        });

        ui.horizontal(|ui| {
            ui.selectable_value(&mut self.active_tab, ActiveTab::Overview, "Overview");
            ui.selectable_value(
                &mut self.active_tab,
                ActiveTab::Calibration,
                "Calibration & Curve",
            );
            ui.selectable_value(
                &mut self.active_tab,
                ActiveTab::Profiles,
                "Profiles & Night Light",
            );
            ui.selectable_value(
                &mut self.active_tab,
                ActiveTab::Diagnostics,
                "System & Diagnostics",
            );
        });
    }

    fn render_overview_tab(&mut self, ui: &mut egui::Ui) {
        ui.group(|ui| {
            ui.heading("Ambient Light & Runtime");
            ui.label(&self.telemetry.last_sample_status);
            ui.horizontal_wrapped(|ui| {
                let amb = self
                    .telemetry
                    .smoothed_ambient
                    .map(|a| format!("{:.1}%", a * 100.0))
                    .unwrap_or_else(|| "--".into());
                ui.label(format!("Smoothed Ambient: {amb}"));
                ui.separator();
                ui.label(format!("Power: {:?}", self.telemetry.power_source));
                ui.separator();
                ui.label(format!(
                    "Camera Busy: {}",
                    if self.telemetry.camera_busy { "Yes" } else { "No" }
                ));
                ui.separator();
                ui.label(format!(
                    "Lid Closed: {}",
                    if self.telemetry.lid_closed { "Yes" } else { "No" }
                ));
                ui.separator();
                ui.label(format!(
                    "OS Night Light: {}",
                    if self.telemetry.os_night_light_active {
                        "Active"
                    } else {
                        "Off"
                    }
                ));
            });

            if let Some(est) = &self.telemetry.last_estimate {
                let ev = est
                    .exposure_ev_proxy
                    .map(|v| format!("{v:.2} EV"))
                    .unwrap_or_else(|| "N/A".into());
                ui.small(format!(
                    "Estimator: {:?} | Raw linear luma: {:.4} | EV proxy: {ev} | Clipped: {:.1}%",
                    est.source,
                    est.raw_linear_luma,
                    est.clipped_fraction * 100.0
                ));
            }
        });

        ui.add_space(8.0);
        ui.heading("Connected Displays");
        if self.telemetry.displays.is_empty() {
            ui.label("No displays detected yet.");
        }

        let displays = self.telemetry.displays.clone();
        for disp in displays {
            let entry = self
                .cfg
                .monitors
                .entry(disp.id.clone())
                .or_insert_with(|| MonitorConfig {
                    id: disp.id.clone(),
                    name: disp.name.clone(),
                    ..Default::default()
                });

            ui.group(|ui| {
                ui.horizontal(|ui| {
                    if ui.checkbox(&mut entry.enabled, &disp.name).changed() {
                        self.dirty = true;
                    }
                    ui.small(format!("({})", disp.id));
                });

                let cur_val = self
                    .manual_sliders
                    .entry(disp.id.clone())
                    .or_insert_with(|| disp.current_hardware_pct.unwrap_or(50.0));
                if let Some(hw) = disp.current_hardware_pct
                    && ui.input(|i| !i.pointer.any_down())
                {
                    *cur_val = hw;
                }

                ui.horizontal(|ui| {
                    ui.label("Brightness:");
                    let slider = ui.add(egui::Slider::new(cur_val, 0.0..=100.0).suffix("%"));
                    if slider.changed() {
                        self.engine.send(EngineCommand::SetManualDisplay {
                            id: disp.id.clone(),
                            pct: *cur_val,
                        });
                    }
                });

                ui.horizontal_wrapped(|ui| {
                    ui.label("Offset:");
                    if ui
                        .add(
                            egui::DragValue::new(&mut entry.offset_pct)
                                .range(-50.0..=50.0)
                                .speed(0.5)
                                .suffix("%"),
                        )
                        .changed()
                    {
                        self.dirty = true;
                    }
                    ui.label("Min:");
                    if ui
                        .add(
                            egui::DragValue::new(&mut entry.min_brightness_pct)
                                .range(0.0..=100.0)
                                .suffix("%"),
                        )
                        .changed()
                    {
                        self.dirty = true;
                    }
                    ui.label("Max:");
                    if ui
                        .add(
                            egui::DragValue::new(&mut entry.max_brightness_pct)
                                .range(0.0..=100.0)
                                .suffix("%"),
                        )
                        .changed()
                    {
                        self.dirty = true;
                    }
                    ui.label("Backend:");
                    egui::ComboBox::from_id_salt(format!("backend_{}", disp.id))
                        .selected_text(format!("{:?}", entry.backend_preference))
                        .show_ui(ui, |ui| {
                            for pref in [
                                BackendPreference::Auto,
                                BackendPreference::BuiltInBacklight,
                                BackendPreference::DdcCi,
                                BackendPreference::SoftwareGamma,
                                BackendPreference::SoftwareOverlay,
                            ] {
                                if ui
                                    .selectable_value(
                                        &mut entry.backend_preference,
                                        pref,
                                        format!("{pref:?}"),
                                    )
                                    .changed()
                                {
                                    self.dirty = true;
                                }
                            }
                        });
                });

                if let Some(st) = self.telemetry.monitor_states.get(&disp.id) {
                    ui.small(format!(
                        "Adaptive bias: {:+.1}% | Software factor: {:.0}% | Temp: {} K",
                        st.adaptive_offset_pct,
                        st.last_applied_software_factor * 100.0,
                        st.last_applied_kelvin
                    ));
                }
            });
        }
    }

    fn render_calibration_tab(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.heading("Brightness Response Curve");
            if ui.button("Guided 3-Step Wizard").clicked() {
                self.wizard = WizardState {
                    open: true,
                    step: 0,
                    desired_pct: 20.0,
                    samples: Vec::new(),
                    pending_capture: false,
                };
            }
            if ui.button("Reset Curve").clicked() {
                self.cfg.curve = default_brightness_curve();
                self.dirty = true;
            }
            if ui.button("Reset Adaptive Offsets").clicked() {
                self.engine.send(EngineCommand::ResetAdaptiveOffsets);
            }
        });
        ui.small("Drag points to shape the curve. Shift-click on the canvas to add a point; right-click a point to remove it.");

        self.render_curve_editor(ui);

        if self.wizard.open {
            self.render_calibration_wizard(ui);
        }

        ui.add_space(8.0);
        ui.group(|ui| {
            ui.heading("Smoothing, Hysteresis & Manual Override");
            ui.horizontal(|ui| {
                ui.label("Deadband:");
                if ui
                    .add(egui::Slider::new(&mut self.cfg.control.deadband_pct, 0.5..=20.0).suffix("%"))
                    .changed()
                {
                    self.dirty = true;
                }
            });
            ui.horizontal(|ui| {
                ui.label("EWMA Smoothing Alpha:");
                if ui
                    .add(egui::Slider::new(&mut self.cfg.control.ewma_alpha, 0.05..=1.0))
                    .changed()
                {
                    self.dirty = true;
                }
            });
            ui.horizontal(|ui| {
                ui.label("Transition Duration (ms):");
                if ui
                    .add(egui::Slider::new(
                        &mut self.cfg.control.transition_duration_ms,
                        0..=4000,
                    ))
                    .changed()
                {
                    self.dirty = true;
                }
            });
            ui.horizontal(|ui| {
                ui.label("Manual Override Behavior:");
                egui::ComboBox::from_id_salt("override_mode")
                    .selected_text(format!("{:?}", self.cfg.control.manual_override_mode))
                    .show_ui(ui, |ui| {
                        for mode in [
                            ManualOverrideMode::CooldownPause,
                            ManualOverrideMode::AdaptiveOffset,
                            ManualOverrideMode::Ignore,
                        ] {
                            if ui
                                .selectable_value(
                                    &mut self.cfg.control.manual_override_mode,
                                    mode,
                                    format!("{mode:?}"),
                                )
                                .changed()
                            {
                                self.dirty = true;
                            }
                        }
                    });
            });
            if self.cfg.control.manual_override_mode == ManualOverrideMode::CooldownPause {
                ui.horizontal(|ui| {
                    ui.label("Cooldown (seconds):");
                    if ui
                        .add(egui::DragValue::new(
                            &mut self.cfg.control.manual_override_cooldown_secs,
                        ))
                        .changed()
                    {
                        self.dirty = true;
                    }
                });
            }
        });
    }

    fn render_curve_editor(&mut self, ui: &mut egui::Ui) {
        let desired_size = Vec2::new(ui.available_width().max(320.0), 220.0);
        let (rect, response) = ui.allocate_exact_size(desired_size, Sense::click_and_drag());
        let painter = ui.painter_at(rect);

        painter.rect_filled(rect, CornerRadius::same(6), Color32::from_rgb(24, 27, 34));
        painter.rect_stroke(
            rect,
            CornerRadius::same(6),
            Stroke::new(1.0, Color32::from_gray(70)),
            egui::StrokeKind::Inside,
        );

        let pad = 26.0;
        let plot_rect = Rect::from_min_max(
            Pos2::new(rect.left() + pad, rect.top() + 12.0),
            Pos2::new(rect.right() - 12.0, rect.bottom() - pad),
        );

        let to_screen = |amb: f32, bright: f32| -> Pos2 {
            Pos2::new(
                plot_rect.left() + amb.clamp(0.0, 1.0) * plot_rect.width(),
                plot_rect.bottom() - (bright.clamp(0.0, 100.0) / 100.0) * plot_rect.height(),
            )
        };
        let to_data = |pos: Pos2| -> (f32, f32) {
            let amb = ((pos.x - plot_rect.left()) / plot_rect.width().max(1.0)).clamp(0.0, 1.0);
            let bright = (((plot_rect.bottom() - pos.y) / plot_rect.height().max(1.0)) * 100.0)
                .clamp(0.0, 100.0);
            (amb, bright)
        };

        // Gridlines.
        for step in 0..=4 {
            let frac = step as f32 / 4.0;
            let y = plot_rect.bottom() - frac * plot_rect.height();
            let x = plot_rect.left() + frac * plot_rect.width();
            painter.line_segment(
                [Pos2::new(plot_rect.left(), y), Pos2::new(plot_rect.right(), y)],
                Stroke::new(1.0, Color32::from_gray(42)),
            );
            painter.line_segment(
                [Pos2::new(x, plot_rect.top()), Pos2::new(x, plot_rect.bottom())],
                Stroke::new(1.0, Color32::from_gray(42)),
            );
        }

        // Curve polyline.
        let mut poly = Vec::with_capacity(65);
        for i in 0..=64 {
            let a = i as f32 / 64.0;
            let b = evaluate_brightness(&self.cfg.curve, a);
            poly.push(to_screen(a, b));
        }
        painter.add(egui::Shape::line(
            poly,
            Stroke::new(2.5, Color32::from_rgb(255, 196, 64)),
        ));

        // Live ambient marker.
        if let Some(amb) = self.telemetry.smoothed_ambient {
            let b = evaluate_brightness(&self.cfg.curve, amb);
            let pt = to_screen(amb, b);
            painter.line_segment(
                [
                    Pos2::new(pt.x, plot_rect.top()),
                    Pos2::new(pt.x, plot_rect.bottom()),
                ],
                Stroke::new(1.0, Color32::from_rgb(80, 190, 255)),
            );
            painter.circle_filled(pt, 5.5, Color32::from_rgb(80, 190, 255));
        }

        // Handle point interactions.
        if let Some(pos) = response.interact_pointer_pos() {
            if response.drag_started() {
                self.dragged_point = self
                    .cfg
                    .curve
                    .iter()
                    .enumerate()
                    .min_by(|(_, a), (_, b)| {
                        let da = to_screen(a.ambient, a.brightness).distance_sq(pos);
                        let db = to_screen(b.ambient, b.brightness).distance_sq(pos);
                        da.total_cmp(&db)
                    })
                    .filter(|(_, p)| to_screen(p.ambient, p.brightness).distance(pos) <= 14.0)
                    .map(|(i, _)| i);
            }
            if response.dragged()
                && let Some(idx) = self.dragged_point
                && let Some(pt) = self.cfg.curve.get_mut(idx)
            {
                let (amb, bright) = to_data(pos);
                pt.ambient = amb;
                pt.brightness = bright;
                self.cfg
                    .curve
                    .sort_by(|a, b| a.ambient.total_cmp(&b.ambient));
                self.dirty = true;
            }
            if response.clicked() && ui.input(|i| i.modifiers.shift) {
                let (amb, bright) = to_data(pos);
                self.cfg.curve.push(CurvePoint {
                    ambient: amb,
                    brightness: bright,
                });
                self.cfg
                    .curve
                    .sort_by(|a, b| a.ambient.total_cmp(&b.ambient));
                self.dirty = true;
            }
            if response.secondary_clicked()
                && self.cfg.curve.len() > 2
                && let Some((idx, _)) = self
                    .cfg
                    .curve
                    .iter()
                    .enumerate()
                    .min_by(|(_, a), (_, b)| {
                        to_screen(a.ambient, a.brightness)
                            .distance_sq(pos)
                            .total_cmp(&to_screen(b.ambient, b.brightness).distance_sq(pos))
                    })
                    .filter(|(_, p)| to_screen(p.ambient, p.brightness).distance(pos) <= 14.0)
            {
                self.cfg.curve.remove(idx);
                self.dirty = true;
            }
        }
        if response.drag_stopped() {
            self.dragged_point = None;
        }

        // Draw anchor points.
        for pt in &self.cfg.curve {
            let screen = to_screen(pt.ambient, pt.brightness);
            painter.circle_filled(screen, 6.0, Color32::from_rgb(255, 220, 120));
            painter.circle_stroke(screen, 6.0, Stroke::new(1.5, Color32::BLACK));
        }
    }

    fn render_calibration_wizard(&mut self, ui: &mut egui::Ui) {
        let step_names = ["1. Dim Room", "2. Normal Indoor Lighting", "3. Bright Daylight"];
        let step_idx = self.wizard.step.min(2);

        ui.group(|ui| {
            ui.heading(format!("Calibration Wizard — {}", step_names[step_idx]));
            ui.label("Set your comfortable screen brightness for this lighting environment, then click Capture Point.");
            ui.add(egui::Slider::new(&mut self.wizard.desired_pct, 5.0..=100.0).suffix("%"));

            ui.horizontal(|ui| {
                if ui
                    .add_enabled(!self.wizard.pending_capture, egui::Button::new("Capture Point"))
                    .clicked()
                {
                    self.wizard.pending_capture = true;
                    self.engine.send(EngineCommand::CaptureCalibrationSample {
                        target_pct: self.wizard.desired_pct,
                    });
                }
                if self.wizard.pending_capture {
                    ui.spinner();
                    ui.label("Sampling webcam...");
                }
                if ui.button("Cancel Wizard").clicked() {
                    self.wizard.open = false;
                }
            });

            if !self.wizard.samples.is_empty() {
                ui.small(format!(
                    "Captured {} calibration sample(s)",
                    self.wizard.samples.len()
                ));
            }
        });
    }

    fn render_profiles_tab(&mut self, ui: &mut egui::Ui) {
        ui.group(|ui| {
            ui.heading("AC Power Profile");
            ui.horizontal(|ui| {
                ui.label("Sample Interval (s):");
                if ui
                    .add(egui::DragValue::new(&mut self.cfg.ac_profile.sample_interval_secs).range(5..=3600))
                    .changed()
                {
                    self.dirty = true;
                }
                ui.label("Min %:");
                if ui
                    .add(egui::DragValue::new(&mut self.cfg.ac_profile.min_brightness_pct).range(0.0..=100.0))
                    .changed()
                {
                    self.dirty = true;
                }
                ui.label("Max %:");
                if ui
                    .add(egui::DragValue::new(&mut self.cfg.ac_profile.max_brightness_pct).range(0.0..=100.0))
                    .changed()
                {
                    self.dirty = true;
                }
            });
            if ui
                .checkbox(
                    &mut self.cfg.ac_profile.allow_software_dimming,
                    "Allow software dimming below minimum hardware level",
                )
                .changed()
            {
                self.dirty = true;
            }
        });

        ui.add_space(6.0);
        ui.group(|ui| {
            ui.heading("Battery Power Profile");
            ui.horizontal(|ui| {
                ui.label("Sample Interval (s):");
                if ui
                    .add(
                        egui::DragValue::new(&mut self.cfg.battery_profile.sample_interval_secs)
                            .range(10..=3600),
                    )
                    .changed()
                {
                    self.dirty = true;
                }
                ui.label("Min %:");
                if ui
                    .add(
                        egui::DragValue::new(&mut self.cfg.battery_profile.min_brightness_pct)
                            .range(0.0..=100.0),
                    )
                    .changed()
                {
                    self.dirty = true;
                }
                ui.label("Max %:");
                if ui
                    .add(
                        egui::DragValue::new(&mut self.cfg.battery_profile.max_brightness_pct)
                            .range(0.0..=100.0),
                    )
                    .changed()
                {
                    self.dirty = true;
                }
            });
            if ui
                .checkbox(
                    &mut self.cfg.battery_profile.allow_software_dimming,
                    "Allow software dimming on battery",
                )
                .changed()
            {
                self.dirty = true;
            }
        });

        ui.add_space(6.0);
        ui.group(|ui| {
            ui.heading("Color Temperature / Night Light");
            if ui
                .checkbox(&mut self.cfg.color_temp.enabled, "Enable color temperature adjustment")
                .changed()
            {
                self.dirty = true;
            }
            if ui
                .checkbox(
                    &mut self.cfg.color_temp.defer_to_os_night_light,
                    "Defer when OS Night Light / Night Shift is active",
                )
                .changed()
            {
                self.dirty = true;
            }
            ui.horizontal(|ui| {
                ui.label("Mode:");
                egui::ComboBox::from_id_salt("ct_mode")
                    .selected_text(format!("{:?}", self.cfg.color_temp.mode))
                    .show_ui(ui, |ui| {
                        for mode in [ColorTempMode::AmbientLinked, ColorTempMode::Fixed] {
                            if ui
                                .selectable_value(
                                    &mut self.cfg.color_temp.mode,
                                    mode,
                                    format!("{mode:?}"),
                                )
                                .changed()
                            {
                                self.dirty = true;
                            }
                        }
                    });
                ui.label("Min K:");
                if ui
                    .add(egui::DragValue::new(&mut self.cfg.color_temp.min_kelvin).range(1900..=6500))
                    .changed()
                {
                    self.dirty = true;
                }
                ui.label("Max K:");
                if ui
                    .add(egui::DragValue::new(&mut self.cfg.color_temp.max_kelvin).range(3000..=10000))
                    .changed()
                {
                    self.dirty = true;
                }
            });
        });
    }

    fn render_diagnostics_tab(&mut self, ui: &mut egui::Ui) {
        ui.group(|ui| {
            ui.heading("Webcam & System Options");
            ui.horizontal(|ui| {
                ui.label("Exposure Mode:");
                egui::ComboBox::from_id_salt("exp_mode")
                    .selected_text(format!("{:?}", self.cfg.camera.exposure_mode))
                    .show_ui(ui, |ui| {
                        for mode in [
                            ExposureMode::Hybrid,
                            ExposureMode::ManualLock,
                            ExposureMode::LumaOnly,
                        ] {
                            if ui
                                .selectable_value(
                                    &mut self.cfg.camera.exposure_mode,
                                    mode,
                                    format!("{mode:?}"),
                                )
                                .changed()
                            {
                                self.dirty = true;
                            }
                        }
                    });
                ui.label("Warmup (ms):");
                if ui
                    .add(egui::DragValue::new(&mut self.cfg.camera.warmup_ms).range(50..=3000))
                    .changed()
                {
                    self.dirty = true;
                }
            });

            if ui
                .checkbox(&mut self.cfg.camera.skip_when_busy, "Auto-pause when webcam is busy")
                .changed()
            {
                self.dirty = true;
            }
            if ui
                .checkbox(
                    &mut self.cfg.camera.skip_when_lid_closed,
                    "Auto-pause when laptop lid is closed",
                )
                .changed()
            {
                self.dirty = true;
            }
            if ui
                .checkbox(&mut self.cfg.general.autostart, "Launch automatically at login")
                .changed()
            {
                self.dirty = true;
            }
            if ui
                .checkbox(
                    &mut self.cfg.general.start_minimized,
                    "Start minimized in system tray",
                )
                .changed()
            {
                self.dirty = true;
            }

            ui.small(format!(
                "Hotkeys: {:?} (On Wayland, bind `auto-brightness sample-now` in compositor shortcuts)",
                self.telemetry.hotkey_status
            ));
        });

        ui.add_space(6.0);
        ui.horizontal(|ui| {
            ui.heading("Hardware Probes");
            if ui.button("Refresh Hardware Scan").clicked() {
                self.engine.send(EngineCommand::RefreshDiagnostics);
            }
        });

        ui.group(|ui| {
            ui.label("Webcams:");
            if self.telemetry.camera_diagnostics.is_empty() {
                ui.small("No webcams detected.");
            }
            for cam in &self.telemetry.camera_diagnostics {
                ui.small(format!(
                    "• {} [{}] | backend={} | busy={} | manual_exp={}",
                    cam.info.name,
                    cam.info.id,
                    cam.info.backend,
                    cam.busy,
                    cam.controls.supports_manual_exposure
                ));
            }
        });

        ui.group(|ui| {
            ui.label("Displays:");
            for disp in &self.telemetry.display_diagnostics {
                ui.small(format!(
                    "• {} [{}] -> {} (hw={:?})",
                    disp.snapshot.name,
                    disp.snapshot.id,
                    disp.active_method,
                    disp.snapshot.current_hardware_pct
                ));
                for note in &disp.notes {
                    ui.small(format!("    {note}"));
                }
            }
        });
    }
}

impl Drop for AutoBrightnessApp {
    fn drop(&mut self) {
        self.engine.shutdown();
    }
}

impl eframe::App for AutoBrightnessApp {
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        if let Ok(mut guard) = self.repaint_hook.lock()
            && guard.is_none()
        {
            *guard = Some(ctx.clone());
        }

        if !self.tray_init_attempted {
            self.tray_init_attempted = true;
            match TrayController::try_new() {
                Ok(t) => self.tray = Some(t),
                Err(e) => tracing::warn!("tray initialization failed: {e}"),
            }
        }

        // Close button hides to tray instead of killing the daemon unless Quit was clicked.
        if ctx.input(|i| i.viewport().close_requested()) && !self.allow_exit {
            ctx.send_viewport_cmd(ViewportCommand::CancelClose);
            self.hide_to_tray(ctx);
        }

        self.handle_tray_actions(ctx);

        while let Ok(note) = self.engine.notify_rx.try_recv() {
            match note {
                UiNotification::TelemetryUpdated => {
                    if let Ok(guard) = self.engine.telemetry.lock() {
                        self.telemetry = guard.clone();
                    }
                    if let Some(tray) = &self.tray {
                        tray.update_status(&self.telemetry);
                    }
                }
                UiNotification::CalibrationSampleCaptured {
                    ambient,
                    target_pct,
                } => {
                    self.wizard.pending_capture = false;
                    self.wizard.samples.push((ambient, target_pct));
                    self.wizard.step += 1;
                    self.wizard.desired_pct = match self.wizard.step {
                        1 => 55.0,
                        2 => 88.0,
                        _ => 95.0,
                    };
                    if self.wizard.step >= 3 {
                        self.cfg.curve = build_calibration_curve(&self.wizard.samples);
                        self.wizard.open = false;
                        self.dirty = true;
                        self.save_and_push_config();
                    }
                }
                UiNotification::ShowSettings => self.show_from_tray(ctx),
                UiNotification::QuitRequested => {
                    self.allow_exit = true;
                    ctx.send_viewport_cmd(ViewportCommand::Close);
                }
            }
        }

        // Keep tray menu responsive while hidden without spinning CPU.
        ctx.request_repaint_after(Duration::from_millis(if self.hidden_to_tray {
            350
        } else {
            150
        }));
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.sync_overlay_viewports(&ctx);

        egui::Panel::top("ab_top_panel").show(ui, |ui| {
            self.render_top_bar(ui);
        });

        egui::CentralPanel::default_margins().show(ui, |ui| {
            egui::ScrollArea::vertical().show(ui, |ui| {
                match self.active_tab {
                    ActiveTab::Overview => self.render_overview_tab(ui),
                    ActiveTab::Calibration => self.render_calibration_tab(ui),
                    ActiveTab::Profiles => self.render_profiles_tab(ui),
                    ActiveTab::Diagnostics => self.render_diagnostics_tab(ui),
                }
                if let Some(banner) = &self.status_banner {
                    ui.add_space(6.0);
                    ui.small(banner);
                }
            });
        });
    }
}
