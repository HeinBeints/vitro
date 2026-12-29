//! SwapChain + DirectComposition presentation surface (Phase 0) and headless
//! offscreen WARP surface with pixel readback for CI visual regression tests.

use std::ffi::c_void;

use vitro_core::f16_to_f32;
use windows::core::Interface;
use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND};
use windows::Win32::Graphics::Direct3D11::{
    ID3D11Device, ID3D11DeviceContext, ID3D11RenderTargetView, ID3D11Texture2D,
    D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, D3D11_CPU_ACCESS_READ,
    D3D11_MAPPED_SUBRESOURCE, D3D11_MAP_READ, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT,
    D3D11_USAGE_STAGING,
};
use windows::Win32::Graphics::DirectComposition::{
    DCompositionCreateDevice, IDCompositionDevice, IDCompositionTarget, IDCompositionVisual,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_ALPHA_MODE_PREMULTIPLIED, DXGI_COLOR_SPACE_RGB_FULL_G10_NONE_P709, DXGI_FORMAT,
    DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_R16G16B16A16_FLOAT, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    IDXGISurface, IDXGISwapChain1, IDXGISwapChain2, IDXGISwapChain3, DXGI_ERROR_DEVICE_REMOVED,
    DXGI_ERROR_DEVICE_RESET, DXGI_PRESENT, DXGI_SCALING_STRETCH, DXGI_SWAP_CHAIN_DESC1,
    DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT, DXGI_SWAP_EFFECT_FLIP_DISCARD,
    DXGI_USAGE_RENDER_TARGET_OUTPUT,
};

use crate::device::GpuDevice;
use crate::GfxError;

struct WindowedSurface {
    swapchain: IDXGISwapChain1,
    dcomp_device: IDCompositionDevice,
    _dcomp_target: IDCompositionTarget,
    _dcomp_visual: IDCompositionVisual,
    waitable_handle: HANDLE,
    /// When `true`, the next `present()` uses `Present(0, 0)` + `DComp::Commit()` to
    /// eliminate VSync stall on initial cold-start reveal and Warm Standby IPC opens.
    immediate_present_pending: bool,
}

impl Drop for WindowedSurface {
    fn drop(&mut self) {
        if !self.waitable_handle.is_invalid() {
            unsafe {
                let _ = CloseHandle(self.waitable_handle);
            }
        }
    }
}

enum SurfaceKind {
    Windowed(WindowedSurface),
    Offscreen { staging: ID3D11Texture2D },
}

/// Unified render target backing both DirectComposition live windows and headless WARP tests.
pub struct RenderSurface {
    kind: SurfaceKind,
    backbuffer: ID3D11Texture2D,
    rtv: ID3D11RenderTargetView,
    width: u32,
    height: u32,
    format: DXGI_FORMAT,
    is_scrgb: bool,
}

