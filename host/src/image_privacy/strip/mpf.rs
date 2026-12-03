//! The JPEG multi-picture index (CIPA DC-007): an APP2 `MPF` segment in the
//! primary image, holding a TIFF IFD whose `MPEntry` table gives each image's
//! size and its offset from that TIFF header. A browser finds a gain map only
//! through this index. The source index is read for its secondary images; the
//! output index is generated afresh with exactly two entries, and this module
//! alone knows the segment's layout.
use super::reader::Invalid;
use super::tiff::{LONG, Order, Tiff, UNDEFINED};

const SIGNATURE: &[u8] = b"MPF\0";
const VERSION: u16 = 0xB000;
const NUMBER_OF_IMAGES: u16 = 0xB001;
const ENTRIES: u16 = 0xB002;
const ENTRY_LENGTH: usize = 16;
/// `MPImageType`: baseline MP primary image.
const PRIMARY_TYPE: u32 = 0x0003_0000;
/// The generated IFD0 holds version, image count and entry table.
const IFD_ENTRIES: usize = 3;
const IFD_LENGTH: usize = 2 + 12 * IFD_ENTRIES + 4;
/// Marker and length precede the payload; the signature precedes the TIFF.
const HEADER_OFFSET: usize = 2 + 2 + SIGNATURE.len();
/// A generated index segment: header, TIFF header, IFD0 and two entries.
pub(super) const INDEX_LENGTH: usize = HEADER_OFFSET + 8 + IFD_LENGTH + 2 * ENTRY_LENGTH;

/// A secondary image: its size and its offset from the index's TIFF header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Secondary {
    pub(super) size: u32,
    pub(super) offset: u32,
}

/// The source index in an APP2 payload found at file position `payload_at`:
/// its TIFF header's file position and the TIFF bytes.
pub(super) fn index_source(payload: &[u8], payload_at: usize) -> Option<(usize, &[u8])> {
    let tiff = payload.strip_prefix(SIGNATURE)?;
    Some((payload_at + SIGNATURE.len(), tiff))
}

/// The secondary images an index lists after the primary, or `None` when the
/// index cannot be read.
pub(super) fn secondaries(tiff: &[u8]) -> Option<Vec<Secondary>> {
    let tiff = Tiff::parse(tiff).ok()?;
    let entries = tiff.ifd(tiff.ifd0).ok()?;
    let table = entries
        .iter()
        .find(|entry| entry.tag == ENTRIES && entry.kind == UNDEFINED)?;
    let bytes = tiff.bytes(table.long(tiff.order), usize::try_from(table.count).ok()?)?;
    bytes
        .chunks_exact(ENTRY_LENGTH)
        .skip(1)
        .map(|entry| {
            Some(Secondary {
                size: tiff.order.u32_at(entry, 4)?,
                offset: tiff.order.u32_at(entry, 8)?,
            })
        })
        .collect()
}

/// The index segment for a primary of `primary` bytes whose index segment
/// starts at `at`, pointing at a gain map of `gain_map` bytes appended
/// directly after the primary. It is always `INDEX_LENGTH` bytes long.
pub(super) fn index_segment(
    at: usize,
    primary: usize,
    gain_map: usize,
) -> Result<Vec<u8>, Invalid> {
    let order = Order::Big;
    let value = |n: usize| {
        u32::try_from(n)
            .map(|n| order.put32(n))
            .map_err(|_| Invalid)
    };
    let offset = primary.checked_sub(at + HEADER_OFFSET).ok_or(Invalid)?;
    let table_length = u32::try_from(2 * ENTRY_LENGTH).map_err(|_| Invalid)?;
    Ok([
        [0xFF, 0xE2].as_slice(),
        &u16::try_from(INDEX_LENGTH - 2)
            .map_err(|_| Invalid)?
            .to_be_bytes(),
        SIGNATURE,
        &order.header(),
        &order.put16(u16::try_from(IFD_ENTRIES).map_err(|_| Invalid)?),
        &order.entry(VERSION, UNDEFINED, 4, *b"0100"),
        &order.entry(NUMBER_OF_IMAGES, LONG, 1, order.put32(2)),
        &order.entry(ENTRIES, UNDEFINED, table_length, value(8 + IFD_LENGTH)?),
        &[0; 4],
        // Primary: type, size, offset 0, no dependent images.
        &order.put32(PRIMARY_TYPE),
        &value(primary)?,
        &[0; 8],
        // Gain map: no type flags, size, offset, no dependent images.
        &[0; 4],
        &value(gain_map)?,
        &value(offset)?,
        &[0; 4],
    ]
    .concat())
}

#[cfg(test)]
mod tests {
    use super::{INDEX_LENGTH, Secondary, index_segment, index_source, secondaries};

    #[test]
    fn a_generated_index_reads_back_its_gain_map() {
        let generated = index_segment(2, 100, 50).unwrap();
        assert_eq!(generated.len(), INDEX_LENGTH);
        let (header, tiff) = index_source(&generated[4..], 6).unwrap();
        assert_eq!(header, 10);
        assert_eq!(
            secondaries(tiff),
            Some(vec![Secondary {
                size: 50,
                offset: 90
            }])
        );
        assert!(index_segment(100, 50, 1).is_err());
        assert_eq!(index_source(b"Exif", 0), None);
    }

    #[test]
    fn reads_little_endian_indexes_and_rejects_unreadable_ones() {
        let mut little =
            b"II*\0\x08\0\0\0\x01\0\x02\xb0\x07\0\x20\0\0\0\x1a\0\0\0\0\0\0\0".to_vec();
        little.extend_from_slice(&[0; 16]);
        little.extend_from_slice(&[0, 0, 0, 0, 7, 0, 0, 0, 9, 0, 0, 0, 0, 0, 0, 0]);
        assert_eq!(
            secondaries(&little),
            Some(vec![Secondary { size: 7, offset: 9 }])
        );
        assert_eq!(secondaries(b"MM\0*\0\0\0\x08\0\0\0\0\0\0"), None);
        assert_eq!(
            secondaries(b"MM\0*\0\0\0\x08\0\x01\xb0\x02\0\x07\0\0\0\x20\0\0\x01\0"),
            None
        );
        assert_eq!(secondaries(b"XX"), None);
    }
}
