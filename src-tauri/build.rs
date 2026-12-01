fn main() {
    // The Android FluidSynth native libraries are built against the NDK shared
    // C++ runtime. Ensure the Rust cdylib records libc++_shared.so as a direct
    // dependency so Android's dynamic linker loads it before resolving C++ ABI
    // symbols such as __cxa_pure_virtual.
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("android") {
        println!("cargo:rustc-link-lib=dylib=c++_shared");
    }

    tauri_build::build()
}
