//! Embeds the pinned toolchain's libdir as an rpath so the plugin dylib
//! and its test binaries find the rustc private dylibs
//! (`librustc_driver-*.so`) without a per-shell `LD_LIBRARY_PATH`, and
//! names the same libdir as the native link-search path the `-lLLVM-*`
//! resolution needs (the dylib link emits `-lLLVM-<ver>` beside the
//! `rustc_driver` dependency; a bootstrapped prefix carries the LLVM lib
//! beside the driver in that libdir and needs this search path). The
//! toolchain is the one `rustc --print sysroot` resolves to under the
//! workspace's `rust-toolchain.toml` pin.

fn main() {
    let Ok(output) = std::process::Command::new("rustc")
        .arg("--print")
        .arg("sysroot")
        .output()
    else {
        return;
    };
    if !output.status.success() {
        return;
    }
    let sysroot = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    if sysroot.is_empty() {
        return;
    }
    println!("cargo:rustc-link-arg=-Wl,-rpath,{sysroot}/lib");
    println!("cargo:rustc-link-search=native={sysroot}/lib");
}
