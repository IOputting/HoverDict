//! One keyed, non-interactive surface. Only text patches, the selection border
//! and the status card are opaque. The live game shows through everywhere else.
use crate::flows::game_overlay::Block;
use windows_sys::{
    core::w,
    Win32::{Foundation::RECT, Graphics::Gdi::*},
};

// COLORREF is 0x00BBGGRR. Match the Slint Theme and SnipWindow colors.
pub(super) const KEY: u32 = 0x00010203;
const GOLD: u32 = 0x0022cfff;
const INK: u32 = 0x000a1a25;

pub(super) enum Content {
    Empty,
    Selection {
        size: i32,
        extra: i32,
    },
    Caption {
        text: Vec<u16>,
        size: i32,
        dark: bool,
    },
    Blocks(Vec<Block>),
}

fn color(hex: &str, fallback: u32) -> u32 {
    let Ok(rgb) = u32::from_str_radix(hex.trim_start_matches('#'), 16) else {
        return fallback;
    };
    let bgr = rgb.swap_bytes() >> 8;
    if bgr == KEY {
        bgr ^ 1
    } else {
        bgr
    }
}

fn rect(x: i32, y: i32, w: i32, h: i32) -> RECT {
    RECT {
        left: x,
        top: y,
        right: x + w,
        bottom: y + h,
    }
}

unsafe fn rounded(dc: HDC, r: RECT, fill: u32, outline: u32, radius: i32) {
    SetDCBrushColor(dc, fill);
    SetDCPenColor(dc, outline);
    RoundRect(dc, r.left, r.top, r.right, r.bottom, radius * 2, radius * 2);
}

unsafe fn draw(dc: HDC, r: &mut RECT, text: &[u16], size: i32, bold: bool, flags: u32) {
    let weight = if bold { FW_BOLD } else { FW_NORMAL };
    let font = CreateFontW(
        -size,
        0,
        0,
        0,
        weight as i32,
        0,
        0,
        0,
        DEFAULT_CHARSET as u32,
        0,
        0,
        CLEARTYPE_QUALITY as u32,
        0,
        w!("Microsoft YaHei UI"),
    );
    let old = SelectObject(dc, font);
    let wrap = if flags & DT_SINGLELINE == 0 {
        DT_WORDBREAK
    } else {
        0
    };
    DrawTextW(
        dc,
        text.as_ptr(),
        text.len() as i32,
        r,
        DT_NOPREFIX | wrap | flags,
    );
    SelectObject(dc, old);
    DeleteObject(font);
}

pub(super) unsafe fn measure(
    dc: HDC,
    text: &[u16],
    width: i32,
    size: i32,
    bold: bool,
) -> (i32, i32) {
    let mut bounds = rect(0, 0, width, 0);
    draw(dc, &mut bounds, text, size, bold, DT_CALCRECT);
    (bounds.right, bounds.bottom)
}

unsafe fn patch(dc: HDC, block: &Block) {
    let [x, y, w, h] = block.rect;
    if w < 2 || h < 2 {
        return;
    }
    let bg = color(&block.bg, 0xffffff);
    let compact = w < 48 || h < 22;
    rounded(dc, rect(x, y, w, h), bg, bg, if compact { 2 } else { 4 });
    let pad = if w < 16 {
        0
    } else if compact {
        2
    } else {
        4
    };
    let width = w - 2 * pad;
    let text: Vec<_> = block.text.encode_utf16().collect();
    // Measure the actual fallback font and wrapping, including CJK. Never
    // expand across another label or draw outside the user's selected region.
    let mut high = block.line_height.clamp(9, 96).min(h);
    let mut low = high.min(9);
    while low < high {
        let mid = high - (high - low) / 2;
        let (tw, th) = measure(dc, &text, width, mid, block.bold);
        if tw <= width && th <= h {
            low = mid;
        } else {
            high = mid - 1;
        }
    }
    let (_, th) = measure(dc, &text, width, low, block.bold);
    let inset = ((h - th) / 2).max(0);
    let mut label = rect(x + pad, y + inset, width, h - inset);
    SetTextColor(dc, color(&block.fg, INK));
    draw(dc, &mut label, &text, low, block.bold, DT_END_ELLIPSIS);
}

