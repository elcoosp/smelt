//! W64 live hot-reload demo: the flagship S3 loop — 100 hot patches of
//! one long-lived function symbol, the caller's state word preserved
//! across every patch, the GOT entry constant, zero restarts.
//!
//! Each version's body is real machine code for the host ISA and returns
//! `a + b + version`, so every row of the timeline identifies the exact
//! version the caller's handle observed through the GOT entry.
//!
//! ```sh
//! cargo run -p smelt-image --example live_hot_reload_demo
//! ```

use std::time::Instant;

use smelt_cas::{EntryHandle, Ingot, IngotBuilder, Isa, Key};
use smelt_image::{dev_image_for, host_isa};

/// The one long-lived symbol every version replaces.
const HOT_SYMBOL: u64 = 0x6400;
/// The second arriving word — a runtime operand, not state the image holds.
const SALT: u64 = 0x5A17;
/// The flagship loop's patch count.
const PATCHES: u64 = 100;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let isa = host_isa();
    let mut image = dev_image_for(isa)?;
    let first = image.link(&version_ingot(isa, 0))?;
    let got_entry = first.got_entry;
    let handle = image.entry_handle(HOT_SYMBOL)?;
    println!(
        "W64 live hot-reload demo: isa {}, symbol {HOT_SYMBOL:#x}, GOT entry {got_entry}",
        isa_name(isa)
    );
    println!("version  returned   state  patch_us");

    // The long-lived process's state word lives in the caller, never in
    // the image; one tick per patch iteration.
    let mut state: u64 = 0;
    let mut latencies = Vec::with_capacity(usize::try_from(PATCHES).unwrap_or(0));
    let wall = Instant::now();
    for version in 1..=PATCHES {
        state = state.wrapping_add(1);
        let started = Instant::now();
        image.hot_patch(HOT_SYMBOL, &version_ingot(isa, version))?;
        let returned = call(&handle, state, SALT, isa);
        let latency = started.elapsed();
        latencies.push(latency);
        println!(
            "{version:>7}  {returned:<9}  {state:<5}  {}",
            latency.as_micros()
        );
        assert_eq!(
            returned,
            state.wrapping_add(SALT).wrapping_add(version),
            "the caller sees version {version} through the same GOT entry"
        );
    }
    let total_wall = wall.elapsed();
    latencies.sort_unstable();
    let p50 = latencies[latencies.len() / 2];
    let patched_total: std::time::Duration = latencies.iter().sum();
    let average = patched_total / u32::try_from(latencies.len()).expect("the patch count fits u32");
    println!(
        "{PATCHES} patches, {} versions, state {} preserved, GOT entry {} constant, 0 restarts",
        PATCHES + 1,
        state,
        got_entry
    );
    println!(
        "total wall {} µs, patch-to-visible avg {} µs p50 {} µs",
        total_wall.as_micros(),
        average.as_micros(),
        p50.as_micros()
    );
    Ok(())
}

fn isa_name(isa: Isa) -> &'static str {
    match isa {
        Isa::Aarch64 => "aarch64",
        Isa::X86_64 => "x86-64",
    }
}

fn version_body(isa: Isa, version: u64) -> Vec<u8> {
    let version_word = u32::try_from(version).expect("the version fits the encoding's immediate");
    match isa {
        Isa::Aarch64 => {
            let mut body = Vec::with_capacity(12);
            // add x0, x0, x1
            body.extend_from_slice(&0x8B01_0000_u32.to_le_bytes());
            // add x0, x0, #version (imm12, shift 0)
            body.extend_from_slice(&(0x9100_0000_u32 | (version_word << 10)).to_le_bytes());
            // ret
            body.extend_from_slice(&0xD65F_03C0_u32.to_le_bytes());
            body
        }
        Isa::X86_64 => {
            let imm8 = u8::try_from(version_word).expect("the version fits the imm8 encoding");
            vec![
                // lea rax, [rdi + rsi]
                0x48, 0x8D, 0x04, 0x37, // add rax, imm8
                0x48, 0x83, 0xC0, imm8, // ret
                0xC3,
            ]
        }
    }
}

fn version_ingot(isa: Isa, version: u64) -> Ingot {
    let key = Key::domain(
        "smelt image w64 live hot reload",
        &[&HOT_SYMBOL.to_le_bytes(), &version.to_le_bytes()],
    );
    let mut builder = IngotBuilder::new(key);
    builder.symbol(HOT_SYMBOL);
    builder.code(&version_body(isa, version));
    builder.rodata(&version.to_le_bytes());
    builder.finish().expect("the version ingot builds")
}

fn call(handle: &EntryHandle, a: u64, b: u64, isa: Isa) -> u64 {
    match isa {
        Isa::Aarch64 => handle.call_aarch64_words(a, b),
        Isa::X86_64 => handle.call_x86_64_words(a, b),
    }
}
