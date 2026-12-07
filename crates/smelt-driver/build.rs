//! Embeds the pinned toolchain's libdir as an rpath so binaries that link
//! the rustc private crates (`smelt-driver`, the `smelt` CLI, their test
//! binaries) find `librustc_driver-*.so` without a per-shell
//! `LD_LIBRARY_PATH`. The toolchain is the one `rustc --print sysroot`
//! resolves to under the workspace's `rust-toolchain.toml` pin.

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
    println!("cargo:rustc-link-arg-bins=-Wl,-rpath,{sysroot}/lib");
    println!("cargo:rustc-link-arg-tests=-Wl,-rpath,{sysroot}/lib");
}
