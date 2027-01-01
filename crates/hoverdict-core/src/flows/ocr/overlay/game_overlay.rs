//! Share desktop block layout, color sampling and batching without opening the
//! interactive desktop overlay or touching its cancellation and clipboard state.
use super::{
    build_translation_batches, clamp_overlay_rects, compute_padded_block_rects,
    compute_safe_clear_margins, count_cjk_and_latin, deduplicate_work_items, format_overlay_line,
    format_translation_text, has_translatable_chars, is_suspicious_batch_echo,
    remove_pdf_line_breaks, resolve_overlay_block_langs, sample_block_style,
    select_overlay_candidates, strip_ui_bullet_ocr_artifacts, BatchGroup, OcrBlock, Work,
};
use crate::{
    core::config::AppConfig,
    platform::ocr::{ocr_rgb_blocks_with_route, OcrBlocksOutcome},
    state::{AppState, MAX_SELECTION_CHARS},
};
use futures_util::{stream, StreamExt};
use image::RgbImage;
use std::time::Duration;

pub(crate) struct Block {
    // Pixel coordinates within the captured region, excluding any window offsets.
    pub rect: [i32; 4],
    pub line_height: i32,
    pub bg: String,
    pub fg: String,
    pub bold: bool,
    pub text: String,
}

pub(crate) struct Page {
    blocks: Vec<Block>,
    work: Vec<Work>,
}

pub(crate) fn recognize(image: &RgbImage, cfg: &AppConfig) -> Result<Page, String> {
    let OcrBlocksOutcome::Blocks {
        full_text, blocks, ..
    } = ocr_rgb_blocks_with_route(
        image,
        &[],
        &cfg.ocr.overlay,
        cfg.ocr.cpu_threads,
        &mut Default::default(),
    )?
    else {
        return Err("未识别到文字，请重新框选".into());
    };
    if full_text.chars().count() > MAX_SELECTION_CHARS || blocks.len() > 140 {
        return Err("文字过多，请缩小游戏识别区域".into());
    }
    let (cjk, latin) = count_cjk_and_latin(&full_text);
    let page = layout(
        image,
        blocks,
        latin >= 12 && latin * 2 >= cjk * 3,
        cfg.auto_remove_line_breaks,
    );
    if page.work.is_empty() {
        return Err("没有可翻译的文字，请重新框选".into());
    }
    Ok(page)
}

fn layout(image: &RgbImage, source: Vec<OcrBlock>, english: bool, join_lines: bool) -> Page {
    let (w, h) = image.dimensions();
    let mut page = Page {
        blocks: Vec::new(),
        work: Vec::new(),
    };
    let mut original = Vec::new();
    let mut padded = Vec::new();
    for b in source {
        let mut text = if join_lines {
            remove_pdf_line_breaks(&b.text)
        } else {
            b.text.trim().to_owned()
        };
        if b.line_count <= 1 {
            text = strip_ui_bullet_ocr_artifacts(&text);
        }
        if !has_translatable_chars(&text) || b.w <= 0 || b.h <= 0 {
            continue;
        }
        let Some((from, to)) = resolve_overlay_block_langs(&text, english) else {
            continue;
        };
        let lines = b.line_count.max(b.text.lines().count()).max(1);
        let line_height = if b.avg_line_h > 0 {
            b.avg_line_h
        } else {
            (b.h / lines as i32).max(1)
        };
        let style = sample_block_style(image, b.x, b.y, b.w, b.h, line_height as f64);
        let margins = compute_safe_clear_margins(image, b.x, b.y, b.w, b.h, 4, 4);
        let (ink, rect) = compute_padded_block_rects(b.x, b.y, b.w, b.h, lines, w, h, margins);
        original.push(ink);
        padded.push(rect);
        page.work
            .push((page.blocks.len(), text, from.to_owned(), to, lines));
        page.blocks.push(Block {
            rect: [0; 4],
            line_height,
            bg: style.bg,
            fg: style.fg,
            bold: style.bold,
            text: String::new(),
        });
    }
    clamp_overlay_rects(&mut padded, &original);
    for (block, (x, y, width, height)) in page.blocks.iter_mut().zip(padded) {
        let px = |v: f64, size: u32| (v.clamp(0.0, 1.0) * size as f64).round() as i32;
        let left = px(x, w);
        let top = px(y, h);
        block.rect = [left, top, px(x + width, w) - left, px(y + height, h) - top];
    }
    page
}

