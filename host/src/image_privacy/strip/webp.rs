//! WebP keeps the bitstream, alpha, animation and ICC chunks, including only
//! bitstream and alpha inside each animation frame; `EXIF` shrinks to
//! Orientation. `XMP ` and unknown chunks are dropped, then the VP8X feature
//! flags and RIFF size are made to describe what remains.
use super::exif;
use super::reader::{Invalid, Reader};

const EXIF_FLAG: u8 = 0x08;
const XMP_FLAG: u8 = 0x04;

pub(super) fn strip(input: &[u8]) -> Result<Vec<u8>, Invalid> {
    let mut riff = Reader::new(input);
    if riff.take(4)? != b"RIFF" {
        return Err(Invalid);
    }
    let size = riff.length_le()?;
    let mut reader = Reader::new(riff.take(size)?);
    if reader.take(4)? != b"WEBP" {
        return Err(Invalid);
    }
    let mut out = Vec::new();
    let mut flags_at = None;
    let mut has_exif = false;
    while !reader.is_empty() {
        let (kind, data) = chunk(&mut reader)?;
        match &kind {
            // Fixed-size headers are re-emitted at their defined size, so
            // trailing bytes cannot ride along.
            b"VP8X" if data.len() >= 10 => {
                flags_at = Some(out.len() + 8);
                put(&mut out, kind, &data[..10])?;
            }
            b"ANIM" if data.len() >= 6 => put(&mut out, kind, &data[..6])?,
            b"VP8 " | b"VP8L" | b"ALPH" | b"ICCP" => put(&mut out, kind, data)?,
            b"ANMF" => put(&mut out, kind, &frame(data)?)?,
            b"EXIF" => {
                let tiff = data.strip_prefix(b"Exif\0\0").unwrap_or(data);
                if let Some(tiff) = exif::orientation_only(tiff)? {
                    has_exif = true;
                    put(&mut out, kind, &tiff)?;
                }
            }
            b"VP8X" | b"ANIM" => return Err(Invalid),
            _ => {}
        }
    }
    if let Some(at) = flags_at {
        out[at] = (out[at] & !(EXIF_FLAG | XMP_FLAG)) | if has_exif { EXIF_FLAG } else { 0 };
    }
    let size = u32::try_from(out.len() + 4).map_err(|_| Invalid)?;
    Ok([b"RIFF".as_slice(), &size.to_le_bytes(), b"WEBP", &out].concat())
}

/// An animation frame keeps its 16-byte placement header and only the
/// sub-chunks that draw it.
fn frame(data: &[u8]) -> Result<Vec<u8>, Invalid> {
    let mut reader = Reader::new(data);
    let mut out = reader.take(16)?.to_vec();
    while !reader.is_empty() {
        let (kind, data) = chunk(&mut reader)?;
        if matches!(&kind, b"ALPH" | b"VP8 " | b"VP8L") {
            put(&mut out, kind, data)?;
        }
    }
    Ok(out)
}

fn chunk<'a>(reader: &mut Reader<'a>) -> Result<([u8; 4], &'a [u8]), Invalid> {
    let kind = reader.array()?;
    let length = reader.length_le()?;
    let data = reader.take(length)?;
    reader.take(length % 2)?;
    Ok((kind, data))
}