impl RenderSurface {
    /// Creates a Phase 0 DirectComposition premultiplied-alpha swapchain bound to `hwnd`.
    pub fn new_direct_composition(
        gpu: &GpuDevice,
        hwnd: isize,
        width: u32,
        height: u32,
        use_hdr_scrgb: bool,
    ) -> Result<Self, GfxError> {
        let _span = vitro_trace::span("gfx", "CreateSwapChainForComposition");

        let w = width.max(1);
        let h = height.max(1);
        let format = if use_hdr_scrgb {
            DXGI_FORMAT_R16G16B16A16_FLOAT
        } else {
            DXGI_FORMAT_B8G8R8A8_UNORM
        };

        let desc = DXGI_SWAP_CHAIN_DESC1 {
            Width: w,
            Height: h,
            Format: format,
            Stereo: false.into(),
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
            BufferCount: 2,
            Scaling: DXGI_SCALING_STRETCH,
            SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
            AlphaMode: DXGI_ALPHA_MODE_PREMULTIPLIED,
            Flags: DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT.0 as u32,
        };

        let swapchain = unsafe {
            gpu.dxgi_factory
                .CreateSwapChainForComposition(&gpu.device, &desc, None)
                .map_err(|e| {
                    GfxError::DirectComposition(format!(
                        "CreateSwapChainForComposition failed: {e}"
                    ))
                })?
        };

        // Configure frame latency = 1 and retrieve waitable handle for 120-240 Hz low-latency pacing.
        let waitable_handle = if let Ok(sc2) = swapchain.cast::<IDXGISwapChain2>() {
            unsafe {
                let _ = sc2.SetMaximumFrameLatency(1);
                sc2.GetFrameLatencyWaitableObject()
            }
        } else {
            HANDLE::default()
        };

        // Configure true scRGB linear HDR color space when running on an HDR monitor.
        let mut actual_scrgb = false;
        if use_hdr_scrgb {
            if let Ok(sc3) = swapchain.cast::<IDXGISwapChain3>() {
                if unsafe {
                    sc3.SetColorSpace1(DXGI_COLOR_SPACE_RGB_FULL_G10_NONE_P709)
                        .is_ok()
                } {
                    actual_scrgb = true;
                }
            }
        }

        // Bind swapchain to the Win32 HWND via DirectComposition for glitch-free Acrylic/Mica alpha.
        let dcomp_device: IDCompositionDevice = unsafe {
            DCompositionCreateDevice(&gpu.dxgi_device).map_err(|e| {
                GfxError::DirectComposition(format!("DCompositionCreateDevice failed: {e}"))
            })?
        };
        let dcomp_target = unsafe {
            dcomp_device
                .CreateTargetForHwnd(HWND(hwnd as *mut c_void), true)
                .map_err(|e| {
                    GfxError::DirectComposition(format!("CreateTargetForHwnd failed: {e}"))
                })?
        };
        let dcomp_visual = unsafe {
            dcomp_device
                .CreateVisual()
                .map_err(|e| GfxError::DirectComposition(format!("CreateVisual failed: {e}")))?
        };
        unsafe {
            dcomp_visual.SetContent(&swapchain).map_err(|e| {
                GfxError::DirectComposition(format!("Visual::SetContent failed: {e}"))
            })?;
            dcomp_target
                .SetRoot(&dcomp_visual)
                .map_err(|e| GfxError::DirectComposition(format!("Target::SetRoot failed: {e}")))?;
            dcomp_device
                .Commit()
                .map_err(|e| GfxError::DirectComposition(format!("DComp::Commit failed: {e}")))?;
        }

        let (backbuffer, rtv) = acquire_swapchain_rtv(&gpu.device, &swapchain)?;

        Ok(Self {
            kind: SurfaceKind::Windowed(WindowedSurface {
                swapchain,
                dcomp_device,
                _dcomp_target: dcomp_target,
                _dcomp_visual: dcomp_visual,
                waitable_handle,
                immediate_present_pending: true,
            }),
            backbuffer,
            rtv,
            width: w,
            height: h,
            format,
            is_scrgb: actual_scrgb,
        })
    }

    /// Creates an offscreen D3D11 render target + staging readback buffer for WARP visual tests.
    pub fn new_offscreen(
        gpu: &GpuDevice,
        width: u32,
        height: u32,
        use_hdr_scrgb: bool,
    ) -> Result<Self, GfxError> {
        let w = width.max(1);
        let h = height.max(1);
        let format = if use_hdr_scrgb {
            DXGI_FORMAT_R16G16B16A16_FLOAT
        } else {
            DXGI_FORMAT_B8G8R8A8_UNORM
        };

        let (backbuffer, rtv, staging) = create_offscreen_targets(&gpu.device, w, h, format)?;

        Ok(Self {
            kind: SurfaceKind::Offscreen { staging },
            backbuffer,
            rtv,
            width: w,
            height: h,
            format,
            is_scrgb: use_hdr_scrgb,
        })
    }

    #[inline]
    pub fn width(&self) -> u32 {
        self.width
    }

    #[inline]
    pub fn height(&self) -> u32 {
        self.height
    }

    #[inline]
    pub fn format(&self) -> DXGI_FORMAT {
        self.format
    }

    #[inline]
    pub fn is_scrgb(&self) -> bool {
        self.is_scrgb
    }

