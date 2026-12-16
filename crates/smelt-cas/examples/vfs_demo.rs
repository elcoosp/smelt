//! `FileLoader` VFS demo: ingest sources into a store arena, commit the
//! generation, then answer the front-end's three questions through the
//! `dyn FileLoader` shape the plan's `Config.file_loader` expects — and
//! show the recorded read-list diff that answers "why did this rerun".

use smelt_cas::{CasFileLoader, FileLoader, Group, MemoryStore, ReadList, explain};

const V1: &str = "pub fn ignite() -> u32 { 314_159 }\n";
const V2: &str = "pub fn ignite() -> u32 { 271_828 }\n";
const DRIVER: &str = "pub struct Pool;\n";

/// Ingest one generation's sources and commit them, then answer the
/// front-end's questions through the trait-object shape and return the
/// read-list the served reads recorded.
fn generation(ignite: &str) -> (ReadList, String) {
    let mut loader = CasFileLoader::new(MemoryStore::new());
    loader
        .ingest_source("src/ignite.rs", ignite.as_bytes())
        .unwrap();
    loader
        .ingest_source("src/driver.rs", DRIVER.as_bytes())
        .unwrap();
    loader.commit().unwrap();

    // The §2.3.3 wire shape: the session asks its questions through
    // `Box<dyn FileLoader>`, never the concrete type. A borrow shows the
    // same dispatch here and keeps the loader reachable for its read-list.
    let boxed: &dyn FileLoader = &loader;
    println!(
        "file_exists(src/ignite.rs) = {}, file_exists(src/missing.rs) = {}",
        boxed.file_exists("src/ignite.rs".as_ref()),
        boxed.file_exists("src/missing.rs".as_ref())
    );
    let bytes = boxed.read_file("src/ignite.rs".as_ref()).unwrap();
    let text = String::from_utf8_lossy(&bytes).into_owned();
    println!("read_file served {}B: {text:?}", bytes.len());

    (loader.read_list(), text)
}

fn main() {
    let (prior, _) = generation(V1);
    println!(
        "read-list source digests: {}",
        prior.group(Group::Source).len()
    );

    // An edit reruns the front-end: the served read-list's `source` group
    // changes, and `explain` names that group from recorded reads.
    let (current, _) = generation(V2);
    let report = explain(&prior, &current);
    println!(
        "after the edit, explain changed groups: {:?}",
        report.changed()
    );
}
