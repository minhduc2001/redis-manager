fn main() {
    // The IPC tests (tests/*.rs) build the app on Tauri's mock runtime, which
    // needs the Common-Controls v6 manifest like the app binary (tauri-build
    // embeds it in `bins` only). Applies to integration-test targets only.
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        let manifest = std::path::Path::new(&std::env::var("CARGO_MANIFEST_DIR").unwrap()).join("tests/windows-test-manifest.xml");
        println!("cargo:rerun-if-changed={}", manifest.display());
        println!("cargo:rustc-link-arg-tests=/MANIFEST:EMBED");
        println!("cargo:rustc-link-arg-tests=/MANIFESTINPUT:{}", manifest.display());
    }
    tauri_build::build()
}
