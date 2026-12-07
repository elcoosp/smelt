//! §1.3 mapped-arena demo: the head and segments live in one `MAP_SHARED`
//! mapping; commit appends through it, `flush` is one `msync`, and reopen
//! maps the file in place — byte-identical to the RAM arena.

use smelt_cas::{Key, MappedStore, MemoryStore, ReferenceModel, Store, Tag};

const BODIES: [&[u8]; 3] = [b"red", b"green", b"blue"];

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let dir = std::env::temp_dir().join(format!("smelt-cas-demo-mapped-{}", std::process::id()));
    let path = dir.join("cas.bin");
    std::fs::create_dir_all(&dir)?;

    let mut store = MappedStore::create(&path)?;
    let mut model = ReferenceModel::new();
    for body in BODIES {
        let key = Key::of(body);
        store.insert(key, Tag::Blob.pack(false), body)?;
        model.insert(key, Tag::Blob.pack(false), body);
    }
    let generation = store.commit()?;
    model.commit();
    store.flush()?;
    println!(
        "committed generation {generation} with {} records into one {}-byte mapping",
        store.len(),
        store.to_bytes().len()
    );

    let reopened = MappedStore::open(&path)?;
    for (key, want) in model.iter() {
        let got = reopened.get(&key)?.expect("key must reopen");
        assert_eq!(got.1, want);
    }
    assert_eq!(reopened.generation(), generation);

    let mut ram = MemoryStore::new();
    for body in BODIES {
        ram.insert(Key::of(body), Tag::Blob.pack(false), body)?;
    }
    ram.commit()?;
    assert_eq!(
        store.to_bytes(),
        ram.into_bytes(),
        "the mapped arena and the RAM arena are byte-identical"
    );
    println!(
        "reopened {} records byte-identical through the §1.3 mapping",
        reopened.len()
    );

    drop(reopened);
    drop(store);
    std::fs::remove_dir_all(&dir)?;
    Ok(())
}
