//! M2 `MetadataLoader` CAS bridge acceptance tests.
//!
//! These pin the plan's §2.3.4 "`MetadataLoader` CAS bridge (the honest
//! boundary)" spec, quoted verbatim from `docs/ARCHITECTURE.md`:
//!
//! > "`CodegenBackend::metadata_loader() -> Box<dyn MetadataLoader+Sync>`;
//! >  `get_rlib_metadata(target, path) -> MetadataRef` returns bytes from
//! >  the CAS mapping (zero disk I/O, at most one memcpy). **The front-end
//! >  still decodes these into `CrateMetadata` — that decode (~0.5–1.5 ms)
//! >  is inherent to stock rustc and is floor #1.** No public trait removes
//! >  it."
//!
//! The first test pins that acceptance criterion: every byte the loader
//! serves comes from the store arena the coordinator ingested — metadata
//! whose contents exist nowhere on this machine still loads, and only
//! through the loader. The remaining tests pin §3.6's observability
//! contract: every served read lands in the loader's read-list under the
//! plan's `deps` group (§1.4 `smelt why` answers "why did this rerun" from
//! recorded reads), a target is part of the registration key so
//! cross-compiled metadata never aliases its sibling target (§2.4.2), and
//! a staged-but-uncommitted or unknown path is an error, never a silent
//! byte (§3.6 invariant 5).

use smelt_cas::{
    CasMetadataLoader, Error, FileStore, Group, MemoryStore, MetadataLoader, ReadList, Target,
    explain,
};

/// A dependency's `.rmeta` whose exact bytes exist nowhere on this machine —
/// if the loader touched the filesystem it could not serve them.
const CORE_RMETA: &[u8] = b"SMRM\x00\x01core-vtables\x00\x02\x00\x00\x00\x7f";
const STD_RMETA: &[u8] = b"SMRM\x00\x01std-adler\x00\x03\x00\x00\x00\x5c";

fn loaded(store: MemoryStore) -> CasMetadataLoader<MemoryStore> {
    let mut loader = CasMetadataLoader::new(store);
    loader
        .ingest_metadata(Target::LinuxX86_64, "deps/libcore.rmeta", CORE_RMETA)
        .unwrap();
    loader
        .ingest_metadata(Target::AppleSilicon, "deps/libstd.rmeta", STD_RMETA)
        .unwrap();
    loader.commit().unwrap();
    loader
}

#[test]
fn rlib_metadata_bytes_come_from_the_cas_mapping_not_disk() {
    // Plan §2.3.4: "get_rlib_metadata(target, path) -> MetadataRef returns
    // bytes from the CAS mapping (zero disk I/O, at most one memcpy)."
    let loader = loaded(MemoryStore::new());
    let bytes = loader
        .get_rlib_metadata(&Target::LinuxX86_64, "deps/libcore.rmeta".as_ref())
        .unwrap();
    assert_eq!(
        bytes.as_ref(),
        CORE_RMETA,
        "the served bytes are the ingested arena bytes, byte-identical"
    );
    let dylib = loader
        .get_dylib_metadata(&Target::AppleSilicon, "deps/libstd.rmeta".as_ref())
        .unwrap();
    assert_eq!(dylib.as_ref(), STD_RMETA);
    assert_eq!(
        loader
            .get_rlib_metadata(&Target::LinuxX86_64, "deps/libmissing.rmeta".as_ref())
            .unwrap_err(),
        Error::NotFound,
        "an unregistered path is absent, never invented bytes"
    );
}

#[test]
fn rlib_and_dylib_reads_serve_identical_arena_bytes() {
    // rustc splits the two getters the way the plan's signature does; both
    // ride the same arena path and must agree byte for byte.
    let loader = loaded(MemoryStore::new());
    let via_dylib = loader
        .get_dylib_metadata(&Target::LinuxX86_64, "deps/libcore.rmeta".as_ref())
        .unwrap();
    let via_rlib = loader
        .get_rlib_metadata(&Target::LinuxX86_64, "deps/libcore.rmeta".as_ref())
        .unwrap();
    assert_eq!(via_rlib, via_dylib);
}

#[test]
fn every_served_read_is_recorded_in_the_deps_read_list() {
    // §3.6 invariant 1 + §1.4 `smelt why`: metadata reads are recorded so
    // reruns are explained from recorded reads, never by guessing.
    let loader = loaded(MemoryStore::new());
    loader
        .get_rlib_metadata(&Target::LinuxX86_64, "deps/libcore.rmeta".as_ref())
        .unwrap();
    loader
        .get_dylib_metadata(&Target::AppleSilicon, "deps/libstd.rmeta".as_ref())
        .unwrap();

    let reads = loader.read_list();
    assert_eq!(
        reads.group(Group::Deps).len(),
        2,
        "one digest per metadata record served"
    );
    assert_eq!(reads.group(Group::Source).len(), 0);
    // A re-read folds: the read-list is a set of digests, not a log.
    loader
        .get_rlib_metadata(&Target::LinuxX86_64, "deps/libcore.rmeta".as_ref())
        .unwrap();
    assert_eq!(loader.read_list().group(Group::Deps).len(), 2);

    // The recorded list explains a no-op: explain(prior, current) is clean
    // when the same metadata is re-read (§1.4 why).
    let prior = ReadList::new();
    let report = explain(&prior, &reads);
    assert_eq!(report.changed(), vec![Group::Deps]);
    let again = explain(&reads, &loader.read_list());
    assert!(again.is_clean(), "a re-read must not invent a rerun reason");
}

