//! Split masked lines in source coordinates, before CTC decoding. Never assign
//! pieces of an already decoded string to boxes by character count.
use super::det::DetBox;
use super::formula::Region;
use image::RgbImage;

fn ink_bounds(rgb: &RgbImage, area: Region, bg: image::Rgb<u8>) -> Option<Region> {
    let mut bounds = Region {
            inline: false,
        left: area.right, right: area.left, top: area.bottom, bottom: area.top,
    };
    let mut count = 0;
    for y in area.top..area.bottom {
        for x in area.left..area.right {
            let p = rgb.get_pixel(x as u32, y as u32);
            if (0..3).any(|k| p[k].abs_diff(bg[k]) > 55) {
                bounds.left = bounds.left.min(x);
                bounds.right = bounds.right.max(x + 1);
                bounds.top = bounds.top.min(y);
                bounds.bottom = bounds.bottom.max(y + 1);
                count += 1;
            }
        }
    }
    (count >= 8 && bounds.bottom - bounds.top >= 5).then_some(bounds)
}

fn crop(ink: Region, area: Region) -> DetBox {
    let pad = ((ink.bottom - ink.top) / 5).clamp(2, 8);
    DetBox {
        x0: (ink.left - pad).max(area.left),
        x1: (ink.right + pad).min(area.right),
        y0: (ink.top - pad).max(area.top),
        y1: (ink.bottom + pad).min(area.bottom),
        core_x0: ink.left, core_x1: ink.right,
        core_y0: ink.top, core_y1: ink.bottom,
    }
}

pub(super) fn split_for_recognition(
    rgb: &RgbImage, boxes: Vec<DetBox>, regions: &[Region],
) -> Vec<DetBox> {
    let mut out = split_boxes(rgb, boxes, regions);
    // A DBNet unclip margin can reach across a small formula and capture the
    // leading stroke of the following text a second time. Discard only narrow
    // fragments inside a much wider crop, preserving isolated single characters.
    let slivers: Vec<bool> = out.iter().map(|b| {
        let width = b.core_x1 - b.core_x0;
        let height = b.core_y1 - b.core_y0;
        width * 2 < height && out.iter().any(|other| {
            other.core_x1 - other.core_x0 >= width * 3
                && other.core_x0 <= b.core_x0 + 1 && other.core_x1 >= b.core_x1 - 1
                && other.core_y0 <= b.core_y0 + 1 && other.core_y1 >= b.core_y1 - 1
        })
    }).collect();
    let mut flags = slivers.into_iter();
    out.retain(|_| !flags.next().unwrap_or(false));
    recover_short_runs(rgb, &mut out, regions);
    super::det::sort_boxes_reading_order(&mut out);
    out
}

fn split_boxes(rgb: &RgbImage, boxes: Vec<DetBox>, regions: &[Region]) -> Vec<DetBox> {
    let mut out = Vec::with_capacity(boxes.len());
    for b in boxes {
        let mut cuts: Vec<_> = regions.iter().filter(|r| {
            r.intersects(b.x0, b.y0, b.width(), b.height())
                && b.core_y1.min(r.bottom) - b.core_y0.max(r.top)
                    >= ((b.core_y1 - b.core_y0) / 3).max(1)
        }).collect();
        if cuts.is_empty() {
            out.push(b);
            continue;
        }
        cuts.sort_by_key(|r| r.left);
        let bg = *rgb.get_pixel(cuts[0].left as u32, cuts[0].top as u32);
        let mut left = b.x0.max(0);
        let end = b.x1.min(rgb.width() as i32);
        let mut emit = |left, right| {
            let area = Region {
            inline: false,
                left, right, top: b.y0.max(0), bottom: b.y1.min(rgb.height() as i32),
            };
            if let Some(ink) = ink_bounds(rgb, area, bg) {
                out.push(crop(ink, area));
            }
        };
        for r in cuts {
            emit(left, end.min(r.left));
            left = left.max(r.right);
        }
        emit(left, end);
    }

    out
}

fn recover_short_runs(rgb: &RgbImage, out: &mut Vec<DetBox>, regions: &[Region]) {
    // DBNet can miss a lone character next to an inline variable. Probe only
    // short, unclaimed gaps on a known text baseline, never a whole page.
    let detected = out.len();
    for r in regions {
        if out.len() >= detected + 24 {
            break;
        }
        let Some(anchor) = out[..detected].iter().find(|b| {
            let h = (b.core_y1 - b.core_y0).max(1);
            let gap = (b.core_x0 - r.right).max(r.left - b.core_x1);
            gap >= 0 && gap <= h && r.bottom - r.top <= 2 * h
                && b.core_y1.min(r.bottom) - b.core_y0.max(r.top) >= h / 2
        }).copied() else { continue };
        let h = (anchor.core_y1 - anchor.core_y0).clamp(6, 96);
        let (left, right) = if anchor.core_x0 >= r.right {
            ((r.left - 3 * h).max(0), r.left)
        } else {
            (r.right, (r.right + 3 * h).min(rgb.width() as i32))
        };
        let area = Region {
            inline: false,
            left, right, top: (anchor.core_y0 - h / 3).max(0),
            bottom: (anchor.core_y1 + h / 3).min(rgb.height() as i32),
        };
        let bg = *rgb.get_pixel(r.left as u32, r.top as u32);
        let Some(ink) = ink_bounds(rgb, area, bg) else { continue };
        let w = ink.right - ink.left;
        let height = ink.bottom - ink.top;
        let gap = (ink.left - r.right).max(r.left - ink.right);
        if height < h / 2 || height > h * 3 / 2 || w < h / 3 || w > 2 * h || gap > h
            || out.iter().any(|b| ink.intersects(b.x0, b.y0, b.width(), b.height()))
            || regions.iter().any(|other| other.intersects(ink.left, ink.top, w, height))
        {
            continue;
        }
        out.push(crop(ink, area));
    }
}

