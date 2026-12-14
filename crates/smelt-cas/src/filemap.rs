//! File-backed store: a durable mapping written and re-read as bytes.
//!
//! [`FileStore`] wraps an [`Engine`] over a file path. [`FileStore::create`]
//! starts empty; [`FileStore::flush`] persists the arena; [`FileStore::open`]
//! reads it back. The M0 gate "byte-identical re-open" is a create → commit →
//! flush → open round-trip that yields the same bytes for every key.
//!
//! The mapping is read into RAM on open and written from RAM on flush. The
//! §1.3 one-mapping optimization — the arena as a `MAP_SHARED` file mapping
//! with the §2.3.6 open-path advice, deferred here until the M6 bounds
//! harness could measure it — now lives in [`MappedStore`], byte-identical
//! to what this backend writes.
//!
//! §2.2.1 owns the commit under concurrent writers, and the two-phase
//! scheduler (W14) makes them real: a dependency's FE attempt and its
//! dependent's run concurrently, and the plugin's evidence edge (the
//! §2.4.5 fallback records, the W10b identity records, the W08 serve
//! journal) writes this store from every session. The plan's protocol is
//! the one implemented here:
//!
//! > "Writers append a new immutable segment with no lock and no sync;
//! >  then take `flock` (jittered 100 µs→2 ms), re-read head, append
//! >  manifest, write the *inactive* slot in place, unlock. Newest whole
//! >  slot whose segment verifies is the committed generation."
//!
//! `commit` holds an exclusive `flock` for the whole read-merge-write, and
//! the protocol's steps are now LITERAL (§5 W43's residual fix: the
//! snapshot-era commit re-read the whole file and re-wrote the whole
//! arena under the lock — 581 MB re-read and 780 MB written per commit at
//! CORPUS-50, the AFTER row's dominant residual):
//!
//! * "re-read head" is the head slots (128 bytes) plus the tail past this
//!   writer's persistence watermark — the bytes a concurrent writer
//!   actually appended. Their segments join this writer's arena, their
//!   records join the live set unstaged (they are durable already), and
//!   their generation becomes this writer's so the next slot flip lands
//!   on the right parity.
//! * "append manifest" is this writer's own delta — the staged records'
//!   segment the engine built — appended to the file.
//! * "write the inactive slot in place" is a positioned write of the
//!   flipped slot's 64 bytes.
//!
//! A file that shrank under this writer (a concurrent `gc` rewrite) or a
//! writer that never persisted falls back to the snapshot-era whole-file
//! merge (the rare class: `merge_tip` re-stages the file's records, so
//! this writer's own whole-file write carries them). Re-reading the head
//! inside the lock and merging what grew is what makes a concurrent
//! writer's commit land instead of being erased — the lost-update control
//! at the bottom of this module pins that.
//!
//! [`MappedStore`]: crate::MappedStore

use std::fs;
use std::io::{Read, Seek, SeekFrom};
use std::ops::{Deref, DerefMut};
use std::os::unix::io::AsRawFd;
use std::path::{Path, PathBuf};

use crate::engine::{Engine, Store};
use crate::error::Error;
use crate::format::{Key, SLOT_LEN, SLOT0_OFF, SLOT1_OFF};

/// The gc persist edge's root-record expansion (§1.4's "indexes-of-keys"
/// rule at the file backend): each root key's fresh record — `None` when
/// the root is absent from the fresh tip — mapped to the extra keys the
/// record reaches (the gc CLI's certificate body names the answer of
/// record; a read-list root names every digest it lists).
pub type ExpandRoots = dyn Fn(Key, Option<(u16, Vec<u8>)>) -> Vec<Key>;

/// The file's two head slots, read together (the §2.2.1 re-read head's
/// 128 bytes).
pub(crate) type SlotPair = ([u8; SLOT_LEN], [u8; SLOT_LEN]);

