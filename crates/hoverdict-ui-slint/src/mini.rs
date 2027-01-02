//! Controller for the main translator window (`MiniWindow`).

use std::collections::HashMap;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use hoverdict_core::controller;
use hoverdict_core::core::text::is_cjk_ideograph as is_cjk;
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
    attempt_id: u64,
    result: Option<TranslationResult>,
}

#[derive(Clone)]
struct FlowTokenMeta {
    idx: i32,
    query: String,
    is_pos: bool,
    is_word: bool,
    byte_start: usize,
    byte_end: usize,
    x_start: f64,
    x_end: f64,
}

#[derive(Clone, Default)]
pub(crate) struct FlowMeta {
    source_text: String,
    rows: Vec<std::ops::Range<usize>>,
    tokens_by_idx: Vec<FlowTokenMeta>,
}

#[derive(Default)]
pub(crate) struct SelectionState {
    pub(crate) active_flow_id: Option<i32>,
    pub(crate) active_range: Option<(i32, i32)>,
    pub(crate) active_text: String,
    pub(crate) dragging_flow_id: Option<i32>,
    pub(crate) drag_anchor_idx: Option<i32>,
    pub(crate) drag_current_idx: Option<i32>,
    pub(crate) drag_start_xy: (f64, f64),
    pub(crate) drag_moved: bool,
    pub(crate) down_in_active: bool,
}

impl SelectionState {
    pub(crate) fn clear_all(&mut self) {
        *self = Self::default();
    }

    pub(crate) fn clear_drag(&mut self) {
        self.dragging_flow_id = None;
        self.drag_anchor_idx = None;
        self.drag_current_idx = None;
        self.drag_moved = false;
        self.down_in_active = false;
    }
}

pub(crate) enum FlowUpOutcome {
    None,
    Clear,
    Select(i32, i32, i32),
    Lookup(String),
}

pub(crate) fn handle_flow_down(
    flows: &HashMap<i32, FlowMeta>,
    sel: &mut SelectionState,
    flow_id: i32,
    x: f64,
    y: f64,
    flow_h: f64,
) -> bool {
    let hit = flows
        .get(&flow_id)
        .and_then(|f| hit_test_flow(f, x, y, flow_h, true));
    match hit {
        Some(idx) => {
            let down_in_active = sel.active_flow_id == Some(flow_id)
                && sel
                    .active_range
                    .map(|(lo, hi)| (lo..=hi).contains(&idx))
                    .unwrap_or(false);
            sel.dragging_flow_id = Some(flow_id);
            sel.drag_anchor_idx = Some(idx);
            sel.drag_current_idx = Some(idx);
            sel.drag_start_xy = (x, y);
            sel.drag_moved = false;
            sel.down_in_active = down_in_active;
            false
        }
        None => {
            sel.clear_all();
            true
        }
    }
}

pub(crate) fn handle_flow_move(
    flows: &HashMap<i32, FlowMeta>,
    sel: &mut SelectionState,
    flow_id: i32,
    x: f64,
    y: f64,
    flow_h: f64,
) -> Option<(i32, i32, i32)> {
    if sel.dragging_flow_id != Some(flow_id) {
        return None;
    }
    let anchor = sel.drag_anchor_idx?;
    let dx = x - sel.drag_start_xy.0;
    let dy = y - sel.drag_start_xy.1;
    if !sel.drag_moved && (dx * dx + dy * dy) >= 16.0 {
        sel.drag_moved = true;
    }
    let cur_idx = flows
        .get(&flow_id)
        .and_then(|f| hit_test_flow(f, x, y, flow_h, false))?;
    if cur_idx != anchor {
        sel.drag_moved = true;
    }
    if !sel.drag_moved || sel.drag_current_idx == Some(cur_idx) {
        return None;
    }
    sel.drag_current_idx = Some(cur_idx);
    Some((flow_id, anchor.min(cur_idx), anchor.max(cur_idx)))
}

pub(crate) fn handle_flow_up(
    flows: &HashMap<i32, FlowMeta>,
    sel: &mut SelectionState,
    flow_id: i32,
    x: f64,
    y: f64,
    flow_h: f64,
) -> FlowUpOutcome {
    if sel.dragging_flow_id != Some(flow_id) {
        return FlowUpOutcome::None;
    }
    let anchor = sel.drag_anchor_idx.unwrap_or(0);
    let drag_moved = sel.drag_moved;
    let down_in_active = sel.down_in_active;
    let last_cur = sel.drag_current_idx.unwrap_or(anchor);
    sel.clear_drag();

    if drag_moved {
        let end_idx = flows
            .get(&flow_id)
            .and_then(|f| hit_test_flow(f, x, y, flow_h, false))
            .unwrap_or(last_cur);
        let (lo, hi) = (anchor.min(end_idx), anchor.max(end_idx));
        let text = flows
            .get(&flow_id)
            .map(|f| extract_flow_range_text(f, lo, hi))
            .unwrap_or_default();
        if !text.is_empty() && text.chars().count() <= 48 {
            sel.active_flow_id = Some(flow_id);
            sel.active_range = Some((lo, hi));
            sel.active_text = text;
            FlowUpOutcome::Select(flow_id, lo, hi)
        } else {
            sel.clear_all();
            FlowUpOutcome::Clear
        }
    } else if down_in_active {
        let query = sel.active_text.clone();
        sel.clear_all();
        if query.is_empty() || query.chars().count() > 48 {
            FlowUpOutcome::Clear
        } else {
            FlowUpOutcome::Lookup(query)
        }
    } else {
        let word_query = flows
            .get(&flow_id)
            .and_then(|f| f.tokens_by_idx.get(anchor as usize))
            .and_then(|tok| {
                if tok.is_word && !tok.query.is_empty() {
                    Some(tok.query.clone())
                } else {
                    None
                }
            });
        if let Some(q) = word_query {
            sel.active_flow_id = Some(flow_id);
            sel.active_range = Some((anchor, anchor));
            sel.active_text = q;
            FlowUpOutcome::Select(flow_id, anchor, anchor)
        } else {
            sel.clear_all();
            FlowUpOutcome::Clear
        }
    }
}

pub(crate) fn handle_flow_cancel(sel: &mut SelectionState) -> Option<(i32, i32, i32)> {
    sel.clear_drag();
    sel.active_flow_id
        .zip(sel.active_range)
        .map(|(fid, (lo, hi))| (fid, lo, hi))
}

struct MiniInner {
    current_qid: u64,
    manual_order: bool,
    pending_service: Option<String>,
    query_text: String,
    submitted_input: String,
    from_lang: String,
    to_lang: String,
    detected_lang: String,
    target_lang: String,
    cards: Vec<CardEntry>,
    flows: HashMap<i32, FlowMeta>,
    sel: SelectionState,
    pending: HashMap<u64, Vec<TranslationResult>>,
    history: Vec<String>,
    history_idx: Option<usize>,
    recorded_history_qid: u64,
    history_epoch: u64,
    auto_copied_qid: u64,
    pinned: bool,
    layout_dirty: bool,
    built_font_size: u32,
}

