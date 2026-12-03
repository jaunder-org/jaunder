//! JPEG keeps its decoding segments, ICC profile, Adobe colour transform and a
//! thumbnail-free JFIF header; EXIF shrinks to Orientation. Every other `APPn`
//! and COM is dropped, wherever it appears (progressive files may interleave
//! segments between scans), and output ends at the first EOI, so MPF previews,
//! gain maps and vendor trailers never survive.
use super::exif::orientation_only;
use super::reader::{Invalid, Reader};

const EXIF: &[u8] = b"Exif\0\0";

pub(super) fn strip(input: &[u8]) -> Result<Vec<u8>, Invalid> {
    let mut reader = Reader::new(input);
    if reader.array()? != [0xFF, 0xD8] {
        return Err(Invalid);
    }
    let mut out = vec![0xFF, 0xD8];
    loop {
        if reader.u8()? != 0xFF {
            return Err(Invalid);
        }
        let mut marker = reader.u8()?;
        while marker == 0xFF {
            marker = reader.u8()?;
        }
        match marker {
            0xD9 => {
                out.extend_from_slice(&[0xFF, 0xD9]);
                return Ok(out);
            }
            // Frames, tables and scans; application data; comments.
            0xC0..=0xCF | 0xDA..=0xDF | 0xE0..=0xEF | 0xFE => {}
            _ => return Err(Invalid),
        }
        let length = usize::from(reader.u16_be()?);
        let payload = reader.take(length.checked_sub(2).ok_or(Invalid)?)?;
        if let Some(kept) = keep(marker, payload)? {
            let length = u16::try_from(kept.len() + 2).map_err(|_| Invalid)?;
            out.extend_from_slice(&[0xFF, marker]);
            out.extend_from_slice(&length.to_be_bytes());
            out.extend_from_slice(&kept);
        }
        if marker == 0xDA {
            out.extend_from_slice(reader.take(entropy_length(reader.rest())?)?);
        }
    }
}

fn keep(marker: u8, payload: &[u8]) -> Result<Option<Vec<u8>>, Invalid> {
    Ok(match marker {
        0xE0 => jfif(payload),
        0xE1 => match payload.strip_prefix(EXIF) {
            Some(tiff) => orientation_only(tiff)?.map(|tiff| [EXIF, &tiff].concat()),
            None => None,
        },
        0xE2 if payload.starts_with(b"ICC_PROFILE\0") => Some(payload.to_vec()),
        0xEE if payload.starts_with(b"Adobe") => Some(payload.to_vec()),
        0xE0..=0xEF | 0xFE => None,
        _ => Some(payload.to_vec()),
    })
}

/// Keeps the JFIF density header but declares and drops any thumbnail.
fn jfif(payload: &[u8]) -> Option<Vec<u8>> {
    let header = payload
        .get(..12)
        .filter(|_| payload.starts_with(b"JFIF\0"))?;
    payload.get(13)?;
    Some([header, &[0, 0]].concat())
}

