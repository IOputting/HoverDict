//! One window, one frame. Only the requested rectangle crosses back to CPU memory.
use super::{Area, Target};
use image::RgbImage;
use std::time::{Duration, Instant};
use windows::core::{factory, Interface, Result};
use windows::Graphics::Capture::{
    Direct3D11CaptureFramePool, GraphicsCaptureItem, GraphicsCaptureSession,
};
use windows::Graphics::DirectX::{Direct3D11::IDirect3DDevice, DirectXPixelFormat};
use windows::Win32::Foundation::{HMODULE, HWND};
use windows::Win32::Graphics::{
    Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_UNKNOWN},
    Direct3D11::*,
    Dxgi::{
        Common::DXGI_MODE_ROTATION_IDENTITY, CreateDXGIFactory1, IDXGIAdapter, IDXGIDevice,
        IDXGIFactory1, IDXGIOutput1, DXGI_ERROR_NOT_FOUND, DXGI_ERROR_WAIT_TIMEOUT,
        DXGI_OUTDUPL_FRAME_INFO,
    },
};
use windows::Win32::System::WinRT::{
    Direct3D11::{CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess},
    Graphics::Capture::IGraphicsCaptureItemInterop,
    RoInitialize, RoUninitialize, RO_INIT_MULTITHREADED,
};

struct Apartment;
impl Drop for Apartment {
    fn drop(&mut self) {
        unsafe { RoUninitialize() }
    }
}

