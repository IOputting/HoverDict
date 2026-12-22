//! Controller for the main translator window (`MiniWindow`).

use std::collections::HashMap;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use hoverdict_core::controller;
use hoverdict_core::core::text::{is_cjk_ideograph as is_cjk, is_cjk_split_particle};
use hoverdict_core::services::TranslationResult;
use hoverdict_core::ui_host::{AppContext, WindowId};
use slint::{ComponentHandle, Model, ModelRc, VecModel};

use crate::icons::load_service_icon;
use crate::{
    ExampleItem, ExchangeItem, ExchangeRow, LookupToken, MiniWindow, PartItem, PhoneticItem,
    PhoneticRow, ServiceCardItem, TokenRow,
};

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
        win.set_cards(ModelRc::from(Rc::new(VecModel::<ServiceCardItem>::default())));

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
                        g.history_idx = Some(g.history.len());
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
            let edit_gen = Arc::new(std::sync::atomic::AtomicU64::new(0));
            win.on_query_edited(move |t| {
                let word = t.trim().to_string();
                let gen = edit_gen.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
                let edit_gen_c = Arc::clone(&edit_gen);
                let weak_c = weak.clone();
                hoverdict_core::runtime::spawn(async move {
                    tokio::time::sleep(Duration::from_millis(120)).await;
                    if edit_gen_c.load(std::sync::atomic::Ordering::SeqCst) != gen {
                        return;
                    }
                    let saved = if word.is_empty() {
                        false
                    } else {
                        controller::is_vocab_saved(word).await
                    };
                    if edit_gen_c.load(std::sync::atomic::Ordering::SeqCst) != gen {
                        return;
                    }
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
                                    .map(|p| {
                                        if p.accent.is_empty() {
                                            p.text.clone()
                                        } else {
                                            format!("{} {}", p.accent, p.text)
                                        }
                                    })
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
                    w.set_selected_token("".into());
                    w.set_manual_pane_height(false);
                    w.set_input_pane_height(112.0);
                    w.set_cards(ModelRc::from(Rc::new(VecModel::<ServiceCardItem>::default())));
                }
            });
        }
        {
            let weak = win.as_weak();
            win.on_type_to_focus(move |ch| {
                let s = ch.as_str();
                if s.is_empty()
                    || !s
                        .chars()
                        .all(|c| !c.is_control() && !(0xE000..=0xF8FF).contains(&(c as u32)))
                {
                    return;
                }
                if let Some(w) = weak.upgrade() {
                    let mut cur = w.get_query_text().to_string();
                    cur.push_str(s);
                    w.set_query_text(cur.into());
                    w.invoke_focus_input();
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
            win.on_reverse_lookup(move |raw| {
                let candidate = raw.trim().to_string();
                if candidate.is_empty() || candidate.chars().count() > 48 {
                    return;
                }
                if let Some(w) = weak.upgrade() {
                    w.set_selected_token("".into());
                    if !w.get_query_text().trim().eq_ignore_ascii_case(&candidate) {
                        w.set_query_text(candidate.clone().into());
                        do_translate(&w, &ctx_c, &inner_c, candidate, false, true);
                    }
                }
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
        let cfg = ctx.state.config_snapshot();
        let target_sid = res.service_id.clone();
        let (should_record_history, should_auto_copy, needs_full_sync) = {
            let Ok(mut g) = self.inner.lock() else { return };
            if res.query_id > g.current_qid {
                g.pending.entry(res.query_id).or_default().push(res);
                return;
            }
            if res.query_id != g.current_qid {
                return;
            }
            let prev_order: Vec<String> = if cfg.prioritize_ready_results {
                g.cards.iter().map(|c| c.service_id.clone()).collect()
            } else {
                Vec::new()
            };
            let prev_hidden_cnt = if cfg.hide_failed_services {
                let total = g.cards.len();
                g.cards
                    .iter()
                    .filter(|c| is_card_hidden(c, true, total))
                    .count()
            } else {
                0
            };

            let (hist, auto_copy) = apply_result_to_inner(&mut g, res, cfg.auto_copy_translation);

            let mut full_sync = false;
            if cfg.prioritize_ready_results {
                g.cards.sort_by_key(|c| (ready_rank(c), c.orig_idx));
                if g.cards
                    .iter()
                    .map(|c| c.service_id.as_str())
                    .ne(prev_order.iter().map(String::as_str))
                {
                    full_sync = true;
                }
            }
            if cfg.hide_failed_services {
                let total = g.cards.len();
                let new_hidden_cnt = g
                    .cards
                    .iter()
                    .filter(|c| is_card_hidden(c, true, total))
                    .count();
                if new_hidden_cnt != prev_hidden_cnt {
                    full_sync = true;
                }
            }
            (hist, auto_copy, full_sync)
        };

        if needs_full_sync {
            sync_cards_to_ui(win, ctx, &self.inner);
        } else {
            sync_single_card_to_ui(win, ctx, &self.inner, &target_sid);
        }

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

    pub fn on_resized(&self, win: &MiniWindow, ctx: &Arc<AppContext>) {
        let has_cards = self
            .inner
            .lock()
            .map(|g| !g.cards.is_empty())
            .unwrap_or(false);
        if has_cards {
            sync_cards_to_ui(win, ctx, &self.inner);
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

fn token_units(s: &str) -> f64 {
    s.chars()
        .map(|c| {
            if c == ' ' {
                0.32
            } else if matches!(c, 'W' | 'M' | 'w' | 'm' | '•' | '—') {
                0.86
            } else if c.is_ascii_uppercase() {
                0.72
            } else if c.is_ascii() {
                0.58
            } else {
                1.06
            }
        })
        .sum::<f64>()
}

fn clean_lookup_query(raw: &str) -> String {
    raw.trim()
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
                    | ';'
                    | '；'
                    | '!'
                    | '！'
                    | '?'
                    | '？'
                    | ':'
                    | '：'
                    | '、'
                    | '—'
                    | '《'
                    | '》'
                    | '「'
                    | '」'
            )
        })
        .trim()
        .to_string()
}

/// Segment a CJK run into natural 2-4 char selectable terms instead of one giant sentence.
fn segment_cjk_run(run: &str, out: &mut Vec<(String, String)>) {
    let chars: Vec<char> = run.chars().collect();
    if chars.len() <= 4 {
        let s: String = chars.into_iter().collect();
        out.push((s.clone(), s));
        return;
    }
    // Split on grammatical particles when the run is long
    let mut cur = String::new();
    for ch in chars {
        if is_cjk_split_particle(ch) && cur.chars().count() >= 2 {
            push_cjk_chunk(&cur, out);
            cur.clear();
            let p = ch.to_string();
            out.push((p, String::new())); // particle stays visible as non-lookup glue
        } else {
            cur.push(ch);
        }
    }
    if !cur.is_empty() {
        push_cjk_chunk(&cur, out);
    }
}

fn push_cjk_chunk(chunk: &str, out: &mut Vec<(String, String)>) {
    let chars: Vec<char> = chunk.chars().collect();
    if chars.len() <= 4 {
        let s: String = chars.into_iter().collect();
        let q = if s.chars().count() >= 1 {
            s.clone()
        } else {
            String::new()
        };
        out.push((s, q));
        return;
    }
    // Chunk remaining long CJK runs into clean 2-3 char selectable words
    let mut i = 0;
    while i < chars.len() {
        let rem = chars.len() - i;
        let step = if rem <= 4 { rem } else if rem == 5 { 2 } else { 3 };
        let s: String = chars[i..i + step].iter().collect();
        out.push((s.clone(), s));
        i += step;
    }
}

/// Tokenize a sentence (English, Chinese, or mixed) into `(display, query)` pairs.
fn tokenize_sentence_pairs(text: &str) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    let mut buf = String::new();
    let mut mode: u8 = 0; // 0=none, 1=latin/digit, 2=cjk

    let flush = |buf: &mut String, mode: &mut u8, out: &mut Vec<(String, String)>| {
        if buf.is_empty() {
            return;
        }
        match *mode {
            1 => {
                let q = clean_lookup_query(buf);
                out.push((buf.clone(), q));
            }
            2 => segment_cjk_run(buf, out),
            _ => {}
        }
        buf.clear();
        *mode = 0;
    };

    for ch in text.chars() {
        if ch == '\n' {
            flush(&mut buf, &mut mode, &mut out);
            out.push(("\n".into(), String::new()));
        } else if ch.is_whitespace() {
            flush(&mut buf, &mut mode, &mut out);
            // Preserve a single natural space between words (never between CJK tokens)
            if !out
                .last()
                .map(|(d, _)| d == " " || d == "\n")
                .unwrap_or(true)
            {
                out.push((" ".into(), String::new()));
            }
        } else if is_cjk(ch) {
            if mode != 2 {
                flush(&mut buf, &mut mode, &mut out);
                mode = 2;
            }
            buf.push(ch);
        } else if ch.is_alphanumeric() || ch == '\'' || ch == '-' {
            if mode != 1 {
                flush(&mut buf, &mut mode, &mut out);
                mode = 1;
            }
            buf.push(ch);
        } else {
            flush(&mut buf, &mut mode, &mut out);
            out.push((ch.to_string(), String::new()));
        }
    }
    flush(&mut buf, &mut mode, &mut out);
    while out.last().map(|(d, _)| d == " ").unwrap_or(false) {
        out.pop();
    }
    out
}

fn pack_pairs_into_rows(pairs: Vec<(String, String)>, max_units: f64) -> ModelRc<TokenRow> {
    let mut rows: Vec<TokenRow> = Vec::new();
    let mut cur: Vec<LookupToken> = Vec::new();
    let mut cur_u = 0.0f64;

    for (disp, q) in pairs {
        if disp == "\n" {
            if !cur.is_empty() {
                rows.push(TokenRow {
                    tokens: ModelRc::from(Rc::new(VecModel::from(std::mem::take(&mut cur)))),
                });
                cur_u = 0.0;
            }
            continue;
        }
        if disp == " " && cur.is_empty() {
            continue;
        }
        let u = token_units(&disp);
        if !cur.is_empty() && cur_u + u > max_units {
            rows.push(TokenRow {
                tokens: ModelRc::from(Rc::new(VecModel::from(std::mem::take(&mut cur)))),
            });
            cur_u = 0.0;
            if disp == " " {
                continue;
            }
        }
        cur.push(LookupToken {
            display: disp.into(),
            query: q.into(),
        });
        cur_u += u;
    }
    if !cur.is_empty() {
        rows.push(TokenRow {
            tokens: ModelRc::from(Rc::new(VecModel::from(cur))),
        });
    }
    ModelRc::from(Rc::new(VecModel::from(rows)))
}

fn tokenize_glosses_to_rows(means: &[String], max_units: f64) -> ModelRc<TokenRow> {
    let mut pairs: Vec<(String, String)> = Vec::new();
    for (idx, m) in means.iter().enumerate() {
        let t = m.trim();
        if t.is_empty() {
            continue;
        }
        if idx > 0 && !pairs.is_empty() {
            pairs.push(("；".into(), String::new()));
        }
        let q = clean_lookup_query(t);
        if q.chars().count() > 10 && !q.contains(' ') {
            pairs.extend(tokenize_sentence_pairs(t));
        } else {
            pairs.push((t.to_string(), q));
        }
    }
    pack_pairs_into_rows(pairs, max_units)
}

fn tokenize_text_to_rows(text: &str, prefix: &str, max_units: f64) -> ModelRc<TokenRow> {
    let mut pairs = Vec::new();
    if !prefix.is_empty() {
        pairs.push((format!("{prefix} "), String::new()));
    }
    pairs.extend(tokenize_sentence_pairs(text));
    pack_pairs_into_rows(pairs, max_units)
}

fn nav_flags(g: &MiniInner) -> (bool, bool, bool) {
    let len = g.history.len();
    let idx = g.history_idx.unwrap_or(0);
    let has_h = len > 1 || (len == 1 && idx >= 1);
    (has_h, len > 0 && idx > 0, len > 1 && idx + 1 < len)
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
                g.pending.retain(|&qid, _| qid >= meta.query_id);
                let (h, b, f) = nav_flags(&g);
                (h, b, f, buffered)
            };

            win.set_lang_badge(format!("{} → {}", meta.detected_label, meta.target_label).into());
            win.set_selected_token("".into());
            win.set_has_history(has_h);
            win.set_can_go_back(can_b);
            win.set_can_go_forward(can_f);
            win.set_global_error("".into());
            win.set_no_services(meta.services.is_empty());

            let mut should_record_history: Option<(String, String, String)> = None;
            let mut should_auto_copy: Option<String> = None;
            if !buffered.is_empty() {
                let cfg = ctx.state.config_snapshot();
                if let Ok(mut g) = inner.lock() {
                    for res in buffered {
                        let (hist, ac) =
                            apply_result_to_inner(&mut g, res, cfg.auto_copy_translation);
                        if should_record_history.is_none() {
                            should_record_history = hist;
                        }
                        if should_auto_copy.is_none() {
                            should_auto_copy = ac;
                        }
                    }
                    if cfg.prioritize_ready_results {
                        g.cards.sort_by_key(|c| (ready_rank(c), c.orig_idx));
                    }
                }
            }
            sync_cards_to_ui(win, ctx, inner);
            if let Some((text, summary, lang)) = should_record_history {
                let ctx_c = Arc::clone(ctx);
                hoverdict_core::runtime::spawn(async move {
                    controller::record_query_history(&ctx_c, text, summary, lang).await;
                });
            }
            if let Some(sid) = should_auto_copy {
                let weak_c = win.as_weak();
                copy_card(&weak_c, ctx, inner, &sid);
            }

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
            sync_single_card_to_ui(&w, ctx, inner, service_id);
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
            sync_single_card_to_ui(&w, ctx, inner, service_id);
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
                    sync_single_card_to_ui(&w, &ctx_c, &inner_c, &sid);
                }
            });
        });
    }
}

