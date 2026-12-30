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

pub(super) fn wcag_contrast_ratio(a: [u8; 3], b: [u8; 3]) -> f64 {
    let x = srgb_relative_luminance(a[0], a[1], a[2]);
    let y = srgb_relative_luminance(b[0], b[1], b[2]);
    (x.max(y) + 0.05) / (x.min(y) + 0.05)
}

fn rgb_to_hsl(c: [u8; 3]) -> (f64, f64, f64) {
    let r = c[0] as f64 / 255.0;
    let g = c[1] as f64 / 255.0;
    let b = c[2] as f64 / 255.0;
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let l = (max + min) * 0.5;
    let d = max - min;
    if d < 1e-9 {
        return (0.0, 0.0, l);
    }
    let s = if l > 0.5 {
        d / (2.0 - max - min)
    } else {
        d / (max + min)
    };
    let h = if (max - r).abs() < 1e-9 {
        ((g - b) / d + if g < b { 6.0 } else { 0.0 }) / 6.0
    } else if (max - g).abs() < 1e-9 {
        ((b - r) / d + 2.0) / 6.0
    } else {
        ((r - g) / d + 4.0) / 6.0
    };
    (h.rem_euclid(1.0), s.clamp(0.0, 1.0), l.clamp(0.0, 1.0))
}

fn hsl_to_rgb(h: f64, s: f64, l: f64) -> [u8; 3] {
    if s < 1e-6 {
        let v = (l.clamp(0.0, 1.0) * 255.0).round() as u8;
        return [v, v, v];
    }
    let q = if l < 0.5 {
        l * (1.0 + s)
    } else {
        l + s - l * s
    };
    let p = 2.0 * l - q;
    let hue_to_rgb = |mut t: f64| -> f64 {
        t = t.rem_euclid(1.0);
        if t < 1.0 / 6.0 {
            p + (q - p) * 6.0 * t
        } else if t < 0.5 {
            q
        } else if t < 2.0 / 3.0 {
            p + (q - p) * (2.0 / 3.0 - t) * 6.0
        } else {
            p
        }
    };
    [
        (hue_to_rgb(h + 1.0 / 3.0).clamp(0.0, 1.0) * 255.0).round() as u8,
        (hue_to_rgb(h).clamp(0.0, 1.0) * 255.0).round() as u8,
        (hue_to_rgb(h - 1.0 / 3.0).clamp(0.0, 1.0) * 255.0).round() as u8,
    ]
}

/// Compensate for antialiased glyph rim wash-out by restoring saturation on genuinely
/// chromatic ink while neutralizing ClearType subpixel color fringes on dark/neutral text.
fn tune_foreground_color(text: [u8; 3]) -> [u8; 3] {
    let max_c = text[0].max(text[1]).max(text[2]);
    let min_c = text[0].min(text[1]).min(text[2]);
    let chroma = max_c - min_c;
    // ClearType subpixel antialiasing introduces 10..26 channel jitter on neutral black/gray
    // text (e.g. RGB(26, 30, 44) -> high HSL saturation despite near-zero chroma). Snap low-
    // chroma samples to clean neutral gray so black text never turns navy blue.
    if chroma < 28 {
        let gray = ((text[0] as u32 * 299 + text[1] as u32 * 587 + text[2] as u32 * 114) / 1000)
            as u8;
        return [gray, gray, gray];
    }
    let (h, s, l) = rgb_to_hsl(text);
    if chroma < 36 || s < 0.20 {
        return text;
    }
    let target_s = (s + 0.08).max(s * 1.12).min(1.0);
    hsl_to_rgb(h, target_s, l)
}