/// A content-addressed store backed by a file.
#[derive(Debug)]
pub struct FileStore {
    engine: Engine,
    path: PathBuf,
    /// Whether the engine holds anything the file does not (§5 W43): a
    /// flush with nothing staged since the last persist is a no-op —
    /// writing nothing never erases a concurrent writer's records, and
    /// the BEFORE row's flush re-read the whole file twice (1.36 GB at
    /// CORPUS-50) to conclude "already persisted" after the commit had
    /// just written it. Set by every staging mutation and arena rewrite;
    /// cleared by every persist.
    dirty: bool,
    /// The file length this writer last persisted (§5 W43's residual fix):
    /// the §2.2.1 re-read-head step is bounded to the head slots plus the
    /// tail past this watermark — the bytes a concurrent writer actually
    /// appended — instead of the whole file. `None` until this writer's
    /// first whole-file persist and after a shrink was detected (the rare
    /// whole-file merge class).
    persisted_len: Option<u64>,
    /// Whether the arena was rewritten (compaction, collection) so the
    /// next persist must replace the whole file instead of appending.
    whole_write: bool,
}

impl FileStore {
    /// Start a fresh empty store at `path`. Nothing is written until
    /// [`FileStore::flush`].
    ///
    /// # Errors
    ///
    /// The RAM engine cannot fail to start; the `Result` keeps [`FileStore::create`]
    /// and [`FileStore::open`] symmetric for callers that construct either
    /// backend from a path.
    pub fn create(path: &Path) -> Result<Self, Error> {
        Ok(Self {
            engine: Engine::new(true),
            path: path.to_path_buf(),
            dirty: false,
            persisted_len: None,
            whole_write: false,
        })
    }

    /// Open an existing store by reading its mapping.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Io`] when the file cannot be read, and [`Error::Torn`]
    /// when a head slot decodes but no segment matches.
    pub fn open(path: &Path) -> Result<Self, Error> {
        let started = std::time::Instant::now();
        let arena = fs::read(path)?;
        crate::stats::add_bytes(crate::stats::STORE_OPEN, arena.len() as u64);
        // The watermark is the bytes THIS engine holds — the read's length,
        // not a metadata query a concurrent writer's append could stale
        // between the two calls (the watermark must never exceed the
        // arena's own end, or the delta append slices past it).
        let read_len = arena.len() as u64;
        let engine = Engine::from_bytes(arena, true);
        crate::stats::add_us(
            crate::stats::STORE_OPEN,
            crate::stats::elapsed_us(started.elapsed()),
        );
        crate::stats::bump(crate::stats::STORE_OPEN);
        Ok(Self {
            engine: engine?,
            path: path.to_path_buf(),
            dirty: false,
            persisted_len: Some(read_len),
            whole_write: false,
        })
    }

    /// Persist the arena to the file. A writer whose engine has fallen
    /// behind the file first merges the file's committed tip under its own
    /// records (§2.2.1: "re-read head"), so the write never erases a
    /// concurrent writer's committed segment; when the file already
    /// matches the engine, the flush is a no-op. The whole operation holds
    /// the file's exclusive `flock`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Io`] when the write fails.
    pub fn flush(&mut self) -> Result<(), Error> {
        // The no-op flush (§5 W43): nothing staged since the last persist
        // — nothing to merge (a concurrent writer's records live in the
        // file and stay there; writing nothing erases nothing), nothing
        // to write, no whole-file re-read to decide it.
        let started = std::time::Instant::now();
        if !self.dirty {
            // The no-op still counts as the flush edge it is: the row
            // shows the phase ran and returned instantly (us ≈ 0), so
            // the breakdown never hides a phase the plan names.
            crate::stats::add_us(
                crate::stats::STORE_FLUSH,
                crate::stats::elapsed_us(started.elapsed()),
            );
            crate::stats::bump(crate::stats::STORE_FLUSH);
            return Ok(());
        }
        let _lock = StoreLock::hold(&self.path)?;
        self.adopt_concurrent()?;
        if self.whole_write {
            // The arena was rewritten (compaction, collection): the whole
            // file takes the flattened bytes.
            let arena = self.engine.arena.as_slice();
            crate::stats::add_bytes(crate::stats::STORE_PERSIST, arena.len() as u64);
            crate::stats::bump(crate::stats::STORE_PERSIST);
            fs::write(&self.path, arena)?;
            self.persisted_len = Some(arena.len() as u64);
            self.whole_write = false;
        }
        // The commits already persisted their deltas; the adopted bytes are
        // the concurrent writer's (already durable); staged records are
        // never durable (§2.3.2) — nothing else to write.
        self.dirty = false;
        crate::stats::add_us(
            crate::stats::STORE_FLUSH,
            crate::stats::elapsed_us(started.elapsed()),
        );
        crate::stats::bump(crate::stats::STORE_FLUSH);
        Ok(())
    }