fn apply_result_to_inner(
    g: &mut MiniInner,
    res: TranslationResult,
    auto_copy_translation: bool,
) -> (Option<(String, String, String)>, Option<String>) {
    let mut should_record_history = None;
    let mut should_auto_copy = None;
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
        if auto_copy_translation && g.auto_copied_qid != qid {
            g.auto_copied_qid = qid;
            should_auto_copy = Some(sid_for_copy);
        }
    }
    (should_record_history, should_auto_copy)
}

fn card_layout_metrics(win: &MiniWindow, font_size: u32) -> (f64, f64, f64, f64, f64) {
    let win_logical_w = {
        let sz = win.window().size();
        let sf = (win.window().scale_factor() as f64).max(0.5);
        (sz.width as f64 / sf).max(280.0)
    };
    let card_w = if win_logical_w >= 720.0 {
        (win_logical_w * 0.54 - 78.0).max(180.0)
    } else {
        (win_logical_w - 78.0).max(180.0)
    };
    let font_px = (font_size as f64).clamp(12.0, 20.0);
    let max_units = (card_w / font_px).clamp(11.0, 48.0);
    let part_units = (max_units - 4.2).max(9.0);
    let ex_units = (card_w / (font_px - 2.0).max(10.0)).clamp(13.0, 56.0);
    (card_w, font_px, max_units, part_units, ex_units)
}

