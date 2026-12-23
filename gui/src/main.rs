// SPDX-License-Identifier: MIT
#[cfg(test)]
mod app_test;
mod flow;
mod gaps;
mod i18n;
mod map;
mod queue;
mod remaining;
#[cfg(test)]
mod testing;
mod view;

slint::include_modules!();

fn main() {
    AppWindow::new().unwrap().run().unwrap();
}
