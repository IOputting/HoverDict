//! Controller for the main translator window (`MiniWindow`).

use std::collections::HashMap;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use hoverdict_core::controller;
use hoverdict_core::services::TranslationResult;
use hoverdict_core::ui_host::{AppContext, WindowId};
use slint::{ComponentHandle, ModelRc, VecModel};

use crate::icons::load_service_icon;
use crate::{ExampleItem, ExchangeItem, MiniWindow, PartItem, PhoneticItem, ServiceCardItem};

const LANG_CODES: [&str; 10] = [
    "auto", "zh-CN", "en", "ja", "ko", "fr", "de", "es", "ru", "zh-TW",
];

fn lang_code(idx: i32) -> &'static str {
    LANG_CODES
        .get(idx.max(0) as usize)
        .copied()
        .unwrap_or("auto")
}

fn lang_idx(code: &str) -> i32 {
    LANG_CODES
        .iter()
        .position(|&c| c == code)
        .unwrap_or(0) as i32
}

pub fn extract_result_text(r: &TranslationResult) -> String {
    if !r.translated_text.trim().is_empty() {
        return r.translated_text.trim().to_string();
    }
    r.parts
        .iter()
        .map(|p| {
            let means = p.means.join("；");
            if p.pos.is_empty() {
                means
            } else {
                format!("{} {means}", p.pos)
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[derive(Clone)]
struct CardEntry {
    orig_idx: usize,
    service_id: String,
    service_name: String,
    icon_ref: String,
    collapsed: bool,
    copy_flashed: bool,
    result: Option<TranslationResult>,
}

struct MiniInner {
    current_qid: u64,
    query_text: String,
    from_lang: String,
    to_lang: String,
    detected_lang: String,
    target_lang: String,
    cards: Vec<CardEntry>,
    pending: HashMap<u64, Vec<TranslationResult>>,
    history: Vec<String>,
    history_idx: Option<usize>,
    recorded_history_qid: u64,
    auto_copied_qid: u64,
    pinned: bool,
}

impl Default for MiniInner {
    fn default() -> Self {
        Self {
            current_qid: 0,
            query_text: String::new(),
            from_lang: "auto".into(),
            to_lang: "auto".into(),
            detected_lang: "en".into(),
            target_lang: "zh-CN".into(),
            cards: Vec::new(),
            pending: HashMap::new(),
            history: Vec::new(),
            history_idx: None,
            recorded_history_qid: 0,
            auto_copied_qid: 0,
            pinned: false,
        }
    }
}

pub struct MiniController {
    inner: Arc<Mutex<MiniInner>>,
}

impl MiniController {
    pub fn attach(win: &MiniWindow, ctx: Arc<AppContext>) -> Self {
        let inner = Arc::new(Mutex::new(MiniInner::default()));

        // Hydrate nav history from disk
        {
            let inner_c = Arc::clone(&inner);
            let weak = win.as_weak();
            hoverdict_core::runtime::spawn(async move {
                let list = controller::get_query_history().await;
                let mut hist: Vec<String> = list
                    .into_iter()
                    .take(30)
                    .map(|h| h.text)
                    .collect();
                hist.reverse();
                let (has_h, can_b, can_f) = if let Ok(mut g) = inner_c.lock() {
                    if g.history.is_empty() && !hist.is_empty() {
                        g.history = hist;
                        g.history_idx = Some(g.history.len() - 1);
                    }
                    nav_flags(&g)
                } else {
                    (false, false, false)
                };
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(w) = weak.upgrade() {
                        w.set_has_history(has_h);
                        w.set_can_go_back(can_b);
                        w.set_can_go_forward(can_f);
                    }
                });
            });
        }

        {
            let ctx_c = Arc::clone(&ctx);
            win.on_internal_click(move || {
                controller::mark_internal_click(&ctx_c, "mini");
            });
        }
        {
            let inner_c = Arc::clone(&inner);
            let ctx_c = Arc::clone(&ctx);
            let weak = win.as_weak();
            win.on_translate_triggered(move || {
                if let Some(w) = weak.upgrade() {
                    let text = w.get_query_text().to_string();
                    do_translate(&w, &ctx_c, &inner_c, text, false, true);
                }
            });
        }
        {
            let weak = win.as_weak();
            win.on_query_edited(move |t| {
                let word = t.trim().to_string();
                let weak_c = weak.clone();
                hoverdict_core::runtime::spawn(async move {
                    let saved = if word.is_empty() {
                        false
                    } else {
                        controller::is_vocab_saved(word).await
                    };
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(w) = weak_c.upgrade() {
                            w.set_starred(saved);
                        }
                    });
                });
            });
        }
        {
            let inner_c = Arc::clone(&inner);
            let ctx_c = Arc::clone(&ctx);
            let weak = win.as_weak();
            win.on_from_lang_changed(move |idx| {
                if let Ok(mut g) = inner_c.lock() {
                    g.from_lang = lang_code(idx).to_string();
                }
                if let Some(w) = weak.upgrade() {
                    let t = w.get_query_text().to_string();
                    if !t.trim().is_empty() {
                        do_translate(&w, &ctx_c, &inner_c, t, false, false);
                    }
                }
            });
        }
        {
            let inner_c = Arc::clone(&inner);
            let ctx_c = Arc::clone(&ctx);
            let weak = win.as_weak();
            win.on_to_lang_changed(move |idx| {
                if let Ok(mut g) = inner_c.lock() {
                    g.to_lang = lang_code(idx).to_string();
                }
                if let Some(w) = weak.upgrade() {
                    let t = w.get_query_text().to_string();
                    if !t.trim().is_empty() {
                        do_translate(&w, &ctx_c, &inner_c, t, false, false);
                    }
                }
            });
        }
        {
            let inner_c = Arc::clone(&inner);
            let ctx_c = Arc::clone(&ctx);
            let weak = win.as_weak();
            win.on_swap_langs(move || {
                let (fi, ti) = if let Ok(mut g) = inner_c.lock() {
                    let eff_from = if g.from_lang == "auto" {
                        g.detected_lang.clone()
                    } else {
                        g.from_lang.clone()
                    };
                    let eff_to = if g.to_lang == "auto" {
                        g.target_lang.clone()
                    } else {
                        g.to_lang.clone()
                    };
                    g.from_lang = eff_to;
                    g.to_lang = eff_from;
                    (lang_idx(&g.from_lang), lang_idx(&g.to_lang))
                } else {
                    (0, 0)
                };
                if let Some(w) = weak.upgrade() {
                    w.set_from_lang_idx(fi);
                    w.set_to_lang_idx(ti);
                    let t = w.get_query_text().to_string();
                    if !t.trim().is_empty() {
                        do_translate(&w, &ctx_c, &inner_c, t, false, false);
                    }
                }
            });
        }
        {
            let inner_c = Arc::clone(&inner);
            let ctx_c = Arc::clone(&ctx);
            let weak = win.as_weak();
            win.on_nav_back(move || {
                let next_text = inner_c.lock().ok().and_then(|mut g| {
                    let idx = g.history_idx?;
                    if idx > 0 {
                        g.history_idx = Some(idx - 1);
                        g.history.get(idx - 1).cloned()
                    } else {
                        None
                    }
                });
                if let (Some(text), Some(w)) = (next_text, weak.upgrade()) {
                    w.set_query_text(text.clone().into());
                    do_translate(&w, &ctx_c, &inner_c, text, false, false);
                }
            });
        }
        {
            let inner_c = Arc::clone(&inner);
            let ctx_c = Arc::clone(&ctx);
            let weak = win.as_weak();
            win.on_nav_forward(move || {
                let next_text = inner_c.lock().ok().and_then(|mut g| {
                    let idx = g.history_idx?;
                    if idx + 1 < g.history.len() {
                        g.history_idx = Some(idx + 1);
                        g.history.get(idx + 1).cloned()
                    } else {
                        None
                    }
                });
                if let (Some(text), Some(w)) = (next_text, weak.upgrade()) {
                    w.set_query_text(text.clone().into());
                    do_translate(&w, &ctx_c, &inner_c, text, false, false);
                }
            });
        }
        {
            let inner_c = Arc::clone(&inner);
            let ctx_c = Arc::clone(&ctx);
            let weak = win.as_weak();
            win.on_toggle_pin(move || {
                let pinned = inner_c
                    .lock()
                    .map(|mut g| {
                        g.pinned = !g.pinned;
                        g.pinned
                    })
                    .unwrap_or(false);
                controller::set_mini_pinned(&ctx_c, pinned);
                if let Some(w) = weak.upgrade() {
                    w.set_pinned(pinned);
                }
            });
        }
        {
            let ctx_c = Arc::clone(&ctx);
            win.on_open_settings(move || {
                controller::open_window(&ctx_c, WindowId::Settings, None);
            });
        }
        {
            let inner_c = Arc::clone(&inner);
            let ctx_c = Arc::clone(&ctx);
            let weak = win.as_weak();
            win.on_toggle_star(move || {
                let Some(w) = weak.upgrade() else { return };
                let word = w.get_query_text().trim().to_string();
                if word.is_empty() {
                    return;
                }
                let (phonetic, meaning, lang) = inner_c
                    .lock()
                    .map(|g| {
                        let first_ok = g.cards.iter().find_map(|c| {
                            let r = c.result.as_ref()?;
                            if r.error.is_none() {
                                Some(r)
                            } else {
                                None
                            }
                        });
                        let ph = first_ok
                            .map(|r| {
                                r.phonetics
                                    .iter()
                                    .take(2)
                                    .map(|p| p.text.clone())
                                    .collect::<Vec<_>>()
                                    .join("  ")
                            })
                            .unwrap_or_default();
                        let mean = first_ok.map(extract_result_text).unwrap_or_default();
                        (ph, mean, g.detected_lang.clone())
                    })
                    .unwrap_or_default();
                let ctx_run = Arc::clone(&ctx_c);
                let weak_c = weak.clone();
                hoverdict_core::runtime::spawn(async move {
                    let saved =
                        controller::toggle_vocab(&ctx_run, word, phonetic, meaning, lang, None)
                            .await;
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(w) = weak_c.upgrade() {
                            w.set_starred(saved);
                        }
                    });
                });
            });
        }
        {
            let inner_c = Arc::clone(&inner);
            let ctx_c = Arc::clone(&ctx);
            let weak = win.as_weak();
            win.on_speak_source(move || {
                let Some(w) = weak.upgrade() else { return };
                let text = w.get_query_text().trim().to_string();
                if text.is_empty() {
                    return;
                }
                let lang = inner_c
                    .lock()
                    .map(|g| g.detected_lang.clone())
                    .unwrap_or_else(|_| "en".into());
                controller::speak_text(&ctx_c, text, lang, None);
            });
        }
        {
            let weak = win.as_weak();
            win.on_copy_source(move || {
                let Some(w) = weak.upgrade() else { return };
                let text = w.get_query_text().trim().to_string();
                if text.is_empty() {
                    return;
                }
                controller::copy_text(text);
                w.set_copy_source_flashed(true);
                let weak_c = weak.clone();
                hoverdict_core::runtime::spawn(async move {
                    tokio::time::sleep(Duration::from_millis(1000)).await;
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(w) = weak_c.upgrade() {
                            w.set_copy_source_flashed(false);
                        }
                    });
                });
            });
        }
        {
            let ctx_c = Arc::clone(&ctx);
            win.on_trigger_ocr(move || {
                controller::trigger_ocr(&ctx_c);
            });
        }
        {
            let inner_c = Arc::clone(&inner);
            let weak = win.as_weak();
            win.on_clear_all(move || {
                if let Ok(mut g) = inner_c.lock() {
                    g.current_qid += 1;
                    g.query_text.clear();
                    g.cards.clear();
                    g.pending.clear();
                }
                if let Some(w) = weak.upgrade() {
                    w.set_query_text("".into());
                    w.set_lang_badge("中英自动".into());
                    w.set_global_error("".into());
                    w.set_no_services(false);
                    w.set_starred(false);
                    w.set_cards(ModelRc::from(Rc::new(VecModel::<ServiceCardItem>::default())));
                }
            });
        }
        {
            let ctx_c = Arc::clone(&ctx);
            win.on_hide_requested(move || {
                controller::hide_window(&ctx_c, WindowId::Mini);
            });
        }
        {
            let inner_c = Arc::clone(&inner);
            let ctx_c = Arc::clone(&ctx);
            let weak = win.as_weak();
            win.on_card_expand(move |sid| {
                trigger_single_card(&weak, &ctx_c, &inner_c, sid.as_str(), false);
            });
        }
        {
            let inner_c = Arc::clone(&inner);
            let ctx_c = Arc::clone(&ctx);
            let weak = win.as_weak();
            win.on_card_retry(move |sid| {
                trigger_single_card(&weak, &ctx_c, &inner_c, sid.as_str(), true);
            });
        }
        {
            let inner_c = Arc::clone(&inner);
            let ctx_c = Arc::clone(&ctx);
            let weak = win.as_weak();
            win.on_card_copy(move |sid| {
                copy_card(&weak, &ctx_c, &inner_c, sid.as_str());
            });
        }
        {
            let inner_c = Arc::clone(&inner);
            let ctx_c = Arc::clone(&ctx);
            win.on_card_speak(move |sid| {
                let data = inner_c.lock().ok().and_then(|g| {
                    let c = g.cards.iter().find(|c| c.service_id == sid.as_str())?;
                    let r = c.result.as_ref()?;
                    let txt = extract_result_text(r);
                    let lang = if r.target_lang.is_empty() {
                        "zh-CN".to_string()
                    } else {
                        r.target_lang.clone()
                    };
                    Some((txt, lang))
                });
                if let Some((txt, lang)) = data {
                    if !txt.is_empty() {
                        controller::speak_text(&ctx_c, txt, lang, None);
                    }
                }
            });
        }
        {
            let ctx_c = Arc::clone(&ctx);
            win.on_phonetic_speak(move |word, audio_url| {
                let url = if audio_url.is_empty() {
                    None
                } else {
                    Some(audio_url.to_string())
                };
                controller::speak_text(&ctx_c, word.to_string(), "en".into(), url);
            });
        }
        {
            let inner_c = Arc::clone(&inner);
            let ctx_c = Arc::clone(&ctx);
            let weak = win.as_weak();
            win.on_copy_card_by_index(move |idx| {
                let sid_and_pinned = inner_c.lock().ok().and_then(|g| {
                    let cfg = ctx_c.state.config_snapshot();
                    let visible: Vec<&CardEntry> = g
                        .cards
                        .iter()
                        .filter(|c| !c.collapsed && !is_card_hidden(c, cfg.hide_failed_services, g.cards.len()))
                        .collect();
                    let card = visible.get(idx.max(0) as usize)?;
                    card.result.as_ref()?;
                    Some((card.service_id.clone(), g.pinned))
                });
                if let Some((sid, pinned)) = sid_and_pinned {
                    copy_card(&weak, &ctx_c, &inner_c, &sid);
                    if !pinned {
                        let ctx_h = Arc::clone(&ctx_c);
                        hoverdict_core::runtime::spawn(async move {
                            tokio::time::sleep(Duration::from_millis(180)).await;
                            controller::hide_window(&ctx_h, WindowId::Mini);
                        });
                    }
                }
            });
        }
        {
            let inner_c = Arc::clone(&inner);
            let ctx_c = Arc::clone(&ctx);
            let weak = win.as_weak();
            win.on_reverse_lookup_pos(move |raw, mx, my, box_w, font_px| {
                let candidate = extract_clicked_term(raw.as_str(), mx, my, box_w, font_px);
                if candidate.is_empty() || candidate.chars().count() > 48 {
                    return;
                }
                if let Some(w) = weak.upgrade() {
                    if !w.get_query_text().trim().eq_ignore_ascii_case(&candidate) {
                        w.set_query_text(candidate.clone().into());
                        do_translate(&w, &ctx_c, &inner_c, candidate, false, true);
                    }
                }
            });
        }

        {
            let ctx_c = Arc::clone(&ctx);
            win.on_desired_height_changed(move |h| {
                let logical_h = (h.round() as u32).clamp(190, 660);
                ctx_c.ui.resize_mini_height(logical_h);
            });
        }

        Self { inner }
    }

    pub fn set_query(&self, win: &MiniWindow, ctx: &Arc<AppContext>, text: String) {
        win.set_query_text(text.clone().into());
        win.set_manual_pane_height(false);
        win.invoke_focus_root();
        do_translate(win, ctx, &self.inner, text, false, true);
    }

    pub fn on_translate_result(
        &self,
        win: &MiniWindow,
        ctx: &Arc<AppContext>,
        res: TranslationResult,
    ) {
        let mut should_record_history: Option<(String, String, String)> = None;
        let mut should_auto_copy: Option<String> = None;

        {
            let Ok(mut g) = self.inner.lock() else { return };
            if res.query_id > g.current_qid {
                g.pending.entry(res.query_id).or_default().push(res);
                return;
            }
            if res.query_id != g.current_qid {
                return;
            }
            let cfg = ctx.state.config_snapshot();
            let finished_ok = res.is_finished && !res.is_streaming && res.error.is_none();
            let extracted = if finished_ok {
                extract_result_text(&res)
            } else {
                String::new()
            };
            let sid_for_copy = res.service_id.clone();
            let mut matched = false;
            if let Some(card) = g.cards.iter_mut().find(|c| c.service_id == res.service_id) {
                card.collapsed = false;
                card.result = Some(res);
                matched = true;
            }
            if matched && finished_ok && !extracted.is_empty() {
                let qid = g.current_qid;
                if g.recorded_history_qid != qid {
                    g.recorded_history_qid = qid;
                    let summary: String = extracted.chars().take(160).collect();
                    should_record_history =
                        Some((g.query_text.clone(), summary, g.detected_lang.clone()));
                }
                if cfg.auto_copy_translation && g.auto_copied_qid != qid {
                    g.auto_copied_qid = qid;
                    should_auto_copy = Some(sid_for_copy);
                }
            }
            if cfg.prioritize_ready_results {
                g.cards.sort_by_key(|c| (ready_rank(c), c.orig_idx));
            }
        }

        sync_cards_to_ui(win, ctx, &self.inner);

        if let Some((text, summary, lang)) = should_record_history {
            let ctx_c = Arc::clone(ctx);
            hoverdict_core::runtime::spawn(async move {
                controller::record_query_history(&ctx_c, text, summary, lang).await;
            });
        }
        if let Some(sid) = should_auto_copy {
            let weak = win.as_weak();
            copy_card(&weak, ctx, &self.inner, &sid);
        }
    }

    pub fn refresh_star(&self, win: &MiniWindow) {
        let word = win.get_query_text().trim().to_string();
        let weak = win.as_weak();
        hoverdict_core::runtime::spawn(async move {
            let saved = if word.is_empty() {
                false
            } else {
                controller::is_vocab_saved(word).await
            };
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(w) = weak.upgrade() {
                    w.set_starred(saved);
                }
            });
        });
    }
}

