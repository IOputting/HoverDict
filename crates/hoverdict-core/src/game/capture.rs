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
    Direct3D::D3D_DRIVER_TYPE_HARDWARE, Direct3D11::*, Dxgi::IDXGIDevice,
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

pub(super) fn grab(target: Target, area: Area) -> Result<RgbImage> {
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
    let (mut device, mut ctx) = (None, None);
    unsafe {
        D3D11CreateDevice(
            None,
            D3D_DRIVER_TYPE_HARDWARE,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            None,
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            Some(&mut ctx),
        )?;
    }
    let device = device.ok_or_else(windows::core::Error::empty)?;
    let ctx = ctx.ok_or_else(windows::core::Error::empty)?;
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
