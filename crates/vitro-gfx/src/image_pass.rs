//! Phase 0 Core Image Quad Pipeline (`shaders/image_quad.hlsl`: `VSMain` + `PSMain`)
//! and direct zero-copy VRAM upload for `RGBA8`, `BGRA8`, `RGBA16F`, and `BC1`–`BC7` mip chains.

use vitro_core::{AppState, DecodedImage, MipLevel, PixelFormat};
use windows::Win32::Graphics::Direct3D::{
    D3D11_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP, D3D11_SRV_DIMENSION_TEXTURE2D,
};
use windows::Win32::Graphics::Direct3D11::{
    ID3D11BlendState, ID3D11Buffer, ID3D11Device, ID3D11DeviceContext, ID3D11PixelShader,
    ID3D11RasterizerState, ID3D11RenderTargetView, ID3D11SamplerState, ID3D11ShaderResourceView,
    ID3D11Texture2D, ID3D11VertexShader, D3D11_BIND_SHADER_RESOURCE, D3D11_BLEND_DESC,
    D3D11_COLOR_WRITE_ENABLE_ALL, D3D11_COMPARISON_NEVER, D3D11_CULL_NONE, D3D11_FILL_SOLID,
    D3D11_FILTER_MIN_MAG_MIP_LINEAR, D3D11_FILTER_MIN_MAG_MIP_POINT, D3D11_RASTERIZER_DESC,
    D3D11_RENDER_TARGET_BLEND_DESC, D3D11_SAMPLER_DESC, D3D11_SHADER_RESOURCE_VIEW_DESC,
    D3D11_SHADER_RESOURCE_VIEW_DESC_0, D3D11_SUBRESOURCE_DATA, D3D11_TEX2D_SRV,
    D3D11_TEXTURE2D_DESC, D3D11_TEXTURE_ADDRESS_CLAMP, D3D11_USAGE_DEFAULT, D3D11_VIEWPORT,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;

use crate::device::{create_constant_buffer, pixel_format_to_dxgi, update_constant_buffer};
use crate::inspector_pass::InspectorPass;
use crate::shaders::{
    ImageQuadParams, FILTER_AUTO, IMAGE_FLAG_INPUT_LINEAR, IMAGE_FLAG_OUTPUT_SCRGB,
    IMAGE_FLAG_PIXEL_GRID_AUTO, IMAGE_FLAG_PIXEL_GRID_FORCE, IMAGE_QUAD_PS, IMAGE_QUAD_VS,
};
use crate::GfxError;

/// Active uploaded image living in D3D11 VRAM.
pub struct GpuImage {
    pub texture: ID3D11Texture2D,
    pub srv: ID3D11ShaderResourceView,
    pub width: u32,
    pub height: u32,
    pub mip_count: u32,
    pub format: PixelFormat,
    /// True if `Texture2D.SampleLevel` / `Load` returns linear RGB (HDR float or `_SRGB` SRV).
    pub srv_is_linear: bool,
    pub is_hdr: bool,
}

/// Phase 0 GPU pipeline — minimal footprint, zero Direct2D or Inspector overhead.
pub struct ImagePass {
    vs: ID3D11VertexShader,
    ps_base: ID3D11PixelShader,
    cb_quad: ID3D11Buffer,
    sampler_linear_clamp: ID3D11SamplerState,
    sampler_point_clamp: ID3D11SamplerState,
    rasterizer: ID3D11RasterizerState,
    blend_replace: ID3D11BlendState,
    active_image: Option<GpuImage>,
    filter_mode: u32,
}

impl ImagePass {
    /// Creates ONLY Phase 0 D3D11 objects from pre-compiled embedded DXBC bytecode.
    pub fn new(device: &ID3D11Device) -> Result<Self, GfxError> {
        let _span = vitro_trace::span("gfx", "ImagePass::new");

        let mut vs: Option<ID3D11VertexShader> = None;
        let mut ps_base: Option<ID3D11PixelShader> = None;
        unsafe {
            device
                .CreateVertexShader(IMAGE_QUAD_VS, None, Some(&mut vs))
                .map_err(|e| {
                    GfxError::Shader(format!("CreateVertexShader(image_quad) failed: {e}"))
                })?;
            device
                .CreatePixelShader(IMAGE_QUAD_PS, None, Some(&mut ps_base))
                .map_err(|e| {
                    GfxError::Shader(format!("CreatePixelShader(image_quad) failed: {e}"))
                })?;
        }

        let cb_quad = create_constant_buffer::<ImageQuadParams>(device)?;
        let sampler_linear_clamp = create_clamp_sampler(device, D3D11_FILTER_MIN_MAG_MIP_LINEAR)?;
        let sampler_point_clamp = create_clamp_sampler(device, D3D11_FILTER_MIN_MAG_MIP_POINT)?;

        let rast_desc = D3D11_RASTERIZER_DESC {
            FillMode: D3D11_FILL_SOLID,
            CullMode: D3D11_CULL_NONE,
            FrontCounterClockwise: false.into(),
            DepthBias: 0,
            DepthBiasClamp: 0.0,
            SlopeScaledDepthBias: 0.0,
            DepthClipEnable: false.into(),
            ScissorEnable: false.into(),
            MultisampleEnable: false.into(),
            AntialiasedLineEnable: false.into(),
        };
        let mut rasterizer: Option<ID3D11RasterizerState> = None;
        unsafe {
            device
                .CreateRasterizerState(&rast_desc, Some(&mut rasterizer))
                .map_err(|e| GfxError::DeviceInit(format!("CreateRasterizerState failed: {e}")))?;
        }

        let mut blend_desc = D3D11_BLEND_DESC::default();
        blend_desc.RenderTarget[0] = D3D11_RENDER_TARGET_BLEND_DESC {
            BlendEnable: false.into(),
            RenderTargetWriteMask: D3D11_COLOR_WRITE_ENABLE_ALL.0 as u8,
            ..Default::default()
        };
        let mut blend_replace: Option<ID3D11BlendState> = None;
        unsafe {
            device
                .CreateBlendState(&blend_desc, Some(&mut blend_replace))
                .map_err(|e| GfxError::DeviceInit(format!("CreateBlendState failed: {e}")))?;
        }

        Ok(Self {
            vs: vs.unwrap(),
            ps_base: ps_base.unwrap(),
            cb_quad,
            sampler_linear_clamp,
            sampler_point_clamp,
            rasterizer: rasterizer.unwrap(),
            blend_replace: blend_replace.unwrap(),
            active_image: None,
            filter_mode: FILTER_AUTO,
        })
    }

    #[inline]
    pub fn active_image(&self) -> Option<&GpuImage> {
        self.active_image.as_ref()
    }

    /// Drops the currently uploaded GPU image from VRAM so subsequent draws render an empty canvas.
    #[inline]
    pub fn clear_image(&mut self) {
        self.active_image = None;
    }

    /// Overrides the sampling filter mode (`FILTER_AUTO`, `FILTER_BILINEAR`, `FILTER_CATMULL_ROM`, `FILTER_NEAREST`).
    #[inline]
    pub fn set_filter_mode(&mut self, filter_mode: u32) {
        self.filter_mode = filter_mode;
    }

    /// Uploads a decoded image (`RGBA8`, `BGRA8`, `RGBA16F`, or direct `BC1`–`BC7` mip chain)
    /// straight into D3D11 VRAM without CPU decompression.
    ///
    /// Reuses the existing `ID3D11Texture2D` in-place via `UpdateSubresource` whenever dimensions,
    /// mip count, and format match (eliminating WDDM texture-pool commit growth). Returns `Ok(true)`
    /// if a previous texture was replaced by a new allocation.
    pub fn upload_image(
        &mut self,
        device: &ID3D11Device,
        context: &ID3D11DeviceContext,
        image: &DecodedImage,
    ) -> Result<bool, GfxError> {
        let _span = vitro_trace::span("gfx", "ImagePass::upload_image");

        if image.width == 0 || image.height == 0 || image.mips.is_empty() {
            return Err(GfxError::TextureUpload(
                "decoded image has zero dimensions or empty mip chain".into(),
            ));
        }

        let max_mips = max_mip_levels(image.width, image.height);
        if image.mips.len() > max_mips as usize {
            return Err(GfxError::TextureUpload(format!(
                "mip count {} exceeds maximum {max_mips} for {}x{} texture",
                image.mips.len(),
                image.width,
                image.height
            )));
        }

        let dxgi_fmt = pixel_format_to_dxgi(image.format);
        let mip_count = image.mips.len() as u32;

        let mut pitches = Vec::with_capacity(image.mips.len());
        let mut subresources = Vec::with_capacity(image.mips.len());
        for (idx, mip) in image.mips.iter().enumerate() {
            let pitch =
                validate_mip_subresource(image.format, image.width, image.height, idx, mip)?;
            pitches.push(pitch);
            subresources.push(D3D11_SUBRESOURCE_DATA {
                pSysMem: mip.data.as_ptr() as *const _,
                SysMemPitch: pitch,
                SysMemSlicePitch: 0,
            });
        }

        // Hardware _SRGB textures decode to linear automatically on SampleLevel/Load;
        // HDR float formats (RGBA16F / BC6H) are natively linear.
        let srv_is_linear = image.format.is_srgb() || image.format.is_hdr();
        let is_hdr = image.format.is_hdr() || image.color_space.is_hdr;

        // Fast zero-allocation in-place GPU upload when dimensions, mip count, and format match!
        if let Some(existing) = &mut self.active_image {
            if existing.width == image.width
                && existing.height == image.height
                && existing.mip_count == mip_count
                && existing.format == image.format
            {
                for (idx, (mip, &pitch)) in image.mips.iter().zip(pitches.iter()).enumerate() {
                    unsafe {
                        context.UpdateSubresource(
                            &existing.texture,
                            idx as u32,
                            None,
                            mip.data.as_ptr() as *const _,
                            pitch,
                            0,
                        );
                    }
                }
                existing.srv_is_linear = srv_is_linear;
                existing.is_hdr = is_hdr;
                return Ok(false);
            }
        }

        let had_previous = self.active_image.is_some();

        let desc = D3D11_TEXTURE2D_DESC {
            Width: image.width,
            Height: image.height,
            MipLevels: mip_count,
            ArraySize: 1,
            Format: dxgi_fmt,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
            CPUAccessFlags: 0,
            MiscFlags: 0,
        };

        let mut texture: Option<ID3D11Texture2D> = None;
        unsafe {
            device
                .CreateTexture2D(&desc, Some(subresources.as_ptr()), Some(&mut texture))
                .map_err(|e| {
                    GfxError::TextureUpload(format!(
                        "CreateTexture2D({}x{}, {:?}, mips={mip_count}) failed: {e}",
                        image.width, image.height, image.format
                    ))
                })?;
        }
        let texture = texture
            .ok_or_else(|| GfxError::TextureUpload("CreateTexture2D returned null".into()))?;

        let srv_desc = D3D11_SHADER_RESOURCE_VIEW_DESC {
            Format: dxgi_fmt,
            ViewDimension: D3D11_SRV_DIMENSION_TEXTURE2D,
            Anonymous: D3D11_SHADER_RESOURCE_VIEW_DESC_0 {
                Texture2D: D3D11_TEX2D_SRV {
                    MostDetailedMip: 0,
                    MipLevels: mip_count,
                },
            },
        };
        let mut srv: Option<ID3D11ShaderResourceView> = None;
        unsafe {
            device
                .CreateShaderResourceView(&texture, Some(&srv_desc), Some(&mut srv))
                .map_err(|e| {
                    GfxError::TextureUpload(format!("CreateShaderResourceView failed: {e}"))
                })?;
        }
        let srv = srv.ok_or_else(|| {
            GfxError::TextureUpload("CreateShaderResourceView returned null".into())
        })?;

        self.active_image = Some(GpuImage {
            texture,
            srv,
            width: image.width,
            height: image.height,
            mip_count,
            format: image.format,
            srv_is_linear,
            is_hdr,
        });

        Ok(had_previous)
    }

    /// Fast in-place GPU texture update for animated GIF/WebP frames (zero texture reallocation
    /// when dimensions match the active `RGBA8` texture).
    pub fn update_animation_frame(
        &mut self,
        device: &ID3D11Device,
        context: &ID3D11DeviceContext,
        width: u32,
        height: u32,
        rgba8: &[u8],
    ) -> Result<(), GfxError> {
        if width == 0 || height == 0 {
            return Err(GfxError::TextureUpload(
                "animation frame has zero dimensions".into(),
            ));
        }
        let row_pitch = width
            .checked_mul(4)
            .ok_or_else(|| GfxError::TextureUpload("animation frame row_pitch overflow".into()))?;
        let expected = (row_pitch as usize)
            .checked_mul(height as usize)
            .ok_or_else(|| GfxError::TextureUpload("animation frame byte size overflow".into()))?;
        if rgba8.len() < expected {
            return Err(GfxError::TextureUpload(format!(
                "animation frame buffer too small: got {}, expected >= {expected}",
                rgba8.len()
            )));
        }

        if let Some(gpu_img) = &self.active_image {
            if gpu_img.width == width
                && gpu_img.height == height
                && matches!(
                    gpu_img.format,
                    PixelFormat::Rgba8UnormSrgb | PixelFormat::Rgba8Unorm
                )
            {
                unsafe {
                    context.UpdateSubresource(
                        &gpu_img.texture,
                        0,
                        None,
                        rgba8.as_ptr() as *const _,
                        row_pitch,
                        0,
                    );
                }
                return Ok(());
            }
        }

        // Dimensions or format changed — perform standard upload.
        let img = DecodedImage::from_rgba8(
            width,
            height,
            rgba8.to_vec(),
            vitro_core::ImageSourceFormat::Gif,
            true,
        );
        self.upload_image(device, context, &img).map(|_| ())
    }

    /// Renders the active image quad onto `rtv` (cleared to transparent `[0,0,0,0]` first
    /// so Windows 11 Acrylic/Mica shines cleanly through letterboxed margins).
    #[allow(clippy::too_many_arguments)]
    pub fn draw(
        &self,
        context: &ID3D11DeviceContext,
        rtv: &ID3D11RenderTargetView,
        viewport_w: u32,
        viewport_h: u32,
        is_scrgb: bool,
        state: &AppState,
        inspector_pass: Option<&InspectorPass>,
    ) -> Result<(), GfxError> {
        let _span = vitro_trace::span("gfx", "ImagePass::draw");

        let clear_rgba = match state.hud.backdrop {
            vitro_core::AlphaBackdrop::Dark => match state.config.theme {
                vitro_core::UiTheme::Discord => {
                    if is_scrgb {
                        [0.013, 0.014, 0.016, 1.0]
                    } else {
                        // Discord-inspired warm dark graphite (#1E1F22)
                        [0.118, 0.122, 0.133, 1.0]
                    }
                }
                vitro_core::UiTheme::Onyx => {
                    if is_scrgb {
                        [0.008, 0.0085, 0.010, 1.0]
                    } else {
                        // Near-black Onyx charcoal (#141518)
                        [0.078, 0.082, 0.094, 1.0]
                    }
                }
            },
            vitro_core::AlphaBackdrop::Light => {
                if is_scrgb {
                    [0.82, 0.82, 0.85, 1.0]
                } else {
                    [0.92, 0.92, 0.94, 1.0]
                }
            }
            vitro_core::AlphaBackdrop::Acrylic | vitro_core::AlphaBackdrop::Checkerboard => {
                // Clear to transparent black (premultiplied 0,0,0,0) for Acrylic/Mica glass canvas.
                [0.0, 0.0, 0.0, 0.0]
            }
        };

        unsafe {
            context.OMSetRenderTargets(Some(&[Some(rtv.clone())]), None);
            context.ClearRenderTargetView(rtv, &clear_rgba);
        }

        let Some(img) = &self.active_image else {
            return Ok(());
        };

        let dpi_scale = (state.dpi.max(96) as f32) / 96.0;
        let (pan_x, pan_y) = state.camera.pan();
        let zoom = state.camera.zoom();

        let use_inspector =
            inspector_pass.is_some() && state.inspector.needs_inspector_shader(img.is_hdr);

        let mut flags = 0u32;
        if img.srv_is_linear {
            flags |= IMAGE_FLAG_INPUT_LINEAR;
        }
        if is_scrgb {
            flags |= IMAGE_FLAG_OUTPUT_SCRGB;
        }
        match state.inspector.force_pixel_grid {
            None => flags |= IMAGE_FLAG_PIXEL_GRID_AUTO,
            Some(true) => flags |= IMAGE_FLAG_PIXEL_GRID_FORCE,
            Some(false) => {}
        }

        let tile_scale = if use_inspector && state.inspector.tiling_3x3 {
            3.0
        } else {
            1.0
        };

        let quad_params = ImageQuadParams {
            viewport_size: [viewport_w.max(1) as f32, viewport_h.max(1) as f32],
            image_size: [img.width as f32, img.height as f32],
            pan_px: [pan_x, pan_y],
            zoom,
            tile_scale,
            filter_mode: self.filter_mode,
            backdrop_mode: state.hud.backdrop as u32,
            flags,
            checker_size_px: (12.0 * dpi_scale).round().max(4.0),
            pixel_grid_zoom: vitro_core::InspectorState::AUTO_PIXEL_GRID_ZOOM,
            max_mip: img.mip_count.saturating_sub(1) as f32,
            _pad0: [0.0, 0.0],
        };
        update_constant_buffer(context, &self.cb_quad, &quad_params)?;

        let vp = D3D11_VIEWPORT {
            TopLeftX: 0.0,
            TopLeftY: 0.0,
            Width: viewport_w.max(1) as f32,
            Height: viewport_h.max(1) as f32,
            MinDepth: 0.0,
            MaxDepth: 1.0,
        };

        unsafe {
            context.RSSetViewports(Some(&[vp]));
            context.RSSetState(&self.rasterizer);
            context.OMSetBlendState(&self.blend_replace, None, 0xFFFF_FFFF);
            context.IASetInputLayout(None);
            context.IASetPrimitiveTopology(D3D11_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP);

            context.VSSetShader(&self.vs, None);
            context.VSSetConstantBuffers(0, Some(&[Some(self.cb_quad.clone())]));

            context.PSSetShaderResources(0, Some(&[Some(img.srv.clone())]));

            if let (true, Some(insp)) = (use_inspector, inspector_pass) {
                insp.bind(
                    context,
                    &self.cb_quad,
                    &self.sampler_linear_clamp,
                    &self.sampler_point_clamp,
                    state,
                    img.mip_count,
                )?;
            } else {
                context.PSSetShader(&self.ps_base, None);
                context.PSSetConstantBuffers(0, Some(&[Some(self.cb_quad.clone())]));
                context.PSSetSamplers(
                    0,
                    Some(&[
                        Some(self.sampler_linear_clamp.clone()),
                        Some(self.sampler_point_clamp.clone()),
                    ]),
                );
            }

            context.Draw(4, 0);

            // Unbind SRV cleanly so subsequent passes never trip D3D11 resource hazards.
            context.PSSetShaderResources(0, Some(&[None]));
        }

        Ok(())
    }
}

fn create_clamp_sampler(
    device: &ID3D11Device,
    filter: windows::Win32::Graphics::Direct3D11::D3D11_FILTER,
) -> Result<ID3D11SamplerState, GfxError> {
    let desc = D3D11_SAMPLER_DESC {
        Filter: filter,
        AddressU: D3D11_TEXTURE_ADDRESS_CLAMP,
        AddressV: D3D11_TEXTURE_ADDRESS_CLAMP,
        AddressW: D3D11_TEXTURE_ADDRESS_CLAMP,
        MipLODBias: 0.0,
        MaxAnisotropy: 1,
        ComparisonFunc: D3D11_COMPARISON_NEVER,
        BorderColor: [0.0; 4],
        MinLOD: 0.0,
        MaxLOD: f32::MAX,
    };
    let mut sampler: Option<ID3D11SamplerState> = None;
    unsafe {
        device
            .CreateSamplerState(&desc, Some(&mut sampler))
            .map_err(|e| GfxError::DeviceInit(format!("CreateSamplerState(clamp) failed: {e}")))?;
    }
    sampler.ok_or_else(|| GfxError::DeviceInit("CreateSamplerState returned null".into()))
}

/// Returns the maximum valid D3D11 mip chain length for a `width x height` 2D texture.
#[inline]
pub(crate) fn max_mip_levels(width: u32, height: u32) -> u32 {
    let max_dim = width.max(height).max(1);
    32 - max_dim.leading_zeros()
}

/// Validates mip dimensions, `SysMemPitch` lower bound, and strided buffer bounds before
/// handing `pSysMem` / `SysMemPitch` to `unsafe ID3D11Device::CreateTexture2D`.
pub(crate) fn validate_mip_subresource(
    format: PixelFormat,
    base_width: u32,
    base_height: u32,
    mip_idx: usize,
    mip: &MipLevel,
) -> Result<u32, GfxError> {
    let shift = mip_idx.min(31) as u32;
    let expected_w = (base_width >> shift).max(1);
    let expected_h = (base_height >> shift).max(1);

    if mip.width != expected_w || mip.height != expected_h {
        return Err(GfxError::TextureUpload(format!(
            "mip {mip_idx} dimensions {}x{} do not match expected {expected_w}x{expected_h}",
            mip.width, mip.height
        )));
    }

    let (bw, bh) = format.block_dimensions();
    let blocks_x = expected_w.div_ceil(bw).max(1) as usize;
    let blocks_y = expected_h.div_ceil(bh).max(1) as usize;
    let min_row_pitch_usize = blocks_x
        .checked_mul(format.bytes_per_block() as usize)
        .ok_or_else(|| GfxError::TextureUpload(format!("mip {mip_idx} row pitch overflow")))?;
    let min_row_pitch = u32::try_from(min_row_pitch_usize)
        .map_err(|_| GfxError::TextureUpload(format!("mip {mip_idx} row pitch exceeds u32")))?;

    let pitch = if mip.row_pitch == 0 {
        min_row_pitch
    } else if mip.row_pitch < min_row_pitch {
        return Err(GfxError::TextureUpload(format!(
            "mip {mip_idx} ({expected_w}x{expected_h}, {format:?}) invalid row_pitch {}: must be >= {min_row_pitch}",
            mip.row_pitch
        )));
    } else {
        mip.row_pitch
    };

    let required_bytes = (blocks_y - 1)
        .checked_mul(pitch as usize)
        .and_then(|prefix| prefix.checked_add(min_row_pitch_usize))
        .ok_or_else(|| {
            GfxError::TextureUpload(format!(
                "mip {mip_idx} strided surface byte size overflow (pitch={pitch}, blocks_y={blocks_y})"
            ))
        })?;

    if mip.data.len() < required_bytes {
        return Err(GfxError::TextureUpload(format!(
            "mip {mip_idx} ({expected_w}x{expected_h}, {format:?}) buffer too small for row_pitch={pitch}: got {} bytes, expected >= {required_bytes}",
            mip.data.len()
        )));
    }

    Ok(pitch)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validate_mip_accepts_tightly_packed_and_padded_rows() {
        // 4x4 RGBA8: min_row_pitch = 16, blocks_y = 4
        let tight = MipLevel {
            width: 4,
            height: 4,
            row_pitch: 16,
            data: vec![0u8; 64],
        };
        assert_eq!(
            validate_mip_subresource(PixelFormat::Rgba8Unorm, 4, 4, 0, &tight).unwrap(),
            16
        );

        // Zero row_pitch falls back cleanly to min_row_pitch
        let zero_pitch = MipLevel {
            width: 4,
            height: 4,
            row_pitch: 0,
            data: vec![0u8; 64],
        };
        assert_eq!(
            validate_mip_subresource(PixelFormat::Rgba8Unorm, 4, 4, 0, &zero_pitch).unwrap(),
            16
        );

        // Padded 256-byte rows: required = (4 - 1) * 256 + 16 = 784 bytes
        let padded_exact = MipLevel {
            width: 4,
            height: 4,
            row_pitch: 256,
            data: vec![0u8; 784],
        };
        assert_eq!(
            validate_mip_subresource(PixelFormat::Rgba8Unorm, 4, 4, 0, &padded_exact).unwrap(),
            256
        );

        // Padded BC7 8x8: 2x2 blocks, min_row_pitch = 32, blocks_y = 2, pitch = 128 -> req = 160
        let bc7_padded = MipLevel {
            width: 8,
            height: 8,
            row_pitch: 128,
            data: vec![0u8; 160],
        };
        assert_eq!(
            validate_mip_subresource(PixelFormat::Bc7Unorm, 8, 8, 0, &bc7_padded).unwrap(),
            128
        );
    }

    #[test]
    fn validate_mip_rejects_short_stride_truncated_padded_and_dim_mismatch() {
        // 1. Invalid tiny stride (0 < row_pitch < min_row_pitch)
        let bad_stride = MipLevel {
            width: 4,
            height: 4,
            row_pitch: 8,
            data: vec![0u8; 64],
        };
        assert!(validate_mip_subresource(PixelFormat::Rgba8Unorm, 4, 4, 0, &bad_stride).is_err());

        // 2. Padded stride with only tightly-packed data (would OOB-read inside CreateTexture2D!)
        let truncated_padded = MipLevel {
            width: 4,
            height: 4,
            row_pitch: 256,
            data: vec![0u8; 64],
        };
        assert!(
            validate_mip_subresource(PixelFormat::Rgba8Unorm, 4, 4, 0, &truncated_padded).is_err()
        );

        // 3. One byte short of exact strided requirement (783 < 784)
        let off_by_one = MipLevel {
            width: 4,
            height: 4,
            row_pitch: 256,
            data: vec![0u8; 783],
        };
        assert!(validate_mip_subresource(PixelFormat::Rgba8Unorm, 4, 4, 0, &off_by_one).is_err());

        // 4. Mip dimension mismatch vs base dimensions
        let wrong_mip_dim = MipLevel {
            width: 4,
            height: 4,
            row_pitch: 16,
            data: vec![0u8; 64],
        };
        assert!(
            validate_mip_subresource(PixelFormat::Rgba8Unorm, 16, 16, 1, &wrong_mip_dim).is_err()
        );
    }
}
