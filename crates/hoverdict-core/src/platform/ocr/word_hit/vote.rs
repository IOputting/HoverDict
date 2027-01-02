//! Multi-pass OCR consensus voting and UIA-hint candidate disambiguation.

use super::super::{looks_garbled_latin, score_ocr_text};
use super::{clean_word_token, is_cjk, is_strong_hit, HoverOcrHints};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum HitTier {
    SameLine = 0,
    Near = 1,
    Inside = 2,
}

#[derive(Debug, Clone)]
pub struct HitCandidate {
    pub word: String,
    pub direct: bool,
    pub tier: HitTier,
    pub x_range: Option<(i32, i32)>,
    pub weight: i32,
    pub pass_id: u8,
}

pub(super) fn normalize_vote_key(word: &str) -> String {
    clean_word_token(word).to_lowercase()
}

pub(super) fn keys_equivalent(a: &str, b: &str) -> bool {
    if a == b {
        return true;
    }
    if !a.is_ascii() || !b.is_ascii() || a.len().min(b.len()) < 4 {
        return false;
    }
    // Treat leading 'l' vs 'i' confusion (e.g. "lnternet" vs "internet")
    if a.len() == b.len() && a[1..] == b[1..] {
        let ab = a.as_bytes()[0];
        let bb = b.as_bytes()[0];
        if (ab == b'i' && bb == b'l') || (ab == b'l' && bb == b'i') {
            return true;
        }
    }
    // Treat classic OCR glyph confusions ('0' <-> 'o', '1' <-> 'l') as the same vote bucket
    // when both tokens are predominantly alphabetic. Avoid collapsing 'rn' <-> 'm' so distinct
    // real words (e.g. "modern" vs "modem") never merge into the same vote bucket.
    let a_alpha = a.bytes().filter(|c| c.is_ascii_alphabetic()).count();
    let b_alpha = b.bytes().filter(|c| c.is_ascii_alphabetic()).count();
    let canon = |s: &str| {
        let base = s.replace('0', "o");
        if a_alpha >= 3 && b_alpha >= 3 {
            base.replace('1', "l")
        } else {
            base
        }
    };
    canon(a) == canon(b)
}

use crate::core::text::levenshtein_ascii_ci;

pub(super) fn pick_preferred_surface(current: &str, candidate: &str, cur_w: i32, cand_w: i32) -> bool {
    // Prefer leading 'I' over leading 'l' when words are otherwise identical (e.g. "Internet" > "lnternet")
    if current.len() == candidate.len()
        && current.is_ascii()
        && candidate.is_ascii()
        && current.len() >= 4
        && current[1..].eq_ignore_ascii_case(&candidate[1..])
    {
        if current.starts_with('l') && candidate.starts_with('I') {
            return true;
        }
        if current.starts_with('I') && candidate.starts_with('l') {
            return false;
        }
    }
    let cur_sc = score_ocr_text(current) + cur_w;
    let cand_sc = score_ocr_text(candidate) + cand_w;
    cand_sc > cur_sc
}

struct VoteGroup {
    key: String,
    rep: String,
    surfaces: Vec<(String, usize, i32)>,
    votes: usize,
    distinct_passes: u64,
    total_weight: i32,
    has_direct: bool,
    best_tier: HitTier,
    x_range: Option<(i32, i32)>,
}

fn merge_x_range(cur: Option<(i32, i32)>, next: Option<(i32, i32)>) -> Option<(i32, i32)> {
    match (cur, next) {
        (Some((a0, a1)), Some((b0, b1))) => Some((a0.min(b0), a1.max(b1))),
        (Some(a), None) => Some(a),
        (None, Some(b)) => Some(b),
        (None, None) => None,
    }
}

fn ranges_overlap(a: Option<(i32, i32)>, b: Option<(i32, i32)>) -> bool {
    match (a, b) {
        (Some((ax0, ax1)), Some((bx0, bx1))) => ax0 < bx1 && bx0 < ax1,
        // If either candidate has no spatial x_range (e.g. legacy caller/test), allow comparison.
        _ => true,
    }
}

