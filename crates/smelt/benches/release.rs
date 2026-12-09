//! The `smelt build --release` export bench: the release path's steps at
//! scale.
//!
//! Run with `cargo bench` or `cargo test --benches`. It writes a crate's
//! synthetic-but-real-format ingot set into a real `FileStore`, builds the
//! §2.5.6 release image through the cas `Link::release` core (content-hash
//! order, deterministic content UUID), exports it with the W22 cold
//! export (`pwritev`, one kernel pass, read-back verified), then drives
//! the W23 incremental export — a changed leaf derivation whose page
//! counter is held to the recomputed page diff, and the warm no-op export
//! whose counter names zero pages — and finally reopens the exported
//! artifact and links it into the image runtime through the W22 artifact
//! edge. It prints each step's cost against the plan's derivations (§4.1:
//! "~120 ns/fn zero-copy" link; §2.5.6: "one kernel pass", "Incremental
//! link ~1–3 ms; full link only cold or layout-changing") and asserts the
//! exported artifact's byte-identity (INV-03) and that every bound GOT
//! entry serves its body's own answer word, so `cargo test --benches` is
//! green.

use std::hint::black_box;
use std::path::Path;
use std::time::Instant;

use smelt_cas::{
    FileStore, Ingot, IngotBuilder, Isa, Key, Link, Release, Reloc, RelocKind, Store, Tag,
    crate_ingot_index_key, export_cold, incremental_export,
};
use smelt_image::{dev_image_for, link_release};

/// The fixture set: 250 leaves plus their 250 callers — the release's
/// real shape is a crate of bodies calling bodies, so the artifact edge's
/// callee-first order is measured on a two-level call graph, not a
/// flat set. The scale stays where the store's verify-per-read cost is
/// linear-in-records rather than quadratic-dominant.
const PAIRS: u64 = 250;

/// A leaf body's answer word: `mov eax, imm32; ret` returns `2*symbol +
/// offset` — v1 offset 1, the edited v2 offset 3 (the edit-a-body case).
fn leaf_answer(symbol: u64, offset: u64) -> u64 {
    symbol.wrapping_mul(2).wrapping_add(offset)
}

/// A leaf ingot under `label`'s compile-key domain: the body returns its
/// own [`leaf_answer`], so a bound slot's first code word names the body
/// that occupies it.
fn leaf(label: &'static str, symbol: u64, offset: u64) -> Ingot {
    let mut builder = IngotBuilder::new(Key::domain(label, &[&symbol.to_le_bytes()]));
    builder.symbol(symbol);
    let imm = leaf_answer(symbol, offset);
    let mut code = vec![0xB8];
    code.extend_from_slice(&u32::try_from(imm).unwrap_or(u32::MAX).to_le_bytes());
    code.push(0xC3);
    builder.code(&code);
    builder.rodata(&symbol.to_le_bytes());
    builder.finish().expect("the fixture ingot builds")
}

/// A caller ingot: the leaf's shape plus one direct-call relocation to
/// `callee` — the §2.5.3 x86-64 `CALL rel32` site the artifact edge's
/// callee-first order exists to resolve. The call returns through the
/// callee's `eax`, so the caller answers its callee's word (the W19
/// bench's fixture convention).
fn caller(symbol: u64, callee: u64) -> Ingot {
    let mut builder = IngotBuilder::new(Key::domain(
        "smelt release bench caller",
        &[&symbol.to_le_bytes()],
    ));
    builder.symbol(symbol);
    let imm = symbol.wrapping_add(1);
    let mut code = vec![0xB8];
    code.extend_from_slice(&u32::try_from(imm).unwrap_or(u32::MAX).to_le_bytes());
    code.extend_from_slice(&[0x90, 0xE8, 0x00, 0x00, 0x00, 0x00, 0xC3]);
    builder.code(&code);
    builder.reloc(Reloc::new(6, RelocKind::RipRel, callee));
    builder.rodata(&symbol.to_le_bytes());
    builder.finish().expect("the fixture ingot builds")
}

