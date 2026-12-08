//! The backend: the `CodegenBackend` rustc loads under `-Zcodegen-backend`
//! (§2.4.1), with the empty-Forge-subset fallback (§2.4.5) and the
//! `metadata_loader()` hook (§2.3.4).
//!
//! §2.4.1 owns the entry and the handle:
//!
//! > "A public `-Zcodegen-backend` dylib (the seam Cranelift/GCC use).
//! >  Entry symbol: `#[no_mangle] pub extern "C" fn
//! >  __rustc_codegen_backend() -> Box<dyn CodegenBackend>`. … the
//! >  plugin reopens the mapping once into a process-global `Arc` outside
//! >  session globals (INV-08). `metadata_loader()` returns the §2.3.4
//! >  bridge — this is the hook that makes the bridge live (W11)."
//!
//! §2.4.5 owns the skeleton's codegen behavior:
//!
//! > "A crate Forge cannot compile → the plugin records the reason and
//! >  `smelt` re-invokes rustc **without** `-Zcodegen-backend` (stock
//! >  LLVM). … one unsupported item falls back the whole crate's CG,
//! >  never a mixed-backend crate."
//!
//! The W11 subset is empty (D-04: it grows by explicit sub-orders), so
//! every crate is declined: `codegen_crate` writes the per-crate record
//! through [`handle::record_fallback`] and aborts the session with a
//! diagnostic naming the fallback — the driver then re-invokes rustc
//! without the plugin flag, exactly W06's stock command (the acceptance
//! pins the output byte-identical).
//!
//! Wiring status of the metadata hook, stated plainly: the bridge this
//! backend returns is the §2.3.4 seam in the driver-bridge's materialized
//! form (a path→bytes table with a `deps`-group read sink, the shape
//! `rustc_metadata::creader::MetadataLoaderDyn`'s `DynSend`/`DynSync`
//! bounds require). Its table is empty until the coordinator's metadata
//! ingest lands (W08: "the bridge goes live through `metadata_loader()`
//! when the coordinator commits `.rmeta` records"); a pair the table does
//! not carry delegates to the stock metadata loader — the same supply the
//! stock LLVM backend uses — so a plugin-loaded session never invents
//! metadata and never stalls on the pairs W08 has not registered yet. The
//! backend's working CAS edge today is the fallback record (§2.4.5),
//! which the driver verifies before honoring any re-invocation (INV-01).

use std::any::Any;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use rustc_codegen_ssa::traits::CodegenBackend;
use rustc_data_structures::owned_slice::{OwnedSlice, slice_owned};
use rustc_metadata::creader::{MetadataLoader as RustcMetadataLoader, MetadataLoaderDyn};
use rustc_middle::ty::TyCtxt;
use rustc_session::Session;
use rustc_span::def_id::LOCAL_CRATE;
use rustc_target::spec::Target as RustcTarget;
use smelt_cas::Group;

use crate::handle;

/// The backend rustc obtains from `__rustc_codegen_backend`: stateless —
/// every session-scoped thing is constructed per call, and the CAS handle
/// is the process-global reopen (INV-08).
pub struct SmeltBackend;

