//! Controller for the OCR hover lookup card (`HoverWindow`).

use std::collections::HashMap;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use hoverdict_core::controller;
use hoverdict_core::ui_host::{AppContext, HoverStatePayload, WindowId};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};

use crate::mini::{
    handle_flow_cancel, handle_flow_down, handle_flow_move, handle_flow_up,
    tokenize_glosses_to_rows, tokenize_text_to_rows, FlowMeta, FlowUpOutcome, SelectionState,
};
use crate::{HoverWindow, PartItem};

#[derive(Default)]
struct HoverCardMeta {
    word: String,
    phonetic: String,
    meaning: String,
    lang: String,
    audio_url: Option<String>,
    state_kind: i32,
    flows: HashMap<i32, FlowMeta>,
    sel: SelectionState,
}

fn can_hide_on_leave(kind: i32, editing: bool, dragging: bool) -> bool {
    matches!(kind, 2 | 4) && !editing && !dragging
}

#[test]
fn leave_only_dismisses_idle_results_and_misses() {
    for kind in [0, 1, 3] {
        assert!(!can_hide_on_leave(kind, false, false));
    }
    for kind in [2, 4] {
        assert!(can_hide_on_leave(kind, false, false));
        assert!(!can_hide_on_leave(kind, true, false));
        assert!(!can_hide_on_leave(kind, false, true));
    }
}

#[derive(Clone)]
pub struct HoverController {
    timer_gen: Arc<AtomicU64>,
    hovered: Arc<AtomicBool>,
    meta: Arc<Mutex<HoverCardMeta>>,
}

