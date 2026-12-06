use image::{imageops, DynamicImage, GrayImage, Luma, RgbImage};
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
    let mut local_sum: u64 = 0;
    let mut local_cnt: u64 = 0;
    for y in y0..=y1 {
        for x in x0..=x1 {
            local_sum += gray.get_pixel(x, y).0[0] as u64;
            local_cnt += 1;
        }
    }
    let mean = local_sum as f64 / local_cnt.max(1) as f64;
    if mean < 128.0 {
        imageops::invert(&mut gray);
    }
    // Simple contrast stretch
    let (mut min_v, mut max_v) = (255u8, 0u8);
    for p in gray.pixels() {
        min_v = min_v.min(p.0[0]);
        max_v = max_v.max(p.0[0]);
    }
    if max_v > min_v + 10 {
        let range = (max_v - min_v) as f32;
        for p in gray.pixels_mut() {
            let v = (((p.0[0].saturating_sub(min_v)) as f32 / range) * 255.0).clamp(0.0, 255.0);
            *p = Luma([v as u8]);
        }
    }
    if scale > 1 {
        imageops::resize(
            &gray,
            gray.width() * scale,
            gray.height() * scale,
            imageops::FilterType::Lanczos3,
        )
    } else {
        gray
    }
}

pub(super) fn preprocess_crop(rgb: &RgbImage, scale: u32) -> GrayImage {
    preprocess_crop_around(rgb, scale, (rgb.width() / 2) as i32, (rgb.height() / 2) as i32)
}

pub(super) fn encode_png(gray: &GrayImage) -> Vec<u8> {
    let mut buf = Cursor::new(Vec::new());
    let _ = DynamicImage::ImageLuma8(gray.clone()).write_to(&mut buf, image::ImageFormat::Png);
    buf.into_inner()
}

/// Extract bright, low-saturation text (e.g. white desktop icon labels, subtitles,
/// HUD overlays) on colored/textured photo wallpapers as crisp black ink on white.
/// Requires nearby dark shadow/contrast pixels in the original image so large bright
/// wallpaper patches (sky, clouds, sun glare) are rejected.
pub(super) fn extract_white_text_mask(rgb: &RgbImage, scale: u32) -> GrayImage {
    let (ow, oh) = rgb.dimensions();
    if ow == 0 || oh == 0 {
        return GrayImage::new(0, 0);
    }

    // Precompute luminance & dark-shadow halo support on the unscaled image.
    // White UI text over wallpapers always has dark drop-shadow or dark background pixels
    // within a 3px radius; flat bright wallpaper regions do not.
    let ow_u = ow as usize;
    let oh_u = oh as usize;
    let mut lum_orig = vec![0u16; ow_u * oh_u];
    for (x, y, px) in rgb.enumerate_pixels() {
        let r = px.0[0] as u32;
        let g = px.0[1] as u32;
        let b = px.0[2] as u32;
        lum_orig[y as usize * ow_u + x as usize] = ((r * 299 + g * 587 + b * 114) / 1000) as u16;
    }

    let mut has_dark_halo = vec![false; ow_u * oh_u];
    let rad: isize = 3;
    for y in 0..oh_u {
        let y0 = (y as isize - rad).max(0) as usize;
        let y1 = (y as isize + rad).min(oh_u as isize - 1) as usize;
        for x in 0..ow_u {
            let cur_lum = lum_orig[y * ow_u + x];
            if cur_lum <= 150 {
                continue;
            }
            let x0 = (x as isize - rad).max(0) as usize;
            let x1 = (x as isize + rad).min(ow_u as isize - 1) as usize;
            let mut min_nb = 255u16;
            'nb: for ny in y0..=y1 {
                let row = ny * ow_u;
                for nx in x0..=x1 {
                    let v = lum_orig[row + nx];
                    if v < min_nb {
                        min_nb = v;
                        if min_nb + 45 < cur_lum {
                            break 'nb;
                        }
                    }
                }
            }
            if min_nb + 45 < cur_lum {
                has_dark_halo[y * ow_u + x] = true;
            }
        }
    }

    let scale_u = scale.max(1);
    let scaled = if scale_u > 1 {
        imageops::resize(
            rgb,
            ow * scale_u,
            oh * scale_u,
            imageops::FilterType::Lanczos3,
        )
    } else {
        rgb.clone()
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
        let is_white_text = lum > 175 && sat < 60 && has_dark_halo[oy * ow_u + ox];
        out.put_pixel(x, y, Luma([if is_white_text { 0 } else { 255 }]));
    }
    out
}

/// Fast local adaptive binarization using an integral image (summed-area table).
/// Produces crisp black text on white background even on low-contrast or textured
/// backgrounds (e.g. white desktop icon labels over a photo wallpaper).
#[allow(dead_code)]
pub(super) fn binarize_crop_adaptive(rgb: &RgbImage, scale: u32) -> GrayImage {
    let gray0 = imageops::grayscale(rgb);
    let gray = if scale > 1 {
        imageops::resize(
            &gray0,
            gray0.width() * scale,
            gray0.height() * scale,
            imageops::FilterType::Lanczos3,
        )
    } else {
        gray0
    };
    let w = gray.width() as usize;
    let h = gray.height() as usize;
    if w == 0 || h == 0 {
        return gray;
    }

    let total: u64 = gray.pixels().map(|p| p.0[0] as u64).sum();
    let global_mean = total as f64 / (w * h) as f64;
    let light_text = global_mean < 140.0;

    // Build 1-padded integral image of size (w + 1) x (h + 1)
    let stride = w + 1;
    let mut sat = vec![0u64; stride * (h + 1)];
    for y in 0..h {
        let mut row_sum = 0u64;
        for x in 0..w {
            row_sum += gray.get_pixel(x as u32, y as u32).0[0] as u64;
            sat[(y + 1) * stride + (x + 1)] = sat[y * stride + (x + 1)] + row_sum;
        }
    }

    let radius = (8 * scale.max(1)) as isize;
    let bias: i32 = 16;
    let mut out = GrayImage::new(w as u32, h as u32);
    for y in 0..h {
        let y0 = (y as isize - radius).max(0) as usize;
        let y1 = (y as isize + radius + 1).min(h as isize) as usize;
        for x in 0..w {
            let x0 = (x as isize - radius).max(0) as usize;
            let x1 = (x as isize + radius + 1).min(w as isize) as usize;
            let area = ((x1 - x0) * (y1 - y0)).max(1) as u64;
            let sum = sat[y1 * stride + x1] + sat[y0 * stride + x0]
                - sat[y0 * stride + x1]
                - sat[y1 * stride + x0];
            let local_mean = (sum / area) as i32;
            let v = gray.get_pixel(x as u32, y as u32).0[0] as i32;
            let is_ink = if light_text {
                v > local_mean + bias
            } else {
                v < local_mean - bias
            };
            out.put_pixel(x as u32, y as u32, Luma([if is_ink { 0 } else { 255 }]));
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
    let _ = DynamicImage::ImageRgb8(resized).write_to(&mut buf, image::ImageFormat::Png);
    (buf.into_inner(), w, h)
}

/// Add a crisp white border around a grayscale image before passing it to Tesseract.
/// Tesseract accuracy degrades sharply when glyphs touch image edges.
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

