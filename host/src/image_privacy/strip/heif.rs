//! HEIF item data is addressed by absolute offsets, so metadata is blanked in
//! place at its existing length rather than removed: no box or offset moves,
//! and image items and their properties are untouched. What passes through
//! is bounded instead: only known top-level boxes, image or metadata items,
//! and no user-description property. Unknown item properties still pass
//! (ADR-0223's recorded exposure).
use std::ops::Range;

use super::exif::EMPTY_TIFF;
use super::reader::{Invalid, Reader};

const TOP_LEVEL: [&[u8; 4]; 5] = [b"ftyp", b"meta", b"mdat", b"free", b"skip"];
const IMAGE_ITEMS: [&[u8; 4]; 9] = [
    b"hvc1", b"hvt1", b"av01", b"jpeg", b"unci", b"grid", b"iden", b"iovl", b"tmap",
];
const XMP_PACKET: &[u8] = br#"<x:xmpmeta xmlns:x="adobe:ns:meta/"/>"#;

#[derive(Clone, Copy)]
enum Target {
    Exif,
    Xmp,
}

struct IsoBox<'a> {
    kind: [u8; 4],
    /// Absolute file offset of `body`.
    start: usize,
    body: &'a [u8],
}

struct Location {
    method: u16,
    data_reference: u16,
    base: u64,
    extents: Vec<(u64, u64)>,
}

pub(super) fn strip(input: &[u8]) -> Result<Vec<u8>, Invalid> {
    let mut out = input.to_vec();
    for top in boxes(input, 0)? {
        if !TOP_LEVEL.contains(&&top.kind) {
            return Err(Invalid);
        }
        if &top.kind == b"meta" {
            blank_meta(&top, &mut out)?;
        }
    }
    Ok(out)
}

fn blank_meta(meta: &IsoBox<'_>, out: &mut [u8]) -> Result<(), Invalid> {
    let children = boxes(meta.body.get(4..).ok_or(Invalid)?, meta.start + 4)?;
    let find = |kind: &[u8; 4]| children.iter().find(|child| &child.kind == kind);
    if let Some(iprp) = find(b"iprp") {
        for container in boxes(iprp.body, iprp.start)? {
            if &container.kind == b"ipco"
                && boxes(container.body, container.start)?
                    .iter()
                    .any(|property| &property.kind == b"udes")
            {
                return Err(Invalid);
            }
        }
    }
    let targets = match find(b"iinf") {
        Some(iinf) => targets(iinf.body)?,
        None => Vec::new(),
    };
    if targets.is_empty() {
        return Ok(());
    }
    let locations = locations(find(b"iloc").ok_or(Invalid)?.body)?;
    let idat = find(b"idat").map(|idat| idat.start);
    for (id, target) in targets {
        let (_, location) = locations
            .iter()
            .find(|(item, _)| *item == id)
            .ok_or(Invalid)?;
        blank(out, location, idat, target)?;
    }
    Ok(())
}

fn boxes(data: &[u8], base: usize) -> Result<Vec<IsoBox<'_>>, Invalid> {
    let mut reader = Reader::new(data);
    let mut out = Vec::new();
    while !reader.is_empty() {
        let start = reader.position();
        let size = reader.u32_be()?;
        let kind = reader.array()?;
        let size = match size {
            0 => data.len() - start,
            1 => usize::try_from(reader.u64_be()?).map_err(|_| Invalid)?,
            size => usize::try_from(size).map_err(|_| Invalid)?,
        };
        let header = reader.position() - start;
        let body = reader.take(size.checked_sub(header).ok_or(Invalid)?)?;
        out.push(IsoBox {
            kind,
            start: base + start + header,
            body,
        });
    }
    Ok(out)
}

/// Classifies every item; anything neither image nor blankable metadata rejects.
fn targets(iinf: &[u8]) -> Result<Vec<(u32, Target)>, Invalid> {
    let mut reader = Reader::new(iinf);
    let version = reader.u8()?;
    reader.take(if version == 0 { 5 } else { 7 })?;
    let mut out = Vec::new();
    for entry in boxes(reader.rest(), 0)? {
        if &entry.kind != b"infe" {
            return Err(Invalid);
        }
        let mut entry = Reader::new(entry.body);
        let version = entry.u8()?;
        entry.take(3)?;
        let id = match version {
            2 => u32::from(entry.u16_be()?),
            3 => entry.u32_be()?,
            _ => return Err(Invalid),
        };
        entry.take(2)?;
        let kind: [u8; 4] = entry.array()?;
        match &kind {
            b"Exif" => out.push((id, Target::Exif)),
            b"mime" => {
                string(&mut entry)?;
                if string(&mut entry)? != b"application/rdf+xml" {
                    return Err(Invalid);
                }
                out.push((id, Target::Xmp));
            }
            kind if IMAGE_ITEMS.contains(&kind) => {}
            _ => return Err(Invalid),
        }
    }
    Ok(out)
}