fn range_covers(outer: Option<(i32, i32)>, inner: Option<(i32, i32)>) -> bool {
    match (outer, inner) {
        (Some((ox0, ox1)), Some((ix0, ix1))) => {
            ox0 <= ix0 + 4 && ox1 >= ix1 - 4 && (ox1 - ox0) >= (ix1 - ix0) + 6
        }
        _ => false,
    }
}

fn build_vote_groups(candidates: &[HitCandidate]) -> Vec<VoteGroup> {
    let mut groups: Vec<VoteGroup> = Vec::new();
    let mut next_anon_pass: u8 = 32;
    for c in candidates {
        let cleaned = clean_word_token(&c.word);
        if cleaned.is_empty() {
            continue;
        }
        let key = normalize_vote_key(&cleaned);
        if key.is_empty() {
            continue;
        }
        // pass_id == 0 means caller did not tag a pass, so treat each untagged candidate
        // as an independent pass; tagged pass_ids deduplicate multi-language hits from the same pass.
        let pid = if c.pass_id == 0 {
            let p = next_anon_pass.min(63);
            next_anon_pass = next_anon_pass.saturating_add(1).min(63);
            p
        } else {
            c.pass_id.min(31)
        };
        let pass_bit = 1u64 << pid;
        if let Some(g) = groups.iter_mut().find(|g| keys_equivalent(&g.key, &key)) {
            g.votes += 1;
            g.distinct_passes |= pass_bit;
            g.total_weight += c.weight;
            g.has_direct |= c.direct;
            if c.tier > g.best_tier {
                g.best_tier = c.tier;
            }
            g.x_range = merge_x_range(g.x_range, c.x_range);
            if let Some(sf) = g.surfaces.iter_mut().find(|(s, _, _)| s == &cleaned) {
                sf.1 += 1;
                sf.2 = sf.2.max(c.weight);
            } else {
                g.surfaces.push((cleaned, 1, c.weight));
            }
        } else {
            groups.push(VoteGroup {
                key,
                rep: cleaned.clone(),
                surfaces: vec![(cleaned, 1, c.weight)],
                votes: 1,
                distinct_passes: pass_bit,
                total_weight: c.weight,
                has_direct: c.direct,
                best_tier: c.tier,
                x_range: c.x_range,
            });
        }
    }
    // Select the cleanest, most-voted surface representation within each vote group.
    for g in &mut groups {
        let mut best_idx = 0usize;
        for i in 1..g.surfaces.len() {
            let (ref cur_s, cur_cnt, cur_w) = g.surfaces[best_idx];
            let (ref cand_s, cand_cnt, cand_w) = g.surfaces[i];
            let cur_eff_w = cur_w + (cur_cnt as i32) * 12;
            let cand_eff_w = cand_w + (cand_cnt as i32) * 12;
            if pick_preferred_surface(cur_s, cand_s, cur_eff_w, cand_eff_w) {
                best_idx = i;
            }
        }
        g.rep = g.surfaces[best_idx].0.clone();
        g.key = normalize_vote_key(&g.rep);
    }
    groups
}

/// True when `ext` is `stem + "o"` (covering OCR misreads of trailing `。` as `o`/`O`/`0`,
/// since vote keys lowercase and fold `0` -> `o`). Exempted from fragment suppression so a
/// single `"hovero"` pass cannot crush `"hover"`.
fn is_trailing_period_o_extension(stem: &str, ext: &str) -> bool {
    stem.len() >= 3
        && ext.len() == stem.len() + 1
        && stem.is_ascii()
        && ext.is_ascii()
        && ext.starts_with(stem)
        && ext.ends_with('o')
}

