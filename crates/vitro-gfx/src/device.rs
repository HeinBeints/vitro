//! Phase 0 Direct3D 11 device creation (Hardware & WARP), DXGI format mapping,
//! and output monitor HDR capability detection (`IDXGIOutput6::GetDesc1`).

use vitro_core::PixelFormat;
use windows::core::Interface;
use windows::Win32::Foundation::HMODULE;
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP, D3D_FEATURE_LEVEL, D3D_FEATURE_LEVEL_11_0,
    D3D_FEATURE_LEVEL_11_1,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Buffer, ID3D11Device, ID3D11DeviceContext, D3D11_BIND_CONSTANT_BUFFER,
    D3D11_BUFFER_DESC, D3D11_CPU_ACCESS_WRITE, D3D11_CREATE_DEVICE_BGRA_SUPPORT,
    D3D11_CREATE_DEVICE_SINGLETHREADED, D3D11_MAPPED_SUBRESOURCE, D3D11_MAP_WRITE_DISCARD,
    D3D11_SDK_VERSION, D3D11_USAGE_DYNAMIC,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020, DXGI_FORMAT, DXGI_FORMAT_B8G8R8A8_UNORM_SRGB,
    DXGI_FORMAT_BC1_UNORM, DXGI_FORMAT_BC1_UNORM_SRGB, DXGI_FORMAT_BC2_UNORM,
    DXGI_FORMAT_BC2_UNORM_SRGB, DXGI_FORMAT_BC3_UNORM, DXGI_FORMAT_BC3_UNORM_SRGB,
    DXGI_FORMAT_BC4_SNORM, DXGI_FORMAT_BC4_UNORM, DXGI_FORMAT_BC5_SNORM, DXGI_FORMAT_BC5_UNORM,
    DXGI_FORMAT_BC6H_SF16, DXGI_FORMAT_BC6H_UF16, DXGI_FORMAT_BC7_UNORM,
    DXGI_FORMAT_BC7_UNORM_SRGB, DXGI_FORMAT_R16G16B16A16_FLOAT, DXGI_FORMAT_R8G8B8A8_UNORM,
    DXGI_FORMAT_R8G8B8A8_UNORM_SRGB,
};
use windows::Win32::Graphics::Dxgi::{
    IDXGIAdapter, IDXGIDevice, IDXGIDevice3, IDXGIFactory2, IDXGIOutput6,
};

use crate::{DisplayColorCaps, GfxError, RendererBackend};

/// Owned Phase 0 Direct3D 11 device, immediate context, and DXGI factory.
pub struct GpuDevice {
    pub device: ID3D11Device,
    pub context: ID3D11DeviceContext,
    pub dxgi_device: IDXGIDevice,
    pub dxgi_adapter: IDXGIAdapter,
    pub dxgi_factory: IDXGIFactory2,
    pub is_warp: bool,
}

impl GpuDevice {
    /// Initializes a Direct3D 11.1/11.0 device with BGRA support (required for Direct2D interop).
    ///
    /// Honors `VITRO_FORCE_WARP=1` automatically so CI visual tests and WARP benchmarks
    /// run deterministically on GPU-less virtual machines.
    pub fn new(backend: RendererBackend) -> Result<Self, GfxError> {
        let _span = vitro_trace::span("gfx", "D3D11CreateDevice");

        let env_warp = std::env::var("VITRO_FORCE_WARP")
            .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
            .unwrap_or(false);
        let force_warp = backend == RendererBackend::WarpOffscreen || env_warp;

        let (device, context, is_warp) = if force_warp {
            let (d, c) = create_device_with_driver(D3D_DRIVER_TYPE_WARP)?;
            (d, c, true)
        } else {
            match create_device_with_driver(D3D_DRIVER_TYPE_HARDWARE) {
                Ok((d, c)) => (d, c, false),
                Err(_) => {
                    // Graceful automatic fallback to software WARP if no HW adapter exists.
                    let (d, c) = create_device_with_driver(D3D_DRIVER_TYPE_WARP)?;
                    (d, c, true)
                }
            }
        };

        let dxgi_device: IDXGIDevice = device
            .cast()
            .map_err(|e| GfxError::DeviceInit(format!("IDXGIDevice cast failed: {e}")))?;
        let dxgi_adapter = unsafe {
            dxgi_device
                .GetAdapter()
                .map_err(|e| GfxError::DeviceInit(format!("GetAdapter failed: {e}")))?
        };
        let dxgi_factory: IDXGIFactory2 = unsafe {
            dxgi_adapter
                .GetParent()
                .map_err(|e| GfxError::DeviceInit(format!("IDXGIFactory2 GetParent failed: {e}")))?
        };

        Ok(Self {
            device,
            context,
            dxgi_device,
            dxgi_adapter,
            dxgi_factory,
            is_warp,
        })
    }

