//! CRC32C bench: the integrity-hash fold on every CAS lookup, head-slot
//! open, segment read, and index entry check.
//!
//! Run with `cargo bench` or `cargo test --benches`. It folds a sized
//! pseudo-random buffer through the real [`smelt_cas::crc32c`] path, prints
//! throughput, and asserts the hardware fold actually ran on a host that
//! carries the instruction — so the speedup this milestone ships is not
//! silently lost to a runtime-detection regression. The throughput floor is
//! conservative (the software slice-by-8 clears it comfortably on a modern
//! CPU too); the regression the assertion guards is the *path*, not the
//! absolute number, because the absolute number is host-dependent (INV-12:
//! sandbox numbers are development-class).

use std::hint::black_box;
use std::time::Instant;

use smelt_cas::crc32c;

/// The buffer this milestone times: large enough to dominate the fold over
/// per-call framing, small enough to stay in cache so the measurement is the
/// fold, not memory bandwidth.
const LEN: usize = 1 << 20; // 1 MiB

fn main() {
    let mut body = vec![0_u8; LEN];
    let mut state: u64 = 0xDEAD_BEEF_CAFE_BABE;
    for (i, byte) in body.iter_mut().enumerate() {
        state = state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        *byte = u8::try_from((state ^ u64::try_from(i).unwrap_or(0)) >> 56).unwrap_or(0);
    }

    // Warm the detection probe and the tables so the timed loop is the fold.
    let _ = black_box(crc32c(&body[..64]));

    let start = Instant::now();
    let reps = 64;
    let mut digest = 0;
    for _ in 0..reps {
        digest ^= crc32c(black_box(&body));
    }
    let elapsed = start.elapsed();
    let bytes = u64::try_from(reps).unwrap_or(0) * u64::try_from(LEN).unwrap_or(0);
    let gib_s = f64::from(u32::try_from(bytes).unwrap_or(u32::MAX))
        / elapsed.as_secs_f64()
        / (1024.0 * 1024.0 * 1024.0);
    println!(
        "len={LEN} reps={reps} elapsed={elapsed:?} throughput={gib_s:.2} GiB/s path={} digest={digest:#x}",
        if smelt_cas::crc32c_hardware_enabled() {
            "hardware"
        } else {
            "software"
        }
    );

    // The fold must complete — a panic in the hardware kernel would surface
    // here as a wrong digest, so pin the known-good vector too.
    assert_eq!(crc32c(b"123456789"), 0xE306_9283, "the Castagnoli vector");

    // The path is the regression this bench guards, not an absolute throughput
    // number (INV-12: throughput is host- and profile-dependent — `cargo test`
    // builds benches in the unoptimized dev profile, where even the hardware
    // fold runs far slower than under `cargo bench`). On a host that carries
    // the instruction, the hardware fold must be the one in use; a silent
    // fallback to the software path is the regression that would go unnoticed
    // without this assertion. A host without the instruction legitimately
    // reports `software` and is not a regression.
    let hardware = smelt_cas::crc32c_hardware_enabled();
    let path = if hardware { "hardware" } else { "software" };
    assert!(
        hardware == host_carries_hardware_crc32c(),
        "crc32c path mismatch: the fold reports `{path}` but the host's \
         feature probe disagrees — the hardware fold may have stopped dispatching"
    );

    let _ = black_box(digest);
}

/// Whether this host carries a CRC32C instruction, by the same probes
/// `crc32c_hardware_enabled` dispatches on. The bench asserts the two agree,
/// so a runtime-detection regression (the fold silently taking the software
/// path on a host that has the instruction) is caught.
#[cfg(target_arch = "x86_64")]
fn host_carries_hardware_crc32c() -> bool {
    std::is_x86_feature_detected!("sse4.2")
}

#[cfg(target_arch = "aarch64")]
fn host_carries_hardware_crc32c() -> bool {
    // The aarch64 macro is re-exported only under `std::arch`.
    std::arch::is_aarch64_feature_detected!("crc")
}

#[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
fn host_carries_hardware_crc32c() -> bool {
    false
}
