// SPDX-License-Identifier: MIT
fn main() {
    // Two windows with the same inside: only macOS has a menu bar, and Slint's
    // MenuBar cannot go in an `if` (on Linux it would draw one).
    let mac = std::env::var("CARGO_CFG_TARGET_OS").unwrap() == "macos";
    let window = if mac {
        "ui/app-macos.slint"
    } else {
        "ui/app.slint"
    };
    // the tests read what the window says through it
    let debug = std::env::var("PROFILE").unwrap() == "debug";
    let config = slint_build::CompilerConfiguration::new().with_debug_info(debug);
    slint_build::compile_with_config(window, config).unwrap();
}
