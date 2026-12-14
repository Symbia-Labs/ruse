//! Aligns the string pool in a 64-bit Mach-O's LINKEDIT to 8 bytes.
//!
//! dyld in macOS 27 refuses to load an image whose symbol string pool does not start on an 8-byte boundary
//! ("mis-aligned LINKEDIT string pool"). The Xcode 27 linker writes the 4-byte indirect symbol table right
//! before the string pool without padding, so a library with an odd number of indirect symbols comes out
//! misaligned. It loads on macOS 26 and fails on 27. The fix inserts the missing padding before the pool and
//! moves every LINKEDIT offset at or after it. The file must not carry a code signature, because the
//! signature covers the bytes that move: remove it first and sign again afterwards.

const MH_MAGIC_64: u32 = 0xFEED_FACF;
const LC_SEGMENT_64: u32 = 0x19;
const LC_SYMTAB: u32 = 0x2;
const LC_DYSYMTAB: u32 = 0xB;
const LC_CODE_SIGNATURE: u32 = 0x1D;
/// Load commands that are a linkedit_data_command: dataoff and datasize after cmd and cmdsize.
const LINKEDIT_DATA: [u32; 8] = [
    0x1D,        // LC_CODE_SIGNATURE
    0x1E,        // LC_SEGMENT_SPLIT_INFO
    0x26,        // LC_FUNCTION_STARTS
    0x29,        // LC_DATA_IN_CODE
    0x2B,        // LC_DYLIB_CODE_SIGN_DRS
    0x2E,        // LC_LINKER_OPTIMIZATION_HINT
    0x8000_0033, // LC_DYLD_EXPORTS_TRIE
    0x8000_0034, // LC_DYLD_CHAINED_FIXUPS
];
/// dysymtab fields (counting u32s after cmd and cmdsize) that are file offsets.
const DYSYMTAB_OFFSETS: [usize; 6] = [6, 8, 10, 12, 14, 16];