/// Move a sampled text color's HSL lightness just far enough from `bg` to satisfy `min_ratio`
/// WCAG 2.1 contrast while preserving hue and saturation.
pub(super) fn ensure_wcag_contrast(text: [u8; 3], bg: [u8; 3], min_ratio: f64) -> [u8; 3] {
    if wcag_contrast_ratio(text, bg) >= min_ratio {
        return text;
    }
    let (h, s, l) = rgb_to_hsl(text);
    let lighter_first =
        srgb_relative_luminance(text[0], text[1], text[2])
            >= srgb_relative_luminance(bg[0], bg[1], bg[2]);
    for lighter in [lighter_first, !lighter_first] {
        let limit = if lighter { 1.0 } else { 0.0 };
        if wcag_contrast_ratio(hsl_to_rgb(h, s, limit), bg) < min_ratio {
            continue;
        }
        let mut near = l;
        let mut far = limit;
        for _ in 0..16 {
            let mid = (near + far) * 0.5;
            if wcag_contrast_ratio(hsl_to_rgb(h, s, mid), bg) >= min_ratio {
                far = mid;
            } else {
                near = mid;
            }
        }
        return hsl_to_rgb(h, s, far);
    }
    let dark = [0x21, 0x1f, 0x1c];
    let light = [0xfa, 0xf6, 0xee];
    if wcag_contrast_ratio(light, bg) >= wcag_contrast_ratio(dark, bg) {
        light
    } else {
        dark
    }
}

#[derive(Debug, Clone)]
pub(super) struct BlockStyle {
    pub bg: String,
    pub fg: String,
    pub dark: bool,
    pub bold: bool,
    #[cfg(test)]
    pub bg_rgb: [u8; 3],
    pub fg_rgb: [u8; 3],
    pub is_flat: bool,
}

/// Strict per-overlay memory cap for optional adaptive backdrop patches (non-flat blocks only).
pub(super) const MAX_OVERLAY_BACKDROP_BYTES: usize = 2 * 1024 * 1024;

