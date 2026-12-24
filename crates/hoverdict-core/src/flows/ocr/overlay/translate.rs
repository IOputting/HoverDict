//! Overlay translation formatting and fastest-service racing.

use std::time::Duration;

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

fn format_translation_text(source: &str, res: &crate::services::TranslationResult) -> Option<String> {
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

pub(super) async fn translate_fastest_race(
    engine: std::sync::Arc<crate::services::ServiceEngine>,
    cfg: std::sync::Arc<crate::core::config::AppConfig>,
    seq: u64,
    text: String,
    from_lang: String,
    target: String,
    expected_lines: Option<usize>,
) -> (String, Option<String>) {
    let candidates = select_overlay_candidates(&cfg, &text);
    if candidates.is_empty() {
        let msg = "未启用翻译服务，请在设置中开启".to_string();
        return (msg.clone(), Some(msg));
    }

    let (tx, mut rx) =
        tokio::sync::mpsc::channel::<Result<String, String>>(candidates.len().max(1));
    let total = candidates.len();
    let mut handles: Vec<tokio::task::JoinHandle<()>> = Vec::with_capacity(total);
    for sid in candidates {
        let eng = engine.clone();
        let c = cfg.clone();
        let t = text.clone();
        let src_lang = from_lang.clone();
        let tgt = target.clone();
        let tx_c = tx.clone();
        handles.push(crate::runtime::spawn(async move {
            let res = eng
                .translate_one(seq, &sid, &c, &t, &src_lang, &tgt, false, |_| {})
                .await;
            let msg = match format_translation_text(&t, &res) {
                Some(ok) => Ok(ok),
                None => Err(res.error.unwrap_or_else(|| "翻译失败".into())),
            };
            let _ = tx_c.send(msg).await;
        }));
    }
    drop(tx);

    let deadline = tokio::time::Instant::now() + Duration::from_secs(12);
    let mut last_err: Option<String> = None;
    for _ in 0..total {
        match tokio::time::timeout_at(deadline, rx.recv()).await {
            Ok(Some(Ok(translated))) => {
                if response_matches_expected_lines(&translated, expected_lines) {
                    for h in handles {
                        h.abort();
                    }
                    return (translated, None);
                }
                last_err = Some("批量翻译行数不匹配".into());
            }
            Ok(Some(Err(e))) => last_err = Some(e),
            _ => break,
        }
    }
    for h in handles {
        h.abort();
    }
    (
        last_err.clone().unwrap_or_else(|| "翻译超时".into()),
        last_err.or_else(|| Some("翻译超时".into())),
    )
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
}
