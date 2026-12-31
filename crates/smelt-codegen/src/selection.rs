//! The W26 selection derivation: behaviour identities (`CodeId`s) and the
//! per-test entered-code sets from live `rustc_middle` MIR (§2.4.2).
//!
//! §2.4.2 fixes the identity this module feeds:
//!
//! > "Behaviour identity (`CodeId`) (keys test selection): full type
//! >  identity + overflow bit + dispatch reach (calls, closures, drop
//! >  glue, vtables, async poll)."
//!
//! and §1.4 `smelt test` step 2 the consumer:
//!
//! > "TEST SELECTION: rerun only tests whose entered-code-identity set
//! >  intersects the changed set (blaze-style postings: code→tests
//! >  reverse index). Unchanged tests report stored verdicts."
//!
//! The cas core ([`smelt_cas::CodeId`], [`smelt_cas::Postings`],
//! [`smelt_cas::select`]) owns the opaque identity, the reverse index,
//! and the intersection; this module feeds them the way
//! [`crate::identity`] feeds [`smelt_cas::compile_key`]: every body
//! owner's MIR is walked once and reduced to a deterministic normalized
//! byte stream — the same normalized stream the compile identity hashes
//! (full type identity: locals by binding index and type shape) plus the
//! overflow bit and the body's dispatch reach, hashed under a
//! domain-separated [`smelt_cas::Key`].
//!
//! The dispatch reach folds the *callee interfaces* the body can reach —
//! each direct call's signature shape, each dropped type's shape — sorted
//! and deduplicated, never a callee's name or def id (INV-04: no name
//! spelling, no item order). A callee's *body* is not part of the
//! caller's `CodeId`: a callee body edit changes the callee's own
//! identity, exactly as the compile identity behaves (§2.4.2; the
//! selection still catches the edit through the caller's entered set,
//! which names the callee's `CodeId`).
//!
//! The `#[test]` items are read from the harness expansion's inert
//! `rustc_test_marker` attribute — the expansion marks each generated
//! `TestDescAndFn` static with the canonical test path the harness itself
//! reports, and the test fn is the body whose def path is that symbol, so
//! the postings answer in the harness's own spelling (a session compiled
//! without the harness — a plain lib build — carries no markers and
//! records no entered sets; that is the honest absence, not a wrong
//! index). Their entered sets are the transitive closure over the call
//! edges the bodies carry, cross-crate callees included: a callee outside
//! the crate contributes the `CodeId` the *dependency's own selection
//! record* binds — read from the coordinator's evidence store (§1.4: the
//! identities are computed from CAS) — so the changed set and the
//! postings intersect on the same recorded identity.
//!
//! [`smelt_cas::select`]: smelt_cas::select

use std::collections::{BTreeMap, BTreeSet};

use rustc_attr_ir::find_attr;
use rustc_hir::ConstContext;
use rustc_middle::mir;
use rustc_middle::ty::{Ty, TyCtxt, TyKind};
use rustc_span::def_id::{DefId, LOCAL_CRATE, LocalDefId};
use smelt_cas::{CodeId, IdentityRecord, Key, SelectionRecord, compile_key, ingot_record_key};

use crate::identity::{panic_of, producer_id, target_of, tier_of};

/// The domain label every `CodeId` is hashed under, so a behaviour
/// identity never aliases a compile key or a postings blob.
const CODE_ID_LABEL: &str = "smelt code id 1";

/// The depth bound for the entered-closure walk: a callee chain is
/// entered at most this deep before the walk folds. The visited set makes
/// cycles deterministic; the bound keeps a pathological graph bounded.
const REACH_DEPTH: usize = 32;

/// The internal bookkeeping key for a body: crate and def index. The
/// maps keyed by it carry the derivation between passes — the identities
/// themselves never see it (a def index is HIR order, and the record is
/// keyed by compile keys and test keys, INV-04).
fn def_key(def: DefId) -> (u32, u32) {
    (def.krate.as_u32(), def.index.as_u32())
}

/// One body's shared session facts (W121): the compile key that keys the
/// identity record, the ingot record key the retention reads through, the
/// stable entry symbol, and the compile identity the emit folds.
pub(crate) struct BodyPlan {
    /// The body owner.
    pub def: LocalDefId,
    /// The body's compile identity (the emit's key input).
    pub compile_id: smelt_cas::CompileId,
    /// The ingot record key the retention consults.
    pub record_key: Key,
    /// The stable symbol id of the body owner.
    pub symbol: u64,
}

/// One session's fused derivation (W121): the identity record, the
/// selection record, and the per-body plan, all derived from ONE MIR
/// walk — the body's normalized stream is hashed once and its def-path
/// spelling computed once, where the separate identity/selection/emit
/// walks re-derived each body up to four times.
pub(crate) struct CrateDerivation {
    pub identity: IdentityRecord,
    pub selection: SelectionRecord,
    pub bodies: Vec<BodyPlan>,
}

