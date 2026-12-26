//! Background border color sampling and luminance contrast helpers for in-place overlays.

fn srgb_relative_luminance(r: u8, g: u8, b: u8) -> f64 {
    let to_lin = |c: u8| {
        let v = c as f64 / 255.0;
        if v <= 0.03928 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * to_lin(r) + 0.7152 * to_lin(g) + 0.0722 * to_lin(b)
}

/// Detect common OS / browser text-selection highlight blues (e.g. `#0078D7`, `#3390FF`, `#ACCEF7`)
/// so selection overlay background sampling avoids painting the overlay solid selection-blue.
fn is_selection_highlight_rgb(p: [u8; 3]) -> bool {
    let r = p[0] as i32;
    let g = p[1] as i32;
    let b = p[2] as i32;
    b >= 140 && b > r + 35 && b > g + 15
}

pub(super) fn sample_subrect_border_color(
    rgb: &image::RgbImage,
    bx: i32,
    by: i32,
    bw: i32,
    bh: i32,
) -> (String, String, bool) {
    let (iw, ih) = rgb.dimensions();
    if iw == 0 || ih == 0 {
        return ("#ffffff".into(), "#211f1c".into(), false);
    }
    let x0 = (bx - 3).clamp(0, iw as i32 - 1) as u32;
    let y0 = (by - 3).clamp(0, ih as i32 - 1) as u32;
    let x1 = (bx + bw + 3).clamp(x0 as i32 + 1, iw as i32) as u32;
    let y1 = (by + bh + 3).clamp(y0 as i32 + 1, ih as i32) as u32;
    sample_rgb_rect_border_color(rgb, x0, y0, x1 - x0, y1 - y0, false)
}

pub(super) fn sample_rgb_border_color(
    rgb: &image::RgbImage,
    filter_selection_blue: bool,
) -> (String, String, bool) {
    let (w, h) = rgb.dimensions();
    sample_rgb_rect_border_color(rgb, 0, 0, w, h, filter_selection_blue)
}

fn sample_rgb_rect_border_color(
    rgb: &image::RgbImage,
    rx: u32,
    ry: u32,
    w: u32,
    h: u32,
    filter_selection_blue: bool,
) -> (String, String, bool) {
    let fallback = ("#ffffff".to_string(), "#211f1c".to_string(), false);
    let (iw, ih) = rgb.dimensions();
    if w == 0 || h == 0 || rx >= iw || ry >= ih {
        return fallback;
    }
    let w = w.min(iw - rx);
    let h = h.min(ih - ry);
    // Quantize border pixels into 4-bit-per-channel color buckets and pick the dominant
    // background cluster (avoids synthesizing fake colors from independent R/G/B medians).
    let mut all_buckets: std::collections::HashMap<u16, (u32, u64, u64, u64)> =
        std::collections::HashMap::new();
    let mut clean_buckets: std::collections::HashMap<u16, (u32, u64, u64, u64)> =
        std::collections::HashMap::new();
    let mut push_px = |p: [u8; 3]| {
        let key =
            (((p[0] >> 4) as u16) << 8) | (((p[1] >> 4) as u16) << 4) | ((p[2] >> 4) as u16);
        let e = all_buckets.entry(key).or_insert((0, 0, 0, 0));
        e.0 += 1;
        e.1 += p[0] as u64;
        e.2 += p[1] as u64;
        e.3 += p[2] as u64;
        if !filter_selection_blue || !is_selection_highlight_rgb(p) {
            let ce = clean_buckets.entry(key).or_insert((0, 0, 0, 0));
            ce.0 += 1;
            ce.1 += p[0] as u64;
            ce.2 += p[1] as u64;
            ce.3 += p[2] as u64;
        }
    };
    let step_x = (w / 60).max(1);
    let step_y = (h / 40).max(1);
    for dy in [0, 1.min(h - 1), h.saturating_sub(2), h - 1] {
        let y = ry + dy;
        let mut dx = 0;
        while dx < w {
            push_px(rgb.get_pixel(rx + dx, y).0);
            dx += step_x;
        }
    }
    for dx in [0, 1.min(w - 1), w.saturating_sub(2), w - 1] {
        let x = rx + dx;
        let mut dy = 0;
        while dy < h {
            push_px(rgb.get_pixel(x, ry + dy).0);
            dy += step_y;
        }
    }
    let chosen = if filter_selection_blue && !clean_buckets.is_empty() {
        clean_buckets.into_iter().max_by_key(|(_, v)| v.0)
    } else {
        all_buckets.into_iter().max_by_key(|(_, v)| v.0)
    };
    let Some((_, (cnt, sr, sg, sb))) = chosen else {
        return fallback;
    };
    if cnt == 0 {
        return fallback;
    }
    let r = (sr / cnt as u64) as u8;
    let g = (sg / cnt as u64) as u8;
    let b = (sb / cnt as u64) as u8;
    // Choose foreground with higher WCAG 2.1 contrast ratio against sampled background
    let bg_lum = srgb_relative_luminance(r, g, b);
    let light_fg_lum = srgb_relative_luminance(0xfa, 0xf6, 0xee);
    let dark_fg_lum = srgb_relative_luminance(0x21, 0x1f, 0x1c);
    let contrast_light = (light_fg_lum.max(bg_lum) + 0.05) / (light_fg_lum.min(bg_lum) + 0.05);
    let contrast_dark = (dark_fg_lum.max(bg_lum) + 0.05) / (dark_fg_lum.min(bg_lum) + 0.05);
    let is_dark = contrast_light >= contrast_dark;
    let bg = format!("#{r:02x}{g:02x}{b:02x}");
    let fg = if is_dark {
        "#faf6ee".to_string()
    } else {
        "#211f1c".to_string()
    };
    (bg, fg, is_dark)
}

/// Probe outward from `[bx, bx+bw) x [by, by+bh)` to measure how many pixels of continuous,
/// obstacle-free uniform background exist on `[left, top, right, bottom]` (capped by
/// `max_dx`, `max_dy`). Returns `[0, 0, 0, 0]` on textured/gradient backgrounds so overlays
/// never expand blindly over photos, icons, or divider lines.
pub(super) fn compute_safe_clear_margins(
    rgb: &image::RgbImage,
    bx: i32,
    by: i32,
    bw: i32,
    bh: i32,
    max_dx: i32,
    max_dy: i32,
) -> [i32; 4] {
    let (iw, ih) = rgb.dimensions();
    if iw < 4 || ih < 4 || bw <= 0 || bh <= 0 {
        return [0; 4];
    }
    let x0 = bx.clamp(0, iw as i32 - 1) as u32;
    let y0 = by.clamp(0, ih as i32 - 1) as u32;
    let x1 = (bx + bw).clamp(x0 as i32 + 1, iw as i32) as u32;
    let y1 = (by + bh).clamp(y0 as i32 + 1, ih as i32) as u32;

    // Estimate median background color on 1px outer border and require uniform background (IQR <= 22).
    let mut rs = Vec::new();
    let mut gs = Vec::new();
    let mut bs = Vec::new();
    let ox0 = x0.saturating_sub(1);
    let oy0 = y0.saturating_sub(1);
    let ox1 = (x1 + 1).min(iw);
    let oy1 = (y1 + 1).min(ih);
    let step_x = ((ox1 - ox0) / 24).max(1);
    let mut sx = ox0;
    while sx < ox1 {
        let pt = rgb.get_pixel(sx, oy0).0;
        rs.push(pt[0]);
        gs.push(pt[1]);
        bs.push(pt[2]);
        let pb = rgb.get_pixel(sx, oy1 - 1).0;
        rs.push(pb[0]);
        gs.push(pb[1]);
        bs.push(pb[2]);
        sx += step_x;
    }
    for sy in oy0..oy1 {
        let pl = rgb.get_pixel(ox0, sy).0;
        rs.push(pl[0]);
        gs.push(pl[1]);
        bs.push(pl[2]);
        let pr = rgb.get_pixel(ox1 - 1, sy).0;
        rs.push(pr[0]);
        gs.push(pr[1]);
        bs.push(pr[2]);
    }
    if rs.len() < 8 {
        return [0; 4];
    }
    rs.sort_unstable();
    gs.sort_unstable();
    bs.sort_unstable();
    let n = rs.len();
    let bg = [rs[n / 2], gs[n / 2], bs[n / 2]];
    let iqr = (rs[n * 3 / 4] - rs[n / 4])
        .max(gs[n * 3 / 4] - gs[n / 4])
        .max(bs[n * 3 / 4] - bs[n / 4]);
    if iqr > 22 {
        return [0; 4];
    }

    let is_bg = |p: [u8; 3]| -> bool {
        let dr = (p[0] as i16 - bg[0] as i16).abs();
        let dg = (p[1] as i16 - bg[1] as i16).abs();
        let db = (p[2] as i16 - bg[2] as i16).abs();
        dr.max(dg).max(db) <= 22
    };

    // Ignore at most one faint outlier per scan line. Even one strong
    // pixel still blocks expansion (thin rules, punctuation and arrows).
    let clear = |pixels: &mut dyn Iterator<Item = [u8; 3]>| {
        let mut faint = false;
        for p in pixels {
            if !is_bg(p) {
                if faint || (0..3).any(|i| p[i].abs_diff(bg[i]) > 40) {
                    return false;
                }
                faint = true;
            }
        }
        true
    };

    // Scan left/right across the vertical band [scan_y0, scan_y1)
    let scan_y0 = y0.saturating_sub(2);
    let scan_y1 = (y1 + 2).min(ih);
    let mut clear_l = 0i32;
    let lim_l = (max_dx.max(0) as u32).min(x0);
    for d in 1..=lim_l {
        let x = x0 - d;
        if clear(&mut (scan_y0..scan_y1).map(|y| rgb.get_pixel(x, y).0)) {
            clear_l = d as i32;
        } else {
            break;
        }
    }
    let mut clear_r = 0i32;
    let lim_r = (max_dx.max(0) as u32).min(iw.saturating_sub(x1));
    for d in 0..lim_r {
        let x = x1 + d;
        if clear(&mut (scan_y0..scan_y1).map(|y| rgb.get_pixel(x, y).0)) {
            clear_r = (d + 1) as i32;
        } else {
            break;
        }
    }

    // Scan top/bottom across the horizontal band [scan_x0, scan_x1)
    // Include corners when borrowing both width and height.
    let scan_x0 = x0.saturating_sub((clear_l as u32).max(2));
    let scan_x1 = (x1 + (clear_r as u32).max(2)).min(iw);
    let mut clear_t = 0i32;
    let lim_t = (max_dy.max(0) as u32).min(y0);
    for d in 1..=lim_t {
        let y = y0 - d;
        if clear(&mut (scan_x0..scan_x1).map(|x| rgb.get_pixel(x, y).0)) {
            clear_t = d as i32;
        } else {
            break;
        }
    }
    let mut clear_b = 0i32;
    let lim_b = (max_dy.max(0) as u32).min(ih.saturating_sub(y1));
    for d in 0..lim_b {
        let y = y1 + d;
        if clear(&mut (scan_x0..scan_x1).map(|x| rgb.get_pixel(x, y).0)) {
            clear_b = (d + 1) as i32;
        } else {
            break;
        }
    }

    // Keep a 2px safety buffer before any detected obstacle/edge.
    [
        (clear_l - 2).max(0),
        (clear_t - 2).max(0),
        (clear_r - 2).max(0),
        (clear_b - 2).max(0),
    ]
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selection_border_sampler_ignores_blue_selection_highlight() {
        // White page with mostly selection-blue border pixels and some white outer margin
        let mut img = image::RgbImage::from_pixel(40, 24, image::Rgb([0x33, 0x90, 0xff]));
        for x in 0..40 {
            img.put_pixel(x, 0, image::Rgb([250, 250, 250]));
        }
        let (bg, _, is_dark) = sample_rgb_border_color(&img, true);
        assert!(!is_dark);
        assert_eq!(bg, "#fafafa");
    }

    #[test]
    fn subrect_border_sampler_reads_directly_from_parent_image() {
        let mut img = image::RgbImage::from_pixel(100, 100, image::Rgb([250, 250, 250]));
        for y in 20..60 {
            for x in 20..70 {
                img.put_pixel(x, y, image::Rgb([24, 28, 36]));
            }
        }
        let (bg, _, is_dark) = sample_subrect_border_color(&img, 24, 24, 40, 30);
        assert!(is_dark);
        assert_eq!(bg, "#181c24");
    }

    #[test]
    fn safe_clear_margins_stop_at_icons_and_skip_textured_bg() {
        // Uniform white canvas with a dark vertical divider line at x=85
        let mut img = image::RgbImage::from_pixel(120, 60, image::Rgb([255, 255, 255]));
        for y in 0..60 {
            img.put_pixel(85, y, image::Rgb([40, 40, 40]));
        }
        // Label box at (40, 20, 20, 10) -> x in [40, 60). Right obstacle at x=85 => 25px clear - 2px buffer = 23px.
        let m = compute_safe_clear_margins(&img, 40, 20, 20, 10, 48, 12);
        assert_eq!(m[2], 23, "right margin must stop 2px before divider at x=85");
        assert_eq!(m[0], 38, "left margin stops 2px before image edge");

        // Textured checkerboard background must return all zeros
        let mut noisy = image::RgbImage::new(80, 40);
        for y in 0..40 {
            for x in 0..80 {
                let v = if (x + y) % 2 == 0 { 240 } else { 30 };
                noisy.put_pixel(x, y, image::Rgb([v, v, v]));
            }
        }
        assert_eq!(compute_safe_clear_margins(&noisy, 20, 10, 20, 10, 32, 10), [0; 4]);
    }
}
