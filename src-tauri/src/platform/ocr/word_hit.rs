use super::{looks_garbled_latin, score_ocr_text};

const PUNCT_STRIP: &[char] = &[
    ' ', '\t', '\r', '\n', '.', ',', ';', ':', '!', '?', '"', '\'', '(', ')', '[', ']', '{', '}',
    '<', '>', '«', '»', '‹', '›', '“', '”', '‘', '’', '/', '\\', '|', '`', '~', '@', '#', '$', '%',
    '^', '&', '*', '+', '=', '—', '–', '-', '_', '•', '·', '‧', '∙', '°', '¬', '¦', '§', '¨', '…',
    '™', '®', '©', '†', '‡', '→', '←', '↑', '↓', '▾', '▸', '▶', '▼', '★', '☆', '✓', '✔', '✕', '✖',
    '×', '≡', '「', '」', '『', '』', '【', '】', '《', '》', '、', '，', '。', '；', '：', '！', '？',
];

/// Clean OCR noise characters (e.g. `æ`, `•`, `#`, `_`) that frequently stick to English words
/// when an OCR engine misreads wallpaper texture or drop-shadows next to glyphs.
pub(super) fn clean_word_token(raw: &str) -> String {
    let mut s = raw.trim().trim_matches(PUNCT_STRIP).to_string();
    if s.is_empty() {
        return s;
    }
    let has_cjk = s.chars().any(is_cjk);
    let ascii_alpha = s.chars().filter(|c| c.is_ascii_alphabetic()).count();
    let total = s.chars().count();
    // For predominantly ASCII-Latin words, strip sticky OCR edge/interior artifacts
    // (such as "Internetæ" -> "Internet", "COnvet#_" -> "COnvet", "ntet•net" -> "ntetnet").
    if !has_cjk && ascii_alpha >= 2 && ascii_alpha * 10 >= total * 6 {
        let is_latin_noise = |c: char| {
            matches!(
                c,
                'æ' | 'Æ'
                    | 'œ'
                    | 'Œ'
                    | 'ß'
                    | '•'
                    | '·'
                    | '#'
                    | '_'
                    | '|'
                    | '`'
                    | '~'
                    | '*'
                    | '\''
                    | '’'
                    | '‘'
                    | '“'
                    | '”'
            ) || PUNCT_STRIP.contains(&c)
        };
        s = s.trim_matches(is_latin_noise).to_string();
        // Remove interior bullet/hash/quote noise injected between letters
        if s.chars().any(|c| matches!(c, '•' | '·' | '#' | '¦' | '"' | '`' | '¨')) {
            s = s
                .chars()
                .filter(|&c| !matches!(c, '•' | '·' | '#' | '¦' | '"' | '`' | '¨'))
                .collect();
        }
        s = s.trim_matches(is_latin_noise).to_string();
    }
    s
}

#[derive(Debug, Clone, Default)]
pub struct HoverOcrHints {
    /// True when the cursor is over the desktop wallpaper / desktop icon list.
    #[allow(dead_code)]
    pub is_desktop: bool,
    /// Optional candidate words from OS Accessibility (e.g. Windows UIA element Name)
    /// used to fuzzy-correct minor 1-2 char OCR errors such as "Internee" -> "Internet".
    pub uia_words: Vec<String>,
    /// True display DPI scale factor (e.g. 1.0, 1.5, 2.0) of the captured monitor.
    /// Values <= 0.0 fall back to heuristic detection.
    pub dpi_scale: f32,
}

#[derive(Debug, Clone)]
pub(super) struct OcrBox {
    pub(super) text: String,
    pub(super) x: i32,
    pub(super) y: i32,
    pub(super) w: i32,
    pub(super) h: i32,
}


pub(super) fn is_cjk(ch: char) -> bool {
    let cp = ch as u32;
    (0x4E00..=0x9FFF).contains(&cp) || (0x3040..=0x30FF).contains(&cp) || (0xAC00..=0xD7AF).contains(&cp)
}

fn visual_char_weight(ch: char) -> i32 {
    if is_cjk(ch) { 16 } else { 10 }
}

