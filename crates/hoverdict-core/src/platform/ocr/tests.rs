use super::*;

#[test]
fn strong_hit_rules() {
    assert!(!is_strong_hit("e"));
    assert!(!is_strong_hit("1"));
    assert!(is_strong_hit("Internet"));
    assert!(is_strong_hit("is"));
    assert!(is_strong_hit("译"));
}

#[test]
fn same_line_fallback_rejects_single_latin_noise() {
    let boxes = vec![OcrBox {
        text: "e".into(),
        x: 56,
        y: 100,
        w: 8,
        h: 14,
    }];
    assert_eq!(hit_test(&boxes, 76, 106, 8), None);
}

#[test]
fn merge_tight_latin_fragments_preserves_word_spaces() {
    let boxes = vec![
        OcrBox {
            text: "Interne".into(),
            x: 10,
            y: 20,
            w: 44,
            h: 14,
        },
        OcrBox {
            text: "t".into(),
            x: 55,
            y: 20,
            w: 6,
            h: 14,
        },
        OcrBox {
            text: "Cafe".into(),
            x: 65,
            y: 20,
            w: 28,
            h: 14,
        },
        OcrBox {
            text: "Menu".into(),
            x: 96,
            y: 20,
            w: 28,
            h: 14,
        },
    ];
    let merged = merge_tight_fragments(&boxes);
    assert_eq!(merged.len(), 3);
    assert_eq!(merged[0].text, "Internet");
    assert_eq!(merged[1].text, "Cafe");
    assert_eq!(merged[2].text, "Menu");
}

#[test]
fn ocr_score_prefers_chinese_over_garbled_latin() {
    let garbled = "U4Älffi)JIl";
    let chinese = "中文识别测试";
    assert!(looks_garbled_latin(garbled));
    assert!(score_ocr_text(chinese) > score_ocr_text(garbled));
    assert!(score_ocr_text("Hello world") > score_ocr_text(garbled));
}

#[test]
fn clean_word_token_strips_sticky_latin_ocr_noise() {
    assert_eq!(clean_word_token("Internetæ"), "Internet");
    assert_eq!(clean_word_token("COnvet#_"), "COnvet");
    assert_eq!(clean_word_token("ntet•net"), "ntetnet");
    assert_eq!(clean_word_token("convert"), "convert");
    assert_eq!(clean_word_token("中文词"), "中文词");
}

#[test]
fn consensus_voting_prefers_convert_over_fragment_vete() {
    let candidates = vec![
        HitCandidate {
            word: "vete".into(),
            direct: true,
            tier: HitTier::Inside,
            x_range: None,
            weight: 10,
            pass_id: 1,
        },
        HitCandidate {
            word: "convert".into(),
            direct: true,
            tier: HitTier::Inside,
            x_range: None,
            weight: 28,
            pass_id: 2,
        },
        HitCandidate {
            word: "convert".into(),
            direct: true,
            tier: HitTier::Inside,
            x_range: None,
            weight: 24,
            pass_id: 3,
        },
    ];
    assert_eq!(
        select_best_candidate(&candidates, &HoverOcrHints::default()),
        Some("convert".into())
    );
}

#[test]
fn consensus_voting_unifies_l_and_i_and_prefers_internet() {
    let candidates = vec![
        HitCandidate {
            word: "Internee".into(),
            direct: true,
            tier: HitTier::Inside,
            x_range: None,
            weight: 18,
            pass_id: 1,
        },
        HitCandidate {
            word: "lnternet".into(),
            direct: true,
            tier: HitTier::Inside,
            x_range: None,
            weight: 20,
            pass_id: 2,
        },
        HitCandidate {
            word: "Internet".into(),
            direct: true,
            tier: HitTier::Inside,
            x_range: None,
            weight: 24,
            pass_id: 3,
        },
    ];
    assert_eq!(
        select_best_candidate(&candidates, &HoverOcrHints::default()),
        Some("Internet".into())
    );
}

#[test]
fn uia_context_words_correct_minor_ocr_typo() {
    let candidates = vec![HitCandidate {
        word: "Internee".into(),
        direct: true,
        tier: HitTier::Inside,
        x_range: None,
        weight: 18,
        pass_id: 1,
    }];
    let hints = HoverOcrHints {
        is_desktop: true,
        uia_words: vec!["Internet".into(), "Explorer".into()],
        dpi_scale: 1.0,
        ..Default::default()
    };
    assert_eq!(
        select_best_candidate(&candidates, &hints),
        Some("Internet".into())
    );
}

#[test]
fn early_return_requires_at_least_two_agreeing_passes() {
    let single = vec![HitCandidate {
        word: "vete".into(),
        direct: true,
        tier: HitTier::Inside,
        x_range: None,
        weight: 18,
        pass_id: 1,
    }];
    assert_eq!(has_consensus_early_return(&single), None);

    let same_pass = vec![
        HitCandidate {
            word: "Internet".into(),
            direct: true,
            tier: HitTier::Inside,
            x_range: None,
            weight: 18,
            pass_id: 1,
        },
        HitCandidate {
            word: "Internet".into(),
            direct: true,
            tier: HitTier::Inside,
            x_range: None,
            weight: 18,
            pass_id: 1,
        },
    ];
    assert_eq!(has_consensus_early_return(&same_pass), None);

    let disagree = vec![
        HitCandidate {
            word: "Internee".into(),
            direct: true,
            tier: HitTier::Inside,
            x_range: None,
            weight: 18,
            pass_id: 1,
        },
        HitCandidate {
            word: "Internet".into(),
            direct: true,
            tier: HitTier::Inside,
            x_range: None,
            weight: 18,
            pass_id: 2,
        },
    ];
    assert_eq!(has_consensus_early_return(&disagree), None);

    let agree = vec![
        HitCandidate {
            word: "Internet".into(),
            direct: true,
            tier: HitTier::Inside,
            x_range: None,
            weight: 18,
            pass_id: 1,
        },
        HitCandidate {
            word: "Internet".into(),
            direct: true,
            tier: HitTier::Inside,
            x_range: None,
            weight: 18,
            pass_id: 2,
        },
    ];
    assert_eq!(has_consensus_early_return(&agree), Some("Internet".into()));
}

#[test]
fn white_text_mask_rejects_flat_bright_patch_but_keeps_shadowed_white_text() {
    let flat_bright = RgbImage::from_pixel(30, 20, image::Rgb([240, 240, 240]));
    let mask_flat = extract_white_text_mask(&flat_bright, 1);
    assert!(mask_flat.pixels().all(|p| p.0[0] == 255));

    let mut shadowed = RgbImage::from_pixel(30, 20, image::Rgb([30, 25, 20]));
    for x in 10..20 {
        shadowed.put_pixel(x, 10, image::Rgb([250, 250, 250]));
    }
    let mask_shadowed = extract_white_text_mask(&shadowed, 1);
    assert_eq!(mask_shadowed.get_pixel(15, 10).0[0], 0);
    assert_eq!(mask_shadowed.get_pixel(2, 2).0[0], 255);
}

#[test]
fn hit_test_below_icon_finds_label_under_cursor() {
    let boxes = vec![
        OcrBox {
            text: "Other".into(),
            x: 20,
            y: 25,
            w: 40,
            h: 14,
        },
        OcrBox {
            text: "Antigravity".into(),
            x: 180,
            y: 28,
            w: 70,
            h: 14,
        },
    ];
    let hit = hit_test_below_icon(&boxes, 210, 16);
    assert_eq!(hit.map(|c| c.word), Some("Antigravity".into()));
}

#[test]
fn ocr_score_prefers_clean_english_over_zh_garbled_english() {
    let en = "• The file cannot require authentication. The directory where you upload your HTML file\n\
              must be available to non-logged-in users. You can test this by trying to visit your file in an\n\
              incognito window in your browser.";
    let zh = "· The file cannot req uire authentication. The di rectory where you upload your HTML file\n\
              m ust be available tO non-logged-in users. You ca n test th is by trying tO visit your file in an\n\
              i ncogn itO window in your browser. 阡 he 《 Q 旦 g 旦旦 tO see.";
    assert!(score_ocr_text(en) > score_ocr_text(zh));
}

#[test]
fn hit_test_prefers_strictly_containing_long_word_over_nearby_short_word() {
    let boxes = vec![
        OcrBox {
            text: "in".into(),
            x: 88,
            y: 50,
            w: 10,
            h: 16,
        },
        OcrBox {
            text: "configuration".into(),
            x: 102,
            y: 50,
            w: 118,
            h: 16,
        },
    ];
    assert_eq!(hit_test(&boxes, 106, 58, 10), Some("configuration".into()));
}

