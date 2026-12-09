use std::{
    ffi::{CStr, CString, OsStr, c_void},
    ops::{BitOr, BitOrAssign},
    os::unix::ffi::OsStrExt,
    path::Path,
    ptr,
    sync::Once,
};

use crate::{
    error::Error,
    ffi,
    library::{Library, VirtualLibrary, prepare_symbols},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OpenFlags(u32);

impl OpenFlags {
    pub const LAZY: Self = Self(ffi::MELON_RTLD_LAZY);
    pub const NOW: Self = Self(ffi::MELON_RTLD_NOW);
    pub const LOCAL: Self = Self(ffi::MELON_RTLD_LOCAL);
    pub const GLOBAL: Self = Self(ffi::MELON_RTLD_GLOBAL);
    pub const NOLOAD: Self = Self(ffi::MELON_RTLD_NOLOAD);
    pub const NODELETE: Self = Self(ffi::MELON_RTLD_NODELETE);

    pub const fn bits(self) -> u32 {
        self.0
    }
}

impl Default for OpenFlags {
    fn default() -> Self {
        Self::NOW | Self::LOCAL
    }
}

impl BitOr for OpenFlags {
    type Output = Self;

    fn bitor(self, rhs: Self) -> Self::Output {
        Self(self.0 | rhs.0)
    }
}

impl BitOrAssign for OpenFlags {
    fn bitor_assign(&mut self, rhs: Self) {
        self.0 |= rhs.0;
    }
}

#[derive(Debug)]
pub struct Hook<'a> {
    pub name: &'a str,
    pub replacement: *mut c_void,
    pub original: *mut c_void,
}

