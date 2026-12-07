//! Incremental release export bench.
//!
//! Run with `cargo bench` or `cargo test --benches`. §2.5.6 prices the
//! incremental link at "~1–3 ms" and the cold export at "one kernel pass";
//! the interesting number is what `clonefile(prev)` + `pwrite` changed
//! pages costs against a full cold write as the release grows, and how the
//! patch count tracks the changed fraction. The bench drives both paths
//! over a few hundred synthetic ingots, asserts the incremental image is
//! byte-identical to the cold one and the §3.7 planted page-skip is caught,
//! and prints per-export cost, so `cargo test --benches` is green.

use std::fs;
use std::hint::black_box;
use std::path::PathBuf;
use std::time::Instant;

use smelt_cas::{
    Error, Ingot, IngotBuilder, Key, Release, incremental_export, planted_incremental_page_skip,
};

/// Ingot count per release; at ~200 bytes of serialized record each this is
/// a few dozen pages of image. The seeds wrap: the next release replaces
/// every second ingot with `seed + 128`, keeping all keys distinct.
const INGOTS: u8 = 250;

/// Rounds the cost comparison averages over; each round is a full export
/// (clone + patch + verify) or a full cold write, both syscall-bound.
const ROUNDS: u32 = 50;

/// A fixture ingot whose bytes vary with `seed`.
fn ingot(seed: u8) -> (Key, Ingot) {
    let mut raw = [0_u8; 32];
    raw[0] = seed;
    let key = Key::domain("smelt release bench", &[&raw]);
    let mut builder = IngotBuilder::new(key);
    let code: Vec<u8> = (0..64).map(|b| seed.wrapping_add(b)).collect();
    builder.code(&code);
    builder.rodata(&raw);
    let built = builder.finish().expect("bench ingot must build");
    (key, built)
}

/// The scratch directory the bench exports into.
fn bench_dir() -> PathBuf {
    let mut path = std::env::temp_dir();
    path.push(format!("smelt-cas-release-bench-{}", std::process::id()));
    let _ = fs::remove_dir_all(&path);
    fs::create_dir_all(&path).expect("bench dir must create");
    path
}

fn main() {
    let dir = bench_dir();
    let prev_path = dir.join("app.prev");
    let out_path = dir.join("app.next");

    // Every second ingot replaced: half the pages change, half the body is
    // clone-shared — the near-duplicate shape §2.2.3's chunk tier and the
    // incremental export both exist for.
    let prev = Release::build(&(0..INGOTS).map(ingot).collect::<Vec<_>>())
        .expect("the prev release must build");
    let next = Release::build(
        &(0..INGOTS)
            .map(|i| {
                if i % 2 == 0 {
                    ingot(i)
                } else {
                    ingot(i.wrapping_add(128))
                }
            })
            .collect::<Vec<_>>(),
    )
    .expect("the next release must build");
    fs::write(&prev_path, prev.to_bytes()).expect("the prev image must write");

    // The correctness half: byte-identity, planted skip caught.
    let link = incremental_export(&prev_path, &next, &out_path).expect("the export must succeed");
    let served = fs::read(&out_path).expect("the export must leave the image");
    assert_eq!(
        served,
        next.to_bytes(),
        "the incremental image is the cold image"
    );
    assert!(
        planted_incremental_page_skip(&prev_path, &next, &dir.join("app.planted")).is_err(),
        "the planted page skip must fail verification"
    );
    println!(
        "incremental export: {} pages patched ({} B moved) of {} cold pages; \
         planted skip caught",
        link.pages_patched,
        link.bytes_patched,
        next.to_bytes().len().div_ceil(4096)
    );

    // Cost per path: incremental clone+patch against a full cold write.
    let start = Instant::now();
    for _ in 0..ROUNDS {
        let link = black_box(
            incremental_export(&prev_path, &next, &out_path).expect("the export must succeed"),
        );
        black_box(link);
    }
    let incremental = start.elapsed() / ROUNDS;
    let start = Instant::now();
    for _ in 0..ROUNDS {
        let bytes = next.to_bytes();
        // The write's syscall side effect is the thing timed; `fs::write`
        // returns `()` after the expect, which nothing needs to box.
        fs::write(&out_path, &bytes).expect("the cold write must succeed");
    }
    let cold = start.elapsed() / ROUNDS;
    println!("incremental export per link: {incremental:?}; full cold write: {cold:?}");

    // The planted control and the error surface stay honest under repetition.
    let missing = incremental_export(&dir.join("absent"), &next, &out_path);
    assert!(
        matches!(missing, Err(Error::Io(_))),
        "a missing prev must surface as a filesystem error"
    );
    fs::remove_dir_all(&dir).ok();
}