#[test]
fn hit_test_picks_exact_camelcase_subword() {
    let boxes = vec![OcrBox {
        text: "hoverLookupDelay".into(),
        x: 10,
        y: 20,
        w: 160,
        h: 16,
    }];
    assert_eq!(hit_test(&boxes, 85, 28, 8), Some("Lookup".into()));
}

#[test]
fn color_contrast_separates_isoluminant_colored_text() {
    let mut img = RgbImage::from_pixel(40, 20, image::Rgb([70, 70, 70]));
    for x in 12..28 {
        img.put_pixel(x, 10, image::Rgb([40, 80, 210]));
    }
    let cc = extract_color_contrast_crop(&img, 1, 20, 10);
    assert!(cc.get_pixel(20, 10).0[0] < 40);
    assert!(cc.get_pixel(2, 2).0[0] > 230);
}

#[test]
fn group_lines_separates_cards_and_merges_paragraphs() {
    let lines = vec![
        OcrBlock { text: "Because you joined r/FPGA".into(), x: 60, y: 10, w: 180, h: 16, line_count: 1, avg_line_h: 0 },
        OcrBlock { text: "What do you guys do at work?".into(), x: 60, y: 30, w: 220, h: 16, line_count: 1, avg_line_h: 0 },
        OcrBlock { text: "Because you joined r/GeminiAI".into(), x: 60, y: 95, w: 200, h: 16, line_count: 1, avg_line_h: 0 },
        OcrBlock { text: "Show updates".into(), x: 60, y: 180, w: 90, h: 16, line_count: 1, avg_line_h: 0 },
    ];
    let blocks = group_lines_into_blocks(lines);
    assert_eq!(blocks.len(), 3);
    assert_eq!(blocks[0].text, "Because you joined r/FPGA What do you guys do at work?");
    assert_eq!(blocks[1].text, "Because you joined r/GeminiAI");
    assert_eq!(blocks[2].text, "Show updates");
}

#[test]
fn parse_tsv_lines_splits_wide_horizontal_gaps() {
    let tsv = "level\tpage_num\tblock_num\tpar_num\tline_num\tword_num\tleft\ttop\twidth\theight\tconf\ttext\n\
               5\t1\t1\t1\t1\t1\t22\t22\t60\t16\t95\tCancel\n\
               5\t1\t1\t1\t1\t2\t240\t22\t70\t16\t95\tConfirm\n";
    let blocks = parse_tsv_lines(tsv, 1.0, 12);
    assert_eq!(blocks.len(), 2);
    assert_eq!(blocks[0].text, "Cancel");
    assert_eq!(blocks[0].x, 10);
    assert_eq!(blocks[1].text, "Confirm");
    assert_eq!(blocks[1].x, 228);
}

#[test]
fn group_lines_keeps_list_items_and_columns_separate() {
    let lines = vec![
        OcrBlock { text: "• First option".into(), x: 20, y: 10, w: 120, h: 16, line_count: 1, avg_line_h: 0 },
        OcrBlock { text: "• Second option".into(), x: 20, y: 30, w: 130, h: 16, line_count: 1, avg_line_h: 0 },
        OcrBlock { text: "Left col".into(), x: 20, y: 80, w: 70, h: 16, line_count: 1, avg_line_h: 0 },
        OcrBlock { text: "Right col".into(), x: 220, y: 82, w: 80, h: 16, line_count: 1, avg_line_h: 0 },
    ];
    let blocks = group_lines_into_blocks(lines);
    assert_eq!(blocks.len(), 4);
}

#[test]
fn group_lines_keeps_short_vertical_menu_labels_separate() {
    let lines = vec![
        OcrBlock { text: "File".into(), x: 10, y: 10, w: 32, h: 16, line_count: 1, avg_line_h: 0 },
        OcrBlock { text: "Edit".into(), x: 10, y: 33, w: 34, h: 16, line_count: 1, avg_line_h: 0 },
        OcrBlock { text: "View".into(), x: 10, y: 56, w: 38, h: 16, line_count: 1, avg_line_h: 0 },
    ];
    let blocks = group_lines_into_blocks(lines);
    assert_eq!(blocks.len(), 3);
}

#[test]
fn hit_test_segments_mixed_cjk_and_latin_token() {
    let boxes = vec![OcrBox {
        text: "点击Download下载".into(),
        x: 0,
        y: 20,
        w: 120,
        h: 16,
    }];
    assert_eq!(hit_test(&boxes, 55, 28, 8), Some("Download".into()));
    assert_eq!(hit_test(&boxes, 10, 28, 8), Some("点击".into()));
    assert_eq!(hit_test(&boxes, 110, 28, 8), Some("下载".into()));
}

#[test]
fn merge_tight_fragments_across_y_bucket_boundary() {
    let boxes = vec![
        OcrBox {
            text: "Interne".into(),
            x: 10,
            y: 17,
            w: 44,
            h: 14,
        },
        OcrBox {
            text: "t".into(),
            x: 55,
            y: 18,
            w: 6,
            h: 14,
        },
    ];
    let merged = merge_tight_fragments(&boxes);
    assert_eq!(merged.len(), 1);
    assert_eq!(merged[0].text, "Internet");
}

#[test]
fn hit_test_skips_punctuation_box_and_prefers_strong_word() {
    let boxes = vec![
        OcrBox {
            text: "|".into(),
            x: 50,
            y: 20,
            w: 4,
            h: 16,
        },
        OcrBox {
            text: "hello".into(),
            x: 56,
            y: 20,
            w: 40,
            h: 16,
        },
    ];
    assert_eq!(hit_test(&boxes, 52, 28, 8), Some("hello".into()));
}

#[test]
fn consensus_voting_prefers_distinct_passes_over_single_pass_duplicates() {
    let candidates = vec![
        HitCandidate {
            word: "confi".into(),
            direct: true,
            tier: HitTier::Inside,
            x_range: None,
            weight: 18,
            pass_id: 1,
        },
        HitCandidate {
            word: "confi".into(),
            direct: true,
            tier: HitTier::Inside,
            x_range: None,
            weight: 18,
            pass_id: 1,
        },
        HitCandidate {
            word: "config".into(),
            direct: true,
            tier: HitTier::Inside,
            x_range: None,
            weight: 18,
            pass_id: 2,
        },
        HitCandidate {
            word: "config".into(),
            direct: true,
            tier: HitTier::Inside,
            x_range: None,
            weight: 18,
            pass_id: 3,
        },
    ];
    assert_eq!(
        select_best_candidate(&candidates, &HoverOcrHints::default()),
        Some("config".into())
    );
}

#[test]
fn clean_word_token_strips_ui_icons_and_arrows() {
    assert_eq!(clean_word_token("Settings▾"), "Settings");
    assert_eq!(clean_word_token("Next→"), "Next");
    assert_eq!(clean_word_token("HoverDict™"), "HoverDict");
    assert_eq!(clean_word_token("Close×"), "Close");
}

#[test]
fn pad_border_rgb_uses_median_perimeter_color() {
    let dark = RgbImage::from_pixel(10, 10, image::Rgb([24, 28, 36]));
    let padded = preprocess::pad_border_rgb(&dark, 4);
    assert_eq!(padded.dimensions(), (18, 18));
    assert_eq!(padded.get_pixel(0, 0).0, [24, 28, 36]);
}

#[test]
fn mixed_cjk_latin_forbric_beats_en_hallucination_forbric0f() {
    assert!(looks_garbled_latin("Forbric0F"));
    assert!(!looks_garbled_latin("Forbric"));
    assert!(!looks_garbled_latin("LiquidBounce"));

    let candidates = vec![
        HitCandidate {
            word: "Forbric".into(),
            direct: true,
            tier: HitTier::Inside,
            x_range: None,
            weight: 18,
            pass_id: 1,
        },
        HitCandidate {
            word: "Forbric0F".into(),
            direct: true,
            tier: HitTier::Inside,
            x_range: None,
            weight: 18,
            pass_id: 1,
        },
    ];
    assert_eq!(
        select_best_candidate(&candidates, &HoverOcrHints::default()),
        Some("Forbric".into())
    );

    let en_boxes = vec![OcrBox {
        text: "Forbric0F".into(),
        x: 100,
        y: 20,
        w: 75,
        h: 18,
    }];
    let cjk_boxes = vec![OcrBox {
        text: "听".into(),
        x: 155,
        y: 20,
        w: 20,
        h: 18,
    }];
    let kept = word_hit::filter_en_boxes_overlapping_cjk(en_boxes, &cjk_boxes);
    assert!(kept.is_empty());
}

