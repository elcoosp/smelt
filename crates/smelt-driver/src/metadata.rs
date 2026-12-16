//! The `MetadataLoader` CAS bridge: the honest §2.3.4 boundary.
//!
//! §2.3.4 of `docs/ARCHITECTURE.md`:
//!
//! > "`CodegenBackend::metadata_loader() -> Box<dyn MetadataLoader+Sync>`;
//! >  `get_rlib_metadata(target, path) -> MetadataRef` returns bytes from
//! >  the CAS mapping (zero disk I/O, at most one memcpy). **The front-end
//! >  still decodes these into `CrateMetadata` — that decode (~0.5–1.5 ms)
//! >  is inherent to stock rustc and is floor #1.**"
//!
//! This module implements the **rustc** trait of that contract,
//! `rustc_metadata::MetadataLoader`, over CAS-materialized bytes: a record
//! the coordinator committed under [`Tag::Metadata`](smelt_cas::Tag::Metadata)
//! is served here at one memcpy's distance, with every serve recorded
//! under the plan's `deps` group for `smelt why`.
//!
//! Wiring status, stated plainly (W08): the bridge is live through the
//! plugin's `metadata_loader()` — the coordinator commits each unit's
//! `.rmeta` into the shared arena under `metadata_key` of its output rlib's
//! path (`pool.rs`'s harvest), and the loaded backend serves dependent
//! sessions from that mapping at one memcpy, every serve recorded under
//! the `deps` group. The driver's own loader here stays the seam's
//! materialized shape — the real trait, real `.rmeta` bytes, the real
//! serve path, exercised by unit tests — and the live end-to-end
//! acceptance is `tests/m2_metadata_live.rs`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use rustc_data_structures::owned_slice::{OwnedSlice, slice_owned};
use rustc_metadata::creader::MetadataLoader as RustcMetadataLoader;
use rustc_target::spec::Target;
use smelt_cas::Group;

/// The CAS-materialized metadata table: `(path → rmeta bytes)`, with the
/// read-list the plan's `deps` group records into. One served `.rmeta` is
/// one content-addressed record; the table is the zero-disk-I/O bookkeeping
/// in front of it.
#[derive(Debug, Default)]
pub struct CasMetadataBridge {
    records: BTreeMap<PathBuf, Arc<[u8]>>,
    reads: Mutex<smelt_cas::ReadList>,
}

impl CasMetadataBridge {
    /// An empty bridge.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Register `bytes` as the metadata the backend serves for `path`.
    /// The bytes were committed by the coordinator under their content key
    /// and materialized from the shared mapping.
    pub fn register(&mut self, path: impl Into<PathBuf>, bytes: Arc<[u8]>) {
        self.records.insert(path.into(), bytes);
    }

    /// The read-list this bridge recorded so far (the `deps` group).
    #[must_use]
    pub fn read_list(&self) -> smelt_cas::ReadList {
        self.reads
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn serve(&self, filename: &Path) -> Result<OwnedSlice, String> {
        let bytes = self.records.get(filename).ok_or_else(|| {
            format!(
                "smelt metadata bridge: {} is not in the CAS",
                filename.display()
            )
        })?;
        self.reads
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(Group::Deps, smelt_cas::Key::of(bytes));
        // §2.3.4: "zero disk I/O, at most one memcpy" — the clone is that
        // memcpy, taken so the owned slice outlives the borrow.
        let owner = bytes.to_vec();
        Ok(slice_owned(owner, |bytes| &bytes[..]))
    }
}

/// The real trait the codegen backend's session consumes
/// (`metadata_loader() -> Box<dyn MetadataLoader + Send + Sync>`).
impl RustcMetadataLoader for CasMetadataBridge {
    fn get_rlib_metadata(&self, _target: &Target, filename: &Path) -> Result<OwnedSlice, String> {
        self.serve(filename)
    }

    fn get_dylib_metadata(&self, _target: &Target, filename: &Path) -> Result<OwnedSlice, String> {
        self.serve(filename)
    }
}

#[cfg(test)]
mod tests {
    use super::{CasMetadataBridge, RustcMetadataLoader};
    use std::path::{Path, PathBuf};
    use std::sync::Arc;

    use rustc_session::config::host_tuple;
    use rustc_target::spec::{Target, TargetTuple};
    use smelt_cas::Group;

    /// The `rust\0\0\0` magic every `.rmeta`/`.rlib` metadata section opens
    /// with; the decode the front-end performs (floor #1) starts here.
    const RMETA_MAGIC: [u8; 4] = *b"rust";

    #[test]
    fn committed_metadata_serves_at_one_memcpy() {
        let mut bridge = CasMetadataBridge::new();
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&RMETA_MAGIC);
        bytes.extend_from_slice(b"version tables the front-end decodes");
        let path = PathBuf::from("target/smelt/out/libliba.rlib");
        bridge.register(&path, Arc::from(&bytes[..]));

        let target = host_target();
        let served = bridge
            .get_rlib_metadata(&target, &path)
            .expect("a registered record serves");
        assert_eq!(&served[..4], &RMETA_MAGIC, "the bytes round-trip verbatim");
        // The dylib getter serves the same record: one content-addressed
        // record, reachable under both getters.
        let dylib = bridge
            .get_dylib_metadata(&target, &path)
            .expect("the same record serves through the dylib getter");
        assert_eq!(&dylib[..], &bytes[..]);

        let reads = bridge.read_list();
        assert_eq!(
            reads.group(Group::Deps),
            &[smelt_cas::Key::of(&bytes)],
            "every serve is recorded under the deps group"
        );
    }

    #[test]
    fn an_uncommitted_path_is_refused_with_a_diagnostic() {
        let bridge = CasMetadataBridge::new();
        let target = host_target();
        let Err(error) = bridge.get_rlib_metadata(&target, &PathBuf::from("nope.rlib")) else {
            panic!("an unknown path must be refused");
        };
        assert!(error.contains("nope.rlib"), "the path is named: {error}");
        assert!(
            bridge.read_list().group(Group::Deps).is_empty(),
            "no read recorded"
        );
    }

    /// The host target, resolved through the plan-pinned toolchain's builtin
    /// table — the same resolution `build_target_config` performs.
    fn host_target() -> Target {
        Target::search(&TargetTuple::from_tuple(host_tuple()), Path::new("/"), true)
            .expect("the host triple is a builtin target")
            .0
    }
}
