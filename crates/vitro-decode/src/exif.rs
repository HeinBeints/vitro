//! Lazy EXIF metadata parser (`kamadak-exif`) invoked ONLY on demand when the
//! Phase 2 Option 2 Inspector opens — guaranteeing **0 ms** EXIF cost during Phase 0 decode.

use std::fs::File;
use std::io::{BufReader, Cursor};
use std::path::Path;

use exif::{In, Reader, Tag, Value};
use vitro_core::ExifSummary;

use crate::DecodeError;

/// Lazily parses EXIF metadata directly from a file on disk without decoding image pixels.
pub fn load_exif_from_path(path: &Path) -> Result<Option<ExifSummary>, DecodeError> {
    let _span = vitro_trace::span("decode", "lazy_exif_path");
    let file = File::open(path)?;
    let mut reader = BufReader::new(file);
    match Reader::new().read_from_container(&mut reader) {
        Ok(exif) => Ok(Some(extract_summary(&exif))),
        Err(exif::Error::NotFound(_)) | Err(exif::Error::InvalidFormat(_)) => Ok(None),
        Err(e) => Err(DecodeError::CorruptData(format!("EXIF parse error: {e}"))),
    }
}

/// Lazily parses EXIF metadata from an in-memory container slice (JPEG, TIFF, PNG, WebP, HEIF/AVIF).
pub fn load_exif_from_bytes(bytes: &[u8]) -> Result<Option<ExifSummary>, DecodeError> {
    let _span = vitro_trace::span("decode", "lazy_exif_bytes");
    let mut cursor = Cursor::new(bytes);
    match Reader::new().read_from_container(&mut cursor) {
        Ok(exif) => Ok(Some(extract_summary(&exif))),
        Err(exif::Error::NotFound(_)) | Err(exif::Error::InvalidFormat(_)) => Ok(None),
        Err(e) => Err(DecodeError::CorruptData(format!("EXIF parse error: {e}"))),
    }
}

fn extract_summary(exif: &exif::Exif) -> ExifSummary {
    let camera_make = read_string(exif, Tag::Make);
    let camera_model = read_string(exif, Tag::Model);
    let lens_model = read_string(exif, Tag::LensModel);
    let focal_length_mm = read_rational_f32(exif, Tag::FocalLength);
    let aperture_f = read_rational_f32(exif, Tag::FNumber);
    let exposure_time = read_exposure_time(exif);
    let iso =
        read_u32(exif, Tag::PhotographicSensitivity).or_else(|| read_u32(exif, Tag::ISOSpeed));
    let date_taken =
        read_string(exif, Tag::DateTimeOriginal).or_else(|| read_string(exif, Tag::DateTime));
    let orientation = read_u32(exif, Tag::Orientation)
        .and_then(|v| u16::try_from(v).ok())
        .filter(|&v| (1..=8).contains(&v))
        .unwrap_or(1);
    let software = read_string(exif, Tag::Software);
    let color_space_tag =
        exif.get_field(Tag::ColorSpace, In::PRIMARY)
            .map(|f| match f.value.get_uint(0) {
                Some(1) => "sRGB".to_string(),
                Some(2) => "Adobe RGB".to_string(),
                Some(0xFFFF) => "Uncalibrated".to_string(),
                _ => f.display_value().to_string(),
            });

    let mut extra = Vec::new();
    let extra_tags = [
        (Tag::FocalLengthIn35mmFilm, "35mm Equiv"),
        (Tag::ExposureBiasValue, "Exposure Bias"),
        (Tag::WhiteBalance, "White Balance"),
        (Tag::MeteringMode, "Metering"),
        (Tag::Flash, "Flash"),
        (Tag::Artist, "Artist"),
        (Tag::Copyright, "Copyright"),
    ];
    for (tag, label) in extra_tags {
        if let Some(field) = exif.get_field(tag, In::PRIMARY) {
            let text = field.display_value().with_unit(exif).to_string();
            let cleaned = clean_exif_text(&text);
            if !cleaned.is_empty() {
                extra.push((label.to_string(), cleaned));
            }
        }
    }

    ExifSummary {
        camera_make,
        camera_model,
        lens_model,
        focal_length_mm,
        aperture_f,
        exposure_time,
        iso,
        date_taken,
        orientation,
        software,
        color_space_tag,
        extra,
    }
}

fn read_string(exif: &exif::Exif, tag: Tag) -> Option<String> {
    let field = exif.get_field(tag, In::PRIMARY)?;
    let text = match &field.value {
        Value::Ascii(items) => items
            .first()
            .map(|b| String::from_utf8_lossy(b).into_owned())
            .unwrap_or_default(),
        _ => field.display_value().to_string(),
    };
    let cleaned = clean_exif_text(&text);
    if cleaned.is_empty() {
        None
    } else {
        Some(cleaned)
    }
}

fn read_rational_f32(exif: &exif::Exif, tag: Tag) -> Option<f32> {
    let field = exif.get_field(tag, In::PRIMARY)?;
    match &field.value {
        Value::Rational(v) => v
            .first()
            .filter(|r| r.denom != 0)
            .map(|r| r.num as f32 / r.denom as f32),
        Value::SRational(v) => v
            .first()
            .filter(|r| r.denom != 0)
            .map(|r| r.num as f32 / r.denom as f32),
        _ => None,
    }
}

fn read_u32(exif: &exif::Exif, tag: Tag) -> Option<u32> {
    exif.get_field(tag, In::PRIMARY)?.value.get_uint(0)
}

fn read_exposure_time(exif: &exif::Exif) -> Option<String> {
    let field = exif.get_field(Tag::ExposureTime, In::PRIMARY)?;
    if let Value::Rational(v) = &field.value {
        if let Some(r) = v.first() {
            if r.denom != 0 && r.num != 0 {
                if r.num < r.denom {
                    let inv = (r.denom as f64 / r.num as f64).round() as u64;
                    return Some(format!("1/{inv} s"));
                } else {
                    let secs = r.num as f64 / r.denom as f64;
                    return Some(format!("{secs:.2} s"));
                }
            }
        }
    }
    let fallback = clean_exif_text(&field.display_value().with_unit(exif).to_string());
    if fallback.is_empty() {
        None
    } else {
        Some(fallback)
    }
}

fn clean_exif_text(raw: &str) -> String {
    raw.trim()
        .trim_matches('"')
        .trim_matches('\0')
        .trim()
        .to_string()
}
