//! Compiles TestDisk/PhotoRec's C sources (vendor/testdisk) and Oopsie's shim into one static
//! library. `sources.txt` lists the C files: PhotoRec's carving core, file signatures, disk and
//! file system helpers, without the ncurses or Qt front ends and without dfxml.c (the shim
//! provides those hooks).

use std::env;
use std::fs;
use std::path::PathBuf;

fn main() {
    let manifest = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap_or_default());
    let vendor = manifest.join("../../vendor/testdisk/src");
    let out = PathBuf::from(env::var("OUT_DIR").unwrap_or_default());
    let target_os = env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();

    let config = match target_os.as_str() {
        "macos" => "config-macos.h",
        "windows" => "config-windows.h",
        _ => "config-linux.h",
    };
    let config_dir = out.join("config");
    let _ = fs::create_dir_all(&config_dir);
    if let Err(e) = fs::copy(
        manifest.join("config").join(config),
        config_dir.join("config.h"),
    ) {
        println!("cargo:warning=missing {config}: {e}");
    }

    let list = fs::read_to_string(manifest.join("sources.txt")).unwrap_or_default();
    let mut build = cc::Build::new();
    build
        .include(&config_dir)
        .include(&vendor)
        .include(manifest.join("shim"))
        .define("HAVE_CONFIG_H", None)
        .warnings(false)
        .extra_warnings(false)
        .flag_if_supported("-w")
        .flag_if_supported("-fno-strict-aliasing")
        .opt_level(2);
    if let Ok(z) = env::var("DEP_Z_INCLUDE") {
        build.include(z);
    }
    for name in list.lines().map(str::trim).filter(|l| !l.is_empty()) {
        build.file(vendor.join(name));
    }
    build.file(manifest.join("shim/oopsie_carve.c"));
    build.compile("oopsie_photorec");

    println!("cargo:rerun-if-changed=sources.txt");
    println!("cargo:rerun-if-changed=shim");
    println!("cargo:rerun-if-changed=config");
    if target_os == "macos" {
        println!("cargo:rustc-link-lib=framework=CoreFoundation");
        println!("cargo:rustc-link-lib=framework=IOKit");
    }
    if target_os == "windows" {
        println!("cargo:rustc-link-lib=uuid");
        println!("cargo:rustc-link-lib=ole32");
    }
}
