use image::RgbImage;
use std::sync::Once;
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, CreateCompatibleDC, CreateDIBSection, CreateRectRgn, DeleteDC,
    DeleteObject, EndPaint, GdiFlush, GetDC, GetRegionData, GetUpdateRgn, InvalidateRect,
    ReleaseDC, SelectObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, HBITMAP, HDC,
    PAINTSTRUCT, RGNDATA, RGNDATAHEADER, SRCCOPY,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, ReleaseCapture, SetCapture, SetFocus, VK_CONTROL, VK_ESCAPE, VK_LWIN,
    VK_MENU, VK_RWIN, VK_SHIFT,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW,
    GetSystemMetrics, GetWindowLongPtrW, KillTimer, LoadCursorW, PostQuitMessage,
    RegisterClassExW, SetForegroundWindow, SetTimer, SetWindowLongPtrW, SetWindowPos,
    ShowWindow, TranslateMessage, GWLP_USERDATA, HWND_TOPMOST, IDC_CROSS, MSG,
    SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
    SWP_SHOWWINDOW, SW_SHOW, WM_DESTROY, WM_ERASEBKGND, WM_KEYDOWN, WM_LBUTTONDOWN,
    WM_LBUTTONUP, WM_MOUSEMOVE, WM_PAINT, WM_RBUTTONDOWN, WM_TIMER, WNDCLASSEXW,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP, WS_VISIBLE,
};

const CLASS_NAME: &[u16] = &[
    b'H' as u16, b'o' as u16, b'v' as u16, b'e' as u16, b'r' as u16, b'D' as u16, b'i' as u16,
    b'c' as u16, b't' as u16, b'S' as u16, b'n' as u16, b'i' as u16, b'p' as u16, 0,
];

/// Max height of the reusable top-down scratch DIB band used to composite dirty strips.
const PAINT_BAND_MAX_H: i32 = 256;
/// Ghost gold selection border (#FFCF22 -> BGRA [0x22, 0xCF, 0xFF, 0xFF]).
const BORDER_BGRA: [u8; 4] = [0x22, 0xCF, 0xFF, 0xFF];
/// Half-pad around changed selection edges to cover the 2px selection border cleanly.
const DIRTY_EDGE_PAD: i32 = 3;

struct SnipState {
    vw: i32,
    vh: i32,
    /// Top-down 32-bpp BGRA pixels of the captured virtual screen (`vw * vh * 4` bytes).
    orig_bits: *const u8,
    /// Reusable `vw * paint_h` top-down scratch DIB DC and pixel buffer for dirty-strip paint.
    paint_dc: HDC,
    paint_bits: *mut u8,
    paint_h: i32,
    dragging: bool,
    start_x: i32,
    start_y: i32,
    cur_x: i32,
    cur_y: i32,
    selected: Option<(i32, i32, i32, i32)>,
}

#[inline]
fn dim_span(src: &[u8], dst: &mut [u8]) {
    for (s, d) in src.as_chunks::<4>().0.iter().zip(dst.as_chunks_mut::<4>().0) {
        d[0] = ((s[0] as u16 * 165) >> 8) as u8;
        d[1] = ((s[1] as u16 * 165) >> 8) as u8;
        d[2] = ((s[2] as u16 * 165) >> 8) as u8;
        d[3] = 0xFF;
    }
}

#[inline]
fn fill_gold_span(dst: &mut [u8]) {
    for d in dst.as_chunks_mut::<4>().0 {
        *d = BORDER_BGRA;
    }
}

