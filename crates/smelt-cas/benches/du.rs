//! `smelt du` throughput bench: walk a tree of unique artifacts plus shared
//! clones and account them.
//!
//! Run with `cargo bench` or `cargo test --benches`. It prints timings and
//! asserts the plan's accounting invariants — `shared == sparse +
//! shared_extents` and the clone's storage counted exactly once — so
//! `cargo test --benches` is green. Fresh files on this host are typically
//! delay-allocated, so the walk exercises the `st_blocks` floor; extent
//! sharing is covered by the M1 tests where the filesystem serves extents.

use std::fs;
use std::hint::black_box;
use std::io::{Seek, Write};
use std::time::Instant;

use smelt_cas::Usage;

const UNIQUE: u64 = 200;
const CLONES: u64 = 50;
const FILE_BYTES: usize = 16 * 1024;

fn entropy(len: usize) -> Vec<u8> {
    let mut out = vec![0_u8; len];
    let mut s: u64 = 0x5E17_0DD1_2345_6789_u64;
    for (i, byte) in out.iter_mut().enumerate() {
        s = s
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        *byte = u8::try_from((s ^ u64::try_from(i).unwrap_or(0)) >> 56).unwrap_or(0);
    }
    out
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let dir = std::env::temp_dir().join(format!("smelt-cas-bench-du-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir)?;
    let body = entropy(FILE_BYTES);
    for i in 0..UNIQUE {
        let path = dir.join(format!("artifact-{i}"));
        fs::write(&path, &body)?;
        if i < CLONES {
            fs::hard_link(&path, dir.join(format!("clone-{i}")))?;
        }
    }
    // One artifact with a hole, so the savings split is non-trivial.
    let holed = dir.join("holed");
    let mut file = fs::File::create(&holed)?;
    file.set_len(1024 * 1024)?;
    file.seek(std::io::SeekFrom::Start(1024 * 1024))?;
    file.write_all(&entropy(4096))?;
    drop(file);

    let start = Instant::now();
    let usage = smelt_cas::usage(&dir)?;
    let walk = start.elapsed();

    let Usage {
        logical,
        on_disk,
        shared,
        file_count,
        shared_extents,
        sparse,
    } = usage;
    println!(
        "du walk={walk:?} files={file_count} logical={logical} on_disk={on_disk} \
         shared={shared} (sparse={sparse} shared_extents={shared_extents})"
    );
    let expected_files = UNIQUE + CLONES + 1;
    assert_eq!(file_count, expected_files, "every path is walked");
    assert_eq!(
        shared,
        sparse + shared_extents,
        "the savings decompose exactly"
    );
    assert!(
        on_disk < logical,
        "the clones and the hole must not count twice"
    );
    assert_eq!(
        shared_extents,
        CLONES * u64::try_from(FILE_BYTES).unwrap_or(0),
        "each clone's storage is shared exactly once"
    );
    let _ = black_box(&usage);
    let _ = fs::remove_dir_all(&dir);
    Ok(())
}
