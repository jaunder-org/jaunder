//! HEIF item data is addressed by absolute offsets, so metadata is rewritten
//! in place at its existing length rather than removed: no box or offset
//! moves, and image items and their properties are untouched. An Exif item
//! keeps only its display tags and an XMP item only its gain-map properties,
//! each zero- or space-padded. What passes through
//! is bounded instead: only known top-level and `meta` boxes, image or
//! metadata items, and no user-description property. Bytes no item claims, in
//! `mdat`, `idat`, `free` or `skip`, are zeroed. Unknown item properties and
//! image items such as thumbnails still pass (ADR-0223's recorded exposure).
use std::ops::Range;

use super::exif::{EMPTY_TIFF, display_only};
use super::reader::{Invalid, Reader};
use super::xmp::gain_map_properties;

const META_CHILDREN: [&[u8; 4]; 9] = [
    b"hdlr", b"pitm", b"iloc", b"iinf", b"iref", b"iprp", b"idat", b"dinf", b"grpl",
];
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

impl IsoBox<'_> {
    fn range(&self) -> Range<usize> {
        self.start..self.start + self.body.len()
    }
}

struct Location {
    method: u16,
    data_reference: u16,
    base: u64,
    extents: Vec<(u64, u64)>,
}

/// Item payload areas, and the ranges inside them that some item claims.
#[derive(Default)]
struct Claims {
    areas: Vec<Range<usize>>,
    claimed: Vec<Range<usize>>,
}

pub(super) fn strip(input: &[u8]) -> Result<Vec<u8>, Invalid> {
    let mut out = input.to_vec();
    let mut claims = Claims::default();
    let tops = boxes(input, 0)?;
    claims.areas.extend(
        tops.iter()
            .filter(|top| &top.kind == b"mdat")
            .map(IsoBox::range),
    );
    for top in &tops {
        match &top.kind {
            b"ftyp" | b"mdat" => {}
            b"free" | b"skip" => out[top.range()].fill(0),
            b"meta" => blank_meta(top, &mut out, &mut claims)?,
            _ => return Err(Invalid),
        }
    }
    claims.claimed.sort_by_key(|range| range.start);
    for area in claims.areas {
        let mut cursor = area.start;
        for range in &claims.claimed {
            let start = range.start.clamp(cursor, area.end);
            out[cursor..start].fill(0);
            cursor = cursor.max(range.end.min(area.end));
        }
        out[cursor..area.end].fill(0);
    }
    Ok(out)
}

fn blank_meta(meta: &IsoBox<'_>, out: &mut [u8], claims: &mut Claims) -> Result<(), Invalid> {
    let mut header = Reader::new(meta.body);
    if header.u8()? != 0 {
        return Err(Invalid);
    }
    header.take(3)?;
    let children = boxes(header.rest(), meta.start + 4)?;
    check_structure(&children, out)?;
    let find = |kind: &[u8; 4]| children.iter().find(|child| &child.kind == kind);
    let idat = find(b"idat").map(|idat| {
        claims.areas.push(idat.range());
        idat.start
    });
    let locations = match find(b"iloc") {
        Some(iloc) => locations(iloc.body)?,
        None => Vec::new(),
    };
    let items = match find(b"iinf") {
        Some(iinf) => items(iinf.body)?,
        None => Vec::new(),
    };
    claim_items(&items, &locations, idat, out, claims)
}

