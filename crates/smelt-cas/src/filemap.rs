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
use std::io::{Read, Seek, SeekFrom, Write};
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
        Self::open_as(path, crate::stats::STORE_OPEN)
    }

    /// Open an existing store whose open edge is accounted under a
    /// non-default phase: the W46 covered gate's evidence store opens fresh
    /// per probe, and that edge is the gate's own cost (`EVIDENCE_OPEN`) —
    /// never the structural `STORE_OPEN` the resident-path regression
    /// detector guards.
    ///
    /// # Errors
    ///
    /// Same contract as [`Self::open`].
    pub fn open_evidence(path: &Path) -> Result<Self, Error> {
        Self::open_as(path, crate::stats::EVIDENCE_OPEN)
    }

    /// The shared open body, the phase the edge is accounted under a
    /// parameter (the read's volume and duration join that phase's row).
    fn open_as(path: &Path, phase: usize) -> Result<Self, Error> {
        let started = std::time::Instant::now();
        // A reader takes the file's shared `flock` for its read: a writer's
        // whole-file rewrite (gc, compaction) truncates and rewrites the
        // same inode under the exclusive lock, so a lock-free read could
        // observe a half-written head — a torn store or a silently empty
        // one. The shared lock makes the reader wait for the write.
        let mut lock = StoreLock::shared(path)?;
        let mut arena = Vec::new();
        lock.read_to_end(&mut arena)?;
        drop(lock);
        crate::stats::add_bytes(phase, arena.len() as u64);
        // The watermark is the bytes THIS engine holds — the read's length,
        // not a metadata query a concurrent writer's append could stale
        // between the two calls (the watermark must never exceed the
        // arena's own end, or the delta append slices past it).
        let read_len = arena.len() as u64;
        let engine = Engine::from_bytes(arena, true);
        crate::stats::add_us(phase, crate::stats::elapsed_us(started.elapsed()));
        crate::stats::bump(phase);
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
        if let Some(mut tip) = committed_tip(&self.path)? {
            tip.ensure_live()?;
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
            self.rebuild_from_file()?;
            return Ok(());
        };
        let file_len = fs::metadata(&self.path)?.len();
        if file_len < mark {
            // The file shrank under this writer: a concurrent gc rewrite
            // replaced it. Rebuild from the file's actual bytes — the
            // writer's own view is not the file's prefix, and committing
            // over it would erase what the file carries.
            self.rebuild_from_file()?;
            return Ok(());
        }
        let Some((slot0, slot1)) = read_slots(&self.path)? else {
            // The slot region is absent: the file is not a store this
            // writer can bound — the whole-file merge path decides.
            if let Some(mut tip) = committed_tip(&self.path)? {
                tip.ensure_live()?;
                merge_tip(&mut self.engine, &tip);
            }
            self.persisted_len = None;
            return Ok(());
        };
        let arena = self.engine.arena.as_slice();
        let Some(own0_slice) = arena.get(SLOT0_OFF..SLOT0_OFF + SLOT_LEN) else {
            // The engine's own arena never reached the slot region (a
            // fresh writer's view): the file's head is the only head the
            // whole-file merge path can trust.
            self.rebuild_from_file()?;
            return Ok(());
        };
        let Some(own1_slice) = arena.get(SLOT1_OFF..SLOT1_OFF + SLOT_LEN) else {
            self.rebuild_from_file()?;
            return Ok(());
        };
        let own0: [u8; SLOT_LEN] = own0_slice.try_into().expect("the slot is SLOT_LEN bytes");
        let own1: [u8; SLOT_LEN] = own1_slice.try_into().expect("the slot is SLOT_LEN bytes");
        if file_len == mark {
            if own0 == slot0 && own1 == slot1 {
                return Ok(());
            }
            if self.whole_write || self.engine.arena_rewritten.get() {
                // The engine carries an unpersisted local rewrite
                // (compaction, collection): its arena is deliberately not
                // the file's prefix yet, so the head mismatch is this
                // writer's own pending state — the caller's whole-file
                // write lands it.
                return Ok(());
            }
            // The file did not grow but its head changed: a concurrent gc
            // rewrite replaced the file at the same length. The writer's
            // view is not the file's prefix — rebuild from the file.
            self.rebuild_from_file()?;
            return Ok(());
        }
        let tail = read_at(&self.path, mark, file_len - mark)?;
        crate::stats::add_bytes(
            crate::stats::STORE_TIP_READ,
            (SLOT0_OFF + SLOT_LEN + tail.len()) as u64,
        );
        match self.engine.adopt_appended(&slot0, &slot1, &tail) {
            Ok(()) => {
                // The watermark advances to the adopted end: this writer's
                // next delta appends exactly there.
                self.persisted_len = Some(file_len);
            }
            Err(Error::Torn) => {
                // The grown file's head claims segments that do not verify
                // against this writer's prefix: a concurrent gc rewrite
                // replaced the file (and left it no smaller than the
                // watermark). Rebuild from the file's actual bytes.
                self.rebuild_from_file()?;
            }
            Err(error) => return Err(error),
        }
        Ok(())
    }

    /// The rare merge classes' recovery (the M1 persist fix): the
    /// writer's engine is rebuilt from the FILE'S ACTUAL BYTES — a writer
    /// that never persisted, or one the file shrank under, committed over
    /// its own stale arena and its whole-file persist erased everything
    /// it did not hold. The rebuilt engine carries the file's committed
    /// records (each verified as it enters) and adopts the file's slot
    /// claims and generation, so the writer's next delta appends exactly
    /// at the file's end; the writer's own staged intent rides the staged
    /// set across the rebuild. A genuinely torn file (no verifying
    /// generation) rebuilds empty: the writer's own records re-commit
    /// into a fresh store, the documented torn-file recovery — the tear
    /// report belongs to the next reader's INV-05 edge.
    ///
    /// # Errors
    ///
    /// Returns the store's own errors from the read or the rebuild.
    fn rebuild_from_file(&mut self) -> Result<(), Error> {
        let bytes = fs::read(&self.path)?;
        let staged = std::mem::take(&mut self.engine.staged);
        self.whole_write = false;
        // A file shorter than the head (missing, a lock-created zero, a
        // partial head) carries no committed generation: rebuild empty and
        // write the fresh head, so this writer's delta appends to a
        // walkable store instead of overwriting a headless stream.
        if bytes.len() < crate::format::ARENA_OFF {
            self.engine = Engine::new(true);
            fs::write(&self.path, self.engine.arena.as_slice())?;
            self.persisted_len = Some(self.engine.arena.as_slice().len() as u64);
        } else {
            match Engine::from_bytes(bytes.clone(), true) {
                Ok(engine) => {
                    self.engine = engine;
                    self.persisted_len = Some(bytes.len() as u64);
                }
                Err(Error::Torn | Error::Truncated) => {
                    // The file's head is torn: rebuild empty and reset the
                    // file to the fresh head — the documented torn-file
                    // recovery; the tear report belongs to the next
                    // reader's INV-05 edge.
                    self.engine = Engine::new(true);
                    fs::write(&self.path, self.engine.arena.as_slice())?;
                    self.persisted_len = Some(self.engine.arena.as_slice().len() as u64);
                }
                Err(error) => return Err(error),
            }
        }
        for (key, record) in staged {
            self.engine.staged.insert(key, record);
        }
        Ok(())
    }

    /// Land the engine's last commit in the file (§2.2.1's literal steps,
    /// the M1 persist fix): the delta bytes APPEND to the file's current
    /// end and the flipped slot writes in place — never a truncating
    /// whole-file write. A writer whose view went stale (the rare merge
    /// classes) can no longer erase the file's tail with its own arena:
    /// the file keeps every byte it carried, and the delta joins it. A
    /// partial write now costs only the tail's bytes — the head's previous
    /// claim still verifies and the walk rolls back (§2.2.1) — instead of
    /// tearing the head and resetting the store. The whole-file write
    /// stays ONLY when the arena was rewritten (compaction, collection):
    /// the flattened snapshot is the write's semantic, and its live set is
    /// the file's own (the merge classes rebuild from the file first).
    ///
    /// # Errors
    ///
    /// Returns [`Error::Io`] when a write fails.
    fn persist_commit(&mut self) -> Result<(), Error> {
        if self.engine.arena_rewritten.get() {
            self.engine.arena_rewritten.set(false);
            let arena = self.engine.arena.as_slice();
            crate::stats::add_bytes(crate::stats::STORE_PERSIST, arena.len() as u64);
            crate::stats::bump(crate::stats::STORE_PERSIST);
            fs::write(&self.path, arena)?;
            self.persisted_len = Some(arena.len() as u64);
            self.whole_write = false;
            return Ok(());
        }
        let Some((start, end)) = self.engine.last_delta_range() else {
            // No delta landed (the no-change commit): the durable tip is
            // already the answer, and the slots are the engine's own.
            return Ok(());
        };
        let arena = self.engine.arena.as_slice();
        let slot0: [u8; SLOT_LEN] = arena[SLOT0_OFF..SLOT0_OFF + SLOT_LEN]
            .try_into()
            .expect("the slot is SLOT_LEN bytes");
        let slot1: [u8; SLOT_LEN] = arena[SLOT1_OFF..SLOT1_OFF + SLOT_LEN]
            .try_into()
            .expect("the slot is SLOT_LEN bytes");
        let delta = arena[start..end].to_vec();
        crate::stats::add_bytes(crate::stats::STORE_PERSIST, delta.len() as u64);
        crate::stats::bump(crate::stats::STORE_PERSIST);
        let mut file = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&self.path)?;
        let mark = file.metadata()?.len();
        file.seek(SeekFrom::End(0))?;
        file.write_all(&delta)?;
        // The flipped slot writes in place, after the delta's bytes: a
        // reader between the two writes serves the previous generation
        // (the walk's rollback), never a claim over absent bytes.
        file.seek(SeekFrom::Start(SLOT0_OFF as u64))?;
        file.write_all(&slot0)?;
        file.seek(SeekFrom::Start(SLOT1_OFF as u64))?;
        file.write_all(&slot1)?;
        self.persisted_len = Some(mark + delta.len() as u64);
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

    /// Lock `path` in shared mode for a reader's whole-file read, so a
    /// writer's whole-file rewrite (which holds the exclusive lock) is not
    /// observed half-written. Does not create the file.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Io`] when the file cannot open or `flock` refuses.
    fn shared(path: &Path) -> Result<Self, Error> {
        let file = fs::File::open(path)?;
        // SAFETY: `flock` operates on the descriptor the `File` owns for
        // this call's lifetime; no other invariants are involved.
        let held = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_SH) };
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

