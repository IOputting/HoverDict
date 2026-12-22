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
}
