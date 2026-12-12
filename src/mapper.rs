use clap::ValueEnum;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ValueEnum, Default)]
#[serde(rename_all = "kebab-case")]
pub enum MappingMode {
    #[default]
    Gradient,
    Average,
    Mirror,
    RainbowBar,
}

impl MappingMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::Gradient => "Gradient",
            Self::Average => "Durchschnitt",
            Self::Mirror => "Mirror (1:1)",
            Self::RainbowBar => "Regenbogen-Laufleiste",
        }
    }
}

/// Converts HSV (`h_deg` in `0..360`, `s` and `v` in `0..=1`) to 8-bit RGB.
pub fn hsv_to_rgb(h_deg: f32, s: f32, v: f32) -> (u8, u8, u8) {
    let h = h_deg.rem_euclid(360.0);
    let s = s.clamp(0.0, 1.0);
    let v = v.clamp(0.0, 1.0);
    let c = v * s;
    let x = c * (1.0 - (((h / 60.0).rem_euclid(2.0)) - 1.0).abs());
    let m = v - c;
    let (r1, g1, b1) = match (h / 60.0) as u32 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    (
        ((r1 + m) * 255.0).round().clamp(0.0, 255.0) as u8,
        ((g1 + m) * 255.0).round().clamp(0.0, 255.0) as u8,
        ((b1 + m) * 255.0).round().clamp(0.0, 255.0) as u8,
    )
}

fn rgb_hue_deg(r: u8, g: u8, b: u8) -> f32 {
    let rf = r as f32 / 255.0;
    let gf = g as f32 / 255.0;
    let bf = b as f32 / 255.0;
    let max = rf.max(gf).max(bf);
    let min = rf.min(gf).min(bf);
    let delta = max - min;
    if delta <= 1e-6 {
        0.0
    } else if (max - rf).abs() < 1e-6 {
        60.0 * (((gf - bf) / delta).rem_euclid(6.0))
    } else if (max - gf).abs() < 1e-6 {
        60.0 * (((bf - rf) / delta) + 2.0)
    } else {
        60.0 * (((rf - gf) / delta) + 4.0)
    }
}

/// Appends a full-spectrum rainbow marquee bar across `led_count` LEDs into `out`.
pub fn render_rainbow_bar_into(
    led_count: usize,
    base_hue_deg: f32,
    brightness_pct: u8,
    out: &mut Vec<(u8, u8, u8)>,
) {
    if led_count == 0 {
        return;
    }
    let step = 360.0 / led_count as f32;
    for i in 0..led_count {
        let hue = (base_hue_deg - i as f32 * step).rem_euclid(360.0);
        out.push(scale_brightness(hsv_to_rgb(hue, 1.0, 1.0), brightness_pct));
    }
}

/// Renders a full-spectrum rainbow marquee bar across `led_count` LEDs at `base_hue_deg`.
pub fn render_rainbow_bar(
    led_count: usize,
    base_hue_deg: f32,
    brightness_pct: u8,
) -> Vec<(u8, u8, u8)> {
    let mut out = Vec::with_capacity(led_count);
    render_rainbow_bar_into(led_count, base_hue_deg, brightness_pct, &mut out);
    out
}

#[inline]
pub fn scale_brightness(rgb: (u8, u8, u8), brightness_pct: u8) -> (u8, u8, u8) {
    let pct = brightness_pct.min(100) as u32;
    if pct == 100 {
        return rgb;
    }
    if pct == 0 {
        return (0, 0, 0);
    }
    (
        ((rgb.0 as u32 * pct) / 100) as u8,
        ((rgb.1 as u32 * pct) / 100) as u8,
        ((rgb.2 as u32 * pct) / 100) as u8,
    )
}

/// Maps `source` Corsair LED colors onto `target_len` RAM LEDs with optional brightness scaling.
pub fn map_colors(
    source: &[(u8, u8, u8)],
    target_len: usize,
    mode: MappingMode,
    brightness_pct: u8,
) -> Vec<(u8, u8, u8)> {
    if target_len == 0 {
        return Vec::new();
    }
    if source.is_empty() {
        return vec![(0, 0, 0); target_len];
    }

    let raw = match mode {
        MappingMode::Average => {
            let (mut sr, mut sg, mut sb) = (0u64, 0u64, 0u64);
            for &(r, g, b) in source {
                sr += r as u64;
                sg += g as u64;
                sb += b as u64;
            }
            let n = source.len() as u64;
            let avg = ((sr / n) as u8, (sg / n) as u8, (sb / n) as u8);
            vec![avg; target_len]
        }
        MappingMode::Mirror => (0..target_len)
            .map(|i| source[i % source.len()])
            .collect(),
        MappingMode::Gradient => {
            if source.len() == 1 || target_len == 1 {
                vec![source[0]; target_len]
            } else {
                let src_max = (source.len() - 1) as f64;
                let dst_max = (target_len - 1) as f64;
                (0..target_len)
                    .map(|i| {
                        let pos = (i as f64 / dst_max) * src_max;
                        let lo = pos.floor() as usize;
                        let hi = (lo + 1).min(source.len() - 1);
                        let t = pos - lo as f64;
                        let a = source[lo];
                        let b = source[hi];
                        (
                            lerp_u8(a.0, b.0, t),
                            lerp_u8(a.1, b.1, t),
                            lerp_u8(a.2, b.2, t),
                        )
                    })
                    .collect()
            }
        }
        MappingMode::RainbowBar => {
            if source.iter().all(|&c| c == (0, 0, 0)) {
                return vec![(0, 0, 0); target_len];
            }
            let base_hue = rgb_hue_deg(source[0].0, source[0].1, source[0].2);
            return render_rainbow_bar(target_len, base_hue, brightness_pct);
        }
    };

    raw.into_iter()
        .map(|c| scale_brightness(c, brightness_pct))
        .collect()
}