fn approx_char_width(ch: char, font_px: f64) -> f64 {
    if ch == ' ' {
        font_px * 0.30
    } else if ch.is_ascii_uppercase() || ch == 'W' || ch == 'M' {
        font_px * 0.66
    } else if ch.is_ascii() {
        font_px * 0.52
    } else {
        font_px * 1.02
    }
}

/// Pixel-accurate word/gloss hit-tester matching Slint word-wrap layout.
/// Uses actual `(mouse_x, mouse_y, box_w, font_px)` instead of naive `x / width` ratio,
/// so clicking a word on any wrapped line hits that exact word or semicolon-separated gloss.
fn extract_clicked_term(raw: &str, mx: f32, my: f32, box_w: f32, font_px: f32) -> String {
    let trimmed = raw.trim().trim_start_matches('•').trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let clean_piece = |s: &str| -> String {
        s.trim()
            .trim_matches(|c: char| {
                matches!(
                    c,
                    '“' | '”'
                        | '"'
                        | '\''
                        | '('
                        | ')'
                        | '（'
                        | '）'
                        | '【'
                        | '】'
                        | '['
                        | ']'
                        | '…'
                        | '.'
                        | ','
                        | '，'
                        | '。'
                        | '!'
                        | '！'
                        | '?'
                        | '？'
                        | ':'
                        | '：'
                )
            })
            .trim()
            .to_string()
    };

    let fs = (font_px as f64).clamp(10.0, 28.0);
    let avail_w = ((box_w as f64) - 4.0).max(40.0);
    let line_h = fs * 1.42;
    let target_line = ((my.max(0.0) as f64) / line_h).floor() as usize;
    let target_x = (mx.max(0.0) as f64 - 2.0).max(0.0);

    // 1. Dictionary gloss list separated by semicolons ("编辑；已编辑；被编辑")
    if trimmed.contains('；') || trimmed.contains(';') {
        let mut line = 0usize;
        let mut x = 0.0f64;
        let mut spans: Vec<(usize, f64, f64, &str)> = Vec::new();
        for seg in trimmed.split(['；', ';']) {
            let seg_w: f64 = seg.chars().map(|c| approx_char_width(c, fs)).sum();
            let sep_w = fs * 1.02;
            if x > 0.0 && x + seg_w > avail_w {
                line += 1;
                x = 0.0;
            }
            let p = seg.trim();
            if !p.is_empty() {
                spans.push((line, x, x + seg_w, p));
            }
            x += seg_w + sep_w;
            if x > avail_w {
                line += 1;
                x = 0.0;
            }
        }
        if !spans.is_empty() {
            let chosen = spans
                .iter()
                .filter(|(l, _, _, _)| *l == target_line)
                .min_by(|(_, s1, e1, _), (_, s2, e2, _)| {
                    let d1 = if target_x < *s1 {
                        *s1 - target_x
                    } else if target_x > *e1 {
                        target_x - *e1
                    } else {
                        0.0
                    };
                    let d2 = if target_x < *s2 {
                        *s2 - target_x
                    } else if target_x > *e2 {
                        target_x - *e2
                    } else {
                        0.0
                    };
                    d1.partial_cmp(&d2).unwrap_or(std::cmp::Ordering::Equal)
                })
                .or_else(|| {
                    spans.iter().min_by_key(|(l, _, _, _)| l.abs_diff(target_line))
                })
                .map(|(_, _, _, p)| *p)
                .unwrap_or(spans[0].3);
            return clean_piece(chosen);
        }
    }

    // 2. Multi-word English/mixed sentence: simulate word-wrap to hit exact (line, x) word
    if trimmed.contains(' ') {
        let mut line = 0usize;
        let mut x = 0.0f64;
        let mut word_spans: Vec<(usize, f64, f64, &str)> = Vec::new();
        let space_w = approx_char_width(' ', fs);
        for para in trimmed.split('\n') {
            for word in para.split_whitespace() {
                let ww: f64 = word.chars().map(|c| approx_char_width(c, fs)).sum();
                if x > 0.0 && x + ww > avail_w {
                    line += 1;
                    x = 0.0;
                }
                word_spans.push((line, x, x + ww, word));
                x += ww + space_w;
            }
            line += 1;
            x = 0.0;
        }
        if !word_spans.is_empty() {
            let chosen = word_spans
                .iter()
                .filter(|(l, _, _, _)| *l == target_line)
                .min_by(|(_, s1, e1, _), (_, s2, e2, _)| {
                    let d1 = if target_x < *s1 {
                        *s1 - target_x
                    } else if target_x > *e1 {
                        target_x - *e1
                    } else {
                        0.0
                    };
                    let d2 = if target_x < *s2 {
                        *s2 - target_x
                    } else if target_x > *e2 {
                        target_x - *e2
                    } else {
                        0.0
                    };
                    d1.partial_cmp(&d2).unwrap_or(std::cmp::Ordering::Equal)
                })
                .or_else(|| {
                    word_spans
                        .iter()
                        .min_by_key(|(l, _, _, _)| l.abs_diff(target_line))
                })
                .map(|(_, _, _, w)| *w)
                .unwrap_or(word_spans[0].3);
            return clean_piece(chosen);
        }
    }

    // 3. Short CJK phrase / single word
    let first_line = trimmed
        .split(['\n', '，', ','])
        .map(str::trim)
        .find(|s| !s.is_empty())
        .unwrap_or(trimmed);
    clean_piece(first_line)
}