/// Merge a freshly read tip under this writer's records: every tip record
/// the writer's staged set does not already carry joins the staged set (the
/// M1 newest-first fix — the join-gated `if joined > 0` skipped exactly the
/// restated keys whose stale live copies made the join count zero, and the
/// writer's whole-file write then erased the concurrent writer's newest
/// record). The staged map's own entries win on a key collision — the
/// writer's own staged intent is the newer one (the certificate rewrite
/// case). Every tip record must re-stage because the tip's segment bytes
/// are the FILE's, not this writer's arena — the merged set must be
/// re-committed into a segment this writer's arena actually carries, or
/// the next whole-file write would erase the concurrent writer's segment
/// while its records live only in RAM.
fn merge_tip(engine: &mut Engine, tip: &Engine) {
    for (key, record) in &tip.live {
        engine.live.entry(*key).or_insert_with(|| record.clone());
    }
    for (key, record) in &tip.live {
        engine.staged.entry(*key).or_insert_with(|| record.clone());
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
        // §2.2.1's read-merge-write (the M1 newest-first fix): the head is
        // re-read through the watermark-bounded tail adoption, so a
        // concurrent writer's committed segments join this writer's arena
        // AS BYTES before the delta lands — the persist below writes the
        // whole arena, and a writer whose live set already carries the
        // concurrent writer's keys (the m5 selection flow's restated-key
        // shape, where the record merge's join count is zero) must still
        // carry the concurrent tail, or its whole-file write erases the
        // concurrent writer's newest record. The snapshot-era whole-file
        // merge stays for the rare classes the adoption names (a writer
        // that never persisted, a file that shrank).
        self.adopt_concurrent()?;
        if self.engine.trim_torn_tail()? {
            // A crashed writer's partial append tore the tail: the next
            // delta must land at the walkable end, so the file is replaced
            // whole (appending after the torn bytes would put the new
            // segment out of the walk's reach).
            self.engine.arena_rewritten.set(true);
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

    /// The §5 W43/M1 planted newest-first control: a writer whose view went
    /// stale commits AFTER a concurrent writer restated a key the stale
    /// writer's live set already carries (the m5 selection flow's exact
    /// shape — the second build's libb worker against liba's fresh record).
    /// The restated key makes `merge_tip`'s join count zero, so nothing is
    /// re-staged, and a whole-file persist that ignored the concurrent
    /// tail erased the newer record — the reader then served the OLDER
    /// value for the key. The newest-first rule is the acceptance: after
    /// both commits a fresh reader serves the NEWEST committed bytes, and
    /// serving the older copy is the detected violation.
    #[test]
    fn a_stale_writer_s_commit_never_erases_a_concurrent_restated_record() {
        let path = scratch("newest-first");
        // W0: a base record, so both writers open onto a non-empty file.
        let mut base_writer = FileStore::create(&path).expect("the base store creates");
        base_writer
            .insert(
                Key::of(b"the base record"),
                crate::Tag::Blob.pack(false),
                b"the base record",
            )
            .expect("the base record inserts");
        base_writer.commit().expect("the base commits");

        // A and B open the same file; both live sets carry the restated
        // key's OLDER value once B commits it.
        let mut a = FileStore::open(&path).expect("writer A opens");
        let mut b = FileStore::open(&path).expect("writer B opens");
        let restated = Key::domain("smelt planted restatement", &[b"liba"]);
        let older = vec![7_u8; 4096];
        let newer = vec![9_u8; 64];
        b.insert(restated, crate::Tag::Certificate.pack(false), &older)
            .expect("the older restatement inserts");
        b.commit().expect("writer B commits the older record");

        // Writer A restates the SAME key with the NEWER record. A's live
        // set carries the key too (its open walk), so the merge's join
        // count is zero — the exact shape that made the whole-file write
        // drop the concurrent tail.
        a.insert(restated, crate::Tag::Certificate.pack(false), &newer)
            .expect("the newer restatement inserts");
        a.commit().expect("writer A commits the newer record");

        // Writer B (stale view) commits its own new record LAST. Its
        // whole-file persist must carry A's committed newest, not erase
        // it: the reader's newest-first lookup answers with A's record.
        b.insert(
            Key::of(b"writer B's own record"),
            crate::Tag::Blob.pack(false),
            b"writer B's own record",
        )
        .expect("B's own record inserts");
        b.commit().expect("writer B commits last");

        let reader = FileStore::open(&path).expect("the file reopens");
        let (tag, served) = reader
            .get(&restated)
            .expect("the reader probes")
            .expect("the restated key is present");
        assert_eq!(tag, crate::Tag::Certificate.pack(false));
        assert_eq!(
            served, newer,
            "the newest committed record for the restated key is served — an \
             older copy here is the newest-first violation"
        );
        assert!(
            reader
                .get(&Key::of(b"writer B's own record"))
                .expect("the reader probes")
                .is_some(),
            "the last writer's own record survived too"
        );
        let _ = std::fs::remove_file(&path);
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
