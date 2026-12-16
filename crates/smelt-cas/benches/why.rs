//! `smelt why` diff bench: explain a rerun over large read-lists.
//!
//! Run with `cargo bench` or `cargo test --benches`. It builds two large
//! read-lists that differ by one digest in one group, times [`explain`], prints
//! throughput, and asserts the diff is exactly one changed group with one added
//! and one removed digest, so `cargo test --benches` is green.

use std::hint::black_box;
use std::time::Instant;

use smelt_cas::{Group, GroupDiff, Key, ReadList, explain};

const PER_GROUP: usize = 2_000;

fn digest(group: usize, i: usize) -> Key {
    let g = u32::try_from(group).unwrap_or(0).to_le_bytes();
    let n = u32::try_from(i).unwrap_or(0).to_le_bytes();
    Key::domain("smelt why bench", &[&g, &n])
}

fn main() {
    let mut prior = ReadList::new();
    let mut current = ReadList::new();
    for (g, group) in Group::ALL.into_iter().enumerate() {
        for i in 0..PER_GROUP {
            prior.push(group, digest(g, i));
        }
    }
    // Current build: every group identical except Source, where the last digest
    // is replaced by a fresh one.
    for (g, group) in Group::ALL.into_iter().enumerate() {
        for i in 0..PER_GROUP {
            if group == Group::Source && i == PER_GROUP - 1 {
                current.push(group, digest(g, PER_GROUP));
            } else {
                current.push(group, digest(g, i));
            }
        }
    }

    let start = Instant::now();
    let report = explain(&prior, &current);
    let elapsed = start.elapsed();

    let changed = report.changed();
    println!(
        "{} digests across {} groups; diff={:?} elapsed={elapsed:?} throughput={:.1} Mdigests/s",
        prior.len(),
        Group::ALL.len(),
        changed,
        f64::from(u32::try_from(prior.len()).unwrap_or(u32::MAX))
            / elapsed.as_secs_f64()
            / 1_000_000.0
    );
    assert_eq!(changed, vec![Group::Source], "only Source changed");
    match report.group(Group::Source) {
        GroupDiff::Changed { added, removed } => {
            assert_eq!(added.len(), 1);
            assert_eq!(removed.len(), 1);
        }
        GroupDiff::Unchanged => panic!("Source must be Changed"),
    }
    let _ = black_box(report.is_clean());
}