pub(super) fn wgc(target: Target, area: Area) -> Result<RgbImage> {
    // All COM objects are created and released on this blocking worker.
    unsafe { RoInitialize(RO_INIT_MULTITHREADED)? };
    let _apartment = Apartment;
    if !GraphicsCaptureSession::IsSupported()? || !target.current() {
        return Err(windows::core::Error::empty());
    }
    let interop = factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()?;
    let item: GraphicsCaptureItem = unsafe { interop.CreateForWindow(HWND(target.hwnd as _))? };
    let size = item.Size()?;
    if size.Width != target.bounds.w || size.Height != target.bounds.h {
        return Err(windows::core::Error::empty());
    }
    let (device, ctx) = create_device(None)?;
    let dxgi: IDXGIDevice = device.cast()?;
    let winrt: IDirect3DDevice = unsafe { CreateDirect3D11DeviceFromDXGIDevice(&dxgi)? }.cast()?;
    let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
        &winrt,
        DirectXPixelFormat::B8G8R8A8UIntNormalized,
        1,
        size,
    )?;
    let result = (|| {
        let session = pool.CreateCaptureSession(&item)?;
        let _ = session.SetIsCursorCaptureEnabled(false);
        let result = (|| {
            session.StartCapture()?;
            let deadline = Instant::now() + Duration::from_millis(1200);
            while target.current() && Instant::now() < deadline {
                // TryGetNextFrame returns a null interface until the first frame arrives.
                if let Ok(frame) = pool.TryGetNextFrame() {
                    let actual = frame.ContentSize()?;
                    if actual.Width != size.Width || actual.Height != size.Height {
                        break;
                    }
                    let surface: IDirect3DDxgiInterfaceAccess = frame.Surface()?.cast()?;
                    let texture: ID3D11Texture2D = unsafe { surface.GetInterface()? };
                    return read_crop(&device, &ctx, &texture, area);
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(windows::core::Error::empty())
        })();
        let _ = session.Close();
        result
    })();
    let _ = pool.Close();
    result
}

fn create_device(adapter: Option<&IDXGIAdapter>) -> Result<(ID3D11Device, ID3D11DeviceContext)> {
    let (mut device, mut ctx) = (None, None);
    let driver = if adapter.is_some() {
        D3D_DRIVER_TYPE_UNKNOWN
    } else {
        D3D_DRIVER_TYPE_HARDWARE
    };
    unsafe {
        D3D11CreateDevice(
            adapter,
            driver,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            None,
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            Some(&mut ctx),
        )?;
    }
    Ok((
        device.ok_or_else(windows::core::Error::empty)?,
        ctx.ok_or_else(windows::core::Error::empty)?,
    ))
}

fn output_crop(bounds: Area, area: Area, output: Area) -> Option<Area> {
    if !area.fits(bounds.w, bounds.h) {
        return None;
    }
    let crop = Area {
        x: bounds.x + area.x - output.x,
        y: bounds.y + area.y - output.y,
        ..area
    };
    crop.fits(output.w, output.h).then_some(crop)
}

// On hybrid laptops the display may belong to a different GPU than the game.
// Create the D3D device on the adapter owning the selected physical pixels.
fn find_output(bounds: Area, area: Area) -> Result<(IDXGIAdapter, IDXGIOutput1, Area)> {
    let factory: IDXGIFactory1 = unsafe { CreateDXGIFactory1()? };
    for i in 0.. {
        let adapter = unsafe { factory.EnumAdapters1(i)? };
        for j in 0.. {
            let output = match unsafe { adapter.EnumOutputs(j) } {
                Ok(o) => o,
                Err(e) if e.code() == DXGI_ERROR_NOT_FOUND => break,
                Err(e) => return Err(e),
            };
            let desc = unsafe { output.GetDesc()? };
            if !desc.AttachedToDesktop.as_bool() || desc.Rotation != DXGI_MODE_ROTATION_IDENTITY {
                continue;
            }
            let r = desc.DesktopCoordinates;
            let monitor = Area {
                x: r.left,
                y: r.top,
                w: r.right - r.left,
                h: r.bottom - r.top,
            };
            if let Some(crop) = output_crop(bounds, area, monitor) {
                return Ok((adapter.cast()?, output.cast()?, crop));
            }
        }
    }
    Err(windows::core::Error::empty())
}

// Reject obvious occlusion, including an unrelated topmost window. Sampling
// cannot exclude all overlapping pixels: use WGC for window-only capture.
fn unobstructed(target: Target, area: Area) -> bool {
    use windows_sys::Win32::{
        Foundation::POINT,
        UI::WindowsAndMessaging::{GetAncestor, WindowFromPoint, GA_ROOT},
    };
    if !target.current() || !area.fits(target.bounds.w, target.bounds.h) {
        return false;
    }
    for i in 0..=4 {
        for j in 0..=4 {
            let point = POINT {
                x: target.bounds.x + area.x + i * (area.w - 1) / 4,
                y: target.bounds.y + area.y + j * (area.h - 1) / 4,
            };
            if unsafe { GetAncestor(WindowFromPoint(point), GA_ROOT) } as isize != target.hwnd {
                return false;
            }
        }
    }
    true
}

pub(super) fn dxgi(target: Target, area: Area) -> Result<RgbImage> {
    // The worker has hidden the selection HUD. Wait for composition before
    // duplicating so the previous caption / selection tint isn't recognized.
    unsafe {
        windows_sys::Win32::Graphics::Dwm::DwmFlush();
    }
    let (adapter, output, crop) = find_output(target.bounds, area)?;
    let (device, ctx) = create_device(Some(&adapter))?;
    if !unobstructed(target, area) {
        return Err(windows::core::Error::empty());
    }
    let duplicate = unsafe { output.DuplicateOutput(&device)? };
    let deadline = Instant::now() + Duration::from_millis(1200);
    while target.current() && Instant::now() < deadline {
        let mut resource = None;
        let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
        match unsafe { duplicate.AcquireNextFrame(60, &mut info, &mut resource) } {
            Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => continue,
            Err(e) => return Err(e),
            Ok(()) => {}
        }
        // Release each successful acquisition, including pointer-only frames,
        // protected surfaces, conversion failures and foreground switches.
        let result = (|| {
            if !unobstructed(target, area) || info.ProtectedContentMaskedOut.as_bool() {
                return Err(windows::core::Error::empty());
            }
            if info.LastPresentTime == 0 {
                return Ok(None);
            }
            let texture = resource.ok_or_else(windows::core::Error::empty)?.cast()?;
            read_crop(&device, &ctx, &texture, crop).map(Some)
        })();
        unsafe { duplicate.ReleaseFrame()? };
        if let Some(image) = result? {
            return Ok(image);
        }
    }
    Err(windows::core::Error::empty())
}

#[test]
fn dxgi_uses_output_local_pixels_and_rejects_crossing_regions() {
    let monitor = Area {
        x: -1920,
        y: -100,
        w: 1920,
        h: 1080,
    };
    let bounds = Area {
        x: -580,
        y: -50,
        w: 800,
        h: 600,
    };
    let area = Area {
        x: 20,
        y: 80,
        w: 500,
        h: 120,
    };
    assert_eq!(
        output_crop(bounds, area, monitor),
        Some(Area {
            x: 1360,
            y: 130,
            ..area
        })
    );
    assert_eq!(output_crop(bounds, Area { w: 600, ..area }, monitor), None);
    assert_eq!(output_crop(bounds, Area { x: -1, ..area }, monitor), None);
}

fn read_crop(
    device: &ID3D11Device,
    ctx: &ID3D11DeviceContext,
    texture: &ID3D11Texture2D,
    area: Area,
) -> Result<RgbImage> {
    let mut desc = D3D11_TEXTURE2D_DESC::default();
    unsafe { texture.GetDesc(&mut desc) };
    if !area.fits(desc.Width as i32, desc.Height as i32) {
        return Err(windows::core::Error::empty());
    }
    let region = D3D11_BOX {
        left: area.x as u32,
        top: area.y as u32,
        front: 0,
        right: (area.x + area.w) as u32,
        bottom: (area.y + area.h) as u32,
        back: 1,
    };
    desc.Width = area.w as u32;
    desc.Height = area.h as u32;
    desc.Usage = D3D11_USAGE_STAGING;
    desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
    desc.BindFlags = 0;
    desc.MiscFlags = 0;
    let mut image = RgbImage::new(desc.Width, desc.Height);
    let mut staging = None;
    unsafe { device.CreateTexture2D(&desc, None, Some(&mut staging))? };
    let staging = staging.ok_or_else(windows::core::Error::empty)?;
    let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
    // SAFETY: WGC is configured for BGRA8. Each row has RowPitch bytes, including
    // padding. The staging texture stays alive and mapped for the entire copy.
    unsafe {
        ctx.CopySubresourceRegion(&staging, 0, 0, 0, 0, texture, 0, Some(&region));
        ctx.Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))?;
        for (y, row) in image.rows_mut().enumerate() {
            let start = mapped.pData.cast::<u8>().add(y * mapped.RowPitch as usize);
            let bytes = std::slice::from_raw_parts(start, desc.Width as usize * 4);
            for (pixel, bgra) in row.zip(bytes.as_chunks::<4>().0) {
                *pixel = image::Rgb([bgra[2], bgra[1], bgra[0]]);
            }
        }
        ctx.Unmap(&staging, 0);
    }
    Ok(image)
}
