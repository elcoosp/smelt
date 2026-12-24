//! W62: the N-writer fleet concurrency and lease/GC correctness gate.
//!
//! The portfolio's fleet narrative is many agent worktrees sharing one
//! records store: every worktree holds its own [`FileStore`] handle over the
//! same file and commits concurrently. The store's contract (§2.2.1) is the
//! two-slot flip under an exclusive `flock` with a watermark-bounded
//! re-read of the head: a writer appends only its own delta segment past the
//! bytes a concurrent writer landed, writes the inactive slot in place, and
//! a reader serves the newest whole slot whose segment verifies.
//!
//! These tests drive that contract with real threads and prove:
//!
//! * every record every writer committed is readable afterwards and
//!   verifies by content key (no lost updates, no torn served bytes);
//! * a reader reopening in a loop mid-flight never observes a torn head;
//! * a lease/GC pass over the store keeps every live lease's records and
//!   never reaps them, while a planted dropped lease IS reaped;
//! * a writer that fell behind a concurrent GC rewrite still commits;
//! * a crash-torn tail (a partial append) never poisons the commits that
//!   follow it.
//!
//! The last two are the concurrency defects this gate found and pinned: a
//! writer whose watermark was not behind the rewritten file adopted a
//! franken-arena and failed `Error::Torn`, and a partial append left the
//! walk blind to every later segment appended after the torn bytes.

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Barrier};
use std::time::Instant;

use smelt_cas::{FileStore, Key, Lease, Store, Tag, scan, unify};

const BLOB: u16 = Tag::Blob.pack(false);
const RECORDED: u16 = Tag::Certificate.pack(false);
const WRITERS: usize = 4;
const ROUNDS: usize = 24;

fn scratch(name: &str) -> PathBuf {
    let mut path = std::env::temp_dir();
    path.push(format!(
        "smelt-cas-m9-w62-{name}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_nanos())
    ));
    let _ = std::fs::remove_file(&path);
    let _ = std::fs::remove_dir_all(&path);
    path
}

fn cleanup(path: &Path) {
    let _ = std::fs::remove_file(path);
    let _ = std::fs::remove_dir_all(path);
}

/// One unique content-addressed record's bytes, deterministic per writer
/// and round. The trailing marker makes a partial or torn serve detectable
/// by exact comparison.
fn unique_payload(writer: usize, round: usize) -> Vec<u8> {
    let header = format!("smelt-w62 unique writer={writer} round={round} ");
    let mut bytes = header.into_bytes();
    let seed = u32::try_from(writer * 31 + round).expect("the seed fits");
    for index in 0..256_u32 {
        bytes.extend_from_slice(&seed.wrapping_add(index).to_le_bytes());
    }
    bytes.extend_from_slice(b"END");
    bytes
}

/// A restated (non-content-addressed) value for the shared logical key:
/// every writer overwrites the same key each round, so the final served
/// value must be one of these complete values, never a torn mix.
fn shared_payload(writer: usize, round: usize) -> Vec<u8> {
    let mut bytes = format!("smelt-w62 shared writer={writer} round={round} ").into_bytes();
    bytes.extend(std::iter::repeat_n(
        u8::try_from((writer + round) % 251).expect("a byte"),
        300,
    ));
    bytes.extend_from_slice(b"END");
    bytes
}

fn unique_key(writer: usize, round: usize) -> Key {
    Key::of(&unique_payload(writer, round))
}

fn shared_key() -> Key {
    Key::domain("smelt w62 shared key", &[b"fleet"])
}

/// The lease directory entries as `(pid, bytes)` pairs parsed from the
/// `<pid>.lease` file names, sorted by pid for determinism.
fn lease_entries(dir: &Path) -> Vec<(u32, Vec<u8>)> {
    let mut entries: Vec<(u32, Vec<u8>)> = std::fs::read_dir(dir)
        .expect("the lease dir reads")
        .map(|entry| {
            let entry = entry.expect("a lease entry reads");
            let name = entry.file_name();
            let name = name.to_string_lossy();
            let pid = name
                .strip_suffix(".lease")
                .and_then(|pid| pid.parse::<u32>().ok())
                .unwrap_or_else(|| panic!("a lease file is named <pid>.lease: {name}"));
            (
                pid,
                std::fs::read(entry.path()).expect("the lease bytes read"),
            )
        })
        .collect();
    entries.sort_by_key(|(pid, _)| *pid);
    entries
}