// Native engines can return one string for both sides of a masked gap.
// Re-read only those fragments, with a bounded number of extra engine calls.
pub(crate) fn native_fragments(
    rgb: &RgbImage, lines: Vec<super::OcrBlock>, regions: &[Region],
) -> Result<Vec<super::OcrBlock>, String> {
    if regions.is_empty() {
        return Ok(lines);
    }
    let (result, skipped) = reread_lines(rgb, lines, regions, super::super::ocr_rgb_text);
    if skipped > 0 {
        let message = format!("有 {skipped} 行公式旁的正文未能完整识别，已保留原图。可缩小选区或换用 PP-OCR。");
        if result.is_empty() {
            return Err(message);
        }
        crate::platform::send_notification("HoverDict OCR", &message);
    }
    Ok(result)
}

fn reread_lines(
    rgb: &RgbImage, lines: Vec<super::OcrBlock>, regions: &[Region],
    mut recognize: impl FnMut(&RgbImage) -> Result<String, String>,
) -> (Vec<super::OcrBlock>, usize) {
    let mut result = Vec::with_capacity(lines.len());
    let mut budget = 16;
    let mut skipped = 0;
    for line in lines {
        if !regions.iter().any(|r| r.intersects(line.x, line.y, line.w, line.h)) {
            result.push(line);
            continue;
        }
        let area = Region {
            inline: false,
            left: line.x.max(0), top: line.y.max(0),
            right: (line.x + line.w).min(rgb.width() as i32),
            bottom: (line.y + line.h).min(rgb.height() as i32),
        };
        if area.right <= area.left || area.bottom <= area.top {
            continue;
        }
        let parts = split_boxes(rgb, vec![crop(area, area)], regions);
        // Never place the original full line into a smaller surviving crop.
        // Commit a row only if all its fragments fit and decode successfully.
        if parts.is_empty() || parts.len() > budget || parts.iter().any(|b| {
            regions.iter().any(|r| r.intersects(b.x0, b.y0, b.width(), b.height()))
        }) {
            skipped += 1;
            continue;
        }
        let start = result.len();
        for b in &parts {
            budget -= 1;
            let patch = image::imageops::crop_imm(
                rgb, b.x0 as u32, b.y0 as u32, b.width() as u32, b.height() as u32,
            ).to_image();
            let Some(text) = recognize(&patch).ok().filter(|s| !s.trim().is_empty()) else {
                result.truncate(start);
                skipped += 1;
                break;
            };
            result.push(super::OcrBlock {
                x: b.core_x0, y: b.core_y0, w: b.core_x1 - b.core_x0,
                h: b.core_y1 - b.core_y0, avg_line_h: b.core_y1 - b.core_y0,
                text, line_count: 1,
            });
        }
    }
    (result, skipped)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_budget_and_errors_preserve_complete_rows() {
        let mut img = RgbImage::new(80, 20);
        let cut = Region { inline: true, left: 30, right: 50, top: 0, bottom: 20 };
        let line = super::super::OcrBlock {
            x: 0, y: 0, w: 80, h: 20, avg_line_h: 20, line_count: 1, text: "whole".into(),
        };
        for x in 5..20 {
            for y in 4..16 {
                img.put_pixel(x, y, image::Rgb([255; 3]));
            }
        }
        let (out, skipped) = reread_lines(&img, vec![line.clone(); 17], &[cut], |_| Ok("left".into()));
        assert_eq!((out.len(), skipped), (16, 1));
        assert!(out.iter().all(|b| b.text == "left"));
        for x in 55..70 {
            for y in 4..16 {
                img.put_pixel(x, y, image::Rgb([255; 3]));
            }
        }
        let mut replies = [Ok("left".into()), Err("failed".into())].into_iter();
        let (out, skipped) = reread_lines(&img, vec![line], &[cut], |_| replies.next().unwrap());
        assert!(out.is_empty());
        assert_eq!(skipped, 1);
    }

    #[test]
    fn two_variables_create_three_independent_recognition_crops() {
        let mut rgb = RgbImage::new(160, 30);
        for start in [5, 60, 122] {
            for x in start..start+22 {
                for y in 6..24 {
                    rgb.put_pixel(x, y, image::Rgb([255; 3]));
                }
            }
        }
        let region = |left, right| Region { inline: true, left, right, top: 1, bottom: 29 };
        let cuts = [region(30, 55), region(90, 115)];
        let line = crop(region(4, 150), region(0, 160));
        let parts = split_for_recognition(&rgb, vec![line], &cuts);
        assert_eq!(parts.len(), 3);
        assert!(parts.iter().all(|b| !cuts.iter().any(|r|
            r.intersects(b.x0, b.y0, b.width(), b.height()))));
        let mut sliver = parts[1];
        sliver.core_x1 = sliver.core_x0 + 5;
        sliver.x1 = sliver.core_x1;
        let clean = split_for_recognition(&rgb, vec![parts[1], sliver], &cuts);
        assert_eq!(clean.len(), 3);
        let recovered = split_for_recognition(&rgb, vec![parts[1]], &cuts);
        assert_eq!(recovered.len(), 3);
    }
}
