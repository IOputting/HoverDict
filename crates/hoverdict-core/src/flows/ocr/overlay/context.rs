//! Context translation keeps the source rectangles immutable. Only a completely
//! validated response can be distributed across the original fragment indices.
use super::{select_overlay_candidates, BatchGroup, Work};
use crate::core::config::AppConfig;
use crate::platform::ocr::ppocr::formula::Region;
use regex::Regex;
use std::collections::HashMap;
use std::sync::LazyLock;

static TERM: LazyLock<Regex> = LazyLock::new(|| Regex::new(
    r"0[xX][0-9a-fA-F]+|[+\-−]?[0-9]+(?:\.[0-9]+)?[ \t]*(?:[kKMGm]?Hz|dBm|dB|[μµmunpkM]?[VAFΩW]|[μµmun]?s|°C)|[A-Z]{2,}[0-9]{2,}[A-Z0-9]*|[vV][0-9]+\.[0-9]+(?:\.[0-9]+)*|saveconfig"
).unwrap());
static MARKER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\{\s*\{\s*HD\s*[0-9]+\s*\}\s*\}").unwrap()
});

fn terms(text: &str) -> impl Iterator<Item = regex::Match<'_>> {
    TERM.find_iter(text).filter(move |m| {
        !text[..m.start()].ends_with(|c: char| c.is_ascii_alphanumeric())
            && !text[m.end()..].starts_with(|c: char| c.is_ascii_alphabetic())
    })
}

pub(super) fn starts_with_term(text: &str) -> bool {
    terms(text).next().is_some_and(|m| m.start() == 0)
}

pub(super) fn parameter_only(text: &str) -> bool {
    let mut pos = 0;
    for m in terms(text) {
        if text[pos..m.start()].chars().any(char::is_alphabetic) {
            return false;
        }
        pos = m.end();
    }
    pos > 0 && !text[pos..].chars().any(char::is_alphabetic)
}

pub(super) fn encode_tagged_batch(items: &[&str]) -> String {
    let mut out = String::new();
    for (i, item) in items.iter().enumerate() {
        if i > 0 {
            out.push('\n');
        }
        out.push_str(&format!("{{{{HD{}}}}} {}", i + 1, item));
    }
    out
}

/// Strictly decode a `{{HD1}} ... {{HDN}}` tagged batch reply.
/// Rejects missing, duplicated, out-of-order, or extra markers, stray preamble prose,
/// empty items, or residual braces so a misaligned batch can never overwrite screen blocks
/// or pollute the cache.
pub(super) fn decode_tagged_batch(reply: &str, count: usize) -> Option<Vec<String>> {
    if count < 2 {
        return None;
    }
    let matches: Vec<regex::Match<'_>> = MARKER.find_iter(reply).collect();
    if matches.len() != count {
        return None;
    }
    if !reply[..matches[0].start()].trim().is_empty() {
        return None;
    }
    let mut out = Vec::with_capacity(count);
    for (i, m) in matches.iter().enumerate() {
        let number: String = m.as_str().chars().filter(char::is_ascii_digit).collect();
        if number != (i + 1).to_string() {
            return None;
        }
        let end = matches
            .get(i + 1)
            .map(|next| next.start())
            .unwrap_or(reply.len());
        let seg = reply[m.end()..end].trim();
        if seg.is_empty() || seg.contains("{{") || seg.contains("}}") {
            return None;
        }
        out.push(seg.to_string());
    }
    Some(out)
}

#[derive(Default, serde::Serialize)]
pub(super) struct Plan {
    pub query: String,
    // None denotes a fixed formula, Some restores an exact technical literal.
    replacements: Vec<Option<String>>,
}

impl Plan {
    pub(super) fn cache_key(&self) -> String {
        // Include both positional anchors and exact literals, even when the
        // service sees the same masked sentence for different measurements.
        serde_json::to_string(self).expect("plan contains only strings and optional strings")
    }

    pub(super) fn for_text(text: &str) -> Option<Self> {
        if text.contains("{{") || terms(text).next().is_none() {
            return None;
        }
        let mut plan = Self::default();
        plan.append(text);
        Some(plan)
    }

    fn mark(&mut self, value: Option<String>) {
        self.replacements.push(value);
        self.query.push_str(&format!("{{{{HD{}}}}}", self.replacements.len()));
    }

    fn append(&mut self, text: &str) {
        if !self.query.is_empty() {
            self.mark(None);
        }
        let mut pos = 0;
        for m in terms(text) {
            self.query.push_str(&text[pos..m.start()]);
            self.mark(Some(m.as_str().to_string()));
            pos = m.end();
        }
        self.query.push_str(&text[pos..]);
    }