#[test]
fn mixed_cjk_latin_backpo_plus_rt_cjk_merges_to_backport() {
    let boxes = vec![
        OcrBox {
            text: "就可以".into(),
            x: 10,
            y: 20,
            w: 54,
            h: 18,
        },
        OcrBox {
            text: "backpo".into(),
            x: 65,
            y: 20,
            w: 54,
            h: 18,
        },
        OcrBox {
            text: "rt你".into(),
            x: 121,
            y: 20,
            w: 36,
            h: 18,
        },
    ];
    assert_eq!(hit_test(&boxes, 95, 29, 8), Some("backport".into()));
}

#[test]
fn garbled_cjk_en_line_is_rejected_in_favor_of_modloader() {
    let garbled = "fié5modloaderiELiquidBounce%ßjJClQö70";
    assert!(looks_garbled_latin(garbled));
    assert!(!looks_garbled_latin("modloader"));

    let candidates = vec![
        HitCandidate {
            word: garbled.into(),
            direct: true,
            tier: HitTier::Inside,
            x_range: None,
            weight: 18,
            pass_id: 1,
        },
        HitCandidate {
            word: "modloader".into(),
            direct: true,
            tier: HitTier::Inside,
            x_range: None,
            weight: 18,
            pass_id: 1,
        },
    ];
    assert_eq!(
        select_best_candidate(&candidates, &HoverOcrHints::default()),
        Some("modloader".into())
    );
}

#[test]
fn white_text_mask_separates_white_label_from_light_wallpaper_around_drop_shadow() {
    let mut img = RgbImage::from_pixel(40, 24, image::Rgb([185, 195, 205]));
    for x in 12..28 {
        img.put_pixel(x, 13, image::Rgb([40, 45, 50]));
        img.put_pixel(x, 12, image::Rgb([252, 252, 252]));
    }
    let mask = extract_white_text_mask(&img, 1);
    assert_eq!(mask.get_pixel(20, 12).0[0], 0);
    assert_eq!(mask.get_pixel(20, 14).0[0], 255);
    assert_eq!(mask.get_pixel(20, 11).0[0], 255);
}

#[test]
fn group_lines_keeps_paragraph_with_taller_superscript_line_together() {
    let lines = vec![
        OcrBlock {
            text: "A wiki is a form of hypertext publication on the".into(),
            x: 100,
            y: 100,
            w: 420,
            h: 24, // taller due to inline speaker/icon
            line_count: 1,
            avg_line_h: 24,
        },
        OcrBlock {
            text: "internet which is collaboratively edited by its audience".into(),
            x: 100,
            y: 128,
            w: 410,
            h: 17,
            line_count: 1,
            avg_line_h: 17,
        },
        OcrBlock {
            text: "directly through a web browser.[1]".into(),
            x: 100,
            y: 150,
            w: 280,
            h: 21, // taller due to superscript [1]
            line_count: 1,
            avg_line_h: 21,
        },
    ];
    let blocks = group_lines_into_blocks(lines);
    assert_eq!(blocks.len(), 1);
    assert_eq!(blocks[0].line_count, 3);
}

#[test]
fn hover_crop_fingerprint_and_cache_roundtrip() {
    let mut img = RgbImage::from_pixel(200, 80, image::Rgb([245, 245, 245]));
    let fp1 = crop_hover_fingerprint(&img, 100, 40, 1.0);
    let fp2 = crop_hover_fingerprint(&img, 101, 40, 1.0); // within 3px quantization bucket
    assert_eq!(fp1, fp2);

    // Changing pixels around the cursor alters the fingerprint
    for y in 37..43 {
        for x in 90..110 {
            img.put_pixel(x, y, image::Rgb([15, 15, 15]));
        }
    }
    let fp3 = crop_hover_fingerprint(&img, 100, 40, 1.0);
    assert_ne!(fp1, fp3);

    hover_crop_cache_put(fp3, Some("hoverdict".into()));
    assert_eq!(hover_crop_cache_get(fp3), Some(Some("hoverdict".into())));
}

#[test]
fn cjk_period_misread_as_o_returns_none_and_breaks_cjk_word() {
    let boxes = vec![
        OcrBox { text: "模".into(), x: 0, y: 20, w: 18, h: 18 },
        OcrBox { text: "型".into(), x: 18, y: 20, w: 18, h: 18 },
        OcrBox { text: "训".into(), x: 36, y: 20, w: 18, h: 18 },
        OcrBox { text: "练".into(), x: 54, y: 20, w: 18, h: 18 },
        OcrBox { text: "o".into(), x: 72, y: 20, w: 14, h: 18 },
        OcrBox { text: "下".into(), x: 86, y: 20, w: 18, h: 18 },
        OcrBox { text: "一".into(), x: 104, y: 20, w: 18, h: 18 },
    ];
    // Hovering directly on "o" (misread "。") must return None, never "o".
    assert_eq!(hit_test(&boxes, 79, 29, 8), None);
    // Hovering on "练" must segment within "模型训练" -> "训练", not cross "o" into "下".
    assert_eq!(hit_test(&boxes, 63, 29, 8), Some("训练".into()));
}

#[test]
fn cjk_line_segmentation_for_char_by_char_and_single_box() {
    let chars = ["机", "器", "学", "习", "模", "型", "训", "练"];
    let char_boxes: Vec<OcrBox> = chars
        .iter()
        .enumerate()
        .map(|(i, &ch)| OcrBox {
            text: ch.into(),
            x: (i as i32) * 18,
            y: 20,
            w: 18,
            h: 18,
        })
        .collect();
    // Hovering on "学" (x=45) and "习" (x=63) should both yield "学习" (never "习模").
    assert_eq!(hit_test(&char_boxes, 45, 29, 8), Some("学习".into()));
    assert_eq!(hit_test(&char_boxes, 63, 29, 8), Some("学习".into()));
    assert_eq!(hit_test(&char_boxes, 81, 29, 8), Some("模型".into()));
    assert_eq!(hit_test(&char_boxes, 135, 29, 8), Some("训练".into()));

    let single_box = vec![OcrBox {
        text: "机器学习模型训练".into(),
        x: 0,
        y: 20,
        w: 144,
        h: 18,
    }];
    assert_eq!(hit_test(&single_box, 45, 29, 8), Some("学习".into()));
    assert_eq!(hit_test(&single_box, 63, 29, 8), Some("学习".into()));
}

#[test]
fn cjk_punctuation_box_breaks_adjacent_words() {
    let boxes = vec![
        OcrBox { text: "保".into(), x: 0, y: 20, w: 18, h: 18 },
        OcrBox { text: "存".into(), x: 18, y: 20, w: 18, h: 18 },
        OcrBox { text: "，".into(), x: 36, y: 20, w: 18, h: 18 },
        OcrBox { text: "取".into(), x: 54, y: 20, w: 18, h: 18 },
        OcrBox { text: "消".into(), x: 72, y: 20, w: 18, h: 18 },
    ];
    assert_eq!(hit_test(&boxes, 27, 29, 8), Some("保存".into()));
    assert_eq!(hit_test(&boxes, 45, 29, 8), None);
    assert_eq!(hit_test(&boxes, 63, 29, 8), Some("取消".into()));
}

#[test]
fn merge_tight_fragments_does_not_glue_backport_to() {
    let boxes = vec![
        OcrBox { text: "backport".into(), x: 12, y: 20, w: 54, h: 16 },
        OcrBox { text: "to".into(), x: 68, y: 20, w: 12, h: 16 },
    ];
    let merged = merge_tight_fragments(&boxes);
    assert_eq!(merged.len(), 2);
    assert_eq!(merged[0].text, "backport");
    assert_eq!(merged[1].text, "to");
}

#[test]
fn tech_tokens_and_code_identifiers_preserved_and_split_cleanly() {
    assert_eq!(clean_word_token("C++"), "C++");
    assert_eq!(clean_word_token("C#"), "C#");
    assert_eq!(clean_word_token(".NET"), ".NET");
    assert!(is_strong_hit("C++"));
    assert!(is_strong_hit("C#"));

    let cpp_box = vec![OcrBox { text: "C++".into(), x: 10, y: 20, w: 28, h: 16 }];
    assert_eq!(hit_test(&cpp_box, 24, 28, 8), Some("C++".into()));

    let acronym = vec![OcrBox { text: "HTTPServer".into(), x: 0, y: 20, w: 100, h: 16 }];
    assert_eq!(hit_test(&acronym, 15, 28, 8), Some("HTTP".into()));
    assert_eq!(hit_test(&acronym, 70, 28, 8), Some("Server".into()));

    let snake_camel = vec![OcrBox { text: "getUserName_v2".into(), x: 0, y: 20, w: 140, h: 16 }];
    assert_eq!(hit_test(&snake_camel, 45, 28, 8), Some("User".into()));
    assert_eq!(hit_test(&snake_camel, 85, 28, 8), Some("Name".into()));

    let hyphen = vec![OcrBox { text: "well-known".into(), x: 0, y: 20, w: 90, h: 16 }];
    assert_eq!(hit_test(&hyphen, 45, 28, 8), Some("well-known".into()));
}

