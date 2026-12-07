//! Rerun bench: drive the §3.2 decision core over declared input sets of
//! growing size and join the `OUT_DIR` digest into reader keys.
//!
//! Run with `cargo bench` or `cargo test --benches`. It prints the core's
//! per-run cost at declaration sizes around a real build script's input set
//! — a `config.rs`-emitting script declares a handful of files; a
//! ` prost`-class script can declare hundreds — and asserts the honest run
//! is clean, so `cargo test --benches` is green. The declared files and env
//! values are the rerun key ("the files/env they declare … are keyed"), so
//! the interesting number is how the decision scales with the declaration
//! count.

use std::hint::black_box;
use std::time::Instant;

use smelt_cas::{Group, Key, ReadList, RerunOp, drive_rerun, join_out_dir, rerun_key};

/// The declaration counts the bench sweeps: a trivial script, a typical
/// `rerun-if-changed` set, and a manifest-heavy one.
const DECLARED_COUNTS: [usize; 3] = [4, 64, 512];

fn declared(reads: usize) -> ReadList {
    let mut list = ReadList::new();
    for i in 0..reads {
        let digest = Key::of(format!("declared {i}").as_bytes());
        if i % 4 == 0 {
            list.push(Group::Env, digest);
        } else {
            list.push(Group::Source, digest);
        }
    }
    list
}

fn main() {
    for count in DECLARED_COUNTS {
        let op = RerunOp {
            script: Key::of(b"build.rs"),
            unit: Key::of(b"reader crate"),
            prior: None,
            declared: declared(count),
            out_dir: Key::of(b"OUT_DIR bytes"),
            stale: false,
            joined: true,
        };

        let start = Instant::now();
        let report = drive_rerun(&op);
        let driven = start.elapsed();

        let start = Instant::now();
        let key = rerun_key(&op.script, &op.declared);
        let keyed = start.elapsed();

        let start = Instant::now();
        let reader = join_out_dir(&op.unit, &op.out_dir);
        let joined = start.elapsed();

        assert!(report.violations.is_empty(), "the honest run must be clean");
        assert!(report.rerun, "no prior record — the script must run");
        assert_eq!(report.key, key, "the core keys over the declarations");
        assert_eq!(report.reader_key, Some(reader));
        println!("declared={count:>3} drive={driven:10.2?} key={keyed:10.2?} join={joined:10.2?}");
        let _ = black_box(&report);
    }
}
