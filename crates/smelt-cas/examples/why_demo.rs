//! `smelt why` demo: record two builds' read-lists and explain the rerun.
//!
//! Mirrors §1.4 `smelt why`: store a prior build's read-list and a current
//! build's read-list in the CAS, then print the group(s) that changed and the
//! specific input digests — the answer to "why did this rerun", read from
//! recorded reads, never guessed.

use std::collections::BTreeMap;

use smelt_cas::{Group, GroupDiff, Key, MemoryStore, ReadList, Store, Tag, Why};

/// A recorded input digest for the demo.
fn input(label: &[u8]) -> Key {
    Key::domain("smelt why demo", &[label])
}

fn store_read_list(
    store: &mut MemoryStore,
    list: &ReadList,
) -> Result<Key, Box<dyn std::error::Error>> {
    let key = list.key();
    store.insert(key, Tag::ReadList.pack(false), &list.encode())?;
    Ok(key)
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut prior = ReadList::new();
    prior.push(Group::Source, input(b"src/main.rs"));
    prior.push(Group::Source, input(b"src/lib.rs"));
    prior.push(Group::Deps, input(b"serde-1.0"));
    prior.push(Group::Env, input(b"CARGO_ENC=debug"));
    prior.push(Group::Flags, input(b"-Copt-level=0"));

    let mut current = ReadList::new();
    current.push(Group::Source, input(b"src/main.rs"));
    // src/lib.rs replaced by src/lib.rs + a new module — a changed source set.
    current.push(Group::Source, input(b"src/lib.rs"));
    current.push(Group::Source, input(b"src/why.rs"));
    current.push(Group::Deps, input(b"serde-1.0"));
    current.push(Group::Env, input(b"CARGO_ENC=release"));
    current.push(Group::Flags, input(b"-Copt-level=0"));

    let mut store = MemoryStore::new();
    let prior_key = store_read_list(&mut store, &prior)?;
    let current_key = store_read_list(&mut store, &current)?;
    store.commit()?;

    let report = store.explain(&prior_key, &current_key)?;
    if report.is_clean() {
        println!("no inputs changed; the build would not rerun");
        return Ok(());
    }
    let names: BTreeMap<Key, &str> = [
        (input(b"src/lib.rs"), "src/lib.rs"),
        (input(b"src/why.rs"), "src/why.rs"),
        (input(b"CARGO_ENC=release"), "CARGO_ENC=release"),
        (input(b"CARGO_ENC=debug"), "CARGO_ENC=debug"),
    ]
    .into_iter()
    .collect();
    for group in report.changed() {
        match report.group(group) {
            GroupDiff::Unchanged => {}
            GroupDiff::Changed { added, removed } => {
                println!("{group:?} changed:");
                for key in added {
                    println!("  + {}", names.get(key).copied().unwrap_or("unknown"));
                }
                for key in removed {
                    println!("  - {}", names.get(key).copied().unwrap_or("unknown"));
                }
            }
        }
    }
    Ok(())
}
