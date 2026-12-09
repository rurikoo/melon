use std::ffi::{c_char, c_int, c_void};

pub const MELON_RTLD_LAZY: u32 = 1 << 0;
pub const MELON_RTLD_NOW: u32 = 1 << 1;
pub const MELON_RTLD_LOCAL: u32 = 1 << 2;
pub const MELON_RTLD_GLOBAL: u32 = 1 << 3;
pub const MELON_RTLD_NOLOAD: u32 = 1 << 4;
pub const MELON_RTLD_NODELETE: u32 = 1 << 5;

#[repr(C)]
pub struct MelonSymbol {
    pub name: *const c_char,
    pub addr: *mut c_void,
}

#[repr(C)]
pub struct MelonHook {
    pub name: *const c_char,
    pub replacement: *mut c_void,
    pub original: *mut c_void,
}

#[repr(C)]
pub struct MelonDlInfo {
    pub fname: *const c_char,
    pub fbase: *mut c_void,
    pub sname: *const c_char,
    pub saddr: *mut c_void,
}

pub type MelonDlAddrCb = unsafe extern "C" fn(info: *const MelonDlInfo, ctx: *mut c_void);

unsafe extern "C" {
    pub fn melon_linker_init();
    pub fn melon_update_ld_library_path(ld_library_path: *const c_char);

    pub fn melon_load_library(
        name: *const c_char,
        symbols: *const MelonSymbol,
        count: usize,
    ) -> *mut c_void;
    pub fn melon_unload_library(handle: *mut c_void) -> c_int;
    pub fn melon_retire_library(handle: *mut c_void);
    pub fn melon_relocate(handle: *mut c_void, symbols: *const MelonSymbol, count: usize) -> bool;

    pub fn melon_dlopen(filename: *const c_char, flags: u32) -> *mut c_void;
    pub fn melon_dlopen_hooks(
        filename: *const c_char,
        flags: u32,
        hooks: *mut MelonHook,
        count: usize,
        hooks_skipped: *mut bool,
    ) -> *mut c_void;
    pub fn melon_dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
    pub fn melon_dlsym_default(symbol: *const c_char) -> *mut c_void;
    pub fn melon_dlclose(handle: *mut c_void) -> c_int;
    pub fn melon_dlerror() -> *const c_char;

    pub fn melon_dladdr(addr: *const c_void, cb: MelonDlAddrCb, ctx: *mut c_void) -> bool;
    pub fn melon_get_library_base(handle: *mut c_void) -> usize;
    pub fn melon_get_library_code_region(
        handle: *mut c_void,
        base: *mut usize,
        size: *mut usize,
    ) -> bool;
}
