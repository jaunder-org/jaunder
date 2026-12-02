//! GIF keeps palettes, frames, graphic controls (delay, disposal,
//! transparency), the loop-count application extensions and an embedded ICC
//! profile. Comment, plain-text and every other application extension are
//! dropped, and output ends at the trailer.
use super::reader::{Invalid, Reader};

const APPLICATIONS: [&[u8; 11]; 3] = [b"NETSCAPE2.0", b"ANIMEXTS1.0", b"ICCRGBG1012"];

pub(super) fn strip(input: &[u8]) -> Result<Vec<u8>, Invalid> {
    let mut reader = Reader::new(input);
    let header = reader.take(13)?;
    if !matches!(&header[..6], b"GIF87a" | b"GIF89a") {
        return Err(Invalid);
    }
    let mut out = header.to_vec();
    out.extend_from_slice(reader.take(color_table(header[10]))?);
    loop {
        let start = reader.position();
        match reader.u8()? {
            0x3B => {
                out.push(0x3B);
                return Ok(out);
            }
            0x2C => {
                let descriptor = reader.take(9)?;
                reader.take(color_table(descriptor[8]))?;
                reader.u8()?;
                sub_blocks(&mut reader)?;
            }
            0x21 => {
                let label = reader.u8()?;
                let first = sub_blocks(&mut reader)?;
                let kept = label == 0xF9
                    || (label == 0xFF && APPLICATIONS.iter().any(|name| first == name.as_slice()));
                if !kept {
                    continue;
                }
            }
            _ => return Err(Invalid),
        }
        out.extend_from_slice(&input[start..reader.position()]);
    }
}

/// Size in bytes of the colour table a packed field declares, if any.
fn color_table(packed: u8) -> usize {
    if packed & 0x80 == 0 {
        0
    } else {
        3 << ((packed & 7) + 1)
    }
}

/// Skips a run of length-prefixed sub-blocks through its zero terminator,
/// returning the first block's payload (an application identifier).
fn sub_blocks<'a>(reader: &mut Reader<'a>) -> Result<&'a [u8], Invalid> {
    let mut first = None;
    loop {
        let length = usize::from(reader.u8()?);
        if length == 0 {
            return Ok(first.unwrap_or_default());
        }
        let block = reader.take(length)?;
        first.get_or_insert(block);
    }
}

#[cfg(test)]
mod tests {
    use super::{Invalid, strip};

    const SCREEN: &[u8] = b"GIF89a\x02\0\x02\0\x80\0\0";
    const PALETTE: &[u8] = &[0, 0, 0, 255, 255, 255];
    const FRAME: &[u8] = b"\x2c\0\0\0\0\x02\0\x02\0\x80\x01\x02\x03\x04\x05\x06\x02\x02\x44\x01\0";
    const CONTROL: &[u8] = b"\x21\xf9\x04\x05\x0a\0\x00\0";
    const LOOP: &[u8] = b"\x21\xff\x0bNETSCAPE2.0\x03\x01\x02\0\0";

    #[test]
    fn keeps_frames_controls_and_loop_and_drops_comments_and_foreign_extensions() {
        let input = [
            SCREEN,
            PALETTE,
            LOOP,
            b"\x21\xfe\x06secret\0",
            b"\x21\xff\x0bXMP DataXMP\x04<x/>\0",
            b"\x21\x01\x0c\0\0\0\0\0\0\0\0\0\0\0\0\x04text\0",
            CONTROL,
            FRAME,
            b"\x3btrailing",
        ]
        .concat();
        let out = strip(&input).unwrap();
        assert_eq!(
            out,
            [SCREEN, PALETTE, LOOP, CONTROL, FRAME, b"\x3b"].concat()
        );
        assert_eq!(strip(&out), Ok(out));
    }

    #[test]
    fn malformed_gif_rejects() {
        let cases = [
            b"GIF90a\x02\0\x02\0\0\0\0\x3b".to_vec(),
            [SCREEN, &PALETTE[..3]].concat(),
            [SCREEN, PALETTE, b"\x00"].concat(),
            [SCREEN, PALETTE, &FRAME[..12]].concat(),
            [SCREEN, PALETTE, b"\x21\xfe\x06sec"].concat(),
            [SCREEN, PALETTE, FRAME].concat(),
        ];
        for input in cases {
            assert_eq!(strip(&input), Err(Invalid), "{input:x?}");
        }
    }
}
