use crate::config::{ColorTempPoint, CurvePoint};

/// Evaluate target brightness percentage [0.0, 100.0] using monotonic PCHIP interpolation.
pub fn evaluate_brightness(points: &[CurvePoint], ambient: f32) -> f32 {
    let xs: Vec<f32> = points.iter().map(|p| p.ambient).collect();
    let ys: Vec<f32> = points.iter().map(|p| p.brightness).collect();
    evaluate_pchip(&xs, &ys, ambient, 50.0).clamp(0.0, 100.0)
}

/// Evaluate target color temperature in Kelvin using monotonic PCHIP interpolation.
pub fn evaluate_kelvin(points: &[ColorTempPoint], ambient: f32) -> u32 {
    let xs: Vec<f32> = points.iter().map(|p| p.ambient).collect();
    let ys: Vec<f32> = points.iter().map(|p| p.kelvin as f32).collect();
    evaluate_pchip(&xs, &ys, ambient, 6500.0)
        .round()
        .clamp(1900.0, 10_000.0) as u32
}

/// Build a sanitized, monotonic calibration curve from user-captured (ambient, brightness) samples.
pub fn build_calibration_curve(samples: &[(f32, f32)]) -> Vec<CurvePoint> {
    if samples.is_empty() {
        return crate::config::default_brightness_curve();
    }
    let mut pts: Vec<CurvePoint> = samples
        .iter()
        .map(|(a, b)| CurvePoint {
            ambient: a.clamp(0.0, 1.0),
            brightness: b.clamp(0.0, 100.0),
        })
        .collect();
    pts.sort_by(|a, b| a.ambient.total_cmp(&b.ambient));
    pts.dedup_by(|a, b| (a.ambient - b.ambient).abs() < 1e-3);
    for i in 1..pts.len() {
        if pts[i].brightness < pts[i - 1].brightness {
            pts[i].brightness = pts[i - 1].brightness;
        }
    }
    pts
}

/// Fritsch-Carlson monotonic Piecewise Cubic Hermite Interpolating Polynomial (PCHIP).
fn evaluate_pchip(xs: &[f32], ys: &[f32], x: f32, fallback: f32) -> f32 {
    let n = xs.len().min(ys.len());
    if n == 0 {
        return fallback;
    }
    if n == 1 || x <= xs[0] {
        return ys[0];
    }
    if x >= xs[n - 1] {
        return ys[n - 1];
    }
    if n == 2 {
        let span = (xs[1] - xs[0]).max(1e-6);
        let t = ((x - xs[0]) / span).clamp(0.0, 1.0);
        return ys[0] + t * (ys[1] - ys[0]);
    }

    let mut slopes = vec![0.0_f32; n - 1];
    let mut h = vec![0.0_f32; n - 1];
    for i in 0..(n - 1) {
        h[i] = (xs[i + 1] - xs[i]).max(1e-6);
        slopes[i] = (ys[i + 1] - ys[i]) / h[i];
    }

    let mut tangents = vec![0.0_f32; n];
    for i in 1..(n - 1) {
        if slopes[i - 1] * slopes[i] > 0.0 {
            let w1 = 2.0 * h[i] + h[i - 1];
            let w2 = h[i] + 2.0 * h[i - 1];
            tangents[i] = (w1 + w2) / (w1 / slopes[i - 1] + w2 / slopes[i]);
        }
    }
    tangents[0] = endpoint_slope(h[0], h[1], slopes[0], slopes[1]);
    tangents[n - 1] = endpoint_slope(h[n - 2], h[n - 3], slopes[n - 2], slopes[n - 3]);

    // Locate segment containing x.
    let seg = match xs.binary_search_by(|probe| probe.total_cmp(&x)) {
        Ok(idx) => return ys[idx],
        Err(ins) => (ins.saturating_sub(1)).min(n - 2),
    };

    let dx = h[seg];
    let t = ((x - xs[seg]) / dx).clamp(0.0, 1.0);
    let t2 = t * t;
    let t3 = t2 * t;

    let h00 = 2.0 * t3 - 3.0 * t2 + 1.0;
    let h10 = t3 - 2.0 * t2 + t;
    let h01 = -2.0 * t3 + 3.0 * t2;
    let h11 = t3 - t2;

    h00 * ys[seg] + h10 * dx * tangents[seg] + h01 * ys[seg + 1] + h11 * dx * tangents[seg + 1]
}

fn endpoint_slope(h0: f32, h1: f32, s0: f32, s1: f32) -> f32 {
    let d = ((2.0 * h0 + h1) * s0 - h0 * s1) / (h0 + h1).max(1e-6);
    if d.signum() != s0.signum() {
        0.0
    } else if (s0.signum() != s1.signum()) && (d.abs() > 3.0 * s0.abs()) {
        3.0 * s0
    } else {
        d
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::default_brightness_curve;

    #[test]
    fn pchip_is_monotonic_and_interpolates_endpoints() {
        let curve = default_brightness_curve();
        assert!((evaluate_brightness(&curve, 0.0) - 12.0).abs() < 1e-4);
        assert!((evaluate_brightness(&curve, 1.0) - 100.0).abs() < 1e-4);

        let mut prev = 0.0;
        for step in 0..=100 {
            let ambient = step as f32 / 100.0;
            let val = evaluate_brightness(&curve, ambient);
            assert!(val >= prev - 1e-4, "non-monotonic at {ambient}: {val} < {prev}");
            prev = val;
        }
    }
}
