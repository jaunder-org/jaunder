//! EXIF is rebuilt, not filtered: the output TIFF holds only IFD0 Orientation,
//! the one EXIF field a browser applies when rendering. Every other tag, IFD,
//! thumbnail and maker note is absent by construction.
use super::reader::{Invalid, Reader};

const ORIENTATION: u16 = 0x0112;
const SHORT: u16 = 3;

/// A big-endian TIFF with an empty IFD0, used where the payload cannot shrink.
pub(super) const EMPTY_TIFF: [u8; 14] = *b"MM\0*\0\0\0\x08\0\0\0\0\0\0";

#[derive(Clone, Copy)]
enum Order {
    Little,
    Big,
}

impl Order {
    fn u16(self, bytes: [u8; 2]) -> u16 {
        match self {
            Self::Little => u16::from_le_bytes(bytes),
            Self::Big => u16::from_be_bytes(bytes),
        }
    }

    fn u32(self, bytes: [u8; 4]) -> u32 {
        match self {
            Self::Little => u32::from_le_bytes(bytes),
            Self::Big => u32::from_be_bytes(bytes),
        }
    }

    fn put16(self, value: u16) -> [u8; 2] {
        match self {
            Self::Little => value.to_le_bytes(),
            Self::Big => value.to_be_bytes(),
        }
    }

    fn put32(self, value: u32) -> [u8; 4] {
        match self {
            Self::Little => value.to_le_bytes(),
            Self::Big => value.to_be_bytes(),
        }
    }
}

/// Rebuilds `tiff` as a TIFF holding only a valid IFD0 Orientation, in the
/// source byte order so the result is its own fixpoint. `None` means there is
/// no Orientation worth keeping and the caller drops the EXIF block entirely.
pub(super) fn orientation_only(tiff: &[u8]) -> Result<Option<Vec<u8>>, Invalid> {
    let mut header = Reader::new(tiff);
    let order = match &header.array::<2>()? {
        b"II" => Order::Little,
        b"MM" => Order::Big,
        _ => return Err(Invalid),
    };
    if order.u16(header.array()?) != 42 {
        return Err(Invalid);
    }
    let offset = usize::try_from(order.u32(header.array()?)).map_err(|_| Invalid)?;
    let mut ifd = Reader::new(tiff.get(offset..).ok_or(Invalid)?);
    let mut orientation = None;
    for _ in 0..order.u16(ifd.array()?) {
        let tag = order.u16(ifd.array()?);
        let kind = order.u16(ifd.array()?);
        let count = order.u32(ifd.array()?);
        let value = order.u16(ifd.array()?);
        ifd.take(2)?;
        if tag == ORIENTATION && kind == SHORT && count == 1 && (1..=8).contains(&value) {
            orientation = Some(value);
        }
    }
    Ok(orientation.map(|value| {
        let mut out = Vec::with_capacity(26);
        out.extend_from_slice(match order {
            Order::Little => b"II",
            Order::Big => b"MM",
        });
        out.extend_from_slice(&order.put16(42));
        out.extend_from_slice(&order.put32(8));
        out.extend_from_slice(&order.put16(1));
        out.extend_from_slice(&order.put16(ORIENTATION));
        out.extend_from_slice(&order.put16(SHORT));
        out.extend_from_slice(&order.put32(1));
        out.extend_from_slice(&order.put16(value));
        out.extend_from_slice(&[0, 0, 0, 0, 0, 0]);
        out
    }))
}

#[cfg(test)]
pub(super) mod tests {
    use super::{EMPTY_TIFF, Invalid, orientation_only};

    /// A TIFF with Make ("Cam") and Orientation in IFD0 plus a dangling IFD1 link.
    pub(crate) fn tiff(little: bool, orientation: u16) -> Vec<u8> {
        let put16 = |v: u16| {
            if little {
                v.to_le_bytes()
            } else {
                v.to_be_bytes()
            }
        };
        let put32 = |v: u32| {
            if little {
                v.to_le_bytes()
            } else {
                v.to_be_bytes()
            }
        };
        let mut out = Vec::new();
        out.extend_from_slice(if little { b"II" } else { b"MM" });
        out.extend_from_slice(&put16(42));
        out.extend_from_slice(&put32(8));
        out.extend_from_slice(&put16(2));
        out.extend_from_slice(&put16(0x010f));
        out.extend_from_slice(&put16(2));
        out.extend_from_slice(&put32(4));
        out.extend_from_slice(b"Cam\0");
        out.extend_from_slice(&put16(0x0112));
        out.extend_from_slice(&put16(3));
        out.extend_from_slice(&put32(1));
        out.extend_from_slice(&put16(orientation));
        out.extend_from_slice(&[0, 0]);
        out.extend_from_slice(&put32(40));
        out
    }

    #[test]
    fn keeps_only_orientation_in_the_source_byte_order() {
        for little in [true, false] {
            let rebuilt = orientation_only(&tiff(little, 6)).unwrap().unwrap();
            assert_eq!(rebuilt.len(), 26);
            assert!(!rebuilt.windows(3).any(|w| w == b"Cam"));
            assert_eq!(&rebuilt[..2], if little { b"II" } else { b"MM" });
            assert_eq!(orientation_only(&rebuilt), Ok(Some(rebuilt.clone())));
        }
    }

    #[test]
    fn absent_or_invalid_orientation_drops_the_block() {
        assert_eq!(orientation_only(&tiff(true, 0)), Ok(None));
        assert_eq!(orientation_only(&tiff(false, 9)), Ok(None));
        assert_eq!(orientation_only(&EMPTY_TIFF), Ok(None));
        let mut wrong_type = tiff(false, 6);
        wrong_type[25] = 4;
        assert_eq!(orientation_only(&wrong_type), Ok(None));
        let mut wrong_count = tiff(false, 6);
        wrong_count[29] = 2;
        assert_eq!(orientation_only(&wrong_count), Ok(None));
    }

    #[test]
    fn malformed_tiff_rejects() {
        assert_eq!(orientation_only(b"XX\0*\0\0\0\x08"), Err(Invalid));
        assert_eq!(orientation_only(b"MM\0+\0\0\0\x08"), Err(Invalid));
        assert_eq!(orientation_only(b"MM\0*\0\0\0\x40"), Err(Invalid));
        assert_eq!(orientation_only(b"MM\0*"), Err(Invalid));
        let whole = tiff(true, 6);
        assert_eq!(orientation_only(&whole[..20]), Err(Invalid));
    }
}