fn string<'a>(reader: &mut Reader<'a>) -> Result<&'a [u8], Invalid> {
    let length = reader.rest().iter().position(|&b| b == 0).ok_or(Invalid)?;
    let value = reader.take(length)?;
    reader.take(1)?;
    Ok(value)
}

fn locations(iloc: &[u8]) -> Result<Vec<(u32, Location)>, Invalid> {
    let mut reader = Reader::new(iloc);
    let version = reader.u8()?;
    reader.take(3)?;
    if version > 2 {
        return Err(Invalid);
    }
    let sizes = reader.u16_be()?;
    let index_size = if version > 0 { sizes & 15 } else { 0 };
    let item = |reader: &mut Reader<'_>| {
        if version < 2 {
            reader.u16_be().map(u32::from)
        } else {
            reader.u32_be()
        }
    };
    let mut out = Vec::new();
    for _ in 0..item(&mut reader)? {
        let id = item(&mut reader)?;
        let method = if version > 0 {
            reader.u16_be()? & 15
        } else {
            0
        };
        let data_reference = reader.u16_be()?;
        let base = sized(&mut reader, (sizes >> 4) & 15)?;
        let mut extents = Vec::new();
        for _ in 0..reader.u16_be()? {
            sized(&mut reader, index_size)?;
            let offset = sized(&mut reader, sizes >> 12)?;
            extents.push((offset, sized(&mut reader, (sizes >> 8) & 15)?));
        }
        out.push((
            id,
            Location {
                method,
                data_reference,
                base,
                extents,
            },
        ));
    }
    Ok(out)
}

fn sized(reader: &mut Reader<'_>, size: u16) -> Result<u64, Invalid> {
    match size {
        0 => Ok(0),
        4 => reader.u32_be().map(u64::from),
        8 => reader.u64_be(),
        _ => Err(Invalid),
    }
}

/// Overwrites one item's payload, which may span several extents, in place.
fn blank(
    out: &mut [u8],
    location: &Location,
    idat: Option<usize>,
    target: Target,
) -> Result<(), Invalid> {
    let origin = match (location.data_reference, location.method) {
        (0, 0) => 0,
        (0, 1) => idat.ok_or(Invalid)?,
        _ => return Err(Invalid),
    };
    let ranges = location
        .extents
        .iter()
        .map(|&(offset, length)| extent(origin, location.base, offset, length, out.len()))
        .collect::<Result<Vec<_>, _>>()?;
    let payload: Vec<u8> = ranges
        .iter()
        .flat_map(|range| &out[range.clone()])
        .copied()
        .collect();
    let blanked = match target {
        Target::Exif => blank_exif(&payload)?,
        Target::Xmp => blank_xmp(payload.len()),
    };
    let mut rest = blanked.as_slice();
    for range in ranges {
        let (head, tail) = rest.split_at(range.len());
        out[range].copy_from_slice(head);
        rest = tail;
    }
    Ok(())
}

fn extent(
    origin: usize,
    base: u64,
    offset: u64,
    length: u64,
    file: usize,
) -> Result<Range<usize>, Invalid> {
    let start = u64::try_from(origin)
        .ok()
        .and_then(|origin| origin.checked_add(base)?.checked_add(offset))
        .and_then(|start| usize::try_from(start).ok())
        .ok_or(Invalid)?;
    let end = usize::try_from(length)
        .ok()
        .filter(|&length| length > 0)
        .and_then(|length| start.checked_add(length))
        .filter(|&end| end <= file)
        .ok_or(Invalid)?;
    Ok(start..end)
}

/// Keeps the item's TIFF-header offset and the bytes it skips (normally
/// `Exif\0\0`), so the header still points at the now-empty TIFF.
fn blank_exif(payload: &[u8]) -> Result<Vec<u8>, Invalid> {
    let skip = usize::try_from(Reader::new(payload).u32_be()?).map_err(|_| Invalid)?;
    let tiff = skip
        .checked_add(4)
        .filter(|&tiff| tiff + EMPTY_TIFF.len() <= payload.len())
        .ok_or(Invalid)?;
    let mut out = payload[..tiff].to_vec();
    out.extend_from_slice(&EMPTY_TIFF);
    out.resize(payload.len(), 0);
    Ok(out)
}

fn blank_xmp(length: usize) -> Vec<u8> {
    let mut out = if length >= XMP_PACKET.len() {
        XMP_PACKET.to_vec()
    } else {
        Vec::new()
    };
    out.resize(length, b' ');
    out
}

