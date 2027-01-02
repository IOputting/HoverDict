//! Adaptive scaling and single-pass CJK radical-split retry for Windows.Media.Ocr.

use image::{imageops, RgbImage};

use super::super::super::preprocess::estimate_median_line_height;
use super::super::super::OcrBlock;
use super::boxes::recognize_tile_lines;

/// Return true when estimated horizontal text height is small (< 18 px) or cannot be
/// reliably estimated, preserving the original 2x upscaling fallback for sparse/textured crops.
pub(super) fn needs_2x_upscale(img: &RgbImage) -> bool {
    estimate_median_line_height(img).is_none_or(|h| h < 18)
}

/// Curated mapping of `(left, right) -> merged` CJK characters known to be split into
/// standalone radicals by Windows.Media.Ocr at oversized glyph scales.
/// Only pairs listed here are eligible to trigger a retry or be merged back.
const KNOWN_RADICAL_MERGES: &[(char, char, char)] = &[
    // Right radical 刂
    ('另', '刂', '别'),
    ('歹', '刂', '列'),
    ('至', '刂', '到'),
    ('禾', '刂', '利'),
    ('贝', '刂', '则'),
    ('冈', '刂', '刚'),
    ('仓', '刂', '创'),
    ('半', '刂', '判'),
    ('亥', '刂', '刻'),
    ('齐', '刂', '剂'),
    ('肖', '刂', '削'),
    ('害', '刂', '割'),
    ('乘', '刂', '剩'),
    ('戈', '刂', '划'),
    ('文', '刂', '刘'),
    ('册', '刂', '删'),
    ('干', '刂', '刊'),
    ('开', '刂', '刑'),
    // Right radical 阝
    ('者', '阝', '都'),
    ('由', '阝', '邮'),
    ('令', '阝', '邻'),
    ('良', '阝', '郎'),
    ('君', '阝', '郡'),
    ('享', '阝', '郭'),
    ('关', '阝', '郑'),
    ('又', '阝', '邓'),
    ('丰', '阝', '邦'),
    ('牙', '阝', '邪'),
    ('交', '阝', '郊'),
    ('有', '阝', '郁'),
    // Right radical 攵
    ('己', '攵', '改'),
    ('方', '攵', '放'),
    ('正', '攵', '政'),
    ('古', '攵', '故'),
    ('交', '攵', '效'),
    ('孝', '攵', '教'),
    ('求', '攵', '救'),
    ('每', '攵', '敏'),
    ('娄', '攵', '数'),
    ('高', '攵', '敲'),
    ('工', '攵', '攻'),
    ('贝', '攵', '败'),
    ('舌', '攵', '敌'),
    ('余', '攵', '叙'),
    // Right radical 彡
    ('开', '彡', '形'),
    ('采', '彡', '彩'),
    ('景', '彡', '影'),
    ('章', '彡', '彰'),
    // Left radical 亻
    ('亻', '寸', '付'),
    ('亻', '尔', '你'),
    ('亻', '也', '他'),
    ('亻', '门', '们'),
    ('亻', '古', '估'),
    ('亻', '专', '传'),
    ('亻', '立', '位'),
    ('亻', '主', '住'),
    ('亻', '本', '体'),
    ('亻', '故', '做'),
    ('亻', '乍', '作'),
    ('亻', '呆', '保'),
    ('亻', '言', '信'),
    ('亻', '象', '像'),
    ('亻', '吏', '使'),
    ('亻', '列', '例'),
    ('亻', '更', '便'),
    ('亻', '寺', '侍'),
    ('亻', '共', '供'),
    ('亻', '衣', '依'),
    ('亻', '直', '值'),
    ('亻', '扁', '偏'),
    ('亻', '亭', '停'),
    ('亻', '建', '健'),
    ('亻', '旦', '但'),
    ('亻', '弋', '代'),
    ('亻', '木', '休'),
    ('亻', '牛', '件'),
    ('亻', '壬', '任'),
    ('亻', '分', '份'),
    ('亻', '方', '仿'),
    ('亻', '犬', '伏'),
    ('亻', '尤', '优'),
    ('亻', '申', '伸'),
    ('亻', '可', '何'),
    ('亻', '氐', '低'),
    ('亻', '半', '伴'),
    ('亻', '昔', '借'),
    // Left radical 扌
    ('扌', '丁', '打'),
    ('扌', '巴', '把'),
    ('扌', '包', '抱'),
    ('扌', '立', '拉'),
    ('扌', '召', '招'),
    ('扌', '安', '按'),
    ('扌', '旨', '指'),
    ('扌', '是', '提'),
    ('扌', '莫', '摸'),
    ('扌', '非', '排'),
    ('扌', '受', '授'),
    ('扌', '支', '技'),
    ('扌', '白', '拍'),
    ('扌', '斥', '拆'),
    ('扌', '台', '抬'),
    ('扌', '氐', '抵'),
    ('扌', '末', '抹'),
    ('扌', '由', '抽'),
    ('扌', '甲', '押'),
    ('扌', '斤', '折'),
    ('扌', '少', '抄'),
    ('扌', '乃', '扔'),
    ('扌', '户', '护'),
    ('扌', '夫', '扶'),
    ('扌', '并', '拼'),
    ('扌', '合', '拾'),
    ('扌', '舌', '括'),
    ('扌', '居', '据'),
    ('扌', '空', '控'),
    ('扌', '隹', '推'),
    ('扌', '奂', '换'),
    ('扌', '员', '损'),
    // Left radical 氵
    ('氵', '青', '清'),
    ('氵', '去', '法'),
    ('氵', '皮', '波'),
    ('氵', '每', '海'),
    ('氵', '主', '注'),
    ('氵', '舌', '活'),
    ('氵', '共', '洪'),
    ('氵', '工', '江'),
    ('氵', '可', '河'),
    ('氵', '由', '油'),
    ('氵', '台', '治'),
    ('氵', '包', '泡'),
    ('氵', '羊', '洋'),
    ('氵', '先', '洗'),
    ('氵', '同', '洞'),
    ('氵', '则', '测'),
    ('氵', '戋', '浅'),
    ('氵', '原', '源'),
    ('氵', '票', '漂'),
    ('氵', '肖', '消'),
    ('氵', '良', '浪'),
    ('氵', '尼', '泥'),
    ('氵', '目', '泪'),
    ('氵', '也', '池'),
    ('氵', '干', '汗'),
    ('氵', '气', '汽'),
    ('氵', '少', '沙'),
    ('氵', '十', '汁'),
    ('氵', '斩', '渐'),
    ('氵', '显', '湿'),
    ('氵', '胡', '湖'),
    // Left radical 忄
    ('忄', '青', '情'),
    ('忄', '夬', '快'),
    ('忄', '生', '性'),
    ('忄', '白', '怕'),
    ('忄', '亡', '忙'),
    ('忄', '贯', '惯'),
    ('忄', '曼', '慢'),
    ('忄', '尤', '忧'),
    ('忄', '昔', '惜'),
    ('忄', '圣', '怪'),
    ('忄', '合', '恰'),
    ('忄', '艮', '恨'),
    ('忄', '每', '悔'),
    ('忄', '吾', '悟'),
    ('忄', '京', '惊'),
    ('忄', '董', '懂'),
    ('忄', '不', '怀'),
    // Left radical 犭
    ('犭', '苗', '猫'),
    ('犭', '句', '狗'),
    ('犭', '王', '狂'),
    ('犭', '虫', '独'),
    ('犭', '良', '狼'),
    ('犭', '青', '猜'),
    ('犭', '艮', '狠'),
    // Left radical 纟
    ('纟', '工', '红'),
    ('纟', '及', '级'),
    ('纟', '己', '纪'),
    ('纟', '勺', '约'),
    ('纟', '田', '细'),
    ('纟', '只', '织'),
    ('纟', '冬', '终'),
    ('纟', '且', '组'),
    ('纟', '吉', '结'),
    ('纟', '合', '给'),
    ('纟', '色', '绝'),
    ('纟', '充', '统'),
    ('纟', '卖', '续'),
    ('纟', '隹', '维'),
    ('纟', '录', '绿'),
    ('纟', '扁', '编'),
    ('纟', '宗', '综'),
    ('纟', '戋', '线'),
    ('纟', '东', '练'),
    ('纟', '屯', '纯'),
    ('纟', '内', '纳'),
    ('纟', '从', '纵'),
    ('纟', '氏', '纸'),
    ('纟', '文', '纹'),
    ('纟', '召', '绍'),
    ('纟', '会', '绘'),
    ('纟', '邦', '绑'),
    ('纟', '尧', '绕'),
    // Left radical 讠
    ('讠', '十', '计'),
    ('讠', '丁', '订'),
    ('讠', '人', '认'),
    ('讠', '寸', '讨'),
    ('讠', '上', '让'),
    ('讠', '川', '训'),
    ('讠', '义', '议'),
    ('讠', '己', '记'),
    ('讠', '井', '讲'),
    ('讠', '午', '许'),
    ('讠', '仑', '论'),
    ('讠', '殳', '设'),
    ('讠', '方', '访'),
    ('讠', '正', '证'),
    ('讠', '平', '评'),
    ('讠', '只', '识'),
    ('讠', '斥', '诉'),
    ('讠', '司', '词'),
    ('讠', '式', '试'),
    ('讠', '寺', '诗'),
    ('讠', '成', '诚'),
    ('讠', '舌', '话'),
    ('讠', '亥', '该'),
    ('讠', '羊', '详'),
    ('讠', '吾', '语'),
    ('讠', '吴', '误'),
    ('讠', '兑', '说'),
    ('讠', '青', '请'),
    ('讠', '卖', '读'),
    ('讠', '果', '课'),
    ('讠', '周', '调'),
    ('讠', '炎', '谈'),
    ('讠', '射', '谢'),
    ('讠', '普', '谱'),
    // Left radical 钅
    ('钅', '丁', '钉'),
    ('钅', '十', '针'),
    ('钅', '冈', '钢'),
    ('钅', '勺', '钓'),
    ('钅', '占', '钻'),
    ('钅', '内', '钠'),
    ('钅', '丑', '钮'),
    ('钅', '戋', '钱'),
    ('钅', '失', '铁'),
    ('钅', '令', '铃'),
    ('钅', '千', '铅'),
    ('钅', '同', '铜'),
    ('钅', '艮', '银'),
    ('钅', '甫', '铺'),
    ('钅', '连', '链'),
    ('钅', '肖', '销'),
    ('钅', '昔', '错'),
    ('钅', '建', '键'),
    ('钅', '中', '钟'),
    ('钅', '竟', '镜'),
    ('钅', '真', '镇'),
    ('钅', '兑', '锐'),
    ('钅', '呙', '锅'),
    ('钅', '易', '锡'),
    ('钅', '垂', '锤'),
    ('钅', '段', '锻'),
    ('钅', '度', '镀'),
    ('钅', '吕', '铝'),
    ('钅', '辛', '锌'),
    ('钅', '美', '镁'),
    ('钅', '里', '锂'),
];