impl<'a> Hook<'a> {
    pub const fn new(name: &'a str, replacement: *mut c_void) -> Self {
        Self {
            name,
            replacement,
            original: ptr::null_mut(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DlInfo {
    pub file_name: Option<String>,
    pub file_base: *mut c_void,
    pub symbol_name: Option<String>,
    pub symbol_addr: *mut c_void,
}

unsafe extern "C" fn copy_dl_info(info: *const ffi::MelonDlInfo, ctx: *mut c_void) {
    let raw = unsafe { &*info };
    let out = unsafe { &mut *ctx.cast::<Option<DlInfo>>() };
    let file_name = (!raw.fname.is_null()).then(|| {
        unsafe { CStr::from_ptr(raw.fname) }
            .to_string_lossy()
            .into_owned()
    });
    let symbol_name = (!raw.sname.is_null()).then(|| {
        unsafe { CStr::from_ptr(raw.sname) }
            .to_string_lossy()
            .into_owned()
    });
    *out = Some(DlInfo {
        file_name,
        file_base: raw.fbase,
        symbol_name,
        symbol_addr: raw.saddr,
    });
}

#[derive(Clone, Copy, Debug)]
pub struct Linker(());

impl Linker {
    pub fn init() -> Self {
        static INIT: Once = Once::new();
        INIT.call_once(|| unsafe {
            ffi::melon_linker_init();
        });
        Self(())
    }

    pub fn update_ld_library_path(&self, path: impl AsRef<OsStr>) -> Result<(), Error> {
        let c_path = CString::new(path.as_ref().as_bytes())
            .map_err(|_| Error::new("update_ld_library_path", "path contains NUL"))?;
        unsafe {
            ffi::melon_update_ld_library_path(c_path.as_ptr());
        }
        Ok(())
    }

    /// register a virtual library backed by host symbol pointers
    ///
    /// # Safety
    /// every registered address must be valid for the ABI expected by libraries linking against it
    /// and remain valid while any loaded library references it
    pub unsafe fn load_virtual_library<S: AsRef<str>>(
        &self,
        name: &str,
        symbols: impl IntoIterator<Item = (S, *mut c_void)>,
    ) -> Result<VirtualLibrary, Error> {
        if name.is_empty() || name.ends_with('/') {
            return Err(Error::new(
                "load_virtual_library",
                "library name must be a non-empty soname",
            ));
        }
        let c_name = CString::new(name)
            .map_err(|_| Error::new("load_virtual_library", "library name contains NUL"))?;
        let (_names, raw) = prepare_symbols("load_virtual_library", symbols)?;

        let handle = unsafe { ffi::melon_load_library(c_name.as_ptr(), raw.as_ptr(), raw.len()) };
        if handle.is_null() {
            return Err(Error::new(
                "load_virtual_library",
                format!("failed to register virtual library `{name}`"),
            ));
        }

        Ok(VirtualLibrary::from_raw(handle))
    }

    /// load a native ELF shared library with the Bionic linker
    ///
    /// # Safety
    /// loading executes the library's DT_INIT/DT_INIT_ARRAY constructors (and unloading later
    /// runs DT_FINI/DT_FINI_ARRAY); the library, its dependencies, and any registered virtual
    /// symbols they invoke must be valid and uphold native safety invariants
    pub unsafe fn open(&self, path: impl AsRef<Path>, flags: OpenFlags) -> Result<Library, Error> {
        let c_path = CString::new(path.as_ref().as_os_str().as_bytes())
            .map_err(|_| Error::new("dlopen", "path contains NUL"))?;

        let handle = unsafe {
            let _ = ffi::melon_dlerror();
            ffi::melon_dlopen(c_path.as_ptr(), flags.bits())
        };
        if handle.is_null() {
            return Err(Error::from_dlerror("dlopen", "failed to load library"));
        }

        Ok(Library::from_raw(handle))
    }

    /// load a native ELF shared library and install symbol hooks before relocation and constructor
    ///
    /// returns an error if the library is already loaded, because hooks cannot be applied after
    /// initial load
    ///
    /// # Safety
    /// same requirements as [Linker::open], plus each hook 'replacement' pointer must match the
    /// ABI of the hooked symbol and remain valid while the library is loaded
    pub unsafe fn open_with_hooks(
        &self,
        path: impl AsRef<Path>,
        flags: OpenFlags,
        hooks: &mut [Hook<'_>],
    ) -> Result<Library, Error> {
        if hooks.is_empty() {
            return unsafe { self.open(path, flags) };
        }
        let c_path = CString::new(path.as_ref().as_os_str().as_bytes())
            .map_err(|_| Error::new("dlopen_ext", "path contains NUL"))?;

        let mut names = Vec::with_capacity(hooks.len());
        let mut raw = Vec::with_capacity(hooks.len());

        for hook in hooks.iter_mut() {
            hook.original = ptr::null_mut();
            if hook.replacement.is_null() {
                return Err(Error::new(
                    "dlopen_ext",
                    format!("null replacement for hook `{}`", hook.name),
                ));
            }
            let c_name = CString::new(hook.name).map_err(|_| {
                Error::new(
                    "dlopen_ext",
                    format!("hook name `{}` contains NUL", hook.name),
                )
            })?;
            names.push(c_name);
            raw.push(ffi::MelonHook {
                name: ptr::null(),
                replacement: hook.replacement,
                original: ptr::null_mut(),
            });
        }

        for (c_name, raw_hook) in names.iter().zip(raw.iter_mut()) {
            raw_hook.name = c_name.as_ptr();
        }

        let mut hooks_skipped = false;
        let handle = unsafe {
            let _ = ffi::melon_dlerror();
            ffi::melon_dlopen_hooks(
                c_path.as_ptr(),
                flags.bits(),
                raw.as_mut_ptr(),
                raw.len(),
                &mut hooks_skipped,
            )
        };
        if handle.is_null() {
            if hooks_skipped {
                return Err(Error::new(
                    "dlopen_ext",
                    "cannot install hooks on an already-loaded library",
                ));
            }
            return Err(Error::from_dlerror(
                "dlopen_ext",
                "failed to load library with hooks",
            ));
        }

        for (hook, raw_hook) in hooks.iter_mut().zip(raw.iter()) {
            hook.original = raw_hook.original;
        }

        Ok(Library::from_raw(handle))
    }

    pub fn symbol_global(&self, name: &str) -> Result<*mut c_void, Error> {
        let c_name = CString::new(name)
            .map_err(|_| Error::new("dlsym", format!("symbol name `{name}` contains NUL")))?;

        unsafe {
            let _ = ffi::melon_dlerror();
            let ptr = ffi::melon_dlsym_default(c_name.as_ptr());
            if ptr.is_null() {
                let err = ffi::melon_dlerror();
                if err.is_null() {
                    return Err(Error::new(
                        "dlsym",
                        format!("symbol `{name}` resolved to null"),
                    ));
                }
                let message = CStr::from_ptr(err).to_string_lossy().into_owned();
                return Err(Error::new("dlsym", message));
            }
            Ok(ptr)
        }
    }

    // bionic's do_dladdr only compares 'addr' against mapped ranges and symbol tables without dereferencing it
    #[allow(clippy::not_unsafe_ptr_arg_deref)]
    pub fn dladdr(&self, addr: *const c_void) -> Option<DlInfo> {
        if addr.is_null() {
            return None;
        }

        let mut out: Option<DlInfo> = None;
        let ok = unsafe { ffi::melon_dladdr(addr, copy_dl_info, (&raw mut out).cast::<c_void>()) };
        if ok { out } else { None }
    }
}