/// Composite and blit a single dirty rectangle directly from `orig_bits` into `hdc`
/// using the reusable `paint_bmp` band buffer (zero full-screen dim/back DDBs).
unsafe fn paint_dirty_rect(hdc: HDC, st: &SnipState, rect: RECT) {
    let rx0 = rect.left.clamp(0, st.vw);
    let ry0 = rect.top.clamp(0, st.vh);
    let rx1 = rect.right.clamp(0, st.vw);
    let ry1 = rect.bottom.clamp(0, st.vh);
    let rw = rx1 - rx0;
    let rh = ry1 - ry0;
    if rw <= 0 || rh <= 0 {
        return;
    }

    let sel = if st.dragging {
        let sx0 = st.start_x.min(st.cur_x).clamp(0, st.vw);
        let sy0 = st.start_y.min(st.cur_y).clamp(0, st.vh);
        let sx1 = st.start_x.max(st.cur_x).clamp(0, st.vw);
        let sy1 = st.start_y.max(st.cur_y).clamp(0, st.vh);
        if sx1 > sx0 && sy1 > sy0 {
            Some((sx0, sy0, sx1, sy1))
        } else {
            None
        }
    } else {
        None
    };

    let vw_us = st.vw as usize;
    let rw_us = rw as usize;
    let mut by = ry0;
    while by < ry1 {
        let bh = (ry1 - by).min(st.paint_h);
        for dy in 0..bh {
            let sy = by + dy;
            let src_row = std::slice::from_raw_parts(
                st.orig_bits.add((sy as usize * vw_us + rx0 as usize) * 4),
                rw_us * 4,
            );
            let dst_row = std::slice::from_raw_parts_mut(
                st.paint_bits.add((dy as usize * vw_us) * 4),
                rw_us * 4,
            );

            match sel {
                Some((sx0, sy0, sx1, sy1)) if sy >= sy0 - 1 && sy <= sy1 => {
                    let bx0 = (sx0 - 1).clamp(rx0, rx1);
                    let bx1 = (sx1 + 1).clamp(rx0, rx1);
                    if sy <= sy0 || sy >= sy1 - 1 {
                        // Top or bottom 2px border row
                        let p0 = (bx0 - rx0) as usize * 4;
                        let p1 = (bx1 - rx0) as usize * 4;
                        dim_span(&src_row[..p0], &mut dst_row[..p0]);
                        fill_gold_span(&mut dst_row[p0..p1]);
                        dim_span(&src_row[p1..], &mut dst_row[p1..]);
                    } else {
                        // Interior row: dimmed left | 2px gold | raw interior | 2px gold | dimmed right
                        let lx1 = (sx0 + 1).clamp(bx0, bx1);
                        let rx_in = (sx1 - 1).clamp(lx1, bx1);
                        let p0 = (bx0 - rx0) as usize * 4;
                        let p1 = (lx1 - rx0) as usize * 4;
                        let p2 = (rx_in - rx0) as usize * 4;
                        let p3 = (bx1 - rx0) as usize * 4;
                        dim_span(&src_row[..p0], &mut dst_row[..p0]);
                        fill_gold_span(&mut dst_row[p0..p1]);
                        dst_row[p1..p2].copy_from_slice(&src_row[p1..p2]);
                        fill_gold_span(&mut dst_row[p2..p3]);
                        dim_span(&src_row[p3..], &mut dst_row[p3..]);
                    }
                }
                _ => dim_span(src_row, dst_row),
            }
        }
        BitBlt(hdc, rx0, by, rw, bh, st.paint_dc, 0, 0, SRCCOPY);
        // Ensure GDI finishes reading `paint_bits` before the next band overwrites it.
        GdiFlush();
        by += bh;
    }
}