/// One fleet run: `WRITERS` threads, each with its OWN `FileStore` handle
/// over the same file, commit `ROUNDS` times while a reader reopens the
/// store in a loop. Returns the final reader's view for the assertions.
fn run_fleet(store_path: &Path) -> FileStore {
    // A base record so every writer opens onto a non-empty, committed store.
    let mut base = FileStore::create(store_path).expect("the base store creates");
    let base_bytes = b"smelt w62 fleet base".to_vec();
    base.insert(Key::of(&base_bytes), BLOB, &base_bytes)
        .expect("the base record inserts");
    base.commit().expect("the base commits");
    drop(base);

    let barrier = Arc::new(Barrier::new(WRITERS + 1));
    let stop = Arc::new(AtomicBool::new(false));
    let mut writers = Vec::with_capacity(WRITERS);
    for writer in 0..WRITERS {
        let path = store_path.to_path_buf();
        let barrier = Arc::clone(&barrier);
        writers.push(std::thread::spawn(move || {
            // Each worktree has its own handle, opened before the fleet
            // starts committing.
            let mut store = FileStore::open(&path).expect("the writer handle opens");
            barrier.wait();
            for round in 0..ROUNDS {
                let body = unique_payload(writer, round);
                let key = Key::of(&body);
                store
                    .insert(key, BLOB, &body)
                    .expect("the unique record inserts");
                let shared = shared_payload(writer, round);
                store
                    .insert(shared_key(), RECORDED, &shared)
                    .expect("the shared record inserts");
                store.commit().expect("the fleet commit lands");
                let served = store
                    .get(&key)
                    .expect("the writer reads its own record")
                    .expect("the writer's own record is committed");
                assert_eq!(served.1, body, "the writer serves its own exact bytes");
            }
        }));
    }

    // The reader loop: open, probe, drop — in a loop until the writers are
    // done. A torn head (an `open` error) or a torn served byte (a served
    // value that is not one of the writer's complete values) fails here.
    let path = store_path.to_path_buf();
    let reader_barrier = Arc::clone(&barrier);
    let reader_stop = Arc::clone(&stop);
    let reader = std::thread::spawn(move || {
        let valid_shared: Vec<Vec<u8>> = (0..WRITERS)
            .flat_map(|writer| (0..ROUNDS).map(move |round| shared_payload(writer, round)))
            .collect();
        let mut opens = 0_usize;
        let mut probes = 0_usize;
        reader_barrier.wait();
        while !reader_stop.load(Ordering::Relaxed) || opens == 0 {
            match FileStore::open(&path) {
                Ok(store) => {
                    opens += 1;
                    // Every served record must be exact: the unique keys are
                    // content-addressed (their key IS the BLAKE3 of the
                    // bytes), and the shared key must hold a complete write.
                    for sample in 0..WRITERS {
                        let round = (opens * sample) % ROUNDS;
                        let key = unique_key(sample, round);
                        match store.get(&key) {
                            Ok(Some((_, served))) => {
                                probes += 1;
                                assert_eq!(
                                    served,
                                    unique_payload(sample, round),
                                    "a served record matches its committed bytes"
                                );
                            }
                            Ok(None) => {}
                            Err(error) => {
                                panic!("the reader observed a torn record: {error}")
                            }
                        }
                    }
                    match store.get(&shared_key()) {
                        Ok(Some((_, served))) => {
                            probes += 1;
                            assert!(
                                valid_shared.contains(&served),
                                "the shared key serves a complete writer value, never a torn mix"
                            );
                        }
                        Ok(None) => {}
                        Err(error) => panic!("the reader observed a torn shared record: {error}"),
                    }
                }
                Err(error) => panic!("the reader observed a torn head: {error}"),
            }
        }
        (opens, probes)
    });

    for writer in writers {
        writer.join().expect("the writer thread finishes");
    }
    stop.store(true, Ordering::Relaxed);
    let (opens, probes) = reader.join().expect("the reader thread finishes");
    assert!(opens > 0, "the reader reopened the store at least once");
    assert!(probes > 0, "the reader probed committed records mid-flight");
    FileStore::open(store_path).expect("the final store opens")
}