/// Split OCR boxes that mix CJK and ASCII-Latin characters without spaces
/// (e.g. "点击Download下载" or "rt你") into separate script-pure boxes with proportional
/// horizontal bounds, so fragment merging and CJK-overlap filtering operate accurately.
pub(super) fn split_mixed_script_boxes(boxes: &[OcrBox]) -> Vec<OcrBox> {
    let mut out = Vec::with_capacity(boxes.len());
    for b in boxes {
        let chars: Vec<char> = b.text.chars().collect();
        let has_cjk = chars.iter().any(|&c| is_cjk(c));
        let has_latin = chars.iter().any(|c| c.is_ascii_alphabetic());
        if !(has_cjk && has_latin) {
            out.push(b.clone());
            continue;
        }
        let mut prefix_w = Vec::with_capacity(chars.len() + 1);
        prefix_w.push(0i32);
        let mut acc = 0i32;
        for &ch in &chars {
            acc += visual_char_weight(ch);
            prefix_w.push(acc);
        }
        let total_w = acc.max(1) as f32;
        let mut i = 0;
        let mut pushed_any = false;
        while i < chars.len() {
            if is_cjk(chars[i]) {
                let start = i;
                while i < chars.len() && is_cjk(chars[i]) {
                    i += 1;
                }
                let sub_text: String = chars[start..i].iter().collect();
                let sx = b.x + ((prefix_w[start] as f32 / total_w) * b.w as f32).round() as i32;
                let ex = b.x + ((prefix_w[i] as f32 / total_w) * b.w as f32).round() as i32;
                out.push(OcrBox {
                    text: sub_text,
                    x: sx,
                    y: b.y,
                    w: (ex - sx).max(1),
                    h: b.h,
                });
                pushed_any = true;
            } else if chars[i].is_ascii_alphanumeric() {
                let start = i;
                while i < chars.len()
                    && (chars[i].is_ascii_alphanumeric()
                        || matches!(chars[i], '_' | '-' | '.' | '\''))
                {
                    i += 1;
                }
                let sub_text: String = chars[start..i].iter().collect();
                let sx = b.x + ((prefix_w[start] as f32 / total_w) * b.w as f32).round() as i32;
                let ex = b.x + ((prefix_w[i] as f32 / total_w) * b.w as f32).round() as i32;
                out.push(OcrBox {
                    text: sub_text,
                    x: sx,
                    y: b.y,
                    w: (ex - sx).max(1),
                    h: b.h,
                });
                pushed_any = true;
            } else {
                i += 1;
            }
        }
        if !pushed_any {
            out.push(b.clone());
        }
    }
    out
}

/// Drop English-only OCR boxes that geometrically overlap any CJK box detected by a
/// CJK-capable engine on the same image. When Chinese and English appear without spaces
/// (e.g. "本项目叫Forbric听" or "你的modloader连LiquidBounce都加载不了"), an English-only
/// engine hallucinates CJK glyphs as Latin/digits/diacritics glued onto adjacent English words.
#[cfg(any(target_os = "windows", test))]
pub(super) fn filter_en_boxes_overlapping_cjk(
    en_boxes: Vec<OcrBox>,
    cjk_boxes: &[OcrBox],
) -> Vec<OcrBox> {
    if cjk_boxes.is_empty() {
        return en_boxes;
    }
    en_boxes
        .into_iter()
        .filter(|eb| {
            !cjk_boxes.iter().any(|cb| {
                let y_top = eb.y.max(cb.y);
                let y_bot = (eb.y + eb.h).min(cb.y + cb.h);
                let y_ov = (y_bot - y_top).max(0);
                let min_h = eb.h.min(cb.h).max(1);
                if y_ov * 5 < min_h * 2 {
                    return false;
                }
                let x_left = eb.x.max(cb.x);
                let x_right = (eb.x + eb.w).min(cb.x + cb.w);
                let x_ov = (x_right - x_left).max(0);
                x_ov >= 2
            })
        })
        .collect()
}

