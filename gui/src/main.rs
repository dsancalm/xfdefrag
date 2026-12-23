// SPDX-License-Identifier: MIT
mod flow;
mod gaps;
mod i18n;
mod map;
mod queue;
mod remaining;
mod view;

slint::include_modules!();

fn main() {
    AppWindow::new().unwrap().run().unwrap();
}