/// Write `ingots` as the crate's derivation in the bench store: one
/// `Tag::Ingot` record per compile key plus the crate's `Tag::IngotIndex`
/// — the same publication the real emit leaves.
fn write_derivation(store: &mut FileStore, ingots: &[Ingot]) {
    let mut keys = Vec::with_capacity(ingots.len());
    for ingot in ingots {
        let key = Key::from_bytes(ingot.header().key);
        store
            .insert(key, Tag::Ingot.pack(false), &ingot.to_bytes())
            .expect("the ingot record inserts");
        keys.push(key);
    }
    let index = smelt_cas::CrateIngotIndex::new(keys);
    let encoded = index.encode().expect("the index encodes");
    store
        .insert(
            crate_ingot_index_key("benched"),
            Tag::IngotIndex.pack(false),
            &encoded,
        )
        .expect("the index record inserts");
    store.commit().expect("the store commits");
}

/// One derivation's ingot set: `offset` names the leaves' body version
/// (v1 = 1, the edited v2 = 3 — a new compile key per leaf, the same
/// stable symbol). The callers never change: their compile keys, and so
/// their records' bodies, are the derivation-invariant half.
fn derivation(offset: u64) -> Vec<Ingot> {
    let leaves: Vec<Ingot> = (1..=PAIRS)
        .map(|symbol| leaf("smelt release bench leaf", symbol, offset))
        .collect();
    let callers: Vec<Ingot> = (1..=PAIRS)
        .map(|symbol| caller(PAIRS + symbol, symbol))
        .collect();
    leaves.into_iter().chain(callers).collect()
}

/// The §5 W23 incremental export section: the edited derivation (every
/// leaf under its v2 compile key, the callers unchanged), the previous
/// release cloned and only the changed pages written, the counter held to
/// the recomputed page diff, then the warm no-op export whose counter
/// names zero pages.
fn bench_incremental(store: &mut FileStore, dir: &Path, artifact: &Path) {
    // The edited derivation: a new §2.4.2 identity per leaf (the body
    // changed), the same stable symbol and release tier.
    let leaves2: Vec<Ingot> = (1..=PAIRS)
        .map(|symbol| leaf("smelt release bench leaf v2", symbol, 3))
        .collect();
    let unchanged_callers = derivation(1)
        .into_iter()
        .skip(usize::try_from(PAIRS).expect("the pair count fits usize"));
    let set2: Vec<Ingot> = leaves2.into_iter().chain(unchanged_callers).collect();
    write_derivation(store, &set2);
    let keys2: Vec<Key> = set2
        .iter()
        .map(|ingot| Key::from_bytes(ingot.header().key))
        .collect();
    let release2 = store.release(&keys2).expect("the edited release builds");

    // The previous release's bytes, read before the staged export
    // publishes over them — the diff the counter must name.
    let prev_bytes = std::fs::read(artifact).expect("the previous release reads");
    let staged = dir.join("release.smr.new");
    let started = Instant::now();
    let link = incremental_export(artifact, &release2, &staged).expect("the incremental export");
    let incremental_time = started.elapsed();
    std::fs::rename(staged, artifact).expect("the staged export publishes");

    // The page-write counter names exactly the pages whose bytes differ —
    // the compact layout sorts by compile key, so a changed key can shift
    // the tail; the mechanism's honesty is that no page is written whose
    // bytes did not change, which the bench recomputes here.
    let cold2 = release2.to_bytes();
    let mut expected_pages = 0_usize;
    for (start, page) in cold2.chunks(4096).enumerate() {
        let at = start * 4096;
        let old = prev_bytes.get(at..at + page.len()).unwrap_or(&[]);
        if old != page {
            expected_pages += 1;
        }
    }
    assert_eq!(
        link.pages_patched, expected_pages,
        "the counter names exactly the changed pages"
    );
    assert_eq!(
        link.signature_pages_rehashed, 0,
        "the rehash term's honest zero: the §2.5.6 release carries no code-signature section"
    );
    // The warm no-op export: the same release exported again patches zero
    // pages (§2.5.6: "Incremental link ~1–3 ms; full link only cold or
    // layout-changing").
    let staged2 = dir.join("release.smr.new2");
    let started = Instant::now();
    let noop = incremental_export(artifact, &release2, &staged2).expect("the no-op export");
    let noop_time = started.elapsed();
    assert_eq!(
        noop.pages_patched, 0,
        "an unchanged release patches no pages"
    );
    println!(
        "incremental export (clone + changed pages):     {incremental_time:?} ({} pages patched, {} bytes moved)",
        link.pages_patched, link.bytes_patched
    );
    println!(
        "no-op incremental export (unchanged release):   {noop_time:?} (0 pages patched — the warm-link case)"
    );
}