    /// Asks DXGI / WDDM to discard internal driver-pooled destroyed GPU resources immediately,
    /// keeping committed private memory low during rapid scrolling across mixed-resolution folders.
    pub fn trim(&self) {
        if let Ok(dev3) = self.dxgi_device.cast::<IDXGIDevice3>() {
            unsafe {
                dev3.Trim();
            }
        }
    }

    /// Queries the primary output (or output containing the window) via `IDXGIOutput6::GetDesc1()`
    /// to detect Windows HDR / scRGB capability.
    pub fn query_display_caps(&self) -> DisplayColorCaps {
        let mut caps = DisplayColorCaps::default();

        // WARP headless virtual adapters have no physical HDR monitor outputs.
        if self.is_warp {
            return caps;
        }

        let mut output_idx = 0u32;
        while let Ok(output) = unsafe { self.dxgi_adapter.EnumOutputs(output_idx) } {
            if let Ok(output6) = output.cast::<IDXGIOutput6>() {
                if let Ok(desc) = unsafe { output6.GetDesc1() } {
                    let is_hdr = desc.ColorSpace == DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020;
                    if is_hdr || output_idx == 0 {
                        caps = DisplayColorCaps {
                            is_hdr,
                            max_luminance_nits: if desc.MaxLuminance > 1.0 {
                                desc.MaxLuminance
                            } else if is_hdr {
                                400.0
                            } else {
                                80.0
                            },
                            min_luminance_nits: desc.MinLuminance.max(0.0),
                        };
                        if is_hdr {
                            break;
                        }
                    }
                }
            }
            output_idx += 1;
        }

        caps
    }
}

fn create_device_with_driver(
    driver_type: windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE,
) -> Result<(ID3D11Device, ID3D11DeviceContext), GfxError> {
    // BGRA_SUPPORT is mandatory for Direct2D 1.1; SINGLETHREADED trims lock overhead on UI thread.
    let flags = D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_SINGLETHREADED;
    let levels_11_1 = [D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0];
    let levels_11_0 = [D3D_FEATURE_LEVEL_11_0];

    for levels in [&levels_11_1[..], &levels_11_0[..]] {
        let mut device: Option<ID3D11Device> = None;
        let mut context: Option<ID3D11DeviceContext> = None;
        let mut actual_level = D3D_FEATURE_LEVEL(0);

        let res = unsafe {
            D3D11CreateDevice(
                None,
                driver_type,
                HMODULE::default(),
                flags,
                Some(levels),
                D3D11_SDK_VERSION,
                Some(&mut device),
                Some(&mut actual_level),
                Some(&mut context),
            )
        };

        if res.is_ok() {
            if let (Some(d), Some(c)) = (device, context) {
                return Ok((d, c));
            }
        }
    }

    Err(GfxError::DeviceInit(format!(
        "D3D11CreateDevice failed for driver {:?}",
        driver_type
    )))
}