pub(super) unsafe fn render(dc: HDC, r: RECT, content: &Content) {
    let saved = SaveDC(dc);
    let brush = GetStockObject(DC_BRUSH);
    SelectObject(dc, brush);
    SelectObject(dc, GetStockObject(DC_PEN));
    SetDCBrushColor(dc, KEY);
    FillRect(dc, &r, brush);
    SetBkMode(dc, TRANSPARENT as i32);
    match content {
        Content::Empty => {}
        Content::Selection { size, extra } => {
            let (size, extra) = (*size, *extra);
            let mut border = RECT { top: extra, ..r };
            SetDCBrushColor(dc, GOLD);
            for _ in 0..(size / 6).clamp(2, 4) {
                if border.left >= border.right || border.top >= border.bottom {
                    break;
                }
                FrameRect(dc, &border, brush);
                border.left += 1;
                border.top += 1;
                border.right -= 1;
                border.bottom -= 1;
            }
            if extra > 0 {
                let dims: Vec<_> = format!("{} × {}", r.right, r.bottom - extra)
                    .encode_utf16()
                    .collect();
                let mut badge = rect(0, 0, size * 8, extra - 3);
                rounded(dc, badge, 0x001e1c1c, 0x001e1c1c, 5);
                SetTextColor(dc, 0xffffff);
                draw(
                    dc,
                    &mut badge,
                    &dims,
                    size,
                    false,
                    DT_CENTER | DT_VCENTER | DT_SINGLELINE,
                );
            }
        }
        Content::Caption { text, size, dark } => {
            let size = *size;
            let (bg, edge, fg) = if *dark {
                (0x002a2929, 0x00595758, 0x00eef6fa)
            } else {
                (0x00ffffff, 0x00bfc5c9, 0x001c1f21)
            };
            rounded(dc, r, bg, edge, size * 3 / 4);
            let d = size * 3 / 2;
            let mut mark = rect(size * 3 / 4, (r.bottom - d) / 2, d, d);
            rounded(dc, mark, GOLD, GOLD, d / 3);
            SetTextColor(dc, INK);
            draw(
                dc,
                &mut mark,
                &['译' as u16],
                size,
                true,
                DT_CENTER | DT_VCENTER | DT_SINGLELINE,
            );
            SetTextColor(dc, fg);
            let width = r.right - size * 4;
            let (_, th) = measure(dc, text, width, size, false);
            let top = ((r.bottom - th) / 2).max(size / 3);
            let mut body = rect(size * 3, top, width, r.bottom - top - size / 3);
            draw(dc, &mut body, text, size, false, DT_END_ELLIPSIS);
        }
        Content::Blocks(blocks) => {
            for block in blocks {
                patch(dc, block);
            }
        }
    }
    RestoreDC(dc, saved);
}

#[test]
fn game_patches_leave_gaps_transparent_and_use_sampled_colors() {
    let content = Content::Blocks(vec![Block {
        rect: [12, 20, 90, 26],
        line_height: 19,
        bg: "#112233".into(),
        fg: "#ffffff".into(),
        bold: false,
        text: "继续".into(),
    }]);
    unsafe {
        let screen = GetDC(std::ptr::null_mut());
        let dc = CreateCompatibleDC(screen);
        let bitmap = CreateCompatibleBitmap(screen, 128, 64);
        ReleaseDC(std::ptr::null_mut(), screen);
        assert!(!bitmap.is_null() && !dc.is_null());
        let old = SelectObject(dc, bitmap);
        let area = rect(0, 0, 128, 64);
        render(dc, area, &content);
        let gap = GetPixel(dc, 3, 3);
        let bg = GetPixel(dc, 97, 31);
        let ink = (24..42).any(|y| (14..50).any(|x| GetPixel(dc, x, y) != bg));
        render(dc, area, &Content::Selection { size: 12, extra: 0 });
        let edge = GetPixel(dc, 0, 10);
        let inside = GetPixel(dc, 53, 26);
        SelectObject(dc, old);
        DeleteObject(bitmap);
        DeleteDC(dc);
        assert_eq!(gap, KEY);
        assert_eq!(bg, 0x332211);
        assert!(ink);
        assert_eq!(edge, GOLD);
        assert_eq!(inside, KEY);
    }
}