impl Default for MiniInner {
    fn default() -> Self {
        Self {
            current_qid: 0,
            manual_order: false,
            pending_service: None,
            query_text: String::new(),
            submitted_input: String::new(),
            from_lang: "auto".into(),
            to_lang: "auto".into(),
            detected_lang: "en".into(),
            target_lang: "zh-CN".into(),
            cards: Vec::new(),
            flows: HashMap::new(),
            sel: SelectionState::default(),
            pending: HashMap::new(),
            history: Vec::new(),
            history_idx: None,
            recorded_history_qid: 0,
            history_epoch: controller::history_epoch(),
            auto_copied_qid: 0,
            pinned: false,
            layout_dirty: false,
            built_font_size: 0,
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
            let epoch = controller::history_epoch();
            hoverdict_core::runtime::spawn(async move {
                let list = controller::get_query_history().await;
                let mut hist: Vec<String> = list
                    .into_iter()
                    .take(30)
                    .map(|h| h.text)
                    .collect();
                hist.reverse();
                let (has_h, can_b, can_f) = if let Ok(mut g) = inner_c.lock() {
                    if epoch != controller::history_epoch() { return }
                    if g.history.is_empty() && !hist.is_empty() {
                        g.history = hist;
                        g.history_idx = Some(g.history.len());
                    }
                    nav_flags(&g)
                } else {
                    (false, false, false)
                };
                let _ = slint::invoke_from_event_loop(move || {
                    if epoch != controller::history_epoch() { return }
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
            let weak = win.as_weak();
            win.on_clear_selection(move || {
                if let Ok(mut g) = inner_c.lock() {
                    g.sel.clear_all();
                }
                if let Some(w) = weak.upgrade() {
                    clear_selection_ui(&w);
                }
            });
        }
        {
            let inner_c = Arc::clone(&inner);
            let ctx_c = Arc::clone(&ctx);
            let weak = win.as_weak();
            win.on_flow_pointer_down(move |flow_id, x, y, flow_h| {
                controller::mark_internal_click(&ctx_c, "mini");
                let cleared = {
                    let Ok(mut g) = inner_c.lock() else { return };
                    let MiniInner { flows, sel, .. } = &mut *g;
                    handle_flow_down(flows, sel, flow_id, x as f64, y as f64, flow_h as f64)
                };
                if cleared {
                    if let Some(w) = weak.upgrade() {
                        clear_selection_ui(&w);
                    }
                }
            });
        }
        {
            let inner_c = Arc::clone(&inner);
            let weak = win.as_weak();
            win.on_flow_pointer_move(move |flow_id, x, y, flow_h| {
                let ui_update = {
                    let Ok(mut g) = inner_c.lock() else { return };
                    let MiniInner { flows, sel, .. } = &mut *g;
                    handle_flow_move(flows, sel, flow_id, x as f64, y as f64, flow_h as f64)
                };
                if let (Some((fid, lo, hi)), Some(w)) = (ui_update, weak.upgrade()) {
                    sync_selection_ui(&w, fid, lo, hi);
                }
            });
        }
        {
            let inner_c = Arc::clone(&inner);
            let ctx_c = Arc::clone(&ctx);
            let weak = win.as_weak();
            win.on_flow_pointer_up(move |flow_id, x, y, flow_h| {
                let outcome = {
                    let Ok(mut g) = inner_c.lock() else { return };
                    let MiniInner { flows, sel, .. } = &mut *g;
                    handle_flow_up(flows, sel, flow_id, x as f64, y as f64, flow_h as f64)
                };
                if let Some(w) = weak.upgrade() {
                    match outcome {
                        FlowUpOutcome::None => {}
                        FlowUpOutcome::Clear => clear_selection_ui(&w),
                        FlowUpOutcome::Select(fid, lo, hi) => {
                            sync_selection_ui(&w, fid, lo, hi);
                        }
                        FlowUpOutcome::Lookup(candidate) => {
                            clear_selection_ui(&w);
                            if !w.get_query_text().trim().eq_ignore_ascii_case(&candidate) {
                                w.set_query_text(candidate.clone().into());
                                do_translate(&w, &ctx_c, &inner_c, candidate, true);
                            }
                        }
                    }
                }
            });
        }
        {
            let inner_c = Arc::clone(&inner);
            let weak = win.as_weak();
            win.on_flow_pointer_cancel(move || {
                let restore = {
                    let Ok(mut g) = inner_c.lock() else { return };
                    handle_flow_cancel(&mut g.sel)
                };
                if let Some(w) = weak.upgrade() {
                    if let Some((fid, lo, hi)) = restore {
                        sync_selection_ui(&w, fid, lo, hi);
                    } else {
                        clear_selection_ui(&w);
                    }
                }
            });
        }
        {
            let inner_c = Arc::clone(&inner);
            let ctx_c = Arc::clone(&ctx);
            let weak = win.as_weak();
            win.on_translate_triggered(move || {
                if let Some(w) = weak.upgrade() {
                    let text = w.get_query_text().to_string();
                    do_translate(&w, &ctx_c, &inner_c, text, true);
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
                        controller::is_vocab_saved(word.clone()).await
                    };
                    if edit_gen_c.load(std::sync::atomic::Ordering::SeqCst) != gen {
                        return;
                    }
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(w) = weak_c.upgrade() {
                            if w.get_query_text().trim() == word {
                                w.set_starred(saved);
                            }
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
                        do_translate(&w, &ctx_c, &inner_c, t, false);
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
                        do_translate(&w, &ctx_c, &inner_c, t, false);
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
                        do_translate(&w, &ctx_c, &inner_c, t, false);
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
                    if g.history_epoch != controller::history_epoch() { return None }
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
                    do_translate(&w, &ctx_c, &inner_c, text, false);
                }
            });
        }
        {
            let inner_c = Arc::clone(&inner);
            let ctx_c = Arc::clone(&ctx);
            let weak = win.as_weak();
            win.on_nav_forward(move || {
                let next_text = inner_c.lock().ok().and_then(|mut g| {
                    if g.history_epoch != controller::history_epoch() { return None }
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
                    do_translate(&w, &ctx_c, &inner_c, text, false);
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
                let (qid, phonetic, meaning, lang) = inner_c
                    .lock()
                    .map(|g| {
                        let qid = g.current_qid;
                        if g.submitted_input != word {
                            return (qid, String::new(), String::new(), String::new());
                        }
                        let first_ok = g.cards.iter().find_map(|c| {
                            let r = c.result.as_ref()?;
                            if r.query_id == qid && r.attempt_id == c.attempt_id
                                && r.is_finished && !r.is_streaming && r.error.is_none() {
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
                        let lang = first_ok.map(|_| g.detected_lang.clone()).unwrap_or_default();
                        (qid, ph, mean, lang)
                    })
                    .unwrap_or_default();
                let ctx_run = Arc::clone(&ctx_c);
                let weak_c = weak.clone();
                let inner_result = Arc::clone(&inner_c);
                hoverdict_core::runtime::spawn(async move {
                    let saved =
                        controller::toggle_vocab(&ctx_run, word.clone(), phonetic, meaning, lang, None)
                            .await;
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(w) = weak_c.upgrade() {
                            if w.get_query_text().trim() == word &&
                                inner_result.lock().is_ok_and(|g| g.current_qid == qid) {
                                w.set_starred(saved);
                            }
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
                let text = weak
                    .upgrade()
                    .map(|w| w.get_query_text().trim().to_string())
                    .unwrap_or_default();
                if text.is_empty() {
                    return;
                }
                let weak_c = weak.clone();
                hoverdict_core::runtime::spawn(async move {
                    if !controller::copy_text_async(text).await {
                        let _ = slint::invoke_from_event_loop(move || {
                            if let Some(w) = weak_c.upgrade() {
                                w.set_global_error("复制失败：无法写入剪贴板，请重试".into());
                            }
                        });
                        return;
                    }
                    let weak_on = weak_c.clone();
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(w) = weak_on.upgrade() {
                            w.set_copy_source_flashed(true);
                        }
                    });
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
            let ctx_c = Arc::clone(&ctx);
            win.on_clear_all(move || {
                if let Ok(mut g) = inner_c.lock() {
                    g.current_qid = controller::cancel_mini_query(&ctx_c);
                    g.pending_service = None;
                    g.query_text.clear();
                    g.submitted_input.clear();
                    g.cards.clear();
                    g.flows.clear();
                    g.sel.clear_all();
                    g.pending.clear();
                }
                if let Some(w) = weak.upgrade() {
                    w.set_query_text("".into());
                    w.set_lang_badge("中英自动".into());
                    w.set_truncation_notice("".into());
                    w.set_global_error("".into());
                    w.set_no_services(false);
                    w.set_starred(false);
                    clear_selection_ui(&w);
                    w.set_input_pane_height(96.0);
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
                if let Ok(mut g) = inner_c.lock() {
                    g.sel.clear_all();
                }
                if let Some(w) = weak.upgrade() {
                    clear_selection_ui(&w);
                    if !w.get_query_text().trim().eq_ignore_ascii_case(&candidate) {
                        w.set_query_text(candidate.clone().into());
                        do_translate(&w, &ctx_c, &inner_c, candidate, true);
                    }
                }
            });
        }

        Self { inner }
    }

    /// Retain finished cards for reopening, revoke pending work and copy rights.
    /// Drops Slint card models and hit-test flow tables while hidden; rebuilt on show.
    pub fn cancel_on_hide(&self, win: &MiniWindow, ctx: &Arc<AppContext>) {
        let id = controller::cancel_mini_query(ctx);
        if let Ok(mut g) = self.inner.lock() {
            g.current_qid = id;
            g.auto_copied_qid = id;
            g.pending.clear();
            g.pending_service = None;
            g.flows.clear();
            g.sel.clear_all();
            g.layout_dirty = false;
            for card in &mut g.cards {
                card.copy_flashed = false;
                if !card.result.as_ref().is_some_and(|r| r.is_finished && !r.is_streaming) {
                    card.result = None;
                    card.attempt_id = 0;
                    card.collapsed = true;
                }
            }
        }
        clear_selection_ui(win);
        win.set_cards(ModelRc::from(Rc::new(VecModel::<ServiceCardItem>::default())));
    }

    /// Rebuild Slint card models on show when they were cleared on hide or marked dirty
    /// while hidden (e.g. font size or width changed). Returns `true` if a rebuild ran.
    pub fn sync_on_show(&self, win: &MiniWindow, ctx: &Arc<AppContext>) -> bool {
        let needs_rebuild = self
            .inner
            .lock()
            .map(|g| !g.cards.is_empty() && (win.get_cards().row_count() == 0 || g.layout_dirty))
            .unwrap_or(false);
        if needs_rebuild {
            sync_cards_to_ui(win, ctx, &self.inner);
            true
        } else {
            false
        }
    }

    pub fn mark_layout_dirty(&self) {
        if let Ok(mut g) = self.inner.lock() {
            if !g.cards.is_empty() {
                g.layout_dirty = true;
            }
        }
    }

    /// Rebuild cards only when `font_size` actually changed AND the window is visible;
    /// pure dark/light toggles are handled reactively by `Theme.*` with zero rebuild cost,
    /// and font changes while hidden/minimized are deferred until `sync_on_show`.
    pub fn on_font_size_changed(
        &self,
        win: &MiniWindow,
        ctx: &Arc<AppContext>,
        font_size: u32,
        visible: bool,
    ) {
        let should_rebuild_now = self
            .inner
            .lock()
            .map(|mut g| {
                if g.cards.is_empty() || g.built_font_size == font_size {
                    return false;
                }
                if visible {
                    g.sel.clear_all();
                    true
                } else {
                    g.layout_dirty = true;
                    false
                }
            })
            .unwrap_or(false);
        if should_rebuild_now {
            clear_selection_ui(win);
            sync_cards_to_ui(win, ctx, &self.inner);
        }
    }

    pub fn set_query(&self, win: &MiniWindow, ctx: &Arc<AppContext>, text: String) {
        win.set_query_text(text.clone().into());
        win.invoke_focus_root();
        do_translate(win, ctx, &self.inner, text, true);
    }

    pub fn on_translate_result(
        &self,
        win: &MiniWindow,
        ctx: &Arc<AppContext>,
        res: TranslationResult,
    ) {
        let cfg = ctx.state.config_snapshot();
        let target_sid = res.service_id.clone();
        let finished = res.is_finished && !res.is_streaming;
        let (should_record_history, should_auto_copy, needs_full_sync, should_reveal) = {
            let Ok(mut g) = self.inner.lock() else { return };
            if res.query_id > g.current_qid {
                g.pending.entry(res.query_id).or_default().push(res);
                return;
            }
            if res.query_id != g.current_qid {
                return;
            }
            let selection_active =
                g.sel.dragging_flow_id.is_some() || g.sel.active_flow_id.is_some();
            let prev_order: Vec<String> = if cfg.prioritize_ready_results && !selection_active && !g.manual_order {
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

            let (did_apply, hist, auto_copy) =
                apply_result_to_inner(&mut g, res, cfg.auto_copy_translation);
            if !did_apply {
                return;
            }

            let mut full_sync = false;
            if cfg.prioritize_ready_results && !selection_active && !g.manual_order {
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
            let reveal = finished && g.pending_service.as_deref() == Some(target_sid.as_str());
            if reveal {
                g.pending_service = None;
            }
            (hist, auto_copy, full_sync, reveal)
        };

        if should_reveal {
            win.set_reveal_service(target_sid.clone().into());
        }
        if needs_full_sync {
            sync_cards_to_ui(win, ctx, &self.inner);
        } else {
            sync_single_card_to_ui(win, ctx, &self.inner, &target_sid);
        }

        if let Some((text, summary, lang, epoch)) = should_record_history {
            let ctx_c = Arc::clone(ctx);
            hoverdict_core::runtime::spawn(async move {
                controller::record_query_history(&ctx_c, text, summary, lang, epoch).await;
            });
        }
        if let Some(sid) = should_auto_copy {
            let weak = win.as_weak();
            copy_card(&weak, ctx, &self.inner, &sid);
        }
    }

    pub fn forget_history(&self, win: &MiniWindow) {
        if let Ok(mut g) = self.inner.lock() {
            if g.history_epoch == controller::history_epoch() { return }
            g.history.clear();
            g.history_idx = None;
            g.recorded_history_qid = g.current_qid;
        }
        win.set_has_history(false);
        win.set_can_go_back(false);
        win.set_can_go_forward(false);
    }

    pub fn on_resized(&self, win: &MiniWindow, ctx: &Arc<AppContext>) {
        let has_cards = self
            .inner
            .lock()
            .map(|mut g| {
                g.sel.clear_all();
                !g.cards.is_empty()
            })
            .unwrap_or(false);
        clear_selection_ui(win);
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
                controller::is_vocab_saved(word.clone()).await
            };
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(w) = weak.upgrade() {
                    if w.get_query_text().trim() == word {
                        w.set_starred(saved);
                    }
                }
            });
        });
    }
}

fn clear_selection_ui(win: &MiniWindow) {
    win.set_selected_flow_id(-1);
    win.set_selection_start(-1);
    win.set_selection_end(-1);
}

fn sync_selection_ui(win: &MiniWindow, flow_id: i32, start: i32, end: i32) {
    win.set_selected_flow_id(flow_id);
    win.set_selection_start(start);
    win.set_selection_end(end);
}

fn char_advance_units(c: char) -> f64 {
    if is_cjk(c)
        || matches!(
            c,
            '\u{3000}'..='\u{303F}'
                | '\u{FF00}'..='\u{FFEF}'
                | '—'
                | '…'
                | '“'
                | '”'
                | '‘'
                | '’'
        )
    {
        1.0
    } else if c == ' ' {
        0.30
    } else if matches!(c, 'i' | 'l' | 'I' | '!' | '|' | '.' | ',' | ':' | ';' | '\'' | '`') {
        0.28
    } else if matches!(
        c,
        'f' | 'j' | 'r' | 't' | '(' | ')' | '[' | ']' | '{' | '}' | '/' | '\\' | '-'
    ) {
        0.36
    } else if matches!(c, 'm' | 'w') {
        0.83
    } else if matches!(c, 'M' | 'W') {
        0.90
    } else if c.is_ascii_uppercase() {
        0.66
    } else if c.is_ascii() {
        0.55
    } else if matches!(c, 'ˈ' | 'ˌ' | 'ː') {
        0.26
    } else {
        0.56
    }
}

fn token_units(s: &str) -> f64 {
    s.chars().map(char_advance_units).sum::<f64>()
}

fn hit_test_flow(flow: &FlowMeta, x: f64, y: f64, flow_h: f64, strict: bool) -> Option<i32> {
    if flow.rows.is_empty() {
        return None;
    }
    let row_h = (flow_h / flow.rows.len() as f64).max(1.0);
    let raw_row = (y / row_h).floor() as isize;
    if strict && (raw_row < 0 || raw_row >= flow.rows.len() as isize) {
        return None;
    }
    let row_idx = raw_row.clamp(0, flow.rows.len() as isize - 1) as usize;
    let row = &flow.tokens_by_idx[flow.rows[row_idx].clone()];
    let first_selectable = row.iter().find(|t| !t.is_pos)?;
    let last_selectable = row.iter().rev().find(|t| !t.is_pos)?;

    if strict && (x < first_selectable.x_start - 2.0 || x > last_selectable.x_end + 4.0) {
        return None;
    }
    if x < first_selectable.x_start {
        return Some(first_selectable.idx);
    }
    for tok in row {
        if tok.is_pos {
            continue;
        }
        if x < tok.x_end {
            return Some(tok.idx);
        }
    }
    Some(last_selectable.idx)
}

fn collapse_whitespace(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut prev_ws = false;
    for ch in s.chars() {
        if ch.is_whitespace() {
            if !prev_ws {
                out.push(' ');
                prev_ws = true;
            }
        } else {
            out.push(ch);
            prev_ws = false;
        }
    }
    out
}

fn extract_flow_range_text(flow: &FlowMeta, lo: i32, hi: i32) -> String {
    if lo < 0 || hi < lo {
        return String::new();
    }
    let start = lo as usize;
    let end = (hi as usize).min(flow.tokens_by_idx.len().saturating_sub(1));
    if start > end || start >= flow.tokens_by_idx.len() {
        return String::new();
    }
    let mut b_lo = usize::MAX;
    let mut b_hi = 0usize;
    for tok in &flow.tokens_by_idx[start..=end] {
        if tok.is_pos || tok.byte_start >= tok.byte_end {
            continue;
        }
        b_lo = b_lo.min(tok.byte_start);
        b_hi = b_hi.max(tok.byte_end);
    }
    if b_lo >= b_hi {
        return String::new();
    }
    let Some(slice) = flow.source_text.get(b_lo..b_hi) else {
        return String::new();
    };
    clean_lookup_query(&collapse_whitespace(slice))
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

struct RawToken {
    display: String,
    query: String,
    is_pos: bool,
    is_word: bool,
    is_highlight: bool,
    byte_start: usize,
    byte_end: usize,
}

/// Tokenize a sentence (English, Chinese, or mixed):
/// - English/Latin words stay whole (`is_word = true`) for instant click/double-click lookup.
/// - CJK ideographs are NOT auto-segmented; each character is emitted individually so the user
///   can drag-select any exact Chinese substring and click again to look it up.
/// - Every content token records its exact UTF-8 byte range in `text` so cross-line drag
///   selections preserve original spaces/newlines without inventing spaces between CJK chars.
fn tokenize_sentence_raw(text: &str) -> Vec<RawToken> {
    let mut out: Vec<RawToken> = Vec::new();
    let mut latin_start: Option<usize> = None;
    let mut latin_end: usize = 0;

    let flush_latin = |start: &mut Option<usize>, end: usize, out: &mut Vec<RawToken>| {
        let Some(s) = start.take() else { return };
        if s >= end {
            return;
        }
        let slice = &text[s..end];
        let q = clean_lookup_query(slice);
        let is_word = !q.is_empty();
        out.push(RawToken {
            display: slice.to_string(),
            query: q,
            is_pos: false,
            is_word,
            is_highlight: false,
            byte_start: s,
            byte_end: end,
        });
    };

    for (byte_idx, ch) in text.char_indices() {
        let next_idx = byte_idx + ch.len_utf8();
        if ch == '\n' {
            flush_latin(&mut latin_start, latin_end, &mut out);
            out.push(RawToken {
                display: "\n".into(),
                query: String::new(),
                is_pos: false,
                is_word: false,
                is_highlight: false,
                byte_start: byte_idx,
                byte_end: next_idx,
            });
        } else if ch.is_whitespace() {
            flush_latin(&mut latin_start, latin_end, &mut out);
            if !out
                .last()
                .map(|t| t.display == " " || t.display == "\n")
                .unwrap_or(true)
            {
                out.push(RawToken {
                    display: " ".into(),
                    query: String::new(),
                    is_pos: false,
                    is_word: false,
                    is_highlight: false,
                    byte_start: byte_idx,
                    byte_end: next_idx,
                });
            }
        } else if is_cjk(ch) {
            flush_latin(&mut latin_start, latin_end, &mut out);
            out.push(RawToken {
                display: ch.to_string(),
                query: String::new(),
                is_pos: false,
                is_word: false,
                is_highlight: false,
                byte_start: byte_idx,
                byte_end: next_idx,
            });
        } else if ch.is_alphanumeric() || ch == '\'' || ch == '-' {
            if latin_start.is_none() {
                latin_start = Some(byte_idx);
            }
            latin_end = next_idx;
        } else {
            flush_latin(&mut latin_start, latin_end, &mut out);
            out.push(RawToken {
                display: ch.to_string(),
                query: String::new(),
                is_pos: false,
                is_word: false,
                is_highlight: false,
                byte_start: byte_idx,
                byte_end: next_idx,
            });
        }
    }
    flush_latin(&mut latin_start, latin_end, &mut out);
    while out.last().map(|t| t.display == " ").unwrap_or(false) {
        out.pop();
    }
    out
}

fn split_overwide_token(tok: RawToken, max_units: f64) -> Vec<RawToken> {
    if token_units(&tok.display) <= max_units || tok.display.chars().count() <= 1 {
        return vec![tok];
    }
    let mut chunks = Vec::new();
    let mut chunk_start = 0usize;
    let mut chunk_u = 0.0f64;
    for (rel_idx, ch) in tok.display.char_indices() {
        let cu = char_advance_units(ch);
        if rel_idx > chunk_start && chunk_u + cu > max_units {
            chunks.push(RawToken {
                display: tok.display[chunk_start..rel_idx].to_string(),
                query: tok.query.clone(),
                is_pos: tok.is_pos,
                is_word: tok.is_word,
                is_highlight: tok.is_highlight,
                byte_start: if tok.is_pos { 0 } else { tok.byte_start + chunk_start },
                byte_end: if tok.is_pos { 0 } else { tok.byte_start + rel_idx },
            });
            chunk_start = rel_idx;
            chunk_u = 0.0;
        }
        chunk_u += cu;
    }
    if chunk_start < tok.display.len() {
        chunks.push(RawToken {
            display: tok.display[chunk_start..].to_string(),
            query: tok.query,
            is_pos: tok.is_pos,
            is_word: tok.is_word,
            is_highlight: tok.is_highlight,
            byte_start: if tok.is_pos { 0 } else { tok.byte_start + chunk_start },
            byte_end: if tok.is_pos { 0 } else { tok.byte_end },
        });
    }
    chunks
}

/// Characters forbidden at the start of a wrapped line (kinsoku / 避头标点).
fn is_no_line_start(s: &str) -> bool {
    !s.is_empty()
        && s.chars().all(|c| {
            matches!(
                c,
                '，' | '。' | '！' | '？' | '；' | '：' | '、'
                    | '）' | '】' | '》' | '」' | '』' | '”' | '’' | '〕' | '〗' | '〉'
                    | ',' | '.' | '!' | '?' | ';' | ':' | ')' | ']' | '}' | '%' | '…' | '—' | '～' | '~'
            )
        })
}

/// Characters forbidden at the end of a wrapped line (kinsoku / 避尾标点).
fn is_no_line_end(s: &str) -> bool {
    !s.is_empty()
        && s.chars().all(|c| {
            matches!(
                c,
                '（' | '【' | '《' | '「' | '『' | '“' | '‘' | '〔' | '〖' | '〈'
                    | '(' | '[' | '{'
            )
        })
}

fn token_advance_units(tok: &RawToken) -> f64 {
    let is_pos_badge = tok.is_pos && !tok.display.trim().is_empty();
    token_units(&tok.display)
        + if is_pos_badge {
            0.85
        } else {
            0.0
        }
}

fn pack_raw_into_rows(
    source_text: String,
    raw_tokens: Vec<RawToken>,
    max_units: f64,
    font_px: f64,
) -> (ModelRc<TokenRow>, FlowMeta) {
    let mut rows: Vec<TokenRow> = Vec::new();
    let mut meta_rows: Vec<std::ops::Range<usize>> = Vec::new();
    let mut tokens_by_idx: Vec<FlowTokenMeta> = Vec::new();

    let mut expanded: Vec<RawToken> = Vec::with_capacity(raw_tokens.len());
    for raw_tok in raw_tokens {
        if raw_tok.display == "\n" {
            expanded.push(raw_tok);
        } else {
            expanded.extend(split_overwide_token(raw_tok, max_units));
        }
    }

    let mut cur: Vec<LookupToken> = Vec::new();
    let mut cur_row_start: usize = 0;
    let mut cur_u = 0.0f64;

    let mut i = 0;
    while i < expanded.len() {
        if expanded[i].display == "\n" {
            if !cur.is_empty() {
                rows.push(TokenRow {
                    tokens: ModelRc::from(Rc::new(VecModel::from(std::mem::take(&mut cur)))),
                });
                meta_rows.push(cur_row_start..tokens_by_idx.len());
                cur_row_start = tokens_by_idx.len();
                cur_u = 0.0;
            }
            i += 1;
            continue;
        }
        if expanded[i].display == " " && cur.is_empty() {
            i += 1;
            continue;
        }

        // Build an unbreakable kinsoku line-wrap group while keeping every token independent:
        // - Leading opening punctuation (`(`/`「`/`“`) binds to the following token.
        // - Trailing closing/stop punctuation (`,`/`。`/`?!`/`……`) binds to the preceding token.
        let mut group_end = i + 1;
        while group_end < expanded.len()
            && expanded[i].display != " "
            && is_no_line_end(&expanded[group_end - 1].display)
            && expanded[group_end].display != "\n"
            && expanded[group_end].display != " "
        {
            group_end += 1;
        }
        if expanded[i].display != " " {
            while group_end < expanded.len()
                && !expanded[group_end].is_pos
                && is_no_line_start(&expanded[group_end].display)
            {
                group_end += 1;
            }
        }

        let group_u: f64 = expanded[i..group_end].iter().map(token_advance_units).sum();
        if !cur.is_empty() && cur_u + group_u > max_units {
            rows.push(TokenRow {
                tokens: ModelRc::from(Rc::new(VecModel::from(std::mem::take(&mut cur)))),
            });
            meta_rows.push(cur_row_start..tokens_by_idx.len());
            cur_row_start = tokens_by_idx.len();
            cur_u = 0.0;
            if expanded[i].display == " " {
                i += 1;
                continue;
            }
        }

        for tok in &expanded[i..group_end] {
            let is_pos_badge = tok.is_pos && !tok.display.trim().is_empty();
            let u = token_advance_units(tok);
            let idx = tokens_by_idx.len() as i32;
            let x_start = cur_u * font_px;
            let x_end = (cur_u + u) * font_px;
            let meta = FlowTokenMeta {
                idx,
                query: tok.query.clone(),
                is_pos: tok.is_pos,
                is_word: tok.is_word,
                byte_start: tok.byte_start,
                byte_end: tok.byte_end,
                x_start,
                x_end,
            };
            cur.push(LookupToken {
                display: tok.display.clone().into(),
                idx,
                is_pos: is_pos_badge,
                is_word: tok.is_word,
                is_highlight: tok.is_highlight,
            });
            tokens_by_idx.push(meta);
            cur_u += u;
        }
        i = group_end;
    }
    if !cur.is_empty() {
        rows.push(TokenRow {
            tokens: ModelRc::from(Rc::new(VecModel::from(cur))),
        });
        meta_rows.push(cur_row_start..tokens_by_idx.len());
    }
    (
        ModelRc::from(Rc::new(VecModel::from(rows))),
        FlowMeta {
            source_text,
            rows: meta_rows,
            tokens_by_idx,
        },
    )
}

pub(crate) fn tokenize_glosses_to_rows(
    pos: &str,
    means: &[String],
    max_units: f64,
    font_px: f64,
) -> (ModelRc<TokenRow>, FlowMeta) {
    let mut raw: Vec<RawToken> = Vec::new();
    let pos_trim = pos.trim();
    if !pos_trim.is_empty() {
        raw.push(RawToken {
            display: pos_trim.to_string(),
            query: String::new(),
            is_pos: true,
            is_word: false,
            is_highlight: false,
            byte_start: 0,
            byte_end: 0,
        });
        raw.push(RawToken {
            display: " ".into(),
            query: String::new(),
            is_pos: true,
            is_word: false,
            is_highlight: false,
            byte_start: 0,
            byte_end: 0,
        });
    }
    let joined: String = means
        .iter()
        .map(|m| m.trim())
        .filter(|m| !m.is_empty())
        .collect::<Vec<_>>()
        .join("；");
    raw.extend(tokenize_sentence_raw(&joined));
    pack_raw_into_rows(joined, raw, max_units, font_px)
}

pub(crate) fn tokenize_text_to_rows(
    text: &str,
    max_units: f64,
    font_px: f64,
) -> (ModelRc<TokenRow>, FlowMeta) {
    pack_raw_into_rows(text.to_string(), tokenize_sentence_raw(text), max_units, font_px)
}

fn build_highlight_terms(
    original_text: &str,
    exchanges: &[hoverdict_core::services::WordExchange],
) -> Vec<String> {
    let mut terms: Vec<String> = Vec::new();
    let push_term = |t: &str, out: &mut Vec<String>| {
        let cleaned = clean_lookup_query(t).to_lowercase();
        if !cleaned.is_empty() && !out.contains(&cleaned) {
            out.push(cleaned);
        }
    };
    let trimmed = original_text.trim();
    if trimmed.chars().count() <= 40 {
        if trimmed.chars().any(is_cjk) {
            if !trimmed.is_empty() {
                terms.push(trimmed.to_string());
            }
        } else {
            for part in trimmed.split_whitespace() {
                push_term(part, &mut terms);
            }
        }
    }
    for ex in exchanges {
        for part in ex.value.split(|c: char| c.is_whitespace() || matches!(c, ',' | ';' | '，' | '；' | '/')) {
            push_term(part, &mut terms);
        }
    }
    terms
}

fn matches_highlight_word(word_lower: &str, term: &str) -> bool {
    if word_lower == term {
        return true;
    }
    // Common English inflections (plurals, past, progressive, comparative/superlative)
    if term.len() < 3 || !term.is_ascii() || !word_lower.is_ascii() {
        return false;
    }
    if let Some(rest) = word_lower.strip_prefix(term) {
        if matches!(rest, "s" | "es" | "ed" | "d" | "ing" | "er" | "est" | "'s") {
            return true;
        }
        // Doubled final consonant (e.g. run -> running, stop -> stopped)
        if let Some(last) = term.bytes().last() {
            if rest.as_bytes().first() == Some(&last)
                && matches!(&rest[1..], "ed" | "ing" | "er" | "est")
            {
                return true;
            }
        }
    }
    // Drop trailing 'e' (e.g. make -> making, move -> moved)
    if let Some(stem) = term.strip_suffix('e') {
        if let Some(rest) = word_lower.strip_prefix(stem) {
            if matches!(rest, "ing" | "ed" | "er" | "est") {
                return true;
            }
        }
    }
    // Replace trailing 'y' with 'i' (e.g. study -> studies / studied)
    if let Some(stem) = term.strip_suffix('y') {
        if let Some(rest) = word_lower.strip_prefix(stem) {
            if matches!(rest, "ies" | "ied" | "ier" | "iest") {
                return true;
            }
        }
    }
    false
}

fn apply_example_highlights(raw: &mut [RawToken], text: &str, terms: &[String]) {
    if terms.is_empty() {
        return;
    }
    let mut cjk_ranges: Vec<(usize, usize)> = Vec::new();
    for term in terms {
        if term.chars().any(is_cjk) {
            let mut offset = 0;
            while let Some(pos) = text[offset..].find(term.as_str()) {
                let start = offset + pos;
                let end = start + term.len();
                cjk_ranges.push((start, end));
                offset = end;
            }
        }
    }
    for tok in raw.iter_mut() {
        if tok.is_pos {
            continue;
        }
        if tok.is_word {
            let lower = tok.query.to_lowercase();
            if terms.iter().any(|t| !t.chars().any(is_cjk) && matches_highlight_word(&lower, t)) {
                tok.is_highlight = true;
            }
        } else if !cjk_ranges.is_empty()
            && cjk_ranges
                .iter()
                .any(|&(s, e)| tok.byte_start >= s && tok.byte_end <= e && tok.byte_end > tok.byte_start)
        {
            tok.is_highlight = true;
        }
    }
}

fn tokenize_text_to_rows_highlighted(
    text: &str,
    max_units: f64,
    font_px: f64,
    terms: &[String],
) -> (ModelRc<TokenRow>, FlowMeta) {
    let mut raw = tokenize_sentence_raw(text);
    apply_example_highlights(&mut raw, text, terms);
    pack_raw_into_rows(text.to_string(), raw, max_units, font_px)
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
    push_history: bool,
) {
    let trimmed = raw_text.trim().to_string();
    if trimmed.is_empty() {
        return;
    }
    let epoch = controller::history_epoch();
    let (from_lang, to_lang) = inner
        .lock()
        .map(|g| (g.from_lang.clone(), g.to_lang.clone()))
        .unwrap_or_else(|_| ("auto".into(), "auto".into()));

    match controller::start_translate(ctx, trimmed.clone(), from_lang, to_lang, false) {
        Ok(meta) => {
            win.set_reveal_service("".into());
            win.set_reset_scroll(!win.get_reset_scroll());
            let (has_h, can_b, can_f, buffered) = {
                let Ok(mut g) = inner.lock() else { return };
                if g.history_epoch != epoch {
                    g.history.clear();
                    g.history_idx = None;
                    g.history_epoch = epoch;
                }
                g.pending_service = None;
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
                g.submitted_input = trimmed.clone();
                g.detected_lang = meta.detected_lang.clone();
                g.target_lang = meta.target_lang.clone();
                g.flows.clear();
                g.sel.clear_all();
                g.manual_order = false;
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
                        attempt_id: s.attempt_id,
                        result: None,
                    })
                    .collect();
                let buffered = g.pending.remove(&meta.query_id).unwrap_or_default();
                g.pending.retain(|&qid, _| qid >= meta.query_id);
                let (h, b, f) = nav_flags(&g);
                (h, b, f, buffered)
            };

            win.set_lang_badge(format!("{} → {}", meta.detected_label, meta.target_label).into());
            clear_selection_ui(win);
            win.set_has_history(has_h);
            win.set_can_go_back(can_b);
            win.set_can_go_forward(can_f);
            win.set_truncation_notice(if meta.truncated {
                format!(
                    "文本较长，当前仅翻译前 {} / {} 字符",
                    meta.translated_chars, meta.original_chars
                )
                .into()
            } else {
                "".into()
            });
            win.set_global_error("".into());
            win.set_no_services(meta.services.is_empty());

            let mut should_record_history: Option<(String, String, String, u64)> = None;
            let mut should_auto_copy: Option<String> = None;
            if !buffered.is_empty() {
                let cfg = ctx.state.config_snapshot();
                if let Ok(mut g) = inner.lock() {
                    for res in buffered {
                        let (_, hist, ac) =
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
            if let Some((text, summary, lang, epoch)) = should_record_history {
                let ctx_c = Arc::clone(ctx);
                hoverdict_core::runtime::spawn(async move {
                    controller::record_query_history(&ctx_c, text, summary, lang, epoch).await;
                });
            }
            if let Some(sid) = should_auto_copy {
                let weak_c = win.as_weak();
                copy_card(&weak_c, ctx, inner, &sid);
            }

            // An identifier can have a normalized query different from the input.
            let word = trimmed;
            let weak = win.as_weak();
            hoverdict_core::runtime::spawn(async move {
                let saved = controller::is_vocab_saved(word.clone()).await;
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(w) = weak.upgrade() {
                        if w.get_query_text().trim() == word {
                            w.set_starred(saved);
                        }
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
        card.copy_flashed = false;
        // Manual expansion pins the reading order until the next query.
        g.manual_order = true;
        Some((
            g.current_qid,
            g.query_text.clone(),
            g.from_lang.clone(),
            g.to_lang.clone(),
        ))
    });
    if let Some((qid, text, from_lang, to_lang)) = params {
        let submission = controller::translate_single_service(
            ctx,
            qid,
            service_id.to_string(),
            text,
            from_lang,
            to_lang,
            bypass_cache,
        );
        if let Ok(mut g) = inner.lock() {
            if g.current_qid != qid { return }
            if let Some(card) = g.cards.iter_mut().find(|c| c.service_id == service_id) {
                match &submission {
                    Ok(id) => card.attempt_id = *id,
                    Err(_) => {
                        card.collapsed = true;
                        card.attempt_id = 0;
                    }
                }
            }
            g.pending_service = submission.as_ref().ok().map(|_| service_id.to_owned());
        }
        if let Some(w) = weak.upgrade() {
            w.set_global_error(submission.err().unwrap_or_default().into());
            w.set_reveal_service("".into());
            sync_single_card_to_ui(&w, ctx, inner, service_id);
        }
    }
}

fn copy_matches(g: &MiniInner, sid: &str, qid: u64, attempt: u64) -> bool {
    g.current_qid == qid && g.cards.iter().any(|card| {
        card.service_id == sid && card.attempt_id == attempt && card.result.is_some()
    })
}

fn copy_card(
    weak: &slint::Weak<MiniWindow>,
    ctx: &Arc<AppContext>,
    inner: &Arc<Mutex<MiniInner>>,
    service_id: &str,
) {
    let text = inner.lock().ok().and_then(|g| {
        let card = g.cards.iter().find(|c| c.service_id == service_id)?;
        let txt = card.result.as_ref().map(extract_result_text)?;
        if txt.is_empty() {
            return None;
        }
        Some((txt, g.current_qid, card.attempt_id))
    });
    if let Some((txt, qid, attempt)) = text {
        let inner_c = Arc::clone(inner);
        let ctx_c = Arc::clone(ctx);
        let weak_c = weak.clone();
        let sid = service_id.to_string();
        hoverdict_core::runtime::spawn(async move {
            let check = Arc::clone(&inner_c);
            let service = sid.clone();
            let Some(copied) = controller::copy_card_if_current(txt, move || {
                check.lock().is_ok_and(|g| copy_matches(&g, &service, qid, attempt))
            }).await else { return };
            if !copied {
                let _ = slint::invoke_from_event_loop(move || {
                    if !inner_c.lock().is_ok_and(|g| copy_matches(&g, &sid, qid, attempt)) { return; }
                    if let Some(w) = weak_c.upgrade() {
                        w.set_global_error("复制失败：无法写入剪贴板，请重试".into());
                    }
                });
                return;
            }
            let inner_on = Arc::clone(&inner_c);
            let ctx_on = Arc::clone(&ctx_c);
            let weak_on = weak_c.clone();
            let sid_on = sid.clone();
            let _ = slint::invoke_from_event_loop(move || {
                if let Ok(mut g) = inner_on.lock() {
                    if !copy_matches(&g, &sid_on, qid, attempt) { return; }
                    if let Some(c) = g.cards.iter_mut().find(|c| c.service_id == sid_on) {
                        c.copy_flashed = true;
                    }
                }
                if let Some(w) = weak_on.upgrade() {
                    sync_single_card_to_ui(&w, &ctx_on, &inner_on, &sid_on);
                }
            });
            tokio::time::sleep(Duration::from_millis(1000)).await;
            let _ = slint::invoke_from_event_loop(move || {
                if let Ok(mut g) = inner_c.lock() {
                    if !copy_matches(&g, &sid, qid, attempt) { return; }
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

type HistoryRecordTuple = (String, String, String, u64);

fn apply_result_to_inner(
    g: &mut MiniInner,
    res: TranslationResult,
    auto_copy_translation: bool,
) -> (bool, Option<HistoryRecordTuple>, Option<String>) {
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
        if res.attempt_id != 0 && card.attempt_id != 0 && res.attempt_id != card.attempt_id {
            return (false, None, None);
        }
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
                Some((g.query_text.clone(), summary, g.detected_lang.clone(), g.history_epoch));
        }
        if auto_copy_translation && g.auto_copied_qid != qid {
            g.auto_copied_qid = qid;
            should_auto_copy = Some(sid_for_copy);
        }
    }
    (matched, should_record_history, should_auto_copy)
}

#[derive(Clone, Copy)]
struct CardMetrics {
    card_w: f64,
    def_px: f64,
    ex_src_px: f64,
    ex_tgt_px: f64,
    xxs_px: f64,
    def_units: f64,
    ex_src_units: f64,
    ex_tgt_units: f64,
}

fn card_layout_metrics(win: &MiniWindow, font_size: u32) -> CardMetrics {
    let win_logical_w = {
        let sz = win.window().size();
        let sf = (win.window().scale_factor() as f64).max(0.5);
        (sz.width as f64 / sf).max(280.0)
    };
    let card_w = if win_logical_w >= 720.0 {
        (win_logical_w * 0.54 - 58.0).max(180.0)
    } else {
        (win_logical_w - 58.0).max(180.0)
    };
    let font_px = (font_size as f64).clamp(12.0, 20.0);
    let def_px = (font_px - 1.0).max(11.0);
    let ex_src_px = (font_px - 2.0).max(10.0);
    let ex_tgt_px = (font_px - 3.0).max(11.0);
    let xxs_px = (font_px - 3.0).max(11.0);
    let def_units = (card_w * 0.95 / def_px).clamp(12.0, 64.0);
    let ex_src_units = ((card_w - 8.0) * 0.95 / ex_src_px).clamp(13.0, 72.0);
    let ex_tgt_units = ((card_w - 8.0) * 0.95 / ex_tgt_px).clamp(14.0, 76.0);
    CardMetrics {
        card_w,
        def_px,
        ex_src_px,
        ex_tgt_px,
        xxs_px,
        def_units,
        ex_src_units,
        ex_tgt_units,
    }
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
        let sep_u = if ph.accent.is_empty() { 0.0 } else { 0.35 };
        let text_w =
            (token_units(ph.accent.as_str()) + sep_u + token_units(ph.text.as_str())) * xxs_px;
        let pill_w = text_w + 14.0;
        if !cur.is_empty() && cur_w + 5.0 + pill_w > card_w {
            rows.push(PhoneticRow {
                items: ModelRc::from(Rc::new(VecModel::from(std::mem::take(&mut cur)))),
            });
            cur_w = 0.0;
        }
        cur_w += if cur.is_empty() { pill_w } else { 5.0 + pill_w };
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
            (token_units(ex.name.as_str()) + token_units(ex.value.as_str()) + 0.5) * xxs_px;
        let chip_w = text_w + 14.0;
        if !cur.is_empty() && cur_w + 4.0 + chip_w > card_w {
            rows.push(ExchangeRow {
                items: ModelRc::from(Rc::new(VecModel::from(std::mem::take(&mut cur)))),
            });
            cur_w = 0.0;
        }
        cur_w += if cur.is_empty() { chip_w } else { 4.0 + chip_w };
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
    m: CardMetrics,
    flows: &mut HashMap<i32, FlowMeta>,
) -> ServiceCardItem {
    let base_flow_id = (c.orig_idx as i32) * 1000;
    flows.retain(|&fid, _| !(base_flow_id..base_flow_id + 1000).contains(&fid));

    let (
        meta,
        text_flow_id,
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
            -1,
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
            .enumerate()
            .map(|(p_idx, p)| {
                let fid = base_flow_id + 10 + p_idx as i32;
                let (rows, fmeta) =
                    tokenize_glosses_to_rows(&p.pos, &p.means, m.def_units, m.def_px);
                flows.insert(fid, fmeta);
                PartItem {
                    flow_id: fid,
                    token_rows: rows,
                }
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
        let hl_terms = build_highlight_terms(&r.original_text, &r.exchanges);
        let exms = r
            .examples
            .iter()
            .take(3)
            .enumerate()
            .map(|(e_idx, e)| {
                let src_fid = base_flow_id + 500 + (e_idx as i32) * 2;
                let (src_rows, src_meta) =
                    tokenize_text_to_rows_highlighted(&e.source, m.ex_src_units, m.ex_src_px, &hl_terms);
                flows.insert(src_fid, src_meta);

                let (tgt_fid, tgt_rows) = if e.target.trim().is_empty() {
                    (-1, ModelRc::default())
                } else {
                    let tfid = src_fid + 1;
                    let (trows, tmeta) =
                        tokenize_text_to_rows_highlighted(&e.target, m.ex_tgt_units, m.ex_tgt_px, &hl_terms);
                    flows.insert(tfid, tmeta);
                    (tfid, trows)
                };
                ExampleItem {
                    source_flow_id: src_fid,
                    source_rows: src_rows,
                    target_flow_id: tgt_fid,
                    target_rows: tgt_rows,
                }
            })
            .collect();
        let (t_fid, t_rows) = if r.parts.is_empty() && !r.translated_text.trim().is_empty() {
            if r.is_streaming {
                let stream_raw: Vec<RawToken> = r
                    .translated_text
                    .lines()
                    .flat_map(|l| {
                        [
                            RawToken {
                                display: l.to_string(),
                                query: String::new(),
                                is_pos: false,
                                is_word: false,
                                is_highlight: false,
                                byte_start: 0,
                                byte_end: 0,
                            },
                            RawToken {
                                display: "\n".into(),
                                query: String::new(),
                                is_pos: false,
                                is_word: false,
                                is_highlight: false,
                                byte_start: 0,
                                byte_end: 0,
                            },
                        ]
                    })
                    .collect();
                let (rows, _) =
                    pack_raw_into_rows(String::new(), stream_raw, m.def_units, m.def_px);
                (-1, rows)
            } else {
                let (rows, fmeta) =
                    tokenize_text_to_rows(&r.translated_text, m.def_units, m.def_px);
                flows.insert(base_flow_id, fmeta);
                (base_flow_id, rows)
            }
        } else {
            (-1, ModelRc::default())
        };
        (
            meta,
            t_fid,
            t_rows,
            err_msg,
            r.error.is_some(),
            pack_phonetics_into_rows(phs, m.card_w, m.xxs_px),
            pts,
            pack_exchanges_into_rows(exs, m.card_w, m.xxs_px),
            exms,
        )
    } else {
        (
            "翻译中…".to_string(),
            -1,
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
        text_flow_id,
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

fn effective_mini_font_size(win: &MiniWindow, cfg_font_size: u32) -> u32 {
    let ui_fs = win.global::<crate::Theme>().get_font_size().round() as u32;
    if ui_fs >= 10 {
        ui_fs
    } else {
        cfg_font_size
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
    let font_size = effective_mini_font_size(win, cfg.font_size);
    let m = card_layout_metrics(win, font_size);

    let updated: Option<(usize, ServiceCardItem)> = {
        let Ok(mut g) = inner.lock() else { return };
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
        let target_idx = g.cards.iter().position(|c| c.service_id == service_id);
        target_idx.map(|idx| {
            let card = g.cards[idx].clone();
            let hidden = allow_hide && is_card_hidden(&card, cfg.hide_failed_services, total);
            let item = build_card_item(&card, hidden, m, &mut g.flows);
            (idx, item)
        })
    };
    if let Some((idx, item)) = updated {
        vec_model.set_row_data(idx, item);
    }
}

fn sync_cards_to_ui(win: &MiniWindow, ctx: &Arc<AppContext>, inner: &Arc<Mutex<MiniInner>>) {
    let cfg = ctx.state.config_snapshot();
    let hide_failed = cfg.hide_failed_services;
    let font_size = effective_mini_font_size(win, cfg.font_size);
    let m = card_layout_metrics(win, font_size);

    let items: Vec<ServiceCardItem> = {
        let Ok(mut g) = inner.lock() else { return };
        g.layout_dirty = false;
        g.built_font_size = font_size;
        let total = g.cards.len();
        let hidden_count = g
            .cards
            .iter()
            .filter(|c| is_card_hidden(c, hide_failed, total))
            .count();
        let allow_hide = hidden_count < total;
        g.flows.clear();
        let cards_snap = g.cards.clone();
        cards_snap
            .iter()
            .map(|c| {
                let hidden = allow_hide && is_card_hidden(c, hide_failed, total);
                build_card_item(c, hidden, m, &mut g.flows)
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
    fn tokenize_chinese_sentence_keeps_single_chars_without_auto_segmentation() {
        let raw = tokenize_sentence_raw("wiki 用户通常可以创建指向尚不存在的页面的链接");
        let words: Vec<&str> = raw
            .iter()
            .filter(|t| t.is_word)
            .map(|t| t.query.as_str())
            .collect();
        assert_eq!(words, vec!["wiki"]);

        let cjk_tokens: Vec<&str> = raw
            .iter()
            .filter(|t| t.display.chars().any(is_cjk))
            .map(|t| t.display.as_str())
            .collect();
        assert_eq!(cjk_tokens.len(), 20);
        assert!(
            cjk_tokens.iter().all(|s| s.chars().count() == 1),
            "CJK should not be auto-segmented: {cjk_tokens:?}"
        );
    }

    #[test]
    fn tokenize_english_sentence_splits_per_word() {
        let raw = tokenize_sentence_raw("Wiki users can create links.");
        let words: Vec<&str> = raw
            .iter()
            .filter(|t| t.is_word)
            .map(|t| t.query.as_str())
            .collect();
        assert_eq!(words, vec!["Wiki", "users", "can", "create", "links"]);
    }

    #[test]
    fn drag_select_chinese_range_and_extract_exact_substring() {
        let (_, flow) = tokenize_text_to_rows("受名称空间困扰的XML文档", 20.0, 12.0);
        // "受"(0) "名"(1) "称"(2) "空"(3) "间"(4)
        let start = hit_test_flow(&flow, 14.0, 6.0, 16.0, true).expect("hit 名");
        let end = hit_test_flow(&flow, 52.0, 6.0, 16.0, false).expect("hit 间");
        assert_eq!(start, 1);
        assert_eq!(end, 4);
        assert_eq!(extract_flow_range_text(&flow, start, end), "名称空间");
    }

    #[test]
    fn inline_pos_is_excluded_from_selection() {
        let (_, flow) = tokenize_glosses_to_rows(
            "adj.",
            &["可读性强的".into(), "通俗易懂的".into()],
            22.0,
            13.0,
        );
        assert!(flow.tokens_by_idx[0].is_pos);
        // Clamped hit at x=0 skips the POS token and lands on the first gloss char
        let first_idx = hit_test_flow(&flow, 0.0, 6.0, 16.0, false).expect("first non-pos");
        assert_eq!(extract_flow_range_text(&flow, first_idx, first_idx), "可");
        assert_eq!(
            extract_flow_range_text(&flow, 0, first_idx + 4),
            "可读性强的"
        );
    }

    #[test]
    fn cross_line_selection_preserves_spaces_and_avoids_cjk_gaps() {
        // Explicit newline between English words -> collapses to single space
        let (_, flow_nl) = tokenize_text_to_rows("New\nYork", 20.0, 12.0);
        assert_eq!(flow_nl.rows.len(), 2);
        let last_nl = (flow_nl.tokens_by_idx.len() - 1) as i32;
        assert_eq!(extract_flow_range_text(&flow_nl, 0, last_nl), "New York");

        // Soft wrap where space is dropped at line break -> still extracts "New York"
        let (_, flow_wrap) = tokenize_text_to_rows("New York", 2.2, 12.0);
        assert_eq!(flow_wrap.rows.len(), 2);
        let last_wrap = (flow_wrap.tokens_by_idx.len() - 1) as i32;
        assert_eq!(extract_flow_range_text(&flow_wrap, 0, last_wrap), "New York");

        // CJK soft wrap -> does NOT insert spurious spaces
        let (_, flow_cjk) = tokenize_text_to_rows("名称空间困扰", 3.2, 12.0);
        assert!(flow_cjk.rows.len() >= 2);
        assert_eq!(extract_flow_range_text(&flow_cjk, 0, 3), "名称空间");
    }

    #[test]
    fn overwide_token_wraps_across_rows_without_losing_text() {
        let long_id = "superlongidentifierwithoutanyspacesatall1234567890";
        let (rows, flow) = tokenize_text_to_rows(long_id, 10.0, 12.0);
        assert!(rows.row_count() >= 2, "expected overwide token to wrap");
        let last = (flow.tokens_by_idx.len() - 1) as i32;
        assert_eq!(extract_flow_range_text(&flow, 0, last), long_id);
    }

    #[test]
    fn phonetics_us_uk_fit_on_single_row_in_narrow_window() {
        let items = vec![
            PhoneticItem {
                accent: "US".into(),
                text: "['ridəb(ə)l]".into(),
                audio_url: "".into(),
            },
            PhoneticItem {
                accent: "UK".into(),
                text: "['riːdəb(ə)l]".into(),
                audio_url: "".into(),
            },
        ];
        let rows = pack_phonetics_into_rows(items, 262.0, 11.0);
        assert_eq!(rows.row_count(), 1, "US and UK phonetics should fit on 1 row");
    }

    #[test]
    fn kinsoku_prevents_orphan_punctuation_while_keeping_tokens_independent() {
        // Comma must not start the second line; `rollback` + `,` move together while staying separate tokens.
        let s = "Upon transaction commit or rollback, the agent becomes idle";
        let (rows, flow) = tokenize_text_to_rows(s, 17.5, 12.0);
        assert!(rows.row_count() >= 2);
        for r in 1..rows.row_count() {
            let row = rows.row_data(r).unwrap();
            let first = row.tokens.row_data(0).unwrap();
            assert!(
                !is_no_line_start(first.display.as_str()),
                "line {r} must not start with punctuation {:?}",
                first.display
            );
        }
        // `rollback` remains an independent clickable word token (separate from `,`).
        let rb = flow
            .tokens_by_idx
            .iter()
            .find(|t| t.query == "rollback")
            .expect("rollback word token");
        assert!(rb.is_word);
        assert_eq!(extract_flow_range_text(&flow, rb.idx, rb.idx), "rollback");

        // Opening bracket must not be stranded at line end.
        let (rows_open, _) = tokenize_text_to_rows("hello world (test)", 6.5, 12.0);
        for r in 0..rows_open.row_count().saturating_sub(1) {
            let row = rows_open.row_data(r).unwrap();
            let last = row.tokens.row_data(row.tokens.row_count() - 1).unwrap();
            assert!(
                !is_no_line_end(last.display.as_str()),
                "line {r} must not end with opening punctuation {:?}",
                last.display
            );
        }

        // Consecutive CJK punctuation `？！` stays attached to preceding char.
        let (rows_cjk, _) = tokenize_text_to_rows("你好世界？！测试", 4.5, 12.0);
        for r in 1..rows_cjk.row_count() {
            let row = rows_cjk.row_data(r).unwrap();
            let first = row.tokens.row_data(0).unwrap();
            assert!(
                !is_no_line_start(first.display.as_str()),
                "CJK line {r} must not start with punctuation {:?}",
                first.display
            );
        }
    }

    #[test]
    fn example_highlight_matches_target_word_and_inflections() {
        let terms = build_highlight_terms("rollback", &[]);
        let (rows, _) = tokenize_text_to_rows_highlighted(
            "The system rolled back after rollbacks failed.",
            40.0,
            12.0,
            &terms,
        );
        let row = rows.row_data(0).unwrap();
        let highlighted: Vec<String> = (0..row.tokens.row_count())
            .filter_map(|i| row.tokens.row_data(i))
            .filter(|t| t.is_highlight)
            .map(|t| t.display.to_string())
            .collect();
        assert_eq!(highlighted, vec!["rollbacks".to_string()]);
    }
}
