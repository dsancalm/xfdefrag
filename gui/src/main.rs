// SPDX-License-Identifier: MIT
mod map;
slint::include_modules!();

fn main() {
    AppWindow::new().unwrap().run().unwrap();
}
