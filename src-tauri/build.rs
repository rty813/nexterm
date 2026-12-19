fn main() {
    println!("cargo:rustc-check-cfg=cfg(nexterm_webview_lab)");
    println!("cargo:rerun-if-env-changed=NEXTERM_WEBVIEW_LAB");
    // RDPSND's optional native AAC decoder imports MFPlat. Resolve it only
    // after the runtime check in desktop/audio.rs so Windows N can start up
    // and negotiate bitmap graphics and non-AAC audio without the media pack.
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows")
        && std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc")
    {
        println!("cargo:rustc-link-arg=/DELAYLOAD:mfplat.dll");
        println!("cargo:rustc-link-arg=delayimp.lib");
        // The lib test harness does not inherit the Tauri binary's Common
        // Controls v6 manifest. Only the opt-in WebView2 test links its UI.
        if std::env::var("NEXTERM_WEBVIEW_LAB").as_deref() == Ok("1") {
            println!("cargo:rustc-cfg=nexterm_webview_lab");
            println!("cargo:rustc-link-arg=/MANIFEST:EMBED");
            let manifest = std::path::PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").unwrap())
                .join("src/desktop/lab/webview_test.manifest");
            println!("cargo:rerun-if-changed={}", manifest.display());
            println!("cargo:rustc-link-arg=/MANIFESTINPUT:{}", manifest.display());
        }
    }
    tauri_build::build()
}
