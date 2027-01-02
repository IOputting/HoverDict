use image::{imageops, GrayImage, Luma, RgbImage};
#[cfg(target_os = "macos")]
use std::io::Cursor;
pub(super) fn preprocess_crop_around(rgb: &RgbImage, scale: u32, focus_x: i32, focus_y: i32) -> GrayImage {
    let mut gray = imageops::grayscale(rgb);
    let w = gray.width() as i32;
    let h = gray.height() as i32;
    if w == 0 || h == 0 {
        return gray;
    }
    // Determine dark-vs-light polarity from the local neighborhood around the cursor
    // so a dark sidebar or light toolbar elsewhere in the crop never flips inversion.
    let x0 = (focus_x - 75).clamp(0, w - 1) as u32;
    let x1 = (focus_x + 75).clamp(0, w - 1) as u32;
    let y0 = (focus_y - 18).clamp(0, h - 1) as u32;
    let y1 = (focus_y + 18).clamp(0, h - 1) as u32;
    let mut local_vals: Vec<u8> = Vec::with_capacity(((x1 - x0 + 1) * (y1 - y0 + 1)) as usize);
    for y in y0..=y1 {
        for x in x0..=x1 {
            local_vals.push(gray.get_pixel(x, y).0[0]);
        }
    }
    // Use local median (robust against adjacent bright badges/icons) to determine dark-vs-light polarity.
    local_vals.sort_unstable();
    let n = local_vals.len();
    let median = if n > 0 { local_vals[n / 2] } else { 255 };
    if median < 128 {
        imageops::invert(&mut gray);
        local_vals.reverse();
        for v in &mut local_vals {
            *v = 255 - *v;
        }
    }
    // Local 2nd-98th percentile contrast stretch around the cursor so bright icons
    // or dark borders elsewhere in the crop never suppress low-contrast text.
    let min_v = if n >= 20 { local_vals[n / 50] } else { *local_vals.first().unwrap_or(&0) };
    let max_v = if n >= 20 { local_vals[n - 1 - n / 50] } else { *local_vals.last().unwrap_or(&255) };
    if max_v.saturating_sub(min_v) > 10 {
        let range = (max_v - min_v) as f32;
        for p in gray.pixels_mut() {
            let v = (((p.0[0].saturating_sub(min_v)) as f32 / range) * 255.0).clamp(0.0, 255.0);
            *p = Luma([v as u8]);
        }
    }
    if scale > 1 {
        let scaled = imageops::resize(
            &gray,
            gray.width() * scale,
            gray.height() * scale,
            imageops::FilterType::Triangle,
        );
        imageops::unsharpen(&scaled, 0.9, 2)
    } else {
        gray
    }
}

