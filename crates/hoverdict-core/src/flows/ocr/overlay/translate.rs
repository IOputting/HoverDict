//! Overlay translation formatting and fastest-service racing.

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use crate::core::sync::LockExt;
use crate::core::text::is_single_word_query;
use crate::services::OverlayCandidate;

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
) -> Vec<OverlayCandidate> {
    crate::services::select_overlay_plan(cfg, is_single_word_query(text))
}

#[derive(Debug, Clone, Copy)]
struct ServiceLatency {
    ewma_ms: f64,
    consecutive_failures: u32,
    rate_limited_until: Option<Instant>,
    cooldown_epoch: u64,
}

static SERVICE_STATS: OnceLock<Mutex<HashMap<String, ServiceLatency>>> = OnceLock::new();

fn service_stats() -> &'static Mutex<HashMap<String, ServiceLatency>> {
    SERVICE_STATS.get_or_init(|| Mutex::new(HashMap::new()))
}

pub(crate) fn reset_service_stats() {
    if let Some(m) = SERVICE_STATS.get() {
        m.lock_safe().clear();
    }
}

fn is_rate_limit_error(err: &str) -> bool {
    let lower = err.to_ascii_lowercase();
    lower.contains("429")
        || lower.contains("too many")
        || lower.contains("rate limit")
        || lower.contains("limit exceeded")
        || lower.contains("54003")
        || err.contains("限流")
        || err.contains("频繁")
        || err.contains("频率")
}

/// Errors that indicate transport/auth/rate-limit/budget exhaustion across all candidates
/// rather than a batch line-formatting mismatch. Expanding a failed batch into per-item
/// requests on these errors would only multiply failing network traffic.
pub(super) fn is_non_layout_fatal_error(err: &str) -> bool {
    let lower = err.to_ascii_lowercase();
    is_rate_limit_error(err)
        || err.contains("服务限流冷却中")
        || err.contains("翻译超时")
        || err.contains("未启用")
        || err.contains("未配置")
        || err.contains("连接服务器失败")
        || lower.contains("http 401")
        || lower.contains("http 403")
        || lower.contains("unauthorized")
        || lower.contains("invalid api key")
}

fn snapshot_service_epoch(service_id: &str) -> u64 {
    service_stats()
        .lock_safe()
        .get(service_id)
        .map(|st| st.cooldown_epoch)
        .unwrap_or(0)
}

fn is_service_cooling_down(service_id: &str, now: Instant) -> bool {
    service_stats()
        .lock_safe()
        .get(service_id)
        .is_some_and(|st| st.rate_limited_until.is_some_and(|until| now < until))
}

fn record_service_success(service_id: &str, elapsed_ms: u64, launch_epoch: u64) {
    let mut guard = service_stats().lock_safe();
    let sample = elapsed_ms.max(1) as f64;
    guard
        .entry(service_id.to_string())
        .and_modify(|st| {
            st.ewma_ms = st.ewma_ms * 0.7 + sample * 0.3;
            // Only clear failure streak / cooldown when no newer 429 occurred after this request launched.
            if st.cooldown_epoch == launch_epoch {
                st.consecutive_failures = 0;
                st.rate_limited_until = None;
            }
        })
        .or_insert(ServiceLatency {
            ewma_ms: sample,
            consecutive_failures: 0,
            rate_limited_until: None,
            cooldown_epoch: 0,
        });
}

fn record_service_failure(service_id: &str, err: &str) {
    let mut guard = service_stats().lock_safe();
    let rate_limited = is_rate_limit_error(err);
    let cooldown = if rate_limited {
        Some(Instant::now() + Duration::from_secs(60))
    } else {
        None
    };
    guard
        .entry(service_id.to_string())
        .and_modify(|st| {
            st.consecutive_failures = st.consecutive_failures.saturating_add(1).min(6);
            if rate_limited {
                st.cooldown_epoch = st.cooldown_epoch.wrapping_add(1);
                st.rate_limited_until = cooldown;
            }
        })
        .or_insert(ServiceLatency {
            ewma_ms: 800.0,
            consecutive_failures: 1,
            rate_limited_until: cooldown,
            cooldown_epoch: if rate_limited { 1 } else { 0 },
        });
}

