//! The §5 W16 runnable demo: real CAS ingots → real image → GOT execution.
//!
//! Run with `cargo run -p smelt-image --example real_link_demo`. The demo
//! writes a small crate's ingot set into a real `FileStore` (the §2.4.4
//! emit's record shape), links it through the crate's
//! `link_crate_ingots` into the §2.5.1 dev reservation (§2.5.2's Linux
//! memfd dual map), executes the linked bodies through the §2.5.4 GOT
//! release store, and prints the link cost against the plan's §4.1
//! derivation.

use std::time::Instant;

use smelt_cas::{FileStore, Ingot, IngotBuilder, Key, Store, Tag, sync_core_pipelines};
use smelt_image::{dev_image, link_crate_ingots};

/// How many fixture bodies the demo crate carries.
const FN_COUNT: u64 = 128;

/// A real executable x86-64 body: `mov eax, imm32; ret` answering the
/// symbol id.
fn leaf_ingot(symbol: u64) -> Ingot {
    let key = Key::domain("smelt image demo", &[&symbol.to_le_bytes()]);
    let mut code = Vec::with_capacity(6);
    code.push(0xB8); // mov eax, imm32
    code.extend_from_slice(
        &u32::try_from(symbol)
            .expect("demo symbols fit u32")
            .to_le_bytes(),
    );
    code.push(0xC3); // ret
    let mut builder = IngotBuilder::new(key);
    builder.symbol(symbol);
    builder.code(&code);
    builder.rodata(&symbol.to_le_bytes());
    builder.finish().expect("the demo ingot builds")
}

fn main() {
    let mut dir = std::env::temp_dir();
    dir.push(format!("smelt-image-demo-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("the demo dir creates");

    // The emit side: one `Tag::Ingot` record per compile key plus the
    // crate's `Tag::IngotIndex` — the §2.4.4 record shape in a real store.
    let mut store = FileStore::create(&dir.join("demo.cas")).expect("the demo store creates");
    let mut keys = Vec::new();
    for symbol in 1..=FN_COUNT {
        let ingot = leaf_ingot(symbol);
        let key = Key::from_bytes(ingot.header().key);
        store
            .insert(key, Tag::Ingot.pack(false), &ingot.to_bytes())
            .expect("the demo ingot inserts");
        keys.push(key);
    }
    let index = smelt_cas::CrateIngotIndex::new(keys);
    let encoded = index.encode().expect("the demo index encodes");
    store
        .insert(
            smelt_cas::crate_ingot_index_key("demo"),
            Tag::IngotIndex.pack(false),
            &encoded,
        )
        .expect("the demo index inserts");
    store.commit().expect("the demo store commits");

    // The runtime side: the §2.5.1 dev reservation, the §2.5.6 link.
    let mut image = dev_image().expect("the §2.5.1 dev reservation opens");
    let started = Instant::now();
    let link = link_crate_ingots(&store, &mut image, "demo").expect("the demo crate links");
    let elapsed = started.elapsed();

    // Every body executes through its GOT entry where the x86-64 words
    // execute.
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    for bound in &link.bindings {
        let handle = image
            .entry_handle(bound.binding.symbol)
            .expect("the demo symbol published");
        assert_eq!(
            handle.call_x86_64(),
            u32::try_from(bound.binding.symbol).expect("demo symbols fit u32"),
            "the demo body executes its own code"
        );
    }
    #[cfg(not(all(target_os = "linux", target_arch = "x86_64")))]
    let _ = &link;

    let per_fn_ns = elapsed.as_nanos() / u128::from(FN_COUNT);
    println!(
        "smelt-image demo: {} fns linked from a real FileStore in {} ms \
         ({per_fn_ns} ns/fn) against the §4.1 derivation ~120 ns/fn; every \
         body executed through the GOT; sync-core membarrier issued: {}",
        FN_COUNT,
        elapsed.as_millis(),
        sync_core_pipelines(),
    );

    let _ = std::fs::remove_dir_all(&dir);
}
