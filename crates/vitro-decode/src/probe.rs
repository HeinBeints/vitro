//! Zero-stall CPU pixel probe supporting arbitrary mip levels across both uncompressed
//! (`RGBA8`, `BGRA8`, `RGBA16F`) and block-compressed (`BC1`–`BC7`) textures.
//!
//! For block-compressed textures (`DDS` / `KTX2`), decodes ONLY the single 4×4 block
//! containing `(x, y)` in < 1 µs without decompressing the full texture or stalling the GPU.

use vitro_core::{f16_to_f32, DecodedImage, MipLevel, PixelFormat, PixelSample};

/// Probes exact pixel color at `(x, y)` on `mip_level` (0 = base mip) of `image`.
///
/// Works for uncompressed formats (`RGBA8`, `BGRA8`, `RGBA16F`) AND block-compressed
/// `BC1`, `BC2`, `BC3`, `BC4`, `BC5`, `BC6H`, `BC7` textures by decoding only the single
/// 4×4 block covering `(x, y)`.
pub fn probe_pixel(image: &DecodedImage, x: u32, y: u32, mip_level: u32) -> Option<PixelSample> {
    let mip = image.mips.get(mip_level as usize)?;
    if x >= mip.width || y >= mip.height {
        return None;
    }

    match image.format {
        PixelFormat::Rgba8UnormSrgb | PixelFormat::Rgba8Unorm => {
            let idx = (y as usize) * (mip.row_pitch as usize) + (x as usize) * 4;
            let s = mip.data.get(idx..idx + 4)?;
            Some(sample_from_u8(
                x,
                y,
                [s[0], s[1], s[2], s[3]],
                image.format.is_srgb(),
            ))
        }
        PixelFormat::Bgra8UnormSrgb => {
            let idx = (y as usize) * (mip.row_pitch as usize) + (x as usize) * 4;
            let s = mip.data.get(idx..idx + 4)?;
            Some(sample_from_u8(x, y, [s[2], s[1], s[0], s[3]], true))
        }
        PixelFormat::Rgba16Float => {
            let idx = (y as usize) * (mip.row_pitch as usize) + (x as usize) * 8;
            let s = mip.data.get(idx..idx + 8)?;
            let r = f16_to_f32(u16::from_le_bytes([s[0], s[1]]));
            let g = f16_to_f32(u16::from_le_bytes([s[2], s[3]]));
            let b = f16_to_f32(u16::from_le_bytes([s[4], s[5]]));
            let a = f16_to_f32(u16::from_le_bytes([s[6], s[7]]));
            Some(sample_from_hdr_f32(x, y, [r, g, b, a]))
        }
        fmt if fmt.is_block_compressed() => probe_bcn_pixel(mip, fmt, x, y),
        _ => None,
    }
}

/// Convenience wrapper for probing mip level 0.
#[inline]
pub fn probe_pixel_mip0(image: &DecodedImage, x: u32, y: u32) -> Option<PixelSample> {
    probe_pixel(image, x, y, 0)
}

#[inline]
fn sample_from_u8(x: u32, y: u32, rgba_u8: [u8; 4], _is_srgb: bool) -> PixelSample {
    PixelSample {
        x,
        y,
        rgba_u8,
        rgba_f32: [
            rgba_u8[0] as f32 / 255.0,
            rgba_u8[1] as f32 / 255.0,
            rgba_u8[2] as f32 / 255.0,
            rgba_u8[3] as f32 / 255.0,
        ],
        is_hdr: false,
    }
}

#[inline]
fn sample_from_hdr_f32(x: u32, y: u32, rgba_f32: [f32; 4]) -> PixelSample {
    let to_u8 = |v: f32| -> u8 { (v.clamp(0.0, 1.0) * 255.0).round() as u8 };
    PixelSample {
        x,
        y,
        rgba_u8: [
            to_u8(rgba_f32[0]),
            to_u8(rgba_f32[1]),
            to_u8(rgba_f32[2]),
            to_u8(rgba_f32[3]),
        ],
        rgba_f32,
        is_hdr: true,
    }
}

