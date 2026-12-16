//! Native cache demo: a `cc` compilation's cache key covers compiler,
//! flags, and source content; an unchanged invocation reuses the cached
//! object, a changed flag forces the compile; the object record is
//! content-addressed in the same CAS; the linker stage pulls a committed
//! record; the restore ladder copies — never hardlinks — a mutable native
//! object across a filesystem boundary (§3.3).

use smelt_cas::{
    Key, MemoryStore, NativeRecord, Store, Tag, drive_native, native_key, native_schedule,
    planted_hardlinked_restore, planted_missing_link_input, planted_stale_object,
};

fn main() {
    // The §3.3 fixture: a zstd-style native dependency for a crate's ingot.
    let op = native_schedule();
    let first = drive_native(&op);
    println!("violations: {:?}", first.violations);
    println!(
        "cache key {} · recomputed {} · hit: {} (no cache record)",
        first.key,
        native_key(&op.compiler, &op.flags, &op.source),
        first.hit
    );

    // The coordinator stores the ledger after the run; feeding it back as
    // `cached`, an identical invocation reuses the cached object. One flag
    // added: the key moves and the object recompiles.
    let mut hit_op = op.clone();
    hit_op.cached = Some(NativeRecord {
        key: first.key,
        object: op.object,
    });
    let hit = drive_native(&hit_op);
    println!("unchanged invocation: hit = {}", hit.hit);

    let mut moved = op.clone();
    moved.flags.push("-DZSTD_MULTITHREAD".into());
    moved.cached = Some(NativeRecord {
        key: first.key,
        object: op.object,
    });
    let recompiled = drive_native(&moved);
    println!(
        "flag added: hit = {}, key moved = {}",
        recompiled.hit,
        recompiled.key != first.key
    );

    // The object is content-addressed in the same CAS: the store serves
    // the bytes only under the BLAKE3 of themselves.
    let mut store = MemoryStore::new();
    let object = b"native object bytes";
    store
        .insert(Key::of(object), Tag::NativeObject.pack(false), object)
        .unwrap();
    store.commit().unwrap();
    println!(
        "committed object served: {:?}",
        store.get(&Key::of(object)).unwrap().map(|(_, bytes)| bytes)
    );

    // The restore ladder: the `CoW` clone on the store's filesystem, a
    // plain copy across one — never the hardlink rung for a mutable
    // object.
    let mut across = op.clone();
    across.cross_fs = true;
    println!(
        "restore rungs: same fs = {:?}, cross fs = {:?}",
        drive_native(&op).restore,
        drive_native(&across).restore
    );

    // The planted controls show what the oracle catches (§3.7).
    println!(
        "planted stale object caught: {:?}",
        planted_stale_object().violations
    );
    println!(
        "planted hardlinked restore caught: {:?}",
        planted_hardlinked_restore().violations
    );
    println!(
        "planted missing link input caught: {:?}",
        planted_missing_link_input().violations
    );
}