/// Early return only when at least 2 independent passes agree on a clean, substantial word
/// with a strict `Inside` hit and no strong conflicting competitor.
pub fn has_consensus_early_return(candidates: &[HitCandidate]) -> Option<String> {
    if candidates.len() < 2 {
        return None;
    }
    let groups = build_vote_groups(candidates);
    let (best_idx, best) = groups
        .iter()
        .enumerate()
        .max_by_key(|(_, g)| (g.best_tier, g.distinct_passes.count_ones(), g.votes, g.total_weight))?;
    let best_dp = best.distinct_passes.count_ones();
    let char_len = best.rep.chars().count();
    let substantial = best.rep.chars().any(is_cjk)
        || char_len >= 3
        || crate::core::text::is_known_tech_token(&best.rep);
    if best_dp < 2
        || best.best_tier != HitTier::Inside
        || !substantial
        || !is_strong_hit(&best.rep)
        || looks_garbled_latin(&best.rep)
    {
        return None;
    }
    // Do not early-return if another clean `Inside` candidate competes closely,
    // or if `best` is an exact trailing-`o` extension of another `Inside` stem (e.g. `hovero` vs `hover`).
    let has_strong_conflict = groups.iter().enumerate().any(|(i, other)| {
        i != best_idx
            && other.best_tier == HitTier::Inside
            && is_strong_hit(&other.rep)
            && !looks_garbled_latin(&other.rep)
            && (other.distinct_passes.count_ones() >= best_dp
                || other.total_weight > best.total_weight
                || is_trailing_period_o_extension(&other.key, &best.key)
                || is_trailing_period_o_extension(&best.key, &other.key))
    });
    if has_strong_conflict {
        return None;
    }
    // Confirm that this consensus group is also the actual final scorer's winner
    // so early return never diverges from `select_best_candidate`.
    let final_winner = select_best_candidate(candidates, &HoverOcrHints::default())?;
    if !keys_equivalent(&normalize_vote_key(&final_winner), &best.key) {
        return None;
    }
    Some(final_winner)
}