impl HoverController {
    pub fn attach(win: &HoverWindow, ctx: Arc<AppContext>) -> Self {
        let timer_gen = Arc::new(AtomicU64::new(0));
        let hovered = Arc::new(AtomicBool::new(false));
        let meta = Arc::new(Mutex::new(HoverCardMeta::default()));
        let ctrl = Self {
            timer_gen: Arc::clone(&timer_gen),
            hovered,
            meta: Arc::clone(&meta),
        };

        {
            let ctx_c = Arc::clone(&ctx);
            win.on_internal_click(move || {
                controller::mark_internal_click(&ctx_c, "hover");
            });
        }
        {
            let m = Arc::clone(&meta);
            let weak = win.as_weak();
            win.on_clear_selection(move || {
                if let Ok(mut g) = m.lock() {
                    g.sel.clear_all();
                }
                if let Some(w) = weak.upgrade() {
                    clear_hover_selection_ui(&w);
                }
            });
        }
        {
            let m = Arc::clone(&meta);
            let ctx_c = Arc::clone(&ctx);
            let tg = Arc::clone(&timer_gen);
            let weak = win.as_weak();
            win.on_flow_pointer_down(move |flow_id, x, y, flow_h| {
                tg.fetch_add(1, Ordering::SeqCst);
                controller::mark_internal_click(&ctx_c, "hover");
                let cleared = {
                    let Ok(mut g) = m.lock() else { return };
                    let HoverCardMeta { flows, sel, .. } = &mut *g;
                    handle_flow_down(flows, sel, flow_id, x as f64, y as f64, flow_h as f64)
                };
                if cleared {
                    if let Some(w) = weak.upgrade() {
                        clear_hover_selection_ui(&w);
                    }
                }
            });
        }
        {
            let m = Arc::clone(&meta);
            let weak = win.as_weak();
            win.on_flow_pointer_move(move |flow_id, x, y, flow_h| {
                let ui_update = {
                    let Ok(mut g) = m.lock() else { return };
                    let HoverCardMeta { flows, sel, .. } = &mut *g;
                    handle_flow_move(flows, sel, flow_id, x as f64, y as f64, flow_h as f64)
                };
                if let (Some((fid, lo, hi)), Some(w)) = (ui_update, weak.upgrade()) {
                    sync_hover_selection_ui(&w, fid, lo, hi);
                }
            });
        }
        {
            let m = Arc::clone(&meta);
            let ctx_c = Arc::clone(&ctx);
            let tg = Arc::clone(&timer_gen);
            let weak = win.as_weak();
            let pointer = ctrl.clone();
            win.on_flow_pointer_up(move |flow_id, x, y, flow_h| {
                let (outcome, cur_word) = {
                    let Ok(mut g) = m.lock() else { return };
                    let cur = g.word.clone();
                    let HoverCardMeta { flows, sel, .. } = &mut *g;
                    (
                        handle_flow_up(flows, sel, flow_id, x as f64, y as f64, flow_h as f64),
                        cur,
                    )
                };
                if let Some(w) = weak.upgrade() {
                    match outcome {
                        FlowUpOutcome::None => {}
                        FlowUpOutcome::Clear => clear_hover_selection_ui(&w),
                        FlowUpOutcome::Select(fid, lo, hi) => {
                            tg.fetch_add(1, Ordering::SeqCst);
                            sync_hover_selection_ui(&w, fid, lo, hi);
                        }
                        FlowUpOutcome::Lookup(candidate) => {
                            clear_hover_selection_ui(&w);
                            if !cur_word.trim().eq_ignore_ascii_case(&candidate) {
                                controller::hover_lookup_word(&ctx_c, candidate);
                            }
                        }
                    }
                }
                pointer.resume_leave_timer(&ctx_c);
            });
        }
        {
            let m = Arc::clone(&meta);
            let weak = win.as_weak();
            let pointer = ctrl.clone();
            let ctx_c = Arc::clone(&ctx);
            win.on_flow_pointer_cancel(move || {
                let restore = {
                    let Ok(mut g) = m.lock() else { return };
                    handle_flow_cancel(&mut g.sel)
                };
                if let Some(w) = weak.upgrade() {
                    match restore {
                        Some((fid, lo, hi)) => sync_hover_selection_ui(&w, fid, lo, hi),
                        None => clear_hover_selection_ui(&w),
                    }
                }
                pointer.resume_leave_timer(&ctx_c);
            });
        }
        {
            let ctx_c = Arc::clone(&ctx);
            let tg = Arc::clone(&timer_gen);
            win.on_close_requested(move || {
                tg.fetch_add(1, Ordering::SeqCst);
                controller::hide_window(&ctx_c, WindowId::Hover);
            });
        }
        {
            let ctx_c = Arc::clone(&ctx);
            win.on_authorize_clicked(move || {
                let ctx_run = Arc::clone(&ctx_c);
                hoverdict_core::runtime::spawn(async move {
                    let _ = controller::authorize_screencast(&ctx_run).await;
                });
            });
        }
        {
            let ctx_c = Arc::clone(&ctx);
            let m = Arc::clone(&meta);
            let weak = win.as_weak();
            win.on_star_clicked(move || {
                let (word, phonetic, meaning, lang) = match m.lock() {
                    Ok(g) => (
                        g.word.clone(),
                        g.phonetic.clone(),
                        g.meaning.clone(),
                        g.lang.clone(),
                    ),
                    Err(_) => return,
                };
                if word.is_empty() {
                    return;
                }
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
            let ctx_c = Arc::clone(&ctx);
            let m = Arc::clone(&meta);
            win.on_speak_clicked(move || {
                if let Ok(g) = m.lock() {
                    if !g.word.is_empty() {
                        controller::speak_text(
                            &ctx_c,
                            g.word.clone(),
                            g.lang.clone(),
                            g.audio_url.clone(),
                        );
                    }
                }
            });
        }
        win.on_copy_word(|word| {
            let text = word.trim();
            if !text.is_empty() {
                controller::copy_text(text.to_owned());
            }
        });
        {
            let ctx_c = Arc::clone(&ctx);
            let m = Arc::clone(&meta);
            win.on_open_in_mini_clicked(move || {
                let word = m.lock().map(|g| g.word.clone()).unwrap_or_default();
                if !word.is_empty() {
                    controller::open_window(&ctx_c, WindowId::Mini, Some(word));
                    controller::hide_window(&ctx_c, WindowId::Hover);
                }
            });
        }
        {
            let ctx_c = Arc::clone(&ctx);
            win.on_lookup_word_submitted(move |w| {
                controller::hover_lookup_word(&ctx_c, w.to_string());
            });
        }
        {
            let ctx_c = Arc::clone(&ctx);
            win.on_height_changed(move |h| {
                let logical_h = (h.round() as u32).clamp(44, 380);
                ctx_c.ui.resize_hover_height(logical_h);
            });
        }
        {
            let weak = win.as_weak();
            let tg = Arc::clone(&timer_gen);
            let ctx_c = Arc::clone(&ctx);
            win.on_activate_for_edit(move || {
                tg.fetch_add(1, Ordering::SeqCst);
                controller::mark_internal_click(&ctx_c, "hover");
                controller::set_hover_editing(&ctx_c, true);
                if let Some(w) = weak.upgrade() {
                    // Use `is_overlay = true` so `WS_EX_NOACTIVATE` / X11 `TOOLTIP` is cleared while inline editing.
                    crate::win_native::configure_popup_window(w.window(), true);
                    crate::win_native::force_activate_overlay(w.window());
                    #[cfg(target_os = "linux")]
                    crate::win_native::apply_rounded_region(w.window(), 12.0, 2.0);
                    w.invoke_clear_word_selection();
                    let weak_c = weak.clone();
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(w) = weak_c.upgrade() {
                            w.invoke_clear_word_selection();
                        }
                    });
                    w.window().request_redraw();
                }
            });
        }
        {
            let ctx_c = Arc::clone(&ctx);
            let weak = win.as_weak();
            let pointer = ctrl.clone();
            win.on_editing_ended(move || {
                controller::mark_internal_click(&ctx_c, "hover");
                controller::set_hover_editing(&ctx_c, false);
                pointer.resume_leave_timer(&ctx_c);
                if let Some(w) = weak.upgrade() {
                    crate::win_native::configure_popup_window(w.window(), false);
                }
            });
        }

        ctrl
    }