fn nav_flags(g: &MiniInner) -> (bool, bool, bool) {
    let len = g.history.len();
    let idx = g.history_idx.unwrap_or(0);
    (len > 1, len > 1 && idx > 0, len > 1 && idx + 1 < len)
}

fn ready_rank(c: &CardEntry) -> u8 {
    if c.collapsed {
        return 3;
    }
    match &c.result {
        Some(r) if r.error.is_none() && r.is_finished => 0,
        Some(r) if r.error.is_some() && r.translated_text.is_empty() => 2,
        _ => 1,
    }
}

fn is_card_hidden(c: &CardEntry, hide_failed: bool, total_cards: usize) -> bool {
    if !hide_failed || total_cards <= 1 {
        return false;
    }
    matches!(&c.result, Some(r) if r.error.is_some() && r.translated_text.trim().is_empty() && r.parts.is_empty())
}

fn do_translate(
    win: &MiniWindow,
    ctx: &Arc<AppContext>,
    inner: &Arc<Mutex<MiniInner>>,
    raw_text: String,
    bypass_cache: bool,
    push_history: bool,
) {
    let trimmed = raw_text.trim().to_string();
    if trimmed.is_empty() {
        return;
    }
    let (from_lang, to_lang) = inner
        .lock()
        .map(|g| (g.from_lang.clone(), g.to_lang.clone()))
        .unwrap_or_else(|_| ("auto".into(), "auto".into()));

    match controller::start_translate(ctx, trimmed.clone(), from_lang, to_lang, bypass_cache) {
        Ok(meta) => {
            let (has_h, can_b, can_f, buffered) = {
                let Ok(mut g) = inner.lock() else { return };
                if push_history {
                    let same_as_cur = g
                        .history_idx
                        .and_then(|i| g.history.get(i))
                        .map(|s| s == &meta.query_text)
                        .unwrap_or(false);
                    if !same_as_cur {
                        if let Some(i) = g.history_idx {
                            g.history.truncate(i + 1);
                        }
                        g.history.push(meta.query_text.clone());
                        if g.history.len() > 30 {
                            g.history.remove(0);
                        }
                        g.history_idx = Some(g.history.len() - 1);
                    }
                }
                g.current_qid = meta.query_id;
                g.query_text = meta.query_text.clone();
                g.detected_lang = meta.detected_lang.clone();
                g.target_lang = meta.target_lang.clone();
                g.cards = meta
                    .services
                    .iter()
                    .enumerate()
                    .map(|(i, s)| CardEntry {
                        orig_idx: i,
                        service_id: s.service_id.clone(),
                        service_name: s.service_name.clone(),
                        icon_ref: s.icon.clone(),
                        collapsed: !s.auto_translate,
                        copy_flashed: false,
                        result: None,
                    })
                    .collect();
                let buffered = g.pending.remove(&meta.query_id).unwrap_or_default();
                let (h, b, f) = nav_flags(&g);
                (h, b, f, buffered)
            };

            win.set_lang_badge(format!("{} → {}", meta.detected_label, meta.target_label).into());
            win.set_has_history(has_h);
            win.set_can_go_back(can_b);
            win.set_can_go_forward(can_f);
            win.set_global_error("".into());
            win.set_no_services(meta.services.is_empty());

            if !buffered.is_empty() {
                if let Ok(mut g) = inner.lock() {
                    for res in buffered {
                        if let Some(c) = g.cards.iter_mut().find(|c| c.service_id == res.service_id)
                        {
                            c.collapsed = false;
                            c.result = Some(res);
                        }
                    }
                }
            }
            sync_cards_to_ui(win, ctx, inner);

            let word = meta.query_text;
            let weak = win.as_weak();
            hoverdict_core::runtime::spawn(async move {
                let saved = controller::is_vocab_saved(word).await;
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(w) = weak.upgrade() {
                        w.set_starred(saved);
                    }
                });
            });
        }
        Err(e) => {
            if e != "empty" {
                win.set_global_error(e.into());
            }
        }
    }
}

