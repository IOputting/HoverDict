//! Cross-platform exact cursor position probe (Linux X11/XWayland, Windows Win32, macOS CoreGraphics).

#[cfg(target_os = "linux")]
mod imp {
    use std::ffi::{c_char, c_int, c_uint, c_ulong, c_void};
    use std::ptr;
    use std::sync::atomic::{AtomicI64, Ordering};
    use std::sync::{Mutex, OnceLock};
    use std::time::{Duration, Instant};

    use crate::platform::is_wayland;

    static EVDEV_MOTION_X: AtomicI64 = AtomicI64::new(0);
    static EVDEV_MOTION_Y: AtomicI64 = AtomicI64::new(0);
    static LAST_DRAG_DELTA: OnceLock<Mutex<Option<(i32, i32, Instant)>>> = OnceLock::new();

    pub fn record_evdev_motion(dx: i64, dy: i64) {
        if dx != 0 {
            EVDEV_MOTION_X.fetch_add(dx, Ordering::Relaxed);
        }
        if dy != 0 {
            EVDEV_MOTION_Y.fetch_add(dy, Ordering::Relaxed);
        }
    }

    pub fn evdev_motion_snapshot() -> (i64, i64) {
        (
            EVDEV_MOTION_X.load(Ordering::Relaxed),
            EVDEV_MOTION_Y.load(Ordering::Relaxed),
        )
    }

    pub fn record_evdev_drag_delta(dx: i32, dy: i32) {
        let m = LAST_DRAG_DELTA.get_or_init(|| Mutex::new(None));
        if let Ok(mut g) = m.lock() {
            *g = Some((dx, dy, Instant::now()));
        }
    }

    pub fn clear_evdev_drag_delta() {
        let m = LAST_DRAG_DELTA.get_or_init(|| Mutex::new(None));
        if let Ok(mut g) = m.lock() {
            *g = None;
        }
    }