#[inline]
fn lerp_u8(a: u8, b: u8, t: f64) -> u8 {
    (a as f64 + (b as f64 - a as f64) * t)
        .round()
        .clamp(0.0, 255.0) as u8
}

/// Returns true when the frame changed compared to the last transmitted frame.
pub fn should_send(prev: Option<&[(u8, u8, u8)]>, next: &[(u8, u8, u8)]) -> bool {
    match prev {
        Some(p) => p != next,
        None => true,
    }
}

/// Parses either a single hex color (`#FF00AA` / `FF00AA`) or a comma-separated list interpolated across `target_len` LEDs.
pub fn parse_hex_colors(spec: &str, target_len: usize) -> Result<Vec<(u8, u8, u8)>, String> {
    let parts: Vec<&str> = spec
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    if parts.is_empty() {
        return Err("Leere Farbangabe".to_string());
    }
    let mut stops = Vec::with_capacity(parts.len());
    for part in parts {
        stops.push(parse_single_hex(part)?);
    }
    if stops.len() == 1 {
        Ok(vec![stops[0]; target_len])
    } else if stops.len() == target_len {
        Ok(stops)
    } else {
        Ok(map_colors(&stops, target_len, MappingMode::Gradient, 100))
    }
}

pub fn parse_single_hex(s: &str) -> Result<(u8, u8, u8), String> {
    let hex = s.trim().strip_prefix('#').unwrap_or(s.trim());
    if hex.len() != 6 {
        return Err(format!("Ungültige Hex-Farbe '{s}' (erwartet #RRGGBB)"));
    }
    let r = u8::from_str_radix(&hex[0..2], 16)
        .map_err(|_| format!("Ungültiger Rot-Anteil in '{s}'"))?;
    let g = u8::from_str_radix(&hex[2..4], 16)
        .map_err(|_| format!("Ungültiger Grün-Anteil in '{s}'"))?;
    let b = u8::from_str_radix(&hex[4..6], 16)
        .map_err(|_| format!("Ungültiger Blau-Anteil in '{s}'"))?;
    Ok((r, g, b))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn average_mapping_computes_mean() {
        let src = [(200, 100, 0), (0, 100, 200)];
        let out = map_colors(&src, 4, MappingMode::Average, 100);
        assert_eq!(out, vec![(100, 100, 100); 4]);
    }

    #[test]
    fn gradient_mapping_interpolates_endpoints() {
        let src = [(255, 0, 0), (0, 0, 255)];
        let out = map_colors(&src, 3, MappingMode::Gradient, 100);
        assert_eq!(out, vec![(255, 0, 0), (128, 0, 128), (0, 0, 255)]);
    }

    #[test]
    fn brightness_scaling_works() {
        let src = [(200, 100, 50)];
        let out = map_colors(&src, 2, MappingMode::Mirror, 50);
        assert_eq!(out, vec![(100, 50, 25), (100, 50, 25)]);
    }

    #[test]
    fn delta_suppression_skips_identical_frames() {
        let frame = vec![(10, 20, 30), (40, 50, 60)];
        assert!(should_send(None, &frame));
        assert!(!should_send(Some(&frame), &frame));
        let changed = vec![(10, 20, 31), (40, 50, 60)];
        assert!(should_send(Some(&frame), &changed));
    }

    #[test]
    fn parse_hex_colors_supports_single_and_gradient() {
        assert_eq!(
            parse_hex_colors("#FF8000", 2).unwrap(),
            vec![(255, 128, 0), (255, 128, 0)]
        );
        assert_eq!(
            parse_hex_colors("FF0000,00FF00", 3).unwrap(),
            vec![(255, 0, 0), (128, 128, 0), (0, 255, 0)]
        );
    }

    #[test]
    fn rainbow_bar_spans_full_spectrum_and_scrolls_forward() {
        let bar0 = render_rainbow_bar(8, 0.0, 100);
        assert_eq!(bar0.len(), 8);
        assert_eq!(bar0[0], (255, 0, 0));
        // Shifting base_hue by +45 deg advances LED 0's color into LED 1
        let bar1 = render_rainbow_bar(8, 45.0, 100);
        assert_eq!(bar1[1], bar0[0]);
        assert_eq!(bar1[2], bar0[1]);
        assert_ne!(bar0[0], bar0[4]);

        let half = render_rainbow_bar(8, 0.0, 50);
        assert_eq!(half[0], (127, 0, 0));
        let off = render_rainbow_bar(8, 0.0, 0);
        assert_eq!(off, vec![(0, 0, 0); 8]);
    }

    #[test]
    fn mapping_mode_kebab_case_compat() {
        #[derive(Serialize, Deserialize, PartialEq, Debug)]
        struct Wrap {
            mode: MappingMode,
        }
        for (txt, expected) in [
            ("mode = \"gradient\"\n", MappingMode::Gradient),
            ("mode = \"average\"\n", MappingMode::Average),
            ("mode = \"mirror\"\n", MappingMode::Mirror),
            ("mode = \"rainbow-bar\"\n", MappingMode::RainbowBar),
        ] {
            let parsed: Wrap = toml::from_str(txt).unwrap();
            assert_eq!(parsed.mode, expected);
            assert_eq!(toml::to_string(&parsed).unwrap(), txt);
        }
    }
}