/// Rejects `meta` children outside the keep list, a non-image handler, an
/// external data reference or a user-description property; zeroes the
/// handler's free-text name.
fn check_structure(children: &[IsoBox<'_>], out: &mut [u8]) -> Result<(), Invalid> {
    for child in children {
        match &child.kind {
            b"hdlr" => {
                if child.body.len() < 25 || &child.body[8..12] != b"pict" {
                    return Err(Invalid);
                }
                out[child.start + 24..child.range().end].fill(0);
            }
            b"dinf" => self_contained(child.body)?,
            b"iprp" => {
                for container in boxes(child.body, child.start)? {
                    if &container.kind == b"ipco"
                        && boxes(container.body, container.start)?
                            .iter()
                            .any(|property| &property.kind == b"udes")
                    {
                        return Err(Invalid);
                    }
                }
            }
            kind if META_CHILDREN.contains(&kind) => {}
            _ => return Err(Invalid),
        }
    }
    Ok(())
}

/// Only declared items claim bytes. A metadata item must lie wholly in
/// `mdat`/`idat` and overlap no other, so blanking cannot rewrite the
/// structure it was read from or depend on item order.
fn claim_items(
    items: &[(u32, Option<Target>)],
    locations: &[(u32, Location)],
    idat: Option<usize>,
    out: &mut [u8],
    claims: &mut Claims,
) -> Result<(), Invalid> {
    let mut blanked: Vec<Range<usize>> = Vec::new();
    for &(id, target) in items {
        let mut found = false;
        for (_, location) in locations.iter().filter(|(item, _)| *item == id) {
            let ranges = file_ranges(location, idat, out.len())?;
            if let Some(target) = target {
                if !disjoint_payload(&ranges, &claims.areas, &blanked) {
                    return Err(Invalid);
                }
                blank(out, &ranges, target)?;
                blanked.extend(ranges.iter().cloned());
            }
            claims.claimed.extend(ranges);
            found = true;
        }
        if target.is_some() && !found {
            return Err(Invalid);
        }
    }
    Ok(())
}

fn disjoint_payload(
    ranges: &[Range<usize>],
    areas: &[Range<usize>],
    blanked: &[Range<usize>],
) -> bool {
    ranges.iter().all(|range| {
        areas
            .iter()
            .any(|area| area.start <= range.start && range.end <= area.end)
            && !blanked
                .iter()
                .any(|other| range.start < other.end && other.start < range.end)
    })
}

/// Data references may only point at this file: a `url ` entry with the
/// self-contained flag and no location string.
fn self_contained(dinf: &[u8]) -> Result<(), Invalid> {
    for dref in boxes(dinf, 0)? {
        let mut reader = Reader::new(dref.body);
        reader.take(8)?;
        if &dref.kind != b"dref" {
            return Err(Invalid);
        }
        for entry in boxes(reader.rest(), 0)? {
            if &entry.kind != b"url " || entry.body != [0, 0, 0, 1] {
                return Err(Invalid);
            }
        }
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

/// Classifies every item as image (`None`) or blankable metadata; anything
/// else rejects.
fn items(iinf: &[u8]) -> Result<Vec<(u32, Option<Target>)>, Invalid> {
    let mut reader = Reader::new(iinf);
    let count = match reader.u8()? {
        0 => 2,
        1 => 4,
        _ => return Err(Invalid),
    };
    reader.take(3 + count)?;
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
            b"Exif" => out.push((id, Some(Target::Exif))),
            b"mime" => {
                string(&mut entry)?;
                if string(&mut entry)? != b"application/rdf+xml" {
                    return Err(Invalid);
                }
                out.push((id, Some(Target::Xmp)));
            }
            kind if IMAGE_ITEMS.contains(&kind) => out.push((id, None)),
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

/// The file ranges an item's payload occupies. Data in another file or
/// built from other items (construction method 2) rejects.
fn file_ranges(
    location: &Location,
    idat: Option<usize>,
    file: usize,
) -> Result<Vec<Range<usize>>, Invalid> {
    let origin = match (location.data_reference, location.method) {
        (0, 0) => 0,
        (0, 1) => idat.ok_or(Invalid)?,
        _ => return Err(Invalid),
    };
    location
        .extents
        .iter()
        .map(|&(offset, length)| {
            let start = u64::try_from(origin)
                .ok()
                .and_then(|origin| origin.checked_add(location.base)?.checked_add(offset))
                .and_then(|start| usize::try_from(start).ok())
                .ok_or(Invalid)?;
            let end = usize::try_from(length)
                .ok()
                .filter(|&length| length > 0)
                .and_then(|length| start.checked_add(length))
                .filter(|&end| end <= file)
                .ok_or(Invalid)?;
            Ok(start..end)
        })
        .collect()
}

/// Overwrites one item's payload, which may span several extents, in place.
fn blank(out: &mut [u8], ranges: &[Range<usize>], target: Target) -> Result<(), Invalid> {
    let payload: Vec<u8> = ranges
        .iter()
        .flat_map(|range| &out[range.clone()])
        .copied()
        .collect();
    let blanked = match target {
        Target::Exif => blank_exif(&payload)?,
        Target::Xmp => blank_xmp(&payload),
    };
    let mut rest = blanked.as_slice();
    for range in ranges {
        let (head, tail) = rest.split_at(range.len());
        out[range.clone()].copy_from_slice(head);
        rest = tail;
    }
    Ok(())
}

/// Keeps the item's TIFF-header offset so it still points at the rebuilt
/// TIFF, which holds only the display tags. When they would not fit in place,
/// or the TIFF does not parse, it is empty rather than rejected: the item is
/// overwritten whole, so nothing unparsed survives, whereas the other walkers
/// copy the TIFF they rebuild from and must reject what they cannot read. The skipped prefix is zeroed
/// except a conventional `Exif\0\0`.
fn blank_exif(payload: &[u8]) -> Result<Vec<u8>, Invalid> {
    const HEADER: &[u8] = b"Exif\0\0";
    let skip = usize::try_from(Reader::new(payload).u32_be()?).map_err(|_| Invalid)?;
    let tiff = skip.checked_add(4).ok_or(Invalid)?;
    let room = payload
        .len()
        .checked_sub(tiff)
        .filter(|&room| room >= EMPTY_TIFF.len())
        .ok_or(Invalid)?;
    let rebuilt = display_only(&payload[tiff..])
        .ok()
        .flatten()
        .filter(|rebuilt| rebuilt.len() <= room)
        .unwrap_or_else(|| EMPTY_TIFF.to_vec());
    let mut out = vec![0; payload.len()];
    out[..4].copy_from_slice(&payload[..4]);
    if &payload[4..tiff] == HEADER {
        out[4..tiff].copy_from_slice(HEADER);
    }
    out[tiff..tiff + rebuilt.len()].copy_from_slice(&rebuilt);
    Ok(out)
}

/// Rewrites an XMP item as its gain-map properties when they fit in place,
/// otherwise as an empty packet, padded with spaces to the item's length.
fn blank_xmp(payload: &[u8]) -> Vec<u8> {
    let properties = gain_map_properties(payload);
    let mut out = Some(properties)
        .filter(|properties| !properties.is_empty())
        .map(|properties| properties.write(None))
        .filter(|packet| packet.len() <= payload.len())
        .or_else(|| (payload.len() >= XMP_PACKET.len()).then(|| XMP_PACKET.to_vec()))
        .unwrap_or_default();
    out.resize(payload.len(), b' ');
    out
}

#[cfg(test)]
mod tests {
    use super::super::exif::{EMPTY_TIFF, display_only, tests::tiff};
    use super::{Invalid, XMP_PACKET, blank_exif, blank_xmp, strip};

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
    fn rewrites_exif_and_xmp_in_place_and_leaves_images_alone() {
        let input = heif(&items(), &[bx(*b"colr", b"nclx")], b"");
        let out = strip(&input).unwrap();
        assert_eq!(out.len(), input.len());
        assert!(!out.windows(6).any(|w| w == b"secret"));
        let exif = exif_payload();
        let at = input.windows(exif.len()).position(|w| w == exif).unwrap();
        let display = display_only(&tiff(false, 6)).unwrap().unwrap();
        let mut blanked = [&[0, 0, 0, 6][..], b"Exif\0\0", &display].concat();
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
        assert_eq!(blank_xmp(b"<x/>"), b"    ");
        // Payloads that iloc places but iinf never declares are unclaimed.
        let undeclared = heif(&[infe(1, *b"hvc1", b"")], &[], b"");
        let out = strip(&undeclared).unwrap();
        assert!(!out.windows(6).any(|w| w == b"secret"));
        assert!(!out.windows(3).any(|w| w == b"Cam"));
        assert!(out.windows(4).any(|w| w == b"hevc"));
        assert_eq!(strip(&out), Ok(out));
        let no_meta = [
            bx(*b"ftyp", b"heic"),
            bx(*b"free", b"pad"),
            bx(*b"mdat", b"x"),
        ]
        .concat();
        let zeroed = [
            bx(*b"ftyp", b"heic"),
            bx(*b"free", b"\0\0\0"),
            bx(*b"mdat", b"\0"),
        ]
        .concat();
        assert_eq!(strip(&no_meta), Ok(zeroed));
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

    #[test]
    fn undeclared_meta_boxes_versions_and_external_data_reject() {
        let inner = |child: Vec<u8>| [bx(*b"ftyp", b"heic"), full(*b"meta", 0, &child)].concat();
        for input in [
            inner(bx(*b"xml ", b"<x:xmpmeta/>")),
            inner(full(*b"iinf", 2, &[0, 0, 0, 0])),
            [bx(*b"ftyp", b"heic"), full(*b"meta", 1, b"")].concat(),
        ] {
            assert_eq!(strip(&input), Err(Invalid));
        }
        let mut external = heif(&items(), &[], b"");
        let iloc = external.windows(4).position(|w| w == b"iloc").unwrap() + 4;
        external[iloc + 11] = 2;
        assert_eq!(strip(&external), Err(Invalid), "image data built elsewhere");
        let dref = |entry: Vec<u8>| {
            inner(bx(
                *b"dinf",
                &full(*b"dref", 0, &[&[0, 0, 0, 1][..], &entry].concat()),
            ))
        };
        let local = dref(bx(*b"url ", &[0, 0, 0, 1]));
        assert_eq!(strip(&local), Ok(local.clone()));
        let pict = |kind: &[u8; 4]| {
            inner(full(
                *b"hdlr",
                0,
                &[&[0; 4][..], kind, &[0; 12], b"named\0"].concat(),
            ))
        };
        let named = strip(&pict(b"pict")).unwrap();
        assert!(!named.windows(5).any(|w| w == b"named"));
        assert_eq!(strip(&named), Ok(named.clone()));
        for input in [
            dref(bx(*b"url ", &[0, 0, 0, 0])),
            dref(bx(*b"url ", b"\0\0\0\x01file:///home/secret")),
            dref(bx(*b"urn ", &[0, 0, 0, 1])),
            inner(bx(*b"dinf", &bx(*b"xxxx", &[0; 8]))),
            inner(bx(*b"dinf", &bx(*b"dref", b"\0"))),
            pict(b"vide"),
            inner(full(*b"hdlr", 0, b"short")),
        ] {
            assert_eq!(strip(&input), Err(Invalid));
        }
    }

    /// A metadata item that points into structure, or shares bytes with
    /// another, rejects.
    #[test]
    fn metadata_extents_must_be_disjoint_payload() {
        let valid = heif(&items(), &[], b"");
        let iloc = valid.windows(4).position(|w| w == b"iloc").unwrap() + 4;
        // Item 2's first Exif extent moved to offset 0 (into `ftyp`).
        let mut into_structure = valid.clone();
        into_structure[iloc + 40..iloc + 44].copy_from_slice(&0u32.to_be_bytes());
        // Item 3 (XMP) moved from `idat` onto item 2's first Exif extent.
        let mut shared = valid.clone();
        shared[iloc + 51] = 0;
        shared.copy_within(iloc + 40..iloc + 48, iloc + 60);
        for input in [into_structure, shared] {
            assert_eq!(strip(&input), Err(Invalid));
        }
    }

    #[test]
    fn gain_map_xmp_is_rewritten_in_place_when_it_fits() {
        let packet = br#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description xmlns:HDRGainMap="http://ns.apple.com/HDRGainMap/1.0/" xmlns:dc="http://purl.org/dc/elements/1.1/" HDRGainMap:HDRGainMapVersion="65536" dc:format="secret-secret-secret-secret-secret-secret-secret-secret-secret-secret-secret-secret-secret-secret-secret-secret-secret-secret"/></rdf:RDF></x:xmpmeta>"#;
        let out = blank_xmp(packet);
        assert_eq!(out.len(), packet.len());
        assert!(!out.windows(6).any(|w| w == b"secret"));
        assert!(out.windows(19).any(|w| w == b"HDRGainMapVersion=\""));
        assert_eq!(blank_xmp(&out), out);
        // Well-formed, but shorter than the canonical packet it would become.
        let cramped = br#"<rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description xmlns:H="http://ns.apple.com/HDRGainMap/1.0/" H:HDRGainMapVersion="1"/></rdf:RDF>"#;
        let out = blank_xmp(cramped);
        assert!(out.starts_with(XMP_PACKET) && out.len() == cramped.len());
    }

    #[test]
    fn display_exif_that_would_not_fit_is_emptied() {
        // XResolution and YResolution share one value, so the rebuilt TIFF,
        // which gives each its own, is 8 bytes longer than the original.
        let shared: &[u8] = b"MM\0*\0\0\0\x08\0\x02\
\x01\x1a\0\x05\0\0\0\x01\0\0\0\x26\x01\x1b\0\x05\0\0\0\x01\0\0\0\x26\0\0\0\0\0\0\0\x90\0\0\0\x01";
        assert!(display_only(shared).unwrap().unwrap().len() > shared.len());
        let payload = [&[0, 0, 0, 0][..], shared].concat();
        let mut expected = [&[0, 0, 0, 0][..], &EMPTY_TIFF].concat();
        expected.resize(payload.len(), 0);
        assert_eq!(blank_exif(&payload), Ok(expected));
    }

    #[test]
    fn exif_prefix_other_than_the_conventional_header_is_zeroed() {
        let payload = [&[0, 0, 0, 2, b'a', b'b'][..], &EMPTY_TIFF, b"tail"].concat();
        let mut expected = [&[0, 0, 0, 2, 0, 0][..], &EMPTY_TIFF].concat();
        expected.resize(payload.len(), 0);
        assert_eq!(blank_exif(&payload), Ok(expected));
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
