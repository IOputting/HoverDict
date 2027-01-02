//! Overlay translation formatting and fastest-service racing.

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use crate::core::sync::LockExt;
use crate::core::text::is_single_word_query;

/// Match only genuine lowercase dictionary part-of-speech tags (e.g. `n. `, `v. `, `adj. `).
/// Never matches uppercase physical units or initials like `V. When enabled...` or `A. ...`.
pub(super) fn strip_leading_pos_tag(s: &str) -> (&str, bool) {
    let t = s.trim();
    const POS_TAGS: &[&str] = &[
        "n.", "v.", "vt.", "vi.", "adj.", "adv.", "prep.", "conj.", "pron.", "art.", "num.",
        "int.", "aux.", "abbr.", "pl.", "det.", "a.",
    ];
    for tag in POS_TAGS {
        if let Some(after) = t.strip_prefix(tag) {
            // Require whitespace or CJK immediately after the tag so words like "v.2" don't match
            let next_ok = after
                .chars()
                .next()
                .map(|c| c.is_whitespace() || !c.is_ascii_alphanumeric())
                .unwrap_or(false);
            if next_ok {
                let rest = after.trim_start();
                if !rest.is_empty() {
                    return (rest, true);
                }
            }
        }
    }
    (t, false)
}

pub(super) fn extract_concise_word_meaning(raw: &str) -> String {
    let (without_pos, _) = strip_leading_pos_tag(raw);
    for seg in without_pos.split(['\n', '；', ';', '，', ',', '、']) {
        let mut s = seg.trim();
        while s.starts_with('（') || s.starts_with('(') {
            if let Some(end) = s.find(['）', ')']) {
                s = s[end + s[end..].chars().next().map(|c| c.len_utf8()).unwrap_or(1)..].trim();
            } else {
                break;
            }
        }
        if let Some(idx) = s.find(['（', '(']) {
            let before = s[..idx].trim();
            if !before.is_empty() {
                s = before;
            }
        }
        if !s.is_empty() {
            return s.to_string();
        }
    }
    without_pos.trim().to_string()
}

/// Shared overlay output formatter for both single-item and batch translations.
/// Preserves multi-word sentences/paragraphs verbatim (never truncating prose at commas
/// or mistaking physical units like `V.` for `v.`), while still condensing single-word
/// dictionary glosses when the source is a single word.
pub(super) fn format_overlay_line(source: &str, raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if is_single_word_query(source) {
        let (_, has_pos) = strip_leading_pos_tag(trimmed);
        if has_pos {
            let concise = extract_concise_word_meaning(trimmed);
            if !concise.is_empty() {
                return concise;
            }
        }
    }
    trimmed.to_string()
}

pub(super) fn format_translation_text(
    source: &str,
    res: &crate::services::TranslationResult,
) -> Option<String> {
    if res.error.is_some() {
        return None;
    }
    if !res.translated_text.trim().is_empty() {
        let formatted = format_overlay_line(source, &res.translated_text);
        if !formatted.is_empty() {
            return Some(formatted);
        }
    }
    if !res.parts.is_empty() {
        for p in &res.parts {
            for m in &p.means {
                let first = extract_concise_word_meaning(m);
                if !first.is_empty() {
                    return Some(first);
                }
            }
        }
    }
    None
}

pub(super) fn select_overlay_candidates(
    cfg: &crate::core::config::AppConfig,
    text: &str,
) -> Vec<String> {
    crate::services::select_overlay_services(cfg, is_single_word_query(text))
}

#[derive(Debug, Clone, Copy)]
struct ServiceLatency {
    ewma_ms: f64,
    consecutive_failures: u32,
    rate_limited_until: Option<Instant>,
}

static SERVICE_STATS: OnceLock<Mutex<HashMap<String, ServiceLatency>>> = OnceLock::new();

fn service_stats() -> &'static Mutex<HashMap<String, ServiceLatency>> {
    SERVICE_STATS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn is_rate_limit_error(err: &str) -> bool {
    let lower = err.to_ascii_lowercase();
    lower.contains("429")
        || lower.contains("too many")
        || lower.contains("rate limit")
        || err.contains("限流")
        || err.contains("频繁")
}