fn trigger_single_card(
    weak: &slint::Weak<MiniWindow>,
    ctx: &Arc<AppContext>,
    inner: &Arc<Mutex<MiniInner>>,
    service_id: &str,
    bypass_cache: bool,
) {
    let params = inner.lock().ok().and_then(|mut g| {
        let card = g.cards.iter_mut().find(|c| c.service_id == service_id)?;
        card.collapsed = false;
        card.result = None;
        Some((
            g.current_qid,
            g.query_text.clone(),
            g.from_lang.clone(),
            g.to_lang.clone(),
        ))
    });
    if let Some((qid, text, from_lang, to_lang)) = params {
        let _ = controller::translate_single_service(
            ctx,
            qid,
            service_id.to_string(),
            text,
            from_lang,
            to_lang,
            bypass_cache,
        );
        if let Some(w) = weak.upgrade() {
            sync_cards_to_ui(&w, ctx, inner);
        }
    }
}

fn copy_card(
    weak: &slint::Weak<MiniWindow>,
    ctx: &Arc<AppContext>,
    inner: &Arc<Mutex<MiniInner>>,
    service_id: &str,
) {
    let text = inner.lock().ok().and_then(|mut g| {
        let card = g.cards.iter_mut().find(|c| c.service_id == service_id)?;
        let txt = card.result.as_ref().map(extract_result_text)?;
        if txt.is_empty() {
            return None;
        }
        card.copy_flashed = true;
        Some(txt)
    });
    if let Some(txt) = text {
        controller::copy_text(txt);
        if let Some(w) = weak.upgrade() {
            sync_cards_to_ui(&w, ctx, inner);
        }
        let inner_c = Arc::clone(inner);
        let ctx_c = Arc::clone(ctx);
        let weak_c = weak.clone();
        let sid = service_id.to_string();
        hoverdict_core::runtime::spawn(async move {
            tokio::time::sleep(Duration::from_millis(1000)).await;
            let _ = slint::invoke_from_event_loop(move || {
                if let Ok(mut g) = inner_c.lock() {
                    if let Some(c) = g.cards.iter_mut().find(|c| c.service_id == sid) {
                        c.copy_flashed = false;
                    }
                }
                if let Some(w) = weak_c.upgrade() {
                    sync_cards_to_ui(&w, &ctx_c, &inner_c);
                }
            });
        });
    }
}

