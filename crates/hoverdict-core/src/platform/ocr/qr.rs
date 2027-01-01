//! Optional lightweight pure-Rust QR code detection for screenshot OCR overlay.
//!
//! Runs only when `AppConfig::ocr_qr_detect` is explicitly enabled by the user,
//! using `rqrr` directly on an integer-strided luma view of the already-captured
//! RGB screenshot (zero extra native dependencies, zero background overhead).

use image::RgbImage;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QrDetection {
    pub content: String,
    /// Validated `http://` or `https://` URL when the QR payload is a web link.
    pub url: Option<String>,
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

/// Extract a validated `http://` or `https://` URL from QR content.
/// Rejects unsafe schemes (`file:`, `javascript:`, `cmd:`, etc.).
pub fn parse_safe_http_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.contains(char::is_whitespace) {
        return None;
    }
    crate::platform::validate_http_url(trimmed).ok()
}

/// Detect QR codes in `rgb` using integer-stride grayscale sampling capped at ~1600px
/// so even 4K screenshots decode in a few milliseconds without cloning the buffer.
pub fn detect_qr_codes(rgb: &RgbImage) -> Vec<QrDetection> {
    let (w, h) = rgb.dimensions();
    if w < 21 || h < 21 {
        return Vec::new();
    }

    let max_dim = w.max(h);
    let stride = if max_dim > 1600 {
        max_dim.div_ceil(1600)
    } else {
        1
    };
    let sw = (w / stride).max(1) as usize;
    let sh = (h / stride).max(1) as usize;
    let raw = rgb.as_raw();
    let row_bytes = (w as usize) * 3;
    let stride_u = stride as usize;

    let mut prepared = rqrr::PreparedImage::prepare_from_greyscale(sw, sh, |x, y| {
        let sx = x * stride_u;
        let sy = y * stride_u;
        let off = sy * row_bytes + sx * 3;
        let r = raw[off] as u32;
        let g = raw[off + 1] as u32;
        let b = raw[off + 2] as u32;
        ((77 * r + 150 * g + 29 * b) >> 8) as u8
    });

    let grids = prepared.detect_grids();
    let mut found = Vec::new();
    for grid in grids {
        let Ok((_meta, content)) = grid.decode() else {
            continue;
        };
        let trimmed = content.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Some((x, y, bw, bh)) = bbox_from_corners(
            [
                (grid.bounds[0].x, grid.bounds[0].y),
                (grid.bounds[1].x, grid.bounds[1].y),
                (grid.bounds[2].x, grid.bounds[2].y),
                (grid.bounds[3].x, grid.bounds[3].y),
            ],
            stride as i32,
            w as i32,
            h as i32,
        ) else {
            continue;
        };
        let url = parse_safe_http_url(trimmed);
        found.push(QrDetection {
            content: trimmed.to_string(),
            url,
            x,
            y,
            w: bw,
            h: bh,
        });
    }
    dedup_qr_detections(found)
}

fn bbox_from_corners(
    corners: [(i32, i32); 4],
    stride: i32,
    img_w: i32,
    img_h: i32,
) -> Option<(i32, i32, i32, i32)> {
    let mut min_x = i32::MAX;
    let mut min_y = i32::MAX;
    let mut max_x = i32::MIN;
    let mut max_y = i32::MIN;
    for (cx, cy) in corners {
        min_x = min_x.min(cx.saturating_mul(stride));
        min_y = min_y.min(cy.saturating_mul(stride));
        max_x = max_x.max(cx.saturating_mul(stride));
        max_y = max_y.max(cy.saturating_mul(stride));
    }
    let x0 = min_x.clamp(0, (img_w - 1).max(0));
    let y0 = min_y.clamp(0, (img_h - 1).max(0));
    let x1 = max_x.clamp(x0, img_w);
    let y1 = max_y.clamp(y0, img_h);
    let w = x1 - x0;
    let h = y1 - y0;
    if w < 16 || h < 16 {
        return None;
    }
    Some((x0, y0, w, h))
}

fn dedup_qr_detections(mut items: Vec<QrDetection>) -> Vec<QrDetection> {
    items.sort_by_key(|d| (d.y, d.x));
    let mut out: Vec<QrDetection> = Vec::with_capacity(items.len());
    for item in items {
        let dup = out.iter().any(|existing| {
            existing.content == item.content
                && overlap_ratio(
                    (existing.x, existing.y, existing.w, existing.h),
                    (item.x, item.y, item.w, item.h),
                ) >= 0.5
        });
        if !dup {
            out.push(item);
        }
    }
    out
}

/// Returns `true` when an OCR text block heavily overlaps any detected QR bounding box
/// (so random OCR noise inside the QR pattern is suppressed).
pub fn overlaps_any_qr(block_rect: (i32, i32, i32, i32), qrs: &[QrDetection]) -> bool {
    qrs.iter()
        .any(|q| overlap_ratio(block_rect, (q.x, q.y, q.w, q.h)) >= 0.45)
}

fn overlap_ratio(a: (i32, i32, i32, i32), b: (i32, i32, i32, i32)) -> f64 {
    let (ax, ay, aw, ah) = a;
    let (bx, by, bw, bh) = b;
    let ox = (ax + aw).min(bx + bw) - ax.max(bx);
    let oy = (ay + ah).min(by + bh) - ay.max(by);
    if ox <= 0 || oy <= 0 {
        return 0.0;
    }
    let inter = (ox as f64) * (oy as f64);
    let area_a = ((aw.max(1) as f64) * (ah.max(1) as f64)).max(1.0);
    inter / area_a
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_safe_http_url_filters_schemes_and_whitespace() {
        assert_eq!(
            parse_safe_http_url("https://github.com/IOputting/HoverDict").as_deref(),
            Some("https://github.com/IOputting/HoverDict")
        );
        assert_eq!(parse_safe_http_url("javascript:alert(1)"), None);
        assert_eq!(parse_safe_http_url("file:///etc/passwd"), None);
        assert_eq!(parse_safe_http_url("WIFI:T:WPA;S:MyNet;P:1234;;"), None);
    }

    #[test]
    fn bbox_and_overlap_helpers_work() {
        let bbox = bbox_from_corners([(10, 20), (60, 20), (60, 70), (10, 70)], 2, 400, 400);
        assert_eq!(bbox, Some((20, 40, 100, 100)));
        let qrs = vec![QrDetection {
            content: "https://example.com".into(),
            url: Some("https://example.com".into()),
            x: 20,
            y: 40,
            w: 100,
            h: 100,
        }];
        assert!(overlaps_any_qr((30, 50, 40, 20), &qrs));
        assert!(!overlaps_any_qr((140, 50, 80, 20), &qrs));
    }

    #[test]
    fn blank_image_returns_no_qr_codes() {
        let blank = RgbImage::from_pixel(200, 200, image::Rgb([255, 255, 255]));
        assert!(detect_qr_codes(&blank).is_empty());
    }
}
