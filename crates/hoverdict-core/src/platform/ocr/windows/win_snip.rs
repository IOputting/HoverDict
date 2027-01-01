use image::RgbImage;
use std::sync::Once;
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, CreatePen, DeleteDC,
    DeleteObject, EndPaint, GetDC, GetDIBits, InvalidateRect, LineTo, MoveToEx, ReleaseDC,
    SelectObject, SetDIBits, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, HBITMAP,
    HDC, PAINTSTRUCT, PS_SOLID, SRCCOPY,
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

struct SnipState {
    vw: i32,
    vh: i32,
    orig_dc: HDC,
    dim_dc: HDC,
    back_dc: HDC,
    dragging: bool,
    start_x: i32,
    start_y: i32,
    cur_x: i32,
    cur_y: i32,
    selected: Option<(i32, i32, i32, i32)>,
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
            InvalidateRect(hwnd, std::ptr::null(), 0);
            0
        }
        WM_MOUSEMOVE => {
            if st.dragging {
                let old_x0 = st.start_x.min(st.cur_x).clamp(0, st.vw);
                let old_y0 = st.start_y.min(st.cur_y).clamp(0, st.vh);
                let old_x1 = st.start_x.max(st.cur_x).clamp(0, st.vw);
                let old_y1 = st.start_y.max(st.cur_y).clamp(0, st.vh);

                st.cur_x = (lparam as u32 & 0xFFFF) as i16 as i32;
                st.cur_y = ((lparam as u32 >> 16) & 0xFFFF) as i16 as i32;

                let new_x0 = st.start_x.min(st.cur_x).clamp(0, st.vw);
                let new_y0 = st.start_y.min(st.cur_y).clamp(0, st.vh);
                let new_x1 = st.start_x.max(st.cur_x).clamp(0, st.vw);
                let new_y1 = st.start_y.max(st.cur_y).clamp(0, st.vh);

                let pad = 4;
                let dirty = RECT {
                    left: (old_x0.min(new_x0) - pad).max(0),
                    top: (old_y0.min(new_y0) - pad).max(0),
                    right: (old_x1.max(new_x1) + pad).min(st.vw),
                    bottom: (old_y1.max(new_y1) + pad).min(st.vh),
                };
                InvalidateRect(hwnd, &dirty, 0);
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
            let mut ps: PAINTSTRUCT = std::mem::zeroed();
            let hdc = BeginPaint(hwnd, &mut ps);
            let px = ps.rcPaint.left.clamp(0, st.vw);
            let py = ps.rcPaint.top.clamp(0, st.vh);
            let pw = (ps.rcPaint.right.clamp(0, st.vw) - px).max(0);
            let ph = (ps.rcPaint.bottom.clamp(0, st.vh) - py).max(0);
            if pw > 0 && ph > 0 {
                BitBlt(st.back_dc, px, py, pw, ph, st.dim_dc, px, py, SRCCOPY);
                if st.dragging {
                    let x0 = st.start_x.min(st.cur_x).clamp(0, st.vw);
                    let y0 = st.start_y.min(st.cur_y).clamp(0, st.vh);
                    let x1 = st.start_x.max(st.cur_x).clamp(0, st.vw);
                    let y1 = st.start_y.max(st.cur_y).clamp(0, st.vh);
                    let w = x1 - x0;
                    let h = y1 - y0;
                    if w > 0 && h > 0 {
                        let ix0 = x0.max(px);
                        let iy0 = y0.max(py);
                        let ix1 = x1.min(px + pw);
                        let iy1 = y1.min(py + ph);
                        if ix1 > ix0 && iy1 > iy0 {
                            BitBlt(
                                st.back_dc,
                                ix0,
                                iy0,
                                ix1 - ix0,
                                iy1 - iy0,
                                st.orig_dc,
                                ix0,
                                iy0,
                                SRCCOPY,
                            );
                        }
                        // Ghost gold selection border (#FFCF22 -> BGR 0x0022CFFF)
                        let pen = CreatePen(PS_SOLID, 2, 0x0022_CFFF);
                        if !pen.is_null() {
                            let old_pen = SelectObject(st.back_dc, pen as _);
                            MoveToEx(st.back_dc, x0, y0, std::ptr::null_mut());
                            LineTo(st.back_dc, x1, y0);
                            LineTo(st.back_dc, x1, y1);
                            LineTo(st.back_dc, x0, y1);
                            LineTo(st.back_dc, x0, y0);
                            SelectObject(st.back_dc, old_pen);
                            DeleteObject(pen as _);
                        }
                    }
                }
                BitBlt(hdc, px, py, pw, ph, st.back_dc, px, py, SRCCOPY);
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

        let orig_dc = CreateCompatibleDC(hdc_screen);
        let dim_dc = CreateCompatibleDC(hdc_screen);
        let back_dc = CreateCompatibleDC(hdc_screen);
        let orig_bmp: HBITMAP = CreateCompatibleBitmap(hdc_screen, vw, vh);
        let dim_bmp: HBITMAP = CreateCompatibleBitmap(hdc_screen, vw, vh);
        let back_bmp: HBITMAP = CreateCompatibleBitmap(hdc_screen, vw, vh);

        if orig_dc.is_null()
            || dim_dc.is_null()
            || back_dc.is_null()
            || orig_bmp.is_null()
            || dim_bmp.is_null()
            || back_bmp.is_null()
        {
            if !orig_bmp.is_null() { DeleteObject(orig_bmp as _); }
            if !dim_bmp.is_null() { DeleteObject(dim_bmp as _); }
            if !back_bmp.is_null() { DeleteObject(back_bmp as _); }
            if !orig_dc.is_null() { DeleteDC(orig_dc); }
            if !dim_dc.is_null() { DeleteDC(dim_dc); }
            if !back_dc.is_null() { DeleteDC(back_dc); }
            ReleaseDC(std::ptr::null_mut(), hdc_screen);
            return None;
        }

        let old_orig = SelectObject(orig_dc, orig_bmp as _);
        let captured = !old_orig.is_null()
            && BitBlt(orig_dc, 0, 0, vw, vh, hdc_screen, vx, vy, SRCCOPY) != 0;
        let detached = captured && !SelectObject(orig_dc, old_orig).is_null();

        // Dim in horizontal strips (<= 256 scanlines at a time) so we never allocate a
        // full virtual-screen heap copy (33–66+ MiB on 4K / dual-4K displays).
        let mut bmi: BITMAPINFO = std::mem::zeroed();
        bmi.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
        bmi.bmiHeader.biWidth = vw;
        bmi.bmiHeader.biHeight = vh; // bottom-up DIB matches GetDIBits/SetDIBits `start` symmetrically
        bmi.bmiHeader.biPlanes = 1;
        bmi.bmiHeader.biBitCount = 32;
        bmi.bmiHeader.biCompression = BI_RGB;

        const STRIP_LINES: i32 = 256;
        let strip_h = vh.min(STRIP_LINES);
        let mut strip_bgra = vec![0u8; (vw as usize) * (strip_h as usize) * 4];
        let mut dimmed = detached;
        if dimmed {
            let mut y = 0;
            while y < vh {
                let lines = (vh - y).min(strip_h);
                let byte_len = (vw as usize) * (lines as usize) * 4;
                let got = GetDIBits(
                    hdc_screen,
                    orig_bmp,
                    y as u32,
                    lines as u32,
                    strip_bgra.as_mut_ptr() as *mut _,
                    &mut bmi,
                    DIB_RGB_COLORS,
                );
                if got != lines {
                    dimmed = false;
                    break;
                }
                for px in strip_bgra[..byte_len].as_chunks_mut::<4>().0 {
                    px[0] = ((px[0] as u16 * 165) >> 8) as u8;
                    px[1] = ((px[1] as u16 * 165) >> 8) as u8;
                    px[2] = ((px[2] as u16 * 165) >> 8) as u8;
                }
                let set = SetDIBits(
                    hdc_screen,
                    dim_bmp,
                    y as u32,
                    lines as u32,
                    strip_bgra.as_ptr() as *const _,
                    &bmi,
                    DIB_RGB_COLORS,
                );
                if set != lines {
                    dimmed = false;
                    break;
                }
                y += lines;
            }
        }
        drop(strip_bgra);

        let mut state = SnipState {
            vw,
            vh,
            orig_dc,
            dim_dc,
            back_dc,
            dragging: false,
            start_x: 0,
            start_y: 0,
            cur_x: 0,
            cur_y: 0,
            selected: None,
        };

        let old_orig_disp = SelectObject(orig_dc, orig_bmp as _);
        let old_dim_disp = SelectObject(dim_dc, dim_bmp as _);
        let old_back_disp = SelectObject(back_dc, back_bmp as _);
        let display_ready = dimmed
            && !old_orig_disp.is_null()
            && !old_dim_disp.is_null()
            && !old_back_disp.is_null();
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

        // Restore stock bitmaps before deleting memory DCs and GDI bitmaps.
        if !old_dim_disp.is_null() {
            SelectObject(dim_dc, old_dim_disp);
        }
        if !old_back_disp.is_null() {
            SelectObject(back_dc, old_back_disp);
        }
        DeleteDC(dim_dc);
        DeleteDC(back_dc);
        DeleteObject(dim_bmp as _);
        DeleteObject(back_bmp as _);

        // Extract only the selected sub-region directly from `orig_dc` so we never hold
        // a full virtual-screen heap copy during selection.
        let cropped = state.selected.and_then(|(x0, y0, x1, y1)| {
            let cw_i = x1 - x0;
            let ch_i = y1 - y0;
            if cw_i <= 0 || ch_i <= 0 {
                return None;
            }
            let crop_dc = CreateCompatibleDC(hdc_screen);
            let crop_bmp = CreateCompatibleBitmap(hdc_screen, cw_i, ch_i);
            if crop_dc.is_null() || crop_bmp.is_null() {
                if !crop_bmp.is_null() {
                    DeleteObject(crop_bmp as _);
                }
                if !crop_dc.is_null() {
                    DeleteDC(crop_dc);
                }
                return None;
            }
            let old_crop = SelectObject(crop_dc, crop_bmp as _);
            let copied = !old_crop.is_null()
                && BitBlt(crop_dc, 0, 0, cw_i, ch_i, orig_dc, x0, y0, SRCCOPY) != 0;
            if !old_crop.is_null() {
                SelectObject(crop_dc, old_crop);
            }
            DeleteDC(crop_dc);
            if !copied {
                DeleteObject(crop_bmp as _);
                return None;
            }
            let mut crop_bmi: BITMAPINFO = std::mem::zeroed();
            crop_bmi.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
            crop_bmi.bmiHeader.biWidth = cw_i;
            crop_bmi.bmiHeader.biHeight = -ch_i;
            crop_bmi.bmiHeader.biPlanes = 1;
            crop_bmi.bmiHeader.biBitCount = 32;
            crop_bmi.bmiHeader.biCompression = BI_RGB;
            let mut crop_bgra = vec![0u8; (cw_i as usize) * (ch_i as usize) * 4];
            let crop_got = GetDIBits(
                hdc_screen,
                crop_bmp,
                0,
                ch_i as u32,
                crop_bgra.as_mut_ptr() as *mut _,
                &mut crop_bmi,
                DIB_RGB_COLORS,
            );
            DeleteObject(crop_bmp as _);
            if crop_got != ch_i {
                return None;
            }
            let mut rgb = Vec::with_capacity((cw_i as usize) * (ch_i as usize) * 3);
            for px in crop_bgra.as_chunks::<4>().0 {
                rgb.push(px[2]);
                rgb.push(px[1]);
                rgb.push(px[0]);
            }
            let img = RgbImage::from_raw(cw_i as u32, ch_i as u32, rgb)?;
            Some((img, [vx + x0, vy + y0, cw_i, ch_i]))
        });

        if !old_orig_disp.is_null() {
            SelectObject(orig_dc, old_orig_disp);
        }
        DeleteDC(orig_dc);
        DeleteObject(orig_bmp as _);
        ReleaseDC(std::ptr::null_mut(), hdc_screen);

        cropped
    }
}