fn pack_phonetics_into_rows(
    items: Vec<PhoneticItem>,
    card_w: f64,
    xxs_px: f64,
) -> ModelRc<PhoneticRow> {
    if items.is_empty() {
        return ModelRc::default();
    }
    let mut rows: Vec<PhoneticRow> = Vec::new();
    let mut cur: Vec<PhoneticItem> = Vec::new();
    let mut cur_w = 0.0f64;
    for ph in items {
        let text_w =
            (token_units(ph.accent.as_str()) + token_units(ph.text.as_str()) + 1.0) * xxs_px;
        let pill_w = text_w + 18.0;
        if !cur.is_empty() && cur_w + 6.0 + pill_w > card_w {
            rows.push(PhoneticRow {
                items: ModelRc::from(Rc::new(VecModel::from(std::mem::take(&mut cur)))),
            });
            cur_w = 0.0;
        }
        cur_w += if cur.is_empty() { pill_w } else { 6.0 + pill_w };
        cur.push(ph);
    }
    if !cur.is_empty() {
        rows.push(PhoneticRow {
            items: ModelRc::from(Rc::new(VecModel::from(cur))),
        });
    }
    ModelRc::from(Rc::new(VecModel::from(rows)))
}

fn pack_exchanges_into_rows(
    items: Vec<ExchangeItem>,
    card_w: f64,
    xxs_px: f64,
) -> ModelRc<ExchangeRow> {
    if items.is_empty() {
        return ModelRc::default();
    }
    let mut rows: Vec<ExchangeRow> = Vec::new();
    let mut cur: Vec<ExchangeItem> = Vec::new();
    let mut cur_w = 0.0f64;
    for ex in items {
        let text_w =
            (token_units(ex.name.as_str()) + token_units(ex.value.as_str()) + 1.2) * xxs_px;
        let chip_w = text_w + 16.0;
        if !cur.is_empty() && cur_w + 6.0 + chip_w > card_w {
            rows.push(ExchangeRow {
                items: ModelRc::from(Rc::new(VecModel::from(std::mem::take(&mut cur)))),
            });
            cur_w = 0.0;
        }
        cur_w += if cur.is_empty() { chip_w } else { 6.0 + chip_w };
        cur.push(ex);
    }
    if !cur.is_empty() {
        rows.push(ExchangeRow {
            items: ModelRc::from(Rc::new(VecModel::from(cur))),
        });
    }
    ModelRc::from(Rc::new(VecModel::from(rows)))
}