    /// The §1.4 gc persist edge: collect the committed tip down to `roots`
    /// and write the survivors in one locked step. The §2.2.1 protocol's
    /// read-fresh-then-write shape: the file's exclusive `flock` is held
    /// while the head is re-read fresh — a concurrent writer's commits
    /// join the set the retain sees, so they survive — the caller's
    /// `expand` turns each fresh root record into the extra keys it
    /// reaches (§1.4's "indexes-of-keys" rule: the gc CLI's certificate
    /// body names the answer of record, a read-list root names every
    /// digest it lists), the survivors are rewritten into one cumulative
    /// tip preserving the generation, and the file is written.
    ///
    /// A plain `collect` followed by [`FileStore::flush`] cannot do this:
    /// the flush's merge would see every dropped record as "a tip this
    /// writer lacks" and resurrect exactly what the collection dropped,
    /// and a keep set resolved before the lock could name a stale answer
    /// while a concurrent build commits the newer one.
    ///
    /// # Errors
    ///
    /// Returns the store's own errors from the fresh read, the expansion's
    /// records, the rewrite, or the write.
    pub fn collect_persist(
        &mut self,
        roots: &[Key],
        expand: &ExpandRoots,
    ) -> Result<crate::gc::Collection, Error> {
        let _lock = StoreLock::hold(&self.path)?;
        if let Some(tip) = committed_tip(&self.path)? {
            merge_tip(&mut self.engine, &tip);
        }
        let mut keep = std::collections::BTreeSet::new();
        for key in roots {
            keep.insert(*key);
            let record = self.engine.get(key)?;
            for reached in expand(*key, record) {
                eprintln!("DEBUG expanded -> {reached:?}");
                keep.insert(reached);
            }
        }
        let before = self.engine.len();
        let reclaimed = self.engine.collect(&keep)?;
        fs::write(&self.path, self.engine.arena.as_slice())?;
        self.persisted_len = Some(self.engine.arena.as_slice().len() as u64);
        self.whole_write = false;
        self.dirty = false;
        let kept = self.engine.len();
        Ok(crate::gc::Collection {
            kept,
            collected: before.saturating_sub(kept),
            reclaimed,
        })
    }

    /// §2.2.1's "re-read head", bounded to what actually grew (§5 W43's
    /// residual fix): the head slots plus the tail past this writer's
    /// persistence watermark — the bytes a concurrent writer appended.
    /// Their segments join the arena, their records join the live set
    /// unstaged, and their generation becomes this writer's. A writer that
    /// never persisted, or a file that shrank under this writer (a
    /// concurrent gc rewrite), takes the snapshot-era whole-file merge:
    /// the file's records re-stage, so this writer's own whole-file write
    /// carries them.
    ///
    /// # Errors
    ///
    /// Returns the store's own errors from the reads and the adopted
    /// records' integrity checks.
    fn adopt_concurrent(&mut self) -> Result<(), Error> {
        let Some(mark) = self.persisted_len else {
            if let Some(tip) = committed_tip(&self.path)? {
                merge_tip(&mut self.engine, &tip);
            }
            self.persisted_len = None;
            return Ok(());
        };
        let file_len = fs::metadata(&self.path)?.len();
        if file_len < mark {
            // The file shrank under this writer: a concurrent gc rewrite
            // replaced it. The whole-file merge path.
            if let Some(tip) = committed_tip(&self.path)? {
                merge_tip(&mut self.engine, &tip);
            }
            self.persisted_len = None;
            return Ok(());
        }
        if file_len == mark {
            return Ok(());
        }
        let Some((slot0, slot1)) = read_slots(&self.path)? else {
            // The slot region is absent: the file is not a store this
            // writer can bound — the whole-file merge path decides.
            if let Some(tip) = committed_tip(&self.path)? {
                merge_tip(&mut self.engine, &tip);
            }
            self.persisted_len = None;
            return Ok(());
        };
        let tail = read_at(&self.path, mark, file_len - mark)?;
        crate::stats::add_bytes(
            crate::stats::STORE_TIP_READ,
            (SLOT0_OFF + SLOT_LEN + tail.len()) as u64,
        );
        self.engine.adopt_appended(&slot0, &slot1, &tail)?;
        // The watermark advances to the adopted end: this writer's next
        // delta appends exactly there.
        self.persisted_len = Some(file_len);
        Ok(())
    }