#[test]
fn blank_whitespace_between_lines_returns_none() {
    let boxes = vec![
        OcrBox { text: "FirstLine".into(), x: 10, y: 10, w: 80, h: 16 },
        OcrBox { text: "SecondLine".into(), x: 10, y: 48, w: 90, h: 16 },
    ];
    // Cursor at y=37 is 11px away from both lines (> tol=8 and > line_ytol=6).
    assert_eq!(hit_test(&boxes, 50, 37, 8), None);
}

#[test]
fn position_aware_fragment_suppression_keeps_distinct_in_and_input() {
    let candidates = vec![
        HitCandidate {
            word: "in".into(),
            direct: true,
            tier: HitTier::Inside,
            x_range: Some((20, 34)),
            weight: 22,
            pass_id: 1,
        },
        HitCandidate {
            word: "in".into(),
            direct: true,
            tier: HitTier::Inside,
            x_range: Some((20, 34)),
            weight: 22,
            pass_id: 2,
        },
        HitCandidate {
            word: "input".into(),
            direct: true,
            tier: HitTier::Near,
            x_range: Some((44, 90)),
            weight: 18,
            pass_id: 3,
        },
    ];
    assert_eq!(
        select_best_candidate(&candidates, &HoverOcrHints::default()),
        Some("in".into())
    );
}

#[test]
fn early_return_rejects_near_tier_and_conflicting_inside_passes() {
    let near_only = vec![
        HitCandidate {
            word: "Internet".into(),
            direct: true,
            tier: HitTier::Near,
            x_range: Some((10, 80)),
            weight: 18,
            pass_id: 1,
        },
        HitCandidate {
            word: "Internet".into(),
            direct: true,
            tier: HitTier::Near,
            x_range: Some((10, 80)),
            weight: 18,
            pass_id: 2,
        },
    ];
    assert_eq!(has_consensus_early_return(&near_only), None);

    let conflict = vec![
        HitCandidate {
            word: "config".into(),
            direct: true,
            tier: HitTier::Inside,
            x_range: Some((10, 60)),
            weight: 18,
            pass_id: 1,
        },
        HitCandidate {
            word: "config".into(),
            direct: true,
            tier: HitTier::Inside,
            x_range: Some((10, 60)),
            weight: 18,
            pass_id: 2,
        },
        HitCandidate {
            word: "confirm".into(),
            direct: true,
            tier: HitTier::Inside,
            x_range: Some((10, 65)),
            weight: 18,
            pass_id: 3,
        },
        HitCandidate {
            word: "confirm".into(),
            direct: true,
            tier: HitTier::Inside,
            x_range: Some((10, 65)),
            weight: 18,
            pass_id: 4,
        },
    ];
    assert_eq!(has_consensus_early_return(&conflict), None);
}

#[test]
fn filter_en_boxes_keeps_clean_word_with_tiny_edge_overlap() {
    let en_boxes = vec![OcrBox {
        text: "Download".into(),
        x: 40,
        y: 20,
        w: 80,
        h: 18,
    }];
    let cjk_boxes = vec![OcrBox {
        text: "件".into(),
        x: 118,
        y: 20,
        w: 18,
        h: 18,
    }];
    let kept = word_hit::filter_en_boxes_overlapping_cjk(en_boxes, &cjk_boxes);
    assert_eq!(kept.len(), 1);
    assert_eq!(kept[0].text, "Download");
}

#[test]
fn mixed_latin_reocr_rect_excludes_flanking_cjk_for_16px_download() {
    let boxes = vec![
        OcrBox { text: "读".into(), x: 13, y: 20, w: 16, h: 16 },
        OcrBox { text: "取".into(), x: 29, y: 20, w: 16, h: 16 },
        OcrBox { text: "Down".into(), x: 47, y: 20, w: 45, h: 16 },
        OcrBox { text: "ad".into(), x: 107, y: 20, w: 19, h: 16 },
        OcrBox { text: "文".into(), x: 126, y: 20, w: 16, h: 16 },
        OcrBox { text: "件".into(), x: 142, y: 20, w: 16, h: 16 },
    ];
    let sets = vec![boxes];
    // Cursor on "Down" (x=80) -> tight crop excludes flanking CJK ("取" ends at 45, "文" starts at 126)
    let rect_on_down = find_mixed_latin_reocr_rect(&sets, 80, 28, 200, 60).unwrap();
    assert_eq!((rect_on_down.0, rect_on_down.2), (45, 126));

    // Cursor in the 15px gap between "Down" and "ad" (x=98) -> also triggers exact same crop
    let rect_in_gap = find_mixed_latin_reocr_rect(&sets, 98, 28, 200, 60).unwrap();
    assert_eq!((rect_in_gap.0, rect_in_gap.2), (45, 126));
}

#[test]
fn mixed_latin_reocr_rect_triggers_on_vertical_bar_glitch_l() {
    let boxes = vec![
        OcrBox { text: "取".into(), x: 29, y: 20, w: 16, h: 14 },
        OcrBox { text: "Down".into(), x: 47, y: 20, w: 36, h: 14 },
        OcrBox { text: "丨".into(), x: 84, y: 20, w: 6, h: 14 },
        OcrBox { text: "oad".into(), x: 91, y: 20, w: 28, h: 14 },
        OcrBox { text: "文".into(), x: 122, y: 20, w: 16, h: 14 },
    ];
    let sets = vec![boxes];
    // Cursor resting directly on '丨' (misread lowercase 'l') still triggers local EN re-OCR
    let rect = find_mixed_latin_reocr_rect(&sets, 87, 27, 200, 60).unwrap();
    assert_eq!((rect.0, rect.2), (45, 122));
}

#[test]
fn vote_coverage_lets_single_pass_download_beat_two_pass_down_fragment() {
    let candidates = vec![
        HitCandidate {
            word: "Down".into(),
            direct: true,
            tier: HitTier::Inside,
            x_range: Some((47, 92)),
            weight: 18,
            pass_id: 1,
        },
        HitCandidate {
            word: "Down".into(),
            direct: true,
            tier: HitTier::Inside,
            x_range: Some((47, 92)),
            weight: 18,
            pass_id: 2,
        },
        HitCandidate {
            word: "Download".into(),
            direct: true,
            tier: HitTier::Inside,
            x_range: Some((47, 126)),
            weight: 28,
            pass_id: 11,
        },
    ];
    assert_eq!(
        select_best_candidate(&candidates, &HoverOcrHints::default()),
        Some("Download".into())
    );
}

#[test]
fn downioad_subword_keeps_narrow_x_range_and_triggers_reocr() {
    let boxes = vec![
        OcrBox { text: "取".into(), x: 184, y: 20, w: 16, h: 18 },
        OcrBox { text: "DownIoad".into(), x: 200, y: 20, w: 80, h: 18 },
        OcrBox { text: "文".into(), x: 280, y: 20, w: 16, h: 18 },
    ];
    // Split subword "Down" must carry its narrow sub-span (200..240), NOT parent (200..280).
    let mut c1 = hit_test_candidate(&boxes, 220, 29, 8, 18).unwrap();
    c1.pass_id = 1;
    assert_eq!(c1.word, "Down");
    assert_eq!(c1.x_range, Some((200, 240)));

    // Single-box internal 'I' flanked by CJK triggers local EN re-OCR on [200, 280].
    let rects = find_mixed_latin_reocr_rects(&[boxes], 220, 29, 400, 60);
    assert!(!rects.is_empty());
    assert_eq!((rects[0].0, rects[0].2), (200, 280));

    // With narrow x_range preserved, single local EN "Download" beats two-pass "Down".
    let mut c2 = c1.clone();
    c2.pass_id = 2;
    let en = HitCandidate {
        word: "Download".into(),
        direct: true,
        tier: HitTier::Inside,
        x_range: Some((200, 280)),
        weight: 28,
        pass_id: 11,
    };
    assert_eq!(
        select_best_candidate(&[c1, c2, en], &HoverOcrHints::default()),
        Some("Download".into())
    );
}