fn record_service_success(service_id: &str, elapsed_ms: u64) {
    let mut guard = service_stats().lock_safe();
    let sample = elapsed_ms.max(1) as f64;
    guard
        .entry(service_id.to_string())
        .and_modify(|st| {
            st.ewma_ms = st.ewma_ms * 0.7 + sample * 0.3;
            st.consecutive_failures = 0;
            st.rate_limited_until = None;
        })
        .or_insert(ServiceLatency {
            ewma_ms: sample,
            consecutive_failures: 0,
            rate_limited_until: None,
        });
}

fn record_service_failure(service_id: &str, err: &str) {
    let mut guard = service_stats().lock_safe();
    let cooldown = if is_rate_limit_error(err) {
        Some(Instant::now() + Duration::from_secs(60))
    } else {
        None
    };
    guard
        .entry(service_id.to_string())
        .and_modify(|st| {
            st.consecutive_failures = st.consecutive_failures.saturating_add(1).min(6);
            if cooldown.is_some() {
                st.rate_limited_until = cooldown;
            }
        })
        .or_insert(ServiceLatency {
            ewma_ms: 800.0,
            consecutive_failures: 1,
            rate_limited_until: cooldown,
        });
}

/// Preserve the user's configured priority order while demoting any provider currently
/// in a 60s HTTP 429 rate-limit cooldown (or repeated failure streak) behind healthy backups.
fn rank_overlay_candidates(candidates: &[String]) -> Vec<String> {
    if candidates.len() <= 1 {
        return candidates.to_vec();
    }
    let now = Instant::now();
    let guard = service_stats().lock_safe();
    let mut scored: Vec<(u8, usize, String)> = candidates
        .iter()
        .enumerate()
        .map(|(idx, sid)| {
            let penalty = match guard.get(sid) {
                Some(st) if st.rate_limited_until.is_some_and(|until| now < until) => 2,
                Some(st) if st.consecutive_failures >= 2 => 1,
                _ => 0,
            };
            (penalty, idx, sid.clone())
        })
        .collect();
    scored.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    scored.into_iter().map(|(_, _, sid)| sid).collect()
}

fn hedge_delay_for(service_id: &str) -> Duration {
    let guard = service_stats().lock_safe();
    let ms = match guard.get(service_id) {
        Some(st) => (st.ewma_ms * 1.5).round().clamp(250.0, 650.0) as u64,
        None => 350,
    };
    Duration::from_millis(ms)
}

pub(super) enum Expected<'a> {
    Text,
    Batch(usize),
    Context(&'a super::context::Plan),
}

impl Expected<'_> {
    fn accepts(&self, text: &str) -> bool {
        match self {
            Self::Text => true,
            Self::Batch(n) => super::context::decode_tagged_batch(text, *n).is_some(),
            Self::Context(plan) => plan.restore(text).is_some(),
        }
    }

    fn cache_policy(&self) -> crate::services::CachePolicy {
        match self {
            Self::Text => crate::services::CachePolicy::Full,
            Self::Batch(_) | Self::Context(_) => crate::services::CachePolicy::NoFullCache,
        }
    }
}

pub(super) struct RaceOutcome {
    pub text: String,
    pub error: Option<String>,
    pub service_id: Option<String>,
}