async fn query(
    state: &AppState,
    cfg: &AppConfig,
    group: &BatchGroup,
    text: &str,
    current: &impl Fn() -> bool,
) -> Option<String> {
    for id in &group.candidates {
        if !current() {
            return None;
        }
        let request = state.engine.translate_one(
            0,
            id,
            cfg,
            text,
            &group.from_lang,
            &group.target,
            false,
            |_| {},
        );
        if let Ok(result) = tokio::time::timeout(Duration::from_secs(6), request).await {
            if let Some(value) = format_translation_text(text, &result) {
                return Some(value);
            }
        }
    }
    None
}

// Never zip a merged or split translation onto the wrong menu rows.
fn split_batch(output: &str, count: usize) -> Option<Vec<&str>> {
    if count == 1 {
        return Some(vec![output]);
    }
    let lines: Vec<_> = output
        .lines()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    (lines.len() == count).then_some(lines)
}

impl Page {
    pub async fn translate(
        mut self,
        state: &AppState,
        cfg: &AppConfig,
        current: impl Fn() -> bool + Sync,
    ) -> Result<Vec<Block>, String> {
        let mut items = deduplicate_work_items(self.work);
        for item in &mut items {
            item.candidates = select_overlay_candidates(cfg, &item.text);
        }
        let batches = build_translation_batches(items);
        let current = &current;
        let jobs = stream::iter(batches)
            .map(|batch| async move {
                let input = batch
                    .items
                    .iter()
                    .map(|(_, s)| s.as_str())
                    .collect::<Vec<_>>()
                    .join("\n");
                let result = query(state, cfg, &batch, &input, current).await;
                let count = batch.items.len();
                let lines = result.as_deref().and_then(|s| split_batch(s, count));
                let mut updates = Vec::new();
                for (index, (indices, source)) in batch.items.iter().enumerate() {
                    let line = lines.as_ref().map(|rows| rows[index]).filter(|line| {
                        count == 1
                            || !is_suspicious_batch_echo(
                                source,
                                line,
                                &batch.from_lang,
                                &batch.target,
                            )
                    });
                    let translated = if let Some(line) = line {
                        format_overlay_line(source, line)
                    } else if count > 1 && result.is_some() {
                        query(state, cfg, &batch, source, current)
                            .await
                            .unwrap_or_default()
                    } else {
                        continue;
                    };
                    for &idx in indices {
                        updates.push((idx, translated.clone()));
                    }
                }
                updates
            })
            .buffer_unordered(4);
        futures_util::pin_mut!(jobs);
        while let Some(updates) = jobs.next().await {
            if !current() {
                return Err("游戏窗口已切换".into());
            }
            for (idx, text) in updates {
                self.blocks[idx].text = text;
            }
        }
        self.blocks
            .retain(|b| !b.text.is_empty() && b.rect[2] > 0 && b.rect[3] > 0);
        if self.blocks.is_empty() {
            return Err("翻译失败，请检查网络和翻译服务".into());
        }
        Ok(self.blocks)
    }
}

#[test]
fn game_labels_keep_coordinates_and_duplicates_share_requests() {
    let image = RgbImage::new(320, 160);
    let label = |x, y| OcrBlock {
        text: "Resume".into(),
        x,
        y,
        w: 80,
        h: 24,
        line_count: 1,
        avg_line_h: 24,
    };
    let page = layout(&image, vec![label(10, 12), label(235, 130)], true, false);
    assert_eq!(page.blocks.len(), 2);
    for (block, (x, y)) in page.blocks.iter().zip([(10, 12), (235, 130)]) {
        let [l, t, w, h] = block.rect;
        assert!(l <= x && t <= y && l + w >= x + 80 && t + h >= y + 24);
        assert!(l >= 0 && t >= 0 && l + w <= 320 && t + h <= 160);
        assert_ne!(block.bg, block.fg);
    }
    let work = deduplicate_work_items(page.work);
    assert_eq!(work.len(), 1);
    assert_eq!(work[0].indices, vec![0, 1]);
    assert!(split_batch("合并了两行", 2).is_none());
    assert_eq!(split_batch("继续\n退出", 2), Some(vec!["继续", "退出"]));
    assert_eq!(split_batch("多行\n段落", 1), Some(vec!["多行\n段落"]));
}
