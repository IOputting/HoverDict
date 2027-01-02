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
            struct ScreenDc(windows_sys::Win32::Graphics::Gdi::HDC);
            impl Drop for ScreenDc {
                fn drop(&mut self) {
                    if !self.0.is_null() {
                        unsafe {
                            ReleaseDC(std::ptr::null_mut(), self.0);
                        }
                    }
                }
            }
            struct MemDc(windows_sys::Win32::Graphics::Gdi::HDC);
            impl Drop for MemDc {
                fn drop(&mut self) {
                    if !self.0.is_null() {
                        unsafe {
                            DeleteDC(self.0);
                        }
                    }
                }
            }
            struct CompatBitmap(windows_sys::Win32::Graphics::Gdi::HBITMAP);
            impl Drop for CompatBitmap {
                fn drop(&mut self) {
                    if !self.0.is_null() {
                        unsafe {
                            DeleteObject(self.0 as _);
                        }
                    }
                }
            }
            struct SelectedObj(
                windows_sys::Win32::Graphics::Gdi::HDC,
                windows_sys::Win32::Graphics::Gdi::HGDIOBJ,
            );
            impl Drop for SelectedObj {
                fn drop(&mut self) {
                    if !self.0.is_null() && !self.1.is_null() {
                        unsafe {
                            SelectObject(self.0, self.1);
                        }
                    }
                }
            }

            let screen_dc = ScreenDc(GetDC(std::ptr::null_mut()));
            if screen_dc.0.is_null() {
                return None;
            }
            let mem_dc = MemDc(CreateCompatibleDC(screen_dc.0));
            if mem_dc.0.is_null() {
                return None;
            }
            let hbm = CompatBitmap(CreateCompatibleBitmap(screen_dc.0, aw, ah));
            if hbm.0.is_null() {
                return None;
            }

            let ok = {
                let old = SelectObject(mem_dc.0, hbm.0 as _);
                if old.is_null() {
                    false
                } else {
                    let _restore = SelectedObj(mem_dc.0, old);
                    BitBlt(mem_dc.0, 0, 0, aw, ah, screen_dc.0, ax, ay, SRCCOPY) != 0
                }
            };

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
                    screen_dc.0,
                    hbm.0,
                    0,
                    ah as u32,
                    bgra.as_mut_ptr() as *mut _,
                    &mut bmi,
                    DIB_RGB_COLORS,
                )
            } else {
                0
            };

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
