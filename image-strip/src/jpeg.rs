//! JPEG keeps its decoding segments, ICC profile, Adobe colour transform and a
//! thumbnail-free JFIF header; EXIF shrinks to its display tags. Every other
//! `APPn` and COM is dropped, wherever it appears (progressive files may
//! interleave segments between scans), and each image ends at its EOI.
//!
//! A gain map is the one secondary image kept, because browsers render HDR
//! from it. The first image the multi-picture index lists whose own segments
//! mark it as a gain map is stripped the same way and appended. The index is
//! regenerated to point at it alone. The ISO 21496-1 blocks and gain-map XMP
//! stay with it, and every other secondary image or trailer is dropped. MPF
//! previews, stereo pairs and vendor trailers never survive.
use super::exif::display_only;
use super::mpf::{INDEX_LENGTH, index_segment, index_source, secondaries};
use super::reader::{Invalid, Reader};
use super::xmp::{Properties, gain_map_properties};

const EXIF: &[u8] = b"Exif\0\0";
const XMP: &[u8] = b"http://ns.adobe.com/xap/1.0/\0";
const ISO: &[u8] = b"urn:iso:std:iso:ts:21496:-1\0";

/// One output piece of a walked image.
enum Part {
    /// Segments or entropy-coded data copied as they are.
    Kept(Vec<u8>),
    /// An ISO 21496-1 block cut to its defined size, without the URN.
    Iso(Vec<u8>),
    /// Gain-map XMP properties, written only with a gain map. Boxed because
    /// they dwarf the other variants.
    Xmp(Box<Properties>),
    /// Where the primary's multi-picture index sits.
    Mpf,
}

/// A walked image: its parts and, for a primary, the source index's TIFF
/// header position and bytes.
struct Image<'a> {
    parts: Vec<Part>,
    mpf: Option<(usize, &'a [u8])>,
}

pub(super) fn strip(input: &[u8]) -> Result<Vec<u8>, Invalid> {
    let primary = walk(input)?;
    let gain_map = primary
        .mpf
        .and_then(|(header, tiff)| gain_map(input, header, tiff))
        .map(|image| image.write(None).map(|(bytes, _)| bytes))
        .transpose()?;
    match gain_map {
        Some(gain_map) => primary.with_gain_map(&gain_map),
        None => Ok(primary.plain()),
    }
}

/// The first secondary image that marks itself as a gain map. A secondary
/// that cannot be read is skipped, not rejected: it is never copied.
fn gain_map<'a>(input: &'a [u8], header: usize, tiff: &[u8]) -> Option<Image<'a>> {
    secondaries(tiff)?.into_iter().find_map(|secondary| {
        let start = header.checked_add(usize::try_from(secondary.offset).ok()?)?;
        let end = start.checked_add(usize::try_from(secondary.size).ok()?)?;
        let image = walk(input.get(start..end)?).ok()?;
        image.marks_gain_map().then_some(image)
    })
}

fn walk(input: &[u8]) -> Result<Image<'_>, Invalid> {
    let mut reader = Reader::new(input);
    if reader.array()? != [0xFF, 0xD8] {
        return Err(Invalid);
    }
    let mut image = Image {
        parts: Vec::new(),
        mpf: None,
    };
    loop {
        if reader.u8()? != 0xFF {
            return Err(Invalid);
        }
        let mut marker = reader.u8()?;
        while marker == 0xFF {
            marker = reader.u8()?;
        }
        match marker {
            0xD9 => return Ok(image),
            // Frames, tables and scans; application data; comments.
            0xC0..=0xCF | 0xDA..=0xDF | 0xE0..=0xEF | 0xFE => {}
            _ => return Err(Invalid),
        }
        let length = usize::from(reader.u16_be()?);
        let at = reader.position();
        let payload = reader.take(length.checked_sub(2).ok_or(Invalid)?)?;
        if let Some(index) =
            index_source(payload, at).filter(|_| marker == 0xE2 && image.mpf.is_none())
        {
            image.mpf = Some(index);
            image.parts.push(Part::Mpf);
        } else if let Some(part) = keep(marker, payload)? {
            image.parts.push(part);
        }
        if marker == 0xDA {
            let scan = reader.take(entropy_length(reader.rest())?)?;
            image.parts.push(Part::Kept(scan.to_vec()));
        }
    }
}