    pub fn restore(&self, reply: &str) -> Option<Vec<String>> {
        let mut parts = Vec::new();
        let mut current = String::new();
        let mut pos = 0;
        // Restored units (MHz, dBm, ...) do not count as translated prose.
        let mut has_prose = false;
        let mut markers = MARKER.find_iter(reply);
        for (i, replacement) in self.replacements.iter().enumerate() {
            let m = markers.next()?;
            let number: String = m.as_str().chars().filter(char::is_ascii_digit).collect();
            if number != (i + 1).to_string() {
                return None;
            }
            let span = &reply[pos..m.start()];
            has_prose |= span.chars().any(char::is_alphabetic);
            current.push_str(span);
            if let Some(term) = replacement {
                current.push_str(term);
            } else {
                if !has_prose {
                    return None;
                }
                has_prose = false;
                parts.push(current.trim().to_owned());
                current.clear();
            }
            pos = m.end();
        }
        if !has_prose && !reply[pos..].chars().any(char::is_alphabetic) {
            return None;
        }
        current.push_str(&reply[pos..]);
        parts.push(current.trim().to_owned());
        if markers.next().is_some() || parts.iter().any(|s| {
            s.contains("{{") || s.contains("}}")
        }) {
            return None;
        }
        Some(parts)
    }
}

fn linked(a: [i32; 4], b: [i32; 4], formulas: &[&Region]) -> bool {
    let [x, y, w, h] = a;
    let [u, v, _, k] = b;
    if u <= x + w || (y + h).min(v + k) - y.max(v) < h.min(k) / 2 {
        return false;
    }
    let mut between = formulas.iter().filter(|r| {
        r.inline && r.left >= x + w && r.right <= u
            && r.top < (y + h).min(v + k) && r.bottom > y.max(v)
    });
    let Some(r) = between.next() else { return false };
    between.next().is_none() && r.left - x - w <= h * 2 && u - r.right <= k * 2
}