#[cfg(test)]
mod tests {
    use super::super::exif::{EMPTY_TIFF, tests::tiff};
    use super::{Invalid, XMP_PACKET, strip};

    fn bx(kind: [u8; 4], body: &[u8]) -> Vec<u8> {
        let size = u32::try_from(body.len() + 8).unwrap().to_be_bytes();
        [&size[..], &kind, body].concat()
    }

    fn full(kind: [u8; 4], version: u8, body: &[u8]) -> Vec<u8> {
        bx(kind, &[&[version, 0, 0, 0][..], body].concat())
    }

    fn infe(id: u16, kind: [u8; 4], extra: &[u8]) -> Vec<u8> {
        full(
            *b"infe",
            2,
            &[&id.to_be_bytes()[..], &[0, 0], &kind, b"\0", extra].concat(),
        )
    }

    fn exif_payload() -> Vec<u8> {
        [&[0, 0, 0, 6][..], b"Exif\0\0", &tiff(false, 6)].concat()
    }

    const XMP: &[u8] =
        b"<x:xmpmeta xmlns:x='adobe:ns:meta/'><dc:creator>secret</dc:creator></x:xmpmeta>";

    /// ftyp, meta (Exif in mdat split over two extents, XMP in idat), mdat.
    fn heif(entries: &[Vec<u8>], properties: &[Vec<u8>], top: &[u8]) -> Vec<u8> {
        let exif = exif_payload();
        let ftyp = bx(*b"ftyp", b"heic\0\0\0\0mif1heic");
        let iloc = |mdat_body: u32| {
            let split = u32::try_from(exif.len() / 2).unwrap();
            let rest = u32::try_from(exif.len()).unwrap() - split;
            full(
                *b"iloc",
                1,
                &[
                    &[0x44, 0x40, 0, 3][..],
                    &[0, 1, 0, 0, 0, 0],
                    &mdat_body.to_be_bytes(),
                    &[0, 1],
                    &0u32.to_be_bytes(),
                    &4u32.to_be_bytes(),
                    &[0, 2, 0, 0, 0, 0],
                    &[0, 0, 0, 0, 0, 2],
                    &(mdat_body + 4).to_be_bytes(),
                    &split.to_be_bytes(),
                    &(mdat_body + 4 + split).to_be_bytes(),
                    &rest.to_be_bytes(),
                    &[0, 3, 0, 1, 0, 0],
                    &[0, 0, 0, 0, 0, 1],
                    &0u32.to_be_bytes(),
                    &u32::try_from(XMP.len()).unwrap().to_be_bytes(),
                ]
                .concat(),
            )
        };
        let meta = |mdat_body| {
            full(
                *b"meta",
                0,
                &[
                    full(*b"iinf", 0, &[&[0, 0][..], &entries.concat()].concat()),
                    iloc(mdat_body),
                    bx(*b"iprp", &bx(*b"ipco", &properties.concat())),
                    bx(*b"idat", XMP),
                ]
                .concat(),
            )
        };
        let mdat_body = u32::try_from(ftyp.len() + meta(0).len() + 8).unwrap();
        [
            ftyp,
            meta(mdat_body),
            bx(*b"mdat", &[b"hevc".as_slice(), &exif].concat()),
            top.to_vec(),
        ]
        .concat()
    }

    fn items() -> Vec<Vec<u8>> {
        vec![
            infe(1, *b"hvc1", b""),
            infe(2, *b"Exif", b""),
            infe(3, *b"mime", b"application/rdf+xml\0"),
        ]
    }

    #[test]
    fn blanks_exif_and_xmp_in_place_and_leaves_images_alone() {
        let input = heif(&items(), &[bx(*b"colr", b"nclx")], b"");
        let out = strip(&input).unwrap();
        assert_eq!(out.len(), input.len());
        assert!(!out.windows(6).any(|w| w == b"secret"));
        let exif = exif_payload();
        let at = input.windows(exif.len()).position(|w| w == exif).unwrap();
        let mut blanked = [&[0, 0, 0, 6][..], b"Exif\0\0", &EMPTY_TIFF].concat();
        blanked.resize(exif.len(), 0);
        assert_eq!(&out[at..at + exif.len()], blanked);
        let xmp_at = input.windows(XMP.len()).position(|w| w == XMP).unwrap();
        assert!(out[xmp_at..].starts_with(XMP_PACKET));
        assert_eq!(out[xmp_at + XMP.len() - 1], b' ');
        assert_eq!(&out[at - 4..at], b"hevc");
        assert_eq!(strip(&out), Ok(out));
    }