fn keep(marker: u8, payload: &[u8]) -> Result<Option<Part>, Invalid> {
    let segment = |payload: &[u8]| segment(marker, payload).map(Part::Kept);
    Ok(match marker {
        0xE0 => jfif(payload).map(|kept| segment(&kept)).transpose()?,
        0xE1 => {
            if let Some(tiff) = payload.strip_prefix(EXIF) {
                display_only(tiff)?
                    .map(|tiff| segment(&[EXIF, &tiff].concat()))
                    .transpose()?
            } else {
                payload
                    .strip_prefix(XMP)
                    .map(gain_map_properties)
                    .filter(|properties| !properties.is_empty())
                    .map(|properties| Part::Xmp(Box::new(properties)))
            }
        }
        0xE2 if payload.starts_with(b"ICC_PROFILE\0") => Some(segment(payload)?),
        0xE2 => payload.strip_prefix(ISO).and_then(iso).map(Part::Iso),
        0xEE if payload.starts_with(b"Adobe") => Some(segment(payload)?),
        0xE0..=0xEF | 0xFE => None,
        _ => Some(segment(payload)?),
    })
}

fn segment(marker: u8, payload: &[u8]) -> Result<Vec<u8>, Invalid> {
    let length = u16::try_from(payload.len() + 2).map_err(|_| Invalid)?;
    Ok([&[0xFF, marker], length.to_be_bytes().as_slice(), payload].concat())
}

/// Keeps the JFIF density header but declares and drops any thumbnail.
fn jfif(payload: &[u8]) -> Option<Vec<u8>> {
    let header = payload
        .get(..12)
        .filter(|_| payload.starts_with(b"JFIF\0"))?;
    payload.get(13)?;
    Some([header, &[0, 0]].concat())
}

