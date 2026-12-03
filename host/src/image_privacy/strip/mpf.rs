//! The JPEG multi-picture index (CIPA DC-007): an APP2 `MPF` segment in the
//! primary image, holding a TIFF IFD whose `MPEntry` table gives each image's
//! size and its offset from that TIFF header. A browser finds a gain map only
//! through this index. The source index is read for its secondary images; the
//! output index is generated afresh with exactly two entries.
use super::tiff::{LONG, Order, Tiff, UNDEFINED};

pub(super) const MPF: &[u8] = b"MPF\0";

const VERSION: u16 = 0xB000;
const NUMBER_OF_IMAGES: u16 = 0xB001;
const ENTRIES: u16 = 0xB002;
const ENTRY_LENGTH: u32 = 16;
/// `MPImageType`: baseline MP primary image.
const PRIMARY_TYPE: u32 = 0x0003_0000;
/// IFD0 of the generated index: three entries and no next IFD.
const IFD_LENGTH: u32 = 2 + 3 * 12 + 4;

/// A secondary image: its size and its offset from the index's TIFF header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Secondary {
    pub(super) size: u32,
    pub(super) offset: u32,
}

/// The secondary images an index lists after the primary, or `None` when the
/// index cannot be read.
pub(super) fn secondaries(tiff: &[u8]) -> Option<Vec<Secondary>> {
    let tiff = Tiff::parse(tiff).ok()?;
    let entries = tiff.ifd(tiff.ifd0).ok()?;
    let table = entries
        .iter()
        .find(|entry| entry.tag == ENTRIES && entry.kind == UNDEFINED)?;
    let length = usize::try_from(table.count).ok()?;
    let bytes = tiff.bytes(table.long(tiff.order), length)?;
    let word = |chunk: &[u8], at: usize| {
        chunk
            .get(at..at + 4)
            .and_then(|word| word.try_into().ok())
            .map(|word| tiff.order.u32(word))
    };
    bytes
        .chunks_exact(16)
        .skip(1)
        .map(|chunk| {
            Some(Secondary {
                size: word(chunk, 4)?,
                offset: word(chunk, 8)?,
            })
        })
        .collect()
}

/// A big-endian index of the primary (`primary` bytes at its start) and one
/// gain map (`gain_map` bytes at `offset` from this index's TIFF header),
/// including the `MPF` signature. Its length does not depend on the values.
pub(super) fn gain_map_index(primary: u32, gain_map: u32, offset: u32) -> Vec<u8> {
    let order = Order::Big;
    let entry = |kind: u32, size: u32, offset: u32| {
        [
            order.put32(kind),
            order.put32(size),
            order.put32(offset),
            [0; 4],
        ]
        .concat()
    };
    [
        MPF.to_vec(),
        order.header(),
        order.put16(3).to_vec(),
        order.entry(VERSION, UNDEFINED, 4, *b"0100"),
        order.entry(NUMBER_OF_IMAGES, LONG, 1, order.put32(2)),
        order.entry(
            ENTRIES,
            UNDEFINED,
            2 * ENTRY_LENGTH,
            order.put32(8 + IFD_LENGTH),
        ),
        [0; 4].to_vec(),
        entry(PRIMARY_TYPE, primary, 0),
        entry(0, gain_map, offset),
    ]
    .concat()
}

/// Where the TIFF header sits inside an index segment: after the marker,
/// the length and the signature.
pub(super) const MPF_HEADER_OFFSET: usize = 2 + 2 + MPF.len();

#[cfg(test)]
mod tests {
    use super::{Secondary, gain_map_index, secondaries};

    #[test]
    fn a_generated_index_reads_back_its_gain_map() {
        let generated = gain_map_index(100, 50, 92);
        assert_eq!(generated.len(), 86);
        assert_eq!(
            secondaries(&generated[4..]),
            Some(vec![Secondary {
                size: 50,
                offset: 92
            }])
        );
        assert_eq!(gain_map_index(1, 2, 3).len(), generated.len());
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