    #[inline]
    pub fn backbuffer(&self) -> &ID3D11Texture2D {
        &self.backbuffer
    }

    #[inline]
    pub fn rtv(&self) -> &ID3D11RenderTargetView {
        &self.rtv
    }

    pub fn dxgi_surface(&self) -> Result<IDXGISurface, GfxError> {
        self.backbuffer
            .cast()
            .map_err(|e| GfxError::Render(format!("IDXGISurface cast failed: {e}")))
    }

    /// Returns the waitable frame latency OS handle (`0` for offscreen surfaces).
    #[inline]
    pub fn waitable_handle(&self) -> isize {
        match &self.kind {
            SurfaceKind::Windowed(w) => w.waitable_handle.0 as isize,
            SurfaceKind::Offscreen { .. } => 0,
        }
    }

    /// Resizes the swapchain or offscreen target. Caller MUST release any Direct2D
    /// bitmap referencing the old backbuffer before calling this method.
    pub fn resize(
        &mut self,
        device: &ID3D11Device,
        context: &ID3D11DeviceContext,
        width: u32,
        height: u32,
    ) -> Result<(), GfxError> {
        let w = width.max(1);
        let h = height.max(1);
        if w == self.width && h == self.height {
            return Ok(());
        }

        // Unbind RTVs before releasing backbuffer references.
        unsafe {
            context.OMSetRenderTargets(None, None);
            context.Flush();
        }

        match &mut self.kind {
            SurfaceKind::Windowed(win) => {
                // Create a temporary 1x1 dummy texture so we can drop old `backbuffer` + `rtv`
                // before `ResizeBuffers` (otherwise DXGI refuses with DXGI_ERROR_INVALID_CALL).
                let dummy = create_dummy_texture(device, self.format)?;
                let mut dummy_rtv: Option<ID3D11RenderTargetView> = None;
                unsafe {
                    device
                        .CreateRenderTargetView(&dummy, None, Some(&mut dummy_rtv))
                        .map_err(|e| GfxError::Render(format!("dummy RTV failed: {e}")))?;
                }
                self.rtv = dummy_rtv.unwrap();
                self.backbuffer = dummy;

                unsafe {
                    win.swapchain
                        .ResizeBuffers(
                            0,
                            w,
                            h,
                            self.format,
                            DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT,
                        )
                        .map_err(map_dxgi_error)?;
                }

                let (bb, rtv) = acquire_swapchain_rtv(device, &win.swapchain)?;
                self.backbuffer = bb;
                self.rtv = rtv;
                self.width = w;
                self.height = h;
                Ok(())
            }
            SurfaceKind::Offscreen { staging } => {
                let (bb, rtv, new_staging) = create_offscreen_targets(device, w, h, self.format)?;
                self.backbuffer = bb;
                self.rtv = rtv;
                *staging = new_staging;
                self.width = w;
                self.height = h;
                Ok(())
            }
        }
    }

    /// Arms a one-shot immediate (`Present(0, 0)` + `DComp::Commit()`) presentation for the
    /// next frame so Warm Standby IPC opens reveal immediately without waiting on VSync.
    #[inline]
    pub fn request_immediate_present(&mut self) {
        if let SurfaceKind::Windowed(win) = &mut self.kind {
            win.immediate_present_pending = true;
        }
    }

    /// Presents the rendered backbuffer. Uses `Present(0, 0)` + `DComp::Commit()` on the
    /// first frame and whenever [`Self::request_immediate_present`] was armed (Warm Standby reveal).
    pub fn present(&mut self, context: &ID3D11DeviceContext) -> Result<(), GfxError> {
        match &mut self.kind {
            SurfaceKind::Windowed(win) => {
                let immediate = win.immediate_present_pending;
                let sync_interval = if immediate { 0 } else { 1 };
                let hr = unsafe { win.swapchain.Present(sync_interval, DXGI_PRESENT(0)) };
                if hr.is_err() {
                    return Err(map_dxgi_error(windows::core::Error::from(hr)));
                }
                if immediate {
                    win.immediate_present_pending = false;
                    unsafe {
                        let _ = win.dcomp_device.Commit();
                    }
                    vitro_trace::mark_phase(vitro_trace::StartupPhase::T4FirstPresent);
                }
                Ok(())
            }
            SurfaceKind::Offscreen { .. } => {
                unsafe {
                    context.Flush();
                }
                vitro_trace::mark_phase(vitro_trace::StartupPhase::T4FirstPresent);
                Ok(())
            }
        }
    }

