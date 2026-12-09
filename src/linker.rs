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

    pub fn load_virtual_library<S: AsRef<str>>(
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

    pub fn open(&self, path: impl AsRef<Path>, flags: OpenFlags) -> Result<Library, Error> {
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

    pub fn open_with_hooks(
        &self,
        path: impl AsRef<Path>,
        flags: OpenFlags,
        hooks: &mut [Hook<'_>],
    ) -> Result<Library, Error> {
        if hooks.is_empty() {
            return self.open(path, flags);
        }
        let c_path = CString::new(path.as_ref().as_os_str().as_bytes())
            .map_err(|_| Error::new("dlopen_ext", "path contains NUL"))?;

        let mut names = Vec::with_capacity(hooks.len());
        let mut raw = Vec::with_capacity(hooks.len());

        for hook in hooks.iter() {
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

        let handle = unsafe {
            let _ = ffi::melon_dlerror();
            ffi::melon_dlopen_hooks(c_path.as_ptr(), flags.bits(), raw.as_mut_ptr(), raw.len())
        };
        if handle.is_null() {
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

        let mut raw = ffi::MelonDlInfo {
            fname: ptr::null(),
            fbase: ptr::null_mut(),
            sname: ptr::null(),
            saddr: ptr::null_mut(),
        };

        let ok = unsafe { ffi::melon_dladdr(addr, &mut raw) };
        if !ok {
            return None;
        }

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

        Some(DlInfo {
            file_name,
            file_base: raw.fbase,
            symbol_name,
            symbol_addr: raw.saddr,
        })
    }
}