    pub fn apply_state(
        &self,
        win: &HoverWindow,
        ctx: &Arc<AppContext>,
        payload: HoverStatePayload,
    ) {
        self.timer_gen.fetch_add(1, Ordering::SeqCst);
        if let Ok(mut g) = self.meta.lock() {
            g.sel.clear_all();
        }
        clear_hover_selection_ui(win);

        match payload {
            HoverStatePayload::Focusing => {
                if let Ok(mut g) = self.meta.lock() {
                    g.state_kind = 0;
                }
                win.set_card_state(0);
                request_hover_fit(win, ctx);
            }
            HoverStatePayload::NeedAuth { title, message } => {
                if let Ok(mut g) = self.meta.lock() {
                    g.state_kind = 1;
                }
                win.set_status_title(
                    title
                        .unwrap_or_else(|| "需要静默截屏权限".into())
                        .into(),
                );
                win.set_status_message(
                    message
                        .unwrap_or_else(|| "授权后即可使用鼠标悬停取词功能".into())
                        .into(),
                );
                win.set_card_state(1);
                request_hover_fit(win, ctx);
            }
            HoverStatePayload::Miss { message } => {
                if let Ok(mut g) = self.meta.lock() {
                    g.state_kind = 2;
                }
                win.set_status_message(message.unwrap_or_else(|| "未识别到单词".into()).into());
                win.set_card_state(2);
                request_hover_fit(win, ctx);
                schedule_hide(Arc::clone(ctx), Arc::clone(&self.timer_gen), 1100);
            }
            HoverStatePayload::Loading { word } => {
                if let Ok(mut g) = self.meta.lock() {
                    g.state_kind = 3;
                    g.word = word.clone();
                }
                win.set_word(SharedString::from(word.clone()));
                if !ctx.state.hover.editing.load(Ordering::SeqCst) {
                    win.set_edit_word(SharedString::from(word));
                }
                win.set_card_state(3);
                request_hover_fit(win, ctx);
                let gen = self.timer_gen.fetch_add(1, Ordering::SeqCst) + 1;
                let tg = Arc::clone(&self.timer_gen);
                let meta_t = Arc::clone(&self.meta);
                let ctx_c = Arc::clone(ctx);
                let weak = win.as_weak();
                hoverdict_core::runtime::spawn(async move {
                    tokio::time::sleep(Duration::from_secs(12)).await;
                    if tg.load(Ordering::SeqCst) == gen {
                        let _ = slint::invoke_from_event_loop(move || {
                            // A result, hide, new request, or active inline edit may have
                            // started while this callback was queued. Never clobber it.
                            if tg.load(Ordering::SeqCst) != gen
                                || ctx_c.state.hover.editing.load(Ordering::SeqCst)
                            {
                                return;
                            }
                            if let Ok(mut g) = meta_t.lock() {
                                g.state_kind = 2;
                            }
                            if let Some(w) = weak.upgrade() {
                                w.set_status_message("查询超时，请重试".into());
                                w.set_card_state(2);
                                request_hover_fit(&w, &ctx_c);
                                schedule_hide(ctx_c, tg, 1400);
                            }
                        });
                    }
                });
            }
            HoverStatePayload::Result {
                word,
                corrected_from,
                result,
            } => {
                let result = *result;
                let phonetics_line = result
                    .phonetics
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
                    .join("  ");
                let audio_url = result
                    .phonetics
                    .iter()
                    .find(|p| !p.audio_url.is_empty())
                    .map(|p| p.audio_url.clone());

                let font_px = (ctx.state.config_snapshot().font_size as f64).clamp(12.0, 20.0);
                let def_px = (font_px - 1.0).max(11.0);
                // HoverWindow width=320px, card inset=4px, horizontal padding=22px -> 294px inner width.
                let def_units = (294.0 * 0.95 / def_px).clamp(12.0, 48.0);
                let mut new_flows: HashMap<i32, FlowMeta> = HashMap::new();

                let mut has_more = result.parts.len() > 3;
                let parts_vec: Vec<PartItem> = result
                    .parts
                    .iter()
                    .take(3)
                    .enumerate()
                    .map(|(p_idx, p)| {
                        let extra = p.means.len() > 3;
                        if extra {
                            has_more = true;
                        }
                        let mut means_slice: Vec<String> = p.means.iter().take(3).cloned().collect();
                        if extra {
                            if let Some(last) = means_slice.last_mut() {
                                last.push('…');
                            }
                        }
                        let fid = 10 + p_idx as i32;
                        let (rows, fmeta) =
                            tokenize_glosses_to_rows(&p.pos, &means_slice, def_units, def_px);
                        new_flows.insert(fid, fmeta);
                        PartItem {
                            flow_id: fid,
                            token_rows: rows,
                        }
                    })
                    .collect();

                let (text_flow_id, text_rows) =
                    if parts_vec.is_empty() && !result.translated_text.trim().is_empty() {
                        let fid = 1;
                        let (rows, fmeta) =
                            tokenize_text_to_rows(result.translated_text.trim(), def_units, def_px);
                        new_flows.insert(fid, fmeta);
                        (fid, rows)
                    } else {
                        (-1, ModelRc::default())
                    };

                let meaning_summary = crate::mini::extract_result_text(&result);

                let lang = if result.detected_lang.is_empty() {
                    "en".to_string()
                } else {
                    result.detected_lang.clone()
                };

                if let Ok(mut g) = self.meta.lock() {
                    g.state_kind = 4;
                    g.word = word.clone();
                    g.phonetic = phonetics_line.clone();
                    g.meaning = meaning_summary;
                    g.lang = lang;
                    g.audio_url = audio_url;
                    g.flows = new_flows;
                    g.sel.clear_all();
                }

                win.set_word(SharedString::from(word.clone()));
                if !ctx.state.hover.editing.load(Ordering::SeqCst) {
                    win.set_edit_word(SharedString::from(word.clone()));
                }
                win.set_corrected_from(corrected_from.unwrap_or_default().into());
                win.set_service_name(result.service_name.into());
                win.set_phonetics_line(phonetics_line.into());
                win.set_error_text(result.error.unwrap_or_default().into());
                win.set_text_flow_id(text_flow_id);
                win.set_text_rows(text_rows);
                win.set_parts(ModelRc::from(Rc::new(VecModel::from(parts_vec))));
                win.set_has_more_hint(has_more);
                win.set_card_state(4);
                request_hover_fit(win, ctx);

                if !self.hovered.load(Ordering::SeqCst)
                    && !ctx.state.hover.editing.load(Ordering::SeqCst)
                {
                    let ms = ctx
                        .state
                        .config_snapshot()
                        .hover_auto_hide_ms
                        .clamp(800, 30_000);
                    schedule_hide(Arc::clone(ctx), Arc::clone(&self.timer_gen), ms);
                }

                let weak = win.as_weak();
                let word_cmp = word.clone();
                hoverdict_core::runtime::spawn(async move {
                    let saved = controller::is_vocab_saved(word).await;
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(w) = weak.upgrade() {
                            if w.get_word().as_str() == word_cmp {
                                w.set_starred(saved);
                            }
                        }
                    });
                });
            }
        }
    }

    pub fn reset_pointer(&self, ctx: &Arc<AppContext>) {
        self.timer_gen.fetch_add(1, Ordering::SeqCst);
        self.hovered.store(false, Ordering::SeqCst);
        controller::set_hover_card_hovered(ctx, false);
        if let Ok(mut meta) = self.meta.lock() {
            meta.sel.clear_all();
            meta.state_kind = 0;
        }
    }

    /// Release retained dictionary models, token hit-test tables, and strings once `HoverWindow`
    /// is actually hidden so idle memory drops cleanly while keeping the reusable window alive.
    pub fn clear_hidden_models(&self, win: &HoverWindow) {
        if let Ok(mut g) = self.meta.lock() {
            g.word.clear();
            g.phonetic.clear();
            g.meaning.clear();
            g.lang.clear();
            g.audio_url = None;
            g.state_kind = 0;
            g.flows.clear();
            g.sel.clear_all();
        }
        clear_hover_selection_ui(win);
        win.set_card_state(0);
        win.set_word(SharedString::default());
        win.set_edit_word(SharedString::default());
        win.set_corrected_from(SharedString::default());
        win.set_service_name(SharedString::default());
        win.set_phonetics_line(SharedString::default());
        win.set_error_text(SharedString::default());
        win.set_has_more_hint(false);
        win.set_text_flow_id(-1);
        win.set_parts(ModelRc::from(Rc::new(VecModel::<PartItem>::default())));
        win.set_text_rows(ModelRc::default());
    }

    pub fn set_hovered(&self, ctx: &Arc<AppContext>, is_hov: bool) {
        let prev = self.hovered.swap(is_hov, Ordering::SeqCst);
        if prev == is_hov {
            return;
        }
        controller::set_hover_card_hovered(ctx, is_hov);
        let state_kind = self.meta.lock().map(|g| g.state_kind).unwrap_or(0);
        if is_hov {
            if state_kind != 3 {
                self.timer_gen.fetch_add(1, Ordering::SeqCst);
            }
        } else {
            self.resume_leave_timer(ctx);
        }
    }

    fn resume_leave_timer(&self, ctx: &Arc<AppContext>) {
        let editing = ctx.state.hover.editing.load(Ordering::SeqCst);
        let eligible = self.meta.lock().is_ok_and(|m| {
            can_hide_on_leave(m.state_kind, editing, m.sel.dragging_flow_id.is_some())
        });
        if eligible && !self.hovered.load(Ordering::SeqCst) {
            let ms = ctx
                .state
                .config_snapshot()
                .hover_auto_hide_ms
                .clamp(800, 30_000)
                .min(1200);
            schedule_hide(Arc::clone(ctx), Arc::clone(&self.timer_gen), ms);
        }
    }

    pub fn refresh_star(&self, win: &HoverWindow) {
        let word = self.meta.lock().map(|g| g.word.clone()).unwrap_or_default();
        if word.is_empty() {
            return;
        }
        let weak = win.as_weak();
        let word_cmp = word.clone();
        hoverdict_core::runtime::spawn(async move {
            let saved = controller::is_vocab_saved(word).await;
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(w) = weak.upgrade() {
                    if w.get_word().as_str() == word_cmp {
                        w.set_starred(saved);
                    }
                }
            });
        });
    }

    pub fn on_hover_release(&self, ctx: &Arc<AppContext>) {
        if self.hovered.load(Ordering::SeqCst) || ctx.state.hover.editing.load(Ordering::SeqCst) {
            return;
        }
        let state_kind = self.meta.lock().map(|g| g.state_kind).unwrap_or(0);
        if matches!(state_kind, 0 | 1 | 3) {
            return;
        }
        let ms = ctx
            .state
            .config_snapshot()
            .hover_auto_hide_ms
            .clamp(800, 30_000);
        schedule_hide(Arc::clone(ctx), Arc::clone(&self.timer_gen), ms);
    }
}

