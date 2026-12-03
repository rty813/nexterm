fn main() {
    // tauri-build does not watch the icon files: without this a changed icon is not embedded
    // (exe resource, window and tray icon) until the crate is rebuilt for another reason.
    println!("cargo:rerun-if-changed=icons");
    tauri_build::build()
}
