//! The §5 W19 x86-64 dialect link bench.
//!
//! Run with `cargo bench` or `cargo test --benches`. Ten thousand
//! synthetic-but-real-format ingots live in a real `FileStore` — leaves,
//! direct callers (`Bl` → the §2.5.3 `CALL rel32` patch), and rodata
//! bodies (`RodataPtr` → the §2.5.3 `MOV r64,[RIP+disp32]` patch) — and
//! the bench loads them through the crate's `link_crate_ingots` (store
//! probe → index decode → record fetch → cast → patch → publish) into a
//! dual-mapped image whose dialect is [`Isa::X86_64`], then links the same
//! set from in-hand records. It prints both numbers with the INV-12 tuple
//! against the §4.1 derivation ("10,000-fn link ~1.2 ms serial / ~0.1 ms
//! parallel — ~120 ns/fn zero-copy"; §5 W16: "Budget: link ≤1.2 ms serial
//! / 10k fns (recorded)" — the same link path, a different dialect) and
//! asserts every GOT entry resolves and a sampled body of each shape
//! executes its own answer, so `cargo test --benches` is green.

use std::hint::black_box;
use std::path::Path;
use std::time::Instant;

use smelt_cas::{FileStore, Ingot, IngotBuilder, Isa, Key, Reloc, RelocKind, Store, Tag};
use smelt_image::{dev_image_for, link_crate_ingots};

const N: u64 = 10_000;

/// The executed answer a body of `symbol` returns once linked: a leaf and
/// a rodata body answer their own id; a caller answers its callee's
/// (symbol − 1, always a leaf in this set).
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
fn expected_answer(symbol: u64) -> u64 {
    if symbol % 3 == 1 && symbol > 1 {
        symbol - 1
    } else {
        symbol
    }
}

/// The bench's three fixture shapes, keyed by symbol id:
/// - `symbol == 1` and `symbol % 3 == 0`: a leaf — `mov eax, imm32; ret`
///   answering the id (symbol 1 is a leaf so every caller's `symbol − 1`
///   target exists);
/// - `symbol % 3 == 1 && symbol > 1`: a caller — `mov eax, 21`, the 5-byte
///   nop span the `Bl` relocation patches into a `CALL rel32` to
///   `symbol − 1`, `ret`;
/// - `symbol % 3 == 2`: a rodata body — the 7-byte nop span the
///   `RodataPtr` relocation patches into a `MOV r64,[RIP+disp32]` over the
///   image-appended rodata, `ret`.
fn bench_ingot(symbol: u64) -> Ingot {
    let key = Key::domain("smelt image w19 bench", &[&symbol.to_le_bytes()]);
    let mut builder = IngotBuilder::new(key);
    builder.symbol(symbol);
    if symbol == 1 || symbol % 3 == 0 {
        let mut code = Vec::with_capacity(6);
        code.push(0xB8); // mov eax, imm32
        code.extend_from_slice(
            &u32::try_from(symbol)
                .expect("bench symbols fit u32")
                .to_le_bytes(),
        );
        code.push(0xC3); // ret
        builder.code(&code);
        builder.rodata(&symbol.to_le_bytes());
        return builder.finish().expect("the bench ingot builds");
    }
    if symbol % 3 == 1 {
        let mut code = Vec::with_capacity(11);
        code.push(0xB8); // mov eax, imm32 (the unpatched fallback answer)
        code.extend_from_slice(&21_u32.to_le_bytes());
        code.extend_from_slice(&[0x0F, 0x1F, 0x44, 0x00, 0x00]); // nop span
        code.push(0xC3); // ret
        builder.code(&code);
        builder.rodata(&symbol.to_le_bytes());
        builder.reloc(Reloc::new(5, RelocKind::Bl, symbol - 1));
        return builder.finish().expect("the bench ingot builds");
    }
    let mut code = Vec::with_capacity(8);
    code.extend_from_slice(&[0x0F, 0x1F, 0x80, 0x00, 0x00, 0x00, 0x00]); // nop span
    code.push(0xC3); // ret
    builder.code(&code);
    builder.rodata(
        &u32::try_from(symbol)
            .expect("bench symbols fit u32")
            .to_le_bytes(),
    );
    builder.reloc(Reloc::new(0, RelocKind::RodataPtr, 0));
    builder.finish().expect("the bench ingot builds")
}