/// Extract colored/syntax-highlighted text (e.g. blue links or red/green/orange code tokens
/// on dark or light themes where luminance contrast is low) by measuring per-pixel RGB distance
/// from the local dominant background color around the cursor.
pub(super) fn extract_color_contrast_crop(
    rgb: &RgbImage,
    scale: u32,
    focus_x: i32,
    focus_y: i32,
) -> GrayImage {
    let (w, h) = rgb.dimensions();
    if w == 0 || h == 0 {
        return GrayImage::new(0, 0);
    }
    let x0 = (focus_x - 90).clamp(0, w as i32 - 1) as u32;
    let x1 = (focus_x + 90).clamp(0, w as i32 - 1) as u32;
    let y0 = (focus_y - 20).clamp(0, h as i32 - 1) as u32;
    let y1 = (focus_y + 20).clamp(0, h as i32 - 1) as u32;

    let cap = ((x1 - x0 + 1) * (y1 - y0 + 1)) as usize;
    let mut rs = Vec::with_capacity(cap);
    let mut gs = Vec::with_capacity(cap);
    let mut bs = Vec::with_capacity(cap);
    for y in y0..=y1 {
        for x in x0..=x1 {
            let px = rgb.get_pixel(x, y).0;
            rs.push(px[0]);
            gs.push(px[1]);
            bs.push(px[2]);
        }
    }
    rs.sort_unstable();
    gs.sort_unstable();
    bs.sort_unstable();
    let mid = rs.len() / 2;
    let bg_r = rs.get(mid).copied().unwrap_or(255) as i32;
    let bg_g = gs.get(mid).copied().unwrap_or(255) as i32;
    let bg_b = bs.get(mid).copied().unwrap_or(255) as i32;

    // Compute local max color distance (98th percentile) to normalize ink cleanly.
    let mut local_dists = Vec::with_capacity(cap);
    for y in y0..=y1 {
        for x in x0..=x1 {
            let px = rgb.get_pixel(x, y).0;
            let dr = px[0] as i32 - bg_r;
            let dg = px[1] as i32 - bg_g;
            let db = px[2] as i32 - bg_b;
            let d = ((dr * dr + dg * dg + db * db) as f32).sqrt();
            local_dists.push(d);
        }
    }
    local_dists.sort_by(|a, b| a.total_cmp(b));
    let p98 = local_dists
        .get(local_dists.len().saturating_sub(1 + local_dists.len() / 50))
        .copied()
        .unwrap_or(80.0)
        .max(36.0);

    let mut out = GrayImage::new(w, h);
    for (x, y, px) in rgb.enumerate_pixels() {
        let dr = px.0[0] as i32 - bg_r;
        let dg = px.0[1] as i32 - bg_g;
        let db = px.0[2] as i32 - bg_b;
        let d = ((dr * dr + dg * dg + db * db) as f32).sqrt();
        // Suppress tiny background noise (<= 10), map strong color contrast to black ink (0).
        let norm = ((d - 10.0).max(0.0) / (p98 - 10.0).max(1.0)).clamp(0.0, 1.0);
        let v = (255.0 * (1.0 - norm)).round() as u8;
        out.put_pixel(x, y, Luma([v]));
    }
    if scale > 1 {
        let scaled = imageops::resize(
            &out,
            w * scale,
            h * scale,
            imageops::FilterType::Triangle,
        );
        imageops::unsharpen(&scaled, 0.9, 2)
    } else {
        out
    }
}