fn build_card_item(
    c: &CardEntry,
    hidden: bool,
    card_w: f64,
    font_px: f64,
    max_units: f64,
    part_units: f64,
    ex_units: f64,
) -> ServiceCardItem {
    let xxs_px = (font_px - 3.0).max(11.0);
    let (
        meta,
        text_rows,
        error_text,
        has_error,
        phonetic_rows,
        parts,
        exchange_rows,
        examples,
    ) = if c.collapsed {
        (
            String::new(),
            ModelRc::default(),
            String::new(),
            false,
            ModelRc::default(),
            Vec::new(),
            ModelRc::default(),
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
        let phs: Vec<PhoneticItem> = r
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
                token_rows: tokenize_glosses_to_rows(&p.means, part_units),
            })
            .collect();
        let exs: Vec<ExchangeItem> = r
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
                source_rows: tokenize_text_to_rows(&e.source, "•", ex_units),
                target_rows: if e.target.trim().is_empty() {
                    ModelRc::default()
                } else {
                    tokenize_text_to_rows(&e.target, "", ex_units)
                },
            })
            .collect();
        let t_rows = if r.parts.is_empty() && !r.translated_text.trim().is_empty() {
            if r.is_streaming {
                let stream_pairs: Vec<(String, String)> = r
                    .translated_text
                    .lines()
                    .flat_map(|l| [(l.to_string(), String::new()), ("\n".into(), String::new())])
                    .collect();
                pack_pairs_into_rows(stream_pairs, max_units)
            } else {
                tokenize_text_to_rows(&r.translated_text, "", max_units)
            }
        } else {
            ModelRc::default()
        };
        (
            meta,
            t_rows,
            err_msg,
            r.error.is_some(),
            pack_phonetics_into_rows(phs, card_w, xxs_px),
            pts,
            pack_exchanges_into_rows(exs, card_w, xxs_px),
            exms,
        )
    } else {
        (
            "翻译中…".to_string(),
            ModelRc::default(),
            String::new(),
            false,
            ModelRc::default(),
            Vec::new(),
            ModelRc::default(),
            Vec::new(),
        )
    };

    ServiceCardItem {
        service_id: c.service_id.clone().into(),
        service_name: c.service_name.clone().into(),
        icon: load_service_icon(&c.icon_ref),
        meta: meta.into(),
        text_rows,
        error_text: error_text.into(),
        has_error,
        collapsed: c.collapsed,
        hidden,
        copy_flashed: c.copy_flashed,
        phonetic_rows,
        parts: ModelRc::from(Rc::new(VecModel::from(parts))),
        exchange_rows,
        examples: ModelRc::from(Rc::new(VecModel::from(examples))),
    }
}