/// Build a lightweight, pure-Rust repaired + softly blurred + edge-feathered RGB8 backdrop
/// for non-flat (gradient/banner/illustration) blocks.
///
/// Flat UI blocks return `None` immediately (0 bytes, 0ms). On non-flat blocks:
/// 1. 4-edge bilinear interpolation estimates the clean underlying background and erases ink pixels.
/// 2. Two-pass separable box blur softens competing photo/illustration texture.
/// 3. WCAG contrast check lifts the patch gently if it spans both bright & dark extremes.
/// 4. Outer feather ramp blends seamlessly back into the original screenshot pixels so there is
///    no hard rectangular edge even on opaque software-rendered `BitBlt` / `SetWindowRgn` windows.
pub(super) fn build_adaptive_backdrop(
    rgb: &image::RgbImage,
    rect_norm: (f64, f64, f64, f64),
    style: &BlockStyle,
    avg_lh_px: f64,
    remaining_budget: &mut usize,
) -> Option<(crate::ui_host::OverlayBackdrop, [u8; 3])> {
    if style.is_flat || *remaining_budget < 4096 {
        return None;
    }
    let (iw, ih) = rgb.dimensions();
    if iw < 8 || ih < 8 || rect_norm.2 <= 1e-4 || rect_norm.3 <= 1e-4 {
        return None;
    }
    let x0 = ((rect_norm.0 * iw as f64).round() as i32).clamp(0, iw as i32 - 1) as u32;
    let y0 = ((rect_norm.1 * ih as f64).round() as i32).clamp(0, ih as i32 - 1) as u32;
    let x1 = (((rect_norm.0 + rect_norm.2) * iw as f64).round() as i32)
        .clamp(x0 as i32 + 1, iw as i32) as u32;
    let y1 = (((rect_norm.1 + rect_norm.3) * ih as f64).round() as i32)
        .clamp(y0 as i32 + 1, ih as i32) as u32;
    let cw = x1 - x0;
    let ch = y1 - y0;
    if cw < 8 || ch < 8 {
        return None;
    }

    // Downscale large blocks to at most 224px on the long side (blurred anyway -> tiny RAM).
    let scale = if cw.max(ch) > 224 {
        224.0 / cw.max(ch) as f64
    } else {
        1.0
    };
    let pw = ((cw as f64 * scale).round() as usize).clamp(8, 224);
    let ph = ((ch as f64 * scale).round() as usize).clamp(8, 224);
    let byte_cost = pw * ph * 3;
    if byte_cost > *remaining_budget {
        return None;
    }

    // 1. Sample/downscale the original crop into `orig`.
    let crop = image::imageops::crop_imm(rgb, x0, y0, cw, ch).to_image();
    let scaled_crop = if pw as u32 == cw && ph as u32 == ch {
        crop
    } else {
        image::imageops::resize(&crop, pw as u32, ph as u32, image::imageops::FilterType::Triangle)
    };
    let orig = scaled_crop.into_raw();

    // 2. Compute 4-edge bilinear/Coons background estimate & detect ink pixels to erase.
    let mut est = vec![0u8; byte_cost];
    let mut mask = vec![0u8; pw * ph];
    let px_at = |buf: &[u8], x: usize, y: usize| -> [f32; 3] {
        let i = (y * pw + x) * 3;
        [buf[i] as f32, buf[i + 1] as f32, buf[i + 2] as f32]
    };
    let max_x = (pw - 1).max(1) as f32;
    let max_y = (ph - 1).max(1) as f32;

    for y in 0..ph {
        let ty = y as f32 / max_y;
        let left_c = px_at(&orig, 0, y);
        let right_c = px_at(&orig, pw - 1, y);
        let wy = 1.0 / (y.min(ph - 1 - y) as f32 + 1.0);
        for x in 0..pw {
            let tx = x as f32 / max_x;
            let top_c = px_at(&orig, x, 0);
            let bot_c = px_at(&orig, x, ph - 1);
            let wx = 1.0 / (x.min(pw - 1 - x) as f32 + 1.0);
            let w_sum = wx + wy;
            let idx = (y * pw + x) * 3;
            let mut max_diff = 0.0f32;
            for c in 0..3 {
                let h_val = left_c[c] * (1.0 - tx) + right_c[c] * tx;
                let v_val = top_c[c] * (1.0 - ty) + bot_c[c] * ty;
                let e = ((h_val * wx + v_val * wy) / w_sum).clamp(0.0, 255.0);
                est[idx + c] = e.round() as u8;
                max_diff = max_diff.max((orig[idx + c] as f32 - e).abs());
            }
            if x > 0 && x + 1 < pw && y > 0 && y + 1 < ph && max_diff > 28.0 {
                mask[y * pw + x] = 1;
            }
        }
    }

    // Dilate ink mask by 2px so antialiased glyph rims & shadows are completely erased.
    let mut dilated = mask.clone();
    for y in 1..ph.saturating_sub(1) {
        for x in 1..pw.saturating_sub(1) {
            if mask[y * pw + x] != 0 {
                let y_lo = y.saturating_sub(2);
                let y_hi = (y + 2).min(ph - 1);
                let x_lo = x.saturating_sub(2);
                let x_hi = (x + 2).min(pw - 1);
                for yy in y_lo..=y_hi {
                    for xx in x_lo..=x_hi {
                        dilated[yy * pw + xx] = 1;
                    }
                }
            }
        }
    }

    let mut work = orig.clone();
    for (i, &flag) in dilated.iter().enumerate() {
        if flag != 0 {
            let p = i * 3;
            work[p] = est[p];
            work[p + 1] = est[p + 1];
            work[p + 2] = est[p + 2];
        }
    }

    // 3. Fast 2-pass separable box blur to soften remaining texture.
    let radius = ((avg_lh_px * 0.22 * scale).round() as usize)
        .clamp(2, 5)
        .min((pw / 3).max(1))
        .min((ph / 3).max(1));
    let mut tmp = vec![0u8; byte_cost];
    for _ in 0..2 {
        box_blur_h(&work, &mut tmp, pw, ph, radius);
        box_blur_v(&tmp, &mut work, pw, ph, radius);
    }

    // 4. Legibility check against interior luminance extremes; gently lift if needed.
    let feather = ((avg_lh_px * 0.25 * scale).round() as usize)
        .clamp(2, 6)
        .min(pw / 4)
        .min(ph / 4);
    let mut samples: Vec<(f64, [u8; 3])> = Vec::with_capacity(64);
    let mut sum_r = 0u64;
    let mut sum_g = 0u64;
    let mut sum_b = 0u64;
    let sy_step = ((ph.saturating_sub(2 * feather)) / 10).max(1);
    let sx_step = ((pw.saturating_sub(2 * feather)) / 16).max(1);
    let mut y = feather;
    while y < ph.saturating_sub(feather) {
        let mut x = feather;
        while x < pw.saturating_sub(feather) {
            let p = (y * pw + x) * 3;
            let c = [work[p], work[p + 1], work[p + 2]];
            samples.push((srgb_relative_luminance(c[0], c[1], c[2]), c));
            sum_r += c[0] as u64;
            sum_g += c[1] as u64;
            sum_b += c[2] as u64;
            x += sx_step;
        }
        y += sy_step;
    }

    let mut tuned_fg = style.fg_rgb;
    if !samples.is_empty() {
        let n = samples.len();
        let dom = [
            (sum_r / n as u64) as u8,
            (sum_g / n as u64) as u8,
            (sum_b / n as u64) as u8,
        ];
        tuned_fg = ensure_wcag_contrast(style.fg_rgb, dom, 4.5);
        samples.sort_unstable_by(|a, b| a.0.total_cmp(&b.0));
        let dark_c = samples[n / 10].1;
        let light_c = samples[(n * 9 / 10).min(n - 1)].1;
        let worst = wcag_contrast_ratio(tuned_fg, dark_c)
            .min(wcag_contrast_ratio(tuned_fg, light_c));
        if worst < 4.2 {
            let wash = ensure_wcag_contrast(dom, tuned_fg, 5.2);
            let lift = 0.42f32;
            for px in work.as_chunks_mut::<3>().0 {
                px[0] = (px[0] as f32 * (1.0 - lift) + wash[0] as f32 * lift).round() as u8;
                px[1] = (px[1] as f32 * (1.0 - lift) + wash[1] as f32 * lift).round() as u8;
                px[2] = (px[2] as f32 * (1.0 - lift) + wash[2] as f32 * lift).round() as u8;
            }
            tuned_fg = ensure_wcag_contrast(tuned_fg, wash, 4.5);
        }
    }

    // 5. Composite feathered edge directly into `orig` so border pixels match the desktop 1:1.
    if feather > 0 {
        for y in 0..ph {
            let dy = y.min(ph - 1 - y);
            for x in 0..pw {
                let d = dy.min(x.min(pw - 1 - x));
                if d < feather {
                    let a = d as f32 / feather as f32;
                    let p = (y * pw + x) * 3;
                    for c in 0..3 {
                        work[p + c] =
                            (orig[p + c] as f32 * (1.0 - a) + work[p + c] as f32 * a).round() as u8;
                    }
                }
            }
        }
    }

    *remaining_budget = remaining_budget.saturating_sub(byte_cost);
    Some((
        crate::ui_host::OverlayBackdrop {
            width: pw as u32,
            height: ph as u32,
            rgb: work,
        },
        tuned_fg,
    ))
}

