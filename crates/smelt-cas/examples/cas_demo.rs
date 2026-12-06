//! Minimal smelt-cas demo: build a generation, reopen it, and read back.

use smelt_cas::{Key, MemoryStore, ReferenceModel, Store, Tag};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut store = MemoryStore::new();
    let mut model = ReferenceModel::new();
    let tag = Tag::Blob.pack(false);
    for body in [b"red".as_slice(), b"green".as_slice(), b"blue".as_slice()] {
        let key = Key::of(body);
        store.insert(key, tag, body)?;
        model.insert(key, tag, body);
    }
    let generation = store.commit()?;
    model.commit();
    println!(
        "committed generation {generation} with {} records",
        store.len()
    );

    let bytes = store.into_bytes();
    let reopened = MemoryStore::from_bytes(bytes)?;
    for (key, want) in model.iter() {
        let got = reopened.get(&key)?.expect("key must reopen");
        assert_eq!(got.1, want);
    }
    println!("reopened {} records byte-identical", reopened.len());
    Ok(())
}