#[test]
fn down10ad_and_download2_trigger_reocr_while_windows11_is_safe() {
    let down10ad = vec![
        OcrBox { text: "取".into(), x: 184, y: 20, w: 16, h: 20 },
        OcrBox { text: "Down10ad".into(), x: 200, y: 20, w: 84, h: 20 },
        OcrBox { text: "文".into(), x: 284, y: 20, w: 16, h: 20 },
    ];
    let r1 = find_mixed_latin_reocr_rects(&[down10ad], 240, 30, 400, 60);
    assert!(!r1.is_empty());
    assert_eq!((r1[0].0, r1[0].2), (200, 284));

    let download2 = vec![
        OcrBox { text: "取".into(), x: 184, y: 20, w: 16, h: 16 },
        OcrBox { text: "Download2".into(), x: 200, y: 20, w: 94, h: 16 },
        OcrBox { text: "件".into(), x: 294, y: 20, w: 16, h: 16 },
    ];
    let r2 = find_mixed_latin_reocr_rects(&[download2], 240, 28, 400, 60);
    assert!(!r2.is_empty());
    assert_eq!((r2[0].0, r2[0].2), (200, 294));

    // Genuine tech token "Windows11" tightly flanked by CJK must NOT trigger false anomaly.
    let win11 = vec![
        OcrBox { text: "装".into(), x: 184, y: 20, w: 16, h: 16 },
        OcrBox { text: "Windows11".into(), x: 200, y: 20, w: 88, h: 16 },
        OcrBox { text: "系".into(), x: 288, y: 20, w: 16, h: 16 },
    ];
    assert!(find_mixed_latin_reocr_rects(&[win11], 240, 28, 400, 60).is_empty());
}

#[test]
fn pseudo_cjk_min_inside_broken_latin_produces_continuous_outer_cjk_rect() {
    // SimSun 18px case: 读 / 取 / D / 。 / 皿 / 1 / 。 / ad / 文 / 件
    let boxes = vec![
        OcrBox { text: "读".into(), x: 171, y: 20, w: 16, h: 18 },
        OcrBox { text: "取".into(), x: 187, y: 20, w: 16, h: 18 },
        OcrBox { text: "D".into(), x: 204, y: 20, w: 10, h: 18 },
        OcrBox { text: "。".into(), x: 215, y: 20, w: 5, h: 18 },
        OcrBox { text: "皿".into(), x: 221, y: 20, w: 19, h: 18 },
        OcrBox { text: "1".into(), x: 241, y: 20, w: 5, h: 18 },
        OcrBox { text: "。".into(), x: 247, y: 20, w: 5, h: 18 },
        OcrBox { text: "ad".into(), x: 253, y: 20, w: 24, h: 18 },
        OcrBox { text: "文".into(), x: 277, y: 20, w: 16, h: 18 },
        OcrBox { text: "件".into(), x: 293, y: 20, w: 16, h: 18 },
    ];
    let rects = find_mixed_latin_reocr_rects(&[boxes], 240, 29, 400, 60);
    assert!(!rects.is_empty());
    // First proposal must be the continuous outer CJK boundary [203, 277], skipping pseudo-CJK '皿'.
    assert_eq!((rects[0].0, rects[0].2), (203, 277));
}

#[test]
fn real_cjk_connector_and_separate_english_segments_stay_isolated() {
    // Real CJK connector "和" in "输入A和B保存" must NOT be crossed.
    let connector = vec![
        OcrBox { text: "输".into(), x: 10, y: 20, w: 16, h: 16 },
        OcrBox { text: "入".into(), x: 26, y: 20, w: 16, h: 16 },
        OcrBox { text: "A".into(), x: 44, y: 20, w: 10, h: 16 },
        OcrBox { text: "和".into(), x: 56, y: 20, w: 16, h: 16 },
        OcrBox { text: "B".into(), x: 74, y: 20, w: 10, h: 16 },
        OcrBox { text: "保".into(), x: 86, y: 20, w: 16, h: 16 },
        OcrBox { text: "存".into(), x: 102, y: 20, w: 16, h: 16 },
    ];
    assert_eq!(hit_test(&connector, 64, 28, 8), Some("和".into()));

    // Two distinct English words separated by CJK ("读取Download文件并点击Save按钮") must NOT merge.
    let two_words = vec![
        OcrBox { text: "取".into(), x: 29, y: 20, w: 16, h: 16 },
        OcrBox { text: "Down".into(), x: 47, y: 20, w: 45, h: 16 },
        OcrBox { text: "ad".into(), x: 107, y: 20, w: 19, h: 16 },
        OcrBox { text: "文".into(), x: 126, y: 20, w: 16, h: 16 },
        OcrBox { text: "件".into(), x: 142, y: 20, w: 16, h: 16 },
        OcrBox { text: "Save".into(), x: 190, y: 20, w: 36, h: 16 },
        OcrBox { text: "按".into(), x: 226, y: 20, w: 16, h: 16 },
    ];
    let rects = find_mixed_latin_reocr_rects(&[two_words], 80, 28, 300, 60);
    assert!(!rects.is_empty());
    assert_eq!((rects[0].0, rects[0].2), (45, 126));
}

#[test]
fn sliding_window_preprocess_matches_integral_image_exactly() {
    use image::{GrayImage, Luma, Rgb};

    fn ref_integral_preprocess(rgb: &RgbImage, scale: f32) -> GrayImage {
        let gray0 = image::imageops::grayscale(rgb);
        let scale_f = scale.max(1.0);
        let gray = if scale_f > 1.01 {
            let nw = ((gray0.width() as f32 * scale_f).round() as u32).max(1);
            let nh = ((gray0.height() as f32 * scale_f).round() as u32).max(1);
            image::imageops::resize(&gray0, nw, nh, image::imageops::FilterType::Triangle)
        } else {
            gray0
        };
        let w = gray.width() as usize;
        let h = gray.height() as usize;
        let stride = w + 1;
        let mut sat = vec![0u64; stride * (h + 1)];
        for y in 0..h {
            let mut row_sum = 0u64;
            for x in 0..w {
                row_sum += gray.get_pixel(x as u32, y as u32).0[0] as u64;
                sat[(y + 1) * stride + (x + 1)] = sat[y * stride + (x + 1)] + row_sum;
            }
        }
        let radius = (9.0 * scale_f).round() as isize;
        let mut out = GrayImage::new(w as u32, h as u32);
        for y in 0..h {
            let y0 = (y as isize - radius).max(0) as usize;
            let y1 = (y as isize + radius + 1).min(h as isize) as usize;
            for x in 0..w {
                let x0 = (x as isize - radius).max(0) as usize;
                let x1 = (x as isize + radius + 1).min(w as isize) as usize;
                let area = ((x1 - x0) * (y1 - y0)).max(1) as u64;
                let sum = sat[y1 * stride + x1] + sat[y0 * stride + x0]
                    - sat[y0 * stride + x1]
                    - sat[y1 * stride + x0];
                let local_mean = (sum / area) as i32;
                let v = gray.get_pixel(x as u32, y as u32).0[0] as i32;
                let diff = if local_mean < 128 {
                    v - local_mean
                } else {
                    local_mean - v
                };
                let px = if diff <= 6 {
                    255u8
                } else if diff >= 60 {
                    0u8
                } else {
                    (((60 - diff) * 255) / 54) as u8
                };
                out.put_pixel(x as u32, y as u32, Luma([px]));
            }
        }
        out
    }

    for (w, h, scale) in [(17, 13, 1.0f32), (65, 41, 1.5), (93, 55, 2.0)] {
        let mut img = RgbImage::new(w, h);
        for y in 0..h {
            for x in 0..w {
                let v = ((x * 37 + y * 73 + (x ^ y) * 11) % 256) as u8;
                img.put_pixel(x, y, Rgb([v, v.wrapping_add(30), v.wrapping_sub(20)]));
            }
        }
        let actual = preprocess_crop_f32(&img, scale);
        let expected = ref_integral_preprocess(&img, scale);
        assert_eq!(actual.dimensions(), expected.dimensions());
        assert_eq!(
            actual.as_raw(),
            expected.as_raw(),
            "sliding-window preprocess must be bit-identical for {w}x{h} @ {scale}x"
        );
    }
}