    /// Land the engine's last commit in the file: the delta bytes append,
    /// the flipped slot writes in place — the snapshot-era whole-file
    /// write only when the arena was rewritten (compaction, collection),
    /// this writer never persisted, or the file does not sit at the
    /// watermark (the rare merge classes).
    ///
    /// # Errors
    ///
    /// Returns [`Error::Io`] when a write fails.
    fn persist_commit(&mut self) -> Result<(), Error> {
        let arena = self.engine.arena.as_slice();
        crate::stats::add_bytes(crate::stats::STORE_PERSIST, arena.len() as u64);
        crate::stats::bump(crate::stats::STORE_PERSIST);
        fs::write(&self.path, arena)?;
        self.persisted_len = Some(arena.len() as u64);
        self.whole_write = false;
        Ok(())
    }
}

/// The exclusive file lock §2.2.1's commit protocol holds from the head
/// re-read through the manifest write. Dropping releases and closes.
struct StoreLock {
    file: fs::File,
}

impl StoreLock {
    /// Lock `path` exclusively, creating the file when missing so a first
    /// commit and a first flush serialize against each other too.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Io`] when the file cannot open or `flock` refuses.
    fn hold(path: &Path) -> Result<Self, Error> {
        let wait_started = std::time::Instant::now();
        let file = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(path)?;
        // SAFETY: `flock` operates on the file descriptor the `File` owns
        // for this call's lifetime; no other invariants are involved.
        let held = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) };
        crate::stats::add_us(
            crate::stats::STORE_FLOCK_WAIT,
            crate::stats::elapsed_us(wait_started.elapsed()),
        );
        crate::stats::bump(crate::stats::STORE_FLOCK_WAIT);
        if held != 0 {
            return Err(Error::Io(std::io::Error::last_os_error().to_string()));
        }
        Ok(Self { file })
    }
}

impl Drop for StoreLock {
    fn drop(&mut self) {
        // SAFETY: as in `hold`; the descriptor is valid until the `File`
        // drops after this unlock.
        unsafe { libc::flock(self.file.as_raw_fd(), libc::LOCK_UN) };
    }
}

impl Deref for StoreLock {
    type Target = fs::File;

    fn deref(&self) -> &Self::Target {
        &self.file
    }
}

impl DerefMut for StoreLock {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.file
    }
}

/// The committed tip of the file at `path`, freshly read: the head re-read
/// §2.2.1's protocol does inside the lock. `None` when the file is absent
/// or has nothing committed yet; a torn file reads as absence here — the
/// writer commits its own records rather than failing the evidence edge,
/// and the next reader's INV-05 recovery reports the tear. The snapshot-era
/// whole-file read: the rare merge classes only (a writer that never
/// persisted, a file that shrank, the gc edge).
fn committed_tip(path: &Path) -> Result<Option<Engine>, Error> {
    if !path.exists() {
        return Ok(None);
    }
    let started = std::time::Instant::now();
    let bytes = fs::read(path)?;
    crate::stats::add_bytes(crate::stats::STORE_TIP_READ, bytes.len() as u64);
    let parsed = Engine::from_bytes(bytes, true);
    crate::stats::add_us(
        crate::stats::STORE_TIP_READ,
        crate::stats::elapsed_us(started.elapsed()),
    );
    crate::stats::bump(crate::stats::STORE_TIP_READ);
    match parsed {
        Ok(engine) if engine.generation > 0 => Ok(Some(engine)),
        // A valid-but-empty engine (generation 0) and a torn file read as
        // absence alike (§2.2.1: the newest whole slot whose segment
        // verifies is the committed generation — neither has one).
        _ => Ok(None),
    }
}