#[test]
fn a_fleet_of_writers_loses_no_record_and_never_serves_a_torn_head() {
    let path = scratch("fleet");
    let reader = run_fleet(&path);

    // Every unique record from every writer is readable and verifies by
    // content key: no lost update, no torn served bytes.
    for writer in 0..WRITERS {
        for round in 0..ROUNDS {
            let key = unique_key(writer, round);
            let (_, served) = reader
                .get(&key)
                .expect("the fleet reader probes")
                .expect("every writer's record is committed");
            assert_eq!(
                Key::of(&served),
                key,
                "the served record verifies by its content key (writer {writer}, round {round})"
            );
            assert_eq!(served, unique_payload(writer, round));
        }
    }

    // The shared key holds one complete writer value, never a torn mix.
    let (tag, shared) = reader
        .get(&shared_key())
        .expect("the shared key probes")
        .expect("the shared key is committed");
    assert_eq!(tag, RECORDED);
    let valid_shared =
        (0..WRITERS).any(|writer| (0..ROUNDS).any(|round| shared_payload(writer, round) == shared));
    assert!(
        valid_shared,
        "the shared key serves a complete writer value"
    );

    cleanup(&path);
}

/// The two-lease fixture: this live process leases three writers' records,
/// a reaped child process leases a fourth writer's record.
struct LeaseFixture {
    dir: PathBuf,
    live_pid: u32,
    live_roots: Vec<Key>,
    stale_pid: u32,
    stale_root: Key,
}

fn lease_fixture() -> LeaseFixture {
    let live_pid = std::process::id();
    let mut child = std::process::Command::new("sh")
        .args(["-c", "exit 0"])
        .spawn()
        .expect("the child spawns");
    let stale_pid = child.id();
    let _ = child.wait();
    let dir = scratch("leases");
    std::fs::create_dir_all(&dir).expect("the lease dir creates");
    let live_roots: Vec<Key> = (0..3).map(|writer| unique_key(writer, 0)).collect();
    let stale_root = unique_key(3, 0);
    let live_lease = Lease {
        pid: live_pid,
        generation: 1,
        roots: live_roots.clone(),
    };
    let stale_lease = Lease {
        pid: stale_pid,
        generation: 1,
        roots: vec![stale_root],
    };
    std::fs::write(dir.join(format!("{live_pid}.lease")), live_lease.encode())
        .expect("the live lease writes");
    std::fs::write(dir.join(format!("{stale_pid}.lease")), stale_lease.encode())
        .expect("the stale lease writes");
    LeaseFixture {
        dir,
        live_pid,
        live_roots,
        stale_pid,
        stale_root,
    }
}

/// Scan the lease directory with the real liveness predicate and fold the
/// live leases into the collection's root keys.
fn live_roots_from_leases(fixture: &LeaseFixture) -> Vec<Key> {
    let entries = lease_entries(&fixture.dir);
    let alive = |pid: u32| pid == fixture.live_pid;
    let scanned = scan(
        entries.iter().map(|(pid, bytes)| (*pid, bytes.as_slice())),
        &alive,
    );
    assert_eq!(scanned.live.len(), 1, "the live lease protects");
    assert_eq!(
        scanned.stale,
        vec![fixture.stale_pid],
        "the dead lease is stale"
    );
    assert!(scanned.refused.is_empty(), "no lease bytes are refused");
    let roots = unify(&scanned);
    roots.keys().collect()
}

fn assert_served(reader: &FileStore, roots: &[Key]) {
    for (writer, key) in roots.iter().enumerate() {
        let (_, served) = reader
            .get(key)
            .expect("a surviving root probes")
            .expect("a surviving live lease's record stays");
        assert_eq!(served, unique_payload(writer, 0));
    }
}

