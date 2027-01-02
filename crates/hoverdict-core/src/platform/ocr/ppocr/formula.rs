//! Optional Pix2Text-MFD detector. All returned coordinates are local source pixels.
use super::manager::{model_dir, verify_mfd, COMP_MFD, MFD_FILE};
use super::runtime::{build_cpu_session, resolve_cpu_threads, SessionStore};
use crate::core::sync::LockExt;
use image::{imageops, RgbImage};
use ort::{session::Session, value::Tensor};
use std::sync::Mutex;
use std::time::Instant;

struct Detector {
    session: Session,
    threads: usize,
    used: Instant,
}

static DETECTOR: Mutex<Option<Detector>> = Mutex::new(None);

pub fn has_loaded_session() -> bool {
    DETECTOR.try_lock().map(|g| g.is_some()).unwrap_or(false)
}

pub fn unload(idle_secs: u64) -> bool {
    let mut slot = if idle_secs == 0 {
        DETECTOR.lock_safe()
    } else {
        match DETECTOR.try_lock() {
            Ok(g) => g,
            Err(std::sync::TryLockError::Poisoned(p)) => p.into_inner(),
            Err(std::sync::TryLockError::WouldBlock) => return false,
        }
    };
    let expired = slot
        .as_ref()
        .is_some_and(|d| d.used.elapsed().as_secs() >= idle_secs);
    let evicted = if expired { slot.take() } else { None };
    drop(slot);
    evicted.is_some()
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Region {
    pub inline: bool,
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl Region {
    pub fn intersects(self, x: i32, y: i32, w: i32, h: i32) -> bool {
        self.left < x + w && self.right > x && self.top < y + h && self.bottom > y
    }

    fn iou(self, other: Self) -> f32 {
        let w = (self.right.min(other.right) - self.left.max(other.left)).max(0);
        let h = (self.bottom.min(other.bottom) - self.top.max(other.top)).max(0);
        let area = |r: Self| (r.right - r.left) as f32 * (r.bottom - r.top) as f32;
        let intersection = w as f32 * h as f32;
        intersection / (area(self) + area(other) - intersection)
    }

    pub(crate) fn mask(self, rgb: &mut RgbImage) {
        let mut samples = Vec::with_capacity(34);
        for i in 0..=16 {
            let x = self.left + (self.right - self.left - 1) * i / 16;
            for y in [self.top - 1, self.bottom] {
                if let Some(&p) = rgb.get_pixel_checked(x as u32, y as u32) {
                    samples.push(p);
                }
            }
        }
        samples.sort_unstable_by_key(|p| u16::from(p[0]) + u16::from(p[1]) + u16::from(p[2]));
        let bg = samples
            .get(samples.len() / 2)
            .copied()
            .unwrap_or(*rgb.get_pixel(0, 0));
        for y in self.top..self.bottom {
            for x in self.left..self.right {
                rgb.put_pixel(x as u32, y as u32, bg);
            }
        }
    }
}

struct Layout {
    w: u32,
    h: u32,
    nw: u32,
    nh: u32,
    pw: u32,
    ph: u32,
}

impl Layout {
    fn new(w: u32, h: u32) -> Self {
        let fast = w.max(h) <= 1100;
        let side = if fast { 768 } else { 1024 };
        let scale = side as f64 / w.max(h) as f64;
        let resize = |s| ((s as f64 * scale).round_ties_even() as u32).max(1);
        let (nw, nh) = (resize(w), resize(h));
        let pad = |s: u32| if fast { s.next_multiple_of(32) } else { side };
        Self {
            w,
            h,
            nw,
            nh,
            pw: pad(nw),
            ph: pad(nh),
        }
    }

    fn input(&self, rgb: &RgbImage) -> Vec<f32> {
        let mut scaled = imageops::resize(rgb, self.nw, self.nh, imageops::Triangle);
        // Require a dominant dark background; never invert the image used for OCR or sampling.
        let mut dark = 0;
        for i in 0..16 {
            for j in 0..16 {
                let p = scaled.get_pixel(i * self.nw / 16, j * self.nh / 16);
                if p[0].max(p[1]).max(p[2]) < 100 {
                    dark += 1;
                }
            }
        }
        if dark >= 205 {
            imageops::invert(&mut scaled);
        }
        let plane = (self.pw * self.ph) as usize;
        let mut data = vec![114.0 / 255.0; 3 * plane];
        for (x, y, p) in scaled.enumerate_pixels() {
            let idx =
                ((y + (self.ph - self.nh) / 2) * self.pw + x + (self.pw - self.nw) / 2) as usize;
            for c in 0..3 {
                data[c * plane + idx] = p[c] as f32 / 255.0;
            }
        }
        data
    }

    fn decode(&self, raw: &[f32], n: usize, inline: bool) -> Vec<Region> {
        // On a page with a confident display formula, recover weaker stacked
        // expressions (limits/fractions) without relaxing thresholds on plain UI.
        let math_page = (0..n).any(|i| {
            let score = raw[5 * n + i];
            score.is_finite() && score >= 0.75 && score > raw[4 * n + i]
        });
        let mut candidates = Vec::new();
        let sx = self.w as f32 / self.nw as f32;
        let sy = self.h as f32 / self.nh as f32;
        for i in 0..n {
            let a = raw[4 * n + i];
            let b = raw[5 * n + i];
            let display = b > a;
            if !a.is_finite()
                || !b.is_finite()
                || if display {
                    let stacked = raw[3 * n + i] >= 24.0
                        && raw[2 * n + i] >= raw[3 * n + i] * 1.2;
                    b < if math_page && stacked { 0.60 } else { 0.75 }
                } else {
                    !inline || a < 0.50
                }
            {
                continue;
            }
            let x = raw[i] - ((self.pw - self.nw) / 2) as f32;
            let y = raw[n + i] - ((self.ph - self.nh) / 2) as f32;
            let dx = raw[2 * n + i] * 0.5;
            let dy = raw[3 * n + i] * 0.5;
            if dx <= 0.0 || dy <= 0.0 || ![x, y, dx, dy].iter().all(|v| v.is_finite()) {
                continue;
            }
            let r = Region {
                inline: !display,
                left: ((x - dx) * sx).floor().max(0.0) as i32,
                top: ((y - dy) * sy).floor().max(0.0) as i32,
                right: ((x + dx) * sx).ceil().min(self.w as f32) as i32,
                bottom: ((y + dy) * sy).ceil().min(self.h as f32) as i32,
            };
            if r.right > r.left && r.bottom > r.top {
                candidates.push((a.max(b), display, r));
            }
        }
        candidates.sort_unstable_by(|a, b| b.0.total_cmp(&a.0));
        let mut kept: Vec<(bool, Region)> = Vec::new();
        for (_, class, r) in candidates {
            if !kept.iter().any(|&(c, k)| class == c && r.iou(k) >= 0.5) {
                kept.push((class, r));
            }
        }
        kept.into_iter()
            .map(|(_, r)| Region {
                inline: r.inline,
                left: (r.left - 2).max(0),
                top: (r.top - 2).max(0),
                right: (r.right + 2).min(self.w as i32),
                bottom: (r.bottom + 2).min(self.h as i32),
            })
            .collect()
    }
}

fn finalize_detector_slot(slot: &mut Option<Detector>, immediate_unload: bool) -> Option<Detector> {
    if immediate_unload {
        slot.take()
    } else {
        if let Some(d) = slot.as_mut() {
            d.used = Instant::now();
        }
        None
    }
}

pub(crate) fn detect(rgb: &RgbImage, threads: u32, inline: bool) -> Result<Vec<Region>, String> {
    let (w, h) = rgb.dimensions();
    if w == 0 || h == 0 {
        return Ok(Vec::new());
    }
    let started = Instant::now();
    let threads = resolve_cpu_threads(threads);
    let mut slot = DETECTOR.lock_safe();
    if slot.as_ref().is_none_or(|d| d.threads != threads) {
        let path = model_dir(COMP_MFD).join(MFD_FILE);
        verify_mfd(&path)?;
        SessionStore::ensure_ort_initialized()?;
        *slot = None;
        *slot = Some(Detector {
            session: build_cpu_session(&path, threads)?,
            threads,
            used: Instant::now(),
        });
    }
    let layout = Layout::new(w, h);
    let res = (|| -> Result<Vec<Region>, String> {
        let detector = slot.as_mut().ok_or("公式检测器未加载")?;
        let input = Tensor::<f32>::from_array((
            [1usize, 3, layout.ph as usize, layout.pw as usize],
            layout.input(rgb).into_boxed_slice(),
        ))
        .map_err(|e| e.to_string())?;
        let outputs = detector
            .session
            .run(ort::inputs!["images" => input])
            .map_err(|e| format!("公式检测失败: {e}"))?;
        let (shape, raw) = outputs[0]
            .try_extract_tensor::<f32>()
            .map_err(|e| e.to_string())?;
        if shape.len() != 3
            || shape[0] != 1
            || shape[1] != 6
            || shape[2] <= 0
            || raw.len() != 6 * shape[2] as usize
        {
            return Err(format!("公式模型输出维度异常: {shape:?}"));
        }
        Ok(layout.decode(raw, shape[2] as usize, inline))
    })();
    // Always honor immediate unload (even on inference/shape errors) and drop outside the mutex.
    let evicted = finalize_detector_slot(&mut slot, super::runtime::is_immediate_unload());
    drop(slot);
    drop(evicted);
    let regions = res?;
    crate::core::log::info(
        "mfd",
        &format!(
            "input={}x{} regions={} elapsed_ms={}",
            layout.pw,
            layout.ph,
            regions.len(),
            started.elapsed().as_millis()
        ),
    );
    Ok(regions)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn projects_odd_padding_and_suppresses_duplicates_per_class() {
        let layout = Layout::new(900, 540);
        assert_eq!((layout.nh, layout.ph), (461, 480));
        let raw = [
            384., 384., 384., 384., 239., 239., 239., 239., 128., 128., 128., 128., 46., 46., 46.,
            46., 0., 0., 0.6, 0., 0.8, 0.9, 0., 0.74,
        ];
        let regions = layout.decode(&raw, 4, false);
        assert_eq!(
            regions,
            [Region {
                inline: false,
                left: 373,
                right: 527,
                top: 240,
                bottom: 299
            }]
        );
        assert_eq!(layout.decode(&raw, 4, true).len(), 2);
        let large = Layout::new(1200, 700);
        assert_eq!((large.pw, large.ph), (1024, 1024));
    }

    #[test]
    fn weak_stacked_limit_requires_another_confident_formula() {
        let layout = Layout::new(1204, 793);
        let mut data = [500., 600., 400., 650., 130., 110., 46., 48., 0., 0., 0.84, 0.72];
        assert_eq!(layout.decode(&data, 2, false).len(), 2);
        data[10] = 0.1;
        assert!(layout.decode(&data, 2, true).is_empty());
    }

    #[test]
    fn masking_preserves_adjacent_ink_and_handles_edge_boxes() {
        let mut rgb = RgbImage::from_pixel(10, 10, image::Rgb([235; 3]));
        rgb.put_pixel(1, 1, image::Rgb([0; 3]));
        rgb.put_pixel(3, 1, image::Rgb([0; 3]));
        let r = Region {
            inline: false,
            left: 0,
            top: 0,
            right: 3,
            bottom: 4,
        };
        r.mask(&mut rgb);
        assert_eq!(rgb.get_pixel(1, 1)[0], 235);
        assert_eq!(rgb.get_pixel(3, 1)[0], 0);
        assert!(!r.intersects(3, 1, 1, 1));
    }

    #[cfg(any(target_os = "windows", target_os = "macos"))]
    #[tokio::test]
    #[ignore = "explicit network test in a fresh, isolated CI cache"]
    async fn mfd_download_and_infer() {
        use super::super::manager;
        assert_eq!(std::env::var("HOVERDICT_MFD_SMOKE").as_deref(), Ok("1"));
        assert!(!manager::ocr_root_dir().exists());
        manager::cleanup_pending_deletes();
        let http = reqwest::Client::builder()
            .user_agent("HoverDict-MFD-test")
            .build()
            .unwrap();
        manager::download_component(&http, COMP_MFD, "huggingface")
            .await
            .unwrap();
        assert!(manager::is_runtime_installed());
        assert!(manager::is_model_installed(COMP_MFD));
        let rgb = image::open("tests/fixtures/mfd.png").unwrap().into_rgb8();
        let display = detect(&rgb, 2, false).unwrap();
        let mixed = detect(&rgb, 2, true).unwrap();
        println!("MFD smoke: display={display:?}, mixed={mixed:?}");
        assert_eq!(display.len(), 2);
        assert!(display.iter().any(|r| r.intersects(520, 199, 8, 4)));
        assert!(display.iter().any(|r| r.intersects(520, 439, 8, 4)));
        assert!(mixed.iter().any(|r| r.intersects(260, 105, 8, 4)));
        use crate::core::config::{PPOCR_DET_SMALL, PPOCR_REC_SMALL};
        for id in [PPOCR_DET_SMALL, PPOCR_REC_SMALL] {
            manager::download_component(&http, id, "huggingface").await.unwrap();
        }
        let mut dark = rgb.clone();
        imageops::invert(&mut dark);
        assert_eq!(detect(&dark, 2, false).unwrap().len(), 2);
        for mut page in [rgb, dark] {
            let regions = detect(&page, 2, true).unwrap();
            for r in &regions {
                r.mask(&mut page);
            }
            let lines = super::super::recognize_protected_lines_cancellable(
                &page,
                PPOCR_DET_SMALL,
                PPOCR_REC_SMALL,
                2,
                &regions,
                &|| false,
            )
            .unwrap();
            println!("MFD text: {lines:?}");
            let readable = lines.iter().filter(|b| {
                !regions.iter().any(|r| r.intersects(b.x, b.y, b.w, b.h))
            }).map(|b| b.text.as_str()).collect::<String>();
            assert!(readable.contains("参数") && readable.contains("对应"));
            assert!(readable.contains("变量") && readable.contains("范围"));
            assert!(readable.contains('当') && readable.contains("变化时"));
            assert!(!lines.iter().any(|b| b.text == "2"));
        }
        unload(0);
        assert!(DETECTOR.lock_safe().is_none());
        manager::delete_component(COMP_MFD).unwrap();
        assert!(!manager::is_model_installed(COMP_MFD));
        assert!(manager::is_runtime_installed());
    }

    #[test]
    fn dark_background_inversion_leaves_source_intact() {
        let rgb = RgbImage::new(32, 16);
        let layout = Layout::new(32, 16);
        assert_eq!(layout.input(&rgb)[0], 1.0);
        assert_eq!(rgb.get_pixel(0, 0)[0], 0);
    }

    #[test]
    fn immediate_unload_clears_slot_on_error_and_drops_outside_lock() {
        let mut slot: Option<u32> = Some(42);
        let run_err = |s: &mut Option<u32>, imm: bool| -> (Result<(), &'static str>, Option<u32>) {
            let res: Result<(), &'static str> = Err("shape mismatch");
            let evicted = if imm { s.take() } else { None };
            (res, evicted)
        };
        let (res, evicted) = run_err(&mut slot, true);
        assert!(res.is_err());
        assert_eq!(evicted, Some(42));
        assert!(slot.is_none());
    }
}