    /// Copies the offscreen `B8G8R8A8_UNORM` backbuffer to CPU memory and swizzles to `RGBA8`.
    pub fn readback_rgba8(&self, context: &ID3D11DeviceContext) -> Result<Vec<u8>, GfxError> {
        let staging = match &self.kind {
            SurfaceKind::Offscreen { staging } => staging,
            SurfaceKind::Windowed(_) => {
                return Err(GfxError::Render(
                    "readback_rgba8 is only supported on offscreen surfaces".into(),
                ));
            }
        };

        if self.format != DXGI_FORMAT_B8G8R8A8_UNORM {
            return Err(GfxError::Render(
                "readback_rgba8 requires B8G8R8A8_UNORM surface; use readback_rgba16f for HDR"
                    .into(),
            ));
        }

        let w = self.width as usize;
        let h = self.height as usize;
        let mut out = vec![0u8; w * h * 4];

        unsafe {
            context.CopyResource(staging, &self.backbuffer);
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            context
                .Map(staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
                .map_err(|e| GfxError::Render(format!("staging Map(READ) failed: {e}")))?;

            let row_pitch = mapped.RowPitch as usize;
            let src_base = mapped.pData as *const u8;
            for y in 0..h {
                let src_row = std::slice::from_raw_parts(src_base.add(y * row_pitch), w * 4);
                let dst_row = &mut out[y * w * 4..(y + 1) * w * 4];
                for x in 0..w {
                    let s = x * 4;
                    // BGRA8 -> RGBA8
                    dst_row[s] = src_row[s + 2];
                    dst_row[s + 1] = src_row[s + 1];
                    dst_row[s + 2] = src_row[s];
                    dst_row[s + 3] = src_row[s + 3];
                }
            }
            context.Unmap(staging, 0);
        }

        Ok(out)
    }

    /// Copies the offscreen `R16G16B16A16_FLOAT` backbuffer to CPU memory as linear `[f32; 4]` pixels.
    pub fn readback_rgba16f(
        &self,
        context: &ID3D11DeviceContext,
    ) -> Result<Vec<[f32; 4]>, GfxError> {
        let staging = match &self.kind {
            SurfaceKind::Offscreen { staging } => staging,
            SurfaceKind::Windowed(_) => {
                return Err(GfxError::Render(
                    "readback_rgba16f is only supported on offscreen surfaces".into(),
                ));
            }
        };

        if self.format != DXGI_FORMAT_R16G16B16A16_FLOAT {
            return Err(GfxError::Render(
                "readback_rgba16f requires R16G16B16A16_FLOAT surface".into(),
            ));
        }

        let w = self.width as usize;
        let h = self.height as usize;
        let mut out = vec![[0.0f32; 4]; w * h];

        unsafe {
            context.CopyResource(staging, &self.backbuffer);
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            context
                .Map(staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
                .map_err(|e| GfxError::Render(format!("staging Map(READ) failed: {e}")))?;

            let row_pitch = mapped.RowPitch as usize;
            let src_base = mapped.pData as *const u8;
            for y in 0..h {
                let src_row = std::slice::from_raw_parts(src_base.add(y * row_pitch), w * 8);
                for x in 0..w {
                    let s = x * 8;
                    let r = f16_to_f32(u16::from_le_bytes([src_row[s], src_row[s + 1]]));
                    let g = f16_to_f32(u16::from_le_bytes([src_row[s + 2], src_row[s + 3]]));
                    let b = f16_to_f32(u16::from_le_bytes([src_row[s + 4], src_row[s + 5]]));
                    let a = f16_to_f32(u16::from_le_bytes([src_row[s + 6], src_row[s + 7]]));
                    out[y * w + x] = [r, g, b, a];
                }
            }
            context.Unmap(staging, 0);
        }

        Ok(out)
    }
}

fn acquire_swapchain_rtv(
    device: &ID3D11Device,
    swapchain: &IDXGISwapChain1,
) -> Result<(ID3D11Texture2D, ID3D11RenderTargetView), GfxError> {
    let backbuffer: ID3D11Texture2D = unsafe {
        swapchain
            .GetBuffer(0)
            .map_err(|e| GfxError::Render(format!("SwapChain::GetBuffer(0) failed: {e}")))?
    };
    let mut rtv: Option<ID3D11RenderTargetView> = None;
    unsafe {
        device
            .CreateRenderTargetView(&backbuffer, None, Some(&mut rtv))
            .map_err(|e| GfxError::Render(format!("CreateRenderTargetView failed: {e}")))?;
    }
    let rtv = rtv.ok_or_else(|| GfxError::Render("CreateRenderTargetView returned null".into()))?;
    Ok((backbuffer, rtv))
}

fn create_offscreen_targets(
    device: &ID3D11Device,
    width: u32,
    height: u32,
    format: DXGI_FORMAT,
) -> Result<(ID3D11Texture2D, ID3D11RenderTargetView, ID3D11Texture2D), GfxError> {
    let rt_desc = D3D11_TEXTURE2D_DESC {
        Width: width,
        Height: height,
        MipLevels: 1,
        ArraySize: 1,
        Format: format,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
        CPUAccessFlags: 0,
        MiscFlags: 0,
    };

    let mut backbuffer: Option<ID3D11Texture2D> = None;
    unsafe {
        device
            .CreateTexture2D(&rt_desc, None, Some(&mut backbuffer))
            .map_err(|e| GfxError::Render(format!("CreateTexture2D(offscreen) failed: {e}")))?;
    }
    let backbuffer =
        backbuffer.ok_or_else(|| GfxError::Render("offscreen texture returned null".into()))?;

    let mut rtv: Option<ID3D11RenderTargetView> = None;
    unsafe {
        device
            .CreateRenderTargetView(&backbuffer, None, Some(&mut rtv))
            .map_err(|e| {
                GfxError::Render(format!("CreateRenderTargetView(offscreen) failed: {e}"))
            })?;
    }
    let rtv = rtv.ok_or_else(|| GfxError::Render("offscreen RTV returned null".into()))?;

    let staging_desc = D3D11_TEXTURE2D_DESC {
        Usage: D3D11_USAGE_STAGING,
        BindFlags: 0,
        CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
        ..rt_desc
    };
    let mut staging: Option<ID3D11Texture2D> = None;
    unsafe {
        device
            .CreateTexture2D(&staging_desc, None, Some(&mut staging))
            .map_err(|e| GfxError::Render(format!("CreateTexture2D(staging) failed: {e}")))?;
    }
    let staging =
        staging.ok_or_else(|| GfxError::Render("staging texture returned null".into()))?;

    Ok((backbuffer, rtv, staging))
}

fn create_dummy_texture(
    device: &ID3D11Device,
    format: DXGI_FORMAT,
) -> Result<ID3D11Texture2D, GfxError> {
    let desc = D3D11_TEXTURE2D_DESC {
        Width: 1,
        Height: 1,
        MipLevels: 1,
        ArraySize: 1,
        Format: format,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: D3D11_BIND_RENDER_TARGET.0 as u32,
        CPUAccessFlags: 0,
        MiscFlags: 0,
    };
    let mut tex: Option<ID3D11Texture2D> = None;
    unsafe {
        device
            .CreateTexture2D(&desc, None, Some(&mut tex))
            .map_err(|e| GfxError::Render(format!("CreateTexture2D(dummy) failed: {e}")))?;
    }
    tex.ok_or_else(|| GfxError::Render("dummy texture returned null".into()))
}

fn map_dxgi_error(err: windows::core::Error) -> GfxError {
    if err.code() == DXGI_ERROR_DEVICE_REMOVED || err.code() == DXGI_ERROR_DEVICE_RESET {
        GfxError::DeviceLost
    } else {
        GfxError::Render(format!("DXGI error: {err}"))
    }
}
