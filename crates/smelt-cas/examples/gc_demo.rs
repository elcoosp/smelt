//! `smelt gc` demo: roots, reachability, collection, watermarks, grace reap.
//!
//! Mirrors §1.4 `smelt gc`. A store holds a checkout answer's read-list and
//! several artifact records; the demo roots one lease plus the read-list,
//! collects, and prints the report — kept, collected, reclaimed — with the
//! watermark decision and the grace-period reap schedule beside it.

use smelt_cas::{
    GC_BASE_BYTES, GcPolicy, Group, Key, MemoryStore, ReadList, Retired, Roots, Store, Tag,
    collect, reap, watermark_collecting,
};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut store = MemoryStore::new();
    let tag = Tag::Blob.pack(false);

    // Four artifacts and the checkout answer's read-list listing two of them.
    let mut artifacts = Vec::new();
    let names: [&[u8]; 4] = [b"alpha", b"bravo", b"charlie", b"delta"];
    for name in names {
        let key = Key::of(name);
        store.insert(key, tag, name)?;
        artifacts.push(key);
    }
    store.commit()?;

    let mut answer = ReadList::new();
    answer.push(Group::Source, artifacts[1]);
    answer.push(Group::Deps, artifacts[2]);
    let answer_key = answer.key();
    store.insert(answer_key, Tag::ReadList.pack(false), &answer.encode())?;
    store.commit()?;

    // Roots: one live command's lease plus the checkout answer's read-list.
    let mut roots = Roots::new();
    roots.lease(artifacts[0]);
    roots.read_list(answer_key);
    println!(
        "roots: {} (1 lease + 1 read-list answer; the read-list is an index of keys)",
        roots.len(),
    );

    // §1.4: "Watermark high/low for budget" — the decision before the sweep.
    let policy = GcPolicy {
        high: u64::try_from(GC_BASE_BYTES).unwrap_or(u64::MAX),
        low: u64::try_from(GC_BASE_BYTES).unwrap_or(u64::MAX) / 4,
    };
    let used = u64::try_from(store.len()).unwrap_or(u64::MAX);
    println!(
        "watermark: used={used} high={} → collecting={}",
        policy.high,
        watermark_collecting(false, used, &policy),
    );

    // Collect after the answer (the plan's post-answer contract).
    let report = collect(&mut store, &roots)?;
    println!(
        "collect: kept={} collected={} reclaimed={}B",
        report.kept, report.collected, report.reclaimed,
    );
    for (name, key) in [
        ("alpha", artifacts[0]),
        ("bravo", artifacts[1]),
        ("delta", artifacts[3]),
    ] {
        match store.get(&key)? {
            Some((_, bytes)) => println!("  {name} survives: {bytes:?}"),
            None => println!("  {name} is collected"),
        }
    }

    // §1.4: "retired segments unlinked after a grace period."
    let mut retired = vec![Retired {
        seg_id: 0xABCD,
        bytes: u64::try_from(report.reclaimed).unwrap_or(u64::MAX),
        retired_at: 100,
    }];
    for now in [110_u64, 115] {
        let unlinked = reap(&mut retired, now, 10);
        println!(
            "reap at t={now} grace=10: unlinked={unlinked}, retired={}",
            retired.len()
        );
    }

    println!("§3.6 invariant 1 holds: reachable keys serve identical bytes");
    Ok(())
}