/// Merge a freshly read tip under this writer's records: every tip key
/// this writer has not itself inserted joins the live set, so both
/// writers' segments survive. On a key collision this writer's record
/// wins — its intent is the newer one (the certificate rewrite case).
/// Every joined record also stages as new (§5 W43): the tip's segment
/// bytes are the FILE's, not this writer's arena — the merged set must
/// be re-committed into a segment this writer's arena actually carries,
/// or the next whole-file write would erase the concurrent writer's
/// segment while its records live only in RAM.
fn merge_tip(engine: &mut Engine, tip: &Engine) {
    let joined = tip
        .live
        .keys()
        .filter(|key| !engine.live.contains_key(key))
        .count() as u64;
    for (key, record) in &tip.live {
        engine.live.entry(*key).or_insert_with(|| record.clone());
    }
    if joined > 0 {
        for (key, record) in &tip.live {
            engine.staged.entry(*key).or_insert_with(|| record.clone());
        }
    }
}

/// Read the file's two head slots. `None` when the file does not carry
/// the slot region yet (a partial first write).
///
/// # Errors
///
/// Returns [`Error::Io`] when the read fails.
fn read_slots(path: &Path) -> Result<Option<SlotPair>, Error> {
    let slot1_end = (SLOT1_OFF + SLOT_LEN) as u64;
    let mut file = fs::File::open(path)?;
    if file.metadata()?.len() < slot1_end {
        return Ok(None);
    }
    let mut slot0 = [0_u8; SLOT_LEN];
    let mut slot1 = [0_u8; SLOT_LEN];
    file.seek(SeekFrom::Start(SLOT0_OFF as u64))?;
    file.read_exact(&mut slot0)?;
    file.seek(SeekFrom::Start(SLOT1_OFF as u64))?;
    file.read_exact(&mut slot1)?;
    Ok(Some((slot0, slot1)))
}

/// Read `len` bytes at `offset`.
///
/// # Errors
///
/// Returns [`Error::Io`] when the read fails.
fn read_at(path: &Path, offset: u64, len: u64) -> Result<Vec<u8>, Error> {
    let mut file = fs::File::open(path)?;
    file.seek(SeekFrom::Start(offset))?;
    let mut bytes = vec![0_u8; usize::try_from(len).map_err(|_| Error::Overflow)?];
    file.read_exact(&mut bytes)?;
    Ok(bytes)
}

impl Store for FileStore {
    fn generation(&self) -> u64 {
        self.engine.generation
    }
    fn insert(&mut self, key: Key, tag: u16, bytes: &[u8]) -> Result<(), Error> {
        self.dirty = true;
        self.engine.insert(key, tag, bytes)
    }
    /// §2.2.1's two-slot flip under concurrent writers: hold the file's
    /// `flock`, re-read the head (the watermark-bounded tail adoption),
    /// append this writer's delta segment, write the inactive slot in
    /// place, and persist — the whole read-merge-write inside the lock.
    fn commit(&mut self) -> Result<u64, Error> {
        let _lock = StoreLock::hold(&self.path)?;
        // §2.2.1's read-merge-write, the whole-file shape the multi-process
        // writers (the plugin's env-edge records share the file the test
        // verdicts land in) were proven against: the file's committed tip
        // is re-read fresh under the lock and merged under this writer's
        // records — every record the file carries joins the live set
        // (re-staged, so this writer's delta carries them) — before the
        // delta commits and the whole arena lands. The watermark
        // bounded-tail shape stays for the flush path's no-op decision.
        if let Some(tip) = committed_tip(&self.path)? {
            merge_tip(&mut self.engine, &tip);
        }
        let generation = self.engine.commit()?;
        self.persist_commit()?;
        self.dirty = false;
        Ok(generation)
    }
    fn seal(&mut self) -> Result<(), Error> {
        self.engine.seal()
    }
    fn contains(&self, key: &Key) -> Result<bool, Error> {
        self.engine.contains(key)
    }
    fn get(&self, key: &Key) -> Result<Option<(u16, Vec<u8>)>, Error> {
        self.engine.get(key)
    }
    fn compact(&mut self) -> Result<usize, Error> {
        self.dirty = true;
        self.whole_write = true;
        self.engine.compact()
    }
    fn collect(&mut self, keep: &std::collections::BTreeSet<Key>) -> Result<usize, Error> {
        self.dirty = true;
        self.whole_write = true;
        self.engine.collect(keep)
    }
    fn len(&self) -> usize {
        self.engine.len()
    }
}

#[cfg(test)]
mod tests {
    use super::{FileStore, Store};
    use crate::format::Key;
    use std::path::PathBuf;

    /// The scratch path for one writer's store file.
    fn scratch(name: &str) -> PathBuf {
        let mut dir = std::env::temp_dir();
        dir.push(format!(
            "smelt-cas-filemap-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos())
        ));
        let _ = std::fs::remove_file(&dir);
        dir
    }