/// Full-region OCR preprocessing using O(W*H) integral-image polarity-aware local contrast
/// normalization. Handles mixed dark/light UI regions (e.g. dark navbars + light gray web
/// text next to dark photos) where global Otsu thresholding turns gray text invisible, while
/// preserving glyph anti-aliasing for high Tesseract accuracy.
pub(super) fn preprocess_crop_f32(rgb: &RgbImage, scale: f32) -> GrayImage {
    let gray0 = imageops::grayscale(rgb);
    let scale_f = scale.max(1.0);
    let gray = if scale_f > 1.01 {
        let nw = ((gray0.width() as f32 * scale_f).round() as u32).max(1);
        let nh = ((gray0.height() as f32 * scale_f).round() as u32).max(1);
        imageops::resize(&gray0, nw, nh, imageops::FilterType::Triangle)
    } else {
        gray0
    };
    let w = gray.width() as usize;
    let h = gray.height() as usize;
    if w == 0 || h == 0 {
        return gray;
    }

    // Sliding-window separable O(W*H) local mean using only O(W) memory (~10 KiB for 2560px
    // wide vs ~31 MiB for a full u64 summed-area table), producing bit-identical sums.
    let radius = (9.0 * scale_f).round().max(0.0) as usize;
    let raw = gray.as_raw();
    let mut col_sum = vec![0u32; w];
    let init_y1 = (radius + 1).min(h);
    for row in 0..init_y1 {
        let row_slice = &raw[row * w..(row + 1) * w];
        for (cs, &px) in col_sum.iter_mut().zip(row_slice.iter()) {
            *cs += px as u32;
        }
    }

    let mut out_raw = vec![0u8; w * h];
    let init_x1 = (radius + 1).min(w);
    for y in 0..h {
        if y > 0 {
            if let Some(add_y) = y.checked_add(radius).filter(|&ay| ay < h) {
                let row_slice = &raw[add_y * w..(add_y + 1) * w];
                for (cs, &px) in col_sum.iter_mut().zip(row_slice.iter()) {
                    *cs += px as u32;
                }
            }
            if let Some(sub_y) = y.checked_sub(radius + 1) {
                let row_slice = &raw[sub_y * w..(sub_y + 1) * w];
                for (cs, &px) in col_sum.iter_mut().zip(row_slice.iter()) {
                    *cs -= px as u32;
                }
            }
        }

        let y0 = y.saturating_sub(radius);
        let y1 = (y + radius + 1).min(h);
        let win_h = (y1 - y0).max(1) as u64;

        let mut win_sum: u64 = col_sum[..init_x1].iter().map(|&v| v as u64).sum();
        let gray_row = &raw[y * w..(y + 1) * w];
        let out_row = &mut out_raw[y * w..(y + 1) * w];

        for x in 0..w {
            if x > 0 {
                if let Some(add_x) = x.checked_add(radius).filter(|&ax| ax < w) {
                    win_sum += col_sum[add_x] as u64;
                }
                if let Some(sub_x) = x.checked_sub(radius + 1) {
                    win_sum -= col_sum[sub_x] as u64;
                }
            }
            let x0 = x.saturating_sub(radius);
            let x1 = (x + radius + 1).min(w);
            let area = ((x1 - x0).max(1) as u64) * win_h;
            let local_mean = (win_sum / area) as i32;
            let v = gray_row[x] as i32;
            // Polarity-aware: white text on dark bg OR dark/gray text on light bg -> black ink on white
            let diff = if local_mean < 128 {
                v - local_mean
            } else {
                local_mean - v
            };
            out_row[x] = if diff <= 6 {
                255u8
            } else if diff >= 60 {
                0u8
            } else {
                (((60 - diff) * 255) / 54) as u8
            };
        }
    }
    GrayImage::from_raw(w as u32, h as u32, out_raw).unwrap_or_else(|| GrayImage::new(w as u32, h as u32))
}

/// Zero-compression binary PGM (P5) encoder for Tesseract stdin — ~1ms vs ~200ms for PNG.
pub(super) fn encode_pgm(gray: &GrayImage) -> Vec<u8> {
    let header = format!("P5\n{} {}\n255\n", gray.width(), gray.height());
    let raw = gray.as_raw();
    let mut out = Vec::with_capacity(header.len() + raw.len());
    out.extend_from_slice(header.as_bytes());
    out.extend_from_slice(raw);
    out
}

#[cfg(target_os = "macos")]
pub(super) fn encode_png(gray: &GrayImage) -> Vec<u8> {
    let mut buf = Cursor::new(Vec::new());
    let _ = gray.write_to(&mut buf, image::ImageFormat::Png);
    buf.into_inner()
}

/// Extract bright, low-saturation text (e.g. white desktop icon labels, subtitles,
/// HUD overlays) on colored/textured photo wallpapers as crisp black ink on white.
/// Requires nearby dark shadow/contrast pixels in the original image so large bright
/// Fast check for whether a grayscale OCR candidate contains any dark ink pixels.
#[cfg(target_os = "windows")]
pub(super) fn gray_has_ink(gray: &GrayImage) -> bool {
    gray.as_raw().iter().any(|&v| v < 250)
}