pub fn select_best_candidate(candidates: &[HitCandidate], hints: &HoverOcrHints) -> Option<String> {
    let groups = build_vote_groups(candidates);
    if groups.is_empty() {
        return None;
    }

    // Score each vote group: consensus votes + pass weights + completeness + UIA alignment - fragment penalty
    let mut scores: Vec<(i32, String)> = Vec::with_capacity(groups.len());
    for i in 0..groups.len() {
        let g = &groups[i];
        let dp = g.distinct_passes.count_ones() as i32;
        let extra_votes = (g.votes as i32 - dp).max(0);
        let mut sc: i32 = dp * 100 + extra_votes * 30 + g.total_weight;
        sc += match g.best_tier {
            HitTier::Inside => 45,
            HitTier::Near => 20,
            HitTier::SameLine => 0,
        };
        if g.has_direct && g.best_tier == HitTier::SameLine {
            sc += 10;
        }
        if is_strong_hit(&g.rep) {
            sc += 40;
        } else {
            sc -= 50;
        }
        let garbled = looks_garbled_latin(&g.rep);
        if !garbled {
            let len = g.rep.chars().count().min(24) as i32;
            sc += len * 4;
        }
        sc += score_ocr_text(&g.rep);
        // Valid CJK hits (often 1-2 chars) must not lose to longer ASCII hallucinations
        // from pure-`eng` passes, while single-char CJK stroke hallucinations must not
        // beat genuine multi-letter English words.
        if g.has_direct && g.rep.chars().any(is_cjk) {
            let cjk_cnt = g.rep.chars().filter(|&c| is_cjk(c)).count();
            sc += if cjk_cnt >= 2 { 55 } else { 25 };
        }
        if garbled {
            sc -= 140;
        }

        // Fragment suppression: if this group is a strict substring of a longer clean candidate
        // (e.g. "Ve" vs "convert", "nternet" vs "Internet"), penalize the fragment and boost the full word.
        // Never let a candidate with digits/diacritics/symbols (e.g. "Forbric0F" or "fié5modloader...")
        // suppress a clean pure-alphabetic word ("Forbric", "modloader").
        let g_pure_alpha = g.rep.chars().all(|c| c.is_ascii_alphabetic())
            || crate::core::text::is_known_tech_token(&g.rep);
        let mut is_fragment = false;
        let mut is_spatially_covered_fragment = false;
        let mut absorbs_fragment = false;
        let mut absorbed_passes = g.distinct_passes;
        for (j, other) in groups.iter().enumerate() {
            if i == j || !ranges_overlap(g.x_range, other.x_range) {
                continue;
            }
            let other_pure_alpha = other.rep.chars().all(|c| c.is_ascii_alphabetic())
                || crate::core::text::is_known_tech_token(&other.rep);
            if g.key.len() < other.key.len()
                && g.key.len() >= 2
                && other.key.contains(&g.key)
                && !is_trailing_period_o_extension(&g.key, &other.key)
                && !looks_garbled_latin(&other.rep)
                && (!g_pure_alpha || other_pure_alpha)
            {
                is_fragment = true;
                if other.best_tier == HitTier::Inside
                    && other_pure_alpha
                    && range_covers(other.x_range, g.x_range)
                {
                    is_spatially_covered_fragment = true;
                }
            }
            if other.key.len() < g.key.len()
                && other.key.len() >= 2
                && g.key.contains(&other.key)
                && !is_trailing_period_o_extension(&other.key, &g.key)
                && !looks_garbled_latin(&g.rep)
                && (!other_pure_alpha || g_pure_alpha)
            {
                absorbs_fragment = true;
                if g.best_tier == HitTier::Inside
                    && g_pure_alpha
                    && range_covers(g.x_range, other.x_range)
                {
                    absorbed_passes |= other.distinct_passes;
                }
            }
        }
        if is_spatially_covered_fragment {
            sc -= 60;
        } else if is_fragment {
            sc -= 35;
        }
        if absorbs_fragment {
            let extra_covered_dp =
                (absorbed_passes.count_ones() as i32 - dp).max(0);
            sc += if extra_covered_dp > 0 {
                55 + extra_covered_dp * 85
            } else {
                30
            };
        }

        // Optional UIA accessible-name alignment (fixes 1-2 char errors like "Internee" -> "Internet")
        let mut final_word = g.rep.clone();
        if !hints.uia_words.is_empty() {
            if let Some(exact) = hints
                .uia_words
                .iter()
                .find(|u| u.eq_ignore_ascii_case(&g.rep))
            {
                sc += 160;
                final_word = exact.clone();
            } else if g.rep.is_ascii() && g.rep.len() >= 4 {
                let mut best_uia: Option<(usize, &String)> = None;
                let mut ambiguous_uia = false;
                for u in &hints.uia_words {
                    if !u.is_ascii() || u.len() < 4 {
                        continue;
                    }
                    let dist = levenshtein_ascii_ci(&g.rep, u);
                    let max_len = g.rep.len().max(u.len());
                    if dist <= 2 && dist * 3 <= max_len {
                        match best_uia {
                            None => {
                                best_uia = Some((dist, u));
                                ambiguous_uia = false;
                            }
                            Some((bd, _)) if dist < bd => {
                                best_uia = Some((dist, u));
                                ambiguous_uia = false;
                            }
                            Some((bd, bu)) if dist == bd && !u.eq_ignore_ascii_case(bu) => {
                                ambiguous_uia = true;
                            }
                            _ => {}
                        }
                    }
                }
                if !ambiguous_uia {
                    if let Some((dist, u)) = best_uia {
                        sc += if dist == 1 { 140 } else { 110 };
                        final_word = u.clone();
                    }
                }
            }
        }

        scores.push((sc, final_word));
    }

    // Break ties deterministically in favor of higher score, then longer word
    scores
        .into_iter()
        .max_by_key(|(sc, w)| (*sc, w.chars().count()))
        .map(|(_, w)| w)
}