    pub fn take_evdev_drag_delta(max_age: Duration) -> Option<(i32, i32)> {
        let m = LAST_DRAG_DELTA.get_or_init(|| Mutex::new(None));
        let mut g = m.lock().ok()?;
        let (dx, dy, at) = g.take()?;
        if at.elapsed() <= max_age {
            Some((dx, dy))
        } else {
            None
        }
    }

#[repr(C)]
struct XRRMonitorInfo {
    name: c_ulong,
    primary: c_int,
    automatic: c_int,
    noutput: c_int,
    x: c_int,
    y: c_int,
    width: c_int,
    height: c_int,
    mwidth: c_int,
    mheight: c_int,
    outputs: *mut c_ulong,
}

type XRRGetMonitorsFn =
    unsafe extern "C" fn(*mut c_void, c_ulong, c_int, *mut c_int) -> *mut XRRMonitorInfo;
type XRRFreeMonitorsFn = unsafe extern "C" fn(*mut XRRMonitorInfo);

fn x11_lib() -> *mut c_void {
    static LIB: OnceLock<usize> = OnceLock::new();
    *LIB.get_or_init(|| unsafe { libc::dlopen(c"libX11.so.6".as_ptr(), libc::RTLD_LAZY) as usize })
        as *mut c_void
}

fn xrandr_lib() -> *mut c_void {
    static LIB: OnceLock<usize> = OnceLock::new();
    *LIB.get_or_init(|| unsafe { libc::dlopen(c"libXrandr.so.2".as_ptr(), libc::RTLD_LAZY) as usize })
        as *mut c_void
}

/// Returns a list of `(x, y, w, h, is_primary)` for active X11/XWayland monitors via XRandR 1.5.
unsafe fn query_xrandr_monitors(dpy: *mut c_void, root: c_ulong) -> Vec<(i32, i32, i32, i32, bool)> {
    let lib = xrandr_lib();
    if lib.is_null() {
        return Vec::new();
    }
    let Some(get_mons): Option<XRRGetMonitorsFn> = load_sym(lib, b"XRRGetMonitors\0") else {
        return Vec::new();
    };
    let Some(free_mons): Option<XRRFreeMonitorsFn> = load_sym(lib, b"XRRFreeMonitors\0") else {
        return Vec::new();
    };
    let mut n: c_int = 0;
    let ptr = get_mons(dpy, root, 1, &mut n);
    if ptr.is_null() || n <= 0 {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(n as usize);
    for i in 0..(n as usize) {
        let m = &*ptr.add(i);
        if m.width > 0 && m.height > 0 {
            out.push((m.x, m.y, m.width, m.height, m.primary != 0));
        }
    }
    free_mons(ptr);
    out
}

#[repr(C)]
struct XVisualInfo {
    visual: *mut c_void,
    visualid: c_ulong,
    screen: c_int,
    depth: c_int,
    class: c_int,
    red_mask: c_ulong,
    green_mask: c_ulong,
    blue_mask: c_ulong,
    colormap_size: c_int,
    bits_per_rgb: c_int,
}

#[repr(C)]
struct XSetWindowAttributes {
    background_pixmap: c_ulong,
    background_pixel: c_ulong,
    border_pixmap: c_ulong,
    border_pixel: c_ulong,
    bit_gravity: c_int,
    win_gravity: c_int,
    backing_store: c_int,
    backing_planes: c_ulong,
    backing_pixel: c_ulong,
    save_under: c_int,
    event_mask: i64,
    do_not_propagate_mask: i64,
    override_redirect: c_int,
    colormap: c_ulong,
    cursor: c_ulong,
}

const INPUT_OUTPUT: c_uint = 1;
const TRUE_COLOR: c_int = 4;
const CW_BACK_PIXEL: c_ulong = 1 << 1;
const CW_BORDER_PIXEL: c_ulong = 1 << 3;
const CW_OVERRIDE_REDIRECT: c_ulong = 1 << 9;
const CW_COLORMAP: c_ulong = 1 << 13;

type XOpenDisplayFn = unsafe extern "C" fn(*const c_char) -> *mut c_void;
type XCloseDisplayFn = unsafe extern "C" fn(*mut c_void) -> c_int;
type XDefaultScreenFn = unsafe extern "C" fn(*mut c_void) -> c_int;
type XDefaultRootWindowFn = unsafe extern "C" fn(*mut c_void) -> c_ulong;
type XDisplayWidthFn = unsafe extern "C" fn(*mut c_void, c_int) -> c_int;
type XDisplayHeightFn = unsafe extern "C" fn(*mut c_void, c_int) -> c_int;
type XMatchVisualInfoFn =
    unsafe extern "C" fn(*mut c_void, c_int, c_int, c_int, *mut XVisualInfo) -> c_int;
type XInternAtomFn = unsafe extern "C" fn(*mut c_void, *const c_char, c_int) -> c_ulong;
type XChangePropertyFn = unsafe extern "C" fn(
    *mut c_void,
    c_ulong,
    c_ulong,
    c_ulong,
    c_int,
    c_int,
    *const u8,
    c_int,
) -> c_int;
type XCreateColormapFn = unsafe extern "C" fn(*mut c_void, c_ulong, *mut c_void, c_int) -> c_ulong;
type XFreeColormapFn = unsafe extern "C" fn(*mut c_void, c_ulong) -> c_int;
type XCreateWindowFn = unsafe extern "C" fn(
    *mut c_void,
    c_ulong,
    c_int,
    c_int,
    c_uint,
    c_uint,
    c_uint,
    c_int,
    c_uint,
    *mut c_void,
    c_ulong,
    *mut XSetWindowAttributes,
) -> c_ulong;
type XMapRaisedFn = unsafe extern "C" fn(*mut c_void, c_ulong) -> c_int;
type XClearWindowFn = unsafe extern "C" fn(*mut c_void, c_ulong) -> c_int;
type XUnmapWindowFn = unsafe extern "C" fn(*mut c_void, c_ulong) -> c_int;
type XDestroyWindowFn = unsafe extern "C" fn(*mut c_void, c_ulong) -> c_int;
type XSyncFn = unsafe extern "C" fn(*mut c_void, c_int) -> c_int;
type XQueryPointerFn = unsafe extern "C" fn(
    *mut c_void,
    c_ulong,
    *mut c_ulong,
    *mut c_ulong,
    *mut c_int,
    *mut c_int,
    *mut c_int,
    *mut c_int,
    *mut c_uint,
) -> c_int;

unsafe fn load_sym<T>(handle: *mut c_void, name: &[u8]) -> Option<T> {
    let ptr = libc::dlsym(handle, name.as_ptr() as *const c_char);
    if ptr.is_null() {
        None
    } else {
        Some(std::mem::transmute_copy(&ptr))
    }
}

/// Fast 0ms XQueryPointer without mapping any probe window.
/// Reuses a persistent X11 Display connection instead of opening/closing per call.
pub fn query_pointer_fast() -> Option<(i32, i32)> {
    struct FastX11 {
        dpy: *mut c_void,
        root: c_ulong,
        close_display: XCloseDisplayFn,
        query_ptr: XQueryPointerFn,
    }
    unsafe impl Send for FastX11 {}
    impl Drop for FastX11 {
        fn drop(&mut self) {
            if !self.dpy.is_null() {
                unsafe {
                    (self.close_display)(self.dpy);
                }
            }
        }
    }

    static FAST_X11: std::sync::OnceLock<std::sync::Mutex<Option<FastX11>>> =
        std::sync::OnceLock::new();
    let slot = FAST_X11.get_or_init(|| std::sync::Mutex::new(None));
    let mut guard = slot.lock().unwrap_or_else(|e| e.into_inner());

    unsafe {
        if guard.is_none() {
            let lib = x11_lib();
            if lib.is_null() {
                return None;
            }
            let open_display: XOpenDisplayFn = load_sym(lib, b"XOpenDisplay\0")?;
            let close_display: XCloseDisplayFn = load_sym(lib, b"XCloseDisplay\0")?;
            let default_root: XDefaultRootWindowFn = load_sym(lib, b"XDefaultRootWindow\0")?;
            let query_ptr: XQueryPointerFn = load_sym(lib, b"XQueryPointer\0")?;
            let dpy = open_display(ptr::null());
            if dpy.is_null() {
                return None;
            }
            let root = default_root(dpy);
            *guard = Some(FastX11 {
                dpy,
                root,
                close_display,
                query_ptr,
            });
        }
        let conn = guard.as_ref()?;
        let (mut rw, mut cw) = (0 as c_ulong, 0 as c_ulong);
        let (mut rx, mut ry, mut wx, mut wy) = (0, 0, 0, 0);
        let mut mask: c_uint = 0;
        let ok = (conn.query_ptr)(
            conn.dpy, conn.root, &mut rw, &mut cw, &mut rx, &mut ry, &mut wx, &mut wy, &mut mask,
        );
        if ok != 0 {
            Some((rx, ry))
        } else {
            // Re-open on next call if the X11 connection dropped.
            *guard = None;
            None
        }
    }
}

/// Returns `(cursor_x, cursor_y, screen_w, screen_h)` in global coordinates.
/// Uses a 32-bit ARGB visual with alpha=0 pixels so there is ZERO black flash!
pub fn probe_exact_cursor() -> Option<(i32, i32, i32, i32)> {
    unsafe {
        let lib = x11_lib();
        if lib.is_null() {
            return None;
        }
        let open_display: XOpenDisplayFn = load_sym(lib, b"XOpenDisplay\0")?;
        let close_display: XCloseDisplayFn = load_sym(lib, b"XCloseDisplay\0")?;
        let default_screen: XDefaultScreenFn = load_sym(lib, b"XDefaultScreen\0")?;
        let default_root: XDefaultRootWindowFn = load_sym(lib, b"XDefaultRootWindow\0")?;
        let display_w: XDisplayWidthFn = load_sym(lib, b"XDisplayWidth\0")?;
        let display_h: XDisplayHeightFn = load_sym(lib, b"XDisplayHeight\0")?;
        let match_visual: XMatchVisualInfoFn = load_sym(lib, b"XMatchVisualInfo\0")?;
        let intern_atom: XInternAtomFn = load_sym(lib, b"XInternAtom\0")?;
        let change_prop: XChangePropertyFn = load_sym(lib, b"XChangeProperty\0")?;
        let create_cmap: XCreateColormapFn = load_sym(lib, b"XCreateColormap\0")?;
        let free_cmap: XFreeColormapFn = load_sym(lib, b"XFreeColormap\0")?;
        let create_win: XCreateWindowFn = load_sym(lib, b"XCreateWindow\0")?;
        let map_raised: XMapRaisedFn = load_sym(lib, b"XMapRaised\0")?;
        let clear_win: XClearWindowFn = load_sym(lib, b"XClearWindow\0")?;
        let unmap_win: XUnmapWindowFn = load_sym(lib, b"XUnmapWindow\0")?;
        let destroy_win: XDestroyWindowFn = load_sym(lib, b"XDestroyWindow\0")?;
        let sync: XSyncFn = load_sym(lib, b"XSync\0")?;
        let query_ptr: XQueryPointerFn = load_sym(lib, b"XQueryPointer\0")?;

        let dpy = open_display(ptr::null());
        if dpy.is_null() {
            return None;
        }
        let scr = default_screen(dpy);
        let root = default_root(dpy);
        let sw = display_w(dpy, scr).max(1);
        let sh = display_h(dpy, scr).max(1);

        let (mut rw, mut cw) = (0 as c_ulong, 0 as c_ulong);
        let (mut init_x, mut init_y, mut wx, mut wy) = (0, 0, 0, 0);
        let mut mask: c_uint = 0;
        let _ = query_ptr(
            dpy, root, &mut rw, &mut cw, &mut init_x, &mut init_y, &mut wx, &mut wy, &mut mask,
        );

        let mut wins: Vec<c_ulong> = Vec::new();
        let mut cmap: c_ulong = 0;
        if is_wayland() {
            let mut vi: XVisualInfo = std::mem::zeroed();
            if match_visual(dpy, scr, 32, TRUE_COLOR, &mut vi) != 0 && !vi.visual.is_null() {
                cmap = create_cmap(dpy, root, vi.visual, 0);
                let mut attrs: XSetWindowAttributes = std::mem::zeroed();
                attrs.background_pixel = 0; // ARGB 0x00000000 = 100% transparent, ZERO black flash!
                attrs.border_pixel = 0;
                attrs.colormap = cmap;
                attrs.override_redirect = 1;

                // Create one transparent tooltip probe window per active monitor via XRandR so
                // multi-monitor layouts (including offset/stacked displays where (76, 38) falls in
                // dead space) reliably receive `wl_pointer::enter` on EVERY monitor.
                let mons = query_xrandr_monitors(dpy, root);
                let rects: Vec<(i32, i32, c_uint, c_uint)> = if mons.is_empty() {
                    let px = 76.min(sw / 4);
                    let py = 38.min(sh / 4);
                    vec![(px, py, (sw - px).max(1) as c_uint, (sh - py).max(1) as c_uint)]
                } else {
                    mons.into_iter()
                        .map(|(mx, my, mw, mh, is_primary)| {
                            // Keep probe clear of Ubuntu's left Dock (0..76) and GNOME top bar (0..38)
                            // on the primary display; secondary displays only need a tiny 2px inset.
                            let inset_l = if is_primary { 76.min(mw / 4) } else { 2 };
                            let inset_t = if is_primary { 38.min(mh / 4) } else { 2 };
                            let px = mx + inset_l;
                            let py = my + inset_t;
                            let pw = (mw - inset_l).max(1) as c_uint;
                            let ph = (mh - inset_t).max(1) as c_uint;
                            (px, py, pw, ph)
                        })
                        .collect()
                };

                let wm_type = intern_atom(dpy, c"_NET_WM_WINDOW_TYPE".as_ptr(), 0);
                let tooltip_atom = intern_atom(dpy, c"_NET_WM_WINDOW_TYPE_TOOLTIP".as_ptr(), 0);
                let atom_type = intern_atom(dpy, c"ATOM".as_ptr(), 0);

                for (px, py, pw, ph) in rects {
                    let w = create_win(
                        dpy,
                        root,
                        px,
                        py,
                        pw,
                        ph,
                        0,
                        32,
                        INPUT_OUTPUT,
                        vi.visual,
                        CW_BACK_PIXEL | CW_BORDER_PIXEL | CW_OVERRIDE_REDIRECT | CW_COLORMAP,
                        &mut attrs,
                    );
                    if w != 0 {
                        change_prop(
                            dpy,
                            w,
                            wm_type,
                            atom_type,
                            32,
                            0,
                            &tooltip_atom as *const c_ulong as *const u8,
                            1,
                        );
                        map_raised(dpy, w);
                        clear_win(dpy, w);
                        wins.push(w);
                    }
                }

                if !wins.is_empty() {
                    sync(dpy, 0);
                    // Wait for Mutter to composite the transparent surfaces and deliver the real
                    // wl_pointer::enter to XWayland. Return early as soon as coordinates update
                    // (typically ~16ms), or wait up to 64ms when the compositor is busy.
                    std::thread::sleep(Duration::from_millis(16));
                    let mut waited = 16u64;
                    while waited < 64 {
                        let (mut qx, mut qy) = (0, 0);
                        let qok = query_ptr(
                            dpy, root, &mut rw, &mut cw, &mut qx, &mut qy, &mut wx, &mut wy, &mut mask,
                        );
                        if qok != 0 && (qx != init_x || qy != init_y) {
                            break;
                        }
                        std::thread::sleep(Duration::from_millis(6));
                        waited += 6;
                    }
                }
            }
        }

        let (mut rx, mut ry) = (0, 0);
        let ok = query_ptr(
            dpy, root, &mut rw, &mut cw, &mut rx, &mut ry, &mut wx, &mut wy, &mut mask,
        );

        for w in wins {
            unmap_win(dpy, w);
            destroy_win(dpy, w);
        }
        if cmap != 0 {
            free_cmap(dpy, cmap);
        }
        sync(dpy, 0);
        close_display(dpy);

        if ok != 0 {
            Some((rx, ry, sw, sh))
        } else {
            None
        }
    }
}
}

#[cfg(target_os = "windows")]
mod imp {
    use windows_sys::Win32::Foundation::POINT;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetCursorPos, GetSystemMetrics, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN,
    };

