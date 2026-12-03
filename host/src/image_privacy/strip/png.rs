//! PNG keeps the image, colour, transparency, physical-size and APNG chunks;
//! `eXIf` shrinks to Orientation. Text, time and unknown ancillary chunks are
//! dropped. An unknown critical chunk could change decoding, so it rejects
//! rather than being dropped or copied.
use crc32fast::Hasher;

use super::exif::orientation_only;
use super::reader::{Invalid, Reader};

const SIGNATURE: &[u8] = b"\x89PNG\r\n\x1a\n";

const KEPT: [&[u8; 4]; 20] = [
    b"IHDR", b"PLTE", b"IDAT", b"IEND", b"iCCP", b"gAMA", b"sRGB", b"cICP", b"cHRM", b"mDCv",
    b"cLLi", b"tRNS", b"pHYs", b"bKGD", b"sBIT", b"sPLT", b"hIST", b"acTL", b"fcTL", b"fdAT",
];

pub(super) fn strip(input: &[u8]) -> Result<Vec<u8>, Invalid> {
    let mut reader = Reader::new(input);
    if reader.take(SIGNATURE.len())? != SIGNATURE {
        return Err(Invalid);
    }
    let mut out = SIGNATURE.to_vec();
    loop {
        let length = reader.length_be()?;
        let kind: [u8; 4] = reader.array()?;
        let data = reader.take(length)?;
        let crc = reader.u32_be()?;
        if crc != checksum(kind, data) {
            return Err(Invalid);
        }
        if &kind == b"eXIf" {
            if let Some(tiff) = orientation_only(data)? {
                chunk(&mut out, kind, &tiff)?;
            }
        } else if KEPT.contains(&&kind) {
            chunk(&mut out, kind, data)?;
        } else if kind[0].is_ascii_uppercase() {
            return Err(Invalid);
        }
        if &kind == b"IEND" {
            return Ok(out);
        }
    }
}

fn checksum(kind: [u8; 4], data: &[u8]) -> u32 {
    let mut hasher = Hasher::new();
    hasher.update(&kind);
    hasher.update(data);
    hasher.finalize()
}

fn chunk(out: &mut Vec<u8>, kind: [u8; 4], data: &[u8]) -> Result<(), Invalid> {
    out.extend_from_slice(
        &u32::try_from(data.len())
            .map_err(|_| Invalid)?
            .to_be_bytes(),
    );
    out.extend_from_slice(&kind);
    out.extend_from_slice(data);
    out.extend_from_slice(&checksum(kind, data).to_be_bytes());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::super::exif::{EMPTY_TIFF, orientation_only, tests::tiff};
    use super::{Invalid, SIGNATURE, chunk, strip};

    fn png(chunks: &[(&[u8; 4], &[u8])]) -> Vec<u8> {
        let mut out = SIGNATURE.to_vec();
        for (kind, data) in chunks {
            chunk(&mut out, **kind, data).unwrap();
        }
        out
    }

    #[test]
    fn keeps_rendering_chunks_and_drops_text_time_and_unknown() {
        let exif = tiff(true, 6);
        let input = png(&[
            (b"IHDR", &[0, 0, 0, 1, 0, 0, 0, 1, 8, 6, 0, 0, 0]),
            (b"gAMA", &[0, 0, 0xB1, 0x8F]),
            (b"sRGB", &[0]),
            (b"tEXt", b"Author\0secret"),
            (b"iTXt", b"XML:com.adobe.xmp\0\0\0\0\0<x/>"),
            (b"tIME", &[7, 0xEA, 1, 1, 0, 0, 0]),
            (b"eXIf", &exif),
            (b"prVt", b"private"),
            (b"acTL", &[0, 0, 0, 1, 0, 0, 0, 0]),
            (b"IDAT", b"pixels"),
            (b"fdAT", b"frame"),
            (b"IEND", b""),
        ]);
        let trailing = [input.as_slice(), b"after end"].concat();
        let out = strip(&trailing).unwrap();
        let rebuilt = orientation_only(&exif).unwrap().unwrap();
        assert_eq!(
            out,
            png(&[
                (b"IHDR", &[0, 0, 0, 1, 0, 0, 0, 1, 8, 6, 0, 0, 0]),
                (b"gAMA", &[0, 0, 0xB1, 0x8F]),
                (b"sRGB", &[0]),
                (b"eXIf", &rebuilt),
                (b"acTL", &[0, 0, 0, 1, 0, 0, 0, 0]),
                (b"IDAT", b"pixels"),
                (b"fdAT", b"frame"),
                (b"IEND", b""),
            ])
        );
        assert_eq!(strip(&out), Ok(out));
    }

    #[test]
    fn orientation_free_exif_is_dropped() {
        let input = png(&[(b"eXIf", &EMPTY_TIFF), (b"IEND", b"")]);
        assert_eq!(strip(&input), Ok(png(&[(b"IEND", b"")])));
    }

    #[test]
    fn malformed_png_rejects() {
        let mut bad_crc = png(&[(b"IEND", b"")]);
        *bad_crc.last_mut().unwrap() ^= 1;
        let cases = [
            b"\x89PNG\r\n\x1a\x0b".to_vec(),
            png(&[(b"IHDR", b"x")]),
            bad_crc,
            png(&[(b"ABCD", b""), (b"IEND", b"")]),
            png(&[(b"eXIf", b"XX\0*"), (b"IEND", b"")]),
            [SIGNATURE, &[0, 0, 0, 9], b"IDAT", b"short"].concat(),
        ];
        for input in cases {
            assert_eq!(strip(&input), Err(Invalid), "{input:x?}");
        }
    }
}
