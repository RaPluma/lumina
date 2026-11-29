//! Direct3D 11 + DXGI + DirectComposition + Direct2D.
//!
//! The point of this arrangement, and the reason it is not a plain
//! `ID2D1HwndRenderTarget`: the swap chain is created *for composition* with
//! a premultiplied-alpha surface and handed to DirectComposition. The window
//! has no redirection surface, so whatever the DWM backdrop paints (Mica)
//! stays visible under every pixel cleared to alpha 0. Clearing with
//! `D2D1_COLOR_F { a: 0.0 }` therefore means "let the backdrop through".

use windows::core::{Interface, Result};
use windows::Win32::Foundation::{HMODULE, HWND};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_PIXEL_FORMAT, D2D_MATRIX_5X4_F, D2D_RECT_F,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1CreateFactory, ID2D1Bitmap1, ID2D1Device, ID2D1DeviceContext, ID2D1Factory1, ID2D1Image,
    D2D1_BITMAP_OPTIONS_CANNOT_DRAW, D2D1_BITMAP_OPTIONS_TARGET, D2D1_BITMAP_PROPERTIES1,
    D2D1_DEVICE_CONTEXT_OPTIONS_NONE, D2D1_FACTORY_TYPE_SINGLE_THREADED,
};
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, D3D11_CREATE_DEVICE_BGRA_SUPPORT,
    D3D11_SDK_VERSION,
};
use windows::Win32::Graphics::DirectComposition::{
    DCompositionCreateDevice, IDCompositionAnimation, IDCompositionDevice,
    IDCompositionEffectGroup,
    IDCompositionMatrixTransform, IDCompositionTarget, IDCompositionVisual,
};
use windows::Win32::Graphics::DirectWrite::{
    DWriteCreateFactory, IDWriteFactory, DWRITE_FACTORY_TYPE_SHARED,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_ALPHA_MODE_PREMULTIPLIED, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_UNKNOWN,
    DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory2, DXGI_CREATE_FACTORY_FLAGS, IDXGIDevice, IDXGIFactory2, IDXGIOutput, IDXGISurface, IDXGISwapChain1,
    IDXGISwapChain3, DXGI_PRESENT, DXGI_SCALING_STRETCH, DXGI_SWAP_CHAIN_DESC1,
    DXGI_SWAP_CHAIN_FLAG, DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL, DXGI_USAGE_RENDER_TARGET_OUTPUT,
};

pub struct Renderer {
    _device: ID3D11Device,
    _context: ID3D11DeviceContext,
    _dxgi_device: IDXGIDevice,
    _dcomp: IDCompositionDevice,
    _dcomp_target: IDCompositionTarget,
    dcomp_visual: IDCompositionVisual,
    effect_group: Option<IDCompositionEffectGroup>,
    matrix_transform: Option<IDCompositionMatrixTransform>,
    swap: IDXGISwapChain1,
    _d2d: ID2D1Device,
    pub ctx: ID2D1DeviceContext,
    bitmap: Option<ID2D1Bitmap1>,
    pub dwrite: IDWriteFactory,
    pub width: u32,
    pub height: u32,
    pub dpi: f32,
    /// Size of the swap-chain buffer, which can lag behind the window during a
    /// resize animation.
    buffer_w: u32,
    buffer_h: u32,
}

