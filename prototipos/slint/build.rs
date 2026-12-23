fn main() {
    // MenuBar no puede ir en un `if`, y en Linux pintaría una barra que no queremos: solo se añade en macOS.
    let mut ui = std::fs::read_to_string("ui/app.slint").unwrap();
    if std::env::var("CARGO_CFG_TARGET_OS").unwrap() == "macos" {
        ui = ui.replace("// MENU", r#"MenuBar { Menu { title: "XFDefrag"; MenuItem { title: "Salir de XFDefrag"; role: quit; activated => { root.ask-quit(); } } } }"#);
    }
    std::fs::write("ui/app-gen.slint", ui).unwrap();
    println!("cargo::rerun-if-changed=ui");
    slint_build::compile("ui/app-gen.slint").unwrap();
}
