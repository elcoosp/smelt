//! Fallback demo: Forge fails on one crate of a small cascade — the plugin
//! records exactly that crate, `smelt` re-invokes it without
//! `-Zcodegen-backend`, and the record commits to the CAS under the
//! generation's fallback key (§2.4.5).

use smelt_cas::{
    Backend, FallbackRecord, MemoryStore, Store, Tag, drive_fallback, fallback_key,
    planted_stock_ingot, planted_unrecorded,
};

fn main() {
    // The §2.3.6 cascade shape: 0 → {1, 2} → 3. Forge cannot compile unit 2.
    let units: [&[usize]; 4] = [&[], &[0], &[0], &[1, 2]];
    let report = drive_fallback(&units, &[2], false, false);

    println!("violations: {:?}", report.violations);
    for (unit, backend) in report.assignment.iter().enumerate() {
        let note = match backend {
            Backend::Forge => "forge ingots",
            Backend::Stock => "re-invoked without -Zcodegen-backend (stock rlib)",
        };
        println!("unit {unit}: {backend:?} → {note}");
    }
    println!("re-invoked: {:?}", report.reinvoked);

    // "The plugin records it": one record, committed under the fallback key.
    let record = report.record.expect("an honest run records the fallback");
    let wire = record.encode().unwrap();
    let mut store = MemoryStore::new();
    let key = fallback_key(store.generation());
    store.insert(key, Tag::Fallback.pack(false), &wire).unwrap();
    store.commit().unwrap();
    let reopened = FallbackRecord::decode(&store.get(&key).unwrap().unwrap().1).unwrap();
    let key_prefix: [u8; 4] = key.as_bytes()[..4].try_into().unwrap();
    println!(
        "record under {key_prefix:02x?}: stock units {:?}",
        reopened.units
    );

    // The planted controls show what the oracle catches (§3.7).
    println!(
        "planted stock-ingot caught: {:?}",
        planted_stock_ingot().violations
    );
    println!(
        "planted unrecorded caught: {:?}",
        planted_unrecorded().violations
    );
}