#[test]
fn a_lease_gc_pass_keeps_every_live_lease_and_reaps_a_dropped_one() {
    let path = scratch("gc");
    let _ = run_fleet(&path);
    let fixture = lease_fixture();
    let root_keys = live_roots_from_leases(&fixture);

    let expand = |_key: Key, _record: Option<(u16, Vec<u8>)>| Vec::<Key>::new();
    let mut store = FileStore::open(&path).expect("the store opens for gc");
    let collection = store
        .collect_persist(&root_keys, &expand)
        .expect("the lease gc pass collects");
    assert_eq!(
        collection.kept,
        fixture.live_roots.len(),
        "only the live roots stay"
    );
    drop(store);

    let reader = FileStore::open(&path).expect("the collected store opens");
    assert_served(&reader, &fixture.live_roots);
    assert!(
        reader
            .get(&fixture.stale_root)
            .expect("the stale root probes")
            .is_none(),
        "the stale lease's dropped record is reaped"
    );
    assert!(
        reader
            .get(&unique_key(0, 1))
            .expect("an unrooted record probes")
            .is_none(),
        "an unrooted record is collected"
    );
    assert!(
        reader
            .get(&shared_key())
            .expect("the shared key probes")
            .is_none(),
        "the unrooted shared key is collected"
    );

    // The planted control: drop one live lease's root from the collection's
    // root set. That dropped record IS reaped; the surviving lease's roots
    // stay.
    let mut planted_roots = fixture.live_roots.clone();
    let dropped = planted_roots.pop().expect("one live root is dropped");
    let mut store = FileStore::open(&path).expect("the store reopens for the planted pass");
    store
        .collect_persist(&planted_roots, &expand)
        .expect("the planted gc pass collects");
    drop(store);
    let reader = FileStore::open(&path).expect("the planted store reopens");
    assert!(
        reader
            .get(&dropped)
            .expect("the dropped root probes")
            .is_none(),
        "the planted control proves the collection reaps a dropped lease's record"
    );
    assert_served(&reader, &planted_roots);

    cleanup(&path);
    cleanup(&fixture.dir);
}

#[test]
fn a_writer_behind_a_gc_rewrite_still_commits() {
    let path = scratch("gc-rewrite");
    let mut base = FileStore::create(&path).expect("the base store creates");
    let base_bytes = b"smelt w62 gc-rewrite base".to_vec();
    let base_key = Key::of(&base_bytes);
    base.insert(base_key, BLOB, &base_bytes)
        .expect("the base record inserts");
    base.commit().expect("the base commits");
    drop(base);

    // Writer 1 opens before the store grows; writer 2 adds a large record
    // and a GC pass rewrites the file to a larger flattened tip than
    // writer 1's watermark, so writer 1's next commit must reconcile with
    // the rewritten file instead of adopting a mixed tail.
    let mut behind = FileStore::open(&path).expect("the behind writer opens");
    let mut other = FileStore::open(&path).expect("the other writer opens");
    let large = vec![0x5A_u8; 64 * 1024];
    let large_key = Key::of(&large);
    other
        .insert(large_key, BLOB, &large)
        .expect("the large record inserts");
    other.commit().expect("the large record commits");
    drop(other);

    let expand = |_key: Key, _record: Option<(u16, Vec<u8>)>| Vec::<Key>::new();
    let mut gc = FileStore::open(&path).expect("the gc store opens");
    gc.collect_persist(&[base_key, large_key], &expand)
        .expect("the gc rewrite lands");
    drop(gc);

    let mine = b"smelt w62 behind writer's record".to_vec();
    let mine_key = Key::of(&mine);
    behind
        .insert(mine_key, BLOB, &mine)
        .expect("the behind writer inserts");
    behind
        .commit()
        .expect("the behind writer commits after the gc rewrite");

    let reader = FileStore::open(&path).expect("the store reopens");
    assert_eq!(
        reader
            .get(&base_key)
            .expect("the base probes")
            .map(|(_, bytes)| bytes),
        Some(base_bytes)
    );
    assert_eq!(
        reader
            .get(&large_key)
            .expect("the large key probes")
            .map(|(_, bytes)| bytes),
        Some(large)
    );
    assert_eq!(
        reader
            .get(&mine_key)
            .expect("the behind writer's key probes")
            .map(|(_, bytes)| bytes),
        Some(mine),
        "a writer that fell behind a concurrent gc rewrite still commits"
    );

    cleanup(&path);
}

