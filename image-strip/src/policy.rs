//! The upload policy over the walkers: the bytes decide the format, and the
//! author's claim decides only whether unrecognised bytes reject.
use super::format::Format;
use super::reader::Invalid;

/// HEIC is a covered label for the HEIF walker, never a detected output type.
const HEIC: &str = "image/heic";

/// Whether the author's supplied or filename-derived types claim a covered
/// format, so bytes that are not one must reject rather than pass through.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Claim {
    Covered,
    Uncovered,
}

impl Claim {
    /// Ignores case and MIME parameters.
    #[must_use]
    pub fn from_types<'a>(types: impl IntoIterator<Item = &'a str>) -> Self {
        if types.into_iter().any(is_covered_type) {
            Self::Covered
        } else {
            Self::Uncovered
        }
    }

    /// The worker's command-line token for this claim.
    #[must_use]
    pub const fn arg(self) -> &'static str {
        match self {
            Self::Covered => "covered",
            Self::Uncovered => "uncovered",
        }
    }

    /// Parses exactly the tokens [`Claim::arg`] produces.
    #[must_use]
    pub fn from_arg(arg: &str) -> Option<Self> {
        [Self::Covered, Self::Uncovered]
            .into_iter()
            .find(|claim| claim.arg() == arg)
    }
}

/// Covered input with only its kept parts, labelled by the detected format.
#[derive(Debug, PartialEq, Eq)]
pub struct Stripped {
    pub bytes: Vec<u8>,
    pub mime: &'static str,
}

/// Strips covered input. `Ok(None)` means uncovered input that passes through
/// unparsed under its supplied type.
///
/// # Errors
///
/// Returns `Invalid` for a covered format the walker cannot fully account
/// for, or for unrecognised bytes under a covered claim.
pub fn strip(input: &[u8], claim: Claim) -> Result<Option<Stripped>, Invalid> {
    match Format::detect(input) {
        Some(format) => Ok(Some(Stripped {
            bytes: format.strip(input)?,
            mime: format.mime(),
        })),
        None if claim == Claim::Covered => Err(Invalid),
        None => Ok(None),
    }
}

/// Whether `mime` is a label [`strip`] gives its output.
#[must_use]
pub fn is_stripped_mime(mime: &str) -> bool {
    Format::ALL.iter().any(|format| format.mime() == mime)
}

fn is_covered_type(mime: &str) -> bool {
    let essence = mime.split(';').next().unwrap_or_default().trim();
    essence.eq_ignore_ascii_case(HEIC)
        || Format::ALL
            .iter()
            .any(|format| essence.eq_ignore_ascii_case(format.mime()))
}

#[cfg(test)]
mod tests {
    use super::{Claim, Invalid, Stripped, is_stripped_mime, strip};

    #[test]
    fn covered_claims_ignore_case_and_parameters() {
        for covered in [
            "image/jpeg",
            "IMAGE/JPEG",
            "image/heic; q=1",
            " image/webp ",
            "image/heif",
        ] {
            assert_eq!(
                Claim::from_types(["", covered]),
                Claim::Covered,
                "{covered}"
            );
        }
        assert_eq!(
            Claim::from_types([
                "image/svg+xml",
                "image/avif",
                "application/octet-stream",
                ""
            ]),
            Claim::Uncovered
        );
    }

    #[test]
    fn worker_tokens_round_trip_and_nothing_else_parses() {
        for claim in [Claim::Covered, Claim::Uncovered] {
            assert_eq!(Claim::from_arg(claim.arg()), Some(claim));
        }
        for other in ["image/", "image/jpeg", "Covered", ""] {
            assert_eq!(Claim::from_arg(other), None, "{other}");
        }
    }

    #[test]
    fn bytes_decide_the_format_and_a_covered_claim_rejects_the_rest() {
        let gif = b"GIF89a\x01\0\x01\0\0\0\0\x21\xfe\x01x\0\x3b";
        let stripped = Some(Stripped {
            bytes: b"GIF89a\x01\0\x01\0\0\0\0\x3b".to_vec(),
            mime: "image/gif",
        });
        assert_eq!(strip(gif, Claim::Uncovered), Ok(stripped));
        let svg = b"<svg xmlns='http://www.w3.org/2000/svg'/>";
        assert_eq!(strip(svg, Claim::Uncovered), Ok(None));
        assert_eq!(strip(svg, Claim::Covered), Err(Invalid));
        assert_eq!(strip(b"GIF89a\x01", Claim::Uncovered), Err(Invalid));
    }

    #[test]
    fn only_output_labels_are_stripped_mimes() {
        for mime in [
            "image/jpeg",
            "image/png",
            "image/gif",
            "image/webp",
            "image/heif",
        ] {
            assert!(is_stripped_mime(mime), "{mime}");
        }
        for other in ["image/heic", "IMAGE/JPEG", "image/svg+xml", ""] {
            assert!(!is_stripped_mime(other), "{other}");
        }
    }
}
