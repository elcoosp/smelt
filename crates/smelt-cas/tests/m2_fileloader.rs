//! M2 `FileLoader` VFS acceptance tests.
//!
//! These pin the plan's §2.3.3 "Custom `FileLoader` VFS" spec, quoted
//! verbatim from `docs/ARCHITECTURE.md`:
//!
//! > "`rustc_interface::Config.file_loader = Some(Box<CasFileLoader>)`.
//! >  `CasFileLoader::file_exists/read_file/read_binary_file` serve source
//! >  bytes from the shared CAS/VFS RAM arena. **No source file is read
//! >  from disk on the hot path.**"
//!
//! The first test pins that acceptance criterion: every byte a
//! [`CasFileLoader`] serves comes from the store arena the coordinator
//! ingested — sources whose contents exist nowhere on this machine still
//! load, and only through the loader. The remaining tests pin §3.6's
//! observability contract: every served read lands in the loader's
//! read-list under the plan's `source` group, so `smelt why` can answer
//! "why did this rerun" from recorded reads (§1.4 `smelt why`), and a
//! staged-but-uncommitted or unknown source is an error, never a silent
//! byte (§3.6 invariant 5).

use smelt_cas::{CasFileLoader, Error, FileLoader, FileStore, Group, MemoryStore, ReadList};

/// A source whose exact bytes exist nowhere on this machine — if the loader
/// touched the filesystem it could not serve them.
const INGOT_RS: &str = "mod forge;\npub fn ignite() -> u32 { 314_159 }\n";
const DRIVER_RS: &str = "pub struct Pool;\n";
const BINARY: &[u8] = &[0u8, 159, 146, 150, 255, 0, 7];

fn loaded(store: MemoryStore) -> CasFileLoader<MemoryStore> {
    let mut loader = CasFileLoader::new(store);
    loader
        .ingest_source("src/ingot.rs", INGOT_RS.as_bytes())
        .unwrap();
    loader
        .ingest_source("src/driver.rs", DRIVER_RS.as_bytes())
        .unwrap();
    loader.ingest_source("vendor/blob.bin", BINARY).unwrap();
    loader.commit().unwrap();
    loader
}

#[test]
fn served_source_bytes_come_from_the_arena_not_disk() {
    // Plan §2.3.3: "serve source bytes from the shared CAS/VFS RAM arena.
    // No source file is read from disk on the hot path."
    let loader = loaded(MemoryStore::new());
    assert!(loader.file_exists("src/ingot.rs".as_ref()));
    assert!(loader.file_exists("vendor/blob.bin".as_ref()));
    assert!(
        !loader.file_exists("src/never_ingested.rs".as_ref()),
        "an unregistered path does not exist to the front-end"
    );
    assert_eq!(
        loader.read_file("src/ingot.rs".as_ref()).unwrap().as_ref(),
        INGOT_RS.as_bytes(),
        "the served bytes are the ingested arena bytes, byte-identical"
    );
    assert_eq!(
        loader.read_file("src/driver.rs".as_ref()).unwrap().as_ref(),
        DRIVER_RS.as_bytes()
    );
    assert_eq!(
        loader
            .read_binary_file("vendor/blob.bin".as_ref())
            .unwrap()
            .as_ref(),
        BINARY
    );
}

#[test]
fn read_file_and_read_binary_file_serve_identical_arena_bytes() {
    // The plan splits the two reads the way rustc's trait does; both ride
    // the same arena path and must agree byte for byte.
    let loader = loaded(MemoryStore::new());
    let text_via_binary = loader.read_binary_file("src/ingot.rs".as_ref()).unwrap();
    let text_via_text = loader.read_file("src/ingot.rs".as_ref()).unwrap();
    assert_eq!(text_via_text, text_via_binary);
    assert_eq!(
        loader.read_file("vendor/blob.bin".as_ref()).unwrap(),
        loader.read_binary_file("vendor/blob.bin".as_ref()).unwrap()
    );
}

