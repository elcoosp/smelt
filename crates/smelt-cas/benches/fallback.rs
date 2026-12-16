//! Fallback bench: drive the §2.4.5 decision core over a 50-crate cascade
//! with several Forge failures and encode the record.
//!
//! Run with `cargo bench` or `cargo test --benches`. It prints the core's
//! per-run cost at the §4.1 "50-crate cascade" shape and asserts the honest
//! run is clean and its record round-trips, so `cargo test --benches` is
//! green. The fallback is per-crate ("A crate Forge cannot compile → the
//! plugin records it"), so the interesting number is how the core scales
//! with the failure count, not just the unit count.

use std::hint::black_box;
use std::time::Instant;

use smelt_cas::{FallbackRecord, drive_fallback};

/// The §4.1 "50-crate cascade" shape: unit i depends on i - 1.
const UNITS: usize = 50;

fn cascade() -> Vec<Vec<usize>> {
    (0..UNITS)
        .map(|i| if i == 0 { Vec::new() } else { vec![i - 1] })
        .collect()
}

fn main() {
    let adjacency: Vec<Vec<usize>> = cascade();
    let refs: Vec<&[usize]> = adjacency.iter().map(Vec::as_slice).collect();

    for failures in [
        &[0_usize][..],
        &[0, 17, 33][..],
        &[7, 13, 21, 29, 37, 45][..],
    ] {
        let start = Instant::now();
        let report = drive_fallback(&refs, failures, false, false);
        let driven = start.elapsed();

        let start = Instant::now();
        let wire = report
            .record
            .as_ref()
            .expect("an honest run records the fallback")
            .encode()
            .unwrap();
        let encoded = start.elapsed();

        assert!(report.violations.is_empty(), "the honest run must be clean");
        assert_eq!(report.reinvoked, failures, "every failure is re-invoked");
        assert_eq!(
            FallbackRecord::decode(&wire).unwrap().units,
            failures,
            "the record must round-trip"
        );
        let wire_len = wire.len();
        println!(
            "units={UNITS} failures={:>2} drive={driven:10.2?} record={wire_len:>3}B encode={encoded:10.2?}",
            failures.len(),
        );
        let _ = black_box(&report);
        let _ = black_box(wire_len);
    }
}