fn box_blur_h(src: &[u8], dst: &mut [u8], w: usize, h: usize, r: usize) {
    let span = (2 * r + 1) as u32;
    for y in 0..h {
        let row = y * w;
        let mut sr = 0u32;
        let mut sg = 0u32;
        let mut sb = 0u32;
        for dx in -(r as isize)..=(r as isize) {
            let sx = dx.clamp(0, w as isize - 1) as usize;
            let p = (row + sx) * 3;
            sr += src[p] as u32;
            sg += src[p + 1] as u32;
            sb += src[p + 2] as u32;
        }
        for x in 0..w {
            let dp = (row + x) * 3;
            dst[dp] = (sr / span) as u8;
            dst[dp + 1] = (sg / span) as u8;
            dst[dp + 2] = (sb / span) as u8;
            let sub_x = x.saturating_sub(r);
            let add_x = (x + r + 1).min(w - 1);
            let sp = (row + sub_x) * 3;
            let ap = (row + add_x) * 3;
            sr = sr + src[ap] as u32 - src[sp] as u32;
            sg = sg + src[ap + 1] as u32 - src[sp + 1] as u32;
            sb = sb + src[ap + 2] as u32 - src[sp + 2] as u32;
        }
    }
}

fn box_blur_v(src: &[u8], dst: &mut [u8], w: usize, h: usize, r: usize) {
    let span = (2 * r + 1) as u32;
    for x in 0..w {
        let mut sr = 0u32;
        let mut sg = 0u32;
        let mut sb = 0u32;
        for dy in -(r as isize)..=(r as isize) {
            let sy = dy.clamp(0, h as isize - 1) as usize;
            let p = (sy * w + x) * 3;
            sr += src[p] as u32;
            sg += src[p + 1] as u32;
            sb += src[p + 2] as u32;
        }
        for y in 0..h {
            let dp = (y * w + x) * 3;
            dst[dp] = (sr / span) as u8;
            dst[dp + 1] = (sg / span) as u8;
            dst[dp + 2] = (sb / span) as u8;
            let sub_y = y.saturating_sub(r);
            let add_y = (y + r + 1).min(h - 1);
            let sp = (sub_y * w + x) * 3;
            let ap = (add_y * w + x) * 3;
            sr = sr + src[ap] as u32 - src[sp] as u32;
            sg = sg + src[ap + 1] as u32 - src[sp + 1] as u32;
            sb = sb + src[ap + 2] as u32 - src[sp + 2] as u32;
        }
    }
}

