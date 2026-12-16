//! Native cache bench: drive the §3.3 decision core over flag lists of
//! growing size and key the compiler + flags + source identity.
//!
//! Run with `cargo bench` or `cargo test --benches`. It prints the core's
//! per-invocation cost at flag counts around a real `cc` invocation — a
//! trivial native dep carries a handful of flags; a sys crate with
//! `-ffile-prefix-map` and feature defines can carry hundreds — and
//! asserts the honest run is clean, so `cargo test --benches` is green.
//! The cache key covers the compiler identity, the exact flag list, and
//! the source content ("keyed by compiler + flags + source content"), so
//! the interesting number is how the keying and the decision scale with
//! the flag count.

use std::hint::black_box;
use std::time::Instant;

use smelt_cas::{NativeOp, drive_native, native_key, native_schedule};

/// The flag counts the bench sweeps: a trivial `cc` call, a typical sys
/// crate, and a `-ffile-prefix-map`-heavy one.
const FLAG_COUNTS: [usize; 3] = [4, 64, 512];

fn op_with_flags(count: usize) -> NativeOp {
    let mut op = native_schedule();
    op.flags = (0..count).map(|i| format!("-DZSTD_FLAG_{i}=1")).collect();
    op
}

fn main() {
    for count in FLAG_COUNTS {
        let op = op_with_flags(count);

        let start = Instant::now();
        let report = drive_native(&op);
        let driven = start.elapsed();

        let start = Instant::now();
        let key = native_key(&op.compiler, &op.flags, &op.source);
        let keyed = start.elapsed();

        assert!(report.violations.is_empty(), "the honest run must be clean");
        assert!(!report.hit, "no cache record — the object must compile");
        assert_eq!(report.key, key, "the core keys over the invocation");
        println!("flags={count:>3} drive={driven:10.2?} key={keyed:10.2?}");
        let _ = black_box(&report);
    }
}