pub(super) fn refine_word(b: &OcrBox, rel_x: i32) -> String {
    let chars: Vec<char> = b.text.chars().collect();
    if chars.is_empty() {
        return String::new();
    }

    // 0. Mixed CJK + ASCII-Latin token (e.g. "点击Download下载", "打开Settings页面"):
    //    segment into contiguous script runs and refine the exact run under rel_x.
    let has_cjk = chars.iter().any(|&c| is_cjk(c));
    let has_latin = chars.iter().any(|c| c.is_ascii_alphabetic());
    if has_cjk && has_latin {
        let mut runs: Vec<(usize, usize, bool)> = Vec::new();
        let mut i = 0;
        while i < chars.len() {
            if is_cjk(chars[i]) {
                let start = i;
                while i < chars.len() && is_cjk(chars[i]) {
                    i += 1;
                }
                runs.push((start, i, true));
            } else if chars[i].is_ascii_alphanumeric() {
                let start = i;
                while i < chars.len()
                    && (chars[i].is_ascii_alphanumeric()
                        || matches!(chars[i], '_' | '-' | '.' | '\''))
                {
                    i += 1;
                }
                runs.push((start, i, false));
            } else {
                i += 1;
            }
        }
        if !runs.is_empty() {
            let ratio = ((rel_x - b.x) as f32 / b.w.max(1) as f32).clamp(0.0, 0.999);
            let target_idx = (ratio * chars.len() as f32) as usize;
            if let Some(&(s, e, _)) = runs
                .iter()
                .find(|&&(s, e, _)| target_idx >= s && target_idx < e)
                .or_else(|| {
                    runs.iter().min_by_key(|&&(s, e, _)| {
                        let mid = (s + e) / 2;
                        mid.abs_diff(target_idx)
                    })
                })
            {
                let sub_text: String = chars[s..e].iter().collect();
                let total_len = chars.len().max(1) as f32;
                let sub_x = b.x + ((s as f32 / total_len) * b.w as f32).round() as i32;
                let sub_w = ((((e - s) as f32 / total_len) * b.w as f32).round() as i32).max(1);
                let sub_box = OcrBox {
                    text: sub_text,
                    x: sub_x,
                    y: b.y,
                    w: sub_w,
                    h: b.h,
                };
                return refine_word(&sub_box, rel_x);
            }
        }
    }

    // 1. Long CJK phrase: pick 3-4 chars centered around cursor
    if chars.len() > 5 && has_cjk {
        let ratio = ((rel_x - b.x) as f32 / b.w.max(1) as f32).clamp(0.0, 0.999);
        let idx = (ratio * chars.len() as f32) as usize;
        let start = idx.saturating_sub(1);
        let end = (start + 4).min(chars.len());
        return chars[start..end].iter().collect();
    }
    // 2. Compound tokens like "README.md", "dismiss/crash", "hover_lookup", "foo-bar",
    //    or multi-word OCR boxes: split on separators and pick the exact sub-word under rel_x.
    let is_sep = |c: char| {
        c.is_whitespace()
            || matches!(
                c,
                '.' | '/' | '\\' | '_' | '-' | ':' | ';' | ',' | '(' | ')' | '[' | ']'
            )
    };
    if chars.iter().any(|&c| is_sep(c)) {
        let mut segs: Vec<(usize, usize, String)> = Vec::new();
        let mut i = 0;
        while i < chars.len() {
            while i < chars.len() && is_sep(chars[i]) {
                i += 1;
            }
            let start = i;
            while i < chars.len() && !is_sep(chars[i]) {
                i += 1;
            }
            if i > start {
                let s: String = chars[start..i].iter().collect();
                if s.chars().any(|c| c.is_alphabetic() || is_cjk(c)) {
                    segs.push((start, i, s));
                }
            }
        }
        if !segs.is_empty() {
            let ratio = ((rel_x - b.x) as f32 / b.w.max(1) as f32).clamp(0.0, 0.999);
            let target_idx = (ratio * chars.len() as f32) as usize;
            if let Some((_, _, hit)) = segs
                .iter()
                .find(|(s, e, _)| target_idx >= *s && target_idx < *e)
                .or_else(|| {
                    segs.iter().min_by_key(|(s, e, _)| {
                        let mid = (*s + *e) / 2;
                        mid.abs_diff(target_idx)
                    })
                })
            {
                return hit.clone();
            }
        }
    }
    // 3. camelCase / PascalCase code identifiers (e.g. "hoverLookupDelay"):
    //    pick the exact sub-word under rel_x so hovering over code hits the right word.
    if chars.len() >= 5
        && chars.iter().all(|c| c.is_ascii_alphanumeric())
        && chars
            .windows(2)
            .any(|w| w[0].is_ascii_lowercase() && w[1].is_ascii_uppercase())
    {
        let mut segs: Vec<(usize, usize, String)> = Vec::new();
        let mut start = 0usize;
        for i in 1..chars.len() {
            let prev = chars[i - 1];
            let cur = chars[i];
            let next = chars.get(i + 1).copied();
            let boundary = (prev.is_ascii_lowercase() && cur.is_ascii_uppercase())
                || (prev.is_ascii_uppercase()
                    && cur.is_ascii_uppercase()
                    && next.map(|n| n.is_ascii_lowercase()).unwrap_or(false));
            if boundary && i > start {
                let s: String = chars[start..i].iter().collect();
                if s.chars().filter(|c| c.is_ascii_alphabetic()).count() >= 2 {
                    segs.push((start, i, s));
                }
                start = i;
            }
        }
        if chars.len() > start {
            let s: String = chars[start..].iter().collect();
            if s.chars().filter(|c| c.is_ascii_alphabetic()).count() >= 2 {
                segs.push((start, chars.len(), s));
            }
        }
        if segs.len() >= 2 {
            let ratio = ((rel_x - b.x) as f32 / b.w.max(1) as f32).clamp(0.0, 0.999);
            let target_idx = (ratio * chars.len() as f32) as usize;
            if let Some((_, _, hit)) = segs
                .iter()
                .find(|(s, e, _)| target_idx >= *s && target_idx < *e)
                .or_else(|| {
                    segs.iter().min_by_key(|(s, e, _)| {
                        let mid = (*s + *e) / 2;
                        mid.abs_diff(target_idx)
                    })
                })
            {
                return hit.clone();
            }
        }
    }
    b.text.clone()
}

