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

pub(super) fn response_matches_expected_lines(
    translated: &str,
    expected_lines: Option<usize>,
) -> bool {
    let Some(expected) = expected_lines else {
        return true;
    };
    translated
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .count()
        == expected
}

pub(super) fn select_overlay_candidates(
    cfg: &crate::core::config::AppConfig,
    text: &str,
) -> Vec<String> {
    let is_word = is_single_word_query(text);
    let is_dict_only = |id: &str| matches!(id, "bing_dict" | "freedict");
    let is_dict_like = |id: &str| matches!(id, "bing_dict" | "freedict" | "youdao");

    let mut candidates: Vec<String> = cfg
        .service_order
        .iter()
        .filter(|id| {
            !(if is_word { is_dict_like(id) } else { is_dict_only(id) })
                && cfg
                    .services
                    .get(*id)
                    .map(|s| s.enabled && s.auto_translate)
                    .unwrap_or(false)
        })
        .take(3)
        .cloned()
        .collect();
    if candidates.is_empty() {
        candidates = cfg
            .service_order
            .iter()
            .filter(|id| {
                !is_dict_only(id)
                    && cfg
                        .services
                        .get(*id)
                        .map(|s| s.enabled && s.auto_translate)
                        .unwrap_or(false)
            })
            .take(3)
            .cloned()
            .collect();
    }
    if candidates.is_empty() {
        candidates = cfg
            .service_order
            .iter()
            .filter(|id| {
                !is_dict_only(id)
                    && cfg.services.get(*id).map(|s| s.enabled).unwrap_or(false)
            })
            .take(3)
            .cloned()
            .collect();
    }
    if candidates.is_empty() {
        candidates = cfg
            .service_order
            .iter()
            .filter(|id| {
                cfg.services
                    .get(*id)
                    .map(|s| {
                        s.enabled
                            && if is_word { s.query_word } else { s.query_sentence }
                    })
                    .unwrap_or(false)
            })
            .take(3)
            .cloned()
            .collect();
    }
    if candidates.is_empty() {
        candidates = cfg
            .service_order
            .iter()
            .filter(|id| cfg.services.get(*id).map(|s| s.enabled).unwrap_or(false))
            .take(3)
            .cloned()
            .collect();
    }
    candidates
}

#[derive(Debug, Clone, Copy)]
struct ServiceLatency {
    ewma_ms: f64,
    consecutive_failures: u32,
}

static SERVICE_STATS: OnceLock<Mutex<HashMap<String, ServiceLatency>>> = OnceLock::new();

fn service_stats() -> &'static Mutex<HashMap<String, ServiceLatency>> {
    SERVICE_STATS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn record_service_success(service_id: &str, elapsed_ms: u64) {
    let mut guard = service_stats().lock_safe();
    let sample = elapsed_ms.max(1) as f64;
    guard
        .entry(service_id.to_string())
        .and_modify(|st| {
            st.ewma_ms = st.ewma_ms * 0.7 + sample * 0.3;
            st.consecutive_failures = 0;
        })
        .or_insert(ServiceLatency {
            ewma_ms: sample,
            consecutive_failures: 0,
        });
}

fn record_service_failure(service_id: &str) {
    let mut guard = service_stats().lock_safe();
    guard
        .entry(service_id.to_string())
        .and_modify(|st| {
            st.consecutive_failures = st.consecutive_failures.saturating_add(1).min(6);
        })
        .or_insert(ServiceLatency {
            ewma_ms: 800.0,
            consecutive_failures: 1,
        });
}