// The timeout and failure paths share this gate. A failed free backup
// must not start a paid candidate while an earlier request is still running.
fn may_launch(in_flight: usize, protected_running: bool, protected_next: bool) -> bool {
    in_flight == 0 || (!protected_running && !protected_next)
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn translate_fastest_race(
    state: std::sync::Arc<crate::state::AppState>,
    cfg: std::sync::Arc<crate::core::config::AppConfig>,
    http_sem: std::sync::Arc<tokio::sync::Semaphore>,
    seq: u64,
    text: String,
    from_lang: String,
    target: String,
    expected: Expected<'_>,
    preselected_candidates: Option<Vec<String>>,
) -> RaceOutcome {
    use std::sync::atomic::Ordering;

    let raw_candidates = preselected_candidates
        .unwrap_or_else(|| select_overlay_candidates(&cfg, &text));
    if raw_candidates.is_empty() {
        let msg = "未启用支持自动翻译的服务，请在设置中开启".to_string();
        return RaceOutcome {
            text: String::new(),
            error: Some(msg),
            service_id: None,
        };
    }
    let candidates = rank_overlay_candidates(&raw_candidates);
    let context = match &expected {
        Expected::Context(plan) => Some(plan.cache_key()),
        _ => None,
    };
    let context_key = |sid: &str, plan: &str| {
        crate::services::ServiceEngine::context_key(&cfg, sid, plan, &from_lang, &target)
    };
    if let Some(plan) = &context {
        for sid in &candidates {
            if let Some(text) = state.engine.cached_context(&context_key(sid, plan)) {
                if expected.accepts(&text) {
                    return RaceOutcome { text, error: None, service_id: Some(sid.clone()) };
                }
            }
        }
    }

    let (tx, mut rx) =
        tokio::sync::mpsc::channel::<(String, u64, Result<String, String>)>(candidates.len().max(1));
    let mut handles: Vec<tokio::task::JoinHandle<()>> = Vec::with_capacity(candidates.len());
    let deadline = tokio::time::Instant::now() + Duration::from_secs(12);
    let mut next_idx = 0usize;
    let mut in_flight = 0usize;
    let mut next_hedge_at = deadline;
    let mut last_err: Option<String> = None;

    let allow_concurrent = cfg.routing.overlay.concurrent;
    let explicit_concurrent = &cfg.routing.overlay.concurrent_services;
    let permitted = |idx: usize, active: usize| {
        candidates.get(idx).is_some_and(|next| {
            if active == 0 {
                return true;
            }
            if !allow_concurrent {
                return false;
            }
            // If the user explicitly picked a service in `concurrent_services`, honor it;
            // otherwise keep metered/AI services protected from speculative hedging.
            let prev_protected = idx.checked_sub(1).is_some_and(|n| {
                !explicit_concurrent.contains(&candidates[n])
                    && crate::services::should_avoid_speculative_hedge(&candidates[n], &cfg)
            });
            let next_protected = !explicit_concurrent.contains(next)
                && crate::services::should_avoid_speculative_hedge(next, &cfg);
            may_launch(active, prev_protected, next_protected)
        })
    };
    let cache_policy = expected.cache_policy();
    let launch_next = |next_idx: &mut usize,
                       in_flight: &mut usize,
                       next_hedge_at: &mut tokio::time::Instant,
                       handles: &mut Vec<tokio::task::JoinHandle<()>>| {
        if !permitted(*next_idx, *in_flight)
            || tokio::time::Instant::now() >= deadline
            || state.overlay.seq.load(Ordering::SeqCst) != seq {
            return;
        }
        let sid = candidates[*next_idx].clone();
        let st_task = state.clone();
        let eng = state.engine.clone();
        let c = cfg.clone();
        let sem = http_sem.clone();
        let t = text.clone();
        let src_lang = from_lang.clone();
        let tgt = target.clone();
        let tx_c = tx.clone();
        let sid_task = sid.clone();
        let attempt = *next_idx + 1;
        let reason = if attempt == 1 { "primary" } else if *in_flight > 0 { "parallel" } else { "fallback" };
        handles.push(crate::runtime::spawn(async move {
            let Ok(_permit) = sem.acquire_owned().await else {
                return;
            };
            if st_task.overlay.seq.load(Ordering::SeqCst) != seq {
                return;
            }
            crate::core::log::info("overlay", &format!(
                "page={seq} attempt={attempt} service={sid_task} trigger={reason}"
            ));
            let t0 = Instant::now();
            let res = eng
                .translate_one_with_policy(
                    seq,
                    &sid_task,
                    &c,
                    &t,
                    &src_lang,
                    &tgt,
                    false,
                    cache_policy,
                    |_| {},
                )
                .await;
            let elapsed_ms = t0.elapsed().as_millis() as u64;
            let msg = match format_translation_text(&t, &res) {
                Some(ok) => Ok(ok),
                None => Err(res.error.unwrap_or_else(|| "翻译失败".into())),
            };
            let _ = tx_c.send((sid_task, elapsed_ms, msg)).await;
        }));
        *next_idx += 1;
        *in_flight += 1;
        *next_hedge_at = if *next_idx < candidates.len() {
            tokio::time::Instant::now() + hedge_delay_for(&sid)
        } else {
            deadline
        };
    };

    // Launch the fastest-ranked candidate immediately; hedge into backup candidates only if
    // it stalls past its adaptive hedge delay (and backup is not a metered/AI service) or fails.
    launch_next(&mut next_idx, &mut in_flight, &mut next_hedge_at, &mut handles);

    while in_flight > 0 || next_idx < candidates.len() {
        if state.overlay.seq.load(Ordering::SeqCst) != seq {
            break;
        }
        if in_flight == 0 {
            launch_next(&mut next_idx, &mut in_flight, &mut next_hedge_at, &mut handles);
            if in_flight == 0 {
                break;
            }
        }

        let can_speculative_hedge = permitted(next_idx, in_flight);
        let cancel_tick = tokio::time::Instant::now() + Duration::from_millis(200);
        let wait_until = if can_speculative_hedge {
            deadline.min(next_hedge_at).min(cancel_tick)
        } else {
            deadline.min(cancel_tick)
        };

        match tokio::time::timeout_at(wait_until, rx.recv()).await {
            Ok(Some((sid, elapsed_ms, Ok(translated)))) => {
                in_flight = in_flight.saturating_sub(1);
                if expected.accepts(&translated) {
                    if let Some(plan) = &context {
                        state.engine.cache_context(context_key(&sid, plan), &translated);
                    }
                    record_service_success(&sid, elapsed_ms);
                    for h in handles {
                        h.abort();
                    }
                    return RaceOutcome {
                        text: translated,
                        error: None,
                        service_id: Some(sid),
                    };
                }
                crate::core::log::info("overlay", &format!("page={seq} service={sid} retry=invalid_layout"));
                record_service_failure(&sid, "invalid_layout");
                let label = cfg
                    .services
                    .get(&sid)
                    .map(|s| s.name.as_str())
                    .filter(|s| !s.is_empty())
                    .unwrap_or(&sid);
                last_err = Some(format!("{label}: 译文行数或占位符不匹配"));
                launch_next(&mut next_idx, &mut in_flight, &mut next_hedge_at, &mut handles);
            }
            Ok(Some((sid, _elapsed_ms, Err(e)))) => {
                in_flight = in_flight.saturating_sub(1);
                crate::core::log::info("overlay", &format!("page={seq} service={sid} retry=service_failure err={e}"));
                record_service_failure(&sid, &e);
                let label = cfg
                    .services
                    .get(&sid)
                    .map(|s| s.name.as_str())
                    .filter(|s| !s.is_empty())
                    .unwrap_or(&sid);
                last_err = Some(format!("{label}: {e}"));
                launch_next(&mut next_idx, &mut in_flight, &mut next_hedge_at, &mut handles);
            }
            Ok(None) => break,
            Err(_) => {
                if state.overlay.seq.load(Ordering::SeqCst) != seq
                    || tokio::time::Instant::now() >= deadline
                {
                    break;
                }
                if can_speculative_hedge && tokio::time::Instant::now() >= next_hedge_at {
                    launch_next(&mut next_idx, &mut in_flight, &mut next_hedge_at, &mut handles);
                }
            }
        }
    }

    for h in handles {
        h.abort();
    }
    RaceOutcome {
        text: String::new(),
        error: last_err.or_else(|| Some("翻译超时".into())),
        service_id: None,
    }
}

pub(super) fn has_translatable_chars(s: &str) -> bool {
    s.chars().any(|c| c.is_alphabetic())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn metered_requests_never_overlap_even_after_a_quick_failure() {
        assert!(may_launch(1, false, false)); // A still running, free B starts
        assert!(!may_launch(1, false, true)); // B failed, paid C waits
        assert!(may_launch(0, false, true)); // A failed too
        assert!(!may_launch(1, true, false)); // paid C runs alone
    }

    #[test]
    fn concise_word_meaning_strips_pos_and_extra_defs() {
        assert_eq!(
            extract_concise_word_meaning(
                "n. 建议；提议；意见（suggestion 的复数）；（标牌用语）意见箱"
            ),
            "建议"
        );
        assert_eq!(extract_concise_word_meaning("adv. 容易地，轻易地"), "容易地");
        assert_eq!(extract_concise_word_meaning("v. 较高；偏高"), "较高");
        assert_eq!(extract_concise_word_meaning("（美）地铁；地下通道"), "地铁");
    }

    #[test]
    fn reject_broken_markers_before_picking_a_winner() {
        let plan = super::super::context::Plan::for_text("Set to 100 MHz").unwrap();
        let expected = Expected::Context(&plan);
        assert!(!expected.accepts("设置为"));
        assert!(!expected.accepts("{{HD1}}"));
        assert!(expected.accepts("设置为 {{HD1}}"));
    }

    #[test]
    fn batch_line_count_validation_rejects_merged_response() {
        assert!(Expected::Lines(3).accepts("a\nb\nc"));
        assert!(Expected::Lines(3).accepts("a\n\nb\n c \n"));
        assert!(!Expected::Lines(3).accepts("merged into one line"));
        assert!(Expected::Text.accepts("any text"));
    }

    #[test]
    fn overlay_formatter_preserves_auxadc_unit_prose_and_condenses_single_word() {
        let auxadc_src = "V. When enabled, the ADC is free running. SPI reads provide the latched value.";
        let auxadc_zh = "V. 启用后，ADC 自由运行。SPI 读取提供锁存值。";
        assert_eq!(format_overlay_line(auxadc_src, auxadc_zh), auxadc_zh);
        assert_eq!(format_overlay_line("offer", "n. 报价；出价"), "报价");
        assert_eq!(format_overlay_line("A. First option, with comma", "A. 第一选项，带逗号"), "A. 第一选项，带逗号");
    }

    #[test]
    fn overlay_candidates_empty_when_all_services_disabled() {
        let mut cfg = crate::core::config::AppConfig::default();
        for svc in cfg.services.values_mut() {
            svc.enabled = false;
        }
        assert!(select_overlay_candidates(&cfg, "hello world").is_empty());
        assert!(select_overlay_candidates(&cfg, "hello").is_empty());
    }

    #[test]
    fn overlay_candidates_respects_local_only_ollama() {
        let mut cfg = crate::core::config::AppConfig::default();
        for svc in cfg.services.values_mut() {
            svc.enabled = false;
        }
        cfg.services.insert(
            "custom_ollama".into(),
            crate::core::config::ServiceConfig {
                enabled: true,
                auto_translate: true,
                query_word: true,
                query_sentence: true,
                builtin: false,
                name: "Ollama".into(),
                endpoint: "http://localhost:11434/v1/chat/completions".into(),
                model: "qwen2.5:7b".into(),
                ..Default::default()
            },
        );
        cfg.service_order.push("custom_ollama".into());
        assert_eq!(
            select_overlay_candidates(&cfg, "hello world"),
            vec!["custom_ollama".to_string()]
        );
    }

    #[test]
    fn ranking_preserves_user_priority_and_demotes_rate_limited_failures() {
        let fast = "__test_fast_svc".to_string();
        let slow = "__test_slow_svc".to_string();
        let fail = "__test_fail_svc".to_string();
        record_service_success(&slow, 900);
        record_service_success(&fast, 140);
        record_service_failure(&fail, "HTTP 429 Too Many Requests");

        let ranked = rank_overlay_candidates(&[fail.clone(), slow.clone(), fast.clone()]);
        assert_eq!(ranked, vec![slow.clone(), fast.clone(), fail]);
        assert!(hedge_delay_for(&fast) >= Duration::from_millis(250));
        assert!(hedge_delay_for(&slow) <= Duration::from_millis(650));
    }
}
