use flate2::{write::GzEncoder, Compression};
use std::{env, fs::File, io, path::PathBuf};

fn compress_stock_soundfont() -> io::Result<()> {
    let source = "soundfonts/soundfont.sf2";
    println!("cargo:rerun-if-changed={source}");
    let output = PathBuf::from(env::var_os("OUT_DIR").expect("Cargo sets OUT_DIR"))
        .join("stock-soundfont.sf2.gz");
    let mut input = File::open(source)?;
    let mut encoder = GzEncoder::new(File::create(output)?, Compression::new(3));
    io::copy(&mut input, &mut encoder)?;
    encoder.finish()?;
    Ok(())
}

fn main() {
    // The Android FluidSynth native libraries are built against the NDK shared
    // C++ runtime. Ensure the Rust cdylib records libc++_shared.so as a direct
    // dependency so Android's dynamic linker loads it before resolving C++ ABI
    // symbols such as __cxa_pure_virtual.
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("android") {
        println!("cargo:rustc-link-lib=dylib=c++_shared");
        compress_stock_soundfont().expect("Could not compress the bundled SoundFont");
    }

    tauri_build::build()
}
