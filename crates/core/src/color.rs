/// Convert color temperature in Kelvin [1900, 10000] into normalized RGB channel multipliers.
pub fn kelvin_to_rgb(kelvin: u32) -> [f32; 3] {
    let temp = (kelvin.clamp(1900, 10_000) as f32) / 100.0;

    let red = if temp <= 66.0 {
        255.0
    } else {
        let r = temp - 60.0;
        329.698_73 * r.powf(-0.133_204_76)
    };

    let green = if temp <= 66.0 {
        99.470_8 * temp.ln() - 161.119_57
    } else {
        let g = temp - 60.0;
        288.122_16 * g.powf(-0.075_514_85)
    };

    let blue = if temp >= 66.0 {
        255.0
    } else if temp <= 19.0 {
        0.0
    } else {
        let b = temp - 10.0;
        138.517_73 * b.ln() - 305.044_8
    };

    [
        (red.clamp(0.0, 255.0)) / 255.0,
        (green.clamp(0.0, 255.0)) / 255.0,
        (blue.clamp(0.0, 255.0)) / 255.0,
    ]
}

/// Build 16-bit RGB LUT gamma ramps (e.g. Win32 SetDeviceGammaRamp, X11 RandR, wlroots).
pub fn build_gamma_ramp_u16(kelvin: u32, brightness_factor: f32, size: usize) -> [Vec<u16>; 3] {
    let floats = build_gamma_ramp_f32(kelvin, brightness_factor, size);
    floats.map(|channel| {
        channel
            .into_iter()
            .map(|v| (v.clamp(0.0, 1.0) * 65535.0).round() as u16)
            .collect()
    })
}

/// Build floating-point RGB LUT gamma ramps (e.g. macOS CGSetDisplayTransferByTable).
pub fn build_gamma_ramp_f32(kelvin: u32, brightness_factor: f32, size: usize) -> [Vec<f32>; 3] {
    let size = size.max(2);
    let factor = brightness_factor.clamp(0.05, 1.0);
    let [mr, mg, mb] = kelvin_to_rgb(kelvin);
    let denom = (size - 1) as f32;

    let mut r = Vec::with_capacity(size);
    let mut g = Vec::with_capacity(size);
    let mut b = Vec::with_capacity(size);

    for i in 0..size {
        let base = (i as f32) / denom;
        r.push((base * mr * factor).clamp(0.0, 1.0));
        g.push((base * mg * factor).clamp(0.0, 1.0));
        b.push((base * mb * factor).clamp(0.0, 1.0));
    }
    [r, g, b]
}

/// Convert a software dimming multiplier [0.10, 1.0] into black-overlay opacity [0.0, 0.90].
pub fn overlay_alpha_from_factor(brightness_factor: f32) -> f32 {
    (1.0 - brightness_factor.clamp(0.10, 1.0)).clamp(0.0, 0.90)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kelvin_6500_is_near_neutral_and_warm_reduces_blue() {
        let neutral = kelvin_to_rgb(6500);
        let warm = kelvin_to_rgb(3500);
        assert!(neutral[0] > 0.95 && neutral[1] > 0.95 && neutral[2] > 0.95);
        assert!(warm[2] < warm[0] * 0.65);
    }

    #[test]
    fn gamma_ramp_scales_linearly_and_respects_size() {
        let ramp = build_gamma_ramp_u16(6500, 0.5, 256);
        assert_eq!(ramp[0].len(), 256);
        assert_eq!(ramp[0][0], 0);
        assert!(ramp[0][255] > 30_000 && ramp[0][255] < 34_000);
    }
}
