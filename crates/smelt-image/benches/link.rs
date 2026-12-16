//! Real store→image link throughput bench (§5 W16).
//!
//! Run with `cargo bench` or `cargo test --benches`. Ten thousand
//! synthetic-but-real-format ingots live in a real `FileStore`; the bench
//! loads them through the crate's `link_crate_ingots` (store probe → index
//! decode → record fetch → cast → link) into a dual-mapped image, then
//! links the same set from in-hand records — the §4.1 measurement basis
//! ("10,000-fn link ~1.2 ms serial / ~0.1 ms parallel — ~120 ns/fn
//! zero-copy"; §5 W16: "Budget: link ≤1.2 ms serial / 10k fns
//! (recorded)"). It prints both numbers with the INV-12 tuple and asserts
//! every GOT entry resolves and a sampled binding executes its own body,
//! so `cargo test --benches` is green.

use std::hint::black_box;
use std::path::Path;
use std::time::Instant;

use smelt_cas::{FileStore, Ingot, IngotBuilder, Key, Store, Tag};
use smelt_image::{dev_image, link_crate_ingots};

const N: u64 = 10_000;

/// A synthetic function ingot: real executable x86-64 code —
/// `mov eax, imm32; ret` answering the symbol id — the shape the §4.1
/// 10,000-fn link derivation assumes, under a real content key.
fn leaf_ingot(symbol: u64) -> Ingot {
    let key = Key::domain("smelt image w16 bench", &[&symbol.to_le_bytes()]);
    let mut code = Vec::with_capacity(6);
    code.push(0xB8); // mov eax, imm32
    code.extend_from_slice(
        &u32::try_from(symbol)
            .expect("bench symbols fit u32")
            .to_le_bytes(),
    );
    code.push(0xC3); // ret
    let mut builder = IngotBuilder::new(key);
    builder.symbol(symbol);
    builder.code(&code);
    builder.rodata(&symbol.to_le_bytes());
    builder.finish().expect("bench ingot must build")
}

/// Write the bench's ingot set into a real store the way the W12 emit
/// does: one `Tag::Ingot` record per compile key plus the crate index.
fn write_store(path: &Path) -> FileStore {
    let mut store = FileStore::create(path).expect("the bench store creates");
    let mut keys = Vec::with_capacity(usize::try_from(N).expect("the bench count fits usize"));
    for symbol in 1..=N {
        let ingot = leaf_ingot(symbol);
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
            smelt_cas::crate_ingot_index_key("bench"),
            Tag::IngotIndex.pack(false),
            &encoded,
        )
        .expect("the bench index inserts");
    store.commit().expect("the bench store commits");
    store
}

fn main() {
    // §2.5.2's dual map runs on Linux (memfd two-mmap) and, since §5 W18,
    // macOS (the `mach_vm_remap` alias); the bench asserts executed
    // answers, and the x86-64 machine code it links executes only on the
    // §6 linux-x86-64 lane — there the measurement runs, elsewhere the
    // honest report is the skip, never a simulated number (§0's
    // environment honesty).
    if !cfg!(target_os = "linux") {
        println!(
            "w16 real store→image link bench: skipped, the executed-answer \
             assertions are the x86-64 machine code's lane (§6 \
             linux-x86-64; the §2.5.2 dual map runs on Linux and macOS)"
        );
        return;
    }
    let mut dir = std::env::temp_dir();
    dir.push(format!("smelt-image-bench-link-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("the bench dir creates");
    let store = write_store(&dir.join("bench.cas"));

    // The §2.5.1 dev reservation: the memfd pages in on write, so the
    // bench pays only for the bytes it links.
    let mut image = dev_image().expect("the §2.5.1 dev reservation opens");

    // The real store→image path: the loader probes the store per record.
    let started = Instant::now();
    let link = link_crate_ingots(&store, &mut image, "bench").expect("the bench set links");
    let loaded = started.elapsed();
    black_box(&link);

    // The §4.1 basis: the same set linked from in-hand records, isolating
    // the image work from the store probes.
    let fresh: Vec<Ingot> = (1..=N).map(leaf_ingot).collect();
    let mut direct = dev_image().expect("the in-hand image opens");
    let started = Instant::now();
    for ingot in &fresh {
        direct.link(ingot).expect("the in-hand set links");
    }
    let linked = started.elapsed();
    black_box(&direct);

    // Every binding resolves; a sampled body executes through the GOT.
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
        // Bindings land in the link's deterministic key order (INV-03),
        // not symbol order — the sampled body must answer its own
        // symbol, whatever position it holds in the link order.
        let sampled = &link.bindings[usize::try_from(N / 2).expect("the bench count fits usize")];
        let handle = image
            .entry_handle(sampled.binding.symbol)
            .expect("the sampled binding published");
        assert_eq!(
            handle.call_x86_64(),
            u32::try_from(sampled.binding.symbol).expect("the bench symbols fit u32"),
            "the sampled body executes its own code"
        );
    }

    println!(
        "w16 real store→image link: {N} fns through the FileStore→loader \
         path in {} ms; the §4.1 in-hand link basis in {} ms ({} ns/fn \
         against the ~120 ns/fn derivation) — runner: linux x86-64 sandbox \
         (development class, REF-class gate pending G3), corpus: synthetic \
         10k set through a real FileStore, command: cargo bench \
         -p smelt-image --bench link",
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
