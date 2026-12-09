//! Generates MiniRTC bindings from the submodule header and links its static
//! library. Set MINIRTC_DIR / MINIRTC_BUILD_DIR when building out of tree.

use std::path::PathBuf;

fn main() {
    let root = std::env::var_os("MINIRTC_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../deps/submodules/minirtc"));
    let header = root.join("src/api/minirtc.h");
    println!("cargo:rerun-if-changed={}", header.display());
    println!("cargo:rerun-if-env-changed=MINIRTC_DIR");
    println!("cargo:rerun-if-env-changed=MINIRTC_BUILD_DIR");

    let bindings = bindgen::Builder::default()
        .header(header.to_string_lossy())
        .clang_arg("-x")
        .clang_arg("c++")
        .clang_arg("-std=c++17")
        .clang_arg(format!("-I{}", root.join("src/api").display()))
        .clang_arg(format!("-I{}", root.join("src/common").display()))
        .allowlist_function("MiniRtc.*")
        .allowlist_type("MiniRtc.*")
        .allowlist_var("MiniRtc.*")
        .layout_tests(false)
        .generate()
        .expect("MiniRTC header must be bindgen-compatible");
    bindings
        .write_to_file(PathBuf::from(std::env::var("OUT_DIR").unwrap()).join("bindings.rs"))
        .expect("write bindings");

    let build = std::env::var_os("MINIRTC_BUILD_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| root.join("build/macosx/arm64/release"));
    println!("cargo:rustc-link-search=native={}", build.display());
    println!("cargo:rustc-link-lib=static=minirtc");
    #[cfg(target_os = "macos")]
    println!("cargo:rustc-link-lib=c++");
}
