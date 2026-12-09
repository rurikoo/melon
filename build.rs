use std::{
    env, fs,
    path::{Path, PathBuf},
};

fn emit_rerun_recursive(path: &Path) {
    println!("cargo:rerun-if-changed={}", path.display());

    if let Ok(entries) = fs::read_dir(path) {
        for entry in entries.flatten() {
            let child = entry.path();
            if child.file_name().is_some_and(|n| n == ".git") {
                continue;
            }
            if child.is_dir() {
                emit_rerun_recursive(&child);
            } else {
                println!("cargo:rerun-if-changed={}", child.display());
            }
        }
    }
}

fn main() {
    let target_os = env::var("CARGO_CFG_TARGET_OS").expect("CARGO_CFG_TARGET_OS is set by Cargo");
    if target_os != "linux" {
        panic!("melon only supports Linux targets, got: {target_os}");
    }

    let manifest_dir =
        PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR is set"));
    let linker_dir = manifest_dir.join("third_party/mcpe-linker");

    for path in [
        manifest_dir.join("CMakeLists.txt"),
        manifest_dir.join("include/melon.h"),
        manifest_dir.join("cpp/bridge.cpp"),
        manifest_dir.join("cpp/gcc_compat.hpp"),
        linker_dir.join("CMakeLists.txt"),
    ] {
        assert!(
            path.is_file(),
            "required build file is missing: {}\ncheck your repository and submodules",
            path.display()
        );
        println!("cargo:rerun-if-changed={}", path.display());
    }

    for dir in [
        linker_dir.join("src"),
        linker_dir.join("include"),
        linker_dir.join("public_include"),
        linker_dir.join("bionic/linker"),
        linker_dir.join("bionic/libdl"),
        linker_dir.join("core/base"),
        linker_dir.join("core/liblog"),
        linker_dir.join("core/libziparchive"),
    ] {
        if dir.is_dir() {
            emit_rerun_recursive(&dir);
        }
    }

    let dst = cmake::Config::new(&manifest_dir)
        .define("BUILD_SHARED_LIBS", "OFF")
        .define("CMAKE_POSITION_INDEPENDENT_CODE", "ON")
        .define("CMAKE_INSTALL_LIBDIR", "lib")
        .build();

    let lib_dir = dst.join("lib");
    for lib in ["melon_bridge", "linker"] {
        assert!(
            lib_dir.join(format!("lib{lib}.a")).is_file(),
            "expected static library lib{lib}.a in {}",
            lib_dir.display()
        );
    }

    println!("cargo:rustc-link-search=native={}", lib_dir.display());
    println!("cargo:rustc-link-lib=static=melon_bridge");
    println!("cargo:rustc-link-lib=static=linker");
    println!("cargo:rustc-link-lib=dylib=stdc++");
    println!("cargo:rustc-link-lib=dylib=z");
    println!("cargo:rustc-link-lib=dylib=pthread");
}