impl CodegenBackend for SmeltBackend {
    fn name(&self) -> &'static str {
        "smelt"
    }

    fn target_cpu(&self, _sess: &Session) -> String {
        // The skeleton emits no code; the generic CPU keeps the session's
        // target questions answered without native-CPU probing.
        "generic".to_owned()
    }

    fn metadata_loader(&self) -> Box<MetadataLoaderDyn> {
        // §2.3.4: "the hook that makes the bridge live (W11)". The handle
        // gate is the D-03 contract: a plugin spawned without the
        // coordinator's env refuses every getter, never invents bytes.
        match handle::arena_path() {
            Some(_arena) => Box::new(CasBridgeAdapter::new()),
            None => Box::new(ClosedBridge {
                reason: "SMELT_CAS is not set; the coordinator names the arena".to_owned(),
            }),
        }
    }

    fn codegen_crate(&self, tcx: TyCtxt<'_>) -> Box<dyn Any> {
        let crate_name = tcx.crate_name(LOCAL_CRATE).to_string();
        if let Err(error) = handle::record_fallback(&crate_name) {
            tcx.sess
                .dcx()
                .struct_err(format!(
                    "smelt-codegen: the fallback record for `{crate_name}` failed to write: {error}"
                ))
                .emit();
            tcx.sess.dcx().abort_if_errors();
        }
        // §2.4.5: the whole crate's CG falls back — one diagnostic, one
        // recorded reason, and the driver re-invokes without this plugin.
        tcx.sess
            .dcx()
            .struct_err(format!(
                "smelt-codegen: empty forge subset — `{crate_name}` falls back to stock LLVM \
                 (§2.4.5); the reason is recorded under the plugin fallback key"
            ))
            .emit();
        tcx.sess.dcx().abort_if_errors();
        unreachable!("abort_if_errors raises a fatal error before codegen continues");
    }

    fn join_codegen(
        &self,
        _ongoing: Box<dyn Any>,
        _sess: &Session,
        _incr_comp_session: Option<&mut rustc_middle::dep_graph::IncrCompSession>,
    ) -> Box<dyn Any> {
        unreachable!("the empty forge subset aborts in codegen_crate (§2.4.5)");
    }

    fn perform_lto(
        &self,
        _pending_lto: Box<dyn Any>,
        _sess: &Session,
        _incr_comp_session: Option<&mut rustc_middle::dep_graph::IncrCompSession>,
        _crate_info: &rustc_codegen_ssa::CrateInfo,
    ) -> rustc_codegen_ssa::CompiledModules {
        unreachable!("the empty forge subset aborts in codegen_crate (§2.4.5)");
    }
}

/// The §2.3.4 bridge the backend's `metadata_loader()` returns: the real
/// `rustc_metadata::MetadataLoader` trait over a materialized
/// `(path → rmeta bytes)` table, with every serve recorded under the
/// plan's `deps` group. A pair the table does not carry delegates to the
/// stock metadata loader — the exact supply the stock LLVM backend uses —
/// so a plugin-loaded session reads dependency metadata exactly as W06's
/// path does while W08's ingest has not registered CAS records yet.
pub struct CasBridgeAdapter {
    records: BTreeMap<PathBuf, Arc<[u8]>>,
    reads: Mutex<smelt_cas::ReadList>,
    stock: rustc_codegen_ssa::back::metadata::DefaultMetadataLoader,
}

impl Default for CasBridgeAdapter {
    fn default() -> Self {
        Self::new()
    }
}

impl CasBridgeAdapter {
    /// An empty bridge: nothing is registered, every pair delegates to the
    /// stock loader.
    #[must_use]
    pub fn new() -> Self {
        Self {
            records: BTreeMap::new(),
            reads: Mutex::new(smelt_cas::ReadList::new()),
            stock: rustc_codegen_ssa::back::metadata::DefaultMetadataLoader,
        }
    }

    /// Register `bytes` as the metadata the bridge serves for `path` (the
    /// W08 coordinator ingest's entry point).
    pub fn register(&mut self, path: impl Into<PathBuf>, bytes: Arc<[u8]>) {
        self.records.insert(path.into(), bytes);
    }

    fn serve(&self, target: &RustcTarget, path: &Path) -> Result<OwnedSlice, String> {
        if let Some(bytes) = self.records.get(path) {
            self.reads
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(Group::Deps, smelt_cas::Key::of(bytes));
            // §2.3.4: "zero disk I/O, at most one memcpy" — the clone is
            // that memcpy, taken so the owned slice outlives the borrow.
            let owner = bytes.to_vec();
            return Ok(slice_owned(owner, |bytes| &bytes[..]));
        }
        // W08 has not registered this pair: the stock supply answers, so
        // the session reads dependency metadata exactly as the stock
        // backend does (§2.3.4's stated wiring status).
        self.stock.get_rlib_metadata(target, path)
    }
}

impl RustcMetadataLoader for CasBridgeAdapter {
    fn get_rlib_metadata(&self, target: &RustcTarget, path: &Path) -> Result<OwnedSlice, String> {
        self.serve(target, path)
    }

    fn get_dylib_metadata(&self, target: &RustcTarget, path: &Path) -> Result<OwnedSlice, String> {
        self.serve(target, path)
    }
}