#[test]
fn trim_uniform_margins_and_ink_refinement_tighten_boxes_safely() {
    use image::Rgb;

    // 1. Large white canvas with small dark text block at (20, 51, 117, 13)
    let mut canvas = RgbImage::from_pixel(1200, 600, Rgb([255, 255, 255]));
    for y in 51..64 {
        for x in 20..137 {
            canvas.put_pixel(x, y, Rgb([10, 10, 10]));
        }
    }
    let (ox, oy, cropped) = trim_uniform_margins(&canvas).expect("should trim large margins");
    assert_eq!((ox, oy), (4, 35));
    assert_eq!(cropped.dimensions(), (149, 45));

    // Bloated Tesseract box (21, 47, 120, 26) must tighten to exact ink (20/21..137, 51..64)
    let mut blk = OcrBlock {
        text: "截图识别与位置测试".into(),
        x: 20,
        y: 47,
        w: 120,
        h: 26,
        line_count: 1,
        avg_line_h: 26,
    };
    refine_line_box_to_ink(&canvas, &mut blk);
    assert_eq!((blk.x, blk.y, blk.w, blk.h), (20, 51, 117, 13));

    // 2. Complex/textured background must NOT shrink the box
    let mut noisy = RgbImage::new(200, 80);
    for y in 0..80 {
        for x in 0..200 {
            let v = if (x + y) % 2 == 0 { 240 } else { 40 };
            noisy.put_pixel(x, y, Rgb([v, v, v]));
        }
    }
    let mut blk2 = OcrBlock {
        text: "Test".into(),
        x: 20,
        y: 20,
        w: 80,
        h: 24,
        line_count: 1,
        avg_line_h: 24,
    };
    refine_line_box_to_ink(&noisy, &mut blk2);
    assert_eq!((blk2.x, blk2.y, blk2.w, blk2.h), (20, 20, 80, 24));
}

#[test]
#[ignore]
fn bench_review_ocr_and_memory() {
    let dir = std::env::var("HOVERDICT_BENCH_DIR").expect("set HOVERDICT_BENCH_DIR");
    for i in 0..4 {
        let im = image::open(format!("{dir}/ocr_case_{i}.png"))
            .unwrap()
            .into_rgb8();
        match ocr_rgb_blocks(&im).unwrap() {
            OcrBlocksOutcome::Blocks { blocks, .. } => {
                for b in blocks {
                    println!("case {i} {:?} {} {} {} {}", b.text, b.x, b.y, b.w, b.h);
                }
            }
            _ => println!("case {i} empty"),
        }
    }
    let stats = |stage: &str| {
        if let Ok(s) = std::fs::read_to_string("/proc/self/status") {
            let vals: Vec<&str> = s
                .lines()
                .filter(|l| l.starts_with("VmRSS") || l.starts_with("VmHWM"))
                .collect();
            println!("mem {stage}: {vals:?}");
        }
    };
    stats("start");
    for i in 0..5 {
        let im = image::open(format!("{dir}/ocr_case_3.png"))
            .unwrap()
            .into_rgb8();
        let res = ocr_rgb_blocks(&im).unwrap();
        drop(res);
        drop(im);
        #[cfg(all(target_os = "linux", target_env = "gnu"))]
        unsafe {
            extern "C" {
                fn malloc_trim(pad: usize) -> std::ffi::c_int;
            }
            let _ = malloc_trim(0);
        }
        stats(&format!("after_{i}"));
    }
}

#[test]
#[ignore]
fn bench_review2_240_labels() {
    let dir = std::env::var("HOVERDICT_BENCH_DIR").expect("set HOVERDICT_BENCH_DIR");
    let expected: std::collections::HashSet<&str> = [
        "Settings", "Search", "File", "Open", "Save", "Close", "Network", "System", "Display",
        "Help", "Enable", "Cancel",
    ]
    .into_iter()
    .collect();
    let mut total_blocks = 0usize;
    let mut exact_match = 0usize;
    let mut mismatches = Vec::new();
    for i in 4..24 {
        let im = image::open(format!("{dir}/label_case_{i}.png"))
            .unwrap()
            .into_rgb8();
        let OcrBlocksOutcome::Blocks { blocks, .. } = ocr_rgb_blocks(&im).unwrap() else {
            panic!("case {i} empty");
        };
        for b in &blocks {
            total_blocks += 1;
            if expected.contains(b.text.as_str()) {
                exact_match += 1;
            } else {
                mismatches.push(format!("img {i}: {:?}", b.text));
            }
        }
        let json_blocks: Vec<String> = blocks
            .iter()
            .map(|b| format!("{},{},{},{},{}", b.x, b.y, b.w, b.h, b.text.replace(' ', "_")))
            .collect();
        println!(
            "LABEL_DATA {i} {} {} {}",
            im.width(),
            im.height(),
            json_blocks.join(" ")
        );
    }
    println!("SUMMARY total={total_blocks} exact={exact_match} mismatches={mismatches:?}");
    assert_eq!(total_blocks, 240);
}

#[test]
fn clean_cjk_punctuation_spaces_trims_only_single_cjk_punct_gaps() {
    assert_eq!(clean_cjk_punctuation_spaces("中文 ， 测试 。"), "中文，测试。");
    assert_eq!(
        clean_cjk_punctuation_spaces("“ 识别 ” 、 【 文字 】"),
        "“识别”、【文字】"
    );
    assert_eq!(clean_cjk_punctuation_spaces("测试 ， 123"), "测试， 123");
    for unchanged in [
        "Ctrl + Shift + Z",
        "中文 OCR 1.25",
        "甲  ，  乙",
        "甲\n。\t乙",
        "Hi, world!",
        "“A” “B”",
        "中文\n“A” “B”",
    ] {
        assert_eq!(clean_cjk_punctuation_spaces(unchanged), unchanged);
    }
    assert_eq!(clean_ocr_text("中 文 ， 测 试 。"), "中文，测试。");
    assert_eq!(clean_ocr_text("中文 ， 标题\n“A” “B”"), "中文，标题\n“A” “B”");
}

#[test]
fn estimate_median_line_height_distinguishes_small_and_large_text_bands() {
    let blank = RgbImage::from_pixel(120, 80, image::Rgb([255, 255, 255]));
    assert_eq!(estimate_median_line_height(&blank), None);

    let make_band = |h: u32, band_h: u32, transitions: u32, diff: u8| -> RgbImage {
        let mut img = RgbImage::from_pixel(120, h, image::Rgb([255, 255, 255]));
        let lo = 255u8.saturating_sub(diff);
        for y in (h - band_h)..h {
            let mut cur = 255u8;
            for i in 0..transitions {
                cur = if cur == 255 { lo } else { 255 };
                img.put_pixel(10 + i, y, image::Rgb([cur, cur, cur]));
            }
            for x in (10 + transitions)..120 {
                img.put_pixel(x, y, image::Rgb([cur, cur, cur]));
            }
        }
        img
    };

    // Edge threshold (5 vs 6 transitions) and luma threshold (28 vs 29) + last-row without white margin
    assert_eq!(estimate_median_line_height(&make_band(30, 12, 5, 255)), None);
    assert_eq!(estimate_median_line_height(&make_band(30, 12, 6, 28)), None);
    assert_eq!(
        estimate_median_line_height(&make_band(30, 12, 6, 29)),
        Some(12)
    );

    // Height boundary checks: 17/18, 35/36, 100/120/160
    assert_eq!(estimate_median_line_height(&make_band(40, 17, 6, 255)), Some(17));
    assert_eq!(estimate_median_line_height(&make_band(40, 18, 6, 255)), Some(18));
    assert_eq!(estimate_median_line_height(&make_band(60, 35, 6, 255)), Some(35));
    assert_eq!(estimate_median_line_height(&make_band(60, 36, 6, 255)), Some(36));
    assert_eq!(estimate_median_line_height(&make_band(150, 120, 6, 255)), Some(120));
    assert_eq!(choose_tesseract_scale(400, 100, Some(35)), 3.0);
    assert_eq!(choose_tesseract_scale(400, 100, Some(36)), 1.0);
    assert_eq!(choose_tesseract_scale(400, 100, Some(120)), 1.0);
}

