//! Builds SVT-AV1 and dav1d from pinned sources, as static libraries, so that
//! the binaries need nothing more from the system. Needs CMake, Meson, Ninja
//! and NASM (dev/Containerfile, dev/release/deps.sh).
//!
//! Sources are downloaded once, checked against their SHA-256, and kept in
//! $WAYRECALL_SOURCES, or $XDG_CACHE_HOME/wayrecall-sources, or ~/.cache: a
//! file already there with the right hash is not downloaded again.

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use sha2::{Digest, Sha256};

struct Source {
    name: &'static str,
    url: &'static str,
    sha256: &'static str,
    /// Directory the archive unpacks to.
    dir: &'static str,
}

const SVT_AV1: Source = Source {
    name: "SVT-AV1-v4.3.0.tar.gz",
    url: "https://gitlab.com/AOMediaCodec/SVT-AV1/-/archive/v4.3.0/SVT-AV1-v4.3.0.tar.gz",
    sha256: "95ce8fc2381ba707e65ac8b9b2e165915bfbe9cd4d2f7b0f58d64ce31bd98f6d",
    dir: "SVT-AV1-v4.3.0",
};

const DAV1D: Source = Source {
    name: "dav1d-1.5.5.tar.xz",
    url: "https://downloads.videolan.org/pub/videolan/dav1d/1.5.5/dav1d-1.5.5.tar.xz",
    sha256: "ca96b1d0ba3f01f55de7231d775892b64994ba061aaeeaaa4f662a390b3abf9e",
    dir: "dav1d-1.5.5",
};

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=wrapper.h");
    println!("cargo:rerun-if-env-changed=WAYRECALL_SOURCES");
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());

    let svt = build_svt(&unpack(&SVT_AV1, &out), &out);
    let dav1d = build_dav1d(&unpack(&DAV1D, &out), &out);

    println!(
        "cargo:rustc-link-search=native={}",
        svt.join("lib").display()
    );
    println!(
        "cargo:rustc-link-search=native={}",
        dav1d.join("lib").display()
    );
    println!("cargo:rustc-link-lib=static=SvtAv1Enc");
    println!("cargo:rustc-link-lib=static=dav1d");
    println!("cargo:rustc-link-lib=pthread");
    println!("cargo:rustc-link-lib=m");

    bindgen::Builder::default()
        .header("wrapper.h")
        .clang_arg(format!("-I{}", svt.join("include").display()))
        .clang_arg(format!("-I{}", dav1d.join("include").display()))
        .allowlist_function("svt_av1_.*|dav1d_.*")
        .allowlist_type("Eb.*|Dav1d.*")
        .allowlist_var("EB_.*|DAV1D_.*")
        .derive_default(true)
        .layout_tests(false)
        .generate()
        .expect("bindings for SVT-AV1 and dav1d")
        .write_to_file(out.join("bindings.rs"))
        .expect("writing the bindings");
}

fn build_svt(src: &Path, out: &Path) -> PathBuf {
    cmake::Config::new(src)
        .out_dir(out.join("svt"))
        .profile("Release")
        .define("BUILD_SHARED_LIBS", "OFF")
        .define("BUILD_APPS", "OFF")
        .define("BUILD_TESTING", "OFF")
        .define("CMAKE_INSTALL_LIBDIR", "lib")
        .define("CMAKE_POSITION_INDEPENDENT_CODE", "ON")
        // LTO objects would reach Rust's linker as compiler bytecode.
        .define("SVT_AV1_LTO", "OFF")
        .define("LOG_QUIET", "ON")
        .define("EXCLUDE_HASH", "ON")
        .build()
}

fn build_dav1d(src: &Path, out: &Path) -> PathBuf {
    let prefix = out.join("dav1d");
    let build = out.join("dav1d-build");
    if !build.join("build.ninja").exists() {
        run(Command::new("meson")
            .arg("setup")
            .arg(&build)
            .arg(src)
            .arg(format!("--prefix={}", prefix.display()))
            .args([
                "--libdir=lib",
                "--buildtype=release",
                "--default-library=static",
                "-Db_staticpic=true",
                "-Dbitdepths=8",
                "-Denable_tools=false",
                "-Denable_examples=false",
                "-Denable_tests=false",
                "-Denable_docs=false",
                "-Dlogging=false",
            ]));
    }
    run(Command::new("ninja").arg("-C").arg(&build).arg("install"));
    prefix
}

/// The unpacked source, downloaded and checked if needed.
fn unpack(source: &Source, out: &Path) -> PathBuf {
    let dir = out.join(source.dir);
    if dir.exists() {
        return dir;
    }
    let archive = fetch(source);
    run(Command::new("tar")
        .arg("-xf")
        .arg(&archive)
        .arg("-C")
        .arg(out));
    assert!(
        dir.exists(),
        "{} did not unpack to {}",
        source.name,
        source.dir
    );
    dir
}

fn fetch(source: &Source) -> PathBuf {
    let cache = env::var_os("WAYRECALL_SOURCES")
        .map(PathBuf::from)
        .or_else(|| {
            env::var_os("XDG_CACHE_HOME").map(|d| PathBuf::from(d).join("wayrecall-sources"))
        })
        .or_else(|| env::var_os("HOME").map(|d| PathBuf::from(d).join(".cache/wayrecall-sources")))
        .expect("no place for downloaded sources: set WAYRECALL_SOURCES");
    fs::create_dir_all(&cache).unwrap();
    let path = cache.join(source.name);
    if path.exists() && sha256(&path) == source.sha256 {
        return path;
    }
    let partial = cache.join(format!("{}.part", source.name));
    run(Command::new("curl")
        .args(["-sSfL", "--retry", "3", "-o"])
        .arg(&partial)
        .arg(source.url));
    let got = sha256(&partial);
    assert_eq!(
        got, source.sha256,
        "{} does not match its SHA-256",
        source.url
    );
    fs::rename(&partial, &path).unwrap();
    path
}

fn sha256(path: &Path) -> String {
    let digest = Sha256::digest(fs::read(path).unwrap());
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

fn run(command: &mut Command) {
    let status = command
        .status()
        .unwrap_or_else(|e| panic!("{command:?}: {e} (is it installed?)"));
    assert!(status.success(), "{command:?}: {status}");
}