    #[test]
    fn short_xmp_becomes_spaces_and_files_without_metadata_pass() {
        assert_eq!(super::blank_xmp(4), b"    ");
        let plain = heif(&[infe(1, *b"hvc1", b"")], &[], b"");
        assert_eq!(strip(&plain), Ok(plain.clone()));
        let no_meta = [bx(*b"ftyp", b"heic"), bx(*b"free", b""), bx(*b"mdat", b"x")].concat();
        assert_eq!(strip(&no_meta), Ok(no_meta.clone()));
    }

    #[test]
    fn disallowed_structures_reject() {
        let cases = [
            heif(&items(), &[], &bx(*b"moov", b"")),
            heif(&items(), &[bx(*b"udes", b"secret")], b""),
            heif(&[infe(4, *b"uri ", b"")], &[], b""),
            heif(&[infe(3, *b"mime", b"image/jpeg\0")], &[], b""),
            heif(&[infe(9, *b"Exif", b"")], &[], b""),
            heif(&[full(*b"infe", 1, b"")], &[], b""),
            heif(&[bx(*b"free", b"")], &[], b""),
        ];
        for input in cases {
            assert_eq!(strip(&input), Err(Invalid));
        }
    }

    #[test]
    fn malformed_heif_rejects() {
        let valid = heif(&items(), &[], b"");
        let iloc = valid.windows(4).position(|w| w == b"iloc").unwrap() + 4;
        let mut bad_version = valid.clone();
        bad_version[iloc] = 3;
        let mut bad_size = valid.clone();
        bad_size[iloc + 4] = 0x34;
        let mut method_two = valid.clone();
        method_two[iloc + 31] = 2;
        let mut data_reference = valid.clone();
        data_reference[iloc + 33] = 1;
        let mut past_end = valid.clone();
        past_end[iloc + 40] = 0x7F;
        let mut skip = valid.clone();
        let exif = skip
            .windows(10)
            .position(|w| w == b"\0\0\0\x06Exif\0\0")
            .unwrap();
        skip[exif + 3] = 0xF0;
        let cases = [
            bad_version,
            bad_size,
            method_two,
            data_reference,
            past_end,
            skip,
            valid[..valid.len() - 1].to_vec(),
            [&[0, 0, 0, 4][..], b"ftyp"].concat(),
            [&[0, 0, 0, 1][..], b"ftyp"].concat(),
            full(
                *b"meta",
                0,
                &full(
                    *b"iinf",
                    0,
                    &[&[0, 0][..], &infe(2, *b"Exif", b"")].concat(),
                ),
            ),
            bx(*b"meta", b""),
            heif(&[infe(3, *b"mime", b"application/rdf+xml")], &[], b""),
        ];
        for (index, input) in cases.into_iter().enumerate() {
            assert_eq!(strip(&input), Err(Invalid), "case {index}");
        }
    }

    /// Later box versions widen item IDs and counts, `iloc` fields may be
    /// 8 bytes, and largesize and to-end boxes address the same bytes as
    /// ordinary ones.
    #[test]
    fn wide_versions_and_box_sizes_locate_the_same_payloads() {
        let exif = exif_payload();
        let length = u32::try_from(exif.len()).unwrap().to_be_bytes();
        let meta = full(
            *b"meta",
            0,
            &[
                full(
                    *b"iinf",
                    1,
                    &[
                        &[0, 0, 0, 1][..],
                        &full(
                            *b"infe",
                            3,
                            &[&[0, 0, 0, 2][..], &[0, 0], b"Exif\0"].concat(),
                        ),
                    ]
                    .concat(),
                ),
                full(
                    *b"iloc",
                    2,
                    &[
                        &[0x84, 0x44][..],
                        &[0, 0, 0, 1, 0, 0, 0, 2, 0, 1, 0, 0, 0, 0, 0, 0, 0, 1],
                        &[0; 12],
                        &length,
                    ]
                    .concat(),
                ),
                bx(*b"idat", &exif),
            ]
            .concat(),
        );
        let large = [
            &[0, 0, 0, 1][..],
            b"free",
            &24u64.to_be_bytes(),
            b"padding!",
        ]
        .concat();
        let input = [
            bx(*b"ftyp", b"heic"),
            meta,
            large,
            [0, 0, 0, 0].to_vec(),
            b"mdat".to_vec(),
        ]
        .concat();
        let out = strip(&input).unwrap();
        assert!(!out.windows(3).any(|w| w == b"Cam"));
        assert_eq!(out.len(), input.len());
        let mut wrong_item = input.clone();
        let infe = wrong_item.windows(4).position(|w| w == b"infe").unwrap();
        wrong_item[infe + 4] = 2;
        assert_eq!(strip(&wrong_item), Err(Invalid));
    }
}