/// Sample a block's background color, original text foreground color (with WCAG contrast
/// guarantee), bold heading heuristic, and border flatness in a single lightweight pass.
pub(super) fn sample_block_style(
    rgb: &image::RgbImage,
    bx: i32,
    by: i32,
    bw: i32,
    bh: i32,
    avg_lh_px: f64,
) -> BlockStyle {
    let (iw, ih) = rgb.dimensions();
    if iw == 0 || ih == 0 || bw <= 0 || bh <= 0 {
        return BlockStyle {
            bg: "#ffffff".into(),
            fg: "#211f1c".into(),
            dark: false,
            bold: avg_lh_px >= 22.0,
            #[cfg(test)]
            bg_rgb: [255, 255, 255],
            fg_rgb: [0x21, 0x1f, 0x1c],
            is_flat: true,
        };
    }
    let ox0 = (bx - 3).clamp(0, iw as i32 - 1) as u32;
    let oy0 = (by - 3).clamp(0, ih as i32 - 1) as u32;
    let ox1 = (bx + bw + 3).clamp(ox0 as i32 + 1, iw as i32) as u32;
    let oy1 = (by + bh + 3).clamp(oy0 as i32 + 1, ih as i32) as u32;
    let (bg_rgb, is_dark, is_flat) =
        sample_rgb_rect_border_stats(rgb, ox0, oy0, ox1 - ox0, oy1 - oy0, true);

    // Sample interior ink pixels farthest from `bg_rgb` (top 25% excludes antialiased rims).
    let ix0 = bx.clamp(0, iw as i32 - 1) as u32;
    let iy0 = by.clamp(0, ih as i32 - 1) as u32;
    let ix1 = (bx + bw).clamp(ix0 as i32 + 1, iw as i32) as u32;
    let iy1 = (by + bh).clamp(iy0 as i32 + 1, ih as i32) as u32;
    let iw_box = (ix1 - ix0).max(1);
    let ih_box = (iy1 - iy0).max(1);
    let step_x = (iw_box / 40).max(1);
    let step_y = (ih_box / 20).max(1);

    let mut total_samples = 0usize;
    let mut strong_ink = 0usize;
    let mut candidates: Vec<(u16, [u8; 3])> = Vec::with_capacity(128);
    let mut y = iy0;
    while y < iy1 {
        let mut x = ix0;
        while x < ix1 {
            let p = rgb.get_pixel(x, y).0;
            let dr = p[0].abs_diff(bg_rgb[0]) as u16;
            let dg = p[1].abs_diff(bg_rgb[1]) as u16;
            let db = p[2].abs_diff(bg_rgb[2]) as u16;
            // Use average channel distance so solid dark glyph cores rank above
            // single-channel ClearType subpixel fringes.
            let dist = (dr + dg + db) / 3;
            total_samples += 1;
            if dist >= 34 {
                candidates.push((dist, p));
            }
            if dist >= 48 {
                strong_ink += 1;
            }
            x += step_x;
        }
        y += step_y;
    }

    let fg_rgb = if candidates.len() >= 4 {
        candidates.sort_unstable_by_key(|c| std::cmp::Reverse(c.0));
        let top_n = (candidates.len() / 4).clamp(3, 64);
        let top = &candidates[..top_n];
        let mut rs: Vec<u8> = top.iter().map(|(_, p)| p[0]).collect();
        let mut gs: Vec<u8> = top.iter().map(|(_, p)| p[1]).collect();
        let mut bs: Vec<u8> = top.iter().map(|(_, p)| p[2]).collect();
        rs.sort_unstable();
        gs.sort_unstable();
        bs.sort_unstable();
        let mid = top_n / 2;
        let raw_fg = [rs[mid], gs[mid], bs[mid]];
        let tuned = tune_foreground_color(raw_fg);
        ensure_wcag_contrast(tuned, bg_rgb, 3.5)
    } else if is_dark {
        [0xfa, 0xf6, 0xee]
    } else {
        [0x21, 0x1f, 0x1c]
    };

    let ink_coverage = if total_samples > 0 {
        strong_ink as f64 / total_samples as f64
    } else {
        0.0
    };
    let bold = avg_lh_px >= 22.0 || (avg_lh_px >= 13.0 && ink_coverage >= 0.34);

    BlockStyle {
        bg: format!("#{:02x}{:02x}{:02x}", bg_rgb[0], bg_rgb[1], bg_rgb[2]),
        fg: format!("#{:02x}{:02x}{:02x}", fg_rgb[0], fg_rgb[1], fg_rgb[2]),
        dark: is_dark,
        bold,
        #[cfg(test)]
        bg_rgb,
        fg_rgb,
        is_flat,
    }
}