/// Extract the exact disjoint rectangles of a `COMPLEXREGION` update region before `BeginPaint`
/// collapses `ps.rcPaint` to their bounding box.
unsafe fn extract_complex_update_rects(hwnd: HWND) -> Option<Vec<RECT>> {
    let rgn = CreateRectRgn(0, 0, 0, 0);
    if rgn.is_null() {
        return None;
    }
    let kind = GetUpdateRgn(hwnd, rgn, 0);
    // COMPLEXREGION == 3
    let rects = if kind == 3 {
        let needed = GetRegionData(rgn, 0, std::ptr::null_mut());
        let hdr_size = std::mem::size_of::<RGNDATAHEADER>();
        if (needed as usize) >= hdr_size {
            let mut words = vec![0u32; (needed as usize).div_ceil(4)];
            let got = GetRegionData(rgn, needed, words.as_mut_ptr() as *mut RGNDATA);
            if (got as usize) >= hdr_size {
                let hdr = &*(words.as_ptr() as *const RGNDATAHEADER);
                let count = hdr.nCount as usize;
                let max_rects = (got as usize - hdr_size) / std::mem::size_of::<RECT>();
                let n = count.min(max_rects);
                if n > 0 {
                    let rect_ptr = (words.as_ptr() as *const u8).add(hdr_size) as *const RECT;
                    Some(std::slice::from_raw_parts(rect_ptr, n).to_vec())
                } else {
                    None
                }
            } else {
                None
            }
        } else {
            None
        }
    } else {
        None
    };
    DeleteObject(rgn as _);
    rects
}

/// Compute up to 4 thin changed-edge delta strips when dragging the selection rectangle from
/// `(ox0, oy0, ox1, oy1)` to `(nx0, ny0, nx1, ny1)`.
fn compute_selection_dirty_strips(
    old: (i32, i32, i32, i32),
    new: (i32, i32, i32, i32),
    vw: i32,
    vh: i32,
) -> Vec<RECT> {
    let (ox0, oy0, ox1, oy1) = old;
    let (nx0, ny0, nx1, ny1) = new;
    if old == new {
        return Vec::new();
    }
    let old_empty = ox1 <= ox0 || oy1 <= oy0;
    let new_empty = nx1 <= nx0 || ny1 <= ny0;
    let clamp_rect = |l: i32, t: i32, r: i32, b: i32| -> Option<RECT> {
        let left = l.clamp(0, vw);
        let top = t.clamp(0, vh);
        let right = r.clamp(0, vw);
        let bottom = b.clamp(0, vh);
        (right > left && bottom > top).then_some(RECT {
            left,
            top,
            right,
            bottom,
        })
    };

    if old_empty {
        return clamp_rect(
            nx0 - DIRTY_EDGE_PAD,
            ny0 - DIRTY_EDGE_PAD,
            nx1 + DIRTY_EDGE_PAD,
            ny1 + DIRTY_EDGE_PAD,
        )
        .into_iter()
        .collect();
    }
    if new_empty {
        return clamp_rect(
            ox0 - DIRTY_EDGE_PAD,
            oy0 - DIRTY_EDGE_PAD,
            ox1 + DIRTY_EDGE_PAD,
            oy1 + DIRTY_EDGE_PAD,
        )
        .into_iter()
        .collect();
    }

    let ux0 = ox0.min(nx0) - DIRTY_EDGE_PAD;
    let uy0 = oy0.min(ny0) - DIRTY_EDGE_PAD;
    let ux1 = ox1.max(nx1) + DIRTY_EDGE_PAD;
    let uy1 = oy1.max(ny1) + DIRTY_EDGE_PAD;
    let mut out = Vec::with_capacity(4);
    if ox0 != nx0 {
        if let Some(r) = clamp_rect(
            ox0.min(nx0) - DIRTY_EDGE_PAD,
            uy0,
            ox0.max(nx0) + DIRTY_EDGE_PAD,
            uy1,
        ) {
            out.push(r);
        }
    }
    if ox1 != nx1 {
        if let Some(r) = clamp_rect(
            ox1.min(nx1) - DIRTY_EDGE_PAD,
            uy0,
            ox1.max(nx1) + DIRTY_EDGE_PAD,
            uy1,
        ) {
            out.push(r);
        }
    }
    if oy0 != ny0 {
        if let Some(r) = clamp_rect(
            ux0,
            oy0.min(ny0) - DIRTY_EDGE_PAD,
            ux1,
            oy0.max(ny0) + DIRTY_EDGE_PAD,
        ) {
            out.push(r);
        }
    }
    if oy1 != ny1 {
        if let Some(r) = clamp_rect(
            ux0,
            oy1.min(ny1) - DIRTY_EDGE_PAD,
            ux1,
            oy1.max(ny1) + DIRTY_EDGE_PAD,
        ) {
            out.push(r);
        }
    }
    out
}

