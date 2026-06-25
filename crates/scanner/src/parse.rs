//! Parse a single packed getattrlistbulk entry into a RawEntry.

#![allow(dead_code)] // parse_entry and helpers used by scanner-4

use crate::ffi::{
    attribute_set_t, attrreference_t, ATTR_CMN_MODTIME, ATTR_CMN_NAME, ATTR_CMN_OBJTYPE,
    ATTR_FILE_DATALENGTH, VDIR,
};
use crate::RawEntry;

/// Read a `u32` (native endian) from `buf` at byte `off` without alignment reqs.
///
/// # Safety
/// `off + 4 <= buf.len()` must hold.
unsafe fn read_u32(buf: &[u8], off: usize) -> u32 {
    // SAFETY: caller guarantees 4 bytes are in-bounds at `off`; read_unaligned
    // tolerates the slice's arbitrary alignment.
    (buf.as_ptr().add(off) as *const u32).read_unaligned()
}

/// Read an `i64` (native endian) from `buf` at byte `off` without alignment reqs.
///
/// # Safety
/// `off + 8 <= buf.len()` must hold.
unsafe fn read_i64(buf: &[u8], off: usize) -> i64 {
    // SAFETY: caller guarantees 8 bytes are in-bounds at `off`.
    (buf.as_ptr().add(off) as *const i64).read_unaligned()
}

/// Parse one packed entry whose first byte is `buf[0]`.
/// Returns the decoded `RawEntry` and the total byte length of the entry
/// (the leading `u32` length field), used to advance to the next entry.
///
/// # Safety
/// `buf` must begin with a complete entry as written by getattrlistbulk, i.e.
/// at least the leading `u32` length and all requested fixed attributes plus
/// the referenced name bytes must be in-bounds. We request, in attrlist order:
/// RETURNED_ATTRS, NAME, OBJTYPE, MODTIME (common) and DATALENGTH (file), with
/// FSOPT_PACK_INVAL_ATTRS so absent attrs still occupy their slot.
pub(crate) unsafe fn parse_entry(buf: &[u8]) -> (RawEntry, usize) {
    // SAFETY for all reads below: this function's contract guarantees the entry
    // (length + fixed region + name) is fully in-bounds; offsets are computed
    // from the fixed attrlist order and the attrreference's own offset.

    // Leading u32: total length of this entry.
    let entry_len = read_u32(buf, 0) as usize;

    // The first attribute is the returned-attrs bitmap (attribute_set_t, 20 bytes)
    // beginning right after the length field.
    let mut cursor = 4usize;
    let returned_commonattr = read_u32(buf, cursor); // attribute_set_t.commonattr
    let returned_fileattr = read_u32(buf, cursor + 12); // attribute_set_t.fileattr
    cursor += std::mem::size_of::<attribute_set_t>(); // advance past the 20-byte set

    // NAME: attrreference_t (8 bytes). dataoffset is relative to its own address.
    let name = if returned_commonattr & ATTR_CMN_NAME != 0 {
        let ref_off = cursor;
        let data_off = read_u32(buf, ref_off) as i32; // attr_dataoffset (i32)
        let length = read_u32(buf, ref_off + 4) as usize; // attr_length (includes NUL)
        let name_start = (ref_off as isize + data_off as isize) as usize;
        // attr_length includes the trailing NUL; strip exactly one if present.
        let raw = &buf[name_start..name_start + length];
        let trimmed = if raw.last() == Some(&0) { &raw[..length - 1] } else { raw };
        String::from_utf8_lossy(trimmed).into_owned()
    } else {
        String::new()
    };
    cursor += std::mem::size_of::<attrreference_t>();

    // OBJTYPE: fsobj_type_t (u32).
    let is_dir = if returned_commonattr & ATTR_CMN_OBJTYPE != 0 {
        let objtype = read_u32(buf, cursor);
        cursor += 4;
        objtype == VDIR
    } else {
        false
    };

    // MODTIME: struct timespec { tv_sec: i64, tv_nsec: i64 } (16 bytes). Keep tv_sec.
    let mtime = if returned_commonattr & ATTR_CMN_MODTIME != 0 {
        let sec = read_i64(buf, cursor);
        cursor += 16;
        sec
    } else {
        0
    };

    // DATALENGTH: off_t (i64). Absent for directories; treat as 0 there.
    let size = if returned_fileattr & ATTR_FILE_DATALENGTH != 0 {
        let len = read_i64(buf, cursor);
        // cursor advance unnecessary (last fixed field) but kept for clarity.
        if len < 0 { 0 } else { len as u64 }
    } else {
        0
    };

    (RawEntry { name, is_dir, size, mtime }, entry_len)
}

