fn main() {
    // build.rs runs on the HOST: CARGO_CFG_TARGET_OS says what is being BUILT (cfg! would describe the
    // build machine and make a Windows build try to compile Objective-C).
    if std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default() == "macos" {
        println!("cargo:rerun-if-changed=native/macos_shim.m");
        cc::Build::new()
            .file("native/macos_shim.m")
            .flag("-fobjc-arc")
            .flag("-mmacosx-version-min=13.3")
            .flag("-Wall")
            .compile("phdeskai_shim");
        println!("cargo:rustc-link-lib=framework=AppKit");
    }
    tauri_build::build()
}
