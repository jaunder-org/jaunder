//! Metadata removal by per-format container walkers (#2247, ADR-0223). Each
//! walker copies only the parts it recognises as image data or rendering
//! controls and rejects any structure it cannot account for; it never decodes
//! pixels or falls back to the original bytes.
mod exif;
mod format;
mod gif;
mod heif;
mod jpeg;
mod png;
mod policy;
mod reader;
mod webp;

pub(super) use format::Format;
pub use policy::{Claim, Stripped, strip};
pub use reader::Invalid;