    pub fn query_pointer_fast() -> Option<(i32, i32)> {
        let mut pt = POINT { x: 0, y: 0 };
        if unsafe { GetCursorPos(&mut pt) } != 0 {
            Some((pt.x, pt.y))
        } else {
            None
        }
    }

    pub fn probe_exact_cursor() -> Option<(i32, i32, i32, i32)> {
        let (x, y) = query_pointer_fast()?;
        let sw = unsafe { GetSystemMetrics(SM_CXVIRTUALSCREEN) }.max(1);
        let sh = unsafe { GetSystemMetrics(SM_CYVIRTUALSCREEN) }.max(1);
        Some((x, y, sw, sh))
    }
}

#[cfg(target_os = "macos")]
mod imp {
    use std::ffi::{c_char, c_void};

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct CGPoint {
        x: f64,
        y: f64,
    }

    type CGEventCreateFn = unsafe extern "C" fn(*const c_void) -> *mut c_void;
    type CGEventGetLocationFn = unsafe extern "C" fn(*mut c_void) -> CGPoint;
    type CFReleaseFn = unsafe extern "C" fn(*mut c_void);
    type CGMainDisplayIDFn = unsafe extern "C" fn() -> u32;
    type CGDisplayPixelsWideFn = unsafe extern "C" fn(u32) -> usize;
    type CGDisplayPixelsHighFn = unsafe extern "C" fn(u32) -> usize;