fn sync_single_card_to_ui(
    win: &MiniWindow,
    ctx: &Arc<AppContext>,
    inner: &Arc<Mutex<MiniInner>>,
    service_id: &str,
) {
    let cards_model = win.get_cards();
    let Some(vec_model) = cards_model.as_any().downcast_ref::<VecModel<ServiceCardItem>>() else {
        sync_cards_to_ui(win, ctx, inner);
        return;
    };
    let cfg = ctx.state.config_snapshot();
    let (card_w, font_px, max_units, part_units, ex_units) =
        card_layout_metrics(win, cfg.font_size);

    let updated: Option<(usize, ServiceCardItem)> = {
        let Ok(g) = inner.lock() else { return };
        if vec_model.row_count() != g.cards.len() {
            drop(g);
            sync_cards_to_ui(win, ctx, inner);
            return;
        }
        let total = g.cards.len();
        let hidden_count = g
            .cards
            .iter()
            .filter(|c| is_card_hidden(c, cfg.hide_failed_services, total))
            .count();
        let allow_hide = hidden_count < total;
        g.cards.iter().enumerate().find_map(|(idx, c)| {
            if c.service_id == service_id {
                let hidden = allow_hide && is_card_hidden(c, cfg.hide_failed_services, total);
                Some((
                    idx,
                    build_card_item(c, hidden, card_w, font_px, max_units, part_units, ex_units),
                ))
            } else {
                None
            }
        })
    };
    if let Some((idx, item)) = updated {
        vec_model.set_row_data(idx, item);
    }
}