fn rank_overlay_candidates(candidates: &[String]) -> Vec<String> {
    if candidates.len() <= 1 {
        return candidates.to_vec();
    }
    let guard = service_stats().lock_safe();
    let mut scored: Vec<(f64, usize, String)> = candidates
        .iter()
        .enumerate()
        .map(|(idx, sid)| {
            let score = match guard.get(sid) {
                Some(st) => st.ewma_ms + f64::from(st.consecutive_failures) * 1500.0,
                None => 600.0 + (idx as f64),
            };
            (score, idx, sid.clone())
        })
        .collect();
    scored.sort_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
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

pub(super) struct RaceOutcome {
    pub text: String,
    pub error: Option<String>,
    pub service_id: Option<String>,
}

pub(super) async fn translate_fastest_race(
    engine: std::sync::Arc<crate::services::ServiceEngine>,
    cfg: std::sync::Arc<crate::core::config::AppConfig>,
    seq: u64,
    text: String,
    from_lang: String,
    target: String,
    expected_lines: Option<usize>,
) -> RaceOutcome {
    let raw_candidates = select_overlay_candidates(&cfg, &text);
    if raw_candidates.is_empty() {
        let msg = "未启用翻译服务，请在设置中开启".to_string();
        return RaceOutcome {
            text: msg.clone(),
            error: Some(msg),
            service_id: None,
        };
    }
    let candidates = rank_overlay_candidates(&raw_candidates);

    let (tx, mut rx) =
        tokio::sync::mpsc::channel::<(String, u64, Result<String, String>)>(candidates.len().max(1));
    let mut handles: Vec<tokio::task::JoinHandle<()>> = Vec::with_capacity(candidates.len());
    let deadline = tokio::time::Instant::now() + Duration::from_secs(12);
    let mut next_idx = 0usize;
    let mut in_flight = 0usize;
    let mut next_hedge_at = deadline;
    let mut last_err: Option<String> = None;

    let launch_next = |next_idx: &mut usize,
                       in_flight: &mut usize,
                       next_hedge_at: &mut tokio::time::Instant,
                       handles: &mut Vec<tokio::task::JoinHandle<()>>| {
        if *next_idx >= candidates.len() {
            return;
        }
        let sid = candidates[*next_idx].clone();
        let eng = engine.clone();
        let c = cfg.clone();
        let t = text.clone();
        let src_lang = from_lang.clone();
        let tgt = target.clone();
        let tx_c = tx.clone();
        let sid_task = sid.clone();
        handles.push(crate::runtime::spawn(async move {
            let t0 = Instant::now();
            let res = eng
                .translate_one(seq, &sid_task, &c, &t, &src_lang, &tgt, false, |_| {})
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
    // it stalls past its adaptive hedge delay or returns an error / line-count mismatch.
    launch_next(&mut next_idx, &mut in_flight, &mut next_hedge_at, &mut handles);

    while in_flight > 0 || next_idx < candidates.len() {
        if in_flight == 0 {
            launch_next(&mut next_idx, &mut in_flight, &mut next_hedge_at, &mut handles);
        }

        let wait_until = if next_idx < candidates.len() {
            deadline.min(next_hedge_at)
        } else {
            deadline
        };

        match tokio::time::timeout_at(wait_until, rx.recv()).await {
            Ok(Some((sid, elapsed_ms, Ok(translated)))) => {
                in_flight = in_flight.saturating_sub(1);
                if response_matches_expected_lines(&translated, expected_lines) {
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
                record_service_failure(&sid);
                last_err = Some("批量翻译行数不匹配".into());
                launch_next(&mut next_idx, &mut in_flight, &mut next_hedge_at, &mut handles);
            }
            Ok(Some((sid, _elapsed_ms, Err(e)))) => {
                in_flight = in_flight.saturating_sub(1);
                record_service_failure(&sid);
                last_err = Some(e);
                launch_next(&mut next_idx, &mut in_flight, &mut next_hedge_at, &mut handles);
            }
            Ok(None) => break,
            Err(_) => {
                if tokio::time::Instant::now() >= deadline {
                    break;
                }
                launch_next(&mut next_idx, &mut in_flight, &mut next_hedge_at, &mut handles);
            }
        }
    }

    for h in handles {
        h.abort();
    }
    RaceOutcome {
        text: last_err.clone().unwrap_or_else(|| "翻译超时".into()),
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
    fn batch_line_count_validation_rejects_merged_response() {
        assert!(response_matches_expected_lines("a\nb\nc", Some(3)));
        assert!(response_matches_expected_lines("a\n\nb\n c \n", Some(3)));
        assert!(!response_matches_expected_lines("merged into one line", Some(3)));
        assert!(response_matches_expected_lines("any text", None));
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
        for (id, svc) in cfg.services.iter_mut() {
            svc.enabled = id == "ollama";
        }
        assert_eq!(
            select_overlay_candidates(&cfg, "hello world"),
            vec!["ollama".to_string()]
        );
    }

    #[test]
    fn latency_ranking_promotes_fast_service_and_demotes_failures() {
        let fast = "__test_fast_svc".to_string();
        let slow = "__test_slow_svc".to_string();
        let fail = "__test_fail_svc".to_string();
        record_service_success(&slow, 900);
        record_service_success(&fast, 140);
        record_service_failure(&fail);

        let ranked = rank_overlay_candidates(&[fail.clone(), slow.clone(), fast.clone()]);
        assert_eq!(ranked, vec![fast.clone(), slow.clone(), fail]);
        assert!(hedge_delay_for(&fast) >= Duration::from_millis(250));
        assert!(hedge_delay_for(&slow) <= Duration::from_millis(650));
    }
}