pub(super) fn is_strong_hit(word: &str) -> bool {
    if word.chars().any(is_cjk) {
        return true;
    }
    word.chars().filter(|c| c.is_alphabetic()).count() >= 2
}

#[derive(Debug, Clone)]
pub(super) struct HitCandidate {
    pub(super) word: String,
    pub(super) direct: bool,
    pub(super) weight: i32,
    pub(super) pass_id: u8,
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
    // Treat classic OCR glyph confusions ('rn' <-> 'm', '0' <-> 'o', '1' <-> 'l')
    // as the same vote bucket when both tokens are predominantly alphabetic.
    let a_alpha = a.bytes().filter(|c| c.is_ascii_alphabetic()).count();
    let b_alpha = b.bytes().filter(|c| c.is_ascii_alphabetic()).count();
    let canon = |s: &str| {
        let base = s.replace("rn", "m").replace('0', "o");
        if a_alpha >= 3 && b_alpha >= 3 {
            base.replace('1', "l")
        } else {
            base
        }
    };
    canon(a) == canon(b)
}

pub(super) fn levenshtein_ascii_ci(a: &str, b: &str) -> usize {
    let aa: Vec<u8> = a.bytes().map(|c| c.to_ascii_lowercase()).collect();
    let bb: Vec<u8> = b.bytes().map(|c| c.to_ascii_lowercase()).collect();
    let m = aa.len();
    let n = bb.len();
    if m == 0 {
        return n;
    }
    if n == 0 {
        return m;
    }
    let mut prev: Vec<usize> = (0..=n).collect();
    let mut curr = vec![0usize; n + 1];
    for i in 1..=m {
        curr[0] = i;
        for j in 1..=n {
            let cost = if aa[i - 1] == bb[j - 1] { 0 } else { 1 };
            curr[j] = (prev[j] + 1)
                .min(curr[j - 1] + 1)
                .min(prev[j - 1] + cost);
        }
        std::mem::swap(&mut prev, &mut curr);
    }
    prev[n]
}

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