fn is_inline_space(c: char) -> bool {
    matches!(c, ' ' | '\u{a0}' | '\u{3000}')
}

fn known_radical_merge(a: char, b: char) -> Option<char> {
    KNOWN_RADICAL_MERGES
        .iter()
        .find_map(|&(la, lb, merged)| (la == a && lb == b).then_some(merged))
}

fn contains_known_radical_pair(s: &str) -> bool {
    let mut prev: Option<char> = None;
    for c in s.chars().filter(|&c| !is_inline_space(c)) {
        if prev.is_some_and(|a| known_radical_merge(a, c).is_some()) {
            return true;
        }
        prev = Some(c);
    }
    false
}

/// Shared eligibility rule for triggering retry, computing retry scale, and applying edits:
/// a line must have at least 4 non-space characters (since accepted merges must leave >= 3
/// characters and strictly shorten the string) and contain at least one known radical pair.
fn is_retry_eligible_line(s: &str) -> bool {
    let mut count = 0usize;
    let mut prev: Option<char> = None;
    let mut has_pair = false;
    for c in s.chars().filter(|&c| !is_inline_space(c)) {
        count += 1;
        if prev.is_some_and(|a| known_radical_merge(a, c).is_some()) {
            has_pair = true;
        }
        prev = Some(c);
    }
    count >= 4 && has_pair
}

