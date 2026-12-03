//! GIF keeps palettes, frames, graphic controls (delay, disposal,
//! transparency), the loop-count application extensions and an embedded ICC
//! profile. Kept extensions are rebuilt with only the sub-blocks they define,
//! so trailing sub-blocks cannot smuggle data. Comment, plain-text and every
//! other application extension are dropped, and output ends at the trailer.
use super::reader::{Invalid, Reader};

const LOOPS: [&[u8; 11]; 2] = [b"NETSCAPE2.0", b"ANIMEXTS1.0"];
const ICC: &[u8; 11] = b"ICCRGBG1012";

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
                out.extend_from_slice(&input[start..reader.position()]);
            }
            0x21 => {
                let label = reader.u8()?;
                let blocks = sub_blocks(&mut reader)?;
                // A graphic control is one 4-byte block; a loop extension is
                // its identifier plus one 3-byte data block; an ICC profile
                // spans many.
                let kept = match (label, blocks.first()) {
                    (0xF9, Some(control)) if control.len() == 4 => 1,
                    (0xFF, Some(&id)) if id == ICC => blocks.len(),
                    (0xFF, Some(&id)) if LOOPS.iter().any(|name| id == *name) => {
                        if blocks.get(1).map(|data| data.len()) != Some(3) {
                            return Err(Invalid);
                        }
                        2
                    }
                    (0xF9, _) => return Err(Invalid),
                    _ => continue,
                };
                out.extend_from_slice(&[0x21, label]);
                for block in &blocks[..kept] {
                    out.push(u8::try_from(block.len()).map_err(|_| Invalid)?);
                    out.extend_from_slice(block);
                }
                out.push(0);
            }
            _ => return Err(Invalid),
        }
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

/// Reads a run of length-prefixed sub-blocks through its zero terminator.
fn sub_blocks<'a>(reader: &mut Reader<'a>) -> Result<Vec<&'a [u8]>, Invalid> {
    let mut blocks = Vec::new();
    loop {
        let length = usize::from(reader.u8()?);
        if length == 0 {
            return Ok(blocks);
        }
        blocks.push(reader.take(length)?);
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
            b"\x21\xf9\x04\x05\x0a\0\x00\x06hidden\0",
            b"\x21\xff\x0bNETSCAPE2.0\x03\x01\x02\0\x06hidden\0",
            b"\x21\xff\x0bICCRGBG1012\x03icc\x03icc\0",
            b"\x21\x01\x0c\0\0\0\0\0\0\0\0\0\0\0\0\x04text\0",
            CONTROL,
            FRAME,
            b"\x3btrailing",
        ]
        .concat();
        let out = strip(&input).unwrap();
        assert_eq!(
            out,
            [
                SCREEN,
                PALETTE,
                LOOP,
                CONTROL,
                LOOP,
                b"\x21\xff\x0bICCRGBG1012\x03icc\x03icc\0",
                CONTROL,
                FRAME,
                b"\x3b"
            ]
            .concat()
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
            [SCREEN, PALETTE, b"\x21\xf9\x05\x05\x0a\0\0\0\0"].concat(),
            [
                SCREEN,
                PALETTE,
                b"\x21\xff\x0bNETSCAPE2.0\x04\x01\x02\0\0\0",
            ]
            .concat(),
            [SCREEN, PALETTE, FRAME].concat(),
        ];
        for input in cases {
            assert_eq!(strip(&input), Err(Invalid), "{input:x?}");
        }
    }
}
