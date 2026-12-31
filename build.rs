//! Add version information and an icon to the programs for Windows, shown in
//! their properties and by the file explorer.

use std::env;

/// Name and description of each program.
const PROGRAMS: [(&str, &str); 2] = [
    ("ps5-wakeup", "Wake up a PS5 (command line)"),
    ("ps5-wakeup-gui", "Wake up a PS5"),
];
/// Rendered from `icon.svg`, in several sizes.
const ICON: &str = "assets/icon.ico";
const AUTHORS: &str = "The ps5-wakeup authors";
/// English (United States).
const LANGUAGE: u16 = 0x0409;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed={ICON}");

    // The system the programs are built for, not the one building them.
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    // The version is the one of the package.
    for (name, description) in PROGRAMS {
        let file_name = format!("{name}.exe");
        winresource::WindowsResource::new()
            .set_language(LANGUAGE)
            .set_icon(ICON)
            .set("ProductName", "ps5-wakeup")
            .set("FileDescription", description)
            .set("InternalName", name)
            .set("OriginalFilename", &file_name)
            .set("CompanyName", AUTHORS)
            .set("LegalCopyright", &format!("Copyright (c) 2026 {AUTHORS}"))
            .compile_for(name)
            .unwrap_or_else(|e| panic!("cannot add resources to {file_name}: {e}"));
    }
}
