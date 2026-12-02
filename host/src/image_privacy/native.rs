//! Native worker entry: controlled extensionless paths and the in-tree
//! container walkers. It never initializes logging, storage or networking.
use std::io::{self, Write};
use std::path::Path;

use super::strip::Format;
use super::wire::{PreparationError, Status};

pub const WORKER_ARGUMENT: &str = "--internal-image-privacy-worker";

/// Executes only a private metadata job. The response contains no input paths,
/// metadata values or input-derived error descriptions.
///
/// `label` is `image/` when the author's supplied or filename-derived type
/// names a covered format, so bytes that are not one must reject.
///
/// # Errors
///
/// Returns an I/O error if test controls cannot be read, or if the response cannot
/// be serialized or flushed to stdout.
pub fn run_worker(spool: &Path, label: &str) -> io::Result<bool> {
    #[cfg(any(test, feature = "test-utils"))]
    if let Some(succeeded) = super::test_control::worker_override(spool, &mut io::stdout().lock())?
    {
        return Ok(succeeded);
    }
    let result = prepare(spool, label);
    let succeeded = result.is_ok();
    let status = Status {
        version: 1,
        result: result.map_err(Into::into),
    };
    serde_json::to_writer(io::stdout().lock(), &status)?;
    io::stdout().flush()?;
    Ok(succeeded)
}

// The output is assembled only from parts the walker chose, so reading it back
// with the same walker would prove nothing; independent proof lives in tests.
fn prepare(spool: &Path, label: &str) -> Result<Option<String>, PreparationError> {
    let input = std::fs::read(spool.join("input"))?;
    let output = spool.join("output");
    let Some(format) = Format::detect(&input) else {
        if label.starts_with("image/") {
            return Err(PreparationError::InvalidImage);
        }
        // Uncovered formats (SVG, AVIF, TIFF, …) keep their supplied type and
        // bytes; this raster policy does not parse them.
        std::fs::copy(spool.join("input"), output)?;
        return Ok(None);
    };
    let stripped = format
        .strip(&input)
        .map_err(|_| PreparationError::InvalidImage)?;
    std::fs::write(output, stripped)?;
    Ok(Some(format.mime().into()))
}

#[cfg(test)]
mod tests {
    use super::{PreparationError, prepare};

    fn spool(input: &[u8]) -> tempfile::TempDir {
        let root = tempfile::tempdir().expect("private test spool");
        std::fs::write(root.path().join("input"), input).expect("controlled input");
        root
    }

    #[test]
    fn covered_bytes_are_stripped_and_labelled_by_detection() {
        let gif = b"GIF89a\x01\0\x01\0\0\0\0\x21\xfe\x01x\0\x3b";
        let root = spool(gif);
        assert_eq!(
            prepare(root.path(), "application/octet-stream").unwrap(),
            Some("image/gif".into())
        );
        assert_eq!(
            std::fs::read(root.path().join("output")).unwrap(),
            b"GIF89a\x01\0\x01\0\0\0\0\x3b"
        );
    }

    #[test]
    fn uncovered_bytes_reject_only_under_a_covered_label() {
        let svg = b"<svg xmlns='http://www.w3.org/2000/svg'/>";
        let root = spool(svg);
        assert!(matches!(
            prepare(root.path(), "image/"),
            Err(PreparationError::InvalidImage)
        ));
        assert_eq!(
            prepare(root.path(), "application/octet-stream").unwrap(),
            None
        );
        assert_eq!(std::fs::read(root.path().join("output")).unwrap(), svg);
    }

    #[test]
    fn malformed_covered_bytes_reject_and_missing_input_is_io() {
        let root = spool(b"GIF89a\x01");
        assert!(matches!(
            prepare(root.path(), "application/octet-stream"),
            Err(PreparationError::InvalidImage)
        ));
        let empty = tempfile::tempdir().expect("private test spool");
        assert!(matches!(
            prepare(empty.path(), "image/"),
            Err(PreparationError::Io(_))
        ));
    }
}