fn same_region(a: &OcrBlock, b: &OcrBlock) -> bool {
    let w = (a.x + a.w).min(b.x + b.w) - a.x.max(b.x);
    let h = (a.y + a.h).min(b.y + b.h) - a.y.max(b.y);
    let area = i64::from(w.max(0)) * i64::from(h.max(0));
    let union = i64::from(a.w.max(0)) * i64::from(a.h.max(0))
        + i64::from(b.w.max(0)) * i64::from(b.h.max(0))
        - area;
    area > 0 && area * 2 >= union
}

/// Verify that `new` matches `old` everywhere except for one or more verified radical-pair
/// merges (`KNOWN_RADICAL_MERGES`), and reconstruct the patched string directly from `old`
/// so all original spacing, NBSP, full-width spaces, English tokens, and numbers are preserved.
fn apply_verified_radical_merges(old: &str, new: &str) -> Option<String> {
    let old_chars: Vec<char> = old.chars().collect();
    let old_non_space: Vec<usize> = old_chars
        .iter()
        .enumerate()
        .filter_map(|(idx, &c)| (!is_inline_space(c)).then_some(idx))
        .collect();
    let new_non_space: Vec<char> = new.chars().filter(|&c| !is_inline_space(c)).collect();

    if new_non_space.len() < 3
        || new_non_space.len() >= old_non_space.len()
        || contains_known_radical_pair(new)
    {
        return None;
    }

    let mut out = String::with_capacity(old.len());
    let mut old_pos = 0usize; // index into old_chars
    let mut ns_idx = 0usize; // index into old_non_space
    let mut merged_any = false;

    for &target_c in &new_non_space {
        let cur_ns = *old_non_space.get(ns_idx)?;
        // Copy any original inline spaces preceding this token verbatim.
        while old_pos < cur_ns {
            out.push(old_chars[old_pos]);
            old_pos += 1;
        }
        let cur_c = old_chars[cur_ns];
        if let Some(&next_ns) = old_non_space.get(ns_idx + 1) {
            let next_c = old_chars[next_ns];
            if known_radical_merge(cur_c, next_c) == Some(target_c) {
                out.push(target_c);
                old_pos = next_ns + 1;
                ns_idx += 2;
                merged_any = true;
                continue;
            }
        }
        if cur_c == target_c {
            out.push(cur_c);
            old_pos = cur_ns + 1;
            ns_idx += 1;
        } else {
            return None;
        }
    }

    if ns_idx != old_non_space.len() || !merged_any {
        return None;
    }
    while old_pos < old_chars.len() {
        out.push(old_chars[old_pos]);
        old_pos += 1;
    }
    Some(out)
}

