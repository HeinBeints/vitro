//! Phase 2 Lazy Option 2 GPU Compute Histogram (`shaders/histogram_cs.hlsl`).
//!
//! Runs `CSClearHistogram` + `CSHistogram` (`[numthreads(16, 16, 1)]` with
//! `groupshared uint gs_bins[4][256]`) into a 1024-uint `RWStructuredBuffer<uint>`
//! (`[0..255]=R`, `[256..511]=G`, `[512..767]=B`, `[768..1023]=Rec.709 Luma`).

use vitro_core::{HistogramData, ToneMapMode};
use windows::Win32::Graphics::Direct3D11::{
    ID3D11Buffer, ID3D11ComputeShader, ID3D11Device, ID3D11DeviceContext,
    ID3D11UnorderedAccessView, D3D11_BIND_UNORDERED_ACCESS, D3D11_BUFFER_DESC, D3D11_BUFFER_UAV,
    D3D11_CPU_ACCESS_READ, D3D11_MAPPED_SUBRESOURCE, D3D11_MAP_READ,
    D3D11_RESOURCE_MISC_BUFFER_STRUCTURED, D3D11_UAV_DIMENSION_BUFFER,
    D3D11_UNORDERED_ACCESS_VIEW_DESC, D3D11_UNORDERED_ACCESS_VIEW_DESC_0, D3D11_USAGE_DEFAULT,
    D3D11_USAGE_STAGING,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_UNKNOWN;

use crate::device::{create_constant_buffer, update_constant_buffer};
use crate::image_pass::GpuImage;
use crate::shaders::{HistogramParams, HISTOGRAM_CLEAR_CS, HISTOGRAM_CS, HIST_FLAG_INPUT_LINEAR};
use crate::GfxError;

const HISTOGRAM_BIN_COUNT: u32 = 1024; // 4 channels x 256 bins

/// Lazy-initialized GPU compute histogram pipeline and readback buffer.
pub struct GpuHistogram {
    cs_clear: ID3D11ComputeShader,
    cs_histogram: ID3D11ComputeShader,
    cb_params: ID3D11Buffer,
    gpu_buffer: ID3D11Buffer,
    uav: ID3D11UnorderedAccessView,
    staging_buffer: ID3D11Buffer,
}

impl GpuHistogram {
    pub fn new(device: &ID3D11Device) -> Result<Self, GfxError> {
        let _span = vitro_trace::span("gfx", "GpuHistogram::new");

        let mut cs_clear: Option<ID3D11ComputeShader> = None;
        let mut cs_histogram: Option<ID3D11ComputeShader> = None;
        unsafe {
            device
                .CreateComputeShader(HISTOGRAM_CLEAR_CS, None, Some(&mut cs_clear))
                .map_err(|e| {
                    GfxError::Shader(format!("CreateComputeShader(CSClearHistogram) failed: {e}"))
                })?;
            device
                .CreateComputeShader(HISTOGRAM_CS, None, Some(&mut cs_histogram))
                .map_err(|e| {
                    GfxError::Shader(format!("CreateComputeShader(CSHistogram) failed: {e}"))
                })?;
        }

        let cb_params = create_constant_buffer::<HistogramParams>(device)?;

        let byte_width = HISTOGRAM_BIN_COUNT * 4;
        let gpu_desc = D3D11_BUFFER_DESC {
            ByteWidth: byte_width,
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_UNORDERED_ACCESS.0 as u32,
            CPUAccessFlags: 0,
            MiscFlags: D3D11_RESOURCE_MISC_BUFFER_STRUCTURED.0 as u32,
            StructureByteStride: 4,
        };
        let mut gpu_buffer: Option<ID3D11Buffer> = None;
        unsafe {
            device
                .CreateBuffer(&gpu_desc, None, Some(&mut gpu_buffer))
                .map_err(|e| {
                    GfxError::DeviceInit(format!("CreateBuffer(histogram UAV) failed: {e}"))
                })?;
        }
        let gpu_buffer = gpu_buffer
            .ok_or_else(|| GfxError::DeviceInit("histogram gpu_buffer returned null".into()))?;

        let uav_desc = D3D11_UNORDERED_ACCESS_VIEW_DESC {
            Format: DXGI_FORMAT_UNKNOWN,
            ViewDimension: D3D11_UAV_DIMENSION_BUFFER,
            Anonymous: D3D11_UNORDERED_ACCESS_VIEW_DESC_0 {
                Buffer: D3D11_BUFFER_UAV {
                    FirstElement: 0,
                    NumElements: HISTOGRAM_BIN_COUNT,
                    Flags: 0,
                },
            },
        };
        let mut uav: Option<ID3D11UnorderedAccessView> = None;
        unsafe {
            device
                .CreateUnorderedAccessView(&gpu_buffer, Some(&uav_desc), Some(&mut uav))
                .map_err(|e| {
                    GfxError::DeviceInit(format!(
                        "CreateUnorderedAccessView(histogram) failed: {e}"
                    ))
                })?;
        }
        let uav = uav.ok_or_else(|| GfxError::DeviceInit("histogram UAV returned null".into()))?;

        let staging_desc = D3D11_BUFFER_DESC {
            ByteWidth: byte_width,
            Usage: D3D11_USAGE_STAGING,
            BindFlags: 0,
            CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
            MiscFlags: 0,
            StructureByteStride: 0,
        };
        let mut staging_buffer: Option<ID3D11Buffer> = None;
        unsafe {
            device
                .CreateBuffer(&staging_desc, None, Some(&mut staging_buffer))
                .map_err(|e| {
                    GfxError::DeviceInit(format!("CreateBuffer(histogram staging) failed: {e}"))
                })?;
        }
        let staging_buffer = staging_buffer
            .ok_or_else(|| GfxError::DeviceInit("histogram staging returned null".into()))?;

        Ok(Self {
            cs_clear: cs_clear.unwrap(),
            cs_histogram: cs_histogram.unwrap(),
            cb_params,
            gpu_buffer,
            uav,
            staging_buffer,
        })
    }

    /// Dispatches `CSClearHistogram` + `CSHistogram` on `gpu_image` and reads back
    /// the 256-bin R, G, B, and Rec.709 Luma histogram counts.
    pub fn compute(
        &self,
        context: &ID3D11DeviceContext,
        gpu_image: &GpuImage,
        ev_exposure: f32,
        gamma: f32,
        tone_map: ToneMapMode,
        mip_level: u32,
    ) -> Result<HistogramData, GfxError> {
        let _span = vitro_trace::span("gfx", "GpuHistogram::compute");

        let clamped_mip = mip_level.min(gpu_image.mip_count.saturating_sub(1));
        let mip_w = (gpu_image.width >> clamped_mip).max(1);
        let mip_h = (gpu_image.height >> clamped_mip).max(1);

        // Exact pixel counts (stride=1) up to 16 MP; stride=2 for gigantic 50-100 MP images.
        let total_px = (mip_w as u64) * (mip_h as u64);
        let stride = if total_px > 16_777_216 { 2 } else { 1 };

        let mut flags = 0u32;
        if gpu_image.srv_is_linear {
            flags |= HIST_FLAG_INPUT_LINEAR;
        }

        let params = HistogramParams {
            mip_width: mip_w,
            mip_height: mip_h,
            mip_level: clamped_mip,
            stride,
            exposure_ev: ev_exposure,
            gamma: gamma.max(0.05),
            tonemap_mode: tone_map as u32,
            flags,
        };
        update_constant_buffer(context, &self.cb_params, &params)?;

        let sample_w = mip_w.div_ceil(stride);
        let sample_h = mip_h.div_ceil(stride);
        let groups_x = sample_w.div_ceil(16).max(1);
        let groups_y = sample_h.div_ceil(16).max(1);

        let uav_opt = [Some(self.uav.clone())];
        let uav_none: [Option<ID3D11UnorderedAccessView>; 1] = [None];

        unsafe {
            // 1. Clear all 1024 uint bins via CSClearHistogram (4 groups x 256 threads).
            context.CSSetShader(&self.cs_clear, None);
            context.CSSetUnorderedAccessViews(0, 1, Some(uav_opt.as_ptr()), None);
            context.Dispatch(4, 1, 1);

            // 2. Accumulate groupshared histograms and merge into global UAV.
            context.CSSetShader(&self.cs_histogram, None);
            context.CSSetConstantBuffers(0, Some(&[Some(self.cb_params.clone())]));
            context.CSSetShaderResources(0, Some(&[Some(gpu_image.srv.clone())]));
            context.Dispatch(groups_x, groups_y, 1);

            // 3. Unbind CS SRV & UAV cleanly to avoid resource state hazards.
            context.CSSetShaderResources(0, Some(&[None]));
            context.CSSetUnorderedAccessViews(0, 1, Some(uav_none.as_ptr()), None);
            context.CSSetShader(None, None);

            // 4. Copy GPU structured buffer into CPU-readable staging buffer.
            context.CopyResource(&self.staging_buffer, &self.gpu_buffer);

            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            context
                .Map(
                    &self.staging_buffer,
                    0,
                    D3D11_MAP_READ,
                    0,
                    Some(&mut mapped),
                )
                .map_err(|e| GfxError::Render(format!("histogram staging Map failed: {e}")))?;

            let slice = std::slice::from_raw_parts(
                mapped.pData as *const u32,
                HISTOGRAM_BIN_COUNT as usize,
            );
            let mut raw = [0u32; HISTOGRAM_BIN_COUNT as usize];
            raw.copy_from_slice(slice);
            context.Unmap(&self.staging_buffer, 0);

            HistogramData::from_gpu_buffer(&raw)
                .ok_or_else(|| GfxError::Render("invalid histogram readback length".into()))
        }
    }
}