#[test]
fn a_target_is_part_of_the_registration_key() {
    // §2.4.2: "The triple is part of the key so a cross-compiled artifact
    // never aliases its sibling target." The same path under another target
    // is a different registration: absent, not the x86-64 bytes.
    let loader = loaded(MemoryStore::new());
    assert_eq!(
        loader
            .get_rlib_metadata(&Target::LinuxArm64, "deps/libcore.rmeta".as_ref())
            .unwrap_err(),
        Error::NotFound
    );
    // Ingesting the same bytes under the second target registers it
    // independently; one content key is reachable from both tables.
    let mut loader = CasMetadataLoader::new(MemoryStore::new());
    let first = loader
        .ingest_metadata(Target::LinuxX86_64, "deps/libcore.rmeta", CORE_RMETA)
        .unwrap();
    let second = loader
        .ingest_metadata(Target::LinuxArm64, "deps/libcore.rmeta", CORE_RMETA)
        .unwrap();
    loader.commit().unwrap();
    assert_eq!(first, second, "content-addressed: one record, two tables");
    assert_eq!(
        loader
            .get_rlib_metadata(&Target::LinuxX86_64, "deps/libcore.rmeta".as_ref())
            .unwrap()
            .as_ref(),
        CORE_RMETA
    );
    assert_eq!(
        loader
            .get_rlib_metadata(&Target::LinuxArm64, "deps/libcore.rmeta".as_ref())
            .unwrap()
            .as_ref(),
        CORE_RMETA
    );
}

#[test]
fn an_uncommitted_or_unknown_metadata_path_is_an_error_never_silent_bytes() {
    // §3.6 invariant 5: recovery returns committed values or absence.
    // Staged records are invisible until the coordinator commits, so a
    // staged-only metadata record must read as absent — never as bytes.
    let mut loader = CasMetadataLoader::new(MemoryStore::new());
    loader
        .ingest_metadata(Target::LinuxX86_64, "deps/libstaged.rmeta", b"staged")
        .unwrap();
    assert_eq!(
        loader
            .get_rlib_metadata(&Target::LinuxX86_64, "deps/libstaged.rmeta".as_ref())
            .unwrap_err(),
        Error::NotFound
    );
    // After the commit flip the same key serves.
    loader.commit().unwrap();
    assert_eq!(
        loader
            .get_rlib_metadata(&Target::LinuxX86_64, "deps/libstaged.rmeta".as_ref())
            .unwrap()
            .as_ref(),
        b"staged"
    );
}

#[test]
fn the_metadata_loader_wires_through_a_boxed_trait_object_like_the_plan_config() {
    // Plan §2.3.4: "CodegenBackend::metadata_loader() ->
    // Box<dyn MetadataLoader+Sync>" — the seam is consumed as a boxed
    // trait object; the stable stand-in must behave identically through
    // `dyn`. (The nightly trait's Send+Sync bound rides on the
    // process-global CAS handle, §2.3.1; it is not this seam's bound.)
    let loader = loaded(MemoryStore::new());
    let boxed: Box<dyn MetadataLoader> = Box::new(loader);
    assert_eq!(
        boxed
            .get_rlib_metadata(&Target::LinuxX86_64, "deps/libcore.rmeta".as_ref())
            .unwrap()
            .as_ref(),
        CORE_RMETA
    );
    assert_eq!(
        boxed
            .get_dylib_metadata(&Target::AppleSilicon, "deps/libstd.rmeta".as_ref())
            .unwrap()
            .as_ref(),
        STD_RMETA
    );
}

#[test]
fn the_durable_arena_serves_the_same_metadata_bytes_as_the_ram_arena() {
    // The plan serves metadata from the shared mapping; the seam must be
    // backend-agnostic: the file-backed arena serves byte-identical bytes.
    let dir = std::env::temp_dir().join("smelt-metadata-test");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("metadata-test.arena");
    let _ = std::fs::remove_file(&path);
    let mut loader = CasMetadataLoader::new(FileStore::create(&path).unwrap());
    loader
        .ingest_metadata(Target::LinuxX86_64, "deps/libcore.rmeta", CORE_RMETA)
        .unwrap();
    loader.commit().unwrap();
    assert_eq!(
        loader
            .get_rlib_metadata(&Target::LinuxX86_64, "deps/libcore.rmeta".as_ref())
            .unwrap()
            .as_ref(),
        CORE_RMETA
    );
    let _ = std::fs::remove_file(&path);
}