fn sync_hover_selection_ui(win: &HoverWindow, flow_id: i32, lo: i32, hi: i32) {
    win.set_selected_flow_id(flow_id);
    win.set_selection_start(lo);
    win.set_selection_end(hi);
}

fn clear_hover_selection_ui(win: &HoverWindow) {
    win.set_selected_flow_id(-1);
    win.set_selection_start(-1);
    win.set_selection_end(-1);
}

fn request_hover_fit(win: &HoverWindow, ctx: &Arc<AppContext>) {
    let h_now = (win.get_desired_height().round() as u32).clamp(44, 380);
    ctx.ui.resize_hover_height(h_now);
    let weak = win.as_weak();
    let ctx_c = Arc::clone(ctx);
    let _ = slint::invoke_from_event_loop(move || {
        if let Some(w) = weak.upgrade() {
            let h = (w.get_desired_height().round() as u32).clamp(44, 380);
            if h != h_now {
                ctx_c.ui.resize_hover_height(h);
            }
        }
    });
}

fn hide_is_current(timer: u64, request: u64, current_timer: u64, current_request: u64, editing: bool) -> bool {
    timer == current_timer && request == current_request && !editing
}

#[test]
fn pending_hide_cannot_close_a_new_card_or_an_editor() {
    assert!(hide_is_current(3, 7, 3, 7, false));
    assert!(!hide_is_current(3, 7, 4, 7, false));
    assert!(!hide_is_current(3, 7, 3, 8, false));
    assert!(!hide_is_current(3, 7, 3, 7, true));
}

fn schedule_hide(ctx: Arc<AppContext>, timer_gen: Arc<AtomicU64>, ms: u64) {
    let gen = timer_gen.fetch_add(1, Ordering::SeqCst) + 1;
    let request = ctx.state.hover.seq.load(Ordering::SeqCst);
    // All callers run on the Slint thread. Check and hide in the same turn,
    // without posting a second, unconditional hide behind a new show event.
    slint::Timer::single_shot(Duration::from_millis(ms), move || {
        if hide_is_current(
            gen, request, timer_gen.load(Ordering::SeqCst),
            ctx.state.hover.seq.load(Ordering::SeqCst),
            ctx.state.hover.editing.load(Ordering::SeqCst),
        ) {
            crate::host::hide_hover_on_ui_thread(request);
        }
    });
}
