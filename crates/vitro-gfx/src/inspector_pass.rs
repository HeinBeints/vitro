//! Phase 2 Lazy Option 2 GPU Inspector pixel shader pass (`PSMainInspector`).
//!
//! Zero GPU or CPU initialization cost during Phase 0/1; created on-demand the
//! first time the user invokes the Inspector or opens an `.exr`/`.hdr`/`.dds`/`.ktx2`/`.tga`.

use vitro_core::AppState;
use windows::Win32::Graphics::Direct3D11::{
    ID3D11Buffer, ID3D11Device, ID3D11DeviceContext, ID3D11PixelShader, ID3D11SamplerState,
    D3D11_COMPARISON_NEVER, D3D11_FILTER_MIN_MAG_MIP_LINEAR, D3D11_FILTER_MIN_MAG_MIP_POINT,
    D3D11_SAMPLER_DESC, D3D11_TEXTURE_ADDRESS_WRAP,
};

use crate::device::{create_constant_buffer, update_constant_buffer};
use crate::shaders::{
    InspectorParams, IMAGE_QUAD_INSPECTOR_PS, INSPECTOR_FLAG_PIXEL_GRID,
    INSPECTOR_FLAG_TILE_BORDERS, INSPECTOR_FLAG_WRAP_SAMPLER,
};
use crate::GfxError;

/// Lazy-loaded Option 2 pixel shader, `b1` cbuffer, and wrap samplers for 3x3 tiling.
pub struct InspectorPass {
    ps_inspector: ID3D11PixelShader,
    cb_inspector: ID3D11Buffer,
    sampler_linear_wrap: ID3D11SamplerState,
    sampler_point_wrap: ID3D11SamplerState,
}

impl InspectorPass {
    pub fn new(device: &ID3D11Device) -> Result<Self, GfxError> {
        let _span = vitro_trace::span("gfx", "InspectorPass::new");

        let mut ps_inspector: Option<ID3D11PixelShader> = None;
        unsafe {
            device
                .CreatePixelShader(IMAGE_QUAD_INSPECTOR_PS, None, Some(&mut ps_inspector))
                .map_err(|e| {
                    GfxError::Shader(format!("CreatePixelShader(PSMainInspector) failed: {e}"))
                })?;
        }

        let cb_inspector = create_constant_buffer::<InspectorParams>(device)?;
        let sampler_linear_wrap = create_wrap_sampler(device, D3D11_FILTER_MIN_MAG_MIP_LINEAR)?;
        let sampler_point_wrap = create_wrap_sampler(device, D3D11_FILTER_MIN_MAG_MIP_POINT)?;

        Ok(Self {
            ps_inspector: ps_inspector.unwrap(),
            cb_inspector,
            sampler_linear_wrap,
            sampler_point_wrap,
        })
    }

    /// Updates `InspectorParams` (`cb1`) and binds `PSMainInspector` + all 4 samplers (`s0..s3`).
    pub fn bind(
        &self,
        context: &ID3D11DeviceContext,
        cb_quad: &ID3D11Buffer,
        sampler_linear_clamp: &ID3D11SamplerState,
        sampler_point_clamp: &ID3D11SamplerState,
        state: &AppState,
        mip_count: u32,
    ) -> Result<(), GfxError> {
        let insp = &state.inspector;
        let mut inspector_flags = 0u32;
        if insp.tiling_3x3 {
            inspector_flags |= INSPECTOR_FLAG_WRAP_SAMPLER;
            if insp.show_tile_seams {
                inspector_flags |= INSPECTOR_FLAG_TILE_BORDERS;
            }
        }
        if insp.force_pixel_grid == Some(true) {
            inspector_flags |= INSPECTOR_FLAG_PIXEL_GRID;
        }

        // Explicit mip override when the user scrubs mip levels (> 0) or on multi-mip DDS/KTX2
        // when mip > 0; otherwise automatic mip selection (-1.0) unless user explicitly stepped mip.
        let mip_level = if insp.mip_level > 0 && mip_count > 1 {
            insp.mip_level.min(mip_count - 1) as f32
        } else {
            -1.0
        };

        let params = InspectorParams {
            channel_mode: insp.channel_mode as u32,
            tonemap_mode: insp.tone_map as u32,
            exposure_ev: insp.ev_exposure,
            gamma: insp.gamma,
            mip_level,
            inspector_flags,
            grid_opacity: 0.30,
            tile_border_alpha: 0.55,
            tile_border_color: [0.45, 0.80, 1.0, 1.0],
        };
        update_constant_buffer(context, &self.cb_inspector, &params)?;

        unsafe {
            context.PSSetShader(&self.ps_inspector, None);
            context.PSSetConstantBuffers(
                0,
                Some(&[Some(cb_quad.clone()), Some(self.cb_inspector.clone())]),
            );
            context.PSSetSamplers(
                0,
                Some(&[
                    Some(sampler_linear_clamp.clone()),
                    Some(sampler_point_clamp.clone()),
                    Some(self.sampler_linear_wrap.clone()),
                    Some(self.sampler_point_wrap.clone()),
                ]),
            );
        }

        Ok(())
    }
}

fn create_wrap_sampler(
    device: &ID3D11Device,
    filter: windows::Win32::Graphics::Direct3D11::D3D11_FILTER,
) -> Result<ID3D11SamplerState, GfxError> {
    let desc = D3D11_SAMPLER_DESC {
        Filter: filter,
        AddressU: D3D11_TEXTURE_ADDRESS_WRAP,
        AddressV: D3D11_TEXTURE_ADDRESS_WRAP,
        AddressW: D3D11_TEXTURE_ADDRESS_WRAP,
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
            .map_err(|e| GfxError::DeviceInit(format!("CreateSamplerState(wrap) failed: {e}")))?;
    }
    sampler.ok_or_else(|| GfxError::DeviceInit("CreateSamplerState(wrap) returned null".into()))
}