/// Entropy-coded data runs until a marker other than a stuffed zero or `RSTn`.
fn entropy_length(scan: &[u8]) -> Result<usize, Invalid> {
    let mut end = 0;
    loop {
        let at = end + scan[end..].iter().position(|&b| b == 0xFF).ok_or(Invalid)?;
        match scan.get(at + 1).ok_or(Invalid)? {
            0x00 | 0xD0..=0xD7 => end = at + 2,
            _ => return Ok(at),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::exif::tests::tiff;
    use super::{Invalid, strip};

    fn segment(marker: u8, payload: &[u8]) -> Vec<u8> {
        let length = u16::try_from(payload.len() + 2).unwrap().to_be_bytes();
        [&[0xFF, marker][..], &length, payload].concat()
    }

    fn jpeg(segments: &[Vec<u8>], tail: &[u8]) -> Vec<u8> {
        [&[0xFF, 0xD8][..], &segments.concat(), tail].concat()
    }

    const SCAN: &[u8] = &[0x12, 0xFF, 0x00, 0x34, 0xFF, 0xD0, 0x56];

    fn sos() -> Vec<u8> {
        [segment(0xDA, &[1, 1, 0, 0, 63, 0]), SCAN.to_vec()].concat()
    }

    #[test]
    fn keeps_decoding_and_colour_segments_and_drops_metadata_everywhere() {
        let jfif_with_thumb = [
            b"JFIF\0\x01\x02\0\0\x01\0\x01\x01\x01".as_slice(),
            &[9, 9, 9],
        ]
        .concat();
        let input = jpeg(
            &[
                segment(0xE0, &jfif_with_thumb),
                segment(0xE1, &[b"Exif\0\0".as_slice(), &tiff(false, 6)].concat()),
                segment(0xE1, b"http://ns.adobe.com/xap/1.0/\0<x/>"),
                segment(0xE2, b"ICC_PROFILE\0\x01\x01icc"),
                segment(0xE2, b"MPF\0preview"),
                segment(0xED, b"Photoshop 3.0\0iptc"),
                segment(0xEE, b"Adobe\0\x64"),
                segment(0xFE, b"secret comment"),
                segment(0xDB, &[0; 65]),
                segment(0xC2, &[8, 0, 1, 0, 1, 1, 1, 0x11, 0]),
                sos(),
                segment(0xFE, b"between scans"),
                segment(0xE1, b"Exif\0\0MM\0*\0\0\0\x08\0\0\0\0\0\0"),
                sos(),
            ],
            b"\xFF\xFF\xD9trailing preview",
        );
        let out = strip(&input).unwrap();
        for secret in [
            b"Cam".as_slice(),
            b"adobe.com/xap",
            b"MPF",
            b"Photoshop",
            b"secret",
            b"between",
            b"trailing",
        ] {
            assert!(
                !out.windows(secret.len()).any(|w| w == secret),
                "{secret:?}"
            );
        }
        let expected = jpeg(
            &[
                segment(0xE0, b"JFIF\0\x01\x02\0\0\x01\0\x01\0\0"),
                segment(
                    0xE1,
                    &[
                        b"Exif\0\0".as_slice(),
                        b"MM\0*\0\0\0\x08\0\x01\x01\x12\0\x03\0\0\0\x01\0\x06\0\0\0\0\0\0",
                    ]
                    .concat(),
                ),
                segment(0xE2, b"ICC_PROFILE\0\x01\x01icc"),
                segment(0xEE, b"Adobe\0\x64"),
                segment(0xDB, &[0; 65]),
                segment(0xC2, &[8, 0, 1, 0, 1, 1, 1, 0x11, 0]),
                sos(),
                sos(),
            ],
            b"\xFF\xD9",
        );
        assert_eq!(out, expected);
        assert_eq!(strip(&out), Ok(out));
    }

    #[test]
    fn short_or_foreign_app0_is_dropped() {
        let input = jpeg(
            &[
                segment(0xE0, b"JFIF\0\x01"),
                segment(0xE0, b"JFXX\0\x10thumb"),
            ],
            b"\xFF\xD9",
        );
        assert_eq!(strip(&input), Ok(vec![0xFF, 0xD8, 0xFF, 0xD9]));
    }

    #[test]
    fn malformed_jpeg_rejects() {
        let cases: [Vec<u8>; 9] = [
            vec![0xFF, 0xD9],
            jpeg(&[], b""),
            jpeg(&[], b"\x00\xD9"),
            jpeg(&[], b"\xFF\x01"),
            jpeg(&[], b"\xFF\xDB\x00\x01"),
            jpeg(&[], b"\xFF\xDB\x00\x10\x00"),
            jpeg(
                &[segment(0xE1, &[b"Exif\0\0".as_slice(), b"XX"].concat())],
                b"\xFF\xD9",
            ),
            jpeg(&[sos()], b""),
            jpeg(&[segment(0xDA, &[1]), vec![0x12, 0xFF]], b""),
        ];
        for input in cases {
            assert_eq!(strip(&input), Err(Invalid), "{input:x?}");
        }
    }
}