/// Write the bench's ingot set into a real store the way the W12 emit
/// does: one `Tag::Ingot` record per compile key plus the crate index.
fn write_store(path: &Path) -> FileStore {
    let mut store = FileStore::create(path).expect("the bench store creates");
    let mut keys = Vec::with_capacity(usize::try_from(N).expect("the bench count fits usize"));
    for symbol in 1..=N {
        let ingot = bench_ingot(symbol);
        let key = Key::from_bytes(ingot.header().key);
        store
            .insert(key, Tag::Ingot.pack(false), &ingot.to_bytes())
            .expect("the bench ingot inserts");
        keys.push(key);
    }
    let index = smelt_cas::CrateIngotIndex::new(keys);
    let encoded = index.encode().expect("the bench index encodes");
    store
        .insert(
            smelt_cas::crate_ingot_index_key("bench-x86"),
            Tag::IngotIndex.pack(false),
            &encoded,
        )
        .expect("the bench index inserts");
    store.commit().expect("the bench store commits");
    store
}

fn main() {
    let mut dir = std::env::temp_dir();
    dir.push(format!("smelt-image-bench-x86-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("the bench dir creates");
    let store = write_store(&dir.join("bench.cas"));

    // The §2.5.1 dev reservation under the §5 W19 x86-64 dialect: the
    // memfd pages in on write, so the bench pays only for the bytes it
    // links.
    let mut image = dev_image_for(Isa::X86_64).expect("the §2.5.1 dev reservation opens");

    // The real store→image path: the loader probes the store per record.
    let started = Instant::now();
    let link = link_crate_ingots(&store, &mut image, "bench-x86").expect("the bench set links");
    let loaded = started.elapsed();
    black_box(&link);

    // The §4.1 basis: the same set linked from in-hand records, isolating
    // the image work from the store probes.
    let fresh: Vec<Ingot> = (1..=N).map(bench_ingot).collect();
    let mut direct = dev_image_for(Isa::X86_64).expect("the in-hand image opens");
    let started = Instant::now();
    for ingot in &fresh {
        direct.link(ingot).expect("the in-hand set links");
    }
    let linked = started.elapsed();
    black_box(&direct);

    // Every binding resolves; a sampled body of each shape executes its
    // own answer through the GOT (leaf, caller, rodata body).
    let resolved = link
        .bindings
        .iter()
        .filter(|bound| image.entry_handle(bound.binding.symbol).is_ok())
        .count();
    assert_eq!(
        resolved,
        usize::try_from(N).expect("the bench count fits usize")
    );
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    {
        for sampled_symbol in [1_u64, 2, 3, 4] {
            let handle = image
                .entry_handle(sampled_symbol)
                .expect("the sampled binding published");
            assert_eq!(
                u64::from(handle.call_x86_64()),
                expected_answer(sampled_symbol),
                "the sampled body executes its own answer"
            );
        }
    }

    println!(
        "w19 x86-64 dialect link: {N} fns (leaves, CALL rel32 callers, \
         MOV RIP-relative rodata bodies) through the FileStore→loader path \
         in {} ms; the §4.1 in-hand link basis in {} ms ({} ns/fn against \
         the ~120 ns/fn derivation, the §5 W16 budget's link path under \
         the x86-64 dialect) — runner: linux x86-64 sandbox (development \
         class, REF-class gate pending G3), corpus: synthetic 10k set \
         through a real FileStore, command: cargo bench -p smelt-image \
         --bench x86_64",
        loaded.as_millis(),
        linked.as_millis(),
        linked.as_nanos() / u128::from(N)
    );
    // The loader path's store edge re-verifies the committed segment per
    // probe (`engine.get` → `tip` → `segment::parse_structure` + the slot claim),
    // so its cost is the store's verify-per-read honesty, not the image's
    // — both numbers print for the INV-12 record and neither gates here.

    let _ = std::fs::remove_dir_all(&dir);
}