/// The crate's selection record (§2.4.2, W26): every body's
/// compile-key → `CodeId` binding and every `#[test]` item's entered-code
/// set, derived from the live MIR.
///
/// # Errors
///
/// Returns the honest miss reason when the session's codegen settings
/// have no plan-named key code — the caller records the miss and falls
/// back (§2.4.5), never a wrong identity.
pub fn crate_selection(tcx: TyCtxt<'_>) -> Result<SelectionRecord, String> {
    let tier = tier_of(tcx);
    let panic = panic_of(tcx)?;
    let target = target_of(tcx)?;
    let producer = producer_id();
    let crate_name = tcx.crate_name(LOCAL_CRATE).to_string();

    let mut bodies: Vec<LocalDefId> = tcx.mir_keys(()).iter().copied().collect();
    bodies.sort_by_key(|def| def.local_def_index);

    // First pass: every local body's compile key, its `CodeId`, and its
    // call edges (the identities the entered closures walk). The
    // def-path table rides the record so a dependent crate's session can
    // resolve its cross-crate callees (§1.4: identities are computed from
    // CAS, never re-derived from a body this session does not carry — a
    // plain foreign fn's MIR is not in its rlib unless the encoder kept
    // it). The def-path index also locates a `#[test]` item's body: the
    // harness marker's symbol is the test fn's def-path spelling.
    let mut bindings = Vec::with_capacity(bodies.len());
    let mut paths = Vec::with_capacity(bodies.len());
    let mut identities: BTreeMap<(u32, u32), CodeId> = BTreeMap::new();
    let mut edges: BTreeMap<(u32, u32), Vec<DefId>> = BTreeMap::new();
    let mut by_path: BTreeMap<String, DefId> = BTreeMap::new();
    for def in &bodies {
        // Const/static initializers carry no call graph to enter and no
        // code identity of their own — the walk covers the bodies codegen
        // executes (§2.4.2), and `optimized_mir` refuses the rest.
        match tcx.hir_body_const_context(*def) {
            None | Some(ConstContext::ConstFn) => {}
            Some(_) => continue,
        }
        let body = tcx.optimized_mir(*def);
        let normalized = crate::identity::normalized_body(tcx, body);
        let compile_id = crate::identity::compile_id_of_normalized(&normalized);
        let compile_key = compile_key(&compile_id, tier, target, panic, producer);
        let (code_id, callees) = derive(tcx, body, &normalized);
        let did = def.to_def_id();
        identities.insert(def_key(did), code_id);
        edges.insert(def_key(did), callees);
        bindings.push((compile_key, code_id));
        let path = tcx.def_path_str(did);
        by_path.insert(path.clone(), did);
        paths.push((path, code_id));
    }

    // Second pass: every `#[test]` item's entered set — the transitive
    // closure over the call edges, local and foreign callees alike. The
    // harness expansion marks each generated `TestDescAndFn` static with
    // the inert `rustc_test_marker` whose symbol is the canonical test
    // path the harness itself reports (a session compiled without the
    // harness — a plain lib build — carries no markers and records no
    // entered sets; that is the honest absence, not a wrong index).
    let mut entered = Vec::new();
    for item in tcx.hir_free_items() {
        let Some(marker) = find_attr!(tcx.hir_attrs(item.hir_id()), RustcTestMarker(name) => name)
        else {
            continue;
        };
        let test = smelt_cas::test_key(&crate_name, marker.as_str());
        let Some(&test_def) = by_path.get(marker.as_str()) else {
            continue;
        };
        let codes = entered_closure(tcx, test_def, &identities, &edges);
        entered.push((test, codes));
    }

    Ok(SelectionRecord::new(bindings, entered, paths))
}