/// wallpaper patches (sky, clouds, sun glare) are rejected.
pub(super) fn extract_white_text_mask(rgb: &RgbImage, scale: u32) -> GrayImage {
    let (ow, oh) = rgb.dimensions();
    if ow == 0 || oh == 0 {
        return GrayImage::new(0, 0);
    }
    let scale_u = scale.max(1);

    // Precompute luminance, 256-bin histogram (for O(W*H) exact median), and global
    // contrast bounds in a single pass. On bright/uniform blank tiles, exit immediately
    // without running the neighborhood scan or image resize.
    let ow_u = ow as usize;
    let oh_u = oh as usize;
    let total_px = ow_u * oh_u;
    let mut lum_orig = vec![0u8; total_px];
    let mut hist = [0usize; 256];
    let mut min_lum = 255u8;
    let mut max_lum = 0u8;
    let raw = rgb.as_raw();
    for (idx, px) in raw.as_chunks::<3>().0.iter().enumerate() {
        let r = px[0] as u32;
        let g = px[1] as u32;
        let b = px[2] as u32;
        let lum = ((r * 299 + g * 587 + b * 114) / 1000) as u8;
        lum_orig[idx] = lum;
        hist[lum as usize] += 1;
        if lum < min_lum {
            min_lum = lum;
        }
        if lum > max_lum {
            max_lum = lum;
        }
    }

    if max_lum <= 150 || min_lum.saturating_add(45) >= max_lum {
        return GrayImage::from_pixel(ow * scale_u, oh * scale_u, Luma([255]));
    }

    // Separable 2-pass 1D radius-3 minimum (exact bit-identical equivalent of 7x7 box min,
    // reducing 49 ops/pixel on bright areas to <= 14 ops/pixel).
    let rad: usize = 3;
    let mut hmin = vec![255u8; total_px];
    for y in 0..oh_u {
        let row = y * ow_u;
        let src_row = &lum_orig[row..row + ow_u];
        let dst_row = &mut hmin[row..row + ow_u];
        for (x, out_v) in dst_row.iter_mut().enumerate() {
            let x0 = x.saturating_sub(rad);
            let x1 = (x + rad).min(ow_u - 1);
            let mut m = 255u8;
            for &v in &src_row[x0..=x1] {
                if v < m {
                    m = v;
                }
            }
            *out_v = m;
        }
    }

    let mut has_dark_halo = vec![false; total_px];
    let mut any_halo = false;
    for y in 0..oh_u {
        let y0 = y.saturating_sub(rad);
        let y1 = (y + rad).min(oh_u - 1);
        let row = y * ow_u;
        for x in 0..ow_u {
            let cur_lum = lum_orig[row + x];
            if cur_lum <= 150 {
                continue;
            }
            let mut min_nb = 255u8;
            for ny in y0..=y1 {
                let v = hmin[ny * ow_u + x];
                if v < min_nb {
                    min_nb = v;
                    if (min_nb as u16) + 45 < (cur_lum as u16) {
                        break;
                    }
                }
            }
            if (min_nb as u16) + 45 < (cur_lum as u16) {
                has_dark_halo[row + x] = true;
                any_halo = true;
            }
        }
    }
    drop(hmin);
    drop(lum_orig);

    if !any_halo {
        return GrayImage::from_pixel(ow * scale_u, oh * scale_u, Luma([255]));
    }

    // Exact median matching `sorted_lum[len / 2]` via 256-bin histogram (zero clone/sort).
    let half = total_px / 2;
    let mut cum = 0usize;
    let mut bg_lum = 0u32;
    for (v, &cnt) in hist.iter().enumerate() {
        cum += cnt;
        if cum > half {
            bg_lum = v as u32;
            break;
        }
    }
    // On light wallpapers (e.g. bg_lum ~ 180-200) with dark drop-shadowed white labels,
    // wallpaper pixels near the drop shadow also satisfy `has_dark_halo`. Raise the threshold
    // above `bg_lum + 16` (capped at 214) and use a smooth anti-aliased ink ramp so thin
    // ClearType white strokes (like "v", "e", "r", "t") stay intact while light wallpaper stays white.
    let lum_low = (bg_lum + 16).clamp(170, 214);
    let lum_high = (lum_low + 26).min(242);

    let owned_scaled;
    let scaled: &RgbImage = if scale_u > 1 {
        owned_scaled = imageops::resize(
            rgb,
            ow * scale_u,
            oh * scale_u,
            imageops::FilterType::Triangle,
        );
        &owned_scaled
    } else {
        rgb
    };
    let (w, h) = scaled.dimensions();
    let mut out = GrayImage::new(w, h);
    for (x, y, px) in scaled.enumerate_pixels() {
        let r = px.0[0] as u32;
        let g = px.0[1] as u32;
        let b = px.0[2] as u32;
        let lum = (r * 299 + g * 587 + b * 114) / 1000;
        let sat = r.max(g).max(b) - r.min(g).min(b);
        let ox = ((x / scale_u) as usize).min(ow_u - 1);
        let oy = ((y / scale_u) as usize).min(oh_u - 1);
        let px_v = if sat < 65 && has_dark_halo[oy * ow_u + ox] && lum > lum_low {
            if lum >= lum_high {
                0u8
            } else {
                let span = (lum_high - lum_low).max(1);
                (((lum_high - lum) * 255) / span) as u8
            }
        } else {
            255u8
        };
        out.put_pixel(x, y, Luma([px_v]));
    }
    out
}

