//! Native worker entry: controlled extensionless paths and the in-tree
//! container walkers. It never initializes logging, storage or networking.
use std::fs;
use std::io::{self, Write};
use std::path::Path;

use image_strip::{Claim, Stripped, strip};

#[cfg(any(test, feature = "test-utils"))]
use super::test_control::worker_override;
use super::wire::{PreparationError, Status};

pub const WORKER_ARGUMENT: &str = "--internal-image-privacy-worker";

/// Executes only a private metadata job. The response contains no input paths,
/// metadata values or input-derived error descriptions.
///
/// # Errors
///
/// Returns an I/O error if test controls cannot be read, or if the response cannot
/// be serialized or flushed to stdout.
pub fn run_worker(spool: &Path, claim: Claim) -> io::Result<bool> {
    #[cfg(any(test, feature = "test-utils"))]
    if let Some(succeeded) = worker_override(spool, &mut io::stdout().lock())? {
        return Ok(succeeded);
    }
    let result = prepare(spool, claim);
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
fn prepare(spool: &Path, claim: Claim) -> Result<Option<String>, PreparationError> {
    let input = fs::read(spool.join("input"))?;
    let output = spool.join("output");
    let Some(Stripped { bytes, mime }) =
        strip(&input, claim).map_err(|_| PreparationError::InvalidImage)?
    else {
        // Uncovered formats (SVG, AVIF, TIFF, …) keep their supplied type and
        // bytes; this raster policy does not parse them.
        fs::write(output, input)?;
        return Ok(None);
    };
    fs::write(output, bytes)?;
    Ok(Some(mime.into()))
}

#[cfg(test)]
mod tests {
    use std::fs;

    use tempfile::{TempDir, tempdir};

    use super::{Claim, PreparationError, prepare};

    fn spool(input: &[u8]) -> TempDir {
        let root = tempdir().expect("private test spool");
        fs::write(root.path().join("input"), input).expect("controlled input");
        root
    }

    fn output(root: &TempDir) -> Vec<u8> {
        fs::read(root.path().join("output")).unwrap()
    }

    #[test]
    fn writes_stripped_or_uncovered_output_and_maps_failures() {
        let root = spool(b"GIF89a\x01\0\x01\0\0\0\0\x21\xfe\x01x\0\x3b");
        assert_eq!(
            prepare(root.path(), Claim::Uncovered).unwrap(),
            Some("image/gif".into())
        );
        assert_eq!(output(&root), b"GIF89a\x01\0\x01\0\0\0\0\x3b");
        let svg = b"<svg xmlns='http://www.w3.org/2000/svg'/>";
        let root = spool(svg);
        assert_eq!(prepare(root.path(), Claim::Uncovered).unwrap(), None);
        assert_eq!(output(&root), svg);
        assert!(matches!(
            prepare(root.path(), Claim::Covered),
            Err(PreparationError::InvalidImage)
        ));
        let empty = tempdir().expect("private test spool");
        assert!(matches!(
            prepare(empty.path(), Claim::Covered),
            Err(PreparationError::Io(_))
        ));
    }
}