    unsafe fn sym<T>(h: *mut c_void, name: &[u8]) -> Option<T> {
        let p = libc::dlsym(h, name.as_ptr() as *const c_char);
        if p.is_null() {
            None
        } else {
            Some(std::mem::transmute_copy(&p))
        }
    }

    struct CgApi {
        ev_create: CGEventCreateFn,
        ev_loc: CGEventGetLocationFn,
        cf_release: CFReleaseFn,
        main_id: CGMainDisplayIDFn,
        disp_w: CGDisplayPixelsWideFn,
        disp_h: CGDisplayPixelsHighFn,
    }

    unsafe impl Send for CgApi {}
    unsafe impl Sync for CgApi {}

    static CG_API: std::sync::OnceLock<Option<CgApi>> = std::sync::OnceLock::new();

    fn cg_api() -> Option<&'static CgApi> {
        CG_API
            .get_or_init(|| unsafe {
                let cg = libc::dlopen(
                    c"/System/Library/Frameworks/CoreGraphics.framework/CoreGraphics".as_ptr(),
                    libc::RTLD_LAZY,
                );
                if cg.is_null() {
                    return None;
                }
                Some(CgApi {
                    ev_create: sym(cg, b"CGEventCreate\0")?,
                    ev_loc: sym(cg, b"CGEventGetLocation\0")?,
                    cf_release: sym(cg, b"CFRelease\0")?,
                    main_id: sym(cg, b"CGMainDisplayID\0")?,
                    disp_w: sym(cg, b"CGDisplayPixelsWide\0")?,
                    disp_h: sym(cg, b"CGDisplayPixelsHigh\0")?,
                })
            })
            .as_ref()
    }

    pub fn query_pointer_fast() -> Option<(i32, i32)> {
        let api = cg_api()?;
        unsafe {
            let ev = (api.ev_create)(std::ptr::null());
            if ev.is_null() {
                return None;
            }
            let pt = (api.ev_loc)(ev);
            (api.cf_release)(ev);
            Some((pt.x.round() as i32, pt.y.round() as i32))
        }
    }

    pub fn probe_exact_cursor() -> Option<(i32, i32, i32, i32)> {
        let api = cg_api()?;
        unsafe {
            let ev = (api.ev_create)(std::ptr::null());
            if ev.is_null() {
                return None;
            }
            let pt = (api.ev_loc)(ev);
            (api.cf_release)(ev);
            let did = (api.main_id)();
            let sw = ((api.disp_w)(did) as i32).max(1);
            let sh = ((api.disp_h)(did) as i32).max(1);
            Some((pt.x.round() as i32, pt.y.round() as i32, sw, sh))
        }
    }
}

#[cfg(target_os = "linux")]
pub use imp::{
    clear_evdev_drag_delta, evdev_motion_snapshot, record_evdev_drag_delta, record_evdev_motion,
    take_evdev_drag_delta,
};
pub use imp::{probe_exact_cursor, query_pointer_fast};
