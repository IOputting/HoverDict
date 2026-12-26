//! Detect a printed dot leader from the pixels, even if OCR discarded the dots.
//! Only the used part of the leader is covered. Page numbers stay in the source.
use super::{group_around_regions, OcrBlock, Region, RgbImage};
use regex::Regex;
use std::sync::LazyLock;

static PREFIX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^\s*(?:[一二三四五六七八九十百零]+、|[0-9]+[、.)])\s*").unwrap()
});

static SUFFIX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?:[.·。…⋯．•]\s*){2,}[0-9]*\s*$").unwrap()
});

#[derive(Clone, Copy)]
pub(crate) struct Leader {
    pub start: i32,
    pub end: i32,
}

// A capture owns its cache. Reuse both positive and negative pixel scans
// only when the final block has the same footprint and unmodified scan row.
#[derive(Default)]
pub(crate) struct LeaderCache(std::collections::HashMap<[i32; 4], Option<Leader>>);

impl LeaderCache {
    pub(crate) fn lookup(&mut self, rgb: &RgbImage, b: &OcrBlock, regions: &[Region]) -> Option<Leader> {
        if b.line_count > 1 || !b.text.chars().any(char::is_alphabetic) {
            return None;
        }
        if regions.iter().any(|r| r.bottom > b.y - 1 && r.top < b.y + b.h + 2 && r.right > b.x) {
            return leader(rgb, b);
        }
        *self.0.entry([b.x, b.y, b.w, b.h]).or_insert_with(|| leader(rgb, b))
    }
}

fn leader(rgb: &RgbImage, b: &OcrBlock) -> Option<Leader> {
    if b.line_count > 1 || !(8..=96).contains(&b.h) || !b.text.chars().any(char::is_alphabetic) {
        return None;
    }
    let x0 = b.x.max(0);
    let y0 = b.y.max(0);
    let y1 = (b.y + b.h + 2).min(rgb.height() as i32);
    let limit = rgb.width() as i32;
    if y1 <= y0 || x0 + 4 * b.h >= limit {
        return None;
    }
    let bg = rgb.get_pixel(x0 as u32, y0.saturating_sub(1).max(0) as u32);
    let mut first = 0;
    let mut last = 0;
    let mut dots = 0;
    let mut width = 0;
    let mut baseline = 0;
    let mut pitch = 0;
    for x in x0..limit {
        if dots == 0 && x > b.x + b.w + b.h {
            break;
        }
        let mut top = y1;
        let mut bottom = y0;
        for y in y0..y1 {
            let p = rgb.get_pixel(x as u32, y as u32);
            if (0..3).any(|c| p[c].abs_diff(bg[c]) > 60) {
                top = top.min(y);
                bottom = y;
            }
        }
        if top == y1 {
            width = 0;
            continue;
        }
        let dot = bottom - top <= (b.h / 5).max(2)
            && width < (b.h / 4).max(3)
            && (dots == 0 || (bottom - baseline).abs() <= 2);
        if dots >= 9 && last - first >= b.h * 2 && !dot {
            if x - last > b.h * 2 {
                return None;
            }
            if bottom - top >= b.h / 3 {
                return Some(Leader { start: first, end: last - 3 });
            }
            continue;
        }
        if !dot {
            dots = 0;
        } else if width == 0 {
            let step = x - last;
            if dots == 0 || step > b.h || (dots >= 2 && (step - pitch).abs() > 2) {
                first = x;
                baseline = bottom;
                dots = 0;
            }
            pitch = step;
            dots += 1;
            last = x;
        }
        width += 1;
    }
    None
}

// Leave the printed chapter number intact only when a real blank gutter
// separates it from the heading. Otherwise translate the entire label.
pub(crate) fn label<'a>(rgb: &RgbImage, b: &mut OcrBlock, s: &'a str) -> &'a str {
    let text = title(s);
    let Some(prefix) = PREFIX.find(text) else { return text };
    if prefix.end() == text.len() {
        return "";
    }
    let x0 = b.x.max(0);
    let y0 = b.y.max(0);
    let y1 = (b.y + b.h).min(rgb.height() as i32);
    let bg = rgb.get_pixel(x0 as u32, (y0 - 1).max(0) as u32);
    let mut last = x0;
    for x in x0..(x0 + 4 * b.h).min(b.x + b.w).min(rgb.width() as i32) {
        let ink = (y0..y1).any(|y| {
            let p = rgb.get_pixel(x as u32, y as u32);
            (0..3).any(|c| p[c].abs_diff(bg[c]) > 60)
        });
        if ink {
            if last - x0 >= b.h / 2 && x - last >= b.h / 2 {
                b.w -= x - b.x;
                b.x = x;
                return &text[prefix.end()..];
            }
            last = x;
        }
    }
    text
}

fn title(s: &str) -> &str {
    SUFFIX.find(s).map_or(s, |m| s[..m.start()].trim_end())
}

pub(super) fn group(rgb: &RgbImage, lines: Vec<OcrBlock>, regions: &[Region], cache: &mut LeaderCache) -> Vec<OcrBlock> {
    let (mut rows, ordinary): (Vec<_>, Vec<_>) =
        lines.into_iter().partition(|b| cache.lookup(rgb, b, regions).is_some());
    let mut blocks = group_around_regions(ordinary, regions);
    if !rows.is_empty() {
        blocks.append(&mut rows);
        blocks.sort_by_key(|b| (b.y, b.x));
    }
    blocks
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_printed_leader_without_consuming_page_number() {
        let mut img = RgbImage::from_pixel(300, 40, image::Rgb([255; 3]));
        let b = OcrBlock { x: 10, y: 8, w: 100, h: 20, text: "二、准备工作".into(),
            line_count: 1, avg_line_h: 20 };
        for x in (105..260).step_by(5) {
            img.put_pixel(x, 26, image::Rgb([0; 3]));
        }
        assert!(leader(&img, &b).is_none());
        for y in 9..27 {
            img.put_pixel(264, y, image::Rgb([0; 3]));
        }
        let mut cache = LeaderCache::default();
        let dots = cache.lookup(&img, &b, &[]).unwrap();
        assert!(cache.lookup(&img, &b, &[]).is_some());
        assert_eq!(cache.0.len(), 1);
        let region = Region { left: 100, right: 290, top: 20, bottom: 30, inline: true };
        let blank = RgbImage::from_pixel(300, 40, image::Rgb([255; 3]));
        assert!(cache.lookup(&blank, &b, &[region]).is_none());
        assert_eq!(dots.start, 105);
        assert!(dots.end < 264 && dots.end > 240);
        assert_eq!(title("MPLAB IDE v8.00......12"), "MPLAB IDE v8.00");
    }
}
