//! Fast offline language detection and automatic EN <-> ZH target resolution.

pub fn detect_language(text: &str) -> &'static str {
    let cleaned = text.trim();
    if cleaned.is_empty() {
        return "auto";
    }

    let mut cjk = 0usize;
    let mut kana = 0usize;
    let mut hangul = 0usize;
    let mut cyrillic = 0usize;
    let mut arabic = 0usize;
    let mut latin = 0usize;

    for ch in cleaned.chars() {
        let cp = ch as u32;
        if (0x3040..=0x30FF).contains(&cp) || (0x31F0..=0x31FF).contains(&cp) {
            kana += 1;
        } else if (0xAC00..=0xD7AF).contains(&cp) || (0x1100..=0x11FF).contains(&cp) {
            hangul += 1;
        } else if (0x4E00..=0x9FFF).contains(&cp) || (0x3400..=0x4DBF).contains(&cp) {
            cjk += 1;
        } else if (0x0400..=0x04FF).contains(&cp) {
            cyrillic += 1;
        } else if (0x0600..=0x06FF).contains(&cp) {
            arabic += 1;
        } else if ch.is_ascii_alphabetic() || (0x00C0..=0x024F).contains(&cp) {
            latin += 1;
        }
    }

    if kana >= 2 || (kana >= 1 && kana + cjk >= latin) {
        return "ja";
    }
    if hangul >= 2 || (hangul >= 1 && hangul >= latin) {
        return "ko";
    }
    if cjk >= 1 && (cjk as f32) >= (latin as f32) * 0.3 {
        return "zh-CN";
    }
    if cyrillic >= 2 && cyrillic >= latin {
        return "ru";
    }
    if arabic >= 2 && arabic >= latin {
        return "ar";
    }
    "en"
}

pub fn resolve_target_language(detected: &str, requested_to: &str) -> String {
    if !requested_to.is_empty() && requested_to != "auto" {
        if requested_to == detected {
            return if detected.starts_with("zh") {
                "en".into()
            } else {
                "zh-CN".into()
            };
        }
        return requested_to.to_string();
    }
    if detected.starts_with("zh") {
        "en".into()
    } else {
        "zh-CN".into()
    }
}

pub fn lang_label(code: &str) -> &'static str {
    match code {
        "auto" => "自动检测",
        "zh-CN" | "zh" | "zh-Hans" => "简体中文",
        "zh-TW" | "zh-Hant" => "繁体中文",
        "en" => "英语",
        "ja" => "日语",
        "ko" => "韩语",
        "fr" => "法语",
        "de" => "德语",
        "es" => "西班牙语",
        "ru" => "俄语",
        "pt" => "葡萄牙语",
        "it" => "意大利语",
        "ar" => "阿拉伯语",
        _ => "其他",
    }
}