#[test]
fn preprocess_crop_around_handles_bright_backgrounds_without_overflow_or_blackout() {
    use image::Rgb;

    for v in [0u8, 245, 246, 254, 255] {
        let img = RgbImage::from_pixel(64, 32, Rgb([v, v, v]));
        for scale in [1u32, 2] {
            let out = preprocess_crop_around(&img, scale, 32, 16);
            assert_eq!(out.dimensions(), (64 * scale, 32 * scale));
            // Solid bright stays bright (never wraps or NaNs to 0); solid black inverts to bright.
            let min_px = out.as_raw().iter().copied().min().unwrap_or(0);
            assert!(
                min_px >= 240,
                "solid v={v} scale={scale} unexpectedly darkened to min_px={min_px}"
            );
        }
    }

    // Threshold span boundary checks: spans 9, 10 must skip stretch; span 11 stretches.
    for span in [9u8, 10, 11] {
        let mut img = RgbImage::from_pixel(60, 20, Rgb([255, 255, 255]));
        let low = 255 - span;
        for y in 0..20 {
            for x in 0..10 {
                img.put_pixel(x, y, Rgb([low, low, low]));
            }
        }
        let out = preprocess_crop_around(&img, 1, 30, 10);
        let min_px = out.as_raw().iter().copied().min().unwrap_or(255);
        if span <= 10 {
            assert_eq!(min_px, low, "span={span} should skip contrast stretch");
        } else {
            assert!(min_px < 10, "span={span} should stretch dark pixels near 0, got {min_px}");
        }
    }
}

#[test]
fn pure_english_adjacent_words_do_not_trigger_mixed_script_reocr() {
    // H02: Two ordinary space-separated English words with no nearby CJK must not trigger re-OCR.
    let pure_en = vec![
        OcrBox { text: "Hello".into(), x: 100, y: 20, w: 40, h: 16 },
        OcrBox { text: "world".into(), x: 148, y: 20, w: 40, h: 16 },
    ];
    let rects = find_mixed_latin_reocr_rects(&[pure_en], 120, 28, 480, 60);
    assert!(
        rects.is_empty(),
        "pure English adjacent words should not trigger mixed-script re-OCR: {rects:?}"
    );
}

#[test]
fn tech_tokens_survive_splitting_scoring_voting_and_word_routing() {
    // H03: C++, C#, F#, g++, .NET must not be penalized as garbled or split apart.
    for tok in ["C++", "C#", "F#", "g++", ".NET"] {
        assert!(!looks_garbled_latin(tok), "{tok} flagged as garbled");
        assert!(score_ocr_text(tok) > 0, "{tok} had non-positive score");
        assert!(is_strong_hit(tok), "{tok} not strong hit");
        assert!(
            crate::core::text::is_single_word_query(tok),
            "{tok} not routed as single word"
        );
    }

    // Two independent Inside votes for "C++" must beat a single Near vote for "Beta".
    let cands = vec![
        HitCandidate {
            word: "C++".into(),
            direct: true,
            tier: HitTier::Inside,
            x_range: Some((100, 128)),
            weight: 18,
            pass_id: 1,
        },
        HitCandidate {
            word: "C++".into(),
            direct: true,
            tier: HitTier::Inside,
            x_range: Some((100, 128)),
            weight: 18,
            pass_id: 2,
        },
        HitCandidate {
            word: "Beta".into(),
            direct: true,
            tier: HitTier::Near,
            x_range: Some((140, 175)),
            weight: 24,
            pass_id: 3,
        },
    ];
    assert_eq!(
        select_best_candidate(&cands, &HoverOcrHints::default()).as_deref(),
        Some("C++")
    );
    assert_eq!(
        has_consensus_early_return(&cands).as_deref(),
        Some("C++")
    );

    // Mixed CJK + tech token box keeps "C++" and ".NET" intact under cursor.
    let mixed_cpp = vec![OcrBox {
        text: "学习C++编程".into(),
        x: 0,
        y: 20,
        w: 94,
        h: 18,
    }];
    assert_eq!(hit_test(&mixed_cpp, 47, 29, 6).as_deref(), Some("C++"));

    let mixed_dotnet = vec![OcrBox {
        text: "安装.NET框架".into(),
        x: 0,
        y: 20,
        w: 104,
        h: 18,
    }];
    assert_eq!(hit_test(&mixed_dotnet, 52, 29, 6).as_deref(), Some(".NET"));
}

#[test]
fn ambiguous_uia_fuzzy_tie_does_not_rewrite_ocr_word() {
    // H04: "cast" is distance 1 from both "Cart" and "Cost"; must NOT arbitrarily pick first.
    let cand = vec![HitCandidate {
        word: "cast".into(),
        direct: true,
        tier: HitTier::Inside,
        x_range: Some((100, 130)),
        weight: 24,
        pass_id: 1,
    }];
    let hints1 = HoverOcrHints {
        uia_words: vec!["Cart".into(), "Cost".into()],
        ..Default::default()
    };
    let hints2 = HoverOcrHints {
        uia_words: vec!["Cost".into(), "Cart".into()],
        ..Default::default()
    };
    assert_eq!(select_best_candidate(&cand, &hints1).as_deref(), Some("cast"));
    assert_eq!(select_best_candidate(&cand, &hints2).as_deref(), Some("cast"));
}

#[test]
fn single_box_cjk_punctuation_preserves_non_clickable_boundary() {
    // H06: "保存，取消" at x=[0,90) -> comma occupies [36,54), center x=45 must return None,
    // while left hits "保存" and right hits "取消".
    let single = vec![OcrBox {
        text: "保存，取消".into(),
        x: 0,
        y: 20,
        w: 90,
        h: 18,
    }];
    assert_eq!(hit_test(&single, 45, 29, 6), None);
    let left = hit_test(&single, 18, 29, 6);
    assert!(
        left.as_deref().is_some_and(|w| w.contains('保') || w.contains('存')),
        "expected left CJK word, got {left:?}"
    );
    let right = hit_test(&single, 72, 29, 6);
    assert!(
        right.as_deref().is_some_and(|w| w.contains('取') || w.contains('消')),
        "expected right CJK word, got {right:?}"
    );
}

#[test]
fn hover_fingerprint_distinguishes_desktop_icon_label_and_long_word_suffix() {
    use image::Rgb;

    // H07: Two crops identical around cursor (200, 60) but differing at y+50 (desktop label)
    // and at x+110 (long word suffix) must produce distinct fingerprints.
    let img_a = RgbImage::from_pixel(480, 160, Rgb([240, 240, 240]));
    let mut img_b = img_a.clone();
    for y in 106..118 {
        for x in 180..220 {
            img_b.put_pixel(x, y, Rgb([20, 20, 20]));
        }
    }
    let fp_desk_a = crop_hover_fingerprint_with_opts(&img_a, 200, 60, 1.0, true);
    let fp_desk_b = crop_hover_fingerprint_with_opts(&img_b, 200, 60, 1.0, true);
    assert_ne!(
        fp_desk_a, fp_desk_b,
        "desktop fingerprint must capture icon label at y+50"
    );

    // Same pixels, different is_desktop mode must differ.
    let fp_norm_a = crop_hover_fingerprint_with_opts(&img_a, 200, 60, 1.0, false);
    assert_ne!(fp_desk_a, fp_norm_a);

    // Long word suffix difference at x+110 (outside old +-80 window).
    let mut img_c = img_a.clone();
    for y in 52..68 {
        for x in 305..330 {
            img_c.put_pixel(x, y, Rgb([10, 10, 10]));
        }
    }
    let fp_suf_a = crop_hover_fingerprint_with_opts(&img_a, 200, 60, 1.0, false);
    let fp_suf_c = crop_hover_fingerprint_with_opts(&img_c, 200, 60, 1.0, false);
    assert_ne!(
        fp_suf_a, fp_suf_c,
        "fingerprint must detect long word suffix changes beyond +-80px"
    );
}