impl Renderer {
    pub fn new(hwnd: HWND, width: u32, height: u32, dpi: f32) -> Result<Self> {
        let mut device = None;
        let mut context = None;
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
                Some(&mut context),
            )?;
        }
        let device: ID3D11Device =
            device.ok_or_else(|| windows::core::Error::from_win32())?;
        let context: ID3D11DeviceContext =
            context.ok_or_else(|| windows::core::Error::from_win32())?;
        let dxgi_device: IDXGIDevice = device.cast()?;

        let factory: IDXGIFactory2 = unsafe { CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0))? };
        let desc = DXGI_SWAP_CHAIN_DESC1 {
            Width: width,
            Height: height,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            Stereo: windows::Win32::Foundation::BOOL::from(false),
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
            BufferCount: 2,
            Scaling: DXGI_SCALING_STRETCH,
            SwapEffect: DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
            AlphaMode: DXGI_ALPHA_MODE_PREMULTIPLIED,
            Flags: 0,
        };
        let device_unknown: windows::core::IUnknown = device.cast()?;
        let swap: IDXGISwapChain1 = unsafe {
            factory.CreateSwapChainForComposition(&device_unknown, &desc, None::<&IDXGIOutput>)?
        };
        let _ = factory;

        let dcomp: IDCompositionDevice = unsafe { DCompositionCreateDevice(&dxgi_device)? };
        let dcomp_target = unsafe { dcomp.CreateTargetForHwnd(hwnd, true)? };
        let dcomp_visual = unsafe { dcomp.CreateVisual()? };
        unsafe {
            dcomp_visual.SetContent(&swap)?;
            dcomp_target.SetRoot(&dcomp_visual)?;
            dcomp.Commit()?;
        }

        let d2d_factory: ID2D1Factory1 = unsafe {
            D2D1CreateFactory::<ID2D1Factory1>(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)
        }?;
        let d2d: ID2D1Device = unsafe { d2d_factory.CreateDevice(&dxgi_device)? };
        let ctx: ID2D1DeviceContext =
            unsafe { d2d.CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE)? };
        let dwrite: IDWriteFactory = unsafe { DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)? };

        let mut renderer = Self {
            _device: device,
            _context: context,
            _dxgi_device: dxgi_device,
            _dcomp: dcomp,
            _dcomp_target: dcomp_target,
            dcomp_visual,
            effect_group: None,
            matrix_transform: None,
            swap,
            _d2d: d2d,
            ctx,
            bitmap: None,
            dwrite,
            width,
            height,
            dpi,
            buffer_w: width,
            buffer_h: height,
        };
        renderer.bind_target()?;
        Ok(renderer)
    }

    fn bind_target(&mut self) -> Result<()> {
        unsafe {
            let surface: IDXGISurface = self.swap.GetBuffer(0)?;
            let props = D2D1_BITMAP_PROPERTIES1 {
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                },
                dpiX: self.dpi * 96.0,
                dpiY: self.dpi * 96.0,
                bitmapOptions: D2D1_BITMAP_OPTIONS_TARGET | D2D1_BITMAP_OPTIONS_CANNOT_DRAW,
                colorContext: core::mem::ManuallyDrop::new(None),
            };
            let bitmap: ID2D1Bitmap1 = self.ctx.CreateBitmapFromDxgiSurface(&surface, Some(&props))?;
            self.buffer_w = self.width;
            self.buffer_h = self.height;
            self.ctx.SetTarget(&bitmap);
            self.ctx.SetDpi(self.dpi * 96.0, self.dpi * 96.0);
            self.bitmap = Some(bitmap);
        }
        Ok(())
    }

    pub fn resize(&mut self, width: u32, height: u32, dpi: f32) -> Result<()> {
        if width == 0 || height == 0 {
            return Ok(());
        }
        if width == self.width && height == self.height && (dpi - self.dpi).abs() < 0.001 {
            return Ok(());
        }
        self.width = width;
        self.height = height;
        self.dpi = dpi;
        // Release the device context's reference to the old buffer first: a
        // composition swap chain refuses ResizeBuffers while any reference is
        // alive, and the D2D target holds exactly that reference.
        unsafe {
            self.ctx.SetTarget(None::<&ID2D1Image>);
            self.bitmap = None;
            self.swap
                .ResizeBuffers(0, width, height, DXGI_FORMAT_UNKNOWN, DXGI_SWAP_CHAIN_FLAG(0))?;
        }
        self.bind_target()
    }

    /// Clear to fully transparent so the DWM backdrop (Mica) shows through.
    pub fn begin(&self) -> Result<()> {
        unsafe {
            self.ctx.BeginDraw();
            let clear = D2D1_COLOR_F {
                r: 0.0,
                g: 0.0,
                b: 0.0,
                a: 0.0,
            };
            let _ = self.ctx.Clear(Some(&clear));
        }
        Ok(())
    }

    pub fn end(&self) -> Result<()> {
        unsafe {
            self.ctx.EndDraw(None, None)?;
            self.swap.Present(1, DXGI_PRESENT(0)).ok()?;
        }
        Ok(())
    }

    /// 0.0 = invisible, 1.0 = fully opaque; used for the flyout fade-in.
    /// Scale the composed visual instead of resizing the swap chain every frame
    /// during a window zoom animation (ResizeBuffers per frame drops frames).
    pub fn set_visual_scale(&mut self, scale_x: f32, scale_y: f32) {
        self.apply_scale(scale_x, scale_y);
    }

    pub fn reset_visual_scale(&mut self) {
        self.apply_scale(1.0, 1.0);
    }

    fn apply_scale(&mut self, scale_x: f32, scale_y: f32) {
        // DComp wants a transform object; the matrix uses row-vector layout,
        // so a uniform scale only touches M11 / M22.
        let m = windows::Foundation::Numerics::Matrix3x2 {
            M11: scale_x,
            M12: 0.0,
            M21: 0.0,
            M22: scale_y,
            M31: 0.0,
            M32: 0.0,
        };
        unsafe {
            if self.matrix_transform.is_none() {
                if let Ok(t) = self._dcomp.CreateMatrixTransform() {
                    self.matrix_transform = Some(t);
                }
            }
            if let Some(t) = &self.matrix_transform {
                let _ = t.SetMatrix(&m);
                let _ = self.dcomp_visual.SetTransform(t);
                let _ = self._dcomp.Commit();
            }
        }
    }

    pub fn buffer_size(&self) -> (u32, u32) {
        (self.buffer_w, self.buffer_h)
    }

    /// Static visual opacity through a cached effect group. Driven per frame by
    /// the frame pump, which is far more predictable than DComp animation
    /// objects here (an animation object left the flyout stuck at 0).
    pub fn set_visual_opacity(&mut self, opacity: f32) {
        let opacity = opacity.clamp(0.0, 1.0);
        unsafe {
            if self.effect_group.is_none() {
                let Ok(group) = self._dcomp.CreateEffectGroup() else {
                    return;
                };
                if group.SetOpacity2(1.0).is_err() {
                    return;
                }
                if self.dcomp_visual.SetEffect(&group).is_err() {
                    return;
                }
                self.effect_group = Some(group);
            }
            if let Some(group) = self.effect_group.as_ref() {
                let _ = group.SetOpacity2(opacity);
                let _ = self._dcomp.Commit();
            }
        }
    }

    #[allow(dead_code)]
    pub fn client_rect(&self) -> D2D_RECT_F {
        D2D_RECT_F {
            left: 0.0,
            top: 0.0,
            right: self.width as f32 / self.dpi,
            bottom: self.height as f32 / self.dpi,
        }
    }

    #[allow(dead_code)]
    pub fn swap3(&self) -> Option<IDXGISwapChain3> {
        self.swap.cast().ok()
    }
}