/// The bridge without a handle: every getter refuses with the reason, so
/// a mis-spawned plugin never invents bytes (§3.6 invariant 1).
struct ClosedBridge {
    reason: String,
}

impl RustcMetadataLoader for ClosedBridge {
    fn get_rlib_metadata(&self, _target: &RustcTarget, _path: &Path) -> Result<OwnedSlice, String> {
        Err(self.reason.clone())
    }

    fn get_dylib_metadata(
        &self,
        _target: &RustcTarget,
        _path: &Path,
    ) -> Result<OwnedSlice, String> {
        Err(self.reason.clone())
    }
}

/// The rustc-side entry rustc dlopens: `-Zcodegen-backend=<this dylib>`
/// resolves the symbol once per process and drives the returned backend
/// for every session it hosts (§2.4.1).
#[unsafe(no_mangle)]
pub extern "C" fn __rustc_codegen_backend() -> Box<dyn CodegenBackend> {
    Box::new(SmeltBackend)
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};
    use std::sync::Arc;

    use rustc_metadata::creader::MetadataLoader as RustcMetadataLoader;

    use super::{CasBridgeAdapter, ClosedBridge};

    /// The `rust\0\0\0` magic every `.rmeta`/`.rlib` metadata section opens
    /// with; the decode the front-end performs (floor #1) starts here.
    const RMETA_MAGIC: [u8; 4] = *b"rust";

    #[test]
    fn the_entry_symbol_returns_the_backend() {
        // The dylib's contract: the symbol exists and returns the trait
        // object, which names itself for the diagnostics the driver reads.
        let backend = super::__rustc_codegen_backend();
        assert_eq!(backend.name(), "smelt", "the backend names itself");
    }

    #[test]
    fn the_bridge_without_a_handle_refuses_every_getter() {
        let bridge = ClosedBridge {
            reason: "SMELT_CAS is not set".to_owned(),
        };
        let Err(error) = bridge.get_rlib_metadata(&host_target(), &PathBuf::from("liba.rlib"))
        else {
            panic!("a closed bridge refuses");
        };
        assert!(error.contains("SMELT_CAS"), "the reason is named: {error}");
        let Err(error) = bridge.get_dylib_metadata(&host_target(), &PathBuf::from("liba.rlib"))
        else {
            panic!("the dylib getter refuses too");
        };
        assert!(error.contains("SMELT_CAS"), "the reason is named: {error}");
    }

    #[test]
    fn the_bridge_serves_registered_records_at_one_memcpy() {
        let mut bridge = CasBridgeAdapter::new();
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&RMETA_MAGIC);
        bytes.extend_from_slice(b"version tables the front-end decodes");
        let path = PathBuf::from("target/smelt/out/libliba.rlib");
        bridge.register(&path, Arc::from(&bytes[..]));

        let served = bridge
            .get_rlib_metadata(&host_target(), &path)
            .expect("a registered record serves");
        assert_eq!(&served[..4], &RMETA_MAGIC, "the bytes round-trip verbatim");
        let dylib = bridge
            .get_dylib_metadata(&host_target(), &path)
            .expect("the same record serves through the dylib getter");
        assert_eq!(&dylib[..], &bytes[..]);
        assert_eq!(
            bridge
                .reads
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .group(smelt_cas::Group::Deps),
            &[smelt_cas::Key::of(&bytes)],
            "every serve is recorded under the deps group"
        );

        let Err(error) = bridge.get_rlib_metadata(&host_target(), &PathBuf::from("nope.rlib"))
        else {
            panic!("an unregistered pair is refused");
        };
        assert!(error.contains("nope.rlib"), "the path is named: {error}");
    }

    /// The host target, resolved through the plan-pinned toolchain's
    /// builtin table — the same resolution `build_target_config` performs.
    fn host_target() -> rustc_target::spec::Target {
        rustc_target::spec::Target::search(
            &rustc_target::spec::TargetTuple::from_tuple(rustc_session::config::host_tuple()),
            Path::new("/"),
            true,
        )
        .expect("the host triple is a builtin target")
        .0
    }
}