/// Detect common OS / browser text-selection highlight blues (e.g. `#0078D7`, `#3390FF`, `#ACCEF7`)
/// so selection overlay background sampling avoids painting the overlay solid selection-blue.
fn is_selection_highlight_rgb(p: [u8; 3]) -> bool {
    let r = p[0] as i32;
    let g = p[1] as i32;
    let b = p[2] as i32;
    b >= 140 && b > r + 35 && b > g + 15
}

fn sample_rgb_rect_border_stats(
    rgb: &image::RgbImage,
    rx: u32,
    ry: u32,
    w: u32,
    h: u32,
    filter_selection_blue: bool,
) -> ([u8; 3], bool, bool) {
    let fallback = ([255, 255, 255], false, true);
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
    let mut border_pixels: Vec<[u8; 3]> = Vec::with_capacity(128);
    let mut push_px = |p: [u8; 3]| {
        border_pixels.push(p);
        let key =
            (((p[0] >> 4) as u16) << 8) | (((p[1] >> 4) as u16) << 4) | ((p[2] >> 4) as u16);
        let e = all_buckets.entry(key).or_insert((0, 0, 0, 0));
        e.0 += 1;
        e.1 += p[0] as u64;
        e.2 += p[1] as u64;
        e.3 += p[2] as u64;
        if filter_selection_blue && !is_selection_highlight_rgb(p) {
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
    let bucket_counts: Vec<u32> = all_buckets.values().map(|v| v.0).collect();
    let total_border = border_pixels.len() as u32;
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
    let bg_rgb = [
        (sr / cnt as u64) as u8,
        (sg / cnt as u64) as u8,
        (sb / cnt as u64) as u8,
    ];
    let bg_lum = srgb_relative_luminance(bg_rgb[0], bg_rgb[1], bg_rgb[2]);
    let light_fg_lum = srgb_relative_luminance(0xfa, 0xf6, 0xee);
    let dark_fg_lum = srgb_relative_luminance(0x21, 0x1f, 0x1c);
    let contrast_light = (light_fg_lum.max(bg_lum) + 0.05) / (light_fg_lum.min(bg_lum) + 0.05);
    let contrast_dark = (dark_fg_lum.max(bg_lum) + 0.05) / (dark_fg_lum.min(bg_lum) + 0.05);
    let is_dark = contrast_light >= contrast_dark;

    let close_cnt = border_pixels
        .iter()
        .filter(|p| {
            p[0].abs_diff(bg_rgb[0])
                .max(p[1].abs_diff(bg_rgb[1]))
                .max(p[2].abs_diff(bg_rgb[2]))
                <= 24
        })
        .count();
    // Treat UI/document blocks (solid page + selection highlight, divider rule, or adjacent
    // text bleed) as flat so crisp solid fill is used instead of a blurry backdrop patch.
    // Only genuine multi-tone photos/gradients (many distinct color buckets) use adaptive blur.
    let mut top_buckets = bucket_counts;
    top_buckets.sort_unstable_by(|a, b| b.cmp(a));
    let top2_sum: u32 = top_buckets.iter().take(2).sum();
    let is_flat = border_pixels.is_empty()
        || (close_cnt * 100 >= border_pixels.len() * 55)
        || (total_border > 0 && top2_sum * 100 >= total_border * 82);
    (bg_rgb, is_dark, is_flat)
}

pub(super) fn sample_selection_border_color(rgb: &image::RgbImage) -> (String, String, bool) {
    let (w, h) = rgb.dimensions();
    let (bg_rgb, is_dark, _) = sample_rgb_rect_border_stats(rgb, 0, 0, w, h, true);
    let bg = format!("#{:02x}{:02x}{:02x}", bg_rgb[0], bg_rgb[1], bg_rgb[2]);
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
    let step_y = ((oy1 - oy0) / 24).max(1);
    let mut sy = oy0;
    while sy < oy1 {
        let pl = rgb.get_pixel(ox0, sy).0;
        rs.push(pl[0]);
        gs.push(pl[1]);
        bs.push(pl[2]);
        let pr = rgb.get_pixel(ox1 - 1, sy).0;
        rs.push(pr[0]);
        gs.push(pr[1]);
        bs.push(pr[2]);
        sy += step_y;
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
    fn cleartype_fringed_dark_text_stays_neutral_not_navy_blue() {
        let mut img = image::RgbImage::from_pixel(120, 32, image::Rgb([255, 255, 255]));
        for y in 8..24 {
            for x in 10..90 {
                // Dark gray ink with ClearType blue subpixel bias (chroma = 20)
                img.put_pixel(x, y, image::Rgb([24, 30, 44]));
            }
        }
        let style = sample_block_style(&img, 4, 4, 112, 24, 16.0);
        let max_c = style.fg_rgb[0].max(style.fg_rgb[1]).max(style.fg_rgb[2]);
        let min_c = style.fg_rgb[0].min(style.fg_rgb[1]).min(style.fg_rgb[2]);
        assert_eq!(max_c - min_c, 0, "expected neutral gray, got {:?}", style.fg_rgb);
    }

    #[test]
    fn selection_border_sampler_ignores_blue_selection_highlight() {
        // White page with mostly selection-blue border pixels and some white outer margin
        let mut img = image::RgbImage::from_pixel(40, 24, image::Rgb([0x33, 0x90, 0xff]));
        for x in 0..40 {
            img.put_pixel(x, 0, image::Rgb([250, 250, 250]));
        }
        let (bg, _, is_dark) = sample_selection_border_color(&img);
        assert!(!is_dark);
        assert_eq!(bg, "#fafafa");
    }

    #[test]
    fn sample_block_style_preserves_colored_link_and_enforces_wcag_contrast() {
        // Dark Google search result with purple link (#c58af9 on #202124)
        let mut img = image::RgbImage::from_pixel(120, 40, image::Rgb([0x20, 0x21, 0x24]));
        for y in 12..28 {
            for x in 15..105 {
                if (x + y) % 3 == 0 {
                    img.put_pixel(x, y, image::Rgb([0xc5, 0x8a, 0xf9]));
                }
            }
        }
        let st = sample_block_style(&img, 10, 10, 100, 20, 20.0);
        assert!(st.dark);
        assert!(st.is_flat);
        // Must remain purple (blue > red > green) and readable
        assert!(st.fg_rgb[2] > st.fg_rgb[1] + 40);
        assert!(wcag_contrast_ratio(st.fg_rgb, st.bg_rgb) >= 3.5);

        // Low-contrast pastel pink on white must be darkened to >= 3.5:1 while keeping red hue
        let adjusted = ensure_wcag_contrast([240, 180, 180], [255, 255, 255], 3.5);
        assert!(wcag_contrast_ratio(adjusted, [255, 255, 255]) >= 3.5);
        assert!(adjusted[0] > adjusted[1] + 15);
    }

    #[test]
    fn adaptive_backdrop_erases_text_feathers_edges_and_respects_budget() {
        // Horizontal blue-to-warm gradient banner with dark text in the middle
        let mut img = image::RgbImage::new(120, 40);
        for y in 0..40 {
            for x in 0..120 {
                let r = (80 + x) as u8;
                let g = (140 + y) as u8;
                let b = (220 - x) as u8;
                img.put_pixel(x, y, image::Rgb([r, g, b]));
            }
        }
        for y in 14..26 {
            for x in 25..95 {
                if (x + y) % 2 == 0 {
                    img.put_pixel(x, y, image::Rgb([20, 20, 20]));
                }
            }
        }
        let st = sample_block_style(&img, 10, 8, 100, 24, 20.0);
        assert!(!st.is_flat, "gradient banner should be detected as non-flat");

        let mut budget = MAX_OVERLAY_BACKDROP_BYTES;
        let (bd, fg) =
            build_adaptive_backdrop(&img, (10.0 / 120.0, 8.0 / 40.0, 100.0 / 120.0, 24.0 / 40.0), &st, 20.0, &mut budget)
                .expect("non-flat block should build an adaptive backdrop");
        assert_eq!((bd.width, bd.height), (100, 24));
        assert_eq!(bd.rgb.len(), 100 * 24 * 3);
        assert!(budget < MAX_OVERLAY_BACKDROP_BYTES);
        // Outer border pixel (0, 0) must match original image 1:1 (seamless feathering)
        let orig_corner = img.get_pixel(10, 8).0;
        assert_eq!([bd.rgb[0], bd.rgb[1], bd.rgb[2]], orig_corner);
        // Center pixel where dark text [20, 20, 20] was painted must be erased back to light gradient
        let mid = (12 * 100 + 50) * 3;
        assert!(bd.rgb[mid] > 100 && bd.rgb[mid + 1] > 120);
        // Returned fg must have strong contrast against center backdrop
        assert!(wcag_contrast_ratio(fg, [bd.rgb[mid], bd.rgb[mid + 1], bd.rgb[mid + 2]]) >= 3.5);

        // Exhausted budget returns None cleanly
        let mut zero_budget = 0;
        assert!(
            build_adaptive_backdrop(&img, (0.1, 0.2, 0.8, 0.6), &st, 20.0, &mut zero_budget)
                .is_none()
        );
    }

    #[test]
    fn subrect_border_sampler_reads_directly_from_parent_image() {
        let mut img = image::RgbImage::from_pixel(100, 100, image::Rgb([250, 250, 250]));
        for y in 20..60 {
            for x in 20..70 {
                img.put_pixel(x, y, image::Rgb([24, 28, 36]));
            }
        }
        let st = sample_block_style(&img, 24, 24, 40, 30, 14.0);
        assert!(st.dark);
        assert_eq!(st.bg, "#181c24");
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