#[cfg(test)]
mod parse_tests {
    use super::*;
    use crate::ffi::{attribute_set_t, attrreference_t, ATTR_CMN_NAME, ATTR_CMN_OBJTYPE, ATTR_CMN_MODTIME, ATTR_FILE_DATALENGTH, VDIR};
    use crate::RawEntry;

    /// Pack one entry exactly as getattrlistbulk would, given fixed-field values
    /// followed by the name placed immediately after the fixed region.
    fn build_entry(name: &str, objtype: u32, mtime_sec: i64, datalength: i64) -> Vec<u8> {
        let mut fixed: Vec<u8> = Vec::new();
        // returned-attrs bitmap: common = NAME|OBJTYPE|MODTIME, file = DATALENGTH
        let returned = attribute_set_t {
            commonattr: ATTR_CMN_NAME | ATTR_CMN_OBJTYPE | ATTR_CMN_MODTIME,
            volattr: 0,
            dirattr: 0,
            fileattr: ATTR_FILE_DATALENGTH,
            forkattr: 0,
        };
        // We will place the name right after the fixed region. The attrreference
        // dataoffset is relative to the attrreference's own address.
        // Fixed region after the u32 length: returned(20) + attrref(8) + objtype(4)
        //   + modtime timespec(16) + datalength(8) = 56 bytes.
        // attrreference starts at offset 20 within the post-length region.
        // name starts at offset 56 within the post-length region.
        // => dataoffset = 56 - 20 = 36.
        let name_bytes = name.as_bytes();
        let attrref = attrreference_t { attr_dataoffset: 36, attr_length: name_bytes.len() as u32 + 1 };

        fixed.extend_from_slice(&bytes_of_attrset(&returned));
        fixed.extend_from_slice(&attrref.attr_dataoffset.to_ne_bytes());
        fixed.extend_from_slice(&attrref.attr_length.to_ne_bytes());
        fixed.extend_from_slice(&objtype.to_ne_bytes());
        fixed.extend_from_slice(&mtime_sec.to_ne_bytes()); // tv_sec
        fixed.extend_from_slice(&0i64.to_ne_bytes());       // tv_nsec
        fixed.extend_from_slice(&datalength.to_ne_bytes());

        let mut name_region = Vec::new();
        name_region.extend_from_slice(name_bytes);
        name_region.push(0); // NUL terminator included in attr_length

        let post_len_len = (fixed.len() + name_region.len()) as u32;
        let total_len = 4 + post_len_len; // include the leading u32 length field

        let mut buf = Vec::new();
        buf.extend_from_slice(&total_len.to_ne_bytes());
        buf.extend_from_slice(&fixed);
        buf.extend_from_slice(&name_region);
        buf
    }

    fn bytes_of_attrset(s: &attribute_set_t) -> [u8; 20] {
        let mut out = [0u8; 20];
        out[0..4].copy_from_slice(&s.commonattr.to_ne_bytes());
        out[4..8].copy_from_slice(&s.volattr.to_ne_bytes());
        out[8..12].copy_from_slice(&s.dirattr.to_ne_bytes());
        out[12..16].copy_from_slice(&s.fileattr.to_ne_bytes());
        out[16..20].copy_from_slice(&s.forkattr.to_ne_bytes());
        out
    }

    #[test]
    fn parses_file_entry() {
        let buf = build_entry("hello.txt", 1 /* VREG */, 1700000000, 4096);
        // SAFETY: buffer was packed with the exact kernel layout parse_entry expects.
        let (entry, consumed) = unsafe { parse_entry(&buf) };
        assert_eq!(entry, RawEntry { name: "hello.txt".into(), is_dir: false, size: 4096, mtime: 1700000000 });
        assert_eq!(consumed, buf.len());
    }

    #[test]
    fn parses_dir_entry() {
        let buf = build_entry("subdir", VDIR, 1700000001, 0);
        // SAFETY: as above.
        let (entry, _consumed) = unsafe { parse_entry(&buf) };
        assert_eq!(entry.is_dir, true);
        assert_eq!(entry.name, "subdir");
        assert_eq!(entry.mtime, 1700000001);
    }
}