/// The §5 W22 execution half: reopen the exported file and link it into
/// the image runtime — the artifact's bytes are the only code source —
/// then hold every bound GOT entry to its body's own answer word (a v2
/// leaf answers `2*symbol + 3`; a caller its callee's word).
fn bench_execution(artifact: &Path) {
    let on_disk = std::fs::read(artifact).expect("the artifact reads");
    let reopened = Release::from_bytes(&on_disk).expect("the artifact reopens");
    let started = Instant::now();
    let mut image = dev_image_for(Isa::X86_64).expect("the image opens");
    let linked = link_release(&reopened, &mut image).expect("the artifact links");
    let artifact_link = started.elapsed();
    let expected_count = 2 * usize::try_from(PAIRS).expect("the pair count fits usize");
    assert_eq!(linked.bindings.len(), expected_count, "every record bound");

    // The exported bytes execute where they execute (the §6 lane
    // convention: x86-64 words on the Linux x86-64 lane).
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    for bound in &linked.bindings {
        let symbol = bound.binding.symbol;
        let expected = if symbol <= PAIRS {
            leaf_answer(symbol, 3)
        } else {
            leaf_answer(symbol - PAIRS, 3)
        };
        let handle = image.entry_handle(symbol).expect("the entry resolves");
        let answer = handle.call_x86_64();
        assert_eq!(
            u64::from(answer),
            expected,
            "the GOT entry serves symbol {symbol}"
        );
    }

    let per_record_link =
        artifact_link.as_nanos() / u128::try_from(linked.bindings.len()).unwrap_or(1);
    println!(
        "artifact link (reopen + cast + GOT publish):    {artifact_link:?} ({per_record_link} ns/record; §4.1 derivation ~120 ns/fn zero-copy)"
    );
    let _ = black_box(&linked);
}

fn main() {
    let dir = std::env::temp_dir().join(format!("smelt-release-bench-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("the bench scratch dir creates");
    let mut store = FileStore::create(&dir.join("release.cas")).expect("the bench store creates");

    // The v1 derivation: leaves first, then their callers (the artifact
    // edge's callees-first order is the call graph's, the callers resolve).
    let v1 = derivation(1);
    write_derivation(&mut store, &v1);
    let v1_keys: Vec<Key> = v1
        .iter()
        .map(|ingot| Key::from_bytes(ingot.header().key))
        .collect();

    // The release build: fetch every ingot by its compile key, sort into
    // content-hash order, stamp the deterministic UUID (§2.5.6).
    let started = Instant::now();
    let release = store.release(&v1_keys).expect("the release builds");
    let release_build = started.elapsed();

    // The cold export: one `pwritev` pass, read-back verified (§2.5.6:
    // "`pwritev` cold (one kernel pass)").
    let artifact = dir.join("release.smr");
    let started = Instant::now();
    let cold = export_cold(&release, &artifact).expect("the cold export");
    let export = started.elapsed();
    assert_eq!(cold.kernel_passes, 1, "the cold export is one kernel pass");

    // Build-twice byte-identity at the bench's own scale (INV-03): the
    // same ingot set exports the same bytes at the same UUID.
    let rebuilt = store.release(&v1_keys).expect("the release rebuilds");
    assert_eq!(
        rebuilt.to_bytes(),
        release.to_bytes(),
        "build twice → same bytes"
    );

    let per_record_release = release_build.as_nanos() / u128::try_from(v1_keys.len()).unwrap_or(1);
    let per_record_export = export.as_nanos() / u128::try_from(v1_keys.len()).unwrap_or(1);
    println!(
        "release build (fetch + compact layout + uuid): {release_build:?} ({per_record_release} ns/record, {} records)",
        v1_keys.len()
    );
    println!(
        "cold export (one pwritev pass, verified):       {export:?} ({per_record_export} ns/record)"
    );
    println!(
        "artifact: {} ({} bytes, uuid {})",
        cold.path.display(),
        cold.bytes,
        release.uuid()
    );

    bench_incremental(&mut store, &dir, &artifact);
    bench_execution(&artifact);

    let _ = std::fs::remove_dir_all(&dir);
}
