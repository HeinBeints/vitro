//! Non-blocking background thumbnail generator for Vitro's toggleable bottom Filmstrip.
//!
//! Strictly Phase 1 / on-demand (zero Phase 0 startup cost). Decodes requested image paths
//! via `HybridDecoder` and box-downsamples them into crisp 96×64 RGBA8 thumbnails.

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;
use std::thread;

use crossbeam_channel::{unbounded, Sender};
use vitro_core::{AppEvent, DecodedImage, FilmstripThumb, PixelFormat};
use vitro_decode::{HybridDecoder, ImageDecoder};
use vitro_win32::WindowWaker;

const THUMB_W: u32 = 96;
const THUMB_H: u32 = 64;

pub struct ThumbWorker {
    tx: Sender<Vec<PathBuf>>,
    requested: HashSet<PathBuf>,
}

impl ThumbWorker {
    pub fn spawn(event_tx: Sender<AppEvent>, waker: WindowWaker) -> Self {
        let (tx, rx) = unbounded::<Vec<PathBuf>>();
        let _ = thread::Builder::new()
            .name("vitro-thumbs".into())
            .spawn(move || {
                let decoder = HybridDecoder::new();
                let mut done: HashSet<PathBuf> = HashSet::new();
                while let Ok(mut batch) = rx.recv() {
                    // Coalesce queued batches so fast scrolling prioritizes the latest visible window.
                    while let Ok(newer) = rx.try_recv() {
                        batch = newer;
                    }
                    for path in batch {
                        if !done.insert(path.clone()) {
                            continue;
                        }
                        if let Ok(img) = decoder.decode_file(&path, false) {
                            if let Some(thumb) = make_thumbnail(&img) {
                                let _ = event_tx.send(AppEvent::ThumbnailReady {
                                    path,
                                    thumb: Arc::new(thumb),
                                });
                                waker.wake();
                            }
                        }
                    }
                }
            });

        Self {
            tx,
            requested: HashSet::new(),
        }
    }

    /// Queues any paths not yet requested for background thumbnail generation.
    pub fn request(&mut self, paths: Vec<PathBuf>) {
        let fresh: Vec<PathBuf> = paths
            .into_iter()
            .filter(|p| self.requested.insert(p.clone()))
            .collect();
        if !fresh.is_empty() {
            let _ = self.tx.send(fresh);
        }
    }
}

/// Center-crops & downsamples a decoded image into a crisp `96×64` premultiplied-safe RGBA8 thumbnail.
pub fn make_thumbnail(img: &DecodedImage) -> Option<FilmstripThumb> {
    let mip0 = img.mips.first()?;
    let sw = img.width.max(1);
    let sh = img.height.max(1);
    let row_pitch = mip0.row_pitch as usize;

    // Support RGBA8 / BGRA8 directly; for other formats (e.g. HDR/BCn) sample via sample_pixel_rgba8.
    let is_rgba8 = matches!(
        img.format,
        PixelFormat::Rgba8UnormSrgb | PixelFormat::Rgba8Unorm
    );
    let is_bgra8 = matches!(img.format, PixelFormat::Bgra8UnormSrgb);

    // Aspect-fill (cover) crop rect in source pixels
    let src_aspect = sw as f32 / sh as f32;
    let dst_aspect = THUMB_W as f32 / THUMB_H as f32;
    let (crop_x, crop_y, crop_w, crop_h) = if src_aspect > dst_aspect {
        let cw = (sh as f32 * dst_aspect).clamp(1.0, sw as f32);
        ((sw as f32 - cw) * 0.5, 0.0, cw, sh as f32)
    } else {
        let ch = (sw as f32 / dst_aspect).clamp(1.0, sh as f32);
        (0.0, (sh as f32 - ch) * 0.5, sw as f32, ch)
    };

    let mut out = vec![0u8; (THUMB_W * THUMB_H * 4) as usize];
    for dy in 0..THUMB_H {
        let sy_f = crop_y + ((dy as f32 + 0.5) / THUMB_H as f32) * crop_h;
        let sy = (sy_f as u32).min(sh - 1);
        for dx in 0..THUMB_W {
            let sx_f = crop_x + ((dx as f32 + 0.5) / THUMB_W as f32) * crop_w;
            let sx = (sx_f as u32).min(sw - 1);
            let dst_off = ((dy * THUMB_W + dx) * 4) as usize;

            if is_rgba8 {
                let off = (sy as usize) * row_pitch + (sx as usize) * 4;
                if off + 4 <= mip0.data.len() {
                    out[dst_off..dst_off + 4].copy_from_slice(&mip0.data[off..off + 4]);
                }
            } else if is_bgra8 {
                let off = (sy as usize) * row_pitch + (sx as usize) * 4;
                if off + 4 <= mip0.data.len() {
                    out[dst_off] = mip0.data[off + 2];
                    out[dst_off + 1] = mip0.data[off + 1];
                    out[dst_off + 2] = mip0.data[off];
                    out[dst_off + 3] = mip0.data[off + 3];
                }
            } else if let Some(px) = img.sample_pixel(sx, sy) {
                out[dst_off..dst_off + 4].copy_from_slice(&px.rgba_u8);
            } else {
                out[dst_off..dst_off + 4].copy_from_slice(&[42, 44, 49, 255]);
            }
        }
    }

    Some(FilmstripThumb {
        width: THUMB_W,
        height: THUMB_H,
        rgba8: out,
    })
}