/// Fast local adaptive binarization using an O(W) sliding-window box filter.
/// Produces crisp black text on white background even on low-contrast or textured
/// backgrounds (e.g. white desktop icon labels over a photo wallpaper) without
/// allocating an O(W*H) integral image.
pub(super) fn binarize_crop_adaptive(rgb: &RgbImage, scale: u32) -> GrayImage {
    let gray0 = imageops::grayscale(rgb);
    let gray = if scale > 1 {
        imageops::resize(
            &gray0,
            gray0.width() * scale,
            gray0.height() * scale,
            imageops::FilterType::Triangle,
        )
    } else {
        gray0
    };
    let w = gray.width() as usize;
    let h = gray.height() as usize;
    if w == 0 || h == 0 {
        return gray;
    }

    let raw = gray.as_raw();
    let r = (8 * scale.max(1)) as usize;
    let bias: i32 = 16;
    let mut col_sum = vec![0u32; w];
    let mut row_ps = vec![0u64; w + 1];
    let mut cur_y0 = 0usize;
    let mut cur_y1 = 0usize;
    let mut out = GrayImage::new(w as u32, h as u32);
    let out_raw = out.as_mut();

    for y in 0..h {
        let y0 = y.saturating_sub(r);
        let y1 = (y + r + 1).min(h);
        while cur_y1 < y1 {
            let row = &raw[cur_y1 * w..(cur_y1 + 1) * w];
            for (cs, &v) in col_sum.iter_mut().zip(row.iter()) {
                *cs += v as u32;
            }
            cur_y1 += 1;
        }
        while cur_y0 < y0 {
            let row = &raw[cur_y0 * w..(cur_y0 + 1) * w];
            for (cs, &v) in col_sum.iter_mut().zip(row.iter()) {
                *cs -= v as u32;
            }
            cur_y0 += 1;
        }
        row_ps[0] = 0;
        let mut acc = 0u64;
        for x in 0..w {
            acc += col_sum[x] as u64;
            row_ps[x + 1] = acc;
        }
        let h_span = y1 - y0;
        let src_row = &raw[y * w..(y + 1) * w];
        let dst_row = &mut out_raw[y * w..(y + 1) * w];
        for x in 0..w {
            let x0 = x.saturating_sub(r);
            let x1 = (x + r + 1).min(w);
            let area = ((x1 - x0) * h_span).max(1) as u64;
            let local_mean = ((row_ps[x1] - row_ps[x0]) / area) as i32;
            let v = src_row[x] as i32;
            // Local polarity: works for dark badges on light pages AND light inputs on dark pages.
            let is_ink = if local_mean < 128 {
                v > local_mean + bias
            } else {
                v < local_mean - bias
            };
            dst_row[x] = if is_ink { 0 } else { 255 };
        }
    }
    out
}

#[cfg(target_os = "macos")]
pub(super) fn encode_rgb_png_scaled(rgb: &RgbImage, scale: u32) -> (Vec<u8>, u32, u32) {
    let resized = if scale > 1 {
        imageops::resize(
            rgb,
            rgb.width() * scale,
            rgb.height() * scale,
            imageops::FilterType::Lanczos3,
        )
    } else {
        rgb.clone()
    };
    let (w, h) = (resized.width(), resized.height());
    let mut buf = Cursor::new(Vec::new());
    let _ = resized.write_to(&mut buf, image::ImageFormat::Png);
    (buf.into_inner(), w, h)
}

