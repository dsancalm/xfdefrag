// SPDX-License-Identifier: MIT
fn main() {
    // Two windows with the same inside: only macOS has a menu bar, and Slint's
    // MenuBar cannot go in an `if` (on Linux it would draw one).
    let mac = std::env::var("CARGO_CFG_TARGET_OS").unwrap() == "macos";
    slint_build::compile(if mac {
        "ui/app-macos.slint"
    } else {
        "ui/app.slint"
    })
    .unwrap();
}