fn sync_cards_to_ui(win: &MiniWindow, ctx: &Arc<AppContext>, inner: &Arc<Mutex<MiniInner>>) {
    let cfg = ctx.state.config_snapshot();
    let hide_failed = cfg.hide_failed_services;
    let (card_w, font_px, max_units, part_units, ex_units) =
        card_layout_metrics(win, cfg.font_size);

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
                build_card_item(c, hidden, card_w, font_px, max_units, part_units, ex_units)
            })
            .collect()
    };

    let cards_model = win.get_cards();
    if let Some(vec_model) = cards_model.as_any().downcast_ref::<VecModel<ServiceCardItem>>() {
        vec_model.set_vec(items);
    } else {
        win.set_cards(ModelRc::from(Rc::new(VecModel::from(items))));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokenize_chinese_sentence_splits_into_short_terms() {
        let pairs = tokenize_sentence_pairs("wiki 用户通常可以创建指向尚不存在的页面的链接");
        let queries: Vec<&str> = pairs
            .iter()
            .filter(|(_, q)| !q.is_empty())
            .map(|(_, q)| q.as_str())
            .collect();
        assert!(queries.contains(&"wiki"));
        assert!(queries.len() >= 4, "expected multiple terms, got {queries:?}");
        assert!(
            queries.iter().all(|q| q.chars().count() <= 4),
            "no CJK token should be a whole sentence: {queries:?}"
        );
    }

    #[test]
    fn tokenize_english_sentence_splits_per_word() {
        let pairs = tokenize_sentence_pairs("Wiki users can create links.");
        let queries: Vec<&str> = pairs
            .iter()
            .filter(|(_, q)| !q.is_empty())
            .map(|(_, q)| q.as_str())
            .collect();
        assert_eq!(queries, vec!["Wiki", "users", "can", "create", "links"]);
    }
}
