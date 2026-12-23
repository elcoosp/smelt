//! Resolve the v0-mangled name of the executing process's stock
//! `core::panicking::panic` from the target's own libstd dylib.
//!
//! The forged panic edge binds that body process-locally, and the name's
//! crate disambiguator hashes the whole standard-library build graph, so it
//! cannot be spelled in source. The script searches the target sysroot's
//! `libstd-*.dylib` symbol table (macOS only) and hands the name to the
//! runtime through `SMELT_STOCK_PANIC_SYMBOL`; a lane or toolchain where the
//! search finds nothing simply leaves the variable unset, and the runtime
//! reports its honest miss.

use std::path::Path;
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("macos") {
        return;
    }
    if let Some(symbol) = stock_panic_symbol() {
        println!("cargo:rustc-env=SMELT_STOCK_PANIC_SYMBOL={symbol}");
    }
}

/// The dlsym spelling of the stock panic symbol: the Mach-O name with its
/// one C-prefix underscore removed, or `None` when the search cannot run.
fn stock_panic_symbol() -> Option<String> {
    let rustc = std::env::var("RUSTC").unwrap_or_else(|_| "rustc".to_owned());
    let target = std::env::var("TARGET").ok()?;
    let output = Command::new(rustc)
        .args(["--print", "sysroot"])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let sysroot = String::from_utf8(output.stdout).ok()?;
    let libdir = Path::new(sysroot.trim())
        .join("lib")
        .join("rustlib")
        .join(target)
        .join("lib");
    for entry in std::fs::read_dir(libdir).ok()?.flatten() {
        let file = entry.file_name();
        let file = file.to_string_lossy();
        if !(file.starts_with("libstd-") && file.ends_with(".dylib")) {
            continue;
        }
        let nm = Command::new("nm")
            .arg("-gU")
            .arg(entry.path())
            .output()
            .ok()?;
        if !nm.status.success() {
            continue;
        }
        let text = String::from_utf8_lossy(&nm.stdout);
        for line in text.lines() {
            let Some(symbol) = line.split_whitespace().last() else {
                continue;
            };
            if symbol.ends_with("4core9panicking5panic") {
                return Some(symbol.strip_prefix('_').unwrap_or(symbol).to_owned());
            }
        }
    }
    None
}
