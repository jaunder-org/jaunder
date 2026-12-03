//! EXIF is rebuilt, not filtered: the output TIFF holds only the tags a browser
//! uses to display the image. IFD0 Orientation rotates it. The density tags,
//! resolution and unit in IFD0 plus pixel dimensions in the Exif IFD, set its
//! natural display size. Every other tag, IFD, thumbnail and maker note is
//! absent by construction.
use super::reader::Invalid;
use super::tiff::{Entry, LONG, Order, RATIONAL, SHORT, Tiff};

const ORIENTATION: u16 = 0x0112;
const X_RESOLUTION: u16 = 0x011A;
const Y_RESOLUTION: u16 = 0x011B;
const RESOLUTION_UNIT: u16 = 0x0128;
const EXIF_IFD: u16 = 0x8769;
const PIXEL_X: u16 = 0xA002;
const PIXEL_Y: u16 = 0xA003;

/// A big-endian TIFF with an empty IFD0, used where the payload cannot shrink.
pub(super) const EMPTY_TIFF: [u8; 14] = *b"MM\0*\0\0\0\x08\0\0\0\0\0\0";

/// The display tags found, each kept only when its value is usable.
#[derive(Default)]
struct Display {
    orientation: Option<u16>,
    x_resolution: Option<[u8; 8]>,
    y_resolution: Option<[u8; 8]>,
    unit: Option<u16>,
    pixel_x: Option<u32>,
    pixel_y: Option<u32>,
}

