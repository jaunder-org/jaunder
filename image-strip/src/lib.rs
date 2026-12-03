//! Metadata removal by per-format container walkers (#2247, ADR-0223). Each
//! walker copies only the parts it recognises as image data or rendering
//! controls and rejects any structure it cannot account for; it never decodes
//! pixels or falls back to the original bytes. The crate does no I/O: `host`
//! runs it inside the upload-preparation worker.
mod exif;
mod format;
mod gif;
mod heif;
mod jpeg;
mod mpf;
mod png;
mod policy;
mod reader;
mod tiff;
mod webp;
mod xmp;

pub use policy::{Claim, Stripped, is_stripped_mime, strip};
pub use reader::Invalid;