pub(super) fn prepare(
    work: &mut Vec<Work>, rects: &[[i32; 4]], formulas: &[Region], cfg: &AppConfig,
) -> Vec<BatchGroup> {
    let mut batches: Vec<BatchGroup> = Vec::new();
    let mut by_plan = HashMap::<_, usize>::new();
    let inline: Vec<_> = formulas.iter().filter(|r| r.inline).collect();
    // Index only formulas that could follow this block on the same row.
    let neighbors: Vec<Vec<_>> = rects.iter().map(|&[x, y, w, h]| {
        inline.iter().copied().filter(|r| {
            r.top < y + h && r.bottom > y && r.left >= x + w
        }).collect()
    }).collect();
    let mut used = vec![false; work.len()];
    let mut order: Vec<_> = (0..work.len()).collect();
    order.sort_by_key(|&i| rects[i][0]);
    for &i in &order {
        if used[i] || work[i].1.contains("{{") {
            continue;
        }
        let (_, text, from, target, _) = &work[i];
        let mut chain = vec![i];
        let mut tail = i;
        if work[i].4 == 1 && !neighbors[i].is_empty() {
            for &j in &order {
                if neighbors[tail].is_empty() {
                    break;
                }
                if used[j] || work[j].4 != 1 || work[j].2 != *from || work[j].3 != *target
                    || work[j].1.contains("{{") || rects[j][0] <= rects[tail][0]
                {
                    continue;
                }
                if linked(rects[tail], rects[j], &neighbors[tail]) {
                    chain.push(j);
                    tail = j;
                }
            }
        }
        if chain.len() == 1 && terms(text).next().is_none() {
            continue;
        }
        let mut plan = Plan::default();
        let mut items = Vec::new();
        for j in chain {
            used[j] = true;
            plan.append(&work[j].1);
            items.push((vec![j], work[j].1.clone()));
        }
        let key = (from.as_str(), target.as_str(), plan.cache_key());
        if let Some(&index) = by_plan.get(&key) {
            for ((indices, _), (more, _)) in batches[index].items.iter_mut().zip(items) {
                indices.extend(more);
            }
            continue;
        }
        by_plan.insert(key, batches.len());
        batches.push(BatchGroup {
            from_lang: from.clone(),
            target: target.clone(),
            candidates: select_overlay_candidates(cfg, &plan.query),
            items,
            plan: Some(plan),
        });
    }
    work.retain(|item| !used[item.0]);
    batches
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sentence_is_split_only_after_all_markers_validate() {
        let mut p = Plan::default();
        p.append("设参数");
        p.append("已知，且满足");
        p.append("，求对应的解。");
        assert_eq!(p.query, "设参数{{HD1}}已知，且满足{{HD2}}，求对应的解。");
        assert_eq!(p.restore("Given {{ HD1 }} satisfying {{HD2}}, solve.").unwrap(),
            ["Given", "satisfying", ", solve."]);
        for bad in ["A {{HD1}} B", "A {{HD2}} B {{HD1}} C", "A {{HD1}} B {{HD1}} C",
            "A {{HD1}} {{HD2}} C", "A {{HD1}} B {{HD2}} C {{HD3}}"] {
            assert!(p.restore(bad).is_none());
        }
    }

    #[test]
    fn engineering_literals_round_trip_and_standalone_values_are_skipped() {
        assert!(parameter_only("100.000 MHz -0.8 dB"));
        assert!(parameter_only("230.000MHz +0.5dB"));
        assert!(!parameter_only("设置为 100 MHz"));
        assert!(!parameter_only("2 minutes"));
        let mut p = Plan::default();
        p.append("设置为-35 dBm");
        assert!(p.restore("{{HD1}}").is_none());
        assert_eq!(p.restore("Set to {{HD1}}").unwrap(), ["Set to -35 dBm"]);
    }

    #[test]
    fn repeated_contexts_fan_out_only_for_identical_literals() {
        let mut work = ["Set 10 MHz", "Set 20 MHz", "Set 10 MHz"].iter()
            .enumerate().map(|(i, s)| (i, s.to_string(), "en".into(), "zh".into(), 1))
            .collect();
        let batches = prepare(&mut work, &[[0, 0, 50, 15]; 3], &[], &AppConfig::default());
        assert!(work.is_empty());
        assert_eq!(batches.len(), 2);
        assert_eq!(batches[0].items[0].0, [0, 2]);
        assert_eq!(batches[1].items[0].0, [1]);
    }

    #[test]
    fn prepare_maps_a_real_two_formula_row_before_duplicate_lookup() {
        let rects = [[43, 100, 52, 17], [129, 100, 104, 17], [345, 100, 112, 17], [40, 200, 55, 17]];
        let formulas = [
            Region { left: 96, top: 96, right: 125, bottom: 123, inline: true },
            Region { left: 233, top: 94, right: 342, bottom: 123, inline: true },
        ];
        let mut work = ["设参数", "已知，且满足", "，求对应的解。", "设参数"].iter()
            .enumerate().map(|(i, text)| (i, text.to_string(), "zh".into(), "en".into(), 1))
            .collect();
        let batches = prepare(&mut work, &rects, &formulas, &AppConfig::default());
        assert_eq!(work.len(), 1);
        assert_eq!(work[0].0, 3);
        assert_eq!(batches.len(), 1);
        let p = batches[0].plan.as_ref().unwrap();
        assert_eq!(p.query, "设参数{{HD1}}已知，且满足{{HD2}}，求对应的解。");
        assert_eq!(batches[0].items[2].0, vec![2]);
    }

    #[test]
    fn only_inline_boxes_on_the_same_baseline_connect_text() {
        let a = [0, 10, 45, 17];
        let b = [104, 10, 65, 17];
        let mut r = Region { left: 49, top: 8, right: 101, bottom: 30, inline: true };
        assert!(linked(a, b, &[&r]));
        assert!(!linked(a, [104, 40, 65, 17], &[&r]));
        r.inline = false;
        assert!(!linked(a, b, &[&r]));
    }

    #[test]
    fn tagged_batch_roundtrip_and_strict_rejection() {
        let encoded = encode_tagged_batch(&["Save", "Cancel"]);
        assert_eq!(encoded, "{{HD1}} Save\n{{HD2}} Cancel");

        assert_eq!(
            decode_tagged_batch("{{HD1}} 保存\n{{HD2}} 取消", 2).unwrap(),
            vec!["保存", "取消"]
        );
        // Works even when engine collapses newline or adds spaces inside marker
        assert_eq!(
            decode_tagged_batch("{{ HD1 }} 保存 {{HD2}} 取消", 2).unwrap(),
            vec!["保存", "取消"]
        );
        // Rejects swapped IDs, duplicate IDs, missing IDs, extra IDs, merged/empty, preamble, residual braces
        for bad in [
            "{{HD2}} 取消\n{{HD1}} 保存",
            "{{HD1}} 保存\n{{HD1}} 取消",
            "{{HD1}} 保存",
            "{{HD1}} 保存\n{{HD2}} 取消\n{{HD3}} 确定",
            "{{HD1}} \n{{HD2}} 取消",
            "Note:\n{{HD1}} 保存\n{{HD2}} 取消",
            "{{HD1}} 保存{{\n{{HD2}} 取消",
            "保存\n取消",
        ] {
            assert!(
                decode_tagged_batch(bad, 2).is_none(),
                "should reject malformed tagged batch reply: {bad:?}"
            );
        }
    }
}