/// Add a crisp white border around a grayscale image before passing it to OCR.
/// OCR accuracy degrades sharply when glyphs touch image edges.
pub(super) fn pad_white(gray: &GrayImage, pad: u32) -> GrayImage {
    if pad == 0 {
        return gray.clone();
    }
    let mut out = GrayImage::from_pixel(
        gray.width() + pad * 2,
        gray.height() + pad * 2,
        Luma([255]),
    );
    imageops::overlay(&mut out, gray, pad as i64, pad as i64);
    out
}

/// Add a quiet-zone border filled with the median perimeter color around an RGB crop
/// so OCR engines (e.g. WinRT OCR) never clip or drop glyphs near strip/screen edges.
#[cfg(any(target_os = "windows", test))]
pub(super) fn pad_border_rgb(rgb: &RgbImage, pad: u32) -> RgbImage {
    let (w, h) = rgb.dimensions();
    if pad == 0 || w == 0 || h == 0 {
        return rgb.clone();
    }
    let mut rs = Vec::with_capacity((w as usize + h as usize) * 2);
    let mut gs = Vec::with_capacity((w as usize + h as usize) * 2);
    let mut bs = Vec::with_capacity((w as usize + h as usize) * 2);
    for x in 0..w {
        let top = rgb.get_pixel(x, 0).0;
        rs.push(top[0]);
        gs.push(top[1]);
        bs.push(top[2]);
        if h > 1 {
            let bot = rgb.get_pixel(x, h - 1).0;
            rs.push(bot[0]);
            gs.push(bot[1]);
            bs.push(bot[2]);
        }
    }
    for y in 1..h.saturating_sub(1) {
        let left = rgb.get_pixel(0, y).0;
        rs.push(left[0]);
        gs.push(left[1]);
        bs.push(left[2]);
        if w > 1 {
            let right = rgb.get_pixel(w - 1, y).0;
            rs.push(right[0]);
            gs.push(right[1]);
            bs.push(right[2]);
        }
    }
    rs.sort_unstable();
    gs.sort_unstable();
    bs.sort_unstable();
    let mid = rs.len() / 2;
    let bg = image::Rgb([
        rs.get(mid).copied().unwrap_or(255),
        gs.get(mid).copied().unwrap_or(255),
        bs.get(mid).copied().unwrap_or(255),
    ]);
    let mut out = RgbImage::from_pixel(w + pad * 2, h + pad * 2, bg);
    imageops::overlay(&mut out, rgb, pad as i64, pad as i64);
    out
}

/// Estimate the median horizontal text line height in pixels by measuring contiguous
/// scanline runs that contain at least 6 strong luminance transitions.
/// Returns `None` when the image has too little text structure or continuous texture.
pub(super) fn estimate_median_line_height(img: &RgbImage) -> Option<u32> {
    let mut runs: Vec<u32> = Vec::new();
    let mut height: u32 = 0;
    for row in img.rows() {
        let mut last: Option<i32> = None;
        let mut edges = 0u32;
        for pixel in row {
            let lum = (pixel[0] as i32 + 2 * pixel[1] as i32 + pixel[2] as i32) / 4;
            if last.is_some_and(|prev| (lum - prev).abs() > 28) {
                edges += 1;
            }
            last = Some(lum);
            if edges >= 6 {
                break;
            }
        }
        if edges >= 6 {
            height += 1;
        } else {
            if (6..=160).contains(&height) {
                runs.push(height);
            }
            height = 0;
        }
    }
    if (6..=160).contains(&height) {
        runs.push(height);
    }
    if runs.is_empty() {
        return None;
    }
    runs.sort_unstable();
    Some(runs[runs.len() / 2])
}

