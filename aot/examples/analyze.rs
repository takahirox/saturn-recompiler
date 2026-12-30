//! Analyze a local image with the same Rust code used in the browser.
//! Never saves the generated code or any media data to disk.
use orbit_aot::StaticImage;
use sha2::{Digest, Sha256};
use std::fs::File;
use std::io::Read;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args_os().skip(1);
    let file = File::open(args.next().ok_or("analyze IMAGE [BIOS]")?)?;
    let mut rom = Vec::new();
    if let Some(path) = args.next() {
        File::open(path)?.take(524289).read_to_end(&mut rom)?;
        if rom.len() != 524288 {
            return Err("expected 512 KiB BIOS".into());
        }
    }
    let plan = StaticImage::analyze(Box::new(file), &rom)?;
    let wasm = plan.compile();
    if !wasm.starts_with(b"\0asm\x01\0\0\0") {
        return Err("expected Wasm".into());
    }
    println!(
        "{} blocks, {} bytes, {:x}",
        plan.block_count(),
        wasm.len(),
        Sha256::digest(&wasm)
    );
    Ok(())
}
