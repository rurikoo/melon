use std::{
    env,
    ffi::c_void,
    fs,
    path::{Path, PathBuf},
    process::Command,
    ptr,
    sync::{
        Mutex,
        atomic::{AtomicI32, AtomicPtr, AtomicUsize, Ordering},
    },
};

use melon::{Hook, Linker, OpenFlags};

static LD_PATH_LOCK: Mutex<()> = Mutex::new(());
static TEMP_COUNTER: AtomicUsize = AtomicUsize::new(0);

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(tag: &str) -> Self {
        let id = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = env::temp_dir().join(format!("melon-test-{tag}-{}-{id}", std::process::id()));
        fs::create_dir_all(&path).expect("create temp dir");
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn compile_so(
    dir: &Path,
    filename: &str,
    soname: &str,
    source: &str,
    extra_args: &[&str],
) -> PathBuf {
    let src_path = dir.join(format!("{filename}.c"));
    let out_path = dir.join(filename);
    fs::write(&src_path, source).expect("write C fixture");

    let cc = env::var("CC").unwrap_or_else(|_| "cc".to_owned());
    let output = Command::new(&cc)
        .arg("-shared")
        .arg("-fPIC")
        .arg("-nostdlib")
        .arg("-fno-stack-protector")
        .arg(format!("-Wl,-soname,{soname}"))
        .arg("-o")
        .arg(&out_path)
        .arg(&src_path)
        .args(extra_args)
        .output()
        .unwrap_or_else(|err| panic!("failed to invoke `{cc}`: {err}"));

    assert!(
        output.status.success(),
        "failed to compile {filename}:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );

    out_path
}

static CTOR_VALUE: AtomicI32 = AtomicI32::new(0);

extern "C" fn rust_dep_add(a: i32, b: i32) -> i32 {
    a + b + 100
}

extern "C" fn rust_dep_notify_ctor(value: i32) {
    CTOR_VALUE.store(value, Ordering::SeqCst);
}

#[test]
fn links_so_against_virtual_library_and_runs_ctor() {
    let linker = Linker::init();
    let dir = TempDir::new("virtual-dep");

    let dep_stub = compile_so(
        dir.path(),
        "libmelon_t1_dep.so",
        "libmelon_t1_dep.so",
        r#"
        int dep_add(int a, int b) { return 0; }
        void dep_notify_ctor(int value) { (void)value; }
        "#,
        &[],
    );

    let dir_arg = format!("-L{}", dir.path().display());
    let plugin_path = compile_so(
        dir.path(),
        "libmelon_t1_plugin.so",
        "libmelon_t1_plugin.so",
        r#"
        extern int dep_add(int a, int b);
        extern void dep_notify_ctor(int value);

        __attribute__((constructor))
        static void on_load(void) {
            dep_notify_ctor(42);
        }

        int plugin_compute(int a, int b) {
            return dep_add(a, b) * 2;
        }
        "#,
        &[&dir_arg, "-Wl,--no-as-needed", "-lmelon_t1_dep"],
    );

    // Delete the stub so the Bionic linker can only satisfy DT_NEEDED from the virtual library.
    fs::remove_file(&dep_stub).expect("remove stub");

    CTOR_VALUE.store(0, Ordering::SeqCst);
    let vlib = unsafe {
        linker.load_virtual_library(
            "libmelon_t1_dep.so",
            [
                ("dep_add", rust_dep_add as *mut c_void),
                ("dep_notify_ctor", rust_dep_notify_ctor as *mut c_void),
            ],
        )
    }
    .expect("register virtual library");

    let plugin = unsafe { linker.open(&plugin_path, OpenFlags::NOW | OpenFlags::LOCAL) }
        .expect("open plugin library");

    assert_eq!(CTOR_VALUE.load(Ordering::SeqCst), 42);

    let compute_raw = plugin
        .symbol_raw("plugin_compute")
        .expect("lookup raw symbol");
    let compute: extern "C" fn(i32, i32) -> i32 = unsafe {
        plugin
            .symbol("plugin_compute")
            .expect("lookup typed symbol")
    };
    assert_eq!(compute(3, 4), (3 + 4 + 100) * 2);

    assert_ne!(plugin.base(), 0);
    let region = plugin.code_region().expect("executable code region");
    assert!(region.size > 0);
    let fn_addr = compute_raw as usize;
    assert!(
        fn_addr >= region.base && fn_addr < region.base + region.size,
        "symbol address {fn_addr:#x} not inside code region {region:#x?}"
    );

    let info = linker.dladdr(compute_raw).expect("dladdr resolves symbol");
    assert_eq!(info.symbol_name.as_deref(), Some("plugin_compute"));
    assert_eq!(info.symbol_addr, compute_raw);
    assert!(
        info.file_name
            .as_deref()
            .is_some_and(|name| name.ends_with("libmelon_t1_plugin.so")),
        "unexpected dladdr file_name: {:?}",
        info.file_name
    );

    // Virtual library cannot be unloaded while plugin still depends on it.
    let (vlib, err) = vlib
        .unload()
        .expect_err("virtual library should stay busy while referenced");
    assert_eq!(err.operation(), "unload_library");

    plugin.close().expect("close plugin");
    vlib.unload().expect("unload virtual library after close");
}

static ORIG_TARGET_FN: AtomicPtr<c_void> = AtomicPtr::new(ptr::null_mut());

extern "C" fn hooked_target_fn(x: i32) -> i32 {
    let orig_ptr = ORIG_TARGET_FN.load(Ordering::SeqCst);
    assert!(!orig_ptr.is_null(), "original target_fn not recorded");
    let orig: extern "C" fn(i32) -> i32 =
        unsafe { ptr::read((&raw const orig_ptr).cast::<extern "C" fn(i32) -> i32>()) };
    orig(x) + 1000
}

#[test]
fn open_with_hooks_overrides_symbol_and_exposes_original() {
    let linker = Linker::init();
    let dir = TempDir::new("hooks");

    let lib_path = compile_so(
        dir.path(),
        "libmelon_t2_hooked.so",
        "libmelon_t2_hooked.so",
        r#"
        int target_fn(int x) {
            return x + 10;
        }

        int caller_fn(int x) {
            return target_fn(x) * 3;
        }
        "#,
        &[],
    );

    ORIG_TARGET_FN.store(ptr::null_mut(), Ordering::SeqCst);
    let mut hooks = [Hook::new("target_fn", hooked_target_fn as *mut c_void)];
    let lib = unsafe { linker.open_with_hooks(&lib_path, OpenFlags::NOW, &mut hooks) }
        .expect("open library with hooks");

    assert!(
        !hooks[0].original.is_null(),
        "expected hook original pointer to be populated"
    );
    ORIG_TARGET_FN.store(hooks[0].original, Ordering::SeqCst);

    let target: extern "C" fn(i32) -> i32 =
        unsafe { lib.symbol("target_fn").expect("lookup hooked target_fn") };
    let caller: extern "C" fn(i32) -> i32 =
        unsafe { lib.symbol("caller_fn").expect("lookup caller_fn") };

    assert_eq!(target(5), 1015);
    assert_eq!(caller(5), 3045);

    let orig_ptr = hooks[0].original;
    let orig: extern "C" fn(i32) -> i32 =
        unsafe { ptr::read((&raw const orig_ptr).cast::<extern "C" fn(i32) -> i32>()) };
    assert_eq!(orig(5), 15);

    // calling open_with_hooks on an already-loaded library must fail cleanly without setting
    // original to replacement or leaking a refcount
    let mut second_hooks = [Hook::new("target_fn", hooked_target_fn as *mut c_void)];
    let err = unsafe { linker.open_with_hooks(&lib_path, OpenFlags::NOW, &mut second_hooks) }
        .expect_err("hooks on already-loaded library must error");
    assert_eq!(err.operation(), "dlopen_ext");
    assert!(second_hooks[0].original.is_null());

    lib.close().expect("close hooked library");

    // verify no refcount leaked, a fresh open_with_hooks succeeds now that lib is closed
    let mut third_hooks = [Hook::new("target_fn", hooked_target_fn as *mut c_void)];
    let reloaded = unsafe { linker.open_with_hooks(&lib_path, OpenFlags::NOW, &mut third_hooks) }
        .expect("re-opening with hooks after close should succeed");
    assert!(!third_hooks[0].original.is_null());
    reloaded.close().expect("close reloaded library");
}

extern "C" fn relocated_value_fn() -> i32 {
    99
}

#[test]
fn relocate_overrides_symbol_after_load() {
    let linker = Linker::init();
    let dir = TempDir::new("relocate");

    let lib_path = compile_so(
        dir.path(),
        "libmelon_t3_reloc.so",
        "libmelon_t3_reloc.so",
        r#"
        int value_fn(void) {
            return 7;
        }

        int read_value(void) {
            return value_fn();
        }
        "#,
        &[],
    );

    let lib = unsafe { linker.open(&lib_path, OpenFlags::NOW) }.expect("open library");

    let read_value: extern "C" fn() -> i32 =
        unsafe { lib.symbol("read_value").expect("lookup read_value") };
    assert_eq!(read_value(), 7);

    unsafe { lib.relocate([("value_fn", relocated_value_fn as *mut c_void)]) }
        .expect("relocate value_fn");

    let value_fn: extern "C" fn() -> i32 =
        unsafe { lib.symbol("value_fn").expect("lookup relocated value_fn") };
    assert_eq!(value_fn(), 99);
    assert_eq!(read_value(), 99);

    lib.close().expect("close relocated library");
}

extern "C" fn rust_base_mul(x: i32) -> i32 {
    x * 5
}

#[test]
fn resolves_transitive_dt_needed_via_ld_library_path() {
    let _guard = LD_PATH_LOCK.lock().expect("lock ld path");
    let linker = Linker::init();
    let base_dir = TempDir::new("chain-base");
    let mid_dir = TempDir::new("chain-mid");
    let top_dir = TempDir::new("chain-top");

    let base_stub = compile_so(
        base_dir.path(),
        "libmelon_t4_base.so",
        "libmelon_t4_base.so",
        "int base_mul(int x) { return x; }",
        &[],
    );

    let base_l = format!("-L{}", base_dir.path().display());
    let _mid_path = compile_so(
        mid_dir.path(),
        "libmelon_t4_mid.so",
        "libmelon_t4_mid.so",
        r#"
        extern int base_mul(int x);
        int mid_step(int x) { return base_mul(x) + 1; }
        "#,
        &[&base_l, "-Wl,--no-as-needed", "-lmelon_t4_base"],
    );

    let mid_l = format!("-L{}", mid_dir.path().display());
    let top_path = compile_so(
        top_dir.path(),
        "libmelon_t4_top.so",
        "libmelon_t4_top.so",
        r#"
        extern int mid_step(int x);
        int top_entry(int x) { return mid_step(x) * 10; }
        "#,
        &[&mid_l, "-Wl,--no-as-needed", "-lmelon_t4_mid"],
    );

    fs::remove_file(&base_stub).expect("remove base stub");

    let vbase = unsafe {
        linker.load_virtual_library(
            "libmelon_t4_base.so",
            [("base_mul", rust_base_mul as *mut c_void)],
        )
    }
    .expect("register base virtual library");

    linker
        .update_ld_library_path(mid_dir.path())
        .expect("update LD_LIBRARY_PATH");

    let top = unsafe { linker.open(&top_path, OpenFlags::NOW) }
        .expect("open top library resolving mid via LD_LIBRARY_PATH");

    let top_entry: extern "C" fn(i32) -> i32 =
        unsafe { top.symbol("top_entry").expect("lookup top_entry") };
    assert_eq!(top_entry(6), (6 * 5 + 1) * 10);

    top.close().expect("close top library");
    vbase.unload().expect("unload base virtual library");
}

const JNI_VERSION_1_6: i32 = 0x0001_0006;
const JNI_OK: i32 = 0;

static JNI_GET_ENV_VERSION: AtomicI32 = AtomicI32::new(0);
static JNI_LOG_CODE: AtomicI32 = AtomicI32::new(0);

#[repr(C)]
struct FakeJniInvokeInterface {
    reserved: [*const c_void; 3],
    destroy_java_vm: *const c_void,
    attach_current_thread: *const c_void,
    detach_current_thread: *const c_void,
    get_env: extern "C" fn(*mut c_void, *mut *mut c_void, i32) -> i32,
}

#[repr(C)]
struct FakeJavaVm {
    functions: *const FakeJniInvokeInterface,
}

extern "C" fn fake_get_env(_vm: *mut c_void, out_env: *mut *mut c_void, version: i32) -> i32 {
    JNI_GET_ENV_VERSION.store(version, Ordering::SeqCst);
    unsafe {
        *out_env = 0x1234usize as *mut c_void;
    }
    JNI_OK
}

extern "C" fn rust_android_log(code: i32) {
    JNI_LOG_CODE.store(code, Ordering::SeqCst);
}

#[test]
fn links_and_invokes_jni_onload_entry_point() {
    let linker = Linker::init();
    let dir = TempDir::new("jni-onload");

    let log_stub = compile_so(
        dir.path(),
        "libmelon_t5_log.so",
        "libmelon_t5_log.so",
        "void melon_log(int code) { (void)code; }",
        &[],
    );

    let dir_l = format!("-L{}", dir.path().display());
    let jni_path = compile_so(
        dir.path(),
        "libmelon_t5_jni.so",
        "libmelon_t5_jni.so",
        r#"
        extern void melon_log(int code);

        typedef int (*GetEnvFn)(void* vm, void** env, int version);

        int JNI_OnLoad(void* vm, void* reserved) {
            (void)reserved;
            void** vtable = *(void***)vm;
            GetEnvFn get_env = (GetEnvFn)vtable[6];
            void* env = 0;
            if (get_env(vm, &env, 0x00010006) != 0 || env == 0) {
                return -1;
            }
            melon_log(777);
            return 0x00010006;
        }
        "#,
        &[&dir_l, "-Wl,--no-as-needed", "-lmelon_t5_log"],
    );

    fs::remove_file(&log_stub).expect("remove log stub");

    JNI_GET_ENV_VERSION.store(0, Ordering::SeqCst);
    JNI_LOG_CODE.store(0, Ordering::SeqCst);

    let vlog = unsafe {
        linker.load_virtual_library(
            "libmelon_t5_log.so",
            [("melon_log", rust_android_log as *mut c_void)],
        )
    }
    .expect("register log virtual library");

    let lib = unsafe { linker.open(&jni_path, OpenFlags::NOW) }.expect("open JNI library");

    let jni_onload: extern "C" fn(*mut c_void, *mut c_void) -> i32 =
        unsafe { lib.symbol("JNI_OnLoad").expect("lookup JNI_OnLoad") };

    let vtable = FakeJniInvokeInterface {
        reserved: [ptr::null(); 3],
        destroy_java_vm: ptr::null(),
        attach_current_thread: ptr::null(),
        detach_current_thread: ptr::null(),
        get_env: fake_get_env,
    };
    let mut vm = FakeJavaVm { functions: &vtable };

    let version = jni_onload((&raw mut vm).cast::<c_void>(), ptr::null_mut());
    assert_eq!(version, JNI_VERSION_1_6);
    assert_eq!(JNI_GET_ENV_VERSION.load(Ordering::SeqCst), JNI_VERSION_1_6);
    assert_eq!(JNI_LOG_CODE.load(Ordering::SeqCst), 777);

    lib.close().expect("close JNI library");
    vlog.unload().expect("unload log virtual library");
}

extern "C" fn global_marker() -> i32 {
    314
}

#[test]
fn validates_errors_and_global_lookup() {
    let linker = Linker::init();

    let missing = unsafe { linker.open("/nonexistent/melon_missing_library.so", OpenFlags::NOW) }
        .expect_err("missing library must error");
    assert_eq!(missing.operation(), "dlopen");
    assert!(!missing.message().is_empty());

    let empty_name = unsafe { linker.load_virtual_library::<&str>("", []) }
        .expect_err("empty virtual library name must error");
    assert_eq!(empty_name.operation(), "load_virtual_library");

    let overlong_name = "a".repeat(4096);
    let too_long = unsafe { linker.load_virtual_library::<&str>(&overlong_name, []) }
        .expect_err("PATH_MAX basename must return Err instead of aborting");
    assert_eq!(too_long.operation(), "load_virtual_library");

    let null_sym =
        unsafe { linker.load_virtual_library("libmelon_t6_bad.so", [("bad", ptr::null_mut())]) }
            .expect_err("null symbol address must error");
    assert_eq!(null_sym.operation(), "load_virtual_library");

    let mut bad_hooks = [Hook::new("foo", ptr::null_mut())];
    let null_hook =
        unsafe { linker.open_with_hooks("/nonexistent/a.so", OpenFlags::NOW, &mut bad_hooks) }
            .expect_err("null hook replacement must error");
    assert_eq!(null_hook.operation(), "dlopen_ext");

    assert!(linker.dladdr(ptr::null()).is_none());

    let dir = TempDir::new("global");
    let global_path = compile_so(
        dir.path(),
        "libmelon_t6_global.so",
        "libmelon_t6_global.so",
        "int melon_t6_exported(void) { return 55; }",
        &[],
    );

    let lib = unsafe { linker.open(&global_path, OpenFlags::NOW | OpenFlags::GLOBAL) }
        .expect("open global library");

    let missing_sym = lib
        .symbol_raw("does_not_exist")
        .expect_err("missing symbol must error");
    assert_eq!(missing_sym.operation(), "dlsym");

    let found_global = linker
        .symbol_global("melon_t6_exported")
        .expect("RTLD_DEFAULT lookup finds RTLD_GLOBAL symbol");
    let exported: extern "C" fn() -> i32 =
        unsafe { ptr::read((&raw const found_global).cast::<extern "C" fn() -> i32>()) };
    assert_eq!(exported(), 55);

    let vlib = unsafe {
        linker.load_virtual_library(
            "libmelon_t6_vlib.so",
            [("marker", global_marker as *mut c_void)],
        )
    }
    .expect("register virtual library");
    let marker: extern "C" fn() -> i32 =
        unsafe { vlib.symbol("marker").expect("dlsym on virtual library") };
    assert_eq!(marker(), 314);

    lib.close().expect("close global library");
    vlib.unload().expect("unload virtual library");

    // Verify unresolved external symbol fails cleanly with Bionic's relocation error.
    let broken_path = compile_so(
        dir.path(),
        "libmelon_t6_unresolved.so",
        "libmelon_t6_unresolved.so",
        r#"
        extern int missing_external_symbol(void);
        int call_missing(void) { return missing_external_symbol(); }
        "#,
        &[],
    );
    let unresolved = unsafe { linker.open(&broken_path, OpenFlags::NOW) }
        .expect_err("unresolved symbol must fail dlopen");
    assert_eq!(unresolved.operation(), "dlopen");
    assert!(
        unresolved.message().contains("missing_external_symbol"),
        "expected missing symbol name in error, got: {}",
        unresolved.message()
    );
}

extern "C" fn retired_v1() -> i32 {
    11
}

extern "C" fn retired_v2() -> i32 {
    22
}

#[test]
fn dropping_busy_virtual_library_releases_after_dependent_closes() {
    let linker = Linker::init();
    let dir = TempDir::new("retired-vlib");

    let dep_stub = compile_so(
        dir.path(),
        "libmelon_t7_dep.so",
        "libmelon_t7_dep.so",
        "int dep_val(void) { return 0; }",
        &[],
    );

    let dir_l = format!("-L{}", dir.path().display());
    let plugin_path = compile_so(
        dir.path(),
        "libmelon_t7_plugin.so",
        "libmelon_t7_plugin.so",
        r#"
        extern int dep_val(void);
        int get_val(void) { return dep_val(); }
        "#,
        &[&dir_l, "-Wl,--no-as-needed", "-lmelon_t7_dep"],
    );

    fs::remove_file(&dep_stub).expect("remove stub");

    let vlib = unsafe {
        linker.load_virtual_library(
            "libmelon_t7_dep.so",
            [("dep_val", retired_v1 as *mut c_void)],
        )
    }
    .expect("register v1 virtual library");

    let plugin = unsafe { linker.open(&plugin_path, OpenFlags::NOW) }.expect("open plugin");

    // drop virtual library while plugin still depends on it
    drop(vlib);

    // dependent plugin must keep working until closed
    let get_val: extern "C" fn() -> i32 =
        unsafe { plugin.symbol("get_val").expect("lookup get_val") };
    assert_eq!(get_val(), 11);

    // closing the last dependent must reap the retired virtual library
    plugin.close().expect("close plugin");

    // re-opening must fail because libmelon_t7_dep.so was unloaded instead of leaked
    let missing = unsafe { linker.open(&plugin_path, OpenFlags::NOW) }
        .expect_err("retired virtual library should be unloaded after dependent closes");
    assert_eq!(missing.operation(), "dlopen");

    // re-registering the same soname with a new implementation must take effect
    let vlib2 = unsafe {
        linker.load_virtual_library(
            "libmelon_t7_dep.so",
            [("dep_val", retired_v2 as *mut c_void)],
        )
    }
    .expect("register v2 virtual library");
    let plugin2 = unsafe { linker.open(&plugin_path, OpenFlags::NOW) }.expect("open plugin v2");
    let get_val2: extern "C" fn() -> i32 =
        unsafe { plugin2.symbol("get_val").expect("lookup get_val v2") };
    assert_eq!(get_val2(), 22);

    plugin2.close().expect("close plugin v2");
    vlib2.unload().expect("unload v2 virtual library");
}