/// The fused session derivation (W121): one MIR walk produces the identity
/// record, the selection record, and the per-body emit plan. The body's
/// normalized stream is hashed once and its def-path spelling computed
/// once — the separate [`crate_identity`], [`crate_selection`], and emit
/// walks otherwise re-hashed every body up to four times per attempt.
///
/// # Errors
///
/// Returns the honest miss reason when the session's codegen settings have
/// no plan-named key code (the same miss [`crate_selection`] answers).
pub(crate) fn crate_derivation(tcx: TyCtxt<'_>) -> Result<CrateDerivation, String> {
    let tier = tier_of(tcx);
    let panic = panic_of(tcx)?;
    let target = target_of(tcx)?;
    let producer = producer_id();
    let crate_name = tcx.crate_name(LOCAL_CRATE).to_string();

    let mut bodies: Vec<LocalDefId> = tcx.mir_keys(()).iter().copied().collect();
    bodies.sort_by_key(|def| def.local_def_index);
    let mut compile_keys = Vec::with_capacity(bodies.len());
    let mut bindings = Vec::with_capacity(bodies.len());
    let mut paths = Vec::with_capacity(bodies.len());
    let mut identities: BTreeMap<(u32, u32), CodeId> = BTreeMap::new();
    let mut edges: BTreeMap<(u32, u32), Vec<DefId>> = BTreeMap::new();
    let mut by_path: BTreeMap<String, DefId> = BTreeMap::new();
    let mut plans = Vec::with_capacity(bodies.len());
    for def in &bodies {
        match tcx.hir_body_const_context(*def) {
            None | Some(ConstContext::ConstFn) => {}
            Some(_) => continue,
        }
        let body = tcx.optimized_mir(*def);
        let normalized = crate::identity::normalized_body(tcx, body);
        let compile_id = crate::identity::compile_id_of_normalized(&normalized);
        let compile_key = compile_key(&compile_id, tier, target, panic, producer);
        let (code_id, callees) = derive(tcx, body, &normalized);
        let did = def.to_def_id();
        let path = tcx.def_path_str(did);
        let symbol =
            crate::forge::symbol_of_path(&format!("{}::{path}", tcx.crate_name(did.krate)));
        identities.insert(def_key(did), code_id);
        edges.insert(def_key(did), callees);
        bindings.push((compile_key, code_id));
        by_path.insert(path.clone(), did);
        paths.push((path, code_id));
        compile_keys.push(compile_key);
        plans.push(BodyPlan {
            def: *def,
            compile_id,
            record_key: ingot_record_key(compile_key, symbol),
            symbol,
        });
    }

    let mut entered = Vec::new();
    for item in tcx.hir_free_items() {
        let Some(marker) = find_attr!(tcx.hir_attrs(item.hir_id()), RustcTestMarker(name) => name)
        else {
            continue;
        };
        let test = smelt_cas::test_key(&crate_name, marker.as_str());
        let Some(&test_def) = by_path.get(marker.as_str()) else {
            continue;
        };
        let codes = entered_closure(tcx, test_def, &identities, &edges);
        entered.push((test, codes));
    }

    Ok(CrateDerivation {
        identity: IdentityRecord::new(compile_keys),
        selection: SelectionRecord::new(bindings, entered, paths),
        bodies: plans,
    })
}

/// The transitive entered-code set of `test`: the test body's `CodeId`
/// plus every callee's — local callees from the derivation's own edges,
/// foreign callees from the dependency's own selection record, depth-
/// bounded (§1.4 "the entered-code-identity set").
fn entered_closure(
    tcx: TyCtxt<'_>,
    test: DefId,
    identities: &BTreeMap<(u32, u32), CodeId>,
    edges: &BTreeMap<(u32, u32), Vec<DefId>>,
) -> Vec<CodeId> {
    let mut entered: BTreeSet<CodeId> = BTreeSet::new();
    let mut visited: BTreeSet<(u32, u32)> = BTreeSet::new();
    let mut queue: Vec<(DefId, usize)> = vec![(test, 0)];
    while let Some((def, depth)) = queue.pop() {
        if depth > REACH_DEPTH || !visited.insert(def_key(def)) {
            continue;
        }
        if let Some(code) = identities.get(&def_key(def)) {
            entered.insert(*code);
        } else if let Some(code) = foreign_code_id(tcx, def) {
            // A callee outside the crate: the dependency crate's own
            // record binds the same identity this crate's changed set
            // will name, so the intersection answers from recorded
            // identities (INV-02).
            entered.insert(code);
        }
        for callee in edges.get(&def_key(def)).cloned().unwrap_or_default() {
            queue.push((callee, depth + 1));
        }
    }
    entered.into_iter().collect()
}

/// A foreign callee's `CodeId`, read from the dependency crate's own
/// selection record (§1.4: from CAS, never guessed). A crate whose record
/// is absent — never compiled through the coordinator, or compiled before
/// the W26 seam landed — reads as absent: the caller's entered set then
/// simply names fewer identities than it executes, which the recorded
/// reads still catch through the compile-key diff (INV-02: never a wrong
/// identity, at most a narrower index).
fn foreign_code_id(tcx: TyCtxt<'_>, def: DefId) -> Option<CodeId> {
    let crate_name = tcx.crate_name(def.krate).to_string();
    let record = crate::handle::read_selection(&crate_name).ok().flatten()?;
    record.code_of_path(&tcx.def_path_str(def))
}

