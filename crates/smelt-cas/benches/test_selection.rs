//! `smelt test` selection bench: select the tests a changed code set reaches.
//!
//! Run with `cargo bench` or `cargo test --benches`. It records ten thousand
//! tests, each entering a shared code and a unique code, times [`select`] for
//! the shared code (which every test entered), prints throughput, and asserts
//! the §1.4 step 2 contract — the shared code selects every test, a unique code
//! selects exactly one — so `cargo test --benches` is green.

use std::hint::black_box;
use std::time::Instant;

use smelt_cas::{CodeId, Key, Postings, select};

const TESTS: usize = 10_000;

fn code(seed: u64) -> CodeId {
    let mut raw = [0_u8; 32];
    raw[..8].copy_from_slice(&seed.to_be_bytes());
    CodeId::from_bytes(raw)
}

fn test_key(seed: u64) -> Key {
    Key::domain("smelt testsel bench", &[&seed.to_be_bytes()])
}

fn main() {
    let mut postings = Postings::new();
    for t in 0..TESTS {
        let t = u64::try_from(t).unwrap_or(u64::MAX);
        // Every test enters the shared code 0, and a unique code t+1.
        postings.record(test_key(t), &[code(0), code(t + 1)]);
    }

    let changed = vec![code(0)];
    let start = Instant::now();
    let affected = select(&postings, &changed);
    let elapsed = start.elapsed();

    println!(
        "tests={} changed=1 affected={} elapsed={elapsed:?} throughput={:.1} Mkeys/s",
        TESTS,
        affected.len(),
        f64::from(u32::try_from(affected.len()).unwrap_or(u32::MAX))
            / elapsed.as_secs_f64()
            / 1_000_000.0,
    );

    // §1.4 step 2: "rerun only tests whose entered-code-identity set intersects
    // the changed set." The shared code is entered by every test, so every test
    // is selected; a unique code selects exactly the one test that entered it.
    assert_eq!(
        affected.len(),
        TESTS,
        "the shared code is entered by every test, so all must be selected"
    );
    let unique = select(&postings, &[code(5)]);
    assert_eq!(
        unique.len(),
        1,
        "a unique code is entered by exactly one test"
    );
    let _ = black_box(postings.key());
}