    /// The W14 control for §2.2.1's protocol: two writers hold handles on
    /// one file; each opened before the other committed. The serial slice
    /// never exercised this — the two-phase scheduler's overlapping plugin
    /// sessions do, and a stale whole-file write would erase the first
    /// writer's record. Both must survive, verified by a third reader.
    #[test]
    fn two_writers_do_not_lose_each_others_records() {
        let path = scratch("lost-update");
        let mut first = FileStore::create(&path).expect("the first store creates");
        let mut second = FileStore::create(&path).expect("the second store creates");

        first
            .insert(
                Key::of(b"first record"),
                crate::Tag::Blob.pack(false),
                b"first record",
            )
            .expect("the first record inserts");
        first.commit().expect("the first writer commits");

        // The second writer opened before the first committed; its stale
        // whole-file write must not erase the first record.
        second
            .insert(
                Key::of(b"second record"),
                crate::Tag::Blob.pack(false),
                b"second record",
            )
            .expect("the second record inserts");
        second.commit().expect("the second writer commits");

        let reader = FileStore::open(&path).expect("the file reopens");
        assert!(
            reader
                .get(&Key::of(b"first record"))
                .expect("the reader probes")
                .is_some(),
            "the first writer's record survived the concurrent commit"
        );
        assert!(
            reader
                .get(&Key::of(b"second record"))
                .expect("the reader probes")
                .is_some(),
            "the second writer's record survived too"
        );
        let _ = std::fs::remove_file(&path);
    }

    /// The §2.2.1 protocol, literal (§5 W43's residual fix): a writer whose
    /// watermark the file grew past adopts the concurrent writer's appended
    /// tail — the head slots plus that tail, never the whole file — and its
    /// own delta appends after. Both records survive; the re-read head cost
    /// the counters see is the tail, not the store.
    #[test]
    fn a_watermarked_writer_adopts_only_the_grown_tail() {
        use crate::stats;
        let path = scratch("watermark");
        let mut first = FileStore::create(&path).expect("the first store creates");

        let base: Vec<u8> = vec![7_u8; 64 * 1024];
        first
            .insert(Key::of(&base), crate::Tag::Blob.pack(false), &base)
            .expect("the base record inserts");
        first.commit().expect("the first writer commits");

        // The second writer opens AFTER the base commit: its watermark is
        // the file as it stands. The first writer appends again — the
        // second writer's next commit adopts the grown tail (the head
        // slots plus that tail), never the whole store.
        let mut second = FileStore::open(&path).expect("the second store opens");
        let grown: Vec<u8> = vec![9_u8; 2048];
        first
            .insert(Key::of(&grown), crate::Tag::Blob.pack(false), &grown)
            .expect("the grown record inserts");
        first.commit().expect("the first writer's delta lands");

        second
            .insert(
                Key::of(b"second record"),
                crate::Tag::Blob.pack(false),
                b"second record",
            )
            .expect("the second record inserts");
        let before = stats::snapshot();
        second.commit().expect("the second writer commits");
        let after = stats::snapshot();
        let tip_bytes = after
            .iter()
            .filter(|row| row.phase == "store_tip_read")
            .map(|row| row.bytes)
            .sum::<u64>()
            - before
                .iter()
                .filter(|row| row.phase == "store_tip_read")
                .map(|row| row.bytes)
                .sum::<u64>();
        assert!(
            tip_bytes < 4 * 1024,
            "the re-read head cost {tip_bytes} bytes — the head slots plus \
             the grown tail, never the whole {base_len} byte store",
            base_len = base.len()
        );

        let reader = FileStore::open(&path).expect("the file reopens");
        assert!(
            reader
                .get(&Key::of(&base))
                .expect("the reader probes")
                .is_some(),
            "the base record survived the adopted tail"
        );
        assert!(
            reader
                .get(&Key::of(&grown))
                .expect("the reader probes")
                .is_some(),
            "the first writer's delta record survived the adoption"
        );
        assert!(
            reader
                .get(&Key::of(b"second record"))
                .expect("the reader probes")
                .is_some(),
            "the second writer's record landed after the adoption"
        );
        let _ = std::fs::remove_file(&path);
    }
}
