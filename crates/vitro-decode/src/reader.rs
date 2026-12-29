//! Fast zero-copy memory-mapped file reader with transparent fallback to buffered reads.

use std::fs::File;
use std::ops::Deref;
use std::path::Path;

use memmap2::{Mmap, MmapOptions};

use crate::DecodeError;

/// Threshold above which we prefer `CreateFileMappingW` / `mmap` over `std::fs::read`.
/// Tiny files (< 16 KiB) avoid kernel mapping setup overhead and read in a single syscall.
const MMAP_THRESHOLD_BYTES: u64 = 16 * 1024;

/// Backing byte storage for an image file read from disk.
pub enum FileBuffer {
    Mapped(Mmap),
    Owned(Vec<u8>),
}

impl FileBuffer {
    /// Opens `path` using memory mapping for files `>= 16 KiB` and direct read for tiny
    /// files or filesystems where memory mapping is unavailable.
    pub fn open(path: &Path) -> Result<(Self, u64), DecodeError> {
        let _span = vitro_trace::span("decode", "file_open_mmap");
        let file = File::open(path)?;
        let metadata = file.metadata()?;
        let len = metadata.len();

        if len == 0 {
            return Err(DecodeError::CorruptData(
                "image file is empty (0 bytes)".into(),
            ));
        }

        if len >= MMAP_THRESHOLD_BYTES {
            // SAFETY: Mapping is read-only; if the OS refuses to map (e.g., special device
            // or non-seekable handle), we transparently fall back to `std::fs::read`.
            if let Ok(mmap) = unsafe { MmapOptions::new().map(&file) } {
                return Ok((Self::Mapped(mmap), len));
            }
        }

        let bytes = std::fs::read(path)?;
        let actual_len = bytes.len() as u64;
        if actual_len == 0 {
            return Err(DecodeError::CorruptData(
                "image file is empty (0 bytes)".into(),
            ));
        }
        Ok((Self::Owned(bytes), actual_len))
    }
}

impl Deref for FileBuffer {
    type Target = [u8];

    #[inline]
    fn deref(&self) -> &Self::Target {
        match self {
            Self::Mapped(m) => m.as_ref(),
            Self::Owned(v) => v.as_slice(),
        }
    }
}
