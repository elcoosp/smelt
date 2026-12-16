//! Rerun demo: a build script's declared files and env values are keyed
//! into the rerun decision; unchanged declarations reuse the cached run; a
//! changed declared file forces the rerun; the `OUT_DIR` digest joins the
//! reading crate's key; the outputs are cached by content (§3.2).

use smelt_cas::{
    Group, Key, MemoryStore, ReadList, RerunOp, Store, Tag, drive_rerun, join_out_dir,
    planted_stale_reuse, planted_unjoined_out_dir, rerun_key, rerun_schedule,
};

fn main() {
    // The §3.2 fixture: a config.rs-emitting build script.
    let op = rerun_schedule();
    let first = drive_rerun(&op);
    println!("violations: {:?}", first.violations);
    println!(
        "run key {} · rerun: {} (no prior record)",
        first.key, first.rerun
    );

    // The coordinator stores the declarations after the run; feeding them
    // back as `prior`, unchanged declarations reuse the cached run. A
    // changed declared file: the script reruns, under a moved key.
    let mut hit_op = op.clone();
    hit_op.prior = Some(op.declared.clone());
    let hit = drive_rerun(&hit_op);
    println!("unchanged declarations: rerun = {}", hit.rerun);

    let mut changed = RerunOp {
        declared: ReadList::new(),
        prior: Some(op.declared.clone()),
        ..op.clone()
    };
    changed
        .declared
        .push(Group::Source, Key::of(b"config/base.toml (changed)"));
    changed
        .declared
        .push(Group::Env, Key::of(b"SMELT_FEATURE=x"));
    let rerun = drive_rerun(&changed);
    println!(
        "declared file changed: rerun = {}, key moved = {}",
        rerun.rerun,
        rerun.key != first.key
    );

    // The outputs are cached by content: the store serves the bytes only
    // under the BLAKE3 of themselves.
    let mut store = MemoryStore::new();
    let output = b"generated config.rs";
    store
        .insert(Key::of(output), Tag::Blob.pack(false), output)
        .unwrap();
    store.commit().unwrap();
    println!(
        "cached output served: {:?}",
        store.get(&Key::of(output)).unwrap().map(|(_, bytes)| bytes)
    );

    // The `OUT_DIR` digest joins the reading crate's key: a rebuilt `OUT_DIR`
    // moves the reader, a byte-identical one does not.
    let joined = join_out_dir(&op.unit, &op.out_dir);
    let rebuilt = join_out_dir(&op.unit, &Key::of(b"`OUT_DIR` bytes (rebuilt)"));
    println!(
        "reader key moved by a rebuilt `OUT_DIR`: {}",
        joined != rebuilt
    );

    // The planted controls show what the oracle catches (§3.7).
    println!(
        "planted stale-reuse caught: {:?}",
        planted_stale_reuse().violations
    );
    println!(
        "planted unjoined `OUT_DIR` caught: {:?}",
        planted_unjoined_out_dir().violations
    );
    let _ = rerun_key;
}