fn put(out: &mut Vec<u8>, kind: [u8; 4], data: &[u8]) -> Result<(), Invalid> {
    out.extend_from_slice(&kind);
    out.extend_from_slice(
        &u32::try_from(data.len())
            .map_err(|_| Invalid)?
            .to_le_bytes(),
    );
    out.extend_from_slice(data);
    if data.len() % 2 == 1 {
        out.push(0);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::super::exif::tests::tiff;
    use super::{Invalid, put, strip};

    fn webp(chunks: &[(&[u8; 4], &[u8])]) -> Vec<u8> {
        let mut body = Vec::new();
        for (kind, data) in chunks {
            put(&mut body, **kind, data).unwrap();
        }
        let size = u32::try_from(body.len() + 4).unwrap().to_le_bytes();
        [b"RIFF".as_slice(), &size, b"WEBP", &body].concat()
    }

    fn anmf(sub: &[(&[u8; 4], &[u8])]) -> Vec<u8> {
        let mut out = vec![1; 16];
        for (kind, data) in sub {
            put(&mut out, **kind, data).unwrap();
        }
        out
    }

    const VP8X: [u8; 10] = [0x3E, 0, 0, 0, 1, 0, 0, 1, 0, 0];

    #[test]
    fn keeps_image_chunks_rewrites_exif_and_fixes_flags() {
        let prefixed = [b"Exif\0\0".as_slice(), &tiff(true, 6)].concat();
        let input = webp(&[
            (b"VP8X", &VP8X),
            (b"ICCP", b"icc"),
            (b"ANIM", &[0, 0, 0, 0, 2, 0]),
            (
                b"ANMF",
                &anmf(&[(b"ALPH", b"a"), (b"UNKN", b"secret"), (b"VP8L", b"bits")]),
            ),
            (b"EXIF", &prefixed),
            (b"XMP ", b"<x:xmpmeta/>"),
            (b"UNKN", b"secret"),
        ]);
        let trailing = [input.as_slice(), b"after riff"].concat();
        let out = strip(&trailing).unwrap();
        let rebuilt = super::exif::orientation_only(&tiff(true, 6))
            .unwrap()
            .unwrap();
        let mut flags = VP8X;
        flags[0] = 0x3A;
        assert_eq!(
            out,
            webp(&[
                (b"VP8X", &flags),
                (b"ICCP", b"icc"),
                (b"ANIM", &[0, 0, 0, 0, 2, 0]),
                (b"ANMF", &anmf(&[(b"ALPH", b"a"), (b"VP8L", b"bits")])),
                (b"EXIF", &rebuilt),
            ])
        );
        assert_eq!(strip(&out), Ok(out));
    }

    #[test]
    fn orientation_free_exif_clears_the_flag() {
        let input = webp(&[
            (b"VP8X", &VP8X),
            (b"EXIF", &super::super::exif::EMPTY_TIFF),
            (b"VP8 ", b"bits"),
        ]);
        let mut flags = VP8X;
        flags[0] = 0x32;
        assert_eq!(
            strip(&input),
            Ok(webp(&[(b"VP8X", &flags), (b"VP8 ", b"bits")]))
        );
    }

    #[test]
    fn oversized_fixed_headers_are_cut_to_their_defined_size() {
        let input = webp(&[
            (b"VP8X", &[VP8X.as_slice(), b"hidden"].concat()),
            (b"ANIM", b"\0\0\0\0\x02\0hidden"),
        ]);
        let mut flags = VP8X;
        flags[0] = 0x32;
        assert_eq!(
            strip(&input),
            Ok(webp(&[(b"VP8X", &flags), (b"ANIM", b"\0\0\0\0\x02\0")]))
        );
    }

    #[test]
    fn simple_format_without_vp8x_drops_metadata_chunks() {
        let input = webp(&[(b"VP8 ", b"bits"), (b"XMP ", b"<x:xmpmeta/>")]);
        assert_eq!(strip(&input), Ok(webp(&[(b"VP8 ", b"bits")])));
    }

    #[test]
    fn malformed_webp_rejects() {
        let mut oversized = webp(&[(b"VP8 ", b"bits")]);
        oversized[4] = 0xFF;
        let cases = [
            b"RIFX\x04\0\0\0WEBP".to_vec(),
            b"RIFF\x04\0\0\0WEBQ".to_vec(),
            oversized,
            webp(&[(b"VP8X", &[0; 9])]),
            webp(&[(b"ANIM", &[0; 5])]),
            webp(&[(b"ANMF", &[0; 15])]),
            webp(&[(b"ANMF", &[[0; 16].as_slice(), b"ALPH\x09\0\0\0"].concat())]),
            webp(&[(b"EXIF", b"XX\0*")]),
            b"RIFF\x0d\0\0\0WEBPVP8 \x01\0\0\0x".to_vec(),
        ];
        for input in cases {
            assert_eq!(strip(&input), Err(Invalid), "{input:x?}");
        }
    }
}
