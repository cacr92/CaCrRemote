//! Generates MiniRTC bindings from the vendored header and links its static
//! library. Set MINIRTC_DIR / MINIRTC_BUILD_DIR when building out of tree.

use std::path::PathBuf;

/// Link against the target platform, not the build host, so `cargo check`
/// for another target does not emit Apple frameworks to it.
fn target_is_macos() -> bool {
    std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos")
}

fn main() {
    let root = std::env::var_os("MINIRTC_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../deps/minirtc"));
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
    // Windows builds MiniRTC as a DLL so its static third-party archives stay
    // out of the Rust final link; the other targets link the static library.
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        println!("cargo:rustc-link-lib=minirtc");
    } else {
        println!("cargo:rustc-link-lib=static=minirtc");
    }
    if target_is_macos() {
        println!("cargo:rustc-link-lib=c++");
        link_dependencies();
    }
}

/// Static libraries the MiniRTC objects reference.
///
/// xmake installs each dependency into
/// `~/.xmake/packages/<initial>/<package>/<version>/<hash>/lib`. The links are
/// declared here because the Rust test or executable is the final link step.
/// `MINIRTC_DEPS_DIR` overrides the package root for non-xmake builds.
#[cfg(target_os = "macos")]
const DEPENDENCIES: &[(&str, &[&str])] = &[
    ("cpuinfo", &["cpuinfo"]),
    ("dav1d", &["dav1d"]),
    (
        "glib",
        &[
            "glib-2.0",
            "gmodule-2.0",
            "gobject-2.0",
            "gthread-2.0",
            "gio-2.0",
        ],
    ),
    ("gssdp", &["gssdp-1.6"]),
    ("gupnp", &["gupnp-1.6"]),
    ("gupnp-igd", &["gupnp-igd-1.6"]),
    ("kcp", &["kcp"]),
    ("libdatachannel", &["datachannel"]),
    ("libffi", &["ffi"]),
    ("libintl", &["intl"]),
    ("libnice", &["nice"]),
    ("libopus", &["opus"]),
    ("libsoup", &["soup-3.0"]),
    ("libsrtp", &["srtp2"]),
    ("upnp-libxml2", &["xml2"]),
    ("libyuv", &["yuv"]),
    ("nghttp2", &["nghttp2"]),
    ("openfec", &["openfec"]),
    ("openh264", &["openh264"]),
    ("openssl3", &["ssl", "crypto"]),
    ("pcre2", &["pcre2-8", "pcre2-posix"]),
    ("sqlite3", &["sqlite3"]),
    ("svt-av1", &["SvtAv1Enc"]),
    ("upnp-libpsl", &["psl"]),
    ("usrsctp", &["usrsctp"]),
];

#[cfg(target_os = "macos")]
fn link_dependencies() {
    let root = std::env::var_os("MINIRTC_DEPS_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(std::env::var("HOME").expect("HOME")).join(".xmake/packages")
        });
    for (package, libraries) in DEPENDENCIES {
        let initial = package.chars().next().expect("package name");
        let Some(directory) =
            newest_library_directory(&root.join(initial.to_string()).join(package))
        else {
            panic!(
                "MiniRTC dependency `{package}` is not installed under {}; \
                 run `xmake build minirtc` in deps/minirtc first",
                root.display()
            );
        };
        println!("cargo:rustc-link-search=native={}", directory.display());
        for library in *libraries {
            println!("cargo:rustc-link-lib={library}");
        }
    }
    for library in ["z", "dl", "pthread", "resolv", "iconv"] {
        println!("cargo:rustc-link-lib={library}");
    }
    for framework in [
        "AppKit",
        "CoreFoundation",
        "CoreMedia",
        "CoreServices",
        "CoreVideo",
        "Foundation",
        "Security",
        "SystemConfiguration",
        "VideoToolbox",
    ] {
        println!("cargo:rustc-link-lib=framework={framework}");
    }
}

/// Accepts the installed `<version>/<hash>/lib` layout, preferring the newest
/// version when several are present.
#[cfg(target_os = "macos")]
fn newest_library_directory(package: &std::path::Path) -> Option<PathBuf> {
    let mut directories: Vec<PathBuf> = std::fs::read_dir(package)
        .ok()?
        .filter_map(|version| std::fs::read_dir(version.ok()?.path()).ok())
        .flatten()
        .filter_map(|hash| hash.ok())
        .map(|hash| hash.path().join("lib"))
        .filter(|lib| lib.is_dir())
        .collect();
    directories.sort();
    directories.pop()
}

#[cfg(not(target_os = "macos"))]
fn link_dependencies() {}
