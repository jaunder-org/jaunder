//! TIFF structure shared by EXIF and the JPEG multi-picture index: a byte
//! order, a header pointing at IFD0, and IFDs of 12-byte entries whose values
//! sit inline or at an offset from the header.
use super::reader::{Invalid, Reader};

pub(super) const SHORT: u16 = 3;
pub(super) const LONG: u16 = 4;
pub(super) const RATIONAL: u16 = 5;
pub(super) const UNDEFINED: u16 = 7;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Order {
    Little,
    Big,
}

impl Order {
    pub(super) const fn mark(self) -> &'static [u8; 2] {
        match self {
            Self::Little => b"II",
            Self::Big => b"MM",
        }
    }

    pub(super) fn u16(self, bytes: [u8; 2]) -> u16 {
        match self {
            Self::Little => u16::from_le_bytes(bytes),
            Self::Big => u16::from_be_bytes(bytes),
        }
    }

    pub(super) fn u32(self, bytes: [u8; 4]) -> u32 {
        match self {
            Self::Little => u32::from_le_bytes(bytes),
            Self::Big => u32::from_be_bytes(bytes),
        }
    }

    pub(super) fn put16(self, value: u16) -> [u8; 2] {
        match self {
            Self::Little => value.to_le_bytes(),
            Self::Big => value.to_be_bytes(),
        }
    }

    pub(super) fn put32(self, value: u32) -> [u8; 4] {
        match self {
            Self::Little => value.to_le_bytes(),
            Self::Big => value.to_be_bytes(),
        }
    }

    /// A TIFF header whose IFD0 follows it directly, at offset 8.
    pub(super) fn header(self) -> Vec<u8> {
        [self.mark().as_slice(), &self.put16(42), &self.put32(8)].concat()
    }

    /// One IFD entry; `value` is the inline value or the offset of its data.
    pub(super) fn entry(self, tag: u16, kind: u16, count: u32, value: [u8; 4]) -> Vec<u8> {
        [
            self.put16(tag).as_slice(),
            &self.put16(kind),
            &self.put32(count),
            &value,
        ]
        .concat()
    }
}

#[derive(Debug, Clone, Copy)]
pub(super) struct Entry {
    pub(super) tag: u16,
    pub(super) kind: u16,
    pub(super) count: u32,
    value: [u8; 4],
}

impl Entry {
    /// The first SHORT of an inline value.
    pub(super) fn short(&self, order: Order) -> u16 {
        order.u16([self.value[0], self.value[1]])
    }

    /// The inline LONG, or the offset of an out-of-line value.
    pub(super) fn long(&self, order: Order) -> u32 {
        order.u32(self.value)
    }
}

/// A parsed TIFF header over the bytes its offsets address.
pub(super) struct Tiff<'a> {
    data: &'a [u8],
    pub(super) order: Order,
    pub(super) ifd0: usize,
}

impl<'a> Tiff<'a> {
    pub(super) fn parse(data: &'a [u8]) -> Result<Self, Invalid> {
        let mut header = Reader::new(data);
        let order = match &header.array::<2>()? {
            b"II" => Order::Little,
            b"MM" => Order::Big,
            _ => return Err(Invalid),
        };
        if order.u16(header.array()?) != 42 {
            return Err(Invalid);
        }
        let ifd0 = usize::try_from(order.u32(header.array()?)).map_err(|_| Invalid)?;
        Ok(Self { data, order, ifd0 })
    }

    /// The entries of the IFD at `offset`.
    pub(super) fn ifd(&self, offset: usize) -> Result<Vec<Entry>, Invalid> {
        let mut reader = Reader::new(self.data.get(offset..).ok_or(Invalid)?);
        let count = self.order.u16(reader.array()?);
        (0..count)
            .map(|_| {
                Ok(Entry {
                    tag: self.order.u16(reader.array()?),
                    kind: self.order.u16(reader.array()?),
                    count: self.order.u32(reader.array()?),
                    value: reader.array()?,
                })
            })
            .collect()
    }

    /// `length` bytes at `offset`, if the TIFF holds them.
    pub(super) fn bytes(&self, offset: u32, length: usize) -> Option<&'a [u8]> {
        let start = usize::try_from(offset).ok()?;
        self.data.get(start..start.checked_add(length)?)
    }
}
