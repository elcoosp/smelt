//! `MetadataLoader` demo: ingest a dependency's `.rmeta` into a store
//! arena, commit the generation, then answer the backend's two getters
//! through the `dyn MetadataLoader` shape the plan's `metadata_loader()`
//! expects — and show the recorded read-list diff that answers "why did
//! this rerun" when the dependency's metadata changes.

use smelt_cas::{CasMetadataLoader, Group, MemoryStore, MetadataLoader, ReadList, Target, explain};

const CORE_V1: &[u8] = b"SMRM\x00\x01core-vtables\x00\x02\x00\x00\x00\x7f";
const CORE_V2: &[u8] = b"SMRM\x00\x01core-vtables\x00\x03\x00\x00\x00\x7f";

/// Ingest one generation's dependency metadata and commit it, then answer
/// the backend's getters through the trait-object shape and return the
/// read-list the served reads recorded.
fn generation(core_rmeta: &[u8]) -> (ReadList, Vec<u8>) {
    let mut loader = CasMetadataLoader::new(MemoryStore::new());
    loader
        .ingest_metadata(Target::LinuxX86_64, "deps/libcore.rmeta", core_rmeta)
        .unwrap();
    loader.commit().unwrap();

    // The §2.3.4 wire shape: the backend asks its getters through
    // `Box<dyn MetadataLoader>`, never the concrete type. A borrow shows
    // the same dispatch here and keeps the loader reachable for its
    // read-list.
    let boxed: &dyn MetadataLoader = &loader;
    let bytes = boxed
        .get_rlib_metadata(&Target::LinuxX86_64, "deps/libcore.rmeta".as_ref())
        .unwrap();
    println!(
        "get_rlib_metadata served {}B, digest starts {:02x?}",
        bytes.len(),
        &bytes[..4]
    );

    (loader.read_list(), bytes.to_vec())
}

fn main() {
    let (prior, _) = generation(CORE_V1);
    println!("read-list deps digests: {}", prior.group(Group::Deps).len());

    // The dependency recompiles: new metadata bytes, new content key, and
    // the served read-list's `deps` group changes — `explain` names that
    // group from recorded reads (§1.4 why).
    let (current, _) = generation(CORE_V2);
    let report = explain(&prior, &current);
    println!(
        "after the dep recompiled, explain changed groups: {:?}",
        report.changed()
    );
}