/// One body's `CodeId` and the call edges it carries (§2.4.2): the
/// normalized stream the compile identity hashes, plus the overflow bit
/// and the dispatch reach — sorted callee interface shapes — hashed under
/// the `CodeId` domain label. The overflow bit is session-wide, so the
/// session's resolved `-C overflow-checks` answer rides every body's
/// identity identically.
fn derive<'tcx>(
    tcx: TyCtxt<'tcx>,
    body: &'tcx mir::Body<'tcx>,
    normalized: &[u8],
) -> (CodeId, Vec<DefId>) {
    let reach = walk_reach(tcx, body);

    let mut stream = Vec::with_capacity(normalized.len() + 64);
    stream.push(b'C');
    stream.extend_from_slice(normalized);
    stream.push(u8::from(tcx.sess.overflow_checks()));
    for interface in &reach.interfaces {
        stream.extend_from_slice(interface.as_bytes());
    }
    let raw = *Key::domain(CODE_ID_LABEL, &[&stream]).as_bytes();
    (CodeId::from_bytes(raw), reach.callees)
}

/// One body's dispatch reach: the callee interfaces and direct callees
/// the body's terminators name (§2.4.2 "dispatch reach (calls, closures,
/// drop glue, vtables, async poll)").
struct Reach {
    /// The interfaces the body can dispatch to, hashed and sorted (the
    /// identity carries the shapes, never names — INV-04).
    interfaces: BTreeSet<Key>,
    /// The direct callees the body names, for the entered closures' walk
    /// (unordered: the closure dedups through its visited set and sorts the
    /// answer).
    callees: Vec<DefId>,
}

/// Walk the body's terminators into its reach: every call's callee
/// interface (signature + generic args shape, §2.4.2 "callee interfaces
/// (layout+shape)") and every dropped type's shape. The walk is the
/// reach's only source: closures and coroutines surface through their
/// `FnDef`/aggregate types the normalized stream already hashes; a
/// dynamic dispatch (`FnPtr` callee) carries its signature shape.
fn walk_reach<'tcx>(tcx: TyCtxt<'tcx>, body: &'tcx mir::Body<'tcx>) -> Reach {
    let mut reach = Reach {
        interfaces: BTreeSet::new(),
        callees: Vec::new(),
    };
    for data in body.basic_blocks.iter() {
        let terminator = &data.terminator;
        match &terminator.kind {
            mir::TerminatorKind::Call { func, .. } | mir::TerminatorKind::TailCall { func, .. } => {
                reach_callee(tcx, func, &mut reach);
            }
            mir::TerminatorKind::Drop { place, .. } => {
                if let Some(decl) = body.local_decls.get(place.local) {
                    let mut shape = Vec::new();
                    crate::identity::hash_ty(
                        &mut shape,
                        tcx,
                        decl.ty,
                        &mut crate::identity::Shapes::new(),
                    );
                    reach
                        .interfaces
                        .insert(Key::domain(CODE_ID_LABEL, &[b"drop", &shape]));
                }
            }
            _ => {}
        }
    }
    reach
}

/// Fold one callee operand into the reach: a `FnDef` constant names the
/// direct callee (its signature + generic args shape is the interface,
/// and the def joins the entered-closure walk); any other operand shape
/// (a `FnPtr` under dynamic dispatch) folds its type shape — the
/// interface it can dispatch to, no name (INV-04).
fn reach_callee<'tcx>(tcx: TyCtxt<'tcx>, func: &mir::Operand<'tcx>, reach: &mut Reach) {
    let ty: Ty<'tcx> = match func {
        mir::Operand::Constant(constant) => match &constant.const_ {
            // The three forms carry the type at different positions; the
            // or-pattern binds it once (§2.4.2: the type is the interface).
            mir::Const::Val(_, ty) | mir::Const::Ty(ty, _) | mir::Const::Unevaluated(_, ty) => *ty,
        },
        other => {
            let mut shape = Vec::new();
            crate::identity::hash_operand(
                &mut shape,
                tcx,
                other,
                &mut crate::identity::Shapes::new(),
            );
            reach
                .interfaces
                .insert(Key::domain(CODE_ID_LABEL, &[b"call", &shape]));
            return;
        }
    };
    if let TyKind::FnDef(def, args) = ty.kind() {
        let mut shape = Vec::new();
        crate::identity::hash_fn_signature(
            &mut shape,
            tcx,
            tcx.fn_sig(*def).skip_binder().skip_binder(),
            &mut crate::identity::Shapes::new(),
        );
        crate::identity::hash_generic_args(
            &mut shape,
            tcx,
            args.skip_binder(),
            &mut crate::identity::Shapes::new(),
        );
        reach
            .interfaces
            .insert(Key::domain(CODE_ID_LABEL, &[b"call", &shape]));
        reach.callees.push(*def);
    } else {
        let mut shape = Vec::new();
        crate::identity::hash_ty(&mut shape, tcx, ty, &mut crate::identity::Shapes::new());
        reach
            .interfaces
            .insert(Key::domain(CODE_ID_LABEL, &[b"call", &shape]));
    }
}