/// Maps Vitro's cross-crate `PixelFormat` directly onto D3D11 `DXGI_FORMAT`
/// (preserving direct BC1–BC7 block-compressed VRAM upload without CPU decompression).
#[inline]
pub fn pixel_format_to_dxgi(format: PixelFormat) -> DXGI_FORMAT {
    match format {
        PixelFormat::Rgba8UnormSrgb => DXGI_FORMAT_R8G8B8A8_UNORM_SRGB,
        PixelFormat::Rgba8Unorm => DXGI_FORMAT_R8G8B8A8_UNORM,
        PixelFormat::Bgra8UnormSrgb => DXGI_FORMAT_B8G8R8A8_UNORM_SRGB,
        PixelFormat::Rgba16Float => DXGI_FORMAT_R16G16B16A16_FLOAT,
        PixelFormat::Bc1UnormSrgb => DXGI_FORMAT_BC1_UNORM_SRGB,
        PixelFormat::Bc1Unorm => DXGI_FORMAT_BC1_UNORM,
        PixelFormat::Bc2UnormSrgb => DXGI_FORMAT_BC2_UNORM_SRGB,
        PixelFormat::Bc2Unorm => DXGI_FORMAT_BC2_UNORM,
        PixelFormat::Bc3UnormSrgb => DXGI_FORMAT_BC3_UNORM_SRGB,
        PixelFormat::Bc3Unorm => DXGI_FORMAT_BC3_UNORM,
        PixelFormat::Bc4Unorm => DXGI_FORMAT_BC4_UNORM,
        PixelFormat::Bc4Snorm => DXGI_FORMAT_BC4_SNORM,
        PixelFormat::Bc5Unorm => DXGI_FORMAT_BC5_UNORM,
        PixelFormat::Bc5Snorm => DXGI_FORMAT_BC5_SNORM,
        PixelFormat::Bc6hUf16 => DXGI_FORMAT_BC6H_UF16,
        PixelFormat::Bc6hSf16 => DXGI_FORMAT_BC6H_SF16,
        PixelFormat::Bc7UnormSrgb => DXGI_FORMAT_BC7_UNORM_SRGB,
        PixelFormat::Bc7Unorm => DXGI_FORMAT_BC7_UNORM,
    }
}

/// Creates a dynamic `D3D11_BIND_CONSTANT_BUFFER` sized to `std::mem::size_of::<T>()`.
pub fn create_constant_buffer<T: bytemuck::Pod>(
    device: &ID3D11Device,
) -> Result<ID3D11Buffer, GfxError> {
    let byte_width = std::mem::size_of::<T>() as u32;
    debug_assert!(
        byte_width.is_multiple_of(16),
        "cbuffer size must be multiple of 16"
    );

    let desc = D3D11_BUFFER_DESC {
        ByteWidth: byte_width,
        Usage: D3D11_USAGE_DYNAMIC,
        BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
        CPUAccessFlags: D3D11_CPU_ACCESS_WRITE.0 as u32,
        MiscFlags: 0,
        StructureByteStride: 0,
    };

    let mut buffer: Option<ID3D11Buffer> = None;
    unsafe {
        device
            .CreateBuffer(&desc, None, Some(&mut buffer))
            .map_err(|e| GfxError::DeviceInit(format!("CreateBuffer(cbuffer) failed: {e}")))?;
    }
    buffer.ok_or_else(|| GfxError::DeviceInit("CreateBuffer returned null".into()))
}

/// Writes a `Pod` constant buffer struct into a dynamic D3D11 cbuffer via `MAP_WRITE_DISCARD`.
pub fn update_constant_buffer<T: bytemuck::Pod>(
    context: &ID3D11DeviceContext,
    buffer: &ID3D11Buffer,
    data: &T,
) -> Result<(), GfxError> {
    let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
    unsafe {
        context
            .Map(buffer, 0, D3D11_MAP_WRITE_DISCARD, 0, Some(&mut mapped))
            .map_err(|e| GfxError::Render(format!("cbuffer Map failed: {e}")))?;
        let bytes = bytemuck::bytes_of(data);
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), mapped.pData as *mut u8, bytes.len());
        context.Unmap(buffer, 0);
    }
    Ok(())
}