fn retry_once<F>(lines: &mut [OcrBlock], retry: F)
where
    F: FnOnce() -> Vec<OcrBlock>,
{
    if !lines.iter().any(|b| is_retry_eligible_line(&b.text)) {
        return;
    }
    let alternatives = retry();
    for line in lines.iter_mut().filter(|b| is_retry_eligible_line(&b.text)) {
        let mut matches = alternatives.iter().filter(|b| same_region(line, b));
        let (Some(other), None) = (matches.next(), matches.next()) else {
            continue;
        };
        if let Some(patched) = apply_verified_radical_merges(&line.text, &other.text) {
            line.text = patched;
        }
    }
}

pub(super) fn recognize_lines_adaptive(
    rgb: &RgbImage,
    can_double: bool,
    is_cancelled: &(dyn Fn() -> bool + Sync),
) -> (Vec<OcrBlock>, bool) {
    if is_cancelled() {
        return (Vec::new(), false);
    }
    let (w, h) = rgb.dimensions();
    let doubled = can_double && needs_2x_upscale(rgb);
    let at_size = |rw: u32, rh: u32| {
        if is_cancelled() {
            return (Vec::new(), false);
        }
        if (rw, rh) == (w, h) {
            return recognize_tile_lines(rgb, 0, 0, 1.0, 1.0, is_cancelled);
        }
        let scaled = imageops::resize(rgb, rw, rh, imageops::FilterType::Lanczos3);
        recognize_tile_lines(
            &scaled,
            0,
            0,
            rw as f32 / w as f32,
            rh as f32 / h as f32,
            is_cancelled,
        )
    };
    let (mut lines, filtered) = if doubled {
        at_size(w * 2, h * 2)
    } else {
        at_size(w, h)
    };
    if !filtered && !is_cancelled() && w >= 16 && h >= 16 {
        let height = lines
            .iter()
            .filter(|b| is_retry_eligible_line(&b.text))
            .map(|b| b.h)
            .max()
            .unwrap_or(0);
        retry_once(&mut lines, || {
            if is_cancelled() {
                return Vec::new();
            }
            if doubled {
                at_size(w, h).0
            } else if height >= 48 {
                let k = (28.0 / height as f32).clamp(0.35, 0.75);
                let rw = ((w as f32 * k).round() as u32).max(1);
                let rh = ((h as f32 * k).round() as u32).max(1);
                at_size(rw, rh).0
            } else {
                at_size((w * 3 / 4).max(1), (h * 3 / 4).max(1)).0
            }
        });
    }
    (lines, filtered)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(s: &str) -> OcrBlock {
        OcrBlock {
            text: s.into(),
            x: 1,
            y: 2,
            w: 200,
            h: 32,
            line_count: 1,
            avg_line_h: 32,
        }
    }

    #[test]
    fn skip_normal_and_short_ineligible_lines() {
        retry_once(&mut [line("识别测试")], || panic!("unexpected retry"));
        retry_once(&mut [], || panic!("empty retry"));
        // Short 3-char line cannot produce a >=3-char shorter result; must not trigger retry.
        retry_once(&mut [line("识另刂")], || panic!("short line should skip retry"));
        // Unknown radical pair must not trigger retry.
        retry_once(&mut [line("测试甲刂文字")], || {
            panic!("unknown pair should skip retry")
        });
    }

    #[test]
    fn one_pass_verified_merge_preserves_original_spacing() {
        let mut rows = [
            line("中文识另 刂测试"),
            line("原始正常行"),
            line("订单 AB  12\u{a0}支亻寸\u{3000}¥99"),
        ];
        let mut n = 0;
        retry_once(&mut rows, || {
            n += 1;
            vec![line("中文识别测试")]
        });
        assert_eq!(n, 1);
        assert_eq!(rows[0].text, "中文识别测试");
        assert_eq!(rows[1].text, "原始正常行");

        // Even when retry drops internal English/number spacing, original spacing is preserved.
        assert_eq!(
            apply_verified_radical_merges("订单 AB 12 支亻寸", "订单 AB12 支付"),
            Some("订单 AB 12 支付".into())
        );
        assert_eq!(
            apply_verified_radical_merges(
                "订单 AB  12\u{a0}支亻寸\u{3000}¥99",
                "订单AB12支付¥99"
            ),
            Some("订单 AB  12\u{a0}支付\u{3000}¥99".into())
        );
    }

    #[test]
    fn reject_wrong_han_dropped_radical_and_partial_unknown_edits() {
        // Wrong merged Han char ("亻寸" does not compose "出")
        assert_eq!(
            apply_verified_radical_merges("费用支亻寸", "费用支出"),
            None
        );
        // Dropped radical ("另刂" -> "另")
        assert_eq!(
            apply_verified_radical_merges("识另刂测试", "识另测试"),
            None
        );
        // Two edits on one line where one is unknown -> reject whole line
        assert_eq!(
            apply_verified_radical_merges("识另刂和甲刂测试", "识别和乙测试"),
            None
        );
        // Verify retry_once leaves text untouched for wrong candidates on identical boxes
        for wrong in ["费用支出", "费用支亻", "费用支寸"] {
            let mut rows = [line("费用支亻寸")];
            retry_once(&mut rows, || vec![line(wrong)]);
            assert_eq!(rows[0].text, "费用支亻寸");
        }
    }

    #[test]
    fn reject_ambiguous() {
        let bad = "识另刂测试";
        let mut far = line("识别测试");
        far.x = 150;
        for v in [
            vec![],
            vec![far],
            vec![line("识别测试"), line("识别测试")],
            vec![line("识别")],
            vec![line("另刂测试")],
            vec![line("识别错字")],
        ] {
            let mut rows = [line(bad)];
            retry_once(&mut rows, || v);
            assert_eq!(rows[0].text, bad);
        }
    }
}
