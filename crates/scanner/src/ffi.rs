//! Hand-written `getattrlistbulk(2)` FFI. macOS-only.
//!
//! Layout and constants taken verbatim from `<sys/attr.h>` and `<sys/vnode.h>`.
#![allow(non_camel_case_types)]
#![allow(dead_code)] // constants, structs, and fn used by scanner-3/4

use libc::{c_int, c_void, size_t};

pub(crate) const ATTR_BIT_MAP_COUNT: u16 = 5;

// Common attribute group bits (attrgroup_t == u32).
pub(crate) const ATTR_CMN_RETURNED_ATTRS: u32 = 0x8000_0000;
pub(crate) const ATTR_CMN_NAME: u32 = 0x0000_0001;
pub(crate) const ATTR_CMN_OBJTYPE: u32 = 0x0000_0008;
pub(crate) const ATTR_CMN_MODTIME: u32 = 0x0000_0400;

// File attribute group bits.
pub(crate) const ATTR_FILE_DATALENGTH: u32 = 0x0000_0200;

// getattrlistbulk options.
pub(crate) const FSOPT_PACK_INVAL_ATTRS: u32 = 0x0000_0008;

// fsobj_type_t values from <sys/vnode.h>.
pub(crate) const VDIR: u32 = 2;

/// `struct attrlist` from <sys/attr.h>. Tells the kernel which attributes to
/// return and in which groups.
#[repr(C)]
pub(crate) struct attrlist {
    pub bitmapcount: u16, // = ATTR_BIT_MAP_COUNT
    pub reserved: u16,
    pub commonattr: u32,
    pub volattr: u32,
    pub dirattr: u32,
    pub fileattr: u32,
    pub forkattr: u32,
}

/// `attribute_set_t` from <sys/attr.h>. Returned (via ATTR_CMN_RETURNED_ATTRS)
/// as the first attribute of every entry: a bitmap of which attrs are present.
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct attribute_set_t {
    pub commonattr: u32,
    pub volattr: u32,
    pub dirattr: u32,
    pub fileattr: u32,
    pub forkattr: u32,
}

/// `attrreference_t` from <sys/attr.h>: describes a variable-length attribute
/// (e.g. the name). `attr_dataoffset` is relative to the address of this struct.
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct attrreference_t {
    pub attr_dataoffset: i32,
    pub attr_length: u32,
}

extern "C" {
    /// Raw libc binding. `getattrlistbulk(dirfd, alist, attrbuf, attrbufsize, options)`.
    /// Returns the number of entries written (>=0), 0 at end of directory, or -1
    /// on error (errno set). The kernel reads the requested-attr bitmaps from
    /// `*alist` and writes packed entries into `attrbuf`.
    fn getattrlistbulk(
        dirfd: c_int,
        alist: *mut c_void,
        attrbuf: *mut c_void,
        attrbufsize: size_t,
        options: u64,
    ) -> c_int;
}

/// Safe-ish typed wrapper around the raw `getattrlistbulk` symbol.
///
/// # Safety
/// - `dirfd` must be a valid open directory file descriptor.
/// - `alist` must point to a valid, fully-initialized `attrlist`.
/// - `attrbuf` must point to at least `attrbufsize` writable bytes.
/// The kernel writes up to `attrbufsize` bytes into `attrbuf`.
pub(crate) unsafe fn getattrlistbulk_raw(
    dirfd: c_int,
    alist: *mut attrlist,
    attrbuf: *mut c_void,
    attrbufsize: size_t,
    options: u64,
) -> c_int {
    // SAFETY: caller upholds the dirfd/alist/attrbuf validity contract above;
    // we merely forward the pointers with the matching C ABI types.
    getattrlistbulk(
        dirfd,
        alist as *mut c_void,
        attrbuf,
        attrbufsize,
        options,
    )
}

#[cfg(test)]
mod ffi_tests {
    use super::*;

    #[test]
    fn struct_layout_matches_c_abi() {
        // attrlist: u_short + u_int16_t + 5 * attrgroup_t(u32) = 2 + 2 + 20 = 24
        assert_eq!(std::mem::size_of::<attrlist>(), 24);
        // attribute_set_t: 5 * attrgroup_t(u32) = 20
        assert_eq!(std::mem::size_of::<attribute_set_t>(), 20);
        // attrreference_t: int32_t + u_int32_t = 8
        assert_eq!(std::mem::size_of::<attrreference_t>(), 8);
    }
}