/// Early return only when at least 2 independent passes agree on a clean, substantial word.
pub(super) fn has_consensus_early_return(candidates: &[HitCandidate]) -> Option<String> {
    if candidates.len() < 2 {
        return None;
    }
    let groups = build_vote_groups(candidates);
    let best = groups
        .iter()
        .max_by_key(|g| (g.distinct_passes.count_ones(), g.votes, g.total_weight))?;
    let char_len = best.rep.chars().count();
    let substantial = best.rep.chars().any(is_cjk) || char_len >= 3;
    if best.distinct_passes.count_ones() >= 2
        && best.has_direct
        && substantial
        && is_strong_hit(&best.rep)
        && !looks_garbled_latin(&best.rep)
    {
        return Some(best.rep.clone());
    }
    None
}

pub(super) fn select_best_candidate(candidates: &[HitCandidate], hints: &HoverOcrHints) -> Option<String> {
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
        if g.has_direct {
            sc += 30;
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
        let g_pure_alpha = g.rep.chars().all(|c| c.is_ascii_alphabetic());
        let mut is_fragment = false;
        let mut absorbs_fragment = false;
        for (j, other) in groups.iter().enumerate() {
            if i == j {
                continue;
            }
            let other_pure_alpha = other.rep.chars().all(|c| c.is_ascii_alphabetic());
            if g.key.len() < other.key.len()
                && g.key.len() >= 2
                && other.key.contains(&g.key)
                && !looks_garbled_latin(&other.rep)
                && (!g_pure_alpha || other_pure_alpha)
            {
                is_fragment = true;
            }
            if other.key.len() < g.key.len()
                && other.key.len() >= 2
                && g.key.contains(&other.key)
                && !looks_garbled_latin(&g.rep)
                && (!other_pure_alpha || g_pure_alpha)
            {
                absorbs_fragment = true;
            }
        }
        if is_fragment {
            sc -= 35;
        }
        if absorbs_fragment {
            sc += 30;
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
                for u in &hints.uia_words {
                    if !u.is_ascii() || u.len() < 4 {
                        continue;
                    }
                    let dist = levenshtein_ascii_ci(&g.rep, u);
                    let max_len = g.rep.len().max(u.len());
                    if dist <= 2
                        && dist * 3 <= max_len
                        && best_uia.map(|(bd, _)| dist < bd).unwrap_or(true)
                    {
                        best_uia = Some((dist, u));
                    }
                }
                if let Some((dist, u)) = best_uia {
                    sc += if dist == 1 { 140 } else { 110 };
                    final_word = u.clone();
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

/// Merge tightly-touching horizontal Latin/alphanumeric OCR fragments on the same line
/// (e.g. when an engine splits a single word at a low-contrast stroke), without merging
/// distinct space-separated words or CJK phrases.
pub(super) fn merge_tight_fragments(boxes: &[OcrBox]) -> Vec<OcrBox> {
    if boxes.len() <= 1 {
        return boxes.to_vec();
    }
    let mut by_y = boxes.to_vec();
    by_y.sort_by_key(|b| (b.y, b.x));

    // Group boxes into visual rows by vertical overlap so ascender/x-height y differences
    // never split the same line across arbitrary quantization buckets.
    struct Row {
        y_top: i32,
        y_bot: i32,
        items: Vec<OcrBox>,
    }
    let mut rows: Vec<Row> = Vec::new();
    for b in by_y {
        let b_bot = b.y + b.h.max(1);
        let target = rows.iter_mut().find(|r| {
            let y_top = r.y_top.max(b.y);
            let y_bot = r.y_bot.min(b_bot);
            let overlap = (y_bot - y_top).max(0);
            let min_h = (r.y_bot - r.y_top).min(b.h.max(1)).max(1);
            overlap * 2 >= min_h
        });
        if let Some(r) = target {
            r.y_top = r.y_top.min(b.y);
            r.y_bot = r.y_bot.max(b_bot);
            r.items.push(b);
        } else {
            rows.push(Row {
                y_top: b.y,
                y_bot: b_bot,
                items: vec![b],
            });
        }
    }

    let mut merged: Vec<OcrBox> = Vec::with_capacity(boxes.len());
    for mut row in rows {
        row.items.sort_by_key(|b| b.x);
        let row_start = merged.len();
        for b in row.items {
            let can_merge = if merged.len() > row_start {
                let prev = &merged[merged.len() - 1];
                let y_top = prev.y.max(b.y);
                let y_bot = (prev.y + prev.h).min(b.y + b.h);
                let overlap = (y_bot - y_top).max(0);
                let min_h = prev.h.min(b.h).max(1);
                let gap = b.x - (prev.x + prev.w);
                let has_tiny_frag =
                    prev.text.chars().count() <= 2 || b.text.chars().count() <= 2;
                let both_latin = !prev.text.chars().any(is_cjk)
                    && !b.text.chars().any(is_cjk)
                    && prev.text.chars().all(|c| c.is_alphanumeric())
                    && b.text.chars().all(|c| c.is_alphanumeric());
                // Scale max fragment gap subtly with glyph height so real word spaces never glue,
                // while allowing 2px gaps for lowercase continuation fragments (e.g. "backpo" + "rt").
                let b_starts_lower = b
                    .text
                    .chars()
                    .next()
                    .map(|c| c.is_ascii_lowercase())
                    .unwrap_or(false);
                let max_gap = if b_starts_lower && b.text.chars().count() <= 2 {
                    (min_h / 7).clamp(2, 4)
                } else {
                    (min_h / 10).clamp(1, 3)
                };
                let min_gap = -(min_h / 4).max(2);
                both_latin
                    && has_tiny_frag
                    && overlap * 2 >= min_h
                    && (min_gap..=max_gap).contains(&gap)
            } else {
                false
            };

            if can_merge {
                if let Some(prev) = merged.last_mut() {
                    let right = (prev.x + prev.w).max(b.x + b.w);
                    let top = prev.y.min(b.y);
                    let bot = (prev.y + prev.h).max(b.y + b.h);
                    prev.text.push_str(&b.text);
                    prev.w = (right - prev.x).max(1);
                    prev.y = top;
                    prev.h = (bot - top).max(1);
                }
            } else {
                merged.push(b);
            }
        }
    }
    merged
}

pub(super) fn hit_test_candidate(
    boxes: &[OcrBox],
    rel_x: i32,
    rel_y: i32,
    tol: i32,
    weight: i32,
) -> Option<HitCandidate> {
    let split = split_mixed_script_boxes(boxes);
    let boxes = merge_tight_fragments(&split);

    let direct: Vec<(&OcrBox, String)> = boxes
        .iter()
        .filter(|b| {
            rel_x >= b.x - tol
                && rel_x <= b.x + b.w + tol
                && rel_y >= b.y - tol
                && rel_y <= b.y + b.h + tol
        })
        .filter_map(|b| {
            let word = clean_word_token(&refine_word(b, rel_x));
            if word.is_empty() {
                None
            } else {
                Some((b, word))
            }
        })
        .collect();
    if let Some((best, mut word)) = direct.into_iter().min_by_key(|(b, w)| {
        let inside = rel_x >= b.x
            && rel_x <= b.x + b.w
            && rel_y >= b.y
            && rel_y <= b.y + b.h;
        // Distance to nearest point on the box (0 when cursor is inside the box).
        // Weight vertical distance 3x higher so we never jump to an adjacent line.
        let edge_dx = (b.x - rel_x).max(0).max(rel_x - (b.x + b.w)) as i64;
        let edge_dy = (b.y - rel_y).max(0).max(rel_y - (b.y + b.h)) as i64;
        let area = (b.w.max(1) as i64) * (b.h.max(1) as i64);
        // When outside the box (within tol), prefer substantial words over 1-char Latin noise.
        let weak_outside = !inside && !is_strong_hit(w);
        (!inside, weak_outside, edge_dy * 3 + edge_dx, area)
    }) {
        // Tesseract `chi_sim` emits one CJK character per TSV box. When the cursor lands on
        // a single CJK char, pair it with its immediate same-line CJK neighbor (if tightly
        // adjacent) so hovering over Chinese words yields a 2-char word instead of 1 char.
        if word.chars().count() == 1 && word.chars().all(is_cjk) {
            let max_gap = best.h.max(12);
            let same_row = |other: &OcrBox| {
                let y_top = best.y.max(other.y);
                let y_bot = (best.y + best.h).min(other.y + other.h);
                (y_bot - y_top) * 2 >= best.h.min(other.h).max(1)
            };
            let right_nb = boxes
                .iter()
                .filter(|o| {
                    o.x > best.x
                        && o.x - (best.x + best.w) <= max_gap
                        && same_row(o)
                        && o.text.chars().any(is_cjk)
                })
                .min_by_key(|o| o.x);
            let left_nb = boxes
                .iter()
                .filter(|o| {
                    o.x < best.x
                        && best.x - (o.x + o.w) <= max_gap
                        && same_row(o)
                        && o.text.chars().any(is_cjk)
                })
                .max_by_key(|o| o.x);
            if let Some(r) = right_nb {
                let r_ch: String = r.text.chars().filter(|&c| is_cjk(c)).take(1).collect();
                if !r_ch.is_empty() {
                    word.push_str(&r_ch);
                }
            } else if let Some(l) = left_nb {
                let l_ch: String = l.text.chars().rev().filter(|&c| is_cjk(c)).take(1).collect();
                if !l_ch.is_empty() {
                    word = format!("{l_ch}{word}");
                }
            }
        }
        return Some(HitCandidate {
            word,
            direct: true,
            weight,
            pass_id: 0,
        });
    }

    // Same-line fallback: only accept substantial words (CJK or >=2 Latin letters)
    // so stray single-character OCR noise near the cursor is never returned as a false hit.
    let line_ytol = tol.max(10);
    let line_xtol = (tol * 3).max(28);
    let same_line: Vec<&OcrBox> = boxes
        .iter()
        .filter(|b| rel_y >= b.y - line_ytol && rel_y <= b.y + b.h + line_ytol)
        .collect();
    if let Some(best) = same_line
        .into_iter()
        .min_by_key(|b| (rel_x - b.x).abs().min((rel_x - (b.x + b.w)).abs()))
    {
        let dx = (rel_x - best.x).abs().min((rel_x - (best.x + best.w)).abs());
        if dx <= line_xtol {
            let word = clean_word_token(&refine_word(best, rel_x));
            if is_strong_hit(&word) {
                return Some(HitCandidate {
                    word,
                    direct: false,
                    weight: weight - 5,
                    pass_id: 0,
                });
            }
        }
    }
    None
}

/// Fallback hit-test for when the cursor rests on an icon graphic above its label:
/// finds the closest substantial label directly below rel_x inside the lower strip.
#[cfg(any(target_os = "windows", test))]
pub(super) fn hit_test_below_icon(boxes: &[OcrBox], rel_x: i32, weight: i32) -> Option<HitCandidate> {
    let boxes = merge_tight_fragments(boxes);
    let best = boxes
        .iter()
        .filter(|b| rel_x >= b.x - 42 && rel_x <= b.x + b.w + 42)
        .filter(|b| is_strong_hit(&clean_word_token(&b.text)))
        .min_by_key(|b| {
            let cx = b.x + b.w / 2;
            let dx = (cx - rel_x).abs();
            // Prefer horizontally aligned labels closest to the top of the lower strip
            (dx / 8, b.y)
        })?;
    let word = clean_word_token(&refine_word(best, rel_x));
    if is_strong_hit(&word) {
        Some(HitCandidate {
            word,
            direct: false,
            weight,
            pass_id: 0,
        })
    } else {
        None
    }
}

#[cfg(test)]
pub(super) fn hit_test(boxes: &[OcrBox], rel_x: i32, rel_y: i32, tol: i32) -> Option<String> {
    hit_test_candidate(boxes, rel_x, rel_y, tol, 10).map(|c| c.word)
}

