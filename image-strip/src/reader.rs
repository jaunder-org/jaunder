//! Bounds-checked big/little-endian reads shared by every walker. Each read
//! either yields exactly the bytes asked for or `Invalid`, so walkers fail
//! closed on truncation without their own length arithmetic.

/// The input is not a well-formed instance of its detected container. It
/// carries no input bytes, so it can cross the worker boundary unredacted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Invalid;

pub(super) struct Reader<'a> {
    data: &'a [u8],
    position: usize,
}

impl<'a> Reader<'a> {
    pub(super) const fn new(data: &'a [u8]) -> Self {
        Self { data, position: 0 }
    }

    pub(super) const fn position(&self) -> usize {
        self.position
    }

    pub(super) fn is_empty(&self) -> bool {
        self.position >= self.data.len()
    }

    pub(super) fn rest(&self) -> &'a [u8] {
        self.data.get(self.position..).unwrap_or_default()
    }

    pub(super) fn take(&mut self, length: usize) -> Result<&'a [u8], Invalid> {
        let end = self.position.checked_add(length).ok_or(Invalid)?;
        let bytes = self.data.get(self.position..end).ok_or(Invalid)?;
        self.position = end;
        Ok(bytes)
    }

    pub(super) fn array<const N: usize>(&mut self) -> Result<[u8; N], Invalid> {
        let mut array = [0; N];
        array.copy_from_slice(self.take(N)?);
        Ok(array)
    }

    pub(super) fn u8(&mut self) -> Result<u8, Invalid> {
        Ok(self.array::<1>()?[0])
    }

    pub(super) fn u16_be(&mut self) -> Result<u16, Invalid> {
        Ok(u16::from_be_bytes(self.array()?))
    }

    pub(super) fn u32_be(&mut self) -> Result<u32, Invalid> {
        Ok(u32::from_be_bytes(self.array()?))
    }

    pub(super) fn u64_be(&mut self) -> Result<u64, Invalid> {
        Ok(u64::from_be_bytes(self.array()?))
    }

    pub(super) fn u32_le(&mut self) -> Result<u32, Invalid> {
        Ok(u32::from_le_bytes(self.array()?))
    }

    /// Reads a length that must address memory on this platform.
    pub(super) fn length_be(&mut self) -> Result<usize, Invalid> {
        usize::try_from(self.u32_be()?).map_err(|_| Invalid)
    }

    pub(super) fn length_le(&mut self) -> Result<usize, Invalid> {
        usize::try_from(self.u32_le()?).map_err(|_| Invalid)
    }
}

#[cfg(test)]
mod tests {
    use super::{Invalid, Reader};

    #[test]
    fn reads_are_exact_and_fail_closed_on_truncation() {
        let mut reader = Reader::new(&[1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16]);
        assert_eq!(reader.u8(), Ok(1));
        assert_eq!(reader.u16_be(), Ok(0x0203));
        assert_eq!(reader.u32_le(), Ok(0x0706_0504));
        assert_eq!(reader.position(), 7);
        assert_eq!(reader.u64_be(), Ok(0x0809_0a0b_0c0d_0e0f));
        assert_eq!(reader.rest(), &[16]);
        assert!(!reader.is_empty());
        assert_eq!(reader.u16_be(), Err(Invalid));
        assert_eq!(reader.take(usize::MAX), Err(Invalid));
        assert_eq!(reader.take(1), Ok(&[16][..]));
        assert!(reader.is_empty());
        assert_eq!(reader.rest(), &[] as &[u8]);
    }

    #[test]
    fn lengths_decode_in_both_byte_orders() {
        assert_eq!(Reader::new(&[0, 0, 1, 0]).length_be(), Ok(256));
        assert_eq!(Reader::new(&[0, 1, 0, 0]).length_le(), Ok(256));
        assert_eq!(Reader::new(&[0, 1]).length_le(), Err(Invalid));
        assert_eq!(Reader::new(&[0, 1]).length_be(), Err(Invalid));
        assert_eq!(Reader::new(&[0, 1, 2]).u32_be(), Err(Invalid));
    }
}