fn probe_bcn_pixel(mip: &MipLevel, format: PixelFormat, x: u32, y: u32) -> Option<PixelSample> {
    let bx = (x / 4) as usize;
    let by = (y / 4) as usize;
    let lx = (x % 4) as usize;
    let ly = (y % 4) as usize;
    let texel_idx = ly * 4 + lx;

    let bpb = format.bytes_per_block() as usize;
    let offset = by * (mip.row_pitch as usize) + bx * bpb;
    let block = mip.data.get(offset..offset + bpb)?;

    match format {
        PixelFormat::Bc1Unorm | PixelFormat::Bc1UnormSrgb => {
            let rgba = decode_bc1_texel(block, texel_idx, true);
            Some(sample_from_u8(x, y, rgba, format.is_srgb()))
        }
        PixelFormat::Bc2Unorm | PixelFormat::Bc2UnormSrgb => {
            let mut rgba = decode_bc1_texel(&block[8..16], texel_idx, false);
            let alpha_bits = u64::from_le_bytes(block[0..8].try_into().ok()?);
            let a4 = ((alpha_bits >> (texel_idx * 4)) & 0x0F) as u8;
            rgba[3] = (a4 << 4) | a4;
            Some(sample_from_u8(x, y, rgba, format.is_srgb()))
        }
        PixelFormat::Bc3Unorm | PixelFormat::Bc3UnormSrgb => {
            let mut rgba = decode_bc1_texel(&block[8..16], texel_idx, false);
            rgba[3] = decode_bc4_unorm_texel(&block[0..8], texel_idx);
            Some(sample_from_u8(x, y, rgba, format.is_srgb()))
        }
        PixelFormat::Bc4Unorm => {
            let r = decode_bc4_unorm_texel(block, texel_idx);
            Some(sample_from_u8(x, y, [r, 0, 0, 255], false))
        }
        PixelFormat::Bc4Snorm => {
            let rf = decode_bc4_snorm_texel(block, texel_idx);
            let ru8 = ((rf * 0.5 + 0.5).clamp(0.0, 1.0) * 255.0).round() as u8;
            Some(PixelSample {
                x,
                y,
                rgba_u8: [ru8, 0, 0, 255],
                rgba_f32: [rf, 0.0, 0.0, 1.0],
                is_hdr: false,
            })
        }
        PixelFormat::Bc5Unorm => {
            let r = decode_bc4_unorm_texel(&block[0..8], texel_idx);
            let g = decode_bc4_unorm_texel(&block[8..16], texel_idx);
            Some(sample_from_u8(x, y, [r, g, 0, 255], false))
        }
        PixelFormat::Bc5Snorm => {
            let rf = decode_bc4_snorm_texel(&block[0..8], texel_idx);
            let gf = decode_bc4_snorm_texel(&block[8..16], texel_idx);
            let to_u8 = |v: f32| ((v * 0.5 + 0.5).clamp(0.0, 1.0) * 255.0).round() as u8;
            Some(PixelSample {
                x,
                y,
                rgba_u8: [to_u8(rf), to_u8(gf), 0, 255],
                rgba_f32: [rf, gf, 0.0, 1.0],
                is_hdr: false,
            })
        }
        PixelFormat::Bc6hUf16 => {
            let rgb = decode_bc6h_texel(block, texel_idx, false);
            Some(sample_from_hdr_f32(x, y, [rgb[0], rgb[1], rgb[2], 1.0]))
        }
        PixelFormat::Bc6hSf16 => {
            let rgb = decode_bc6h_texel(block, texel_idx, true);
            Some(sample_from_hdr_f32(x, y, [rgb[0], rgb[1], rgb[2], 1.0]))
        }
        PixelFormat::Bc7Unorm | PixelFormat::Bc7UnormSrgb => {
            let rgba = decode_bc7_texel(block, texel_idx);
            Some(sample_from_u8(x, y, rgba, format.is_srgb()))
        }
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// BC1 / BC2 / BC3 / BC4 / BC5 Single-Texel Decoders
// ---------------------------------------------------------------------------

#[inline]
fn rgb565_to_rgb8(c: u16) -> [u8; 3] {
    let r5 = ((c >> 11) & 0x1F) as u8;
    let g6 = ((c >> 5) & 0x3F) as u8;
    let b5 = (c & 0x1F) as u8;
    [
        (r5 << 3) | (r5 >> 2),
        (g6 << 2) | (g6 >> 4),
        (b5 << 3) | (b5 >> 2),
    ]
}

fn decode_bc1_texel(block: &[u8], texel_idx: usize, allow_punchthrough: bool) -> [u8; 4] {
    let c0_raw = u16::from_le_bytes([block[0], block[1]]);
    let c1_raw = u16::from_le_bytes([block[2], block[3]]);
    let indices = u32::from_le_bytes([block[4], block[5], block[6], block[7]]);
    let sel = ((indices >> (texel_idx * 2)) & 0x03) as usize;

    let c0 = rgb565_to_rgb8(c0_raw);
    let c1 = rgb565_to_rgb8(c1_raw);

    let four_color = !allow_punchthrough || c0_raw > c1_raw;
    match (sel, four_color) {
        (0, _) => [c0[0], c0[1], c0[2], 255],
        (1, _) => [c1[0], c1[1], c1[2], 255],
        (2, true) => [
            ((2 * c0[0] as u16 + c1[0] as u16 + 1) / 3) as u8,
            ((2 * c0[1] as u16 + c1[1] as u16 + 1) / 3) as u8,
            ((2 * c0[2] as u16 + c1[2] as u16 + 1) / 3) as u8,
            255,
        ],
        (3, true) => [
            ((c0[0] as u16 + 2 * c1[0] as u16 + 1) / 3) as u8,
            ((c0[1] as u16 + 2 * c1[1] as u16 + 1) / 3) as u8,
            ((c0[2] as u16 + 2 * c1[2] as u16 + 1) / 3) as u8,
            255,
        ],
        (2, false) => [
            ((c0[0] as u16 + c1[0] as u16) / 2) as u8,
            ((c0[1] as u16 + c1[1] as u16) / 2) as u8,
            ((c0[2] as u16 + c1[2] as u16) / 2) as u8,
            255,
        ],
        _ => [0, 0, 0, 0],
    }
}

fn decode_bc4_unorm_texel(block: &[u8], texel_idx: usize) -> u8 {
    let e0 = block[0] as u16;
    let e1 = block[1] as u16;
    let mut bits: u64 = 0;
    for i in 0..6 {
        bits |= (block[2 + i] as u64) << (i * 8);
    }
    let idx = ((bits >> (texel_idx * 3)) & 0x07) as u16;

    if idx == 0 {
        return e0 as u8;
    }
    if idx == 1 {
        return e1 as u8;
    }
    if e0 > e1 {
        (((8 - idx) * e0 + (idx - 1) * e1 + 3) / 7) as u8
    } else if idx == 6 {
        0
    } else if idx == 7 {
        255
    } else {
        (((6 - idx) * e0 + (idx - 1) * e1 + 2) / 5) as u8
    }
}

fn decode_bc4_snorm_texel(block: &[u8], texel_idx: usize) -> f32 {
    let e0 = (block[0] as i8).max(-127) as f32 / 127.0;
    let e1 = (block[1] as i8).max(-127) as f32 / 127.0;
    let mut bits: u64 = 0;
    for i in 0..6 {
        bits |= (block[2 + i] as u64) << (i * 8);
    }
    let idx = ((bits >> (texel_idx * 3)) & 0x07) as usize;

    match idx {
        0 => e0,
        1 => e1,
        _ if e0 > e1 => {
            let t = (idx - 1) as f32 / 7.0;
            e0 * (1.0 - t) + e1 * t
        }
        6 => -1.0,
        7 => 1.0,
        _ => {
            let t = (idx - 1) as f32 / 5.0;
            e0 * (1.0 - t) + e1 * t
        }
    }
}

// ---------------------------------------------------------------------------
// Bitstream Reader for 128-bit BC6H & BC7 Blocks
// ---------------------------------------------------------------------------

struct BitReader128 {
    val: u128,
    pos: u32,
}

impl BitReader128 {
    #[inline]
    fn new(block: &[u8]) -> Self {
        let mut arr = [0u8; 16];
        arr.copy_from_slice(&block[0..16]);
        Self {
            val: u128::from_le_bytes(arr),
            pos: 0,
        }
    }

    #[inline]
    fn read(&mut self, bits: u32) -> u32 {
        if bits == 0 {
            return 0;
        }
        let mask = (1u128 << bits) - 1;
        let out = ((self.val >> self.pos) & mask) as u32;
        self.pos += bits;
        out
    }

    #[inline]
    fn bit_at(&self, idx: u32) -> u32 {
        ((self.val >> idx) & 1) as u32
    }

    #[inline]
    fn bits_at(&self, start: u32, len: u32) -> u32 {
        let mask = (1u128 << len) - 1;
        ((self.val >> start) & mask) as u32
    }
}

// ---------------------------------------------------------------------------
// Shared BC6H / BC7 Partition & Interpolation Weight Tables
// ---------------------------------------------------------------------------

const WEIGHTS_2: [u32; 4] = [0, 21, 43, 64];
const WEIGHTS_3: [u32; 8] = [0, 9, 18, 27, 37, 46, 55, 64];
const WEIGHTS_4: [u32; 16] = [0, 4, 9, 13, 17, 21, 26, 30, 34, 38, 43, 47, 51, 55, 60, 64];

/// 2-subset partition table (64 patterns, 16 texels each, packed 1 bit/texel in LSB-first u16).
/// Exact DirectX BC6H (first 32 entries) and BC7 (all 64 entries) specification table.
const PARTITION_TABLE_2: [u16; 64] = [
    0xCCCC, 0x8888, 0xEEEE, 0xECC8, 0xC880, 0xFEEC, 0xFEC8, 0xEC80, 0xC800, 0xFFEC, 0xFE80, 0xE800,
    0xFFE8, 0xFF00, 0xFFF0, 0xF000, 0xF710, 0x008E, 0x7100, 0x08CE, 0x008C, 0x7310, 0x3100, 0x8CCE,
    0x088C, 0x3110, 0x6666, 0x366C, 0x17E8, 0x0FF0, 0x718E, 0x399C, 0xAAAA, 0xF0F0, 0x5A5A, 0x33CC,
    0x3C3C, 0x55AA, 0x9696, 0xA55A, 0x73CE, 0x13C8, 0x324C, 0x3BDC, 0x6996, 0xC33C, 0x9966, 0x0660,
    0x0272, 0x04E4, 0x4E40, 0x2720, 0xC936, 0x936C, 0x39C6, 0x639C, 0x9336, 0x9CC6, 0x817E, 0xE718,
    0xCCF0, 0x0FCC, 0x7744, 0xEE22,
];

/// Second anchor index for 2-subset partitions (subset 0 anchor is always 0).
const ANCHOR_2: [usize; 64] = [
    15, 15, 15, 15, 15, 15, 15, 15, 15, 15, 15, 15, 15, 15, 15, 15, 15, 2, 8, 2, 2, 8, 8, 15, 2, 8,
    2, 2, 8, 8, 2, 2, 15, 15, 6, 8, 2, 8, 15, 15, 2, 8, 2, 2, 2, 15, 15, 6, 6, 2, 6, 8, 15, 15, 2,
    2, 15, 15, 15, 15, 15, 2, 2, 15,
];

/// 3-subset partition table (64 patterns, 16 texels each, packed 2 bits/texel in LSB-first u32).
const PARTITION_TABLE_3: [u32; 64] = [
    0xAA685050, 0x6A5A5040, 0x5A5A4200, 0x5450A0A8, 0xA5A50000, 0xA0A05050, 0x5555A0A0, 0x5A5A5050,
    0xAA550000, 0xAA555500, 0xAAAA5500, 0x90909090, 0x94949494, 0xA4A4A4A4, 0xA9A59450, 0x2A0A4250,
    0xA5945040, 0x0A425054, 0xA5A5A500, 0x55A0A0A0, 0xA8A85454, 0x6A6A4040, 0xA4A45000, 0x1A1A0500,
    0x0050A4A4, 0xAAA59090, 0x14696914, 0x69691400, 0xA08585A0, 0xAA821414, 0x50A4A450, 0x6A5A0200,
    0xA9A58000, 0x5090A0A8, 0xA8A09050, 0x24242424, 0x00AA5500, 0x24924924, 0x24499224, 0x50A50A50,
    0x500AA550, 0xAAAA4444, 0x66660000, 0xA5A0A5A0, 0x50A050A0, 0x69286928, 0x44AAAA44, 0x66666600,
    0xAA444444, 0x54A854A8, 0x95809580, 0x96969600, 0xA85454A8, 0x80959580, 0xAA141414, 0x96960000,
    0xAAAA1414, 0xA05050A0, 0xA0A5A5A0, 0x96000000, 0x40804080, 0xA9A8A9A8, 0xAAAAAA44, 0x2A4A5254,
];

const ANCHOR_3_A: [usize; 64] = [
    3, 3, 15, 15, 8, 3, 15, 15, 8, 8, 6, 6, 6, 5, 3, 3, 3, 3, 8, 15, 3, 3, 6, 10, 5, 8, 8, 6, 8, 5,
    15, 15, 8, 15, 3, 5, 6, 10, 8, 15, 15, 3, 15, 5, 15, 15, 15, 15, 3, 15, 5, 5, 5, 8, 5, 10, 5,
    10, 8, 13, 15, 12, 3, 3,
];

const ANCHOR_3_B: [usize; 64] = [
    15, 8, 8, 3, 15, 15, 3, 8, 15, 15, 15, 15, 15, 15, 15, 8, 15, 8, 15, 3, 15, 8, 15, 8, 3, 15, 6,
    10, 15, 15, 10, 8, 15, 3, 15, 10, 10, 8, 9, 10, 6, 15, 8, 15, 3, 6, 6, 8, 15, 3, 15, 15, 15,
    15, 15, 15, 15, 15, 15, 15, 3, 15, 15, 8,
];

#[inline]
fn partition_subset_2(partition: usize, texel_idx: usize) -> usize {
    ((PARTITION_TABLE_2[partition & 63] >> texel_idx) & 1) as usize
}

#[inline]
fn partition_subset_3(partition: usize, texel_idx: usize) -> usize {
    ((PARTITION_TABLE_3[partition & 63] >> (texel_idx * 2)) & 3) as usize
}

// ---------------------------------------------------------------------------
// BC7 Full 8-Mode Single-Texel Decoder
// ---------------------------------------------------------------------------

struct Bc7ModeInfo {
    ns: usize,
    pb: u32,
    rb: u32,
    isb: u32,
    cb: u32,
    ab: u32,
    epb: bool,
    spb: bool,
    ib: u32,
    ib2: u32,
}

const BC7_MODES: [Bc7ModeInfo; 8] = [
    Bc7ModeInfo {
        ns: 3,
        pb: 4,
        rb: 0,
        isb: 0,
        cb: 4,
        ab: 0,
        epb: true,
        spb: false,
        ib: 3,
        ib2: 0,
    },
    Bc7ModeInfo {
        ns: 2,
        pb: 6,
        rb: 0,
        isb: 0,
        cb: 6,
        ab: 0,
        epb: false,
        spb: true,
        ib: 3,
        ib2: 0,
    },
    Bc7ModeInfo {
        ns: 3,
        pb: 6,
        rb: 0,
        isb: 0,
        cb: 5,
        ab: 0,
        epb: false,
        spb: false,
        ib: 2,
        ib2: 0,
    },
    Bc7ModeInfo {
        ns: 2,
        pb: 6,
        rb: 0,
        isb: 0,
        cb: 7,
        ab: 0,
        epb: true,
        spb: false,
        ib: 2,
        ib2: 0,
    },
    Bc7ModeInfo {
        ns: 1,
        pb: 0,
        rb: 2,
        isb: 1,
        cb: 5,
        ab: 6,
        epb: false,
        spb: false,
        ib: 2,
        ib2: 3,
    },
    Bc7ModeInfo {
        ns: 1,
        pb: 0,
        rb: 2,
        isb: 0,
        cb: 7,
        ab: 8,
        epb: false,
        spb: false,
        ib: 2,
        ib2: 2,
    },
    Bc7ModeInfo {
        ns: 1,
        pb: 0,
        rb: 0,
        isb: 0,
        cb: 7,
        ab: 7,
        epb: true,
        spb: false,
        ib: 4,
        ib2: 0,
    },
    Bc7ModeInfo {
        ns: 2,
        pb: 6,
        rb: 0,
        isb: 0,
        cb: 5,
        ab: 5,
        epb: true,
        spb: false,
        ib: 2,
        ib2: 0,
    },
];

fn decode_bc7_texel(block: &[u8], texel_idx: usize) -> [u8; 4] {
    if block[0] == 0 {
        return [0, 0, 0, 0];
    }
    let mode_idx = block[0].trailing_zeros() as usize;
    if mode_idx >= 8 {
        return [0, 0, 0, 0];
    }
    let m = &BC7_MODES[mode_idx];
    let mut br = BitReader128::new(block);
    let _ = br.read((mode_idx + 1) as u32);

    let partition = br.read(m.pb) as usize;
    let rotation = br.read(m.rb);
    let idx_sel = br.read(m.isb);

    let num_endpoints = m.ns * 2;
    let mut ep = [[0u32; 4]; 6];

    // Read R, G, B, and optional A endpoints
    for ch in 0..3 {
        for e in ep.iter_mut().take(num_endpoints) {
            e[ch] = br.read(m.cb);
        }
    }
    if m.ab > 0 {
        for e in ep.iter_mut().take(num_endpoints) {
            e[3] = br.read(m.ab);
        }
    }

    // Apply endpoint P-bits or shared P-bits and bit-replicate to 8 bits
    let color_prec = m.cb + u32::from(m.epb || m.spb);
    let alpha_prec = if m.ab > 0 {
        m.ab + u32::from(m.epb || m.spb)
    } else {
        0
    };

    if m.epb {
        for e in ep.iter_mut().take(num_endpoints) {
            let p = br.read(1);
            e[0] = (e[0] << 1) | p;
            e[1] = (e[1] << 1) | p;
            e[2] = (e[2] << 1) | p;
            if m.ab > 0 {
                e[3] = (e[3] << 1) | p;
            }
        }
    } else if m.spb {
        for s in 0..m.ns {
            let p = br.read(1);
            for k in 0..2 {
                ep[s * 2 + k][0] = (ep[s * 2 + k][0] << 1) | p;
                ep[s * 2 + k][1] = (ep[s * 2 + k][1] << 1) | p;
                ep[s * 2 + k][2] = (ep[s * 2 + k][2] << 1) | p;
            }
        }
    }

    for e in ep.iter_mut().take(num_endpoints) {
        for c in e.iter_mut().take(3) {
            *c = expand_to_8bit(*c, color_prec);
        }
        e[3] = if m.ab > 0 {
            expand_to_8bit(e[3], alpha_prec)
        } else {
            255
        };
    }

    let subset = match m.ns {
        1 => 0,
        2 => partition_subset_2(partition, texel_idx),
        _ => partition_subset_3(partition, texel_idx),
    };

    let is_anchor = |i: usize| -> bool {
        if i == 0 {
            return true;
        }
        match m.ns {
            2 => i == ANCHOR_2[partition & 63],
            3 => i == ANCHOR_3_A[partition & 63] || i == ANCHOR_3_B[partition & 63],
            _ => false,
        }
    };

    // Read primary index stream
    let mut color_idx = 0u32;
    for i in 0..16 {
        let bits = if is_anchor(i) { m.ib - 1 } else { m.ib };
        let val = br.read(bits);
        if i == texel_idx {
            color_idx = val;
        }
    }

    // Read optional secondary index stream (modes 4 and 5)
    let mut alpha_idx = color_idx;
    if m.ib2 > 0 {
        for i in 0..16 {
            let bits = if i == 0 { m.ib2 - 1 } else { m.ib2 };
            let val = br.read(bits);
            if i == texel_idx {
                alpha_idx = val;
            }
        }
    }

    let (w_color, w_alpha) = if m.ib2 > 0 {
        let w1 = bc7_weight(color_idx, m.ib);
        let w2 = bc7_weight(alpha_idx, m.ib2);
        if idx_sel != 0 {
            (w2, w1)
        } else {
            (w1, w2)
        }
    } else {
        let w = bc7_weight(color_idx, m.ib);
        (w, w)
    };

    let e0 = ep[subset * 2];
    let e1 = ep[subset * 2 + 1];
    let mut out = [
        bc7_interp(e0[0], e1[0], w_color),
        bc7_interp(e0[1], e1[1], w_color),
        bc7_interp(e0[2], e1[2], w_color),
        bc7_interp(e0[3], e1[3], w_alpha),
    ];

    match rotation {
        1 => out.swap(0, 3),
        2 => out.swap(1, 3),
        3 => out.swap(2, 3),
        _ => {}
    }

    out
}

#[inline]
fn expand_to_8bit(val: u32, bits: u32) -> u32 {
    if bits >= 8 {
        val & 0xFF
    } else {
        let shifted = val << (8 - bits);
        shifted | (shifted >> bits)
    }
}

#[inline]
fn bc7_weight(index: u32, bits: u32) -> u32 {
    match bits {
        2 => WEIGHTS_2[(index & 3) as usize],
        3 => WEIGHTS_3[(index & 7) as usize],
        4 => WEIGHTS_4[(index & 15) as usize],
        _ => 0,
    }
}

#[inline]
fn bc7_interp(e0: u32, e1: u32, w: u32) -> u8 {
    (((64 - w) * e0 + w * e1 + 32) >> 6).min(255) as u8
}

// ---------------------------------------------------------------------------
// BC6H Full 14-Mode Single-Texel HDR Decoder (UF16 & SF16)
// ---------------------------------------------------------------------------

fn decode_bc6h_texel(block: &[u8], texel_idx: usize, signed: bool) -> [f32; 3] {
    let br = BitReader128::new(block);
    let mode2 = br.bits_at(0, 2);
    let mode5 = br.bits_at(0, 5);

    // Map raw mode bits to canonical mode index 0..=13 (matching DirectX BC6H table)
    let mode: usize = match mode2 {
        0 => 0,
        1 => 1,
        _ => match mode5 {
            0b00010 => 2,
            0b00110 => 3,
            0b01010 => 4,
            0b01110 => 5,
            0b10010 => 6,
            0b10110 => 7,
            0b11010 => 8,
            0b11110 => 9,
            0b00011 => 10,
            0b00111 => 11,
            0b01011 => 12,
            0b01111 => 13,
            _ => return [0.0, 0.0, 0.0], // Reserved BC6H mode
        },
    };

    let transformed = mode != 9 && mode != 10;
    let is_two_subset = mode < 10;

    // Endpoint bit precision & delta bit widths `(ep_bits, [dr, dg, db])`
    let (ep_bits, delta_bits): (u32, [u32; 3]) = match mode {
        0 => (10, [5, 5, 5]),
        1 => (7, [6, 6, 6]),
        2 => (11, [5, 4, 4]),
        3 => (11, [4, 5, 4]),
        4 => (11, [4, 4, 5]),
        5 => (9, [5, 5, 5]),
        6 => (8, [6, 5, 5]),
        7 => (8, [5, 6, 5]),
        8 => (8, [5, 5, 6]),
        9 => (6, [6, 6, 6]),
        10 => (10, [10, 10, 10]),
        11 => (11, [9, 9, 9]),
        12 => (12, [8, 8, 8]),
        _ => (16, [4, 4, 4]),
    };

    let mut r = [0i32; 4];
    let mut g = [0i32; 4];
    let mut b = [0i32; 4];
    let mut partition = 0usize;

    // Extract endpoint bits per DirectX BC6H exact bit-field specification
    match mode {
        0 => {
            g[2] |= (br.bit_at(2) << 4) as i32;
            b[2] |= (br.bit_at(3) << 4) as i32;
            b[3] |= (br.bit_at(4) << 4) as i32;
            r[0] = br.bits_at(5, 10) as i32;
            g[0] = br.bits_at(15, 10) as i32;
            b[0] = br.bits_at(25, 10) as i32;
            r[1] = br.bits_at(35, 5) as i32;
            g[3] |= (br.bit_at(40) << 4) as i32;
            g[2] |= br.bits_at(41, 4) as i32;
            g[1] = br.bits_at(45, 5) as i32;
            b[3] |= br.bit_at(50) as i32;
            g[3] |= br.bits_at(51, 4) as i32;
            b[1] = br.bits_at(55, 5) as i32;
            b[3] |= (br.bit_at(60) << 1) as i32;
            b[2] |= br.bits_at(61, 4) as i32;
            r[2] = br.bits_at(65, 5) as i32;
            b[3] |= (br.bit_at(70) << 2) as i32;
            r[3] = br.bits_at(71, 5) as i32;
            b[3] |= (br.bit_at(76) << 3) as i32;
            partition = br.bits_at(77, 5) as usize;
        }
        1 => {
            g[2] |= (br.bit_at(2) << 5) as i32;
            g[3] |= (br.bit_at(3) << 4) as i32;
            g[3] |= (br.bit_at(4) << 5) as i32;
            r[0] = br.bits_at(5, 7) as i32;
            b[3] |= br.bit_at(12) as i32;
            b[3] |= (br.bit_at(13) << 1) as i32;
            b[2] |= (br.bit_at(14) << 4) as i32;
            g[0] = br.bits_at(15, 7) as i32;
            b[2] |= (br.bit_at(22) << 5) as i32;
            b[3] |= (br.bit_at(23) << 2) as i32;
            g[2] |= (br.bit_at(24) << 4) as i32;
            b[0] = br.bits_at(25, 7) as i32;
            b[3] |= (br.bit_at(32) << 3) as i32;
            b[3] |= (br.bit_at(33) << 5) as i32;
            b[3] |= (br.bit_at(34) << 4) as i32;
            r[1] = br.bits_at(35, 6) as i32;
            g[2] |= br.bits_at(41, 4) as i32;
            g[1] = br.bits_at(45, 6) as i32;
            g[3] |= br.bits_at(51, 4) as i32;
            b[1] = br.bits_at(55, 6) as i32;
            b[2] |= br.bits_at(61, 4) as i32;
            r[2] = br.bits_at(65, 6) as i32;
            r[3] = br.bits_at(71, 6) as i32;
            partition = br.bits_at(77, 5) as usize;
        }
        2 => {
            r[0] = br.bits_at(5, 10) as i32 | ((br.bit_at(40) << 10) as i32);
            g[0] = br.bits_at(15, 10) as i32 | ((br.bit_at(49) << 10) as i32);
            b[0] = br.bits_at(25, 10) as i32 | ((br.bit_at(59) << 10) as i32);
            r[1] = br.bits_at(35, 5) as i32;
            g[2] = br.bits_at(41, 4) as i32;
            g[1] = br.bits_at(45, 4) as i32;
            b[3] |= br.bit_at(50) as i32;
            g[3] = br.bits_at(51, 4) as i32;
            b[1] = br.bits_at(55, 4) as i32;
            b[3] |= (br.bit_at(60) << 1) as i32;
            b[2] = br.bits_at(61, 4) as i32;
            r[2] = br.bits_at(65, 5) as i32;
            b[3] |= (br.bit_at(70) << 2) as i32;
            r[3] = br.bits_at(71, 5) as i32;
            b[3] |= (br.bit_at(76) << 3) as i32;
            partition = br.bits_at(77, 5) as usize;
        }
        3 => {
            r[0] = br.bits_at(5, 10) as i32 | ((br.bit_at(39) << 10) as i32);
            g[0] = br.bits_at(15, 10) as i32 | ((br.bit_at(50) << 10) as i32);
            b[0] = br.bits_at(25, 10) as i32 | ((br.bit_at(59) << 10) as i32);
            r[1] = br.bits_at(35, 4) as i32;
            g[3] |= (br.bit_at(40) << 4) as i32;
            g[2] = br.bits_at(41, 4) as i32 | ((br.bit_at(75) << 4) as i32);
            g[1] = br.bits_at(45, 5) as i32;
            g[3] |= br.bits_at(51, 4) as i32;
            b[1] = br.bits_at(55, 4) as i32;
            b[3] |= (br.bit_at(60) << 1) as i32;
            b[2] = br.bits_at(61, 4) as i32;
            r[2] = br.bits_at(65, 4) as i32;
            b[3] |= br.bit_at(69) as i32;
            b[3] |= (br.bit_at(70) << 2) as i32;
            r[3] = br.bits_at(71, 4) as i32;
            b[3] |= (br.bit_at(76) << 3) as i32;
            partition = br.bits_at(77, 5) as usize;
        }
        4 => {
            r[0] = br.bits_at(5, 10) as i32 | ((br.bit_at(39) << 10) as i32);
            g[0] = br.bits_at(15, 10) as i32 | ((br.bit_at(49) << 10) as i32);
            b[0] = br.bits_at(25, 10) as i32 | ((br.bit_at(60) << 10) as i32);
            r[1] = br.bits_at(35, 4) as i32;
            b[2] |= (br.bit_at(40) << 4) as i32;
            g[2] = br.bits_at(41, 4) as i32;
            g[1] = br.bits_at(45, 4) as i32;
            b[3] |= br.bit_at(50) as i32;
            g[3] = br.bits_at(51, 4) as i32;
            b[1] = br.bits_at(55, 5) as i32;
            b[2] |= br.bits_at(61, 4) as i32;
            r[2] = br.bits_at(65, 4) as i32;
            b[3] |= (br.bit_at(69) << 1) as i32;
            b[3] |= (br.bit_at(70) << 2) as i32;
            r[3] = br.bits_at(71, 4) as i32;
            b[3] |= (br.bit_at(75) << 4) as i32;
            b[3] |= (br.bit_at(76) << 3) as i32;
            partition = br.bits_at(77, 5) as usize;
        }
        5 => {
            r[0] = br.bits_at(5, 9) as i32;
            b[2] |= (br.bit_at(14) << 4) as i32;
            g[0] = br.bits_at(15, 9) as i32;
            g[2] |= (br.bit_at(24) << 4) as i32;
            b[0] = br.bits_at(25, 9) as i32;
            b[3] |= (br.bit_at(34) << 4) as i32;
            r[1] = br.bits_at(35, 5) as i32;
            g[3] |= (br.bit_at(40) << 4) as i32;
            g[2] |= br.bits_at(41, 4) as i32;
            g[1] = br.bits_at(45, 5) as i32;
            b[3] |= br.bit_at(50) as i32;
            g[3] |= br.bits_at(51, 4) as i32;
            b[1] = br.bits_at(55, 5) as i32;
            b[3] |= (br.bit_at(60) << 1) as i32;
            b[2] |= br.bits_at(61, 4) as i32;
            r[2] = br.bits_at(65, 5) as i32;
            b[3] |= (br.bit_at(70) << 2) as i32;
            r[3] = br.bits_at(71, 5) as i32;
            b[3] |= (br.bit_at(76) << 3) as i32;
            partition = br.bits_at(77, 5) as usize;
        }
        6 => {
            r[0] = br.bits_at(5, 8) as i32;
            g[3] |= (br.bit_at(13) << 4) as i32;
            b[2] |= (br.bit_at(14) << 4) as i32;
            g[0] = br.bits_at(15, 8) as i32;
            b[3] |= (br.bit_at(23) << 2) as i32;
            g[2] |= (br.bit_at(24) << 4) as i32;
            b[0] = br.bits_at(25, 8) as i32;
            b[3] |= (br.bit_at(33) << 3) as i32;
            b[3] |= (br.bit_at(34) << 4) as i32;
            r[1] = br.bits_at(35, 6) as i32;
            g[2] |= br.bits_at(41, 4) as i32;
            g[1] = br.bits_at(45, 5) as i32;
            b[3] |= br.bit_at(50) as i32;
            g[3] |= br.bits_at(51, 4) as i32;
            b[1] = br.bits_at(55, 5) as i32;
            b[3] |= (br.bit_at(60) << 1) as i32;
            b[2] |= br.bits_at(61, 4) as i32;
            r[2] = br.bits_at(65, 6) as i32;
            r[3] = br.bits_at(71, 6) as i32;
            partition = br.bits_at(77, 5) as usize;
        }
        7 => {
            r[0] = br.bits_at(5, 8) as i32;
            b[3] |= br.bit_at(13) as i32;
            b[2] |= (br.bit_at(14) << 4) as i32;
            g[0] = br.bits_at(15, 8) as i32;
            g[2] |= (br.bit_at(23) << 5) as i32;
            g[2] |= (br.bit_at(24) << 4) as i32;
            b[0] = br.bits_at(25, 8) as i32;
            g[3] |= (br.bit_at(33) << 5) as i32;
            b[3] |= (br.bit_at(34) << 4) as i32;
            r[1] = br.bits_at(35, 5) as i32;
            g[3] |= (br.bit_at(40) << 4) as i32;
            g[2] |= br.bits_at(41, 4) as i32;
            g[1] = br.bits_at(45, 6) as i32;
            g[3] |= br.bits_at(51, 4) as i32;
            b[1] = br.bits_at(55, 5) as i32;
            b[3] |= (br.bit_at(60) << 1) as i32;
            b[2] |= br.bits_at(61, 4) as i32;
            r[2] = br.bits_at(65, 5) as i32;
            b[3] |= (br.bit_at(70) << 2) as i32;
            r[3] = br.bits_at(71, 5) as i32;
            b[3] |= (br.bit_at(76) << 3) as i32;
            partition = br.bits_at(77, 5) as usize;
        }
        8 => {
            r[0] = br.bits_at(5, 8) as i32;
            b[3] |= (br.bit_at(13) << 1) as i32;
            b[2] |= (br.bit_at(14) << 4) as i32;
            g[0] = br.bits_at(15, 8) as i32;
            b[2] |= (br.bit_at(23) << 5) as i32;
            g[2] |= (br.bit_at(24) << 4) as i32;
            b[0] = br.bits_at(25, 8) as i32;
            b[3] |= (br.bit_at(33) << 5) as i32;
            b[3] |= (br.bit_at(34) << 4) as i32;
            r[1] = br.bits_at(35, 5) as i32;
            g[3] |= (br.bit_at(40) << 4) as i32;
            g[2] |= br.bits_at(41, 4) as i32;
            g[1] = br.bits_at(45, 5) as i32;
            b[3] |= br.bit_at(50) as i32;
            g[3] |= br.bits_at(51, 4) as i32;
            b[1] = br.bits_at(55, 6) as i32;
            b[2] |= br.bits_at(61, 4) as i32;
            r[2] = br.bits_at(65, 5) as i32;
            b[3] |= (br.bit_at(70) << 2) as i32;
            r[3] = br.bits_at(71, 5) as i32;
            b[3] |= (br.bit_at(76) << 3) as i32;
            partition = br.bits_at(77, 5) as usize;
        }
        9 => {
            r[0] = br.bits_at(5, 6) as i32;
            g[3] |= (br.bit_at(11) << 4) as i32;
            b[3] |= br.bit_at(12) as i32;
            b[3] |= (br.bit_at(13) << 1) as i32;
            b[2] |= (br.bit_at(14) << 4) as i32;
            g[0] = br.bits_at(15, 6) as i32;
            g[2] |= (br.bit_at(21) << 5) as i32;
            b[2] |= (br.bit_at(22) << 5) as i32;
            b[3] |= (br.bit_at(23) << 2) as i32;
            g[2] |= (br.bit_at(24) << 4) as i32;
            b[0] = br.bits_at(25, 6) as i32;
            g[3] |= (br.bit_at(31) << 5) as i32;
            b[3] |= (br.bit_at(32) << 3) as i32;
            b[3] |= (br.bit_at(33) << 5) as i32;
            b[3] |= (br.bit_at(34) << 4) as i32;
            r[1] = br.bits_at(35, 6) as i32;
            g[2] |= br.bits_at(41, 4) as i32;
            g[1] = br.bits_at(45, 6) as i32;
            g[3] |= br.bits_at(51, 4) as i32;
            b[1] = br.bits_at(55, 6) as i32;
            b[2] |= br.bits_at(61, 4) as i32;
            r[2] = br.bits_at(65, 6) as i32;
            r[3] = br.bits_at(71, 6) as i32;
            partition = br.bits_at(77, 5) as usize;
        }
        10 => {
            r[0] = br.bits_at(5, 10) as i32;
            g[0] = br.bits_at(15, 10) as i32;
            b[0] = br.bits_at(25, 10) as i32;
            r[1] = br.bits_at(35, 10) as i32;
            g[1] = br.bits_at(45, 10) as i32;
            b[1] = br.bits_at(55, 10) as i32;
        }
        11 => {
            r[0] = br.bits_at(5, 10) as i32 | ((br.bit_at(44) << 10) as i32);
            g[0] = br.bits_at(15, 10) as i32 | ((br.bit_at(54) << 10) as i32);
            b[0] = br.bits_at(25, 10) as i32 | ((br.bit_at(64) << 10) as i32);
            r[1] = br.bits_at(35, 9) as i32;
            g[1] = br.bits_at(45, 9) as i32;
            b[1] = br.bits_at(55, 9) as i32;
        }
        12 => {
            r[0] = br.bits_at(5, 10) as i32
                | ((br.bit_at(44) << 10) as i32)
                | ((br.bit_at(43) << 11) as i32);
            g[0] = br.bits_at(15, 10) as i32
                | ((br.bit_at(54) << 10) as i32)
                | ((br.bit_at(53) << 11) as i32);
            b[0] = br.bits_at(25, 10) as i32
                | ((br.bit_at(64) << 10) as i32)
                | ((br.bit_at(63) << 11) as i32);
            r[1] = br.bits_at(35, 8) as i32;
            g[1] = br.bits_at(45, 8) as i32;
            b[1] = br.bits_at(55, 8) as i32;
        }
        _ => {
            r[0] = br.bits_at(5, 10) as i32 | ((reverse_bits_6(br.bits_at(39, 6)) << 10) as i32);
            g[0] = br.bits_at(15, 10) as i32 | ((reverse_bits_6(br.bits_at(49, 6)) << 10) as i32);
            b[0] = br.bits_at(25, 10) as i32 | ((reverse_bits_6(br.bits_at(59, 6)) << 10) as i32);
            r[1] = br.bits_at(35, 4) as i32;
            g[1] = br.bits_at(45, 4) as i32;
            b[1] = br.bits_at(55, 4) as i32;
        }
    }

    let ep_count = if is_two_subset { 4 } else { 2 };
    if signed {
        r[0] = sign_extend(r[0], ep_bits);
        g[0] = sign_extend(g[0], ep_bits);
        b[0] = sign_extend(b[0], ep_bits);
    }
    if transformed {
        let mask = (1i32 << ep_bits) - 1;
        for i in 1..ep_count {
            r[i] = (r[0] + sign_extend(r[i], delta_bits[0])) & mask;
            g[i] = (g[0] + sign_extend(g[i], delta_bits[1])) & mask;
            b[i] = (b[0] + sign_extend(b[i], delta_bits[2])) & mask;
            if signed {
                r[i] = sign_extend(r[i], ep_bits);
                g[i] = sign_extend(g[i], ep_bits);
                b[i] = sign_extend(b[i], ep_bits);
            }
        }
    } else if signed {
        for i in 1..ep_count {
            r[i] = sign_extend(r[i], ep_bits);
            g[i] = sign_extend(g[i], ep_bits);
            b[i] = sign_extend(b[i], ep_bits);
        }
    }

    for i in 0..ep_count {
        r[i] = bc6h_unquantize(r[i], ep_bits, signed);
        g[i] = bc6h_unquantize(g[i], ep_bits, signed);
        b[i] = bc6h_unquantize(b[i], ep_bits, signed);
    }

    let (subset, weight) = if is_two_subset {
        let sub = partition_subset_2(partition & 31, texel_idx);
        let anchor2 = ANCHOR_2[partition & 31];
        let mut bit_pos = 82u32;
        let mut idx = 0u32;
        for i in 0..16 {
            let bits = if i == 0 || i == anchor2 { 2 } else { 3 };
            let v = br.bits_at(bit_pos, bits);
            bit_pos += bits;
            if i == texel_idx {
                idx = v;
            }
        }
        (sub, WEIGHTS_3[(idx & 7) as usize] as i32)
    } else {
        let mut bit_pos = 65u32;
        let mut idx = 0u32;
        for i in 0..16 {
            let bits = if i == 0 { 3 } else { 4 };
            let v = br.bits_at(bit_pos, bits);
            bit_pos += bits;
            if i == texel_idx {
                idx = v;
            }
        }
        (0, WEIGHTS_4[(idx & 15) as usize] as i32)
    };

    let e0 = subset * 2;
    let e1 = subset * 2 + 1;
    let interp = |a: i32, c: i32| -> f32 {
        let v = ((64 - weight) * a + weight * c + 32) >> 6;
        let half_bits = bc6h_finish_unquantize(v, signed);
        f16_to_f32(half_bits)
    };

    [
        interp(r[e0], r[e1]),
        interp(g[e0], g[e1]),
        interp(b[e0], b[e1]),
    ]
}

#[inline]
fn reverse_bits_6(v: u32) -> u32 {
    let mut out = 0u32;
    for i in 0..6 {
        if ((v >> i) & 1) != 0 {
            out |= 1 << (5 - i);
        }
    }
    out
}

#[inline]
fn sign_extend(val: i32, bits: u32) -> i32 {
    let shift = 32 - bits;
    (val << shift) >> shift
}

fn bc6h_unquantize(val: i32, prec: u32, signed: bool) -> i32 {
    if !signed {
        if prec >= 15 {
            val
        } else if val == 0 {
            0
        } else if val == (1 << prec) - 1 {
            0xFFFF
        } else {
            ((val << 16) + 0x8000) >> prec
        }
    } else {
        if prec >= 16 {
            return val;
        }
        let neg = val < 0;
        let a = val.abs();
        let unq = if a == 0 {
            0
        } else if a >= (1 << (prec - 1)) - 1 {
            0x7FFF
        } else {
            ((a << 15) + 0x4000) >> (prec - 1)
        };
        if neg {
            -unq
        } else {
            unq
        }
    }
}

fn bc6h_finish_unquantize(val: i32, signed: bool) -> u16 {
    if !signed {
        (((val.max(0) * 31) >> 6) as u16).min(0x7BFF)
    } else {
        let neg = val < 0;
        let mag = ((val.abs() * 31) >> 5).min(0x7BFF) as u16;
        if neg {
            0x8000 | mag
        } else {
            mag
        }
    }
}