fn sync_cards_to_ui(win: &MiniWindow, ctx: &Arc<AppContext>, inner: &Arc<Mutex<MiniInner>>) {
    let hide_failed = ctx.state.config_snapshot().hide_failed_services;
    let items: Vec<ServiceCardItem> = {
        let Ok(g) = inner.lock() else { return };
        let total = g.cards.len();
        let hidden_count = g
            .cards
            .iter()
            .filter(|c| is_card_hidden(c, hide_failed, total))
            .count();
        let allow_hide = hidden_count < total;

        g.cards
            .iter()
            .map(|c| {
                let hidden = allow_hide && is_card_hidden(c, hide_failed, total);
                let (meta, translated_text, error_text, has_error, phonetics, parts, exchanges, examples) =
                    if c.collapsed {
                        (
                            String::new(),
                            String::new(),
                            String::new(),
                            false,
                            Vec::new(),
                            Vec::new(),
                            Vec::new(),
                            Vec::new(),
                        )
                    } else if let Some(r) = &c.result {
                        let meta = if r.is_streaming {
                            "流式输出…".to_string()
                        } else if !r.is_finished {
                            "翻译中…".to_string()
                        } else if r.timing_ms == 0 {
                            "缓存".to_string()
                        } else {
                            format!("{} ms", r.timing_ms)
                        };
                        let err_msg = match &r.error {
                            Some(e) if !r.translated_text.trim().is_empty() => {
                                format!("流式传输中断：{e}")
                            }
                            Some(e) => e.clone(),
                            None => String::new(),
                        };
                        let phs = r
                            .phonetics
                            .iter()
                            .map(|p| PhoneticItem {
                                accent: p.accent.clone().into(),
                                text: p.text.clone().into(),
                                audio_url: p.audio_url.clone().into(),
                            })
                            .collect();
                        let pts = r
                            .parts
                            .iter()
                            .map(|p| PartItem {
                                pos: p.pos.clone().into(),
                                means: p.means.join("；").into(),
                            })
                            .collect();
                        let exs = r
                            .exchanges
                            .iter()
                            .map(|e| ExchangeItem {
                                name: e.name.clone().into(),
                                value: e.value.clone().into(),
                            })
                            .collect();
                        let exms = r
                            .examples
                            .iter()
                            .take(3)
                            .map(|e| ExampleItem {
                                source: e.source.clone().into(),
                                target: e.target.clone().into(),
                            })
                            .collect();
                        (
                            meta,
                            r.translated_text.clone(),
                            err_msg,
                            r.error.is_some(),
                            phs,
                            pts,
                            exs,
                            exms,
                        )
                    } else {
                        (
                            "翻译中…".to_string(),
                            String::new(),
                            String::new(),
                            false,
                            Vec::new(),
                            Vec::new(),
                            Vec::new(),
                            Vec::new(),
                        )
                    };

                ServiceCardItem {
                    service_id: c.service_id.clone().into(),
                    service_name: c.service_name.clone().into(),
                    icon: load_service_icon(&c.icon_ref),
                    meta: meta.into(),
                    translated_text: translated_text.into(),
                    error_text: error_text.into(),
                    has_error,
                    collapsed: c.collapsed,
                    hidden,
                    copy_flashed: c.copy_flashed,
                    phonetics: ModelRc::from(Rc::new(VecModel::from(phonetics))),
                    parts: ModelRc::from(Rc::new(VecModel::from(parts))),
                    exchanges: ModelRc::from(Rc::new(VecModel::from(exchanges))),
                    examples: ModelRc::from(Rc::new(VecModel::from(examples))),
                }
            })
            .collect()
    };

    win.set_cards(ModelRc::from(Rc::new(VecModel::from(items))));
}