#[test]
fn extract_white_text_mask_matches_reference_implementation() {
    use image::{imageops, GrayImage, Luma, Rgb};

    fn reference_white_text_mask(rgb: &RgbImage, scale: u32) -> GrayImage {
        let (ow, oh) = rgb.dimensions();
        if ow == 0 || oh == 0 {
            return GrayImage::new(0, 0);
        }
        let scale_u = scale.max(1);
        let ow_u = ow as usize;
        let oh_u = oh as usize;
        let mut lum_orig = vec![0u32; ow_u * oh_u];
        for (x, y, px) in rgb.enumerate_pixels() {
            let r = px.0[0] as u32;
            let g = px.0[1] as u32;
            let b = px.0[2] as u32;
            lum_orig[y as usize * ow_u + x as usize] = (r * 299 + g * 587 + b * 114) / 1000;
        }
        let mut sorted = lum_orig.clone();
        sorted.sort_unstable();
        let bg_lum = sorted[sorted.len() / 2];
        let lum_low = (bg_lum + 16).clamp(170, 214);
        let lum_high = (lum_low + 26).min(242);

        let mut has_dark_halo = vec![false; ow_u * oh_u];
        for y in 0..oh_u {
            let y0 = y.saturating_sub(3);
            let y1 = (y + 3).min(oh_u - 1);
            for x in 0..ow_u {
                let cur = lum_orig[y * ow_u + x];
                if cur <= 150 {
                    continue;
                }
                let x0 = x.saturating_sub(3);
                let x1 = (x + 3).min(ow_u - 1);
                let mut min_nb = 255u32;
                for ny in y0..=y1 {
                    for nx in x0..=x1 {
                        min_nb = min_nb.min(lum_orig[ny * ow_u + nx]);
                    }
                }
                if min_nb + 45 < cur {
                    has_dark_halo[y * ow_u + x] = true;
                }
            }
        }

        let owned;
        let scaled = if scale_u > 1 {
            owned = imageops::resize(rgb, ow * scale_u, oh * scale_u, imageops::FilterType::Triangle);
            &owned
        } else {
            rgb
        };
        let (w, h) = scaled.dimensions();
        let mut out = GrayImage::new(w, h);
        for (x, y, px) in scaled.enumerate_pixels() {
            let r = px.0[0] as u32;
            let g = px.0[1] as u32;
            let b = px.0[2] as u32;
            let lum = (r * 299 + g * 587 + b * 114) / 1000;
            let sat = r.max(g).max(b) - r.min(g).min(b);
            let ox = ((x / scale_u) as usize).min(ow_u - 1);
            let oy = ((y / scale_u) as usize).min(oh_u - 1);
            let px_v = if sat < 65 && has_dark_halo[oy * ow_u + ox] && lum > lum_low {
                if lum >= lum_high {
                    0u8
                } else {
                    let span = (lum_high - lum_low).max(1);
                    (((lum_high - lum) * 255) / span) as u8
                }
            } else {
                255u8
            };
            out.put_pixel(x, y, Luma([px_v]));
        }
        out
    }

    // 1. White text with dark halo on mixed mid-tone background
    let mut mixed = RgbImage::from_pixel(32, 24, Rgb([120, 125, 130]));
    for y in 6..18 {
        for x in 6..26 {
            mixed.put_pixel(x, y, Rgb([20, 20, 20]));
        }
    }
    for y in 9..15 {
        for x in 9..23 {
            mixed.put_pixel(x, y, Rgb([245, 248, 250]));
        }
    }
    // Also add an anti-aliased edge pixel and a saturated bright pixel (sat >= 65)
    mixed.put_pixel(9, 9, Rgb([195, 195, 195]));
    mixed.put_pixel(10, 10, Rgb([255, 255, 100]));

    assert_eq!(
        extract_white_text_mask(&mixed, 1).as_raw(),
        reference_white_text_mask(&mixed, 1).as_raw()
    );
    assert_eq!(
        extract_white_text_mask(&mixed, 2).as_raw(),
        reference_white_text_mask(&mixed, 2).as_raw()
    );

    // 2. Uniform bright page (early-exit fast path)
    let bright = RgbImage::from_pixel(24, 16, Rgb([245, 245, 245]));
    assert_eq!(
        extract_white_text_mask(&bright, 2).as_raw(),
        reference_white_text_mask(&bright, 2).as_raw()
    );

    // 3. Dark-only low-contrast image (no bright pixels -> early exit)
    let dark = RgbImage::from_pixel(24, 16, Rgb([40, 42, 44]));
    assert_eq!(
        extract_white_text_mask(&dark, 1).as_raw(),
        reference_white_text_mask(&dark, 1).as_raw()
    );
}

#[test]
fn outer_punctuation_splits_cjk_period_and_returns_none_over_period() {
    // "hover。" in a single box: hovering on "hover" returns "hover", hovering on "。" returns None.
    let boxes = vec![OcrBox {
        text: "hover。".into(),
        x: 66,
        y: 50,
        w: 84,
        h: 18,
    }];
    assert_eq!(hit_test(&boxes, 100, 59, 6).as_deref(), Some("hover"));
    assert_eq!(hit_test(&boxes, 144, 59, 6), None);

    // Tech token with trailing CJK period stays intact on body and returns None on period.
    let tech = vec![OcrBox {
        text: "C++。".into(),
        x: 10,
        y: 20,
        w: 56,
        h: 18,
    }];
    assert_eq!(hit_test(&tech, 24, 29, 6).as_deref(), Some("C++"));
    assert_eq!(hit_test(&tech, 58, 29, 6), None);
}

#[test]
fn separate_tiny_baseline_period_misread_does_not_merge_into_hover() {
    // Separate boxes: "hover" (h=18, y=50..68) + tiny lowered "o" (h=7, y=61..68)
    let boxes = vec![
        OcrBox {
            text: "hover".into(),
            x: 66,
            y: 50,
            w: 72,
            h: 18,
        },
        OcrBox {
            text: "o".into(),
            x: 140,
            y: 61,
            w: 7,
            h: 7,
        },
    ];
    let merged = merge_tight_fragments(&boxes);
    assert_eq!(merged.len(), 2, "tiny lowered period 'o' must not glue into hover");
    assert_eq!(hit_test(&boxes, 100, 59, 6).as_deref(), Some("hover"));
    assert_eq!(hit_test(&boxes, 143, 64, 6), None);
}

#[test]
fn vote_does_not_let_single_hovero_crush_hover_and_blocks_early_return() {
    let candidates = vec![
        HitCandidate {
            word: "hover".into(),
            direct: true,
            tier: HitTier::Inside,
            x_range: Some((66, 138)),
            weight: 22,
            pass_id: 1,
        },
        HitCandidate {
            word: "hover".into(),
            direct: true,
            tier: HitTier::Inside,
            x_range: Some((66, 138)),
            weight: 22,
            pass_id: 2,
        },
        HitCandidate {
            word: "hovero".into(),
            direct: true,
            tier: HitTier::Inside,
            x_range: Some((66, 149)),
            weight: 18,
            pass_id: 3,
        },
    ];
    assert_eq!(has_consensus_early_return(&candidates), None);
    assert_eq!(
        select_best_candidate(&candidates, &HoverOcrHints::default()).as_deref(),
        Some("hover")
    );
}

#[test]
fn trailing_cjk_period_pixel_detector_recovers_hover_and_protects_real_o_words() {
    use image::Rgb;

    // Synthesize "hover。" on light background: 5 letters (h=12..18, center ~60.5) + 7x7 period
    // lowered by 3.5px (y=61..67, center=64.0) with 1px blank gap, matching real screenshot geometry.
    for (bg, fg) in [
        (Rgb([255, 255, 255]), Rgb([20, 20, 20])),
        (Rgb([24, 24, 28]), Rgb([235, 235, 240])),
    ] {
        let mut img = RgbImage::from_pixel(200, 100, bg);
        let glyphs = [
            (70..80, 49..67),  // h (18px)
            (84..95, 55..67),  // o (12px)
            (99..109, 55..67), // v (12px)
            (113..124, 55..67), // e (12px)
            (128..136, 55..67), // r (12px)
            (142..149, 61..68), // 。(7x7, center 64.0 vs med 60.5 -> drop 3.5/12 = 0.292 >= 0.25)
        ];
        for (xr, yr) in glyphs {
            for y in yr {
                for x in xr.clone() {
                    img.put_pixel(x, y, fg);
                }
            }
        }
        // Cursor on word body -> trims misread 'o' to "hover"
        assert_eq!(
            hover::refine_trailing_cjk_period_misread(&img, 100, 60, 1.0, "hovero".into(), Some((68, 150))),
            Some("hover".into())
        );
        // Cursor directly on the period -> returns None
        assert_eq!(
            hover::refine_trailing_cjk_period_misread(&img, 145, 64, 1.0, "hovero".into(), Some((68, 150))),
            None
        );

        // Real word "hello" where trailing 'o' is full x-height (12x12 at y=55..67) -> untouched!
        let mut real_o = RgbImage::from_pixel(200, 100, bg);
        let hello_glyphs = [
            (70..80, 49..67),  // h
            (84..95, 55..67),  // e
            (99..105, 49..67), // l
            (109..115, 49..67), // l
            (119..131, 55..67), // o (12x12, same height & center as 'e')
        ];
        for (xr, yr) in hello_glyphs {
            for y in yr {
                for x in xr.clone() {
                    real_o.put_pixel(x, y, fg);
                }
            }
        }
        assert_eq!(
            hover::refine_trailing_cjk_period_misread(&real_o, 100, 60, 1.0, "hello".into(), Some((68, 134))),
            Some("hello".into())
        );
    }
}
