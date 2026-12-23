// SPDX-License-Identifier: MIT
//! Compiles the window (ui/) and writes the third-party notices that the app
//! shows (src/notices.rs): `$OUT_DIR/third_party.rs`, one `(names, text)` per
//! distinct licence text. Only in release builds: in the others the list is
//! empty.
use std::path::Path;
use std::{env, fs};

#[allow(dead_code)] // tests/third_party.rs uses the rest
#[path = "third_party.rs"]
mod third_party;

fn main() {
    let os = env::var("CARGO_CFG_TARGET_OS").unwrap();
    // Two windows with the same inside: only macOS has a menu bar, and Slint's
    // MenuBar cannot go in an `if` (on Linux it would draw one).
    let ui = if os == "macos" {
        "ui/app-macos.slint"
    } else {
        "ui/app.slint"
    };
    // the tests read what the window says through it
    let debug = env::var("PROFILE").unwrap() == "debug";
    let config = slint_build::CompilerConfiguration::new().with_debug_info(debug);
    slint_build::compile_with_config(ui, config).unwrap();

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
