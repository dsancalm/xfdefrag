// SPDX-License-Identifier: MIT
mod flow;
mod gaps;
mod i18n;
mod queue;
mod remaining;

slint::include_modules!();

fn main() {
    AppWindow::new().unwrap().run().unwrap();
}
