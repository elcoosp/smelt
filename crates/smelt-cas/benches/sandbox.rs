//! Sandbox bench: drive the §3.1 keying contract over ledgers of growing
//! size and encode the recorded read-list.
//!
//! Run with `cargo bench` or `cargo test --benches`. It prints the core's
//! per-run cost at ledger sizes around a real macro's read set — a
//! `config-ext`-class derive reads a handful of files and env values; a
//! `volt`-class build script can read hundreds — and asserts the honest run
//! is clean and its ledger round-trips, so `cargo test --benches` is green.
//! The reads fold into the result key ("Every read they perform is recorded
//! and becomes part of the result's key"), so the interesting number is how
//! the keying scales with the read count.

use std::hint::black_box;
use std::time::Instant;

use smelt_cas::{Group, Key, ReadList, drive_sandbox, sandbox_key, sandbox_schedule};

/// The ledger sizes the bench sweeps: a trivial macro, a typical derive,
/// and a manifest-heavy build helper.
const READ_COUNTS: [usize; 3] = [4, 64, 512];

fn ledger(reads: usize) -> ReadList {
    let mut list = ReadList::new();
    for i in 0..reads {
        let digest = Key::of(format!("read {i}").as_bytes());
        if i % 4 == 0 {
            list.push(Group::Env, digest);
        } else {
            list.push(Group::Source, digest);
        }
    }
    list
}

fn main() {
    for reads in READ_COUNTS {
        let mut op = sandbox_schedule().0;
        op.recorded = ledger(reads);
        let served = op.recorded.clone();

        let start = Instant::now();
        let report = drive_sandbox(&op, &served, None);
        let driven = start.elapsed();

        let start = Instant::now();
        let key = sandbox_key(&op.macro_dylib, &op.input, &op.recorded, Some(&op.checkout));
        let keyed = start.elapsed();

        let start = Instant::now();
        let encoded = op.recorded.encode().len();
        let encoded_at = start.elapsed();

        assert!(report.violations.is_empty(), "the honest run must be clean");
        assert_eq!(report.key, key, "the core keys over the recorded ledger");
        let ledger_bytes = encoded;
        println!(
            "reads={reads:>3} drive={driven:10.2?} key={keyed:10.2?} ledger={ledger_bytes:>6}B encode={encoded_at:10.2?}",
        );
        let _ = black_box(&report);
        let _ = black_box(ledger_bytes);
    }
}
