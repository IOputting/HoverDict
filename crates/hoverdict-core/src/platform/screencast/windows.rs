use image::RgbImage;
use windows_sys::Win32::Graphics::Gdi::{
    BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject, GetDC,
    GetDIBits, ReleaseDC, SelectObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS,
    SRCCOPY,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GetSystemMetrics, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN,
    SM_YVIRTUALSCREEN,
};

pub struct SilentCapturer;

impl SilentCapturer {
    pub fn new(_restore_token: String) -> Self {
        Self
    }
    pub fn needs_wayland_auth(&self) -> bool {
        false
    }
    pub fn needs_monitor_reauth(&self) -> bool {
        false
    }
    pub fn restore_token(&self) -> String {
        String::new()
    }
    pub fn clear_restore_token(&self) {}
    pub async fn start_portal_session(&self) -> Result<String, String> {
        Ok(String::new())
    }
    #[allow(clippy::too_many_arguments)]
    pub async fn capture_region_anchored(
        &self,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        _anchor_x: i32,
        _anchor_y: i32,
        sw: i32,
        sh: i32,
    ) -> Option<(RgbImage, i32, i32, f32, f32)> {
        self.capture_region(x, y, w, h, sw, sh).await
    }

    pub async fn capture_region(
        &self,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        _sw: i32,
        _sh: i32,
    ) -> Option<(RgbImage, i32, i32, f32, f32)> {
        let (vx, vy, vw, vh) = unsafe {
            (
                GetSystemMetrics(SM_XVIRTUALSCREEN),
                GetSystemMetrics(SM_YVIRTUALSCREEN),
                GetSystemMetrics(SM_CXVIRTUALSCREEN).max(1),
                GetSystemMetrics(SM_CYVIRTUALSCREEN).max(1),
            )
        };
        let ax = x.clamp(vx, vx + vw - 1);
        let ay = y.clamp(vy, vy + vh - 1);
        let aw = w.min((vx + vw - ax).max(1)).max(1);
        let ah = h.min((vy + vh - ay).max(1)).max(1);

        tokio::task::spawn_blocking(move || unsafe {
            let hdc_screen = GetDC(std::ptr::null_mut());
            if hdc_screen.is_null() {
                return None;
            }
            let hdc_mem = CreateCompatibleDC(hdc_screen);
            let hbm = CreateCompatibleBitmap(hdc_screen, aw, ah);
            if hdc_mem.is_null() || hbm.is_null() {
                if !hbm.is_null() {
                    DeleteObject(hbm as _);
                }
                if !hdc_mem.is_null() {
                    DeleteDC(hdc_mem);
                }
                ReleaseDC(std::ptr::null_mut(), hdc_screen);
                return None;
            }
            let old = SelectObject(hdc_mem, hbm as _);
            let ok = !old.is_null()
                && BitBlt(hdc_mem, 0, 0, aw, ah, hdc_screen, ax, ay, SRCCOPY) != 0
                && !SelectObject(hdc_mem, old).is_null();

            let mut bmi: BITMAPINFO = std::mem::zeroed();
            bmi.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
            bmi.bmiHeader.biWidth = aw;
            bmi.bmiHeader.biHeight = -ah; // top-down DIB
            bmi.bmiHeader.biPlanes = 1;
            bmi.bmiHeader.biBitCount = 32;
            bmi.bmiHeader.biCompression = BI_RGB;

            let mut bgra = vec![0u8; (aw as usize) * (ah as usize) * 4];
            let got = if ok {
                GetDIBits(
                    hdc_screen,
                    hbm,
                    0,
                    ah as u32,
                    bgra.as_mut_ptr() as *mut _,
                    &mut bmi,
                    DIB_RGB_COLORS,
                )
            } else {
                0
            };

            DeleteDC(hdc_mem);
            DeleteObject(hbm as _);
            ReleaseDC(std::ptr::null_mut(), hdc_screen);

            if got != ah {
                return None;
            }
            let mut rgb = Vec::with_capacity((aw as usize) * (ah as usize) * 3);
            for px in bgra.as_chunks::<4>().0 {
                rgb.push(px[2]);
                rgb.push(px[1]);
                rgb.push(px[0]);
            }
            let img = RgbImage::from_raw(aw as u32, ah as u32, rgb)?;
            Some((img, ax, ay, 1.0, 1.0))
        })
        .await
        .ok()
        .flatten()
    }
    pub async fn release_if_restorable(&self) {}
    pub fn purge_stale_frame(&self) {}
    pub fn stop(&self) {}
}
