//! The covered raster formats, recognised by their bytes alone. An author's
//! filename or supplied type only decides whether unrecognised bytes reject.
use super::reader::Invalid;
use super::{gif, heif, jpeg, png, webp};

const COVERED_TYPES: [&str; 6] = [
    "image/jpeg",
    "image/png",
    "image/gif",
    "image/webp",
    "image/heic",
    "image/heif",
];

/// HEIF still-image major brands. AVIF lists `mif1` only as a compatible
/// brand, so it stays outside this policy.
const HEIF_BRANDS: [&[u8; 4]; 6] = [b"heic", b"heix", b"mif1", b"msf1", b"heim", b"heis"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Jpeg,
    Png,
    Gif,
    WebP,
    Heif,
}

impl Format {
    #[must_use]
    pub fn detect(bytes: &[u8]) -> Option<Self> {
        let at = |range: std::ops::Range<usize>| bytes.get(range).unwrap_or_default();
        if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
            Some(Self::Jpeg)
        } else if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
            Some(Self::Png)
        } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
            Some(Self::Gif)
        } else if at(0..4) == b"RIFF" && at(8..12) == b"WEBP" {
            Some(Self::WebP)
        } else if at(4..8) == b"ftyp" && HEIF_BRANDS.iter().any(|brand| at(8..12) == *brand) {
            Some(Self::Heif)
        } else {
            None
        }
    }

    #[must_use]
    pub const fn mime(self) -> &'static str {
        match self {
            Self::Jpeg => "image/jpeg",
            Self::Png => "image/png",
            Self::Gif => "image/gif",
            Self::WebP => "image/webp",
            Self::Heif => "image/heif",
        }
    }

    /// Returns the input with only kept parts, or `Invalid` when its
    /// container is malformed. Never returns the input unexamined.
    ///
    /// # Errors
    ///
    /// Returns `Invalid` for any structure the walker cannot fully account for.
    pub fn strip(self, bytes: &[u8]) -> Result<Vec<u8>, Invalid> {
        match self {
            Self::Jpeg => jpeg::strip(bytes),
            Self::Png => png::strip(bytes),
            Self::Gif => gif::strip(bytes),
            Self::WebP => webp::strip(bytes),
            Self::Heif => heif::strip(bytes),
        }
    }
}

/// Whether a supplied or filename-derived type claims a covered format, so
/// bytes that are not one must reject rather than pass through.
#[must_use]
pub fn is_covered_type(mime: &str) -> bool {
    let essence = mime.split(';').next().unwrap_or_default().trim();
    COVERED_TYPES
        .iter()
        .any(|covered| essence.eq_ignore_ascii_case(covered))
}

#[cfg(test)]
mod tests {
    use super::{Format, is_covered_type};

    #[test]
    fn detects_covered_formats_by_magic_only() {
        let cases: [(&[u8], Option<Format>); 9] = [
            (b"\xFF\xD8\xFF\xE0", Some(Format::Jpeg)),
            (b"\x89PNG\r\n\x1a\n", Some(Format::Png)),
            (b"GIF87a", Some(Format::Gif)),
            (b"GIF89a", Some(Format::Gif)),
            (b"RIFF\0\0\0\0WEBPVP8 ", Some(Format::WebP)),
            (b"\0\0\0\x18ftypmif1\0\0\0\0", Some(Format::Heif)),
            (b"\0\0\0\x18ftypavif\0\0\0\0mif1", None),
            (b"<svg xmlns='http://www.w3.org/2000/svg'/>", None),
            (b"RIFF", None),
        ];
        for (bytes, expected) in cases {
            assert_eq!(Format::detect(bytes), expected, "{bytes:?}");
        }
    }

    #[test]
    fn every_format_names_its_mime_and_rejects_foreign_bytes() {
        for (format, mime) in [
            (Format::Jpeg, "image/jpeg"),
            (Format::Png, "image/png"),
            (Format::Gif, "image/gif"),
            (Format::WebP, "image/webp"),
            (Format::Heif, "image/heif"),
        ] {
            assert_eq!(format.mime(), mime);
            assert!(format.strip(b"\x01not this format").is_err());
        }
    }

    #[test]
    fn covered_labels_ignore_case_and_parameters() {
        for covered in [
            "image/jpeg",
            "IMAGE/JPEG",
            "image/heic; q=1",
            " image/webp ",
        ] {
            assert!(is_covered_type(covered), "{covered}");
        }
        for other in [
            "image/svg+xml",
            "image/avif",
            "application/octet-stream",
            "",
        ] {
            assert!(!is_covered_type(other), "{other}");
        }
    }
}