#[test]
fn every_served_read_is_recorded_in_the_source_read_list() {
    // §3.6 invariant 1 + §1.4 `smelt why`: reads are recorded so reruns are
    // explained from recorded reads, never by guessing.
    let loader = loaded(MemoryStore::new());
    loader.read_file("src/ingot.rs".as_ref()).unwrap();
    loader.read_binary_file("vendor/blob.bin".as_ref()).unwrap();

    let reads = loader.read_list();
    assert_eq!(
        reads.group(Group::Source).len(),
        2,
        "one digest per file read"
    );
    assert_eq!(reads.group(Group::Deps).len(), 0);
    // A re-read folds: the read-list is a set of digests, not a log.
    loader.read_file("src/ingot.rs".as_ref()).unwrap();
    assert_eq!(loader.read_list().group(Group::Source).len(), 2);

    // The recorded list explains a no-op: explain(prior, current) is clean
    // when the same sources are re-read (§1.4 why).
    let prior = ReadList::new();
    let report = smelt_cas::explain(&prior, &reads);
    assert_eq!(report.changed(), vec![Group::Source]);
    let again = smelt_cas::explain(&reads, &loader.read_list());
    assert!(again.is_clean(), "a re-read must not invent a rerun reason");
}

#[test]
fn an_uncommitted_or_unknown_source_is_an_error_never_silent_bytes() {
    // §3.6 invariant 5: recovery returns committed values or absence.
    // Staged records are invisible until the coordinator commits, so a
    // staged-only source must read as absent — never as bytes.
    let mut loader = CasFileLoader::new(MemoryStore::new());
    loader
        .ingest_source("src/staged.rs", b"fn staged() {}\n")
        .unwrap();
    assert!(
        !loader.file_exists("src/staged.rs".as_ref()),
        "a staged record is not committed yet"
    );
    assert_eq!(
        loader.read_file("src/staged.rs".as_ref()).unwrap_err(),
        Error::NotFound
    );
    assert_eq!(
        loader.read_file("src/unknown.rs".as_ref()).unwrap_err(),
        Error::NotFound
    );
    assert_eq!(
        loader
            .read_binary_file("src/unknown.bin".as_ref())
            .unwrap_err(),
        Error::NotFound
    );
    // After the commit flip the same key serves.
    loader.commit().unwrap();
    assert!(loader.file_exists("src/staged.rs".as_ref()));
    assert_eq!(
        loader.read_file("src/staged.rs".as_ref()).unwrap().as_ref(),
        b"fn staged() {}\n"
    );
}

#[test]
fn the_file_loader_wires_through_a_trait_object_like_the_plan_config() {
    // Plan §2.3.3: "rustc_interface::Config.file_loader =
    // Some(Box<CasFileLoader>)" — the seam is consumed as a boxed trait
    // object; the stable stand-in must behave identically through `dyn`.
    let loader = loaded(MemoryStore::new());
    let boxed: Box<dyn FileLoader> = Box::new(loader);
    assert!(boxed.file_exists("src/driver.rs".as_ref()));
    assert_eq!(
        boxed.read_file("src/driver.rs".as_ref()).unwrap().as_ref(),
        DRIVER_RS.as_bytes()
    );
}

#[test]
fn the_durable_arena_serves_the_same_bytes_as_the_ram_arena() {
    // The plan serves sources from the shared mapping; the seam must be
    // backend-agnostic: the file-backed arena serves byte-identical bytes.
    let dir = std::env::temp_dir().join("smelt-vfs-test");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("vfs-test.arena");
    let _ = std::fs::remove_file(&path);
    let mut loader = CasFileLoader::new(FileStore::create(&path).unwrap());
    loader
        .ingest_source("src/ingot.rs", INGOT_RS.as_bytes())
        .unwrap();
    loader.commit().unwrap();
    assert_eq!(
        loader.read_file("src/ingot.rs".as_ref()).unwrap().as_ref(),
        INGOT_RS.as_bytes()
    );
    let _ = std::fs::remove_file(&path);
}