fn rd(b: &[u8], at: usize) -> Result<u32, String> {
    b.get(at..at + 4)
        .map(|s| u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
        .ok_or_else(|| "truncated Mach-O".to_string())
}

fn rd64(b: &[u8], at: usize) -> Result<u64, String> {
    Ok(rd(b, at)? as u64 | ((rd(b, at + 4)? as u64) << 32))
}

fn wr(b: &mut [u8], at: usize, v: u32) {
    b[at..at + 4].copy_from_slice(&v.to_le_bytes());
}

fn wr64(b: &mut [u8], at: usize, v: u64) {
    b[at..at + 8].copy_from_slice(&v.to_le_bytes());
}

fn is_linkedit_data(cmd: u32) -> bool {
    LINKEDIT_DATA.contains(&cmd)
}

/// Pads the image in place so its string pool starts on an 8-byte boundary. Returns how many bytes were
/// inserted, 0 when it was already aligned. Refuses a signed image and anything but a thin 64-bit Mach-O.
pub fn align_string_pool(image: &mut Vec<u8>) -> Result<usize, String> {
    if rd(image, 0)? != MH_MAGIC_64 {
        return Err("not a thin 64-bit Mach-O".to_string());
    }
    let ncmds = rd(image, 16)? as usize;
    let mut cmds = Vec::with_capacity(ncmds);
    let mut at = 32;
    for _ in 0..ncmds {
        let cmd = rd(image, at)?;
        let size = rd(image, at + 4)? as usize;
        if size < 8 {
            return Err("malformed load command".to_string());
        }
        cmds.push((cmd, at));
        at += size;
    }
    if cmds.iter().any(|&(c, _)| c == LC_CODE_SIGNATURE) {
        return Err("the image is signed; remove the signature first".to_string());
    }
    let Some(&(_, sym)) = cmds.iter().find(|&&(c, _)| c == LC_SYMTAB) else {
        return Ok(0);
    };
    let stroff = rd(image, sym + 16)?;
    if stroff % 8 == 0 || stroff == 0 {
        return Ok(0);
    }
    let pad = 8 - stroff % 8;
    let bump = |v: u32| if v != 0 && v >= stroff { v + pad } else { v };
    for &(cmd, o) in &cmds {
        match cmd {
            LC_SYMTAB => {
                let symoff = rd(image, o + 8)?;
                wr(image, o + 8, bump(symoff));
                wr(image, o + 16, stroff + pad);
            }
            LC_DYSYMTAB => {
                for i in DYSYMTAB_OFFSETS {
                    let v = rd(image, o + 8 + 4 * i)?;
                    wr(image, o + 8 + 4 * i, bump(v));
                }
            }
            LC_SEGMENT_64 => {
                let name = &image[o + 8..o + 24];
                if name.starts_with(b"__LINKEDIT\0") {
                    let vmsize = rd64(image, o + 32)?;
                    let filesize = rd64(image, o + 48)? + pad as u64;
                    if filesize > vmsize {
                        wr64(image, o + 32, vmsize + 0x4000);
                    }
                    wr64(image, o + 48, filesize);
                }
            }
            c if is_linkedit_data(c) => {
                let dataoff = rd(image, o + 8)?;
                wr(image, o + 8, bump(dataoff));
            }
            _ => {}
        }
    }
    let s = stroff as usize;
    if s > image.len() {
        return Err("string pool lies past the end of the file".to_string());
    }
    image.splice(s..s, std::iter::repeat(0u8).take(pad as usize));
    Ok(pad as usize)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A minimal image: header, __LINKEDIT, LC_SYMTAB, LC_DYSYMTAB, LC_FUNCTION_STARTS, then LINKEDIT content
    /// laid out the way the Xcode 27 linker does it, with an odd indirect symbol count.
    fn image(nindirect: u32) -> Vec<u8> {
        let mut b = vec![0u8; 32];
        wr(&mut b, 0, MH_MAGIC_64);
        wr(&mut b, 16, 4);
        let mut seg = vec![0u8; 72];
        wr(&mut seg, 0, LC_SEGMENT_64);
        wr(&mut seg, 4, 72);
        seg[8..18].copy_from_slice(b"__LINKEDIT");
        let mut symtab = vec![0u8; 24];
        wr(&mut symtab, 0, LC_SYMTAB);
        wr(&mut symtab, 4, 24);
        let mut dys = vec![0u8; 80];
        wr(&mut dys, 0, LC_DYSYMTAB);
        wr(&mut dys, 4, 80);
        let mut fs = vec![0u8; 16];
        wr(&mut fs, 0, 0x26);
        wr(&mut fs, 4, 16);
        let le = 512u32;
        let funcs = le;
        let symoff = le + 8;
        let nsyms = 2;
        let indirect = symoff + 16 * nsyms;
        let stroff = indirect + 4 * nindirect;
        let strsize = 8;
        wr(&mut fs, 8, funcs);
        wr(&mut fs, 12, 8);
        wr(&mut symtab, 8, symoff);
        wr(&mut symtab, 12, nsyms);
        wr(&mut symtab, 16, stroff);
        wr(&mut symtab, 20, strsize);
        wr(&mut dys, 8 + 4 * 12, indirect);
        wr(&mut dys, 8 + 4 * 13, nindirect);
        let end = stroff + strsize;
        wr64(&mut seg, 32, 0x4000);
        wr64(&mut seg, 40, le as u64);
        wr64(&mut seg, 48, (end - le) as u64);
        b.extend(seg);
        b.extend(symtab);
        b.extend(dys);
        b.extend(fs);
        let sizeofcmds = (b.len() - 32) as u32;
        wr(&mut b, 20, sizeofcmds);
        b.resize(stroff as usize, 0xAA);
        b.extend(b"_a\0_bc\0\0");
        b
    }

    #[test]
    fn an_odd_indirect_table_gets_four_bytes_of_padding() {
        let mut b = image(3);
        let before = b.clone();
        assert_eq!(align_string_pool(&mut b).unwrap(), 4);
        let stroff = rd(&b, 32 + 72 + 16).unwrap();
        assert_eq!(stroff % 8, 0);
        assert_eq!(&b[stroff as usize..stroff as usize + 8], b"_a\0_bc\0\0");
        // Offsets before the pool stay put, the segment grows by the padding.
        assert_eq!(rd(&b, 32 + 72 + 8).unwrap(), rd(&before, 32 + 72 + 8).unwrap());
        assert_eq!(rd64(&b, 32 + 48).unwrap(), rd64(&before, 32 + 48).unwrap() + 4);
        assert_eq!(b.len(), before.len() + 4);
    }

    #[test]
    fn an_aligned_pool_is_left_alone() {
        let mut b = image(2);
        let before = b.clone();
        assert_eq!(align_string_pool(&mut b).unwrap(), 0);
        assert_eq!(b, before);
    }

    #[test]
    fn a_signed_image_is_refused() {
        let mut b = image(3);
        wr(&mut b, 32 + 72 + 24 + 80, LC_CODE_SIGNATURE);
        assert!(align_string_pool(&mut b).is_err());
    }
}
