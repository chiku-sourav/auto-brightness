use crate::config::{
    AppConfig, BackendPreference, ColorTempMode, ManualOverrideMode, PowerSource,
};
use crate::curve::{evaluate_brightness, evaluate_kelvin};
use crate::light::AmbientEstimate;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct DisplayCapabilities {
    pub supports_builtin_backlight: bool,
    pub supports_ddc: bool,
    pub supports_gamma_ramp: bool,
    pub supports_overlay: bool,
    pub supports_color_temp: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DisplaySnapshot {
    pub id: String,
    pub name: String,
    pub is_builtin: bool,
    pub generation: u64,
    pub current_hardware_pct: Option<f32>,
    pub capabilities: DisplayCapabilities,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MonitorRuntimeState {
    pub last_applied_hardware_pct: Option<f32>,
    pub last_applied_software_factor: f32,
    pub last_applied_kelvin: u32,
    pub paused_until_secs: Option<f64>,
    pub paused_at_ambient: Option<f32>,
    pub adaptive_offset_pct: f32,
    pub last_adaptive_update_secs: Option<f64>,
}

impl Default for MonitorRuntimeState {
    fn default() -> Self {
        Self {
            last_applied_hardware_pct: None,
            last_applied_software_factor: 1.0,
            last_applied_kelvin: 6500,
            paused_until_secs: None,
            paused_at_ambient: None,
            adaptive_offset_pct: 0.0,
            last_adaptive_update_secs: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum MonitorSkipReason {
    Disabled,
    PausedManualOverride { remaining_secs: u64 },
    WithinDeadband { delta_pct: f32 },
}

#[derive(Debug, Clone, PartialEq)]
pub struct MonitorDecision {
    pub monitor_id: String,
    pub generation: u64,
    pub target_hardware_pct: Option<f32>,
    pub target_software_factor: f32,
    pub target_kelvin: u32,
    pub preferred_backend: BackendPreference,
    pub skip_reason: Option<MonitorSkipReason>,
    pub manual_override_detected: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct EngineDecision {
    pub smoothed_ambient: f32,
    pub fast_jump: bool,
    pub monitor_decisions: Vec<MonitorDecision>,
}

/// Pure deterministic state machine for ambient smoothing, curve evaluation, hysteresis, and manual overrides.
#[derive(Debug, Clone, Default)]
pub struct AutoBrightnessEngine {
    smoothed_ambient: Option<f32>,
    last_committed_ambient: Option<f32>,
    states: HashMap<String, MonitorRuntimeState>,
}

pub struct SampleContext<'a> {
    pub cfg: &'a AppConfig,
    pub estimate: &'a AmbientEstimate,
    pub displays: &'a [DisplaySnapshot],
    pub power: PowerSource,
    pub os_night_light_active: bool,
    pub now_secs: f64,
    pub force_apply: bool,
}

impl AutoBrightnessEngine {
    pub fn smoothed_ambient(&self) -> Option<f32> {
        self.smoothed_ambient
    }

    pub fn monitor_state(&self, id: &str) -> Option<&MonitorRuntimeState> {
        self.states.get(id)
    }

    pub fn clear_manual_pause(&mut self, id: &str) {
        if let Some(state) = self.states.get_mut(id) {
            state.paused_until_secs = None;
            state.paused_at_ambient = None;
        }
    }

    pub fn reset_adaptive_offsets(&mut self) {
        for state in self.states.values_mut() {
            state.adaptive_offset_pct = 0.0;
        }
    }

    /// Process a fresh ambient sample across all discovered monitors.
    pub fn process_sample(&mut self, input: SampleContext<'_>) -> EngineDecision {
        let SampleContext {
            cfg,
            estimate,
            displays,
            power,
            os_night_light_active,
            now_secs,
            force_apply,
        } = input;
        let prev_smoothed = self.smoothed_ambient;
        let smoothed_ambient = match prev_smoothed {
            Some(prev) => {
                let alpha = cfg.control.ewma_alpha;
                alpha * estimate.ambient + (1.0 - alpha) * prev
            }
            None => estimate.ambient,
        };
        self.smoothed_ambient = Some(smoothed_ambient);

        let fast_jump = self
            .last_committed_ambient
            .map(|last| (smoothed_ambient - last).abs() >= cfg.control.fast_jump_ambient_delta)
            .unwrap_or(true);

        let profile = cfg.profile_for(power);
        let mut decisions = Vec::with_capacity(displays.len());

        for display in displays {
            let mon_cfg = cfg.monitors.get(&display.id);
            if let Some(mc) = mon_cfg
                && !mc.enabled
            {
                decisions.push(MonitorDecision {
                    monitor_id: display.id.clone(),
                    generation: display.generation,
                    target_hardware_pct: None,
                    target_software_factor: 1.0,
                    target_kelvin: 6500,
                    preferred_backend: mc.backend_preference,
                    skip_reason: Some(MonitorSkipReason::Disabled),
                    manual_override_detected: false,
                });
                continue;
            }

            let state = self.states.entry(display.id.clone()).or_default();
            decay_adaptive_offset(state, cfg, now_secs);

            let curve = mon_cfg
                .and_then(|m| m.custom_curve.as_deref())
                .unwrap_or(&cfg.curve);

            let raw_target_pct = evaluate_brightness(curve, smoothed_ambient);
            let monitor_offset = mon_cfg.map(|m| m.offset_pct).unwrap_or(0.0);

            // Detect manual override if hardware reports a different value than we last set.
            let mut manual_override_detected = false;
            if let (Some(actual_hw), Some(expected_hw)) =
                (display.current_hardware_pct, state.last_applied_hardware_pct)
            {
                let diff = actual_hw - expected_hw;
                if diff.abs() >= cfg.control.manual_override_threshold_pct {
                    manual_override_detected = true;
                    match cfg.control.manual_override_mode {
                        ManualOverrideMode::CooldownPause => {
                            state.paused_until_secs =
                                Some(now_secs + cfg.control.manual_override_cooldown_secs as f64);
                            state.paused_at_ambient = Some(smoothed_ambient);
                        }
                        ManualOverrideMode::AdaptiveOffset => {
                            let new_offset = (state.adaptive_offset_pct + diff).clamp(
                                -cfg.control.adaptive_offset_max_pct,
                                cfg.control.adaptive_offset_max_pct,
                            );
                            state.adaptive_offset_pct = new_offset;
                            state.last_adaptive_update_secs = Some(now_secs);
                        }
                        ManualOverrideMode::Ignore => {}
                    }
                    // Align expectation with hardware so we don't re-trigger immediately.
                    state.last_applied_hardware_pct = Some(actual_hw);
                }
            }

            // Check manual cooldown pause (broken early if ambient shifts significantly or forced).
            if !force_apply && let Some(until) = state.paused_until_secs {
                let ambient_broke_pause = state
                    .paused_at_ambient
                    .map(|a| {
                        (smoothed_ambient - a).abs()
                            >= cfg.control.manual_override_break_ambient_delta
                    })
                    .unwrap_or(false);
                if now_secs < until && !ambient_broke_pause {
                    let remaining_secs = (until - now_secs).ceil().max(0.0) as u64;
                    decisions.push(MonitorDecision {
                        monitor_id: display.id.clone(),
                        generation: display.generation,
                        target_hardware_pct: None,
                        target_software_factor: state.last_applied_software_factor,
                        target_kelvin: state.last_applied_kelvin,
                        preferred_backend: mon_cfg
                            .map(|m| m.backend_preference)
                            .unwrap_or(BackendPreference::Auto),
                        skip_reason: Some(MonitorSkipReason::PausedManualOverride { remaining_secs }),
                        manual_override_detected,
                    });
                    continue;
                } else {
                    state.paused_until_secs = None;
                    state.paused_at_ambient = None;
                }
            }

            let min_pct = profile
                .min_brightness_pct
                .max(mon_cfg.map(|m| m.min_brightness_pct).unwrap_or(0.0));
            let max_pct = profile
                .max_brightness_pct
                .min(mon_cfg.map(|m| m.max_brightness_pct).unwrap_or(100.0))
                .max(min_pct);

            let desired_total = (raw_target_pct + monitor_offset + state.adaptive_offset_pct)
                .clamp(0.0, 100.0);

            let has_hw = display.capabilities.supports_builtin_backlight
                || display.capabilities.supports_ddc;

            let (target_hw, target_sw_factor) = split_hardware_and_software(
                desired_total,
                min_pct,
                max_pct,
                has_hw,
                profile.allow_software_dimming
                    && (display.capabilities.supports_gamma_ramp
                        || display.capabilities.supports_overlay),
                profile.software_min_factor,
                mon_cfg
                    .map(|m| m.backend_preference)
                    .unwrap_or(BackendPreference::Auto),
            );

            let target_kelvin = if cfg.color_temp.enabled
                && !(cfg.color_temp.defer_to_os_night_light && os_night_light_active)
                && display.capabilities.supports_color_temp
            {
                match cfg.color_temp.mode {
                    ColorTempMode::AmbientLinked => evaluate_kelvin(&cfg.color_temp.curve, smoothed_ambient)
                        .clamp(cfg.color_temp.min_kelvin, cfg.color_temp.max_kelvin),
                    ColorTempMode::Fixed => cfg.color_temp.fixed_kelvin,
                }
            } else {
                6500
            };

            // Hysteresis deadband check.
            let current_ref = display
                .current_hardware_pct
                .or(state.last_applied_hardware_pct);
            let hw_delta = match (target_hw, current_ref) {
                (Some(t), Some(c)) => (t - c).abs(),
                (Some(_), None) => 100.0,
                (None, _) => 0.0,
            };
            let sw_delta_pct = ((target_sw_factor - state.last_applied_software_factor) * 100.0).abs();
            let kelvin_delta = target_kelvin.abs_diff(state.last_applied_kelvin);
            let effective_delta = hw_delta.max(sw_delta_pct);

            if !force_apply
                && !fast_jump
                && effective_delta < cfg.control.deadband_pct
                && kelvin_delta < 150
            {
                decisions.push(MonitorDecision {
                    monitor_id: display.id.clone(),
                    generation: display.generation,
                    target_hardware_pct: None,
                    target_software_factor: state.last_applied_software_factor,
                    target_kelvin: state.last_applied_kelvin,
                    preferred_backend: mon_cfg
                        .map(|m| m.backend_preference)
                        .unwrap_or(BackendPreference::Auto),
                    skip_reason: Some(MonitorSkipReason::WithinDeadband {
                        delta_pct: effective_delta,
                    }),
                    manual_override_detected,
                });
                continue;
            }

            if let Some(hw) = target_hw {
                state.last_applied_hardware_pct = Some(hw);
            }
            state.last_applied_software_factor = target_sw_factor;
            state.last_applied_kelvin = target_kelvin;

            decisions.push(MonitorDecision {
                monitor_id: display.id.clone(),
                generation: display.generation,
                target_hardware_pct: target_hw,
                target_software_factor: target_sw_factor,
                target_kelvin,
                preferred_backend: mon_cfg
                    .map(|m| m.backend_preference)
                    .unwrap_or(BackendPreference::Auto),
                skip_reason: None,
                manual_override_detected,
            });
        }

        if decisions.iter().any(|d| d.skip_reason.is_none()) {
            self.last_committed_ambient = Some(smoothed_ambient);
        }

        EngineDecision {
            smoothed_ambient,
            fast_jump,
            monitor_decisions: decisions,
        }
    }
}

fn decay_adaptive_offset(state: &mut MonitorRuntimeState, cfg: &AppConfig, now_secs: f64) {
    let Some(last) = state.last_adaptive_update_secs else {
        return;
    };
    let elapsed_hours = ((now_secs - last).max(0.0)) / 3600.0;
    let decay = (cfg.control.adaptive_offset_decay_per_hour as f64 * elapsed_hours) as f32;
    if state.adaptive_offset_pct > 0.0 {
        state.adaptive_offset_pct = (state.adaptive_offset_pct - decay).max(0.0);
    } else if state.adaptive_offset_pct < 0.0 {
        state.adaptive_offset_pct = (state.adaptive_offset_pct + decay).min(0.0);
    }
    state.last_adaptive_update_secs = Some(now_secs);
}

fn split_hardware_and_software(
    desired_total_pct: f32,
    min_pct: f32,
    max_pct: f32,
    has_hw: bool,
    has_sw: bool,
    sw_min_factor: f32,
    pref: BackendPreference,
) -> (Option<f32>, f32) {
    let force_software_only = matches!(
        pref,
        BackendPreference::SoftwareGamma | BackendPreference::SoftwareOverlay
    );

    if !has_hw || force_software_only {
        if has_sw {
            let factor = (desired_total_pct / 100.0).clamp(sw_min_factor, 1.0);
            return (None, factor);
        }
        return (None, 1.0);
    }

    if desired_total_pct >= min_pct || !has_sw {
        return (Some(desired_total_pct.clamp(min_pct, max_pct)), 1.0);
    }

    // Sub-minimum dimming: pin hardware at min_pct and scale software factor smoothly below it.
    let ratio = if min_pct > 1.0 {
        desired_total_pct / min_pct
    } else {
        1.0
    };
    let factor = ratio.clamp(sw_min_factor, 1.0);
    (Some(min_pct), factor)
}

#[derive(Debug, Clone, PartialEq)]
pub struct TransitionStep {
    pub monitor_id: String,
    pub generation: u64,
    pub hardware_pct: Option<f32>,
    pub software_factor: f32,
    pub kelvin: u32,
    pub is_final: bool,
}

#[derive(Debug, Clone)]
struct ActiveTransition {
    monitor_id: String,
    generation: u64,
    is_ddc: bool,
    start_secs: f64,
    duration_secs: f64,
    from_hw: Option<f32>,
    to_hw: Option<f32>,
    from_sw: f32,
    to_sw: f32,
    from_kelvin: u32,
    to_kelvin: u32,
    last_ddc_emit_secs: f64,
    last_ddc_hw_emitted: Option<f32>,
}

#[derive(Debug, Clone)]
pub struct TransitionRequest {
    pub monitor_id: String,
    pub generation: u64,
    pub is_ddc: bool,
    pub from_hw: Option<f32>,
    pub to_hw: Option<f32>,
    pub from_sw: f32,
    pub to_sw: f32,
    pub from_kelvin: u32,
    pub to_kelvin: u32,
    pub duration_ms: u64,
    pub now_secs: f64,
}

/// Manages smooth eased transitions and rate-limits slow DDC/CI I2C updates.
#[derive(Debug, Default)]
pub struct TransitionManager {
    active: HashMap<String, ActiveTransition>,
}

impl TransitionManager {
    pub fn schedule(&mut self, req: TransitionRequest) {
        self.active.insert(
            req.monitor_id.clone(),
            ActiveTransition {
                monitor_id: req.monitor_id,
                generation: req.generation,
                is_ddc: req.is_ddc,
                start_secs: req.now_secs,
                duration_secs: (req.duration_ms as f64) / 1000.0,
                from_hw: req.from_hw,
                to_hw: req.to_hw,
                from_sw: req.from_sw,
                to_sw: req.to_sw,
                from_kelvin: req.from_kelvin,
                to_kelvin: req.to_kelvin,
                last_ddc_emit_secs: req.now_secs - 10.0,
                last_ddc_hw_emitted: req.from_hw,
            },
        );
    }

    pub fn has_active(&self) -> bool {
        !self.active.is_empty()
    }

    pub fn tick(
        &mut self,
        now_secs: f64,
        ddc_step_interval_ms: u64,
        ddc_min_step_pct: f32,
    ) -> Vec<TransitionStep> {
        let mut steps = Vec::new();
        let mut completed = Vec::new();
        let ddc_interval_secs = (ddc_step_interval_ms as f64) / 1000.0;

        for (id, tr) in &mut self.active {
            let raw_t = if tr.duration_secs <= 1e-4 {
                1.0
            } else {
                ((now_secs - tr.start_secs) / tr.duration_secs).clamp(0.0, 1.0)
            };
            // Smoothstep easing.
            let eased = (raw_t * raw_t * (3.0 - 2.0 * raw_t)) as f32;
            let is_final = raw_t >= 1.0;

            let hw = match (tr.from_hw, tr.to_hw) {
                (Some(a), Some(b)) => Some(a + (b - a) * eased),
                (_, Some(b)) => Some(b),
                _ => None,
            };
            let sw = tr.from_sw + (tr.to_sw - tr.from_sw) * eased;
            let kelvin =
                (tr.from_kelvin as f32 + (tr.to_kelvin as f32 - tr.from_kelvin as f32) * eased)
                    .round() as u32;

            if tr.is_ddc && !is_final {
                let elapsed_since_emit = now_secs - tr.last_ddc_emit_secs;
                let step_delta = match (hw, tr.last_ddc_hw_emitted) {
                    (Some(cur), Some(prev)) => (cur - prev).abs(),
                    _ => 100.0,
                };
                if elapsed_since_emit < ddc_interval_secs || step_delta < ddc_min_step_pct {
                    continue;
                }
            }

            tr.last_ddc_emit_secs = now_secs;
            if let Some(v) = hw {
                tr.last_ddc_hw_emitted = Some(v);
            }

            steps.push(TransitionStep {
                monitor_id: tr.monitor_id.clone(),
                generation: tr.generation,
                hardware_pct: hw,
                software_factor: sw,
                kelvin,
                is_final,
            });

            if is_final {
                completed.push(id.clone());
            }
        }

        for id in completed {
            self.active.remove(&id);
        }

        steps
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::light::EstimationSource;

    fn sample_display(id: &str, hw: f32) -> DisplaySnapshot {
        DisplaySnapshot {
            id: id.to_string(),
            name: "Main".to_string(),
            is_builtin: true,
            generation: 1,
            current_hardware_pct: Some(hw),
            capabilities: DisplayCapabilities {
                supports_builtin_backlight: true,
                supports_ddc: false,
                supports_gamma_ramp: true,
                supports_overlay: false,
                supports_color_temp: true,
            },
        }
    }

    fn est(ambient: f32) -> AmbientEstimate {
        AmbientEstimate {
            ambient,
            raw_linear_luma: ambient,
            exposure_ev_proxy: None,
            source: EstimationSource::AutoExposureLuma,
            clipped_fraction: 0.0,
        }
    }

    #[test]
    fn deadband_skips_small_changes_and_manual_override_pauses() {
        let cfg = AppConfig::default();
        let mut engine = AutoBrightnessEngine::default();

        // First sample applies.
        let est1 = est(0.5);
        let disp1 = [sample_display("eDP-1", 50.0)];
        let d1 = engine.process_sample(SampleContext {
            cfg: &cfg,
            estimate: &est1,
            displays: &disp1,
            power: PowerSource::Ac,
            os_night_light_active: false,
            now_secs: 100.0,
            force_apply: false,
        });
        assert!(d1.monitor_decisions[0].skip_reason.is_none());
        let expected_first = d1.monitor_decisions[0].target_hardware_pct.unwrap();

        // Small change inside deadband gets skipped.
        let est2 = est(0.51);
        let disp2 = [sample_display("eDP-1", expected_first)];
        let d2 = engine.process_sample(SampleContext {
            cfg: &cfg,
            estimate: &est2,
            displays: &disp2,
            power: PowerSource::Ac,
            os_night_light_active: false,
            now_secs: 160.0,
            force_apply: false,
        });
        assert!(matches!(
            d2.monitor_decisions[0].skip_reason,
            Some(MonitorSkipReason::WithinDeadband { .. })
        ));

        // User presses brightness key down to 25% -> manual override triggers pause.
        let est3 = est(0.55);
        let disp3 = [sample_display("eDP-1", 25.0)];
        let d3 = engine.process_sample(SampleContext {
            cfg: &cfg,
            estimate: &est3,
            displays: &disp3,
            power: PowerSource::Ac,
            os_night_light_active: false,
            now_secs: 220.0,
            force_apply: false,
        });
        assert!(d3.monitor_decisions[0].manual_override_detected);
        assert!(matches!(
            d3.monitor_decisions[0].skip_reason,
            Some(MonitorSkipReason::PausedManualOverride { .. })
        ));
    }

    #[test]
    fn adaptive_offset_learns_user_preference() {
        let mut cfg = AppConfig::default();
        cfg.control.manual_override_mode = ManualOverrideMode::AdaptiveOffset;
        let mut engine = AutoBrightnessEngine::default();

        let est1 = est(0.5);
        let disp1 = [sample_display("eDP-1", 50.0)];
        let d1 = engine.process_sample(SampleContext {
            cfg: &cfg,
            estimate: &est1,
            displays: &disp1,
            power: PowerSource::Ac,
            os_night_light_active: false,
            now_secs: 100.0,
            force_apply: true,
        });
        let applied = d1.monitor_decisions[0].target_hardware_pct.unwrap();

        // User raises brightness by +10%.
        let disp2 = [sample_display("eDP-1", applied + 10.0)];
        let d2 = engine.process_sample(SampleContext {
            cfg: &cfg,
            estimate: &est1,
            displays: &disp2,
            power: PowerSource::Ac,
            os_night_light_active: false,
            now_secs: 160.0,
            force_apply: true,
        });
        assert!(d2.monitor_decisions[0].manual_override_detected);
        let adapted = d2.monitor_decisions[0].target_hardware_pct.unwrap();
        assert!((adapted - (applied + 10.0)).abs() < 1.0);
    }

    #[test]
    fn ddc_transitions_are_rate_limited_until_final_step() {
        let mut tm = TransitionManager::default();
        tm.schedule(TransitionRequest {
            monitor_id: "DP-1".to_string(),
            generation: 1,
            is_ddc: true,
            from_hw: Some(20.0),
            to_hw: Some(80.0),
            from_sw: 1.0,
            to_sw: 1.0,
            from_kelvin: 6500,
            to_kelvin: 6500,
            duration_ms: 1000,
            now_secs: 0.0,
        });
        let s0 = tm.tick(0.05, 110, 2.0);
        assert!(s0.len() <= 1);
        let s_mid = tm.tick(0.5, 110, 2.0);
        assert_eq!(s_mid.len(), 1);
        assert!(!s_mid[0].is_final);
        let s_end = tm.tick(1.0, 110, 2.0);
        assert_eq!(s_end.len(), 1);
        assert!(s_end[0].is_final);
        assert!((s_end[0].hardware_pct.unwrap() - 80.0).abs() < 1e-4);
        assert!(!tm.has_active());
    }
}