unsafe extern "system" fn snip_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut SnipState;
    if ptr.is_null() {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    let st = &mut *ptr;

    match msg {
        WM_ERASEBKGND => 1,
        WM_KEYDOWN => {
            if wparam == VK_ESCAPE as usize {
                DestroyWindow(hwnd);
                return 0;
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_RBUTTONDOWN | WM_TIMER => {
            DestroyWindow(hwnd);
            0
        }
        WM_LBUTTONDOWN => {
            let x = (lparam as u32 & 0xFFFF) as i16 as i32;
            let y = ((lparam as u32 >> 16) & 0xFFFF) as i16 as i32;
            st.dragging = true;
            st.start_x = x;
            st.start_y = y;
            st.cur_x = x;
            st.cur_y = y;
            SetCapture(hwnd);
            0
        }
        WM_MOUSEMOVE => {
            if st.dragging {
                let nx = (lparam as u32 & 0xFFFF) as i16 as i32;
                let ny = ((lparam as u32 >> 16) & 0xFFFF) as i16 as i32;
                if nx == st.cur_x && ny == st.cur_y {
                    return 0;
                }
                let old = (
                    st.start_x.min(st.cur_x).clamp(0, st.vw),
                    st.start_y.min(st.cur_y).clamp(0, st.vh),
                    st.start_x.max(st.cur_x).clamp(0, st.vw),
                    st.start_y.max(st.cur_y).clamp(0, st.vh),
                );
                st.cur_x = nx;
                st.cur_y = ny;
                let new = (
                    st.start_x.min(st.cur_x).clamp(0, st.vw),
                    st.start_y.min(st.cur_y).clamp(0, st.vh),
                    st.start_x.max(st.cur_x).clamp(0, st.vw),
                    st.start_y.max(st.cur_y).clamp(0, st.vh),
                );
                for strip in compute_selection_dirty_strips(old, new, st.vw, st.vh) {
                    InvalidateRect(hwnd, &strip, 0);
                }
            }
            0
        }
        WM_LBUTTONUP => {
            if st.dragging {
                st.dragging = false;
                ReleaseCapture();
                let x = (lparam as u32 & 0xFFFF) as i16 as i32;
                let y = ((lparam as u32 >> 16) & 0xFFFF) as i16 as i32;
                st.cur_x = x;
                st.cur_y = y;
                let x0 = st.start_x.min(x).clamp(0, st.vw);
                let y0 = st.start_y.min(y).clamp(0, st.vh);
                let x1 = st.start_x.max(x).clamp(0, st.vw);
                let y1 = st.start_y.max(y).clamp(0, st.vh);
                if x1 - x0 >= 8 && y1 - y0 >= 8 {
                    st.selected = Some((x0, y0, x1, y1));
                }
                DestroyWindow(hwnd);
            }
            0
        }
        WM_PAINT => {
            // Query complex update region BEFORE BeginPaint collapses it into `ps.rcPaint`.
            let complex_rects = extract_complex_update_rects(hwnd);
            let mut ps: PAINTSTRUCT = std::mem::zeroed();
            let hdc = BeginPaint(hwnd, &mut ps);
            if let Some(rects) = complex_rects {
                for r in rects {
                    paint_dirty_rect(hdc, st, r);
                }
            } else {
                paint_dirty_rect(hdc, st, ps.rcPaint);
            }
            EndPaint(hwnd, &ps);
            0
        }
        WM_DESTROY => {
            KillTimer(hwnd, 1);
            PostQuitMessage(0);
            0
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

fn wait_modifiers_released() {
    let deadline = Instant::now() + Duration::from_millis(350);
    let mods = [
        VK_CONTROL as i32,
        VK_MENU as i32,
        VK_SHIFT as i32,
        VK_LWIN as i32,
        VK_RWIN as i32,
    ];
    while Instant::now() < deadline {
        let any_down = mods
            .iter()
            .any(|&vk| (unsafe { GetAsyncKeyState(vk) } as u16 & 0x8000) != 0);
        if !any_down {
            return;
        }
        std::thread::sleep(Duration::from_millis(12));
    }
}

unsafe fn create_topdown_dib(hdc: HDC, w: i32, h: i32) -> Option<(HBITMAP, *mut u8)> {
    let mut bmi: BITMAPINFO = std::mem::zeroed();
    bmi.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
    bmi.bmiHeader.biWidth = w;
    bmi.bmiHeader.biHeight = -h; // top-down
    bmi.bmiHeader.biPlanes = 1;
    bmi.bmiHeader.biBitCount = 32;
    bmi.bmiHeader.biCompression = BI_RGB;
    let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
    let bmp = CreateDIBSection(
        hdc,
        &bmi,
        DIB_RGB_COLORS,
        &mut bits,
        std::ptr::null_mut(),
        0,
    );
    if bmp.is_null() || bits.is_null() {
        if !bmp.is_null() {
            DeleteObject(bmp as _);
        }
        return None;
    }
    Some((bmp, bits as *mut u8))
}

pub fn capture_area() -> Option<(RgbImage, [i32; 4])> {
    wait_modifiers_released();

    unsafe {
        static REG: Once = Once::new();
        REG.call_once(|| {
            let mut wc: WNDCLASSEXW = std::mem::zeroed();
            wc.cbSize = std::mem::size_of::<WNDCLASSEXW>() as u32;
            wc.lpfnWndProc = Some(snip_wnd_proc);
            wc.hCursor = LoadCursorW(std::ptr::null_mut(), IDC_CROSS);
            wc.lpszClassName = CLASS_NAME.as_ptr();
            RegisterClassExW(&wc);
        });

        let vx = GetSystemMetrics(SM_XVIRTUALSCREEN);
        let vy = GetSystemMetrics(SM_YVIRTUALSCREEN);
        let vw = GetSystemMetrics(SM_CXVIRTUALSCREEN).max(1);
        let vh = GetSystemMetrics(SM_CYVIRTUALSCREEN).max(1);

        let hdc_screen = GetDC(std::ptr::null_mut());
        if hdc_screen.is_null() {
            return None;
        }

        let paint_h = vh.min(PAINT_BAND_MAX_H);
        let orig_dc = CreateCompatibleDC(hdc_screen);
        let paint_dc = CreateCompatibleDC(hdc_screen);
        let orig_dib = create_topdown_dib(hdc_screen, vw, vh);
        let paint_dib = create_topdown_dib(hdc_screen, vw, paint_h);

        let (orig_bmp, orig_bits, paint_bmp, paint_bits) =
            match (orig_dc.is_null(), paint_dc.is_null(), orig_dib, paint_dib) {
                (false, false, Some((ob, op)), Some((pb, pp))) => (ob, op, pb, pp),
                (_, _, od, pd) => {
                    if let Some((ob, _)) = od {
                        DeleteObject(ob as _);
                    }
                    if let Some((pb, _)) = pd {
                        DeleteObject(pb as _);
                    }
                    if !orig_dc.is_null() {
                        DeleteDC(orig_dc);
                    }
                    if !paint_dc.is_null() {
                        DeleteDC(paint_dc);
                    }
                    ReleaseDC(std::ptr::null_mut(), hdc_screen);
                    return None;
                }
            };

        let old_orig = SelectObject(orig_dc, orig_bmp as _);
        let captured = !old_orig.is_null()
            && BitBlt(orig_dc, 0, 0, vw, vh, hdc_screen, vx, vy, SRCCOPY) != 0;
        if captured {
            GdiFlush();
        }
        if !old_orig.is_null() {
            SelectObject(orig_dc, old_orig);
        }
        DeleteDC(orig_dc);

        let old_paint = SelectObject(paint_dc, paint_bmp as _);
        let display_ready = captured && !old_paint.is_null();

        let mut state = SnipState {
            vw,
            vh,
            orig_bits: orig_bits as *const u8,
            paint_dc,
            paint_bits,
            paint_h,
            dragging: false,
            start_x: 0,
            start_y: 0,
            cur_x: 0,
            cur_y: 0,
            selected: None,
        };

        if display_ready {
            let hwnd = CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
                CLASS_NAME.as_ptr(),
                std::ptr::null(),
                WS_POPUP | WS_VISIBLE,
                vx,
                vy,
                vw,
                vh,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null(),
            );
            if !hwnd.is_null() {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, (&mut state as *mut SnipState) as isize);
                ShowWindow(hwnd, SW_SHOW);
                SetWindowPos(hwnd, HWND_TOPMOST, vx, vy, vw, vh, SWP_SHOWWINDOW);
                SetForegroundWindow(hwnd);
                SetFocus(hwnd);
                SetTimer(hwnd, 1, 60_000, None);
                InvalidateRect(hwnd, std::ptr::null(), 0);

                let mut msg: MSG = std::mem::zeroed();
                while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
                    TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
        }

        // Release paint band GDI resources immediately before building the cropped RgbImage.
        if !old_paint.is_null() {
            SelectObject(paint_dc, old_paint);
        }
        DeleteDC(paint_dc);
        DeleteObject(paint_bmp as _);

        // Extract selected sub-region directly from `orig_bits` (zero crop DDB / BGRA copy).
        let cropped = state.selected.and_then(|(x0, y0, x1, y1)| {
            let cw_i = x1 - x0;
            let ch_i = y1 - y0;
            if cw_i <= 0 || ch_i <= 0 {
                return None;
            }
            let vw_us = vw as usize;
            let cw_us = cw_i as usize;
            let ch_us = ch_i as usize;
            let mut rgb = Vec::with_capacity(cw_us * ch_us * 3);
            for y in y0..y1 {
                let row = std::slice::from_raw_parts(
                    (orig_bits as *const u8).add((y as usize * vw_us + x0 as usize) * 4),
                    cw_us * 4,
                );
                for px in row.as_chunks::<4>().0 {
                    rgb.push(px[2]);
                    rgb.push(px[1]);
                    rgb.push(px[0]);
                }
            }
            let img = RgbImage::from_raw(cw_i as u32, ch_i as u32, rgb)?;
            Some((img, [vx + x0, vy + y0, cw_i, ch_i]))
        });

        DeleteObject(orig_bmp as _);
        ReleaseDC(std::ptr::null_mut(), hdc_screen);

        cropped
    }
}

#[cfg(test)]
mod tests {
    use super::compute_selection_dirty_strips;

    #[test]
    fn dirty_strips_only_cover_changed_edges_during_drag() {
        // Dragging bottom-right corner by (+8, +6) on a 400x300 selection yields only 2 thin strips
        // (right edge + bottom edge), far smaller than the full 408x306 bounding box.
        let strips = compute_selection_dirty_strips((100, 100, 500, 400), (100, 100, 508, 406), 1920, 1080);
        assert_eq!(strips.len(), 2);
        let strip_area: i64 = strips
            .iter()
            .map(|r| (r.right - r.left) as i64 * (r.bottom - r.top) as i64)
            .sum();
        assert!(strip_area < 15_000, "expected thin edge strips, got area={strip_area}");

        // Identical selection produces zero dirty strips.
        assert!(compute_selection_dirty_strips((100, 100, 500, 400), (100, 100, 500, 400), 1920, 1080).is_empty());
    }
}
