use std::{
    ffi::{CStr, CString, c_void},
    ptr,
};

use crate::{error::Error, ffi};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CodeRegion {
    pub base: usize,
    pub size: usize,
}

pub(crate) fn prepare_symbols<S: AsRef<str>>(
    operation: &'static str,
    symbols: impl IntoIterator<Item = (S, *mut c_void)>,
) -> Result<(Vec<CString>, Vec<ffi::MelonSymbol>), Error> {
    let iter = symbols.into_iter();
    let (lower, _) = iter.size_hint();
    let mut names = Vec::with_capacity(lower);
    let mut raw = Vec::with_capacity(lower);

    for (name, addr) in iter {
        let name = name.as_ref();
        if addr.is_null() {
            return Err(Error::new(
                operation,
                format!("null address for symbol `{name}`"),
            ));
        }
        let c_name = CString::new(name)
            .map_err(|_| Error::new(operation, format!("symbol name `{name}` contains NUL")))?;
        names.push(c_name);
        raw.push(ffi::MelonSymbol {
            name: ptr::null(),
            addr,
        });
    }

    for (c_name, sym) in names.iter().zip(raw.iter_mut()) {
        sym.name = c_name.as_ptr();
    }

    Ok((names, raw))
}

pub(crate) fn lookup_symbol(handle: *mut c_void, name: &str) -> Result<*mut c_void, Error> {
    let c_name = CString::new(name)
        .map_err(|_| Error::new("dlsym", format!("symbol name `{name}` contains NUL")))?;

    unsafe {
        let _ = ffi::melon_dlerror();
        let ptr = ffi::melon_dlsym(handle, c_name.as_ptr());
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

pub(crate) unsafe fn cast_symbol<T: Copy>(ptr: *mut c_void) -> T {
    const {
        assert!(
            size_of::<T>() == size_of::<*mut c_void>(),
            "symbol target type must be pointer-sized"
        );
    }
    unsafe { ptr::read((&raw const ptr).cast::<T>()) }
}

fn relocate_handle<S: AsRef<str>>(
    handle: *mut c_void,
    symbols: impl IntoIterator<Item = (S, *mut c_void)>,
) -> Result<(), Error> {
    let (_names, raw) = prepare_symbols("relocate", symbols)?;
    let ok = unsafe { ffi::melon_relocate(handle, raw.as_ptr(), raw.len()) };
    if ok {
        Ok(())
    } else {
        Err(Error::new("relocate", "invalid library handle"))
    }
}

#[derive(Debug)]
pub struct Library {
    handle: *mut c_void,
}

unsafe impl Send for Library {}
unsafe impl Sync for Library {}

impl Library {
    pub(crate) fn from_raw(handle: *mut c_void) -> Self {
        debug_assert!(!handle.is_null());
        Self { handle }
    }

    pub fn symbol_raw(&self, name: &str) -> Result<*mut c_void, Error> {
        lookup_symbol(self.handle, name)
    }

    /// look up a symbol and reinterpret its address as 'T' (typically an 'extern "C" fn' pointer)
    ///
    /// # Safety
    /// 'T' must match the actual ABI, signature, and calling convention of the exported symbol,
    /// and the returned value must not outlive this 'Library'
    pub unsafe fn symbol<T: Copy>(&self, name: &str) -> Result<T, Error> {
        let ptr = self.symbol_raw(name)?;
        Ok(unsafe { cast_symbol(ptr) })
    }

    /// add or override symbols and re-run relocations on this loaded library
    ///
    /// # Safety
    /// every address must be valid for the ABI of its symbol, remain valid while referenced,
    /// and not race with concurrent execution through this library's relocations
    pub unsafe fn relocate<S: AsRef<str>>(
        &self,
        symbols: impl IntoIterator<Item = (S, *mut c_void)>,
    ) -> Result<(), Error> {
        relocate_handle(self.handle, symbols)
    }

    pub fn base(&self) -> usize {
        unsafe { ffi::melon_get_library_base(self.handle) }
    }

    pub fn code_region(&self) -> Option<CodeRegion> {
        let mut base = 0;
        let mut size = 0;
        let ok = unsafe { ffi::melon_get_library_code_region(self.handle, &mut base, &mut size) };
        ok.then_some(CodeRegion { base, size })
    }

    pub fn as_raw(&self) -> *mut c_void {
        self.handle
    }

    pub fn close(mut self) -> Result<(), Error> {
        let handle = self.handle;
        self.handle = ptr::null_mut();
        let rc = unsafe { ffi::melon_dlclose(handle) };
        if rc == 0 {
            Ok(())
        } else {
            Err(Error::from_dlerror("dlclose", "failed to close library"))
        }
    }
}

impl Drop for Library {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            unsafe {
                let _ = ffi::melon_dlclose(self.handle);
            }
            self.handle = ptr::null_mut();
        }
    }
}

#[derive(Debug)]
pub struct VirtualLibrary {
    handle: *mut c_void,
}

unsafe impl Send for VirtualLibrary {}
unsafe impl Sync for VirtualLibrary {}

impl VirtualLibrary {
    pub(crate) fn from_raw(handle: *mut c_void) -> Self {
        debug_assert!(!handle.is_null());
        Self { handle }
    }

    pub fn symbol_raw(&self, name: &str) -> Result<*mut c_void, Error> {
        lookup_symbol(self.handle, name)
    }

    /// look up a symbol and reinterpret its address as 'T'
    ///
    /// # Safety
    /// 'T' must match the actual ABI and signature of the registered symbol
    pub unsafe fn symbol<T: Copy>(&self, name: &str) -> Result<T, Error> {
        let ptr = self.symbol_raw(name)?;
        Ok(unsafe { cast_symbol(ptr) })
    }

    /// add or override symbols on this virtual library
    ///
    /// # Safety
    /// every address must be valid for the ABI expected by dependents and remain valid while referenced
    pub unsafe fn relocate<S: AsRef<str>>(
        &self,
        symbols: impl IntoIterator<Item = (S, *mut c_void)>,
    ) -> Result<(), Error> {
        relocate_handle(self.handle, symbols)
    }

    pub fn as_raw(&self) -> *mut c_void {
        self.handle
    }

    pub fn unload(mut self) -> Result<(), (Self, Error)> {
        let rc = unsafe { ffi::melon_unload_library(self.handle) };
        if rc == 0 {
            self.handle = ptr::null_mut();
            Ok(())
        } else if rc == 1 {
            Err((
                self,
                Error::new(
                    "unload_library",
                    "virtual library is still referenced by loaded libraries",
                ),
            ))
        } else {
            Err((
                self,
                Error::from_dlerror("unload_library", "failed to unload virtual library"),
            ))
        }
    }
}

impl Drop for VirtualLibrary {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            unsafe {
                ffi::melon_retire_library(self.handle);
            }
            self.handle = ptr::null_mut();
        }
    }
}
