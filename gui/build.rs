// SPDX-License-Identifier: MIT
//! Compiles the window (ui/) and writes the third-party notices that the app
//! shows (src/notices.rs) to `$OUT_DIR/third_party.rs`, one `(names, text)` per
//! distinct licence text. The list is only filled in release builds. In the
//! others it is empty. On Windows it also puts the icon, the version and the
//! manifest inside the program.
use std::path::Path;
use std::{env, fs};

#[allow(dead_code)] // tests/third_party.rs uses the rest
#[path = "third_party.rs"]
mod third_party;

fn main() {
    let os = env::var("CARGO_CFG_TARGET_OS").unwrap();
    // There are two windows with the same content because only macOS has a menu
    // bar, and Slint's MenuBar cannot go in an `if` (on Linux it would draw
    // one).
    let ui = if os == "macos" {
        "ui/app-macos.slint"
    } else {
        "ui/app.slint"
    };
    // the tests use it to read the text of the window
    let debug = env::var("PROFILE").unwrap() == "debug";
    let config = slint_build::CompilerConfiguration::new().with_debug_info(debug);
    slint_build::compile_with_config(ui, config).unwrap();

    if os == "windows" {
        winresource::WindowsResource::new()
            .set_icon("icons/icon.ico")
            .set("ProductName", "XFDefrag")
            .set("FileDescription", "XFDefrag") // the name the user sees when asked
            .set("LegalCopyright", "MIT")
            .set_manifest_file("windows.manifest")
            .compile()
            .unwrap();
        // with the compiler of Microsoft, for `load_config` in src/windows.rs
        if env::var("CARGO_CFG_TARGET_ENV").unwrap() == "msvc" {
            println!("cargo::rustc-link-arg=/DEPENDENTLOADFLAG:0x800");
        }
    }

    println!("cargo::rerun-if-changed=windows.manifest");
    println!("cargo::rerun-if-changed=build.rs");
    println!("cargo::rerun-if-changed=third_party.rs");
    println!("cargo::rerun-if-changed=Cargo.lock");
    println!("cargo::rerun-if-changed=licenses");
    let groups = if debug {
        Vec::new()
    } else {
        third_party::notices(&os)
    };
    let out = Path::new(&env::var("OUT_DIR").unwrap()).join("third_party.rs");
    let groups = groups
        .iter()
        .map(|(names, text)| format!("(&{names:?}, {text:?}),\n"));
    fs::write(out, format!("&[{}]", groups.collect::<String>())).unwrap();
}