/// Rebuilds `tiff` holding only its display tags, in the source byte order so
/// the result is its own fixpoint. `None` means there is nothing worth keeping
/// and the caller drops the EXIF block entirely. A malformed header or IFD0
/// rejects; an unreadable value or Exif IFD only loses that tag.
pub(super) fn display_only(tiff: &[u8]) -> Result<Option<Vec<u8>>, Invalid> {
    let tiff = Tiff::parse(tiff)?;
    let order = tiff.order;
    let mut display = Display::default();
    for entry in tiff.ifd(tiff.ifd0)? {
        match (entry.tag, entry.kind, entry.count) {
            (ORIENTATION, SHORT, 1) => {
                display.orientation = Some(entry.short(order)).filter(|v| (1..=8).contains(v));
            }
            (X_RESOLUTION, RATIONAL, 1) => display.x_resolution = rational(&tiff, &entry),
            (Y_RESOLUTION, RATIONAL, 1) => display.y_resolution = rational(&tiff, &entry),
            (RESOLUTION_UNIT, SHORT, 1) => {
                display.unit = Some(entry.short(order)).filter(|v| (1..=3).contains(v));
            }
            (EXIF_IFD, LONG, 1) => {
                let exif = usize::try_from(entry.long(order)).ok();
                for entry in exif.and_then(|at| tiff.ifd(at).ok()).unwrap_or_default() {
                    match entry.tag {
                        PIXEL_X => display.pixel_x = dimension(order, &entry),
                        PIXEL_Y => display.pixel_y = dimension(order, &entry),
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }
    Ok(display.write(order))
}

/// A non-zero RATIONAL's 8 value bytes, copied verbatim in the source order.
fn rational(tiff: &Tiff<'_>, entry: &Entry) -> Option<[u8; 8]> {
    let bytes: [u8; 8] = tiff.bytes(entry.long(tiff.order), 8)?.try_into().ok()?;
    let part = |at: usize| {
        tiff.order
            .u32([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])
    };
    (part(0) != 0 && part(4) != 0).then_some(bytes)
}

fn dimension(order: Order, entry: &Entry) -> Option<u32> {
    let value = match (entry.kind, entry.count) {
        (SHORT, 1) => u32::from(entry.short(order)),
        (LONG, 1) => entry.long(order),
        _ => return None,
    };
    (value != 0).then_some(value)
}

impl Display {
    /// IFD0 at 8, then the Exif IFD, then the two RATIONAL values.
    fn write(&self, order: Order) -> Option<Vec<u8>> {
        let pixels = u16::from(self.pixel_x.is_some()) + u16::from(self.pixel_y.is_some());
        let ifd0 = u16::from(self.orientation.is_some())
            + u16::from(self.x_resolution.is_some())
            + u16::from(self.y_resolution.is_some())
            + u16::from(self.unit.is_some())
            + u16::from(pixels > 0);
        if ifd0 == 0 {
            return None;
        }
        let ifd_length = |count: u16| 6 + 12 * u32::from(count);
        let exif_at = 8 + ifd_length(ifd0);
        let mut data_at = exif_at + if pixels > 0 { ifd_length(pixels) } else { 0 };
        let short = |value: u16| {
            let [high, low] = order.put16(value);
            [high, low, 0, 0]
        };
        let mut out = order.header();
        out.extend_from_slice(&order.put16(ifd0));
        if let Some(orientation) = self.orientation {
            out.extend(order.entry(ORIENTATION, SHORT, 1, short(orientation)));
        }
        for (tag, value) in [
            (X_RESOLUTION, self.x_resolution),
            (Y_RESOLUTION, self.y_resolution),
        ] {
            if value.is_some() {
                out.extend(order.entry(tag, RATIONAL, 1, order.put32(data_at)));
                data_at += 8;
            }
        }
        if let Some(unit) = self.unit {
            out.extend(order.entry(RESOLUTION_UNIT, SHORT, 1, short(unit)));
        }
        if pixels > 0 {
            out.extend(order.entry(EXIF_IFD, LONG, 1, order.put32(exif_at)));
        }
        out.extend_from_slice(&[0; 4]);
        if pixels > 0 {
            out.extend_from_slice(&order.put16(pixels));
            for (tag, value) in [(PIXEL_X, self.pixel_x), (PIXEL_Y, self.pixel_y)] {
                if let Some(value) = value {
                    out.extend(order.entry(tag, LONG, 1, order.put32(value)));
                }
            }
            out.extend_from_slice(&[0; 4]);
        }
        for value in [self.x_resolution, self.y_resolution].into_iter().flatten() {
            out.extend_from_slice(&value);
        }
        Some(out)
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::super::tiff::Order;
    use super::{EMPTY_TIFF, Invalid, display_only};

    fn order(little: bool) -> Order {
        if little { Order::Little } else { Order::Big }
    }

    /// A TIFF with Make ("Cam") and Orientation in IFD0 plus a dangling IFD1 link.
    pub(crate) fn tiff(little: bool, orientation: u16) -> Vec<u8> {
        let order = order(little);
        [
            order.header(),
            order.put16(2).to_vec(),
            order.entry(0x010f, 2, 4, *b"Cam\0"),
            order.entry(
                0x0112,
                3,
                1,
                [order.put16(orientation), [0, 0]]
                    .concat()
                    .try_into()
                    .unwrap(),
            ),
            order.put32(40).to_vec(),
        ]
        .concat()
    }

    /// IFD0: Make, `XResolution`/`YResolution` 144/1, `ResolutionUnit` inch and the
    /// Exif IFD link; Exif IFD: `DateTimeOriginal`, `PixelXDimension` as SHORT and
    /// `PixelYDimension` as LONG.
    pub(crate) fn density_tiff(little: bool) -> Vec<u8> {
        let order = order(little);
        let rational = [order.put32(144), order.put32(1)].concat();
        [
            order.header(),
            order.put16(5).to_vec(),
            order.entry(0x010f, 2, 4, *b"Cam\0"),
            order.entry(0x011a, 5, 1, order.put32(116)),
            order.entry(0x011b, 5, 1, order.put32(124)),
            order.entry(
                0x0128,
                3,
                1,
                [order.put16(2), [0, 0]].concat().try_into().unwrap(),
            ),
            order.entry(0x8769, 4, 1, order.put32(74)),
            order.put32(0).to_vec(),
            order.put16(3).to_vec(),
            order.entry(0x9003, 2, 4, *b"Day\0"),
            order.entry(
                0xa002,
                3,
                1,
                [order.put16(64), [0, 0]].concat().try_into().unwrap(),
            ),
            order.entry(0xa003, 4, 1, order.put32(48)),
            order.put32(0).to_vec(),
            rational.clone(),
            rational,
        ]
        .concat()
    }

    fn contains(haystack: &[u8], needle: &[u8]) -> bool {
        haystack.windows(needle.len()).any(|w| w == needle)
    }

    #[test]
    fn keeps_only_orientation_in_the_source_byte_order() {
        for little in [true, false] {
            let rebuilt = display_only(&tiff(little, 6)).unwrap().unwrap();
            assert_eq!(rebuilt.len(), 26);
            assert!(!contains(&rebuilt, b"Cam"));
            assert_eq!(&rebuilt[..2], if little { b"II" } else { b"MM" });
            assert_eq!(display_only(&rebuilt), Ok(Some(rebuilt.clone())));
        }
    }

    #[test]
    fn keeps_density_tags_and_drops_the_rest() {
        let expected = b"MM\0*\0\0\0\x08\0\x04\
\x01\x1a\0\x05\0\0\0\x01\0\0\0\x5c\
\x01\x1b\0\x05\0\0\0\x01\0\0\0\x64\
\x01\x28\0\x03\0\0\0\x01\0\x02\0\0\
\x87\x69\0\x04\0\0\0\x01\0\0\0\x3e\0\0\0\0\
\0\x02\
\xa0\x02\0\x04\0\0\0\x01\0\0\0\x40\
\xa0\x03\0\x04\0\0\0\x01\0\0\0\x30\0\0\0\0\
\0\0\0\x90\0\0\0\x01\0\0\0\x90\0\0\0\x01";
        assert_eq!(
            display_only(&density_tiff(false)),
            Ok(Some(expected.to_vec()))
        );
        for little in [true, false] {
            let rebuilt = display_only(&density_tiff(little)).unwrap().unwrap();
            assert!(!contains(&rebuilt, b"Cam") && !contains(&rebuilt, b"Day"));
            assert_eq!(display_only(&rebuilt), Ok(Some(rebuilt.clone())));
        }
    }

    #[test]
    fn unusable_values_lose_only_their_tag() {
        let mut zero_resolution = density_tiff(false);
        zero_resolution[116..120].fill(0);
        let rebuilt = display_only(&zero_resolution).unwrap().unwrap();
        assert_eq!(&rebuilt[8..10], &[0, 3]);
        let mut dangling = density_tiff(false);
        dangling[66..70].copy_from_slice(&[0, 0, 0x40, 0]);
        let rebuilt = display_only(&dangling).unwrap().unwrap();
        assert_eq!(&rebuilt[8..10], &[0, 3]);
        let mut wrong_dimension = density_tiff(false);
        wrong_dimension[91] = 2;
        let rebuilt = display_only(&wrong_dimension).unwrap().unwrap();
        assert!(!contains(&rebuilt, &[0xa0, 0x02]));
    }

    #[test]
    fn absent_or_invalid_orientation_drops_the_block() {
        assert_eq!(display_only(&tiff(true, 0)), Ok(None));
        assert_eq!(display_only(&tiff(false, 9)), Ok(None));
        assert_eq!(display_only(&EMPTY_TIFF), Ok(None));
        let mut wrong_type = tiff(false, 6);
        wrong_type[25] = 4;
        assert_eq!(display_only(&wrong_type), Ok(None));
        let mut wrong_count = tiff(false, 6);
        wrong_count[29] = 2;
        assert_eq!(display_only(&wrong_count), Ok(None));
    }

    #[test]
    fn malformed_tiff_rejects() {
        assert_eq!(display_only(b"XX\0*\0\0\0\x08"), Err(Invalid));
        assert_eq!(display_only(b"MM\0+\0\0\0\x08"), Err(Invalid));
        assert_eq!(display_only(b"MM\0*\0\0\0\x40"), Err(Invalid));
        assert_eq!(display_only(b"MM\0*"), Err(Invalid));
        let whole = tiff(true, 6);
        assert_eq!(display_only(&whole[..20]), Err(Invalid));
    }
}