/// Filter out providers currently inside their 60s HTTP 429 rate-limit cooldown and preserve
/// the user's configured priority order while demoting repeated failure streaks behind healthy backups.
fn filter_and_rank_overlay_plan(plan: &[OverlayCandidate]) -> (Vec<OverlayCandidate>, bool) {
    let now = Instant::now();
    let guard = service_stats().lock_safe();
    let mut any_cooled_down = false;
    let mut scored: Vec<(u8, usize, OverlayCandidate)> = Vec::with_capacity(plan.len());
    for (idx, cand) in plan.iter().enumerate() {
        if let Some(st) = guard.get(&cand.service_id) {
            if st.rate_limited_until.is_some_and(|until| now < until) {
                any_cooled_down = true;
                continue;
            }
            let penalty = if st.consecutive_failures >= 2 { 1 } else { 0 };
            scored.push((penalty, idx, cand.clone()));
        } else {
            scored.push((0, idx, cand.clone()));
        }
    }
    scored.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    let ranked = scored.into_iter().map(|(_, _, c)| c).collect();
    (ranked, any_cooled_down)
}

fn compute_attempt_timeout(remaining: Duration, remaining_candidates: usize) -> Duration {
    if remaining_candidates <= 1 {
        return remaining;
    }
    let slice = remaining / (remaining_candidates as u32);
    slice
        .clamp(Duration::from_millis(4500), Duration::from_millis(8000))
        .min(remaining)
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
    preselected_candidates: Option<Vec<OverlayCandidate>>,
    page_deadline: tokio::time::Instant,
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

    let context = match &expected {
        Expected::Context(plan) => Some(plan.cache_key()),
        _ => None,
    };
    let context_key = |sid: &str, plan: &str| {
        crate::services::ServiceEngine::context_key(&cfg, sid, plan, &from_lang, &target)
    };
    // Allow zero-network context cache hits even if a provider is currently in 429 cooldown.
    if let Some(plan) = &context {
        for cand in &raw_candidates {
            if let Some(text) = state.engine.cached_context(&context_key(&cand.service_id, plan)) {
                if expected.accepts(&text) {
                    return RaceOutcome {
                        text,
                        error: None,
                        service_id: Some(cand.service_id.clone()),
                    };
                }
            }
        }
    }

    let now_async = tokio::time::Instant::now();
    if now_async >= page_deadline {
        return RaceOutcome {
            text: String::new(),
            error: Some("翻译超时".into()),
            service_id: None,
        };
    }

    let (candidates, any_cooled_down) = filter_and_rank_overlay_plan(&raw_candidates);
    if candidates.is_empty() {
        let msg = if any_cooled_down {
            "服务限流冷却中，请稍后重试"
        } else {
            "未启用支持自动翻译的服务，请在设置中开启"
        };
        return RaceOutcome {
            text: String::new(),
            error: Some(msg.into()),
            service_id: None,
        };
    }

    let solo_slow_service = candidates.len() == 1
        && crate::services::should_avoid_speculative_hedge(&candidates[0].service_id, &cfg);
    let call_budget = if solo_slow_service {
        Duration::from_secs(25)
    } else {
        Duration::from_secs(12)
    };
    let deadline = (now_async + call_budget).min(page_deadline);

    // (service_id, elapsed_ms, launch_epoch, was_protected, synthetic_cooldown, result)
    type TaskReply = (String, u64, u64, bool, bool, Result<String, String>);
    let (tx, mut rx) = tokio::sync::mpsc::channel::<TaskReply>(candidates.len().max(1));
    let mut handles: Vec<tokio::task::JoinHandle<()>> = Vec::with_capacity(candidates.len());
    let mut next_idx = 0usize;
    let mut in_flight = 0usize;
    let mut in_flight_protected = 0usize;
    let mut next_hedge_at = deadline;
    let mut last_err: Option<String> = if any_cooled_down {
        Some("部分服务限流冷却中".into())
    } else {
        None
    };

    let allow_concurrent = cfg.routing.overlay.concurrent;
    let explicit_concurrent = &cfg.routing.overlay.concurrent_services;
    let is_protected_cand = |sid: &str| {
        !explicit_concurrent.iter().any(|s| s == sid)
            && crate::services::should_avoid_speculative_hedge(sid, &cfg)
    };
    let permitted = |idx: usize, active: usize, active_protected: usize| {
        candidates.get(idx).is_some_and(|next| {
            if active == 0 {
                return true;
            }
            if !allow_concurrent || !next.allow_concurrent_race {
                return false;
            }
            let next_protected = is_protected_cand(&next.service_id);
            may_launch(active, active_protected > 0, next_protected)
        })
    };
    let cache_policy = expected.cache_policy();
    let launch_next = |next_idx: &mut usize,
                       in_flight: &mut usize,
                       in_flight_protected: &mut usize,
                       next_hedge_at: &mut tokio::time::Instant,
                       handles: &mut Vec<tokio::task::JoinHandle<()>>| {
        let now = tokio::time::Instant::now();
        if !permitted(*next_idx, *in_flight, *in_flight_protected)
            || now >= deadline
            || state.overlay.seq.load(Ordering::SeqCst) != seq
        {
            return;
        }
        let cand = &candidates[*next_idx];
        let sid = cand.service_id.clone();
        let protected = is_protected_cand(&sid);
        let remaining_cands = candidates.len().saturating_sub(*next_idx);
        let remaining_time = deadline.saturating_duration_since(now);
        let attempt_timeout = compute_attempt_timeout(remaining_time, remaining_cands);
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
        let reason = if attempt == 1 {
            "primary"
        } else if *in_flight > 0 {
            "parallel"
        } else {
            "fallback"
        };
        handles.push(crate::runtime::spawn(async move {
            let permit = match tokio::time::timeout_at(deadline, sem.acquire_owned()).await {
                Ok(Ok(p)) => p,
                _ => {
                    let _ = tx_c
                        .send((sid_task, 0, 0, protected, true, Err("翻译超时".into())))
                        .await;
                    return;
                }
            };
            let _permit = permit;
            if st_task.overlay.seq.load(Ordering::SeqCst) != seq {
                return;
            }
            if is_service_cooling_down(&sid_task, Instant::now()) {
                let _ = tx_c
                    .send((
                        sid_task,
                        0,
                        0,
                        protected,
                        true,
                        Err("服务限流冷却中".into()),
                    ))
                    .await;
                return;
            }
            let launch_epoch = snapshot_service_epoch(&sid_task);
            crate::core::log::info(
                "overlay",
                &format!("page={seq} attempt={attempt} service={sid_task} trigger={reason}"),
            );
            let t0 = Instant::now();
            let call_fut = eng.translate_one_with_policy(
                seq,
                &sid_task,
                &c,
                &t,
                &src_lang,
                &tgt,
                false,
                cache_policy,
                |_| {},
            );
            let msg = match tokio::time::timeout(attempt_timeout, call_fut).await {
                Ok(res) => match format_translation_text(&t, &res) {
                    Some(ok) => Ok(ok),
                    None => Err(res.error.unwrap_or_else(|| "翻译失败".into())),
                },
                Err(_) => Err("请求超时".into()),
            };
            let elapsed_ms = t0.elapsed().as_millis() as u64;
            let _ = tx_c
                .send((sid_task, elapsed_ms, launch_epoch, protected, false, msg))
                .await;
        }));
        *next_idx += 1;
        *in_flight += 1;
        if protected {
            *in_flight_protected += 1;
        }
        *next_hedge_at = if *next_idx < candidates.len() {
            tokio::time::Instant::now() + hedge_delay_for(&sid)
        } else {
            deadline
        };
    };

    // Launch the fastest-ranked candidate immediately; hedge into permitted racing candidates only
    // if it stalls past its adaptive hedge delay, and reserve fallback-only candidates for failure.
    launch_next(
        &mut next_idx,
        &mut in_flight,
        &mut in_flight_protected,
        &mut next_hedge_at,
        &mut handles,
    );

    while in_flight > 0 || next_idx < candidates.len() {
        if state.overlay.seq.load(Ordering::SeqCst) != seq {
            break;
        }
        if in_flight == 0 {
            launch_next(
                &mut next_idx,
                &mut in_flight,
                &mut in_flight_protected,
                &mut next_hedge_at,
                &mut handles,
            );
            if in_flight == 0 {
                break;
            }
        }

        let can_speculative_hedge = permitted(next_idx, in_flight, in_flight_protected);
        let cancel_tick = tokio::time::Instant::now() + Duration::from_millis(200);
        let wait_until = if can_speculative_hedge {
            deadline.min(next_hedge_at).min(cancel_tick)
        } else {
            deadline.min(cancel_tick)
        };

        match tokio::time::timeout_at(wait_until, rx.recv()).await {
            Ok(Some((sid, elapsed_ms, launch_epoch, was_protected, _synthetic, Ok(translated)))) => {
                in_flight = in_flight.saturating_sub(1);
                if was_protected {
                    in_flight_protected = in_flight_protected.saturating_sub(1);
                }
                if expected.accepts(&translated) {
                    if let Some(plan) = &context {
                        state.engine.cache_context(context_key(&sid, plan), &translated);
                    }
                    record_service_success(&sid, elapsed_ms, launch_epoch);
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
                launch_next(
                    &mut next_idx,
                    &mut in_flight,
                    &mut in_flight_protected,
                    &mut next_hedge_at,
                    &mut handles,
                );
            }
            Ok(Some((sid, _elapsed_ms, _launch_epoch, was_protected, synthetic, Err(e)))) => {
                in_flight = in_flight.saturating_sub(1);
                if was_protected {
                    in_flight_protected = in_flight_protected.saturating_sub(1);
                }
                crate::core::log::info(
                    "overlay",
                    &format!("page={seq} service={sid} retry=service_failure err={e}"),
                );
                if !synthetic {
                    record_service_failure(&sid, &e);
                }
                let label = cfg
                    .services
                    .get(&sid)
                    .map(|s| s.name.as_str())
                    .filter(|s| !s.is_empty())
                    .unwrap_or(&sid);
                last_err = Some(format!("{label}: {e}"));
                launch_next(
                    &mut next_idx,
                    &mut in_flight,
                    &mut in_flight_protected,
                    &mut next_hedge_at,
                    &mut handles,
                );
            }
            Ok(None) => break,
            Err(_) => {
                if state.overlay.seq.load(Ordering::SeqCst) != seq
                    || tokio::time::Instant::now() >= deadline
                {
                    break;
                }
                if can_speculative_hedge && tokio::time::Instant::now() >= next_hedge_at {
                    launch_next(
                        &mut next_idx,
                        &mut in_flight,
                        &mut in_flight_protected,
                        &mut next_hedge_at,
                        &mut handles,
                    );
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
    fn batch_tag_validation_rejects_merged_or_swapped_response() {
        assert!(Expected::Batch(3).accepts("{{HD1}} a\n{{HD2}} b\n{{HD3}} c"));
        assert!(Expected::Batch(3).accepts("{{HD1}} a {{HD2}} b {{HD3}} c"));
        assert!(!Expected::Batch(3).accepts("a\nb\nc"));
        assert!(!Expected::Batch(2).accepts("{{HD2}} 取消\n{{HD1}} 保存"));
        assert!(!Expected::Batch(3).accepts("merged into one line"));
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
            vec![OverlayCandidate {
                service_id: "custom_ollama".into(),
                allow_concurrent_race: false,
            }]
        );
    }

    #[test]
    fn cooldown_enforced_and_stale_success_cannot_wipe_newer_429() {
        let fast = "__test_fast_svc_o08".to_string();
        let slow = "__test_slow_svc_o08".to_string();
        let fail = "__test_fail_svc_o08".to_string();

        let ep_fail_before = snapshot_service_epoch(&fail);
        record_service_success(&slow, 900, snapshot_service_epoch(&slow));
        record_service_success(&fast, 140, snapshot_service_epoch(&fast));
        // 429 happens after an earlier request was already in flight at `ep_fail_before`.
        record_service_failure(&fail, "HTTP 429 Too Many Requests");
        assert!(is_service_cooling_down(&fail, Instant::now()));

        // Stale success from before the 429 MUST NOT clear the cooldown!
        record_service_success(&fail, 120, ep_fail_before);
        assert!(
            is_service_cooling_down(&fail, Instant::now()),
            "stale in-flight success wiped out newer 429 cooldown"
        );

        // Cooled-down provider is skipped (not merely demoted) even as single candidate.
        let (solo, skipped_solo) = filter_and_rank_overlay_plan(&[OverlayCandidate {
            service_id: fail.clone(),
            allow_concurrent_race: false,
        }]);
        assert!(solo.is_empty());
        assert!(skipped_solo);

        let plan = vec![
            OverlayCandidate { service_id: fail.clone(), allow_concurrent_race: false },
            OverlayCandidate { service_id: slow.clone(), allow_concurrent_race: false },
            OverlayCandidate { service_id: fast.clone(), allow_concurrent_race: true },
        ];
        let (ranked, skipped) = filter_and_rank_overlay_plan(&plan);
        assert!(skipped);
        let ids: Vec<&str> = ranked.iter().map(|c| c.service_id.as_str()).collect();
        assert_eq!(ids, vec![slow.as_str(), fast.as_str()]);
        assert!(hedge_delay_for(&fast) >= Duration::from_millis(250));
        assert!(hedge_delay_for(&slow) <= Duration::from_millis(650));

        // Attempt timeout leaves room for fallback when multiple candidates exist.
        let cap = compute_attempt_timeout(Duration::from_secs(12), 2);
        assert!(cap >= Duration::from_millis(4500) && cap <= Duration::from_secs(8));
        assert_eq!(
            compute_attempt_timeout(Duration::from_secs(12), 1),
            Duration::from_secs(12)
        );
    }
}