#[test]
fn a_crash_torn_tail_never_poisons_later_commits() {
    let path = scratch("torn-tail");
    let mut store = FileStore::create(&path).expect("the store creates");
    let base_bytes = b"smelt w62 torn-tail base".to_vec();
    let base_key = Key::of(&base_bytes);
    store
        .insert(base_key, BLOB, &base_bytes)
        .expect("the base record inserts");
    store.commit().expect("the base commits");
    drop(store);

    // A crashed writer's partial delta append: bytes past the last committed
    // segment, with no head slot claiming them.
    let mut file = std::fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .expect("the store file opens");
    file.write_all(&[0xAB_u8; 300])
        .expect("the torn tail writes");
    file.sync_all().expect("the torn tail syncs");
    drop(file);

    let mut store = FileStore::open(&path).expect("the store opens past the torn tail");
    let later = b"smelt w62 torn-tail later record".to_vec();
    let later_key = Key::of(&later);
    store
        .insert(later_key, BLOB, &later)
        .expect("the later record inserts");
    store
        .commit()
        .expect("the commit after the torn tail lands");
    drop(store);

    let reader = FileStore::open(&path).expect("the recovered store opens");
    assert_eq!(
        reader
            .get(&base_key)
            .expect("the base probes")
            .map(|(_, bytes)| bytes),
        Some(base_bytes),
        "the committed base survives the torn tail"
    );
    assert_eq!(
        reader
            .get(&later_key)
            .expect("the later key probes")
            .map(|(_, bytes)| bytes),
        Some(later),
        "the commit after a crash-torn tail is reachable and served"
    );

    cleanup(&path);
}

fn hostname() -> String {
    std::process::Command::new("hostname")
        .output()
        .ok()
        .filter(|output| output.status.success())
        .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_owned())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| "unknown".to_owned())
}

fn git_commit() -> String {
    std::process::Command::new("git")
        .args([
            "-C",
            env!("CARGO_MANIFEST_DIR"),
            "rev-parse",
            "--short",
            "HEAD",
        ])
        .output()
        .ok()
        .filter(|output| output.status.success())
        .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_owned())
        .filter(|commit| !commit.is_empty())
        .unwrap_or_else(|| "unknown".to_owned())
}

/// The measured fleet wall time: eight simulated worktrees, each with its
/// own handle, open the shared store, commit a record, and read it back.
/// The measured milliseconds are printed on one INV-12-style line (commit,
/// host, command); no number is invented.
#[test]
fn fleet_bench_eight_worktrees_open_commit_read() {
    let path = scratch("bench");
    let mut base = FileStore::create(&path).expect("the base store creates");
    let base_bytes = b"smelt w62 bench base".to_vec();
    base.insert(Key::of(&base_bytes), BLOB, &base_bytes)
        .expect("the base record inserts");
    base.commit().expect("the base commits");
    drop(base);

    let worktrees = 8_usize;
    let barrier = Arc::new(Barrier::new(worktrees));
    let started = Instant::now();
    let handles: Vec<_> = (0..worktrees)
        .map(|worktree| {
            let path = path.clone();
            let barrier = Arc::clone(&barrier);
            std::thread::spawn(move || {
                barrier.wait();
                let mut store = FileStore::open(&path).expect("the worktree handle opens");
                let body = format!("smelt w62 bench worktree {worktree}").into_bytes();
                let key = Key::of(&body);
                store
                    .insert(key, BLOB, &body)
                    .expect("the worktree record inserts");
                store.commit().expect("the worktree commit lands");
                let served = store
                    .get(&key)
                    .expect("the worktree reads its record")
                    .expect("the worktree record is committed");
                assert_eq!(served.1, body);
            })
        })
        .collect();
    for handle in handles {
        handle.join().expect("the worktree thread finishes");
    }
    let wall_ms = started.elapsed().as_millis();

    let reader = FileStore::open(&path).expect("the bench store reopens");
    for worktree in 0..worktrees {
        let body = format!("smelt w62 bench worktree {worktree}").into_bytes();
        let key = Key::of(&body);
        let (_, served) = reader
            .get(&key)
            .expect("the bench reader probes")
            .expect("a worktree record is committed");
        assert_eq!(served, body);
    }

    println!(
        "INV-12 commit={} host={} command=\"whizzler test -p smelt-cas --test m9_w62_fleet_store fleet_bench_eight_worktrees_open_commit_read\" wall_ms={wall_ms}",
        git_commit(),
        hostname()
    );

    cleanup(&path);
}