/// An ISO 21496-1 block (Skia's and libultrahdr's readers): minimum version 0
/// and a writer version, then, outside a primary's version-only block, flags
/// whose multi-channel and common-denominator bits fix the remaining length.
/// A block shorter than its layout carries nothing usable.
fn iso(block: &[u8]) -> Option<Vec<u8>> {
    let mut reader = Reader::new(block);
    if reader.u16_be().ok()? != 0 {
        return None;
    }
    reader.u16_be().ok()?;
    if reader.is_empty() {
        return Some(block.to_vec());
    }
    let flags = reader.u8().ok()?;
    let channels = if flags & 0x80 == 0 { 1 } else { 3 };
    let values = if flags & 0x08 == 0 {
        16 + 40 * channels
    } else {
        4 + 8 + 20 * channels
    };
    block.get(..5 + values).map(<[u8]>::to_vec)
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

impl Image<'_> {
    fn marks_gain_map(&self) -> bool {
        self.parts.iter().any(|part| match part {
            Part::Iso(block) => block.len() > 4,
            Part::Xmp(properties) => properties.marks_gain_map(),
            Part::Kept(_) | Part::Mpf => false,
        })
    }

    /// Without a gain map, ISO blocks, gain-map XMP and the index point at
    /// nothing, so only kept parts remain.
    fn plain(&self) -> Vec<u8> {
        let mut out = vec![0xFF, 0xD8];
        for part in &self.parts {
            if let Part::Kept(bytes) = part {
                out.extend_from_slice(bytes);
            }
        }
        out.extend_from_slice(&[0xFF, 0xD9]);
        out
    }

    /// Writes every part, returning the bytes and where the index segment
    /// starts. `gain_map_length` marks a primary: it alone gets an index
    /// (reserved here, filled in by `with_gain_map`) and the `GContainer` directory in Adobe gain-map XMP. The first XMP
    /// part wins.
    fn write(&self, gain_map_length: Option<usize>) -> Result<(Vec<u8>, Option<usize>), Invalid> {
        let mut out = vec![0xFF, 0xD8];
        let mut wrote_xmp = false;
        let mut index_at = None;
        for part in &self.parts {
            match part {
                Part::Kept(bytes) => out.extend_from_slice(bytes),
                Part::Iso(block) => out.extend(segment(0xE2, &[ISO, block].concat())?),
                Part::Xmp(properties) if !wrote_xmp => {
                    wrote_xmp = true;
                    let length = gain_map_length.filter(|_| properties.adobe());
                    out.extend(segment(0xE1, &[XMP, &properties.write(length)].concat())?);
                }
                Part::Mpf if gain_map_length.is_some() && index_at.is_none() => {
                    index_at = Some(out.len());
                    out.extend([0; INDEX_LENGTH]);
                }
                Part::Xmp(_) | Part::Mpf => {}
            }
        }
        out.extend_from_slice(&[0xFF, 0xD9]);
        Ok((out, index_at))
    }

    /// The primary with its regenerated index, followed by the gain map. The
    /// index has a fixed length, so it is reserved and then filled in.
    fn with_gain_map(&self, gain_map: &[u8]) -> Result<Vec<u8>, Invalid> {
        let (mut out, at) = self.write(Some(gain_map.len()))?;
        let at = at.ok_or(Invalid)?;
        let index = index_segment(at, out.len(), gain_map.len())?;
        out[at..at + INDEX_LENGTH].copy_from_slice(&index);
        out.extend_from_slice(gain_map);
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::super::exif::display_only;
    use super::super::exif::tests::{contains, tiff};
    use super::super::mpf::Secondary;
    use super::{ISO, Invalid, XMP, iso, secondaries, strip};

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

    fn mpf(entries: &[(u32, u32)]) -> Vec<u8> {
        let count = u32::try_from(entries.len() + 1).unwrap();
        let mut tiff = b"MM\0*\0\0\0\x08\0\x01\xb0\x02\0\x07".to_vec();
        tiff.extend((16 * count).to_be_bytes());
        tiff.extend(26u32.to_be_bytes());
        tiff.extend([0; 20]);
        for (size, offset) in entries {
            tiff.extend([0; 4]);
            tiff.extend(size.to_be_bytes());
            tiff.extend(offset.to_be_bytes());
            tiff.extend([0; 4]);
        }
        segment(0xE2, &[b"MPF\0".as_slice(), &tiff].concat())
    }

    fn body() -> Vec<u8> {
        [segment(0xDB, &[0; 65]), sos()].concat()
    }

    /// A primary (`head`, an MPF index, then `body`) followed by `secondaries`
    /// at the offsets its index gives, then `trailer`.
    fn multi(head: &[Vec<u8>], secondaries: &[Vec<u8>], trailer: &[u8]) -> Vec<u8> {
        let primary = |index: Vec<u8>| jpeg(&[head.concat(), index, body()], b"\xFF\xD9");
        let length = primary(mpf(&vec![(0, 0); secondaries.len()])).len();
        let header = 2 + head.concat().len() + 8;
        let mut start = length;
        let entries: Vec<(u32, u32)> = secondaries
            .iter()
            .map(|image| {
                let entry = (
                    u32::try_from(image.len()).unwrap(),
                    u32::try_from(start - header).unwrap(),
                );
                start += image.len();
                entry
            })
            .collect();
        [
            primary(mpf(&entries)),
            secondaries.concat(),
            trailer.to_vec(),
        ]
        .concat()
    }

    fn iso_segment(block: &[u8]) -> Vec<u8> {
        segment(0xE2, &[ISO, block].concat())
    }

    fn full_iso() -> Vec<u8> {
        [[0, 0, 0, 0, 0x40].as_slice(), &[7; 56]].concat()
    }

    fn xmp_segment(description: &str) -> Vec<u8> {
        let packet = format!(
            r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description xmlns:hdrgm="http://ns.adobe.com/hdr-gain-map/1.0/" xmlns:dc="http://purl.org/dc/elements/1.1/" {description}/></rdf:RDF></x:xmpmeta>"#
        );
        segment(0xE1, &[XMP, packet.as_bytes()].concat())
    }

    /// The output's index entry for the gain map, and the gain map it addresses.
    fn indexed_gain_map(out: &[u8]) -> (Secondary, &[u8]) {
        let header = out.windows(4).position(|w| w == b"MPF\0").unwrap() + 4;
        let entries = secondaries(&out[header..]).unwrap();
        assert_eq!(entries.len(), 1, "one gain map");
        let entry = entries[0];
        let start = header + usize::try_from(entry.offset).unwrap();
        (entry, &out[start..])
    }

    #[test]
    fn keeps_an_iso_gain_map_and_drops_other_secondaries() {
        let exif = [b"Exif\0\0".as_slice(), &tiff(false, 6)].concat();
        let preview = jpeg(&[segment(0xFE, b"preview")], b"\xFF\xD9");
        let gain_map = jpeg(
            &[
                segment(0xE1, &exif),
                mpf(&[]),
                iso_segment(&full_iso()),
                segment(0xFE, b"secret"),
                body(),
            ],
            b"\xFF\xD9",
        );
        let input = multi(
            &[iso_segment(&[0, 0, 0, 0])],
            &[preview, gain_map],
            b"trailer",
        );
        let out = strip(&input).unwrap();
        for secret in [b"preview".as_slice(), b"secret", b"trailer", b"Cam"] {
            assert!(!contains(&out, secret), "{secret:?}");
        }
        let kept_exif = [
            b"Exif\0\0".as_slice(),
            &display_only(&tiff(false, 6)).unwrap().unwrap(),
        ]
        .concat();
        let expected = jpeg(
            &[segment(0xE1, &kept_exif), iso_segment(&full_iso()), body()],
            b"\xFF\xD9",
        );
        let (entry, addressed) = indexed_gain_map(&out);
        assert_eq!(addressed, expected);
        assert_eq!(entry.size, u32::try_from(expected.len()).unwrap());
        assert!(contains(
            &out[..out.len() - expected.len()],
            &iso_segment(&[0, 0, 0, 0])
        ));
        assert_eq!(strip(&out), Ok(out));
    }

    #[test]
    fn rebuilds_adobe_gain_map_xmp_with_its_container() {
        let gain_map = jpeg(
            &[
                xmp_segment(r#"hdrgm:Version="1.0" hdrgm:GainMapMax="2.3" dc:format="secret""#),
                body(),
            ],
            b"\xFF\xD9",
        );
        let input = multi(
            &[
                xmp_segment(r#"hdrgm:Version="1.0" dc:format="secret""#),
                xmp_segment(r#"hdrgm:Version="1.0" hdrgm:Gamma="9""#),
            ],
            &[gain_map],
            b"",
        );
        let out = strip(&input).unwrap();
        assert!(!contains(&out, b"secret") && !contains(&out, b"Gamma"));
        let (entry, addressed) = indexed_gain_map(&out);
        assert!(contains(addressed, br#"hdrgm:GainMapMax="2.3""#));
        let length = format!(r#"Item:Length="{}""#, entry.size);
        assert!(contains(&out, length.as_bytes()));
        assert_eq!(strip(&out), Ok(out));
    }

    #[test]
    fn keeps_an_apple_gain_map_without_a_container() {
        let apple = |description: &str| {
            let packet = format!(
                r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description xmlns:apdi="http://ns.apple.com/pixeldatainfo/1.0/" xmlns:HDRGainMap="http://ns.apple.com/HDRGainMap/1.0/" {description}/></rdf:RDF></x:xmpmeta>"#
            );
            segment(0xE1, &[XMP, packet.as_bytes()].concat())
        };
        let gain_map = jpeg(
            &[
                apple(
                    r#"apdi:AuxiliaryImageType="urn:com:apple:photo:2020:aux:hdrgainmap" HDRGainMap:HDRGainMapVersion="65536""#,
                ),
                body(),
            ],
            b"\xFF\xD9",
        );
        let input = multi(
            &[apple(r#"HDRGainMap:HDRGainMapVersion="65536""#)],
            &[gain_map],
            b"",
        );
        let out = strip(&input).unwrap();
        let (_, addressed) = indexed_gain_map(&out);
        assert!(contains(addressed, b"aux:hdrgainmap"));
        assert!(contains(
            &out[..out.len() - addressed.len()],
            b"HDRGainMapVersion"
        ));
        assert!(!contains(&out, b"Container:Directory"));
        assert_eq!(strip(&out), Ok(out));
    }

    #[test]
    fn without_a_gain_map_the_index_iso_and_xmp_go() {
        let plain = jpeg(&[body()], b"\xFF\xD9");
        let preview = jpeg(&[segment(0xFE, b"preview")], b"\xFF\xD9");
        let marks = [
            iso_segment(&[0, 0, 0, 0]),
            xmp_segment(r#"hdrgm:Version="1.0""#),
            xmp_segment(r#"dc:format="secret""#),
        ];
        assert_eq!(strip(&multi(&marks, &[preview], b"")), Ok(plain.clone()));
        let unreadable = [b"\xFF\xD8\x00".to_vec()];
        assert_eq!(strip(&multi(&marks, &unreadable, b"")), Ok(plain.clone()));
        let mut beyond = multi(
            &marks,
            &[jpeg(&[iso_segment(&full_iso())], b"\xFF\xD9")],
            b"",
        );
        beyond.truncate(beyond.len() - 1);
        assert_eq!(strip(&beyond), Ok(plain.clone()));
        let unreadable_index = jpeg(&[segment(0xE2, b"MPF\0MM"), body()], b"\xFF\xD9");
        assert_eq!(strip(&unreadable_index), Ok(plain));
    }

    #[test]
    fn iso_blocks_are_cut_to_their_defined_size() {
        assert_eq!(iso(&[0, 0, 0, 3]), Some(vec![0, 0, 0, 3]));
        assert_eq!(iso(&[0, 1, 0, 0]), None);
        assert_eq!(iso(&[0, 0]), None);
        let single = [full_iso(), b"hidden".to_vec()].concat();
        assert_eq!(iso(&single), Some(full_iso()));
        assert_eq!(iso(&full_iso()[..60]), None);
        let common = [[0, 0, 0, 0, 0x88].as_slice(), &[1; 72], b"hidden"].concat();
        assert_eq!(iso(&common).map(|block| block.len()), Some(77));
        let multi_channel = [[0, 0, 0, 0, 0x80].as_slice(), &[1; 136]].concat();
        assert_eq!(iso(&multi_channel).map(|block| block.len()), Some(141));
    }
}
