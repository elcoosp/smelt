//! The W12 `-O0` emit: live `rustc_middle` MIR → Forge SSA → ingot
//! records (§2.4.3, §2.4.4).
//!
//! §5 order W12 (`docs/ARCHITECTURE.md`, Phase P2):
//!
//! > "Deliverables: D-04 subset emitter wired to `codegen_crate`; Ingot
//! >  records (§2.5.6) into CAS; GOT-trampoline spans reserved for
//! >  cross-function calls."
//!
//! The cas core ([`smelt_cas::forge`]) owns everything from a Forge SSA
//! body onward — the SSA verifier, the linear-scan allocator, and
//! [`emit`], which writes machine encodings straight into an [`Ingot`]
//! with the §2.5.3 GOT-trampoline span reserved at every cross-function
//! call. This module is the nightly half the core's own doc defers:
//! "Producing the normalized MIR body from live rustc is the nightly
//! `rustc_middle` work of the backend." [`crate_ingots`] walks every body
//! owner's `optimized_mir`, lowers the D-04 v1 subset into a Forge body,
//! and emits one compile-keyed ingot per body.
//!
//! [`emit`]: smelt_cas::forge::emit
//!
//! **The D-04 v1 subset, exactly as this lowering accepts it** (everything
//! else records a per-body refusal: since W58 the coverage boundary is the
//! body, not the crate — [`crate_emit_with`] records each refused body
//! with its reason and the stock LLVM tier compiles it, while the covered
//! bodies still emit; §2.4.5 — "the subset grows by explicit sub-orders,
//! never silently"):
//!
//! * arriving arguments: at most two ([`MAX_ARGS`] — the mini-ABI's two
//!   call-argument registers), each a one-word scalar (any integer up to
//!   64 bits, bool, or char) or a thin pointer/function pointer; narrow
//!   scalars canonicalize into their type's 64-bit word at entry;
//! * `Operand::Constant` scalars (integers, bools, chars, and zero-sized
//!   placeholders for unit values — by value, the width the type names,
//!   sign- or zero-extended into the Forge word);
//! * integer arithmetic `Add`/`Sub`/`Mul` and the comparison set — the
//!   core's unchecked 64-bit word ops — plus the W51 D-04 v2 sub-order
//!   (`docs/ARCHITECTURE.md` §5, Phase P10): the overflow-checked
//!   `AddWithOverflow`/`SubWithOverflow`/`MulWithOverflow` — the tuple's
//!   wrapping value rides the unchecked op, the machine's overflow flag
//!   rides the core's new `AddOv`/`SubOv`/`MulOv` flag ops — the pure `^`
//!   (`BitXr`, the corpus leaf's second-op bodies), and the overflow
//!   `Assert` edge (the core's [`Op::Check`] guard on the flag word: trap
//!   unless flag < 1). The stock panic-message call path stays outside the
//!   mini-ABI, so an overflowing body TRAPS instead of printing "attempt
//!   to add with overflow" — the deviation §5 W51 names for
//!   maintainer review, never a silent wrap. The W65 D-04 v7 sub-order
//!   adds the full comparison set (`Eq`/`Ne`/`Le`/`Gt`/`Ge`, beside the
//!   W51 `Lt`) through the core's `CmpEq`/`CmpNe`/`CmpLe`/`CmpGt`/`CmpGe`
//!   word ops and unary negation (`-a`, lowered through the existing
//!   `Sub` as `0 - a`; its MIR negate-overflow assert rides the W53
//!   panic edge with the stock negate class). The W81 D-04 v8 sub-order
//!   adds the pure word bitwise NOT (`!a` on integer words, the core's
//!   `Not` word op; the bool `!` stays refused because it is a 0/1
//!   inversion rather than the word complement). The W123 D-04 v9
//!   sub-order adds MIR integer casts (`IntToInt` canonicalizes the word
//!   to the destination width/signedness through mask or `Shl`+`Sar`,
//!   the core's new arithmetic right shift; thin-pointer, int-to-pointer,
//!   and pointer-to-integer casts ride the one-word identity) and keeps
//!   narrow `Add`/`Sub`/`Mul` (checked or unchecked) width-correct via
//!   the same canonicalization; narrow division/shift and 128-bit,
//!   float, fat-pointer, and transmute casts stay refused. Every other
//!   binop and unary op records a fallback reason;
//! * loads/stores through a pointer whose pointee is a word ([`Op::Load`]
//!   / [`Op::Store`]); other pointee widths, and indexed places (arrays,
//!   slices, fields — they need address arithmetic the core does not
//!   encode), record fallback reasons;
//! * control flow: `Return`, `Goto`, one-arm `SwitchInt` (the
//!   zero-target branch, [`Op::Bz`], with the otherwise branch on the
//!   physical fallthrough), bounds-check and overflow `Assert` (the
//!   core's [`Op::Check`] guard, plan §2.4.3 "trap unless a < b" — the
//!   bounds shape on the index, the W51 overflow shape on the flag word),
//!   direct `FnDef` calls with zero to two word arguments and no cleanup
//!   unwind edge (the call reserves the §2.5.3 GOT-trampoline span), and a
//!   trap for `Unreachable`. The W53 panic edge lowers the overflow
//!   asserts that carry an `expected = true` condition (the W56 shifts)
//!   as the branch-to-call over the GOT-indirect stock panic body; the
//!   W57 D-04 v5 sub-order adds the signed `Div`/`Rem` word ops and their
//!   TWO panic edges — the zero divisor (`AssertKind::DivisionByZero`/
//!   `RemainderByZero`, a NEW assert kind the shifts never rode) and the
//!   `i64::MIN / -1` overflow (`Overflow(Div/Rem, ..)`, the W51 kind) —
//!   both asserting `expected = false` on a violation word whose `Eq`
//!   assigns now lower through the covered `CmpEq` word (W65). The W125
//!   control-flow join slice adds `Op::Phi`/`Op::PhiMove`: a join (an
//!   `if`/`else` diamond, a multi-arm `match` switch, or a counted loop
//!   header) mints a φ handle for each live-in local whose incoming
//!   values differ, predecessor edges move their value into the φ
//!   register, and multi-arm switches lower to a `CmpNe`+`Bz` chain over
//!   reserved synthetic blocks. Drop glue, cleanup unwind edges, inline
//!   asm, and tail calls record fallback reasons.
//!
//! Determinism (§3.6 invariant 3): the lowering reads no spans, no names
//! for its *structure* (only the symbol id hashes the crate-qualified
//! path, a link-time id, not a compile-identity input), and no item order
//! — blocks and locals are structural indices — and the per-body compile
//! key is the W10b normalization ([`body_identity`]), so two derivations
//! of the same content emit byte-identical ingots under the same keys.
//!
//! [`Op::Bz`]: smelt_cas::forge::Op::Bz
//! [`Op::Check`]: smelt_cas::forge::Op::Check
//! [`Op::Load`]: smelt_cas::forge::Op::Load
//! [`Op::Store`]: smelt_cas::forge::Op::Store
//! [`MAX_ARGS`]: smelt_cas::forge::MAX_ARGS
//! [`body_identity`]: crate::identity::body_identity

use std::collections::{BTreeMap, BTreeSet};

use rustc_middle::mir;
use rustc_middle::ty::TyCtxt;
use smelt_cas::{
    Body, Ingot, Inst, Key, MAX_ARGS, Op, Pass, Tier, bce, cse, emit, fold_consts, inline, licm,
    mem2reg,
};
use smelt_cas::{Reloc, RelocKind};

use crate::identity::{body_identity, panic_of, producer_id, target_of, tier_of};
/// The label the cross-crate stable symbol id hashes under (§2.5.6
/// `symbol: u64 // stable symbol id (ICF/dedup)`). The plan names no
/// symbol-derivation rule; this seam documents its own: the first eight
/// bytes of a domain-separated BLAKE3 over the callee's crate-qualified
/// def path — stable across the crates that share a link (a callee's
/// symbol is identical on both sides of a cross-crate call) and stable
/// across rebuilds of the same source. Symbols are link ids, not compile
/// identities: INV-04's name ban governs keys, not symbols.
pub const SYMBOL_LABEL: &str = "smelt symbol 1";

/// The ingots one crate's W12 emit produced: one [`Ingot`] per
/// forge-covered body owner, each paired with the §2.4.2 compile key it is
/// stored under — the ingot's own header key (INV-01: a key vouches for
/// its bytes).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CrateIngots {
    ingots: Vec<(Key, Ingot)>,
}

impl CrateIngots {
    /// A record over `pairs`, sorted by key (INV-03 — the record is the
    /// deterministic set). The demos and benches build fixture sets with
    /// it; the emit path constructs it from the lowered bodies.
    #[must_use]
    pub fn new(mut ingots: Vec<(Key, Ingot)>) -> Self {
        ingots.sort_by_key(|pair| pair.0);
        Self { ingots }
    }

    /// The emitted pairs, in key order.
    #[must_use]
    pub fn ingots(&self) -> &[(Key, Ingot)] {
        &self.ingots
    }
}

/// Emit one [`Ingot`] per body owner of the crate (§2.4.4, W12): every
/// body whose MIR is inside the D-04 v1 subset lowers to a Forge SSA body
/// and emits through the cas `-O0` pipeline. Since W58 the all-or-nothing
/// wrapper: the first body outside the subset fails the whole call with
/// its reason — the per-body mixed emit is [`crate_emit_with`].
///
/// # Errors
///
/// Returns the first unsupported construct's reason: the caller records
/// the fallback and re-invokes stock rustc (§2.4.5), never a wrong key and
/// never a partial crate.
pub fn crate_ingots(tcx: TyCtxt<'_>) -> Result<CrateIngots, String> {
    crate_ingots_with(tcx, &|_| None).map(|(ingots, _, _)| ingots)
}

/// The retention-parameterized emit (W50 NOUN B — the plan's "selective
/// dep-node retention (only dirty subgraph loaded)" at the engine's own
/// evidence layer): `prior(key)` names the bytes a prior session's emit
/// already carries at the body's compile key. A key the evidence store
/// carries vouches for the whole emit — the same MIR folds to the same
/// compile identity, the same identity emits byte-identical ingots under
/// the same keys (W12's determinism contract) — so the body RETAINS the
/// prior record instead of re-lowering and re-emitting; the unchanged
/// bodies' evidence stays at its content-addressed place, and the lazy
/// query-cache materialization the re-lowering drives runs for the dirty
/// subgraph alone. The retained bytes decode with an INV-01 check (the
/// header must vouch for its key); any decode miss or vouch failure
/// fails the crate honestly (§2.4.5 — never a wrong byte).
///
/// Retention is a DEV-tier mechanism: the release tier's pass pipeline
/// splices same-crate callees from the lowered SSA, so a retained body
/// would starve the inline pass — the release tier keeps the
/// every-body lower and emits the full set. The warm-edit corpora and
/// the covered-arm fixtures run the dev tier.
///
/// Returns the ingot set plus the per-session evidence counts
/// (`retained`, `derived`) the backend notes for the per-cycle
/// breakdown.
///
/// # Errors
///
/// Returns the first unsupported construct's reason (the caller records
/// the fallback and re-invokes stock rustc, §2.4.5, never a wrong key
/// and never a partial crate), a retained record's decode failure, or a
/// vouch failure.
pub fn crate_ingots_with(
    tcx: TyCtxt<'_>,
    prior: &dyn Fn(Key) -> Option<Vec<u8>>,
) -> Result<(CrateIngots, u64, u64), String> {
    let emit = crate_emit_with(tcx, prior)?;
    if let Some(refusal) = emit.refused().first() {
        return Err(refusal.reason.clone());
    }
    Ok((emit.ingots, emit.retained, emit.derived))
}

/// One body the Forge tier refused on a mixed-emit attempt (W58): the
/// body owner's stable symbol id and the honest lowering reason the LLVM
/// tier's code answers for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BodyRefusal {
    /// Stable symbol id of the refused body owner (the same link id its
    /// ingot would carry).
    pub symbol: u64,
    /// The lowering refusal.
    pub reason: String,
}

/// One crate's W58 emit: the covered bodies' ingot set plus the bodies
/// the Forge tier refused (per body, never per crate — the §2.4.5
/// all-or-nothing clause grows a mixed tier). An empty refusal list is
/// the fully covered emit (W46's artifact-of-record gate); a non-empty
/// list beside a non-empty ingot set is the mixed crate whose refused
/// bodies the stock LLVM tier compiles.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CrateEmit {
    ingots: CrateIngots,
    refused: Vec<BodyRefusal>,
    retained: u64,
    derived: u64,
}

impl CrateEmit {
    /// The covered bodies' ingot set.
    #[must_use]
    pub fn ingots(&self) -> &CrateIngots {
        &self.ingots
    }

    /// The refused bodies, in symbol order (INV-03).
    #[must_use]
    pub fn refused(&self) -> &[BodyRefusal] {
        &self.refused
    }

    /// True when every body the emit walked was covered (the W46
    /// full-coverage gate).
    #[must_use]
    pub fn is_fully_covered(&self) -> bool {
        self.refused.is_empty()
    }

    /// True when the crate carries both covered ingots and refused bodies
    /// — the per-function mixed crate (§5 W58).
    #[must_use]
    pub fn is_mixed(&self) -> bool {
        !self.refused.is_empty() && !self.ingots.ingots().is_empty()
    }

    /// The bodies the evidence store retained (W50 NOUN B).
    #[must_use]
    pub fn retained(&self) -> u64 {
        self.retained
    }

    /// The bodies this session lowered and derived.
    #[must_use]
    pub fn derived(&self) -> u64 {
        self.derived
    }
}

/// The W58 per-function backend mixing emit: lower every body
/// independently — a body inside the subset emits its ingot, a body
/// outside it is recorded in [`CrateEmit::refused`] with its reason — so
/// one unsupported item no longer falls the whole crate back to LLVM.
/// The covered bodies' ingots are the hot tier; the refused bodies stay
/// the stock LLVM tier's to compile (the driver re-invokes stock rustc as
/// ever, and the mixed link binds the refused symbols through the GOT).
///
/// Retention (W50 NOUN B) rides unchanged: a key the prior emit already
/// carries retains its ingot; the refused bodies have no record and
/// re-lower (and re-refuse) every attempt.
///
/// # Errors
///
/// Returns the crate-level derivation failure (target/panic/tier
/// derivation), a retained record's decode failure, or a vouch failure —
/// never a per-body refusal (those are the emit's data).
pub fn crate_emit_with(
    tcx: TyCtxt<'_>,
    prior: &dyn Fn(Key) -> Option<Vec<u8>>,
) -> Result<CrateEmit, String> {
    let tier = tier_of(tcx);
    let target = target_of(tcx)?;
    let panic = panic_of(tcx)?;
    let producer = producer_id();
    let retain = tier == Tier::Dev;

    let mut bodies: Vec<_> = tcx.mir_keys(()).iter().copied().collect();
    bodies.sort_by_key(|def| def.local_def_index);
    // The lowering first: the `-O2` pipeline's inline pass splices
    // same-crate callees that are on file, so every body lowers before
    // any of them optimizes. A retained body contributes no SSA — the
    // callees map carries the lowered subset, which the pipeline (a
    // release-tier edge) never consults when retention is off there.
    let mut lowered = Vec::with_capacity(bodies.len());
    let mut ingots: Vec<(Key, Ingot)> = Vec::with_capacity(bodies.len());
    let mut refused: Vec<BodyRefusal> = Vec::new();
    let mut retained_count = 0u64;
    let mut derived_count = 0u64;
    // W50 NOUN A: the walk's own wall (the identity fold + the key
    // derivation + the per-body retention consult) rides the session clock
    // as its own row — the open/walk split names where the warm cycle's
    // evidence span went.
    let walk_started = std::time::Instant::now();
    for def in bodies {
        // Const/static initializers lower to no ingot — the emitter
        // covers the bodies codegen executes (§2.4.3), and `optimized_mir`
        // refuses the rest.
        match tcx.hir_body_const_context(def) {
            None | Some(rustc_hir::ConstContext::ConstFn) => {}
            Some(_) => continue,
        }
        let body = tcx.optimized_mir(def);
        let compile_id = body_identity(tcx, body);
        let symbol = symbol_of(tcx, def.to_def_id());
        // The compile key is the identity inputs' derivation (no SSA
        // bytes): the vouch the retention reads through. W55: the INGOT
        // RECORD key folds the body's entry symbol beside it — two crates
        // whose bodies normalize identically share the compile key (the
        // §2.4.2 identity is content-only) while their emitted ingots
        // differ (each crate's own entry symbol, its own panic-edge
        // Location rodata), and one CAS record key cannot hold two byte
        // sets — the cross-crate twin that served a foreign body into
        // this crate's index is the corpus covered leg's recorded red.
        let key = smelt_cas::ingot_record_key(
            smelt_cas::compile_key(&compile_id, tier, target, panic, producer),
            symbol,
        );
        if retain && let Some(bytes) = prior(key) {
            let ingot = Ingot::from_bytes(&bytes)
                .map_err(|error| format!("the retained ingot failed to decode: {error}"))?;
            if Key::from_bytes(ingot.header().key) != key {
                return Err(format!(
                    "the retained ingot's header does not vouch for its key (INV-01): \
                     {key:?}"
                ));
            }
            ingots.push((key, ingot));
            retained_count += 1;
            continue;
        }
        // W58: the per-body decision. A refusal is data (the mixed crate's
        // refused set), not a crate failure — the coverage boundary is the
        // body, the §2.4.5 all-or-nothing clause superseded for the mixed
        // tier.
        match lower_body(tcx, def, body) {
            Ok(ssa) => {
                lowered.push((compile_id, ssa, symbol, key));
                derived_count += 1;
            }
            Err(reason) => refused.push(BodyRefusal { symbol, reason }),
        }
    }
    smelt_cas::session_clock::note("retention_walk", walk_started);
    let callees: std::collections::BTreeMap<u64, Body> = lowered
        .iter()
        .map(|(_, ssa, symbol, _)| (*symbol, ssa.clone()))
        .collect();
    let mut pass_counts = [0_u64; Pass::ORDER.len()];
    for (compile_id, mut ssa, symbol, key) in lowered {
        // §2.4.3 (W13): the release tier runs the plan's pass pipeline
        // over the same SSA, in the plan's order, before the emit; the
        // dev tier emits as lowered. A pipeline pass that broke SSA is an
        // honest error, never silent bytes.
        if tier == Tier::Release {
            run_pass_pipeline(&mut ssa, &callees, &mut pass_counts)?;
        }
        let ingot = emit(&ssa, &compile_id, tier, symbol, target, panic, producer)
            .map_err(|error| format!("the emit refused the body {symbol:#x}: {error}"))?;
        ingots.push((key, ingot));
    }
    for (pass, count) in Pass::ORDER.into_iter().zip(pass_counts) {
        smelt_cas::session_clock::note_count(pass_row(pass), count);
    }
    refused.sort_by_key(|body| body.symbol);
    refused.dedup_by_key(|body| body.symbol);
    Ok(CrateEmit {
        ingots: CrateIngots::new(ingots),
        refused,
        retained: retained_count,
        derived: derived_count,
    })
}

/// The emit over a precomputed session derivation (W121): the body's
/// compile identity, record key, and symbol ride in from the one fused
/// MIR walk, so the retention walk performs no body hashing or symbol
/// folding of its own — only the prior-record consult and the decode; the
/// derived bodies (the dirty subgraph) lower from their MIR.
///
/// # Errors
///
/// The same contract as [`crate_emit_with`]: a retained record's decode or
/// vouch failure, or the emit's refusal for a derived body.
pub(crate) fn crate_emit_derived(
    tcx: TyCtxt<'_>,
    plans: &[crate::selection::BodyPlan],
    prior: &dyn Fn(Key) -> Option<Vec<u8>>,
) -> Result<CrateEmit, String> {
    let tier = tier_of(tcx);
    let target = target_of(tcx)?;
    let panic = panic_of(tcx)?;
    let producer = producer_id();
    let retain = tier == Tier::Dev;

    let mut lowered = Vec::with_capacity(plans.len());
    let mut ingots: Vec<(Key, Ingot)> = Vec::with_capacity(plans.len());
    let mut refused: Vec<BodyRefusal> = Vec::new();
    let mut retained_count = 0u64;
    let mut derived_count = 0u64;
    let walk_started = std::time::Instant::now();
    for plan in plans {
        if retain && let Some(bytes) = prior(plan.record_key) {
            let ingot = Ingot::from_bytes(&bytes)
                .map_err(|error| format!("the retained ingot failed to decode: {error}"))?;
            if Key::from_bytes(ingot.header().key) != plan.record_key {
                return Err(format!(
                    "the retained ingot's header does not vouch for its key (INV-01): {:?}",
                    plan.record_key
                ));
            }
            ingots.push((plan.record_key, ingot));
            retained_count += 1;
            continue;
        }
        let body = tcx.optimized_mir(plan.def);
        match lower_body(tcx, plan.def, body) {
            Ok(ssa) => {
                lowered.push((plan.compile_id, ssa, plan.symbol, plan.record_key));
                derived_count += 1;
            }
            Err(reason) => refused.push(BodyRefusal {
                symbol: plan.symbol,
                reason,
            }),
        }
    }
    smelt_cas::session_clock::note("retention_walk", walk_started);
    let callees: std::collections::BTreeMap<u64, Body> = lowered
        .iter()
        .map(|(_, ssa, symbol, _)| (*symbol, ssa.clone()))
        .collect();
    let mut pass_counts = [0_u64; Pass::ORDER.len()];
    for (compile_id, mut ssa, symbol, key) in lowered {
        if tier == Tier::Release {
            run_pass_pipeline(&mut ssa, &callees, &mut pass_counts)?;
        }
        let ingot = emit(&ssa, &compile_id, tier, symbol, target, panic, producer)
            .map_err(|error| format!("the emit refused the body {symbol:#x}: {error}"))?;
        ingots.push((key, ingot));
    }
    for (pass, count) in Pass::ORDER.into_iter().zip(pass_counts) {
        smelt_cas::session_clock::note_count(pass_row(pass), count);
    }
    refused.sort_by_key(|body| body.symbol);
    refused.dedup_by_key(|body| body.symbol);
    Ok(CrateEmit {
        ingots: CrateIngots::new(ingots),
        refused,
        retained: retained_count,
        derived: derived_count,
    })
}

/// The session-clock row a pass's site count rides: the plugin's report
/// counts every pass in [`Pass::ORDER`] the same way, W88's constant
/// folding included.
const fn pass_row(pass: Pass) -> &'static str {
    match pass {
        Pass::Inline => "pass_inline",
        Pass::Mem2Reg => "pass_mem2reg",
        Pass::FoldConsts => "pass_fold_consts",
        Pass::Cse => "pass_cse",
        Pass::Licm => "pass_licm",
        Pass::Bce => "pass_bce",
    }
}

/// The §2.4.3 `-O2` pipeline over one lowered body: the six plan-named
/// passes in the plan's order ([`Pass::ORDER`]), then the SSA verifier's
/// clean bill. Each pass's site count accumulates into `counts` so the
/// session clock reports every pass alike.
///
/// # Errors
///
/// Returns the verifier's finding when a pass left the body unverifiable
/// — the crate falls back (§2.4.5), never silently wrong bytes.
fn run_pass_pipeline(
    body: &mut Body,
    callees: &std::collections::BTreeMap<u64, Body>,
    counts: &mut [u64; Pass::ORDER.len()],
) -> Result<(), String> {
    for (index, pass) in Pass::ORDER.into_iter().enumerate() {
        let sites = match pass {
            Pass::Inline => inline(body, callees),
            Pass::Mem2Reg => mem2reg(body),
            Pass::FoldConsts => fold_consts(body),
            Pass::Cse => cse(body),
            Pass::Licm => licm(body),
            Pass::Bce => bce(body),
        };
        counts[index] += u64::try_from(sites).unwrap_or(u64::MAX);
    }
    let violations = smelt_cas::verify(body);
    if violations.is_empty() {
        Ok(())
    } else {
        Err(format!(
            "the -O2 pass pipeline left the body unverifiable: {violations:?}"
        ))
    }
}

/// The stable symbol id of one body owner (§2.5.6 `symbol: u64`): the
/// first eight bytes of [`SYMBOL_LABEL`]-separated BLAKE3 over the
/// crate-qualified def path, so a cross-crate call names the same symbol
/// on both sides.
///
/// # Panics
///
/// Panics never in practice: the fold is a 32-byte key, and its first 8
/// bytes always exist — the `expect` guards the slicing arithmetic, not a
/// runtime condition.
#[must_use]
pub fn symbol_of(tcx: TyCtxt<'_>, def: rustc_span::def_id::DefId) -> u64 {
    // The path is crate-qualified on both sides of a cross-crate call:
    // `def_path_str` names a foreign def `liba::anchor` but a local one
    // `anchor`, so the crate name is prefixed uniformly before hashing.
    let qualified = if def.is_local() {
        format!("{}::{}", tcx.crate_name(def.krate), tcx.def_path_str(def))
    } else {
        tcx.def_path_str(def)
    };
    symbol_of_path(&qualified)
}

/// The stable symbol id of a crate-qualified def-path spelling (W121: the
/// fused derivation computes the path once for the selection record and
/// the symbol together).
#[must_use]
pub(crate) fn symbol_of_path(qualified: &str) -> u64 {
    let folded = Key::domain(SYMBOL_LABEL, &[qualified.as_bytes()]);
    let raw: [u8; 8] = folded
        .as_bytes()
        .first_chunk::<8>()
        .expect("a 32-byte key has an 8-byte prefix")
        .to_owned();
    u64::from_le_bytes(raw)
}

/// Lower one MIR body into Forge SSA (the D-04 v1 subset).
///
/// # Errors
///
/// Returns the first construct outside the subset, named so the §2.4.5
/// fallback records it honestly.
pub fn lower_body<'tcx>(
    tcx: TyCtxt<'tcx>,
    owner: rustc_span::def_id::LocalDefId,
    body: &'tcx mir::Body<'tcx>,
) -> Result<Body, String> {
    let typing = rustc_middle::ty::TypingEnv::non_body_analysis(tcx, owner);
    let mut lowering = Lowering::layout(tcx, typing, body)?;
    lowering.emit_all()?;
    let mut out = lowering.out;
    for (site, target) in lowering
        .data_relocs
        .iter()
        .map(|reloc| (reloc.code_off, reloc.target))
    {
        out.push_data_reloc(u64::from(site), target);
    }
    let _ = out.push_rodata(&lowering.rodata);
    Ok(out)
}

/// The one-line lowering state: which SSA handle currently holds each MIR
/// local. Forge handles are write-once, so every MIR assignment mints a
/// fresh handle and a read resolves through the latest one — the renaming
/// that makes MIR's mutable locals fit SSA. A join block whose
/// predecessors disagree on any handle records the φ-less gap as a
/// fallback reason.
struct Lowering<'tcx> {
    /// The session's context, for place types and drop-glue questions.
    tcx: TyCtxt<'tcx>,
    /// The owner's typing environment for the needs-drop check.
    typing: rustc_middle::ty::TypingEnv<'tcx>,
    /// The body being lowered (for place types).
    body: &'tcx mir::Body<'tcx>,
    /// Current handle per local; `_0` (the return place) starts absent
    /// until its first assignment.
    current: BTreeMap<mir::Local, u32>,
    /// The two SSA handles a W51 checked-op tuple names: the destination
    /// local of an `AddWithOverflow`/`SubWithOverflow`/`MulWithOverflow`
    /// assign maps to its (value, flag) handles — the `!(_N.1)` overflow
    /// assert and the `(_N.0)` value read resolve through this map (the
    /// shape the rustc 1.102 checked-op MIR emits: the tuple local is
    /// never re-read whole, its fields are read inline).
    tuple_parts: BTreeMap<(mir::Local, u8), u32>,
    /// The exit map of every emitted block, for the entry-map discipline.
    exits: BTreeMap<mir::BasicBlock, BTreeMap<mir::Local, u32>>,
    /// Predecessors per block, from every terminator's continuation.
    preds: BTreeMap<mir::BasicBlock, Vec<mir::BasicBlock>>,
    /// Locals live into each block (standard backward liveness over the
    /// MIR CFG): the join φ set is drawn from these so dead locals never
    /// occupy a home register.
    live_in: BTreeMap<mir::BasicBlock, BTreeSet<mir::Local>>,
    /// Locals assigned somewhere inside each natural loop, keyed by the
    /// loop header: only those need a φ at the header.
    loop_modified: BTreeMap<mir::BasicBlock, BTreeSet<mir::Local>>,
    /// The φ handles created at each join: (local, handle), sorted by
    /// local. Predecessor edges move into these handles.
    phis_of: BTreeMap<mir::BasicBlock, Vec<(mir::Local, u32)>>,
    /// Edge moves deferred to a predecessor not yet emitted (a loop back
    /// edge or an acyclic predecessor the layout reaches after the join).
    pending_moves: BTreeMap<mir::BasicBlock, Vec<(u32, mir::Local)>>,
    /// Instruction index of each emitted block's terminator insertion
    /// point, so a later join can insert edge moves before it.
    term_pos: BTreeMap<mir::BasicBlock, usize>,
    /// The first synthetic Forge block reserved for a multi-arm switch's
    /// comparison chain.
    switch_base: BTreeMap<mir::BasicBlock, u32>,
    /// Emission order: the DFS that places continuation targets
    /// immediately after their consumer and a `SwitchInt`'s otherwise
    /// branch on the fallthrough.
    order: Vec<mir::BasicBlock>,
    /// Forge block id per emitted MIR block.
    forge_of: BTreeMap<mir::BasicBlock, u32>,
    /// The Forge block the next instruction joins (a continuation chain
    /// shares one id).
    at: u32,
    /// The Forge body under construction.
    out: Body,
    /// The W53 panic edge's rodata: the stock message strings and the
    /// Location records the overflow edges materialize, appended to the
    /// body at the lower's end.
    rodata: Vec<u8>,
    /// The rodata-relative pointer patches (the Location record's file
    /// pointer).
    data_relocs: Vec<Reloc>,
    /// The synthesized panic block id per overflow-assert block (the W53
    /// branch-to-call's second block).
    panic_block_of: BTreeMap<mir::BasicBlock, u32>,
    /// The next unassigned Forge block id — the layout's fresh-id counter
    /// (the reserve bumps it past the synthesized panic block).
    id_count: u32,
}

/// The result of lowering one MIR block's terminator: whether control
/// continues into a successor block or this Forge block ended.
enum Step {
    /// The terminator consumed itself and `successor` receives control
    /// (a fallthrough, an explicit branch, or a consumed continuation).
    Continue(mir::BasicBlock),
    /// The block ended with a terminator that names no successor.
    End,
}

impl<'tcx> Lowering<'tcx> {
    /// Pre-pass: argument audit, predecessor table, and the emission
    /// order (the DFS that makes continuations contiguous and a switch's
    /// otherwise branch the physical fallthrough).
    fn layout(
        tcx: TyCtxt<'tcx>,
        typing: rustc_middle::ty::TypingEnv<'tcx>,
        body: &'tcx mir::Body<'tcx>,
    ) -> Result<Self, String> {
        if body.arg_count > MAX_ARGS {
            return Err(format!(
                "{} arriving arguments, the mini-ABI reserves two call-argument registers \
                 (the subset grows by explicit sub-orders)",
                body.arg_count
            ));
        }
        for index in 1..=body.arg_count {
            let local = mir::Local::from_usize(index);
            let ty = body.local_decls[local].ty;
            if !is_one_word_ty(ty, tcx, typing) {
                return Err(format!(
                    "argument {index} has type `{ty}`, outside the one-word values the \
                     mini-ABI arrives (the D-04 v9 slice admits scalar words up to 64 bits \
                     and thin pointers)"
                ));
            }
        }
        // The audit passed, so the count fits two arguments — and the
        // Forge body's arity field takes it verbatim; a conversion miss is
        // an honest error, never a clamped arity.
        let arity = u32::try_from(body.arg_count).map_err(|_| {
            "the argument count does not fit the Forge body's arity field".to_owned()
        })?;
        let mut preds: BTreeMap<mir::BasicBlock, Vec<mir::BasicBlock>> = BTreeMap::new();
        for (block, data) in body.basic_blocks.iter_enumerated() {
            for successor in successors(&data.terminator.kind) {
                preds.entry(successor).or_default().push(block);
            }
        }
        for list in preds.values_mut() {
            list.sort_unstable();
            list.dedup();
        }
        let live_in = compute_live_in(body);
        let loop_modified = compute_loop_modified(body, &preds);
        let mut lowering = Self {
            tcx,
            typing,
            body,
            current: BTreeMap::new(),
            tuple_parts: BTreeMap::new(),
            exits: BTreeMap::new(),
            preds,
            live_in,
            loop_modified,
            phis_of: BTreeMap::new(),
            pending_moves: BTreeMap::new(),
            term_pos: BTreeMap::new(),
            switch_base: BTreeMap::new(),
            order: Vec::new(),
            forge_of: BTreeMap::new(),
            at: 0,
            out: Body::new(arity),
            rodata: Vec::new(),
            data_relocs: Vec::new(),
            panic_block_of: BTreeMap::new(),
            id_count: 0,
        };
        // Incoming arguments are the SSA handles 0..arity.
        for index in 0..body.arg_count {
            lowering.current.insert(
                mir::Local::from_usize(index + 1),
                u32::try_from(index).unwrap_or(0),
            );
        }
        lowering.visit(mir::START_BLOCK);
        // Totality: every remaining block (none after rustc's cleanup,
        // but the walk stays total) emits in index order.
        for index in 0..body.basic_blocks.len() {
            lowering.visit(mir::BasicBlock::from_usize(index));
        }
        lowering.canonicalize_args()?;
        Ok(lowering)
    }

    /// Visit one block in the layout DFS: record the emission order and
    /// assign Forge block ids — a consumed continuation shares its
    /// consumer's id, every other block starts the next one.
    fn visit(&mut self, block: mir::BasicBlock) {
        if self.order.contains(&block) {
            return;
        }
        let extra = self.switch_extra(block);
        let shared = self
            .order
            .last()
            .is_some_and(|previous| self.continues(*previous, block));
        if shared {
            let at = self.at;
            self.order.push(block);
            self.forge_of.insert(block, at);
            // An overflow assert can share its predecessor's block (the
            // trap shape's continuation); the W53 panic edge still needs
            // its synthesized block after the SHARED id.
            self.reserve_panic_block(block);
            if extra > 0 {
                let base = self.id_count;
                self.id_count += extra;
                self.switch_base.insert(block, base);
            }
        } else {
            let fresh = self.id_count;
            self.id_count += 1;
            self.order.push(block);
            self.forge_of.insert(block, fresh);
            self.at = fresh;
            self.reserve_panic_block(block);
            if extra > 0 {
                let base = self.id_count;
                self.id_count += extra;
                self.switch_base.insert(block, base);
            }
        }
        // The DFS branches: a continuation target is consumed in place
        // (contiguity); a switch's otherwise branch is placed on the
        // fallthrough, its targets anywhere after.
        if let Some(successor) = self.continuation(block)
            && !self.order.contains(&successor)
        {
            self.visit(successor);
            return;
        }
        if let mir::TerminatorKind::SwitchInt { targets, .. } = &self.body[block].terminator.kind {
            let otherwise = targets.otherwise();
            if !self.order.contains(&otherwise) {
                self.visit(otherwise);
            }
            for (_, target) in targets.iter() {
                if !self.order.contains(&target) {
                    self.visit(target);
                }
            }
        }
    }

    /// The extra synthetic Forge blocks a multi-arm switch needs: its
    /// first comparison lives in the switch block, every later arm's
    /// comparison in one reserved block after it.
    fn switch_extra(&self, block: mir::BasicBlock) -> u32 {
        let mir::TerminatorKind::SwitchInt { targets, .. } = &self.body[block].terminator.kind
        else {
            return 0;
        };
        let arms = targets.iter().count();
        u32::try_from(arms.saturating_sub(1)).unwrap_or(0)
    }

    /// The W53 synthesized panic block for an overflow-assert block: its
    /// id slots immediately after the block's own (the emission order's
    /// ascending-id discipline — the panic block's instructions sit
    /// between the branch and the successor's).
    fn reserve_panic_block(&mut self, block: mir::BasicBlock) {
        if self.panic_block_of.contains_key(&block) {
            return;
        }
        // The W56 shift shape asserts the IN-RANGE condition itself
        // (expected=true — the assert continues on its presence), so the
        // reservation no longer pins the W51 polarity: any Overflow
        // assert's panic block synthesizes the W53 branch-to-call. The
        // W57 div/rem zero edges ride the same reservation (their own
        // kinds — the polarity stays the W51 `expected = false` shape).
        if let mir::TerminatorKind::Assert { msg, .. } = &self.body[block].terminator.kind
            && is_w53_panic_edge(msg)
        {
            let panic_id = self.id_count;
            self.id_count += 1;
            self.panic_block_of.insert(block, panic_id);
        }
    }

    /// Whether `block`'s terminator continues into `successor` as a
    /// consumed continuation: `successor`'s only predecessor is `block`
    /// and the terminator hands control straight over (a `Goto`, a
    /// non-diverging `Call` target, an `Assert`'s success path). The W53
    /// overflow assert hands control to its successor only through the
    /// panic edge's branch — the successor is a join, never a consumed
    /// continuation.
    fn continues(&self, block: mir::BasicBlock, successor: mir::BasicBlock) -> bool {
        self.continuation(block)
            .is_some_and(|target| target == successor)
            && self
                .preds
                .get(&successor)
                .is_some_and(|list| list.len() == 1 && list[0] == block)
    }

    /// The block `block`'s terminator hands control to without a Forge
    /// terminator: `Goto`, a `Call`'s target, an `Assert`'s success
    /// target.
    fn continuation(&self, block: mir::BasicBlock) -> Option<mir::BasicBlock> {
        match &self.body[block].terminator.kind {
            mir::TerminatorKind::Goto { target, .. }
            | mir::TerminatorKind::Call {
                target: Some(target),
                ..
            } => Some(*target),
            mir::TerminatorKind::Assert { msg, target, .. } => {
                if is_w53_panic_edge(msg) {
                    // The W53 panic edge: the successor joins from the
                    // branch (the clean path) and the unreachable
                    // structural join — a fresh block, never a shared one.
                    None
                } else {
                    // The bounds-check trap falls through to its target
                    // (the W51/W16 Check shape).
                    Some(*target)
                }
            }
            _ => None,
        }
    }

    /// Canonicalize each arriving scalar argument into its type's 64-bit
    /// word representation: unsigned values zero-extend, signed values
    /// sign-extend, bool/char mask their width. The prelude lands in the
    /// entry block before any statement, so every read sees a canonical
    /// word (and the cast slice can rely on its operands' bit patterns).
    fn canonicalize_args(&mut self) -> Result<(), String> {
        for index in 0..self.body.arg_count {
            let local = mir::Local::from_usize(index + 1);
            let ty = self.body.local_decls[local].ty;
            let Some((bits, signed)) = scalar_bits(ty) else {
                continue;
            };
            if bits == 64 {
                continue;
            }
            let handle = self.read(local)?;
            let canonical = self.canonicalize(0, handle, bits, signed);
            self.current.insert(local, canonical);
        }
        Ok(())
    }

    /// Canonicalize `handle` as a `bits`-wide scalar of the given
    /// signedness: unsigned values mask to their width, signed values
    /// sign-extend through the W123 `Sar` op. A 64-bit scalar is already
    /// canonical and returns unchanged.
    fn canonicalize(&mut self, block: u32, handle: u32, bits: u32, signed: bool) -> u32 {
        if bits == 64 {
            return handle;
        }
        if !signed {
            let mask = (1_u64 << bits) - 1;
            let mask_const = self.out.push(Inst::const_(block, mask));
            return self.out.push(Inst::and(block, handle, mask_const));
        }
        let shift = 64 - bits;
        let shift_const = self.out.push(Inst::const_(block, u64::from(shift)));
        let shifted = self.out.push(Inst::shl(block, handle, shift_const));
        self.out.push(Inst::sar(block, shifted, shift_const))
    }

    /// Emit every block in layout order.
    fn emit_all(&mut self) -> Result<(), String> {
        for index in 0..self.order.len() {
            let block = self.order[index];
            self.at = *self
                .forge_of
                .get(&block)
                .ok_or_else(|| "the layout missed a block".to_owned())?;
            let merged = index > 0 && self.continues(self.order[index - 1], block);
            if merged {
                // The continuation chain flows: the entry map is the
                // consumer's exit, already in `current`.
            } else {
                self.enter(block)?;
            }
            // A switch's zero-target branch falls through into the
            // otherwise branch: the layout DFS must have placed it next.
            if let mir::TerminatorKind::SwitchInt { targets, .. } =
                &self.body[block].terminator.kind
                && self.order.get(index + 1) != Some(&targets.otherwise())
            {
                return Err(
                    "a switch whose otherwise branch cannot sit on the physical fallthrough \
                     is outside the v1 emitter (the subset grows by explicit sub-orders)"
                        .to_owned(),
                );
            }
            let step = self.emit_block(block)?;
            self.exits.insert(block, self.current.clone());
            if let Step::Continue(successor) = step {
                // Fall through only into the consumed continuation that
                // follows immediately; every other successor is named by
                // an explicit branch (a Forge block must end at its
                // terminator).
                let flows = self.order.get(index + 1) == Some(&successor)
                    && self.continues(block, successor);
                if !flows {
                    let target = *self
                        .forge_of
                        .get(&successor)
                        .ok_or_else(|| "the layout missed a successor".to_owned())?;
                    self.out.push(Inst::br(self.at, target));
                }
            }
        }
        Ok(())
    }

    /// The entry-map discipline at a fresh (non-continuation) block:
    /// a single predecessor's exit flows in; a join (a diamond, a switch
    /// merge, or a loop header) mints a φ handle for every live-in local
    /// whose incoming values differ, and every incoming edge carries an
    /// explicit move into the φ handle. A predecessor emitted later (a
    /// loop back edge or an out-of-order diamond arm) has its move
    /// deferred until its block emits.
    fn enter(&mut self, block: mir::BasicBlock) -> Result<(), String> {
        let Some(list) = self.preds.get(&block).cloned() else {
            return Ok(());
        };
        if list.is_empty() {
            return Ok(());
        }
        if list.len() == 1
            && let Some(exit) = self.exits.get(&list[0])
        {
            self.current = exit.clone();
            return Ok(());
        }
        let live_in = self.live_in.get(&block).cloned().unwrap_or_default();
        let known: Vec<(mir::BasicBlock, BTreeMap<mir::Local, u32>)> = list
            .iter()
            .filter_map(|predecessor| {
                self.exits
                    .get(predecessor)
                    .map(|exit| (*predecessor, exit.clone()))
            })
            .collect();
        if known.is_empty() {
            return Ok(());
        }
        let loop_header = self.loop_modified.contains_key(&block);
        let mut phi_locals: BTreeSet<mir::Local> = BTreeSet::new();
        if known.len() == list.len() {
            for local in &live_in {
                let first = known[0].1.get(local).copied();
                if known[1..]
                    .iter()
                    .any(|(_, map)| map.get(local).copied() != first)
                {
                    phi_locals.insert(*local);
                }
            }
        } else if loop_header {
            let modified = self.loop_modified.get(&block).cloned().unwrap_or_default();
            for local in &live_in {
                if modified.contains(local) && known.iter().any(|(_, map)| map.contains_key(local))
                {
                    phi_locals.insert(*local);
                }
            }
        } else {
            for local in &live_in {
                if known.iter().any(|(_, map)| map.contains_key(local)) {
                    phi_locals.insert(*local);
                }
            }
        }
        let mut phis: Vec<(mir::Local, u32)> = Vec::with_capacity(phi_locals.len());
        for local in phi_locals {
            let handle = self.out.push(Inst::phi(self.at));
            phis.push((local, handle));
        }
        if !phis.is_empty() {
            self.phis_of.insert(block, phis.clone());
        }
        let mut current = known[0].1.clone();
        for &(local, handle) in &phis {
            current.insert(local, handle);
        }
        for local in &live_in {
            if !current.contains_key(local)
                && let Some(handle) = known.iter().find_map(|(_, map)| map.get(local).copied())
            {
                current.insert(*local, handle);
            }
        }
        for predecessor in &list {
            if let Some((_, exit)) = known.iter().find(|(p, _)| p == predecessor) {
                let mut moves: Vec<(u32, u32)> = Vec::with_capacity(phis.len());
                for &(local, phi) in &phis {
                    let incoming = exit.get(&local).copied().ok_or_else(|| {
                        format!(
                            "a join reads local {local:?} with no value on predecessor \
                             {predecessor:?} (the subset grows by explicit sub-orders)"
                        )
                    })?;
                    moves.push((phi, incoming));
                }
                if !moves.is_empty() {
                    self.insert_phi_moves(*predecessor, &moves)?;
                }
            } else {
                let pending = self.pending_moves.entry(*predecessor).or_default();
                for &(local, phi) in &phis {
                    pending.push((phi, local));
                }
            }
        }
        self.current = current;
        Ok(())
    }

    /// Insert `moves` before `predecessor`'s terminator, keeping every
    /// recorded terminator position past the insertion point current.
    fn insert_phi_moves(
        &mut self,
        predecessor: mir::BasicBlock,
        moves: &[(u32, u32)],
    ) -> Result<(), String> {
        let Some(&at) = self.term_pos.get(&predecessor) else {
            return Err(
                "a value join reached a predecessor with no recorded terminator".to_owned(),
            );
        };
        let block_id = *self
            .forge_of
            .get(&predecessor)
            .ok_or_else(|| "the layout missed a predecessor block".to_owned())?;
        for (offset, &(phi, incoming)) in moves.iter().enumerate() {
            self.out
                .insert_raw(at + offset, Inst::phi_move(block_id, phi, incoming));
        }
        let count = moves.len();
        for position in self.term_pos.values_mut() {
            if *position >= at {
                *position += count;
            }
        }
        self.term_pos.insert(predecessor, at + count);
        Ok(())
    }

    /// Emit one MIR block: its statements, the edge moves into any
    /// successor φ, then its terminator.
    fn emit_block(&mut self, block: mir::BasicBlock) -> Result<Step, String> {
        let data = &self.body[block];
        for statement in &data.statements {
            self.emit_statement(statement)?;
        }
        let mut moves: Vec<(u32, u32)> = Vec::new();
        if let Some(pending) = self.pending_moves.remove(&block) {
            for (phi, local) in pending {
                let incoming = self.current.get(&local).copied().ok_or_else(|| {
                    format!(
                        "a value join reads local {local:?} with no value on the edge \
                         from {block:?}"
                    )
                })?;
                moves.push((phi, incoming));
            }
        }
        for successor in successors(&data.terminator.kind) {
            if let Some(phis) = self.phis_of.get(&successor) {
                for &(local, phi) in phis {
                    let incoming = self.current.get(&local).copied().ok_or_else(|| {
                        format!(
                            "a loop back edge reads local {local:?} with no value at \
                             {block:?}"
                        )
                    })?;
                    moves.push((phi, incoming));
                }
            }
        }
        moves.sort_unstable();
        moves.dedup();
        for (phi, incoming) in moves {
            self.out.push(Inst::phi_move(self.at, phi, incoming));
        }
        let before = self.out.insts().len();
        let span = data.terminator.source_info.span;
        let step = self.emit_terminator(block, &data.terminator.kind, span)?;
        let position = if matches!(step, Step::End) {
            before
        } else {
            self.out.insts().len()
        };
        self.term_pos.insert(block, position);
        Ok(step)
    }

    /// The stock overflow-panic message class for one checked op — the
    /// exact static strings `core::panicking` prints (the differential's
    /// fidelity clause rides them). The MIR assert's own message formats
    /// the operands — "attempt to compute ... which would overflow" — the
    /// RUNTIME class is the static string below, the same
    /// MIR-vs-runtime divergence the W56 shifts documented.
    fn overflow_message(op: mir::BinOp) -> Result<&'static str, String> {
        match op {
            mir::BinOp::Add => Ok("attempt to add with overflow"),
            mir::BinOp::Sub => Ok("attempt to subtract with overflow"),
            mir::BinOp::Mul => Ok("attempt to multiply with overflow"),
            mir::BinOp::Shl => Ok("attempt to shift left with overflow"),
            mir::BinOp::Shr => Ok("attempt to shift right with overflow"),
            // The W57 signed division and remainder — the MIN / -1 edge's
            // stock classes (the zero divisor's classes ride the
            // DivisionByZero/RemainderByZero kinds separately).
            mir::BinOp::Div => Ok("attempt to divide with overflow"),
            mir::BinOp::Rem => Ok("attempt to calculate the remainder with overflow"),
            other => Err(format!(
                "the checked op `{other:?}` carries no stock message class (the W53 edge lowers add/sub/mul)"
            )),
        }
    }

    /// Append the message bytes to the body's rodata; returns the offset
    /// and the length the call carries.
    fn push_message_rodata(&mut self, message: &'static str) -> (u64, u64) {
        let offset = self.out.push_rodata(message.as_bytes());
        (offset, u64::try_from(message.len()).unwrap_or(0))
    }

    /// Append the Location record the stock panic prints: the file bytes
    /// (NUL-padded), then the 24-byte record — the file pointer (patched
    /// at link time through the `DataPtr` relocation), the file length, the
    /// line, and the 1-based column of the assert's own span. The layout
    /// mirrors stock rustc's `.data.rel.ro` record byte for byte.
    fn push_location_rodata(&mut self, span: rustc_span::Span) -> u64 {
        let loc = self.tcx.sess.source_map().lookup_char_pos(span.lo());
        let file = loc
            .file
            .name
            .display(rustc_span::RemapPathScopeComponents::DOCUMENTATION)
            .to_string();
        self.out.align_rodata();
        let file_off = self.out.push_rodata(file.as_bytes());
        self.out.push_rodata(&[0_u8]); // the NUL stock's .asciz carries
        self.out.align_rodata();
        let record_off = self.out.push_rodata(&0_u64.to_le_bytes());
        self.out
            .push_rodata(&u64::try_from(file.len()).unwrap_or(0).to_le_bytes());
        self.out
            .push_rodata(&u32::try_from(loc.line).unwrap_or(0).to_le_bytes());
        self.out
            .push_rodata(&u32::try_from(loc.col.0 + 1).unwrap_or(0).to_le_bytes());
        self.data_relocs.push(Reloc::new(
            u32::try_from(record_off).unwrap_or(u32::MAX),
            RelocKind::DataPtr,
            file_off,
        ));
        record_off
    }

    /// Emit one MIR statement (§2.4.3's input subset; the bookkeeping
    /// kinds are no-ops, everything else outside the subset errors).
    fn emit_statement(&mut self, statement: &mir::Statement<'tcx>) -> Result<(), String> {
        use rustc_middle::mir::{BinOp, StatementKind};
        match &statement.kind {
            StatementKind::Assign(assign) => {
                let (place, rvalue) = (&assign.0, &assign.1);
                if let mir::Rvalue::BinaryOp(
                    op @ (BinOp::AddWithOverflow | BinOp::SubWithOverflow | BinOp::MulWithOverflow),
                    pair,
                ) = rvalue
                {
                    // The W51 two-result path: the tuple's value and flag
                    // handles mint here, the destination must stay a bare
                    // local (the v1 assign rule), and the fields read
                    // through `tuple_parts` below.
                    self.emit_checked_binary(place, *op, pair)?;
                } else {
                    let handle = self.emit_rvalue(rvalue)?;
                    self.define(place, handle)?;
                }
            }
            StatementKind::StorageLive(_)
            | StatementKind::StorageDead(_)
            | StatementKind::Nop
            | StatementKind::FakeRead(_)
            | StatementKind::PlaceMention(_)
            | StatementKind::AscribeUserType(_, _)
            | StatementKind::Coverage(_)
            | StatementKind::ConstEvalCounter
            | StatementKind::BackwardIncompatibleDropHint { .. } => {}
            StatementKind::Intrinsic(intrinsic) => match &**intrinsic {
                mir::NonDivergingIntrinsic::Assume(_) => {}
                mir::NonDivergingIntrinsic::CopyNonOverlapping(_) => {
                    return Err(
                        "`copy_nonoverlapping` intrinsics are outside the D-04 v1 subset"
                            .to_owned(),
                    );
                }
            },
            StatementKind::SetDiscriminant { .. } => {
                return Err("enum discriminant writes are outside the D-04 v1 subset".to_owned());
            }
        }
        Ok(())
    }

    /// Mint the fresh handle a MIR assignment defines. Only bare locals
    /// are assignable in the v1 subset; projections record a fallback
    /// reason (the core has no address arithmetic for fields or indices).
    fn define(&mut self, place: &mir::Place<'_>, handle: u32) -> Result<(), String> {
        if !place.projection.is_empty() {
            return Err(
                "a projected assignment destination is outside the D-04 v1 subset: the core \
                 encodes bare locals and one indirection"
                    .to_owned(),
            );
        }
        self.current.insert(place.local, handle);
        Ok(())
    }

    /// Emit one rvalue, returning the handle that holds its value.
    fn emit_rvalue(&mut self, rvalue: &mir::Rvalue<'tcx>) -> Result<u32, String> {
        use rustc_middle::mir::{BinOp, Rvalue};
        match rvalue {
            Rvalue::Use(operand, _retag) => self.emit_operand(operand),
            Rvalue::BinaryOp(BinOp::Add, pair) => self.emit_binary(pair, Op::Add),
            Rvalue::BinaryOp(BinOp::Sub, pair) => self.emit_binary(pair, Op::Sub),
            Rvalue::BinaryOp(BinOp::Mul, pair) => self.emit_binary(pair, Op::Mul),
            Rvalue::BinaryOp(BinOp::BitXor, pair) => self.emit_binary(pair, Op::Xor),
            Rvalue::BinaryOp(BinOp::BitAnd, pair) => self.emit_binary(pair, Op::And),
            Rvalue::BinaryOp(BinOp::BitOr, pair) => self.emit_binary(pair, Op::Or),
            Rvalue::BinaryOp(BinOp::Shl, pair) => self.emit_binary(pair, Op::Shl),
            Rvalue::BinaryOp(BinOp::Shr, pair) => self.emit_binary(pair, Op::Shr),
            // The W57 signed word division and remainder: the machine op
            // rides the fresh-dst IDIV form (the x86-64 fixed-register
            // marshaling, the `AArch64` SDIV/MSUB), and BOTH panic edges
            // (the zero divisor, the MIN / -1 overflow) branch to the W53
            // panic path before the op ever runs.
            Rvalue::BinaryOp(BinOp::Div, pair) => self.emit_binary(pair, Op::Div),
            Rvalue::BinaryOp(BinOp::Rem, pair) => self.emit_binary(pair, Op::Rem),
            Rvalue::BinaryOp(BinOp::Lt, pair) => self.emit_binary(pair, Op::CmpLt),
            Rvalue::BinaryOp(BinOp::Eq, pair) => self.emit_binary(pair, Op::CmpEq),
            Rvalue::BinaryOp(BinOp::Ne, pair) => self.emit_binary(pair, Op::CmpNe),
            Rvalue::BinaryOp(BinOp::Le, pair) => self.emit_binary(pair, Op::CmpLe),
            Rvalue::BinaryOp(BinOp::Gt, pair) => self.emit_binary(pair, Op::CmpGt),
            Rvalue::BinaryOp(BinOp::Ge, pair) => self.emit_binary(pair, Op::CmpGe),
            // The checked ops mint their tuple handles through the
            // statement path (the only shape rustc emits them in — a
            // tuple-valued rvalue cannot feed an operand, so this arm
            // answers honestly for any other context).
            Rvalue::BinaryOp(
                op @ (BinOp::AddWithOverflow | BinOp::SubWithOverflow | BinOp::MulWithOverflow),
                _,
            ) => Err(format!(
                "the checked op `{op:?}` outside an assignment to a bare local is outside \
                     the D-04 v2 subset: the tuple's value and flag handles mint at the \
                     destination assign"
            )),
            Rvalue::BinaryOp(op, _) => Err(format!(
                "the binary op `{op:?}` is outside the D-04 v8 subset: the core encodes \
                 Add/Sub/Mul/Xor/And/Or/Shl/Shr and the comparison set \
                 Lt/Le/Gt/Ge/Eq/Ne, plus the signed Div/Rem with their zero/overflow \
                 edges (more arithmetic grows by explicit sub-orders)"
            )),
            Rvalue::UnaryOp(mir::UnOp::Neg, operand) => {
                // The W65 unary negation lowers through the existing Sub:
                // `dst = 0 - a` (two's complement, so `-i64::MIN` wraps to
                // itself; the MIR negate-overflow assert guards the edge).
                let ty = operand.ty(self.body, self.tcx);
                if !is_64bit_int(ty) {
                    return Err(format!(
                        "the unary negation on `{ty}` is outside the D-04 v9 width slice: \
                         the core's word negation is 64-bit"
                    ));
                }
                let value = self.emit_operand(operand)?;
                let zero = self.out.push(Inst::const_(self.at, 0));
                Ok(self.out.push(Inst::sub(self.at, zero, value)))
            }
            Rvalue::UnaryOp(mir::UnOp::Not, operand) => {
                // The W81 bitwise NOT: the MIR `Not` unary on an integer
                // word lowers to the core's pure `Op::Not`. The bool `!`
                // also arrives as `Not` but is a 0/1 inversion, not the
                // word complement, so it stays refused. The W123 cast slice
                // canonicalizes a narrow integer's bitwise complement back
                // into its width's word representation.
                let ty = operand.ty(self.body, self.tcx);
                if !is_word_ty(ty) || matches!(ty.kind(), rustc_middle::ty::TyKind::Bool) {
                    return Err(
                        "the bool or non-word unary op `Not` is outside the D-04 v8 subset: \
                         the core's Not is a word bitwise inversion, not the bool negation"
                            .to_owned(),
                    );
                }
                let value = self.emit_operand(operand)?;
                let inverted = self.out.push(Inst::not(self.at, value));
                if let Some((bits, signed)) = scalar_bits(ty) {
                    Ok(self.canonicalize(self.at, inverted, bits, signed))
                } else {
                    Ok(inverted)
                }
            }
            Rvalue::UnaryOp(op, _) => Err(format!(
                "the unary op `{op:?}` is outside the D-04 v8 subset: only integer \
                 negation (`-a`) and integer bitwise not (`!a`) cover"
            )),
            Rvalue::Cast(kind, operand, ty) => self.emit_cast(*kind, operand, *ty),
            other => Err(format!(
                "the rvalue `{other:?}` is outside the D-04 v1 subset"
            )),
        }
    }

    /// Emit one MIR cast (the W123 D-04 v9 sub-order). Integer/char/bool
    /// casts canonicalize the source word to the destination width and
    /// signedness (mask for unsigned, `Shl`+`Sar` for signed); thin-pointer
    /// and pointer-integer casts are word identities (with the integer
    /// side canonicalized when it is narrow). Fat-pointer coercions,
    /// floats, 128-bit scalars, and transmutes stay refused.
    fn emit_cast(
        &mut self,
        kind: mir::CastKind,
        operand: &mir::Operand<'tcx>,
        dest_ty: rustc_middle::ty::Ty<'tcx>,
    ) -> Result<u32, String> {
        use rustc_middle::mir::CastKind;
        let source_ty = operand.ty(self.body, self.tcx);
        let value = self.emit_operand(operand)?;
        match kind {
            CastKind::IntToInt => {
                if scalar_bits(source_ty).is_none() {
                    return Err(format!(
                        "the cast source `{source_ty}` is outside the D-04 v9 cast slice: \
                         only integer, bool, and char scalars up to 64 bits encode"
                    ));
                }
                let Some((bits, signed)) = scalar_bits(dest_ty) else {
                    return Err(format!(
                        "the cast target `{dest_ty}` is outside the D-04 v9 cast slice: \
                         only integer, bool, and char scalars up to 64 bits encode"
                    ));
                };
                Ok(self.canonicalize(self.at, value, bits, signed))
            }
            CastKind::PtrToPtr | CastKind::FnPtrToPtr | CastKind::Subtype => {
                if !is_one_word_ty(source_ty, self.tcx, self.typing)
                    || !is_one_word_ty(dest_ty, self.tcx, self.typing)
                {
                    return Err(format!(
                        "the cast `{source_ty}` to `{dest_ty}` is outside the D-04 v9 \
                         cast slice: only one-word pointers and scalars encode"
                    ));
                }
                Ok(value)
            }
            CastKind::PointerExposeProvenance | CastKind::PointerWithExposedProvenance => {
                if !is_one_word_ty(source_ty, self.tcx, self.typing)
                    || !is_one_word_ty(dest_ty, self.tcx, self.typing)
                {
                    return Err(format!(
                        "the pointer-integer cast `{source_ty}` to `{dest_ty}` is outside \
                         the D-04 v9 cast slice: only one-word values encode"
                    ));
                }
                if let Some((bits, signed)) = scalar_bits(dest_ty) {
                    Ok(self.canonicalize(self.at, value, bits, signed))
                } else {
                    Ok(value)
                }
            }
            other => Err(format!(
                "the cast `{other:?}` is outside the D-04 v9 subset: only integer/char/bool \
                 word casts and thin-pointer casts encode"
            )),
        }
    }

    /// Emit a two-operand arithmetic op; both operands must be word
    /// values (the core's ops are 64-bit).
    fn emit_binary(
        &mut self,
        pair: &(mir::Operand<'tcx>, mir::Operand<'tcx>),
        op: Op,
    ) -> Result<u32, String> {
        let ty = pair.0.ty(self.body, self.tcx);
        if matches!(op, Op::Div | Op::Rem | Op::Shl | Op::Shr) && !is_64bit_int(ty) {
            return Err(format!(
                "the arithmetic op `{op:?}` on `{ty}` is outside the D-04 v9 width \
                 slice: division and shifts encode the 64-bit word only"
            ));
        }
        if matches!(op, Op::Add | Op::Sub | Op::Mul) && scalar_bits(ty).is_none() {
            return Err(format!(
                "the arithmetic op `{op:?}` on `{ty}` is outside the D-04 v9 width slice: \
                 only integer scalars up to 64 bits encode"
            ));
        }
        let left = self.emit_operand(&pair.0)?;
        let right = self.emit_operand(&pair.1)?;
        let inst = match op {
            Op::Add => Inst::add(self.at, left, right),
            Op::Sub => Inst::sub(self.at, left, right),
            Op::Mul => Inst::mul(self.at, left, right),
            Op::Xor => Inst::xor(self.at, left, right),
            Op::And => Inst::and(self.at, left, right),
            Op::Or => Inst::or(self.at, left, right),
            Op::Shl => Inst::shl(self.at, left, right),
            Op::Shr => Inst::shr(self.at, left, right),
            Op::Div => Inst::div(self.at, left, right),
            Op::Rem => Inst::rem(self.at, left, right),
            Op::CmpLt => Inst::cmp_lt(self.at, left, right),
            Op::CmpEq => Inst::cmp_eq(self.at, left, right),
            Op::CmpNe => Inst::cmp_ne(self.at, left, right),
            Op::CmpLe => Inst::cmp_le(self.at, left, right),
            Op::CmpGt => Inst::cmp_gt(self.at, left, right),
            Op::CmpGe => Inst::cmp_ge(self.at, left, right),
            _ => return Err("the op is not a Forge binary op".to_owned()),
        };
        let result = self.out.push(inst);
        if matches!(op, Op::Add | Op::Sub | Op::Mul)
            && let Some((bits, signed)) = scalar_bits(ty)
            && bits < 64
        {
            return Ok(self.canonicalize(self.at, result, bits, signed));
        }
        Ok(result)
    }

    /// Emit one W51 checked-op assign: the MIR `AddWithOverflow` family
    /// names a `(T, bool)` tuple — the wrapping value and the overflow
    /// flag — and rustc 1.102's shape reads the fields inline
    /// (`!move (_N.1: bool)` in the assert, `move (_N.0: T)` at the value
    /// use). The lowering mints BOTH handles at the assign: the value via
    /// the unchecked word op (the same machine word the checked tuple's
    /// `.0` carries) and the flag via the core's new `AddOv`/`SubOv`/
    /// `MulOv` op (the machine's overflow condition folded into a 0/1
    /// word). The destination must be a bare local — the v1 assign rule.
    fn emit_checked_binary(
        &mut self,
        place: &mir::Place<'tcx>,
        op: rustc_middle::mir::BinOp,
        pair: &(mir::Operand<'tcx>, mir::Operand<'tcx>),
    ) -> Result<(), String> {
        use rustc_middle::mir::BinOp;
        if !place.projection.is_empty() {
            return Err(format!(
                "the checked-op destination `{place:?}` is projected, outside the D-04 v2 \
                 subset: the tuple mints its handles at a bare local"
            ));
        }
        let ty = pair.0.ty(self.body, self.tcx);
        let Some((bits, signed)) = scalar_bits(ty) else {
            return Err(format!(
                "the checked arithmetic `{op:?}` on `{ty}` is outside the D-04 v9 width \
                 slice: only integer scalars up to 64 bits encode"
            ));
        };
        let left = self.emit_operand(&pair.0)?;
        let right = self.emit_operand(&pair.1)?;
        let (value, flag) = if bits == 64 {
            let (value_inst, flag_inst) = match op {
                BinOp::AddWithOverflow => (
                    Inst::add(self.at, left, right),
                    Inst::add_ov(self.at, left, right),
                ),
                BinOp::SubWithOverflow => (
                    Inst::sub(self.at, left, right),
                    Inst::sub_ov(self.at, left, right),
                ),
                BinOp::MulWithOverflow => (
                    Inst::mul(self.at, left, right),
                    Inst::mul_ov(self.at, left, right),
                ),
                _ => return Err("the op is not a Forge checked binary op".to_owned()),
            };
            let raw = self.out.push(value_inst);
            let flag = self.out.push(flag_inst);
            (raw, flag)
        } else {
            // Narrow scalars: the canonical operands' exact result fits
            // the 64-bit word (widths up to 32), so the wrapping value is
            // its canonicalization and the overflow flag is simply
            // whether that canonicalization changed the exact result.
            let value_inst = match op {
                BinOp::AddWithOverflow => Inst::add(self.at, left, right),
                BinOp::SubWithOverflow => Inst::sub(self.at, left, right),
                BinOp::MulWithOverflow => Inst::mul(self.at, left, right),
                _ => return Err("the op is not a Forge checked binary op".to_owned()),
            };
            let raw = self.out.push(value_inst);
            let value = self.canonicalize(self.at, raw, bits, signed);
            let flag = self.out.push(Inst::cmp_ne(self.at, raw, value));
            (value, flag)
        };
        let local = place.local;
        self.tuple_parts.insert((local, 0), value);
        self.tuple_parts.insert((local, 1), flag);
        self.current.insert(local, value);
        Ok(())
    }

    /// Emit one operand: a bare local reads its current handle; one
    /// `Deref` projection is the core's [`Op::Load`] when the pointee is
    /// a word; a scalar constant materializes as a [`Op::Const`] word.
    fn emit_operand(&mut self, operand: &mir::Operand<'tcx>) -> Result<u32, String> {
        use rustc_middle::mir::{Operand, ProjectionElem};
        match operand {
            Operand::Copy(place) | Operand::Move(place) => {
                if place.projection.is_empty() {
                    return self.read(place.local);
                }
                if place.projection.len() == 1
                    && matches!(place.projection[0], ProjectionElem::Deref)
                {
                    let pointer = self.read(place.local)?;
                    let ty = place.ty(self.body, self.tcx).ty;
                    if !is_word_ty(ty) {
                        return Err(format!(
                            "a load of type `{ty}` is outside the D-04 v1 subset: the core \
                             encodes one 64-bit LDR"
                        ));
                    }
                    return Ok(self.out.push(Inst::load(self.at, pointer)));
                }
                // The W51 checked-op tuple fields: a checked assign
                // recorded both handles at its bare-local destination, so
                // the rustc 1.102 shape's inline `move (_N.0: T)` /
                // `!move (_N.1: bool)` reads resolve here. Any other field
                // (a struct field, an unwritten tuple) stays refused.
                if place.projection.len() == 1
                    && let ProjectionElem::Field(field, _) = place.projection[0]
                {
                    let index = field.as_usize();
                    if index <= 1
                        && let Some(&handle) = self
                            .tuple_parts
                            .get(&(place.local, u8::try_from(index).unwrap_or(u8::MAX)))
                    {
                        return Ok(handle);
                    }
                    return Err(format!(
                        "the field projection `{place:?}` is outside the D-04 v2 subset: only \
                         a checked-op tuple's `.0`/`.1` are readable, and only at the local \
                         its assign minted"
                    ));
                }
                Err(format!(
                    "the place `{place:?}` is outside the D-04 v1 subset: the core encodes \
                     bare locals and one indirection"
                ))
            }
            Operand::Constant(constant) => self.emit_const(&constant.const_),
            Operand::RuntimeChecks(_) => {
                Err("runtime-check operands are outside the D-04 v1 subset".to_owned())
            }
        }
    }

    /// Materialize a scalar constant by value (§2.4.2 "consts-by-value"):
    /// the type's width extends the bits into the Forge word. A
    /// zero-sized value (unit, `FnDef` callee) carries no bits and
    /// materializes as the zero word.
    fn emit_const(&mut self, constant: &mir::Const<'tcx>) -> Result<u32, String> {
        let mir::Const::Val(value, ty) = constant else {
            return Err(
                "the constant is not an evaluated value; the v1 emitter accepts evaluated \
                 scalar constants only"
                    .to_owned(),
            );
        };
        let word = match value {
            mir::ConstValue::ZeroSized => 0,
            mir::ConstValue::Scalar(mir::interpret::Scalar::Int(int)) => {
                let bits = int.to_bits_unchecked();
                scalar_word(*ty, bits)?
            }
            other => {
                return Err(format!(
                    "the constant value `{other:?}` is not a scalar; the v1 emitter accepts \
                     scalar constants only"
                ));
            }
        };
        Ok(self.out.push(Inst::const_(self.at, word)))
    }

    /// The handle a local currently holds.
    fn read(&self, local: mir::Local) -> Result<u32, String> {
        self.current.get(&local).copied().ok_or_else(|| {
            format!(
                "a read of local {local:?} before any assignment; the v1 emitter accepts \
                 bodies whose locals are assigned before use"
            )
        })
    }

    /// Emit one terminator (§2.4.3: `Return`, one-arm `SwitchInt`,
    /// non-diverging `Call`, bounds-check `Assert`; everything else
    /// outside the subset errors).
    /// The W53 panic edge (the `Assert` arm's overflow branch, extracted
    /// for the line gate): branch to the successor when the flag is clear
    /// (bz — the core's zero-branch), then the synthesized panic block
    /// calls the stock panic body through the GOT-indirect seam with the
    /// stock message class + this span's Location; the trailing join is
    /// the unreachable structural branch the sketch names. The flag word
    /// stays the no-silent-wrapping invariant's lever: a wrapping plant
    /// returns the wrapped word, the branch never fires, and the
    /// differential's catch sees `Ok`.
    fn emit_overflow_panic(
        &mut self,
        block: mir::BasicBlock,
        cond: &mir::Operand<'tcx>,
        expected: bool,
        message: &'static str,
        target: mir::BasicBlock,
        span: rustc_span::Span,
    ) -> Result<Step, String> {
        let condition = self.emit_operand(cond)?;
        // The branch leaves for the successor when the PANIC flag reads 0,
        // and the fall-through is the panic block. The W51 checked shape
        // carries the machine flag in the condition (1 = the overflow, the
        // assert expected=false). The W56 shift shape asserts the
        // IN-RANGE condition itself (rustc's `expected` is true — the
        // assert continues when the count sits below the width), so the
        // panic flag folds from the condition by the pure `CmpLt` against
        // 1 (the flag reads 1 exactly when the condition read 0 — the
        // overflow), the W53 layout preserved without a second branch op.
        let flag = if expected {
            let one = self.out.push(Inst::const_(self.at, 1));
            self.out.push(Inst::cmp_lt(self.at, condition, one))
        } else {
            condition
        };
        let ok_target = self
            .forge_of
            .get(&target)
            .copied()
            .ok_or_else(|| "the layout missed a successor".to_owned())?;
        self.out.push(Inst::bz(self.at, flag, ok_target));
        let panic_id = self.panic_block_of.get(&block).copied().ok_or_else(|| {
            "the layout reserved no panic block for the overflow assert".to_owned()
        })?;
        let (msg_off, msg_len) = self.push_message_rodata(message);
        let loc_off = self.push_location_rodata(span);
        let msg_ptr = self.out.push(Inst::rodata_ref(panic_id, msg_off));
        let loc_ptr = self.out.push(Inst::rodata_ref(panic_id, loc_off));
        self.out
            .push(Inst::panic_call(panic_id, msg_ptr, loc_ptr, msg_len));
        self.out.push(Inst::br(panic_id, ok_target));
        Ok(Step::End)
    }

    fn emit_terminator(
        &mut self,
        block: mir::BasicBlock,
        kind: &mir::TerminatorKind<'tcx>,
        span: rustc_span::Span,
    ) -> Result<Step, String> {
        use rustc_middle::mir::TerminatorKind;
        match kind {
            TerminatorKind::Return => {
                let handle = self.read(mir::RETURN_PLACE)?;
                self.out.push(Inst::ret(self.at, handle));
                Ok(Step::End)
            }
            TerminatorKind::Goto { target, .. } => Ok(Step::Continue(*target)),
            TerminatorKind::SwitchInt { discr, targets } => self.emit_switch(block, discr, targets),
            TerminatorKind::Call {
                func,
                args,
                destination,
                target,
                unwind,
                ..
            } => self.emit_call(func, args, destination, *target, *unwind),
            TerminatorKind::Assert {
                cond,
                expected,
                msg,
                target,
                ..
            } => {
                let mir::AssertKind::BoundsCheck { len, index } = &**msg else {
                    // The W51 overflow edge: rustc 1.102's checked-op
                    // shape asserts `!move (_N.1: bool)` with the machine
                    // flag in the condition operand — the core's Check
                    // guard on the flag word (trap unless flag < 1, the
                    // same contract the bounds check rides). The stock
                    // panic message stays out: the trap is the §5 W51
                    // named deviation, never a silent wrap.
                    if let mir::AssertKind::Overflow(op, ..) = &**msg {
                        // The W56 shift shape rides the same panic path
                        // with the polarity flipped: rustc asserts the
                        // IN-RANGE condition itself (expected=true — the
                        // assert continues when the count sits below the
                        // width), and `emit_overflow_panic` folds the
                        // panic flag from it. The W51 machine-flag shape
                        // (expected=false) keeps its own branch. The W57
                        // MIN/-1 division edge rides here too —
                        // `Overflow(Div/Rem, ..)` is the kind rustc
                        // builds (there is no specialized
                        // division-overflow assert kind on this rustc).
                        let message = Self::overflow_message(*op)?;
                        return self
                            .emit_overflow_panic(block, cond, *expected, message, *target, span);
                    }
                    if let mir::AssertKind::OverflowNeg(_) = &**msg {
                        // The W65 negate edge: rustc's `OverflowNeg` kind
                        // (not a `BinOp`), the cond is the `a == i64::MIN`
                        // word the covered `CmpEq` lowers, and the stock
                        // `panic_const_neg_overflow` class rides the same
                        // branch-to-call.
                        return self.emit_overflow_panic(
                            block,
                            cond,
                            *expected,
                            "attempt to negate with overflow",
                            *target,
                            span,
                        );
                    }
                    if is_div_zero_edge(msg) {
                        // The W57 zero-divisor edge — a NEW assert kind
                        // the shifts never rode: `DivisionByZero` /
                        // `RemainderByZero`, asserting `expected = false`
                        // on the violation word (the chain's `Eq` folds
                        // at its assign), the stock zero classes joining
                        // the message table, the W53 branch-to-call and
                        // the GOT-indirect call unchanged.
                        let message = div_zero_message(msg)?;
                        return self
                            .emit_overflow_panic(block, cond, *expected, message, *target, span);
                    }
                    return Err(format!(
                        "the assert `{msg:?}` is outside the D-04 v1 subset (only bounds \
                         checks and overflow flags encode, as the core's Check guard)"
                    ));
                };
                if *expected {
                    return Err(
                        "an assert whose success continues is the only bounds shape the v1 \
                         emitter encodes"
                            .to_owned(),
                    );
                }
                let value = self.emit_operand(index)?;
                let limit = self.emit_operand(len)?;
                self.out.push(Inst::check(self.at, value, limit));
                Ok(Step::Continue(*target))
            }
            TerminatorKind::Drop { place, target, .. } => {
                let ty = place.ty(self.body, self.tcx).ty;
                if ty.needs_drop(self.tcx, self.typing) {
                    return Err(format!(
                        "drop glue for `{ty}` is outside the D-04 v1 subset"
                    ));
                }
                Ok(Step::Continue(*target))
            }
            TerminatorKind::Unreachable => {
                // A trap: the core's Check guard with an impossible
                // comparison (1 < 0 is never true, so the BRK/UD2 fires).
                // The self-branch after the trap satisfies the SSA
                // verifier's terminator rule; the trap is unconditional,
                // so the branch never executes.
                let one = self.out.push(Inst::const_(self.at, 1));
                let zero = self.out.push(Inst::const_(self.at, 0));
                self.out.push(Inst::check(self.at, one, zero));
                self.out.push(Inst::br(self.at, self.at));
                Ok(Step::End)
            }
            TerminatorKind::UnwindResume | TerminatorKind::UnwindTerminate(_) => Err(
                "cleanup unwind edges are outside the D-04 v1 subset (§2.5.6 registers the \
                 unwind tables the image needs)"
                    .to_owned(),
            ),
            TerminatorKind::InlineAsm { .. } => {
                Err("inline asm is outside the D-04 v1 subset".to_owned())
            }
            TerminatorKind::TailCall { .. } => {
                Err("tail calls are outside the D-04 v1 subset".to_owned())
            }
            other => Err(format!(
                "the terminator `{other:?}` is outside the D-04 v1 subset"
            )),
        }
    }

    /// Emit a `SwitchInt`: the one-arm zero hole keeps the direct
    /// [`Op::Bz`] fast path; every other arm lowers to a chain of
    /// `CmpNe` + `Bz` tests whose otherwise branch is this block's
    /// physical fallthrough (checked by [`Self::emit_all`]).
    fn emit_switch(
        &mut self,
        block: mir::BasicBlock,
        discr: &mir::Operand<'tcx>,
        targets: &mir::SwitchTargets,
    ) -> Result<Step, String> {
        let arms: Vec<(u128, mir::BasicBlock)> = targets.iter().collect();
        if arms.is_empty() {
            return Ok(Step::End);
        }
        if arms.len() == 1 && arms[0].0 == 0 {
            let (_, target) = arms[0];
            let condition = self.emit_operand(discr)?;
            let target_block = *self
                .forge_of
                .get(&target)
                .ok_or_else(|| "the layout missed a branch target".to_owned())?;
            self.out.push(Inst::bz(self.at, condition, target_block));
            return Ok(Step::End);
        }
        let value = self.emit_operand(discr)?;
        let base = self.switch_base.get(&block).copied().unwrap_or(self.at);
        for (index, (arm_value, target)) in arms.into_iter().enumerate() {
            let arm_value = u64::try_from(arm_value).map_err(|_| {
                format!("the switch value {arm_value} does not fit the 64-bit Forge word")
            })?;
            let arm_block = if index == 0 {
                self.at
            } else {
                base + u32::try_from(index - 1).unwrap_or(0)
            };
            let constant = self.out.push(Inst::const_(arm_block, arm_value));
            let condition = self.out.push(Inst::cmp_ne(arm_block, value, constant));
            let target_block = *self
                .forge_of
                .get(&target)
                .ok_or_else(|| "the layout missed a branch target".to_owned())?;
            self.out.push(Inst::bz(arm_block, condition, target_block));
        }
        Ok(Step::End)
    }

    /// Emit a direct call (§2.4.3 "calls (direct + GOT-indirect)"): the
    /// callee must be a `FnDef` constant, its arguments zero-to-two word
    /// values, its destination a bare local, and its unwind plan must not
    /// carry a cleanup edge (§2.5.6 registers unwind tables with the
    /// image, W16/W21). The call reserves the §2.5.3 GOT-trampoline span
    /// and carries the callee-symbol relocation.
    fn emit_call(
        &mut self,
        func: &mir::Operand<'tcx>,
        args: &[rustc_span::Spanned<mir::Operand<'tcx>>],
        destination: &mir::Place<'tcx>,
        target: Option<mir::BasicBlock>,
        unwind: mir::UnwindAction,
    ) -> Result<Step, String> {
        use rustc_middle::mir::UnwindAction;
        if args.len() > MAX_ARGS {
            return Err(format!(
                "a call passing {} arguments, the mini-ABI passes two call-argument \
                 registers",
                args.len()
            ));
        }
        match unwind {
            UnwindAction::Continue | UnwindAction::Unreachable | UnwindAction::Terminate(_) => {}
            UnwindAction::Cleanup(_) => {
                return Err(
                    "a call with a cleanup unwind edge is outside the D-04 v1 subset".to_owned(),
                );
            }
        }
        let mir::Operand::Constant(constant) = func else {
            return Err(
                "an indirect call is outside the D-04 v1 subset: the core encodes direct \
                 GOT-indirect calls to named callees"
                    .to_owned(),
            );
        };
        let ty = constant.const_.ty();
        let rustc_middle::ty::TyKind::FnDef(def, _) = ty.kind() else {
            return Err(format!(
                "the callee type `{ty}` is not a direct function definition"
            ));
        };
        let symbol = symbol_of(self.tcx, *def);
        let mut handles = Vec::with_capacity(args.len().max(MAX_ARGS));
        for arg in args {
            handles.push(self.emit_operand(&arg.node)?);
        }
        // The core's call op always reads two operand slots; an
        // under-argued call names a zero word in the spare slots (the
        // mini-ABI's callee reads only what its signature carries).
        while handles.len() < MAX_ARGS {
            handles.push(self.out.push(Inst::const_(self.at, 0)));
        }
        let returned = self
            .out
            .push(Inst::call(self.at, symbol, handles[0], handles[1]));
        let dest_ty = destination.ty(self.body, self.tcx).ty;
        let returned = if let Some((bits, signed)) = scalar_bits(dest_ty)
            && bits < 64
        {
            self.canonicalize(self.at, returned, bits, signed)
        } else {
            returned
        };
        self.define(destination, returned)?;
        let Some(successor) = target else {
            return Err("a diverging call is outside the D-04 v1 subset".to_owned());
        };
        Ok(Step::Continue(successor))
    }
}

/// Per-block local use/def sets, read through the MIR visitor so every
/// place context (operand copy/move, assignment store, call destination)
/// lands in the right set.
struct LocalUses {
    uses: Vec<bool>,
    defs: Vec<bool>,
}

impl mir::visit::Visitor<'_> for LocalUses {
    fn visit_local(
        &mut self,
        local: mir::Local,
        context: mir::visit::PlaceContext,
        _location: mir::Location,
    ) {
        let index = local.as_usize();
        if index >= self.uses.len() {
            return;
        }
        if context.is_place_assignment() {
            self.defs[index] = true;
        } else if context.is_use() && !context.is_storage_marker() {
            self.uses[index] = true;
        }
    }
}

/// Per-block use and def bit vectors.
fn block_use_def(
    body: &mir::Body<'_>,
) -> (
    BTreeMap<mir::BasicBlock, Vec<bool>>,
    BTreeMap<mir::BasicBlock, Vec<bool>>,
) {
    use mir::visit::Visitor as _;
    let count = body.local_decls.len();
    let mut uses = BTreeMap::new();
    let mut defs = BTreeMap::new();
    for (block, data) in body.basic_blocks.iter_enumerated() {
        let mut scan = LocalUses {
            uses: vec![false; count],
            defs: vec![false; count],
        };
        scan.visit_basic_block_data(block, data);
        uses.insert(block, scan.uses);
        defs.insert(block, scan.defs);
    }
    (uses, defs)
}

/// The locals live into each block: the standard backward liveness
/// fixpoint over the MIR CFG. Join φ placement draws from this set so a
/// dead local never occupies a home register.
fn compute_live_in(body: &mir::Body<'_>) -> BTreeMap<mir::BasicBlock, BTreeSet<mir::Local>> {
    let (uses, defs) = block_use_def(body);
    let mut successors_of: BTreeMap<mir::BasicBlock, Vec<mir::BasicBlock>> = BTreeMap::new();
    for (block, data) in body.basic_blocks.iter_enumerated() {
        successors_of.insert(block, successors(&data.terminator.kind));
    }
    let count = body.local_decls.len();
    let blocks: Vec<mir::BasicBlock> = (0..body.basic_blocks.len())
        .map(mir::BasicBlock::from_usize)
        .collect();
    let mut live_in: BTreeMap<mir::BasicBlock, Vec<bool>> = blocks
        .iter()
        .map(|&block| (block, vec![false; count]))
        .collect();
    loop {
        let mut changed = false;
        for &block in blocks.iter().rev() {
            let mut live_out = vec![false; count];
            for successor in successors_of.get(&block).map_or(&[][..], Vec::as_slice) {
                if let Some(successor_in) = live_in.get(successor) {
                    for index in 0..count {
                        live_out[index] |= successor_in[index];
                    }
                }
            }
            let mut next = uses
                .get(&block)
                .cloned()
                .unwrap_or_else(|| vec![false; count]);
            let block_defs = defs
                .get(&block)
                .cloned()
                .unwrap_or_else(|| vec![false; count]);
            for index in 0..count {
                if live_out[index] && !block_defs[index] {
                    next[index] = true;
                }
            }
            if live_in.get(&block) != Some(&next) {
                live_in.insert(block, next);
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    live_in
        .into_iter()
        .map(|(block, bits)| {
            let locals = bits
                .iter()
                .enumerate()
                .filter(|&(_, live)| *live)
                .map(|(index, _)| mir::Local::from_usize(index))
                .collect();
            (block, locals)
        })
        .collect()
}

/// Whether `from` can reach `to` through the CFG.
fn can_reach(
    from: mir::BasicBlock,
    to: mir::BasicBlock,
    successors_of: &BTreeMap<mir::BasicBlock, Vec<mir::BasicBlock>>,
) -> bool {
    let mut stack = vec![from];
    let mut seen: BTreeSet<mir::BasicBlock> = BTreeSet::new();
    while let Some(block) = stack.pop() {
        if block == to {
            return true;
        }
        if !seen.insert(block) {
            continue;
        }
        for &successor in successors_of.get(&block).map_or(&[][..], Vec::as_slice) {
            if !seen.contains(&successor) {
                stack.push(successor);
            }
        }
    }
    false
}

/// The locals assigned inside each natural loop, keyed by the loop
/// header. A header's φ set is its live-in locals that are modified in
/// the loop (an unmodified local keeps its preheader handle).
fn compute_loop_modified(
    body: &mir::Body<'_>,
    preds: &BTreeMap<mir::BasicBlock, Vec<mir::BasicBlock>>,
) -> BTreeMap<mir::BasicBlock, BTreeSet<mir::Local>> {
    let (_, defs) = block_use_def(body);
    let mut successors_of: BTreeMap<mir::BasicBlock, Vec<mir::BasicBlock>> = BTreeMap::new();
    for (block, data) in body.basic_blocks.iter_enumerated() {
        successors_of.insert(block, successors(&data.terminator.kind));
    }
    let mut modified: BTreeMap<mir::BasicBlock, BTreeSet<mir::Local>> = BTreeMap::new();
    for (block, data) in body.basic_blocks.iter_enumerated() {
        for target in successors(&data.terminator.kind) {
            if !can_reach(target, block, &successors_of) {
                continue;
            }
            let mut loop_blocks: BTreeSet<mir::BasicBlock> = BTreeSet::new();
            loop_blocks.insert(target);
            let mut stack = vec![block];
            while let Some(current) = stack.pop() {
                if current == target || !loop_blocks.insert(current) {
                    continue;
                }
                if let Some(list) = preds.get(&current) {
                    for &predecessor in list {
                        if !loop_blocks.contains(&predecessor) {
                            stack.push(predecessor);
                        }
                    }
                }
            }
            let entry = modified.entry(target).or_default();
            for loop_block in loop_blocks {
                if let Some(bits) = defs.get(&loop_block) {
                    for (index, &assigned) in bits.iter().enumerate() {
                        if assigned {
                            entry.insert(mir::Local::from_usize(index));
                        }
                    }
                }
            }
        }
    }
    modified
}

/// The Forge word one scalar constant's bits extend into, per its type:
/// signed types sign-extend their width's bits, unsigned ones
/// zero-extend, and the 128-bit widths are outside the v1 subset (the
/// core's word is 64-bit). The extension reads the scalar's little-endian
/// bytes at the type's width — no truncating casts, the bits land in the
/// word exactly as the type stores them.
fn scalar_word(ty: rustc_middle::ty::Ty<'_>, bits: u128) -> Result<u64, String> {
    use rustc_middle::ty::TyKind;
    /// The width's little-endian bytes of `bits`, sign- or zero-extended
    /// into the 64-bit Forge word.
    fn extend(bytes: &[u8], signed: bool) -> u64 {
        let mut word = [0_u8; 8];
        word[..bytes.len()].copy_from_slice(bytes);
        if signed && bytes[bytes.len() - 1] & 0x80 != 0 {
            for slot in word.iter_mut().skip(bytes.len()) {
                *slot = 0xFF;
            }
        }
        u64::from_le_bytes(word)
    }
    /// The low `width` bytes of the scalar's representation.
    fn low_bytes(bits: u128, width: usize) -> Vec<u8> {
        bits.to_le_bytes()[..width].to_vec()
    }
    match ty.kind() {
        TyKind::Int(kind) => match kind {
            rustc_middle::ty::IntTy::Isize | rustc_middle::ty::IntTy::I64 => {
                Ok(extend(&low_bytes(bits, 8), true))
            }
            rustc_middle::ty::IntTy::I8 => Ok(extend(&low_bytes(bits, 1), true)),
            rustc_middle::ty::IntTy::I16 => Ok(extend(&low_bytes(bits, 2), true)),
            rustc_middle::ty::IntTy::I32 => Ok(extend(&low_bytes(bits, 4), true)),
            rustc_middle::ty::IntTy::I128 => {
                Err("i128 constants are outside the D-04 v1 subset".to_owned())
            }
        },
        TyKind::Uint(kind) => match kind {
            rustc_middle::ty::UintTy::Usize | rustc_middle::ty::UintTy::U64 => {
                Ok(extend(&low_bytes(bits, 8), false))
            }
            rustc_middle::ty::UintTy::U8 => Ok(extend(&low_bytes(bits, 1), false)),
            rustc_middle::ty::UintTy::U16 => Ok(extend(&low_bytes(bits, 2), false)),
            rustc_middle::ty::UintTy::U32 => Ok(extend(&low_bytes(bits, 4), false)),
            rustc_middle::ty::UintTy::U128 => {
                Err("u128 constants are outside the D-04 v1 subset".to_owned())
            }
        },
        TyKind::Bool => Ok(u64::from(bits.to_le_bytes()[0] != 0)),
        TyKind::Char => Ok(extend(&low_bytes(bits, 4), false)),
        other => Err(format!(
            "a constant of type-kind `{other:?}` is outside the D-04 v1 subset"
        )),
    }
}

/// Whether `ty` is a 64-bit-class word: a pointer-sized integer, bool,
/// char, or a thin pointer to such a word. These arrive in one register
/// word and load/store as the core's 64-bit encodings.
fn is_word_ty(ty: rustc_middle::ty::Ty<'_>) -> bool {
    use rustc_middle::ty::TyKind;
    match ty.kind() {
        TyKind::Int(kind) => matches!(
            kind,
            rustc_middle::ty::IntTy::Isize | rustc_middle::ty::IntTy::I64
        ),
        TyKind::Uint(kind) => matches!(
            kind,
            rustc_middle::ty::UintTy::Usize | rustc_middle::ty::UintTy::U64
        ),
        TyKind::Bool | TyKind::Char => true,
        TyKind::Ref(_, pointee, _) | TyKind::RawPtr(pointee, _) => is_word_ty(*pointee),
        _ => false,
    }
}

/// The width and signedness of a scalar the W123 cast/word slice covers:
/// every integer up to 64 bits, `bool` (a 1-bit unsigned scalar), and
/// `char` (32-bit unsigned). The 128-bit integers are two words and return
/// `None`, as do non-scalars.
fn scalar_bits(ty: rustc_middle::ty::Ty<'_>) -> Option<(u32, bool)> {
    use rustc_middle::ty::{IntTy, TyKind, UintTy};
    match ty.kind() {
        TyKind::Int(kind) => match kind {
            IntTy::I8 => Some((8, true)),
            IntTy::I16 => Some((16, true)),
            IntTy::I32 => Some((32, true)),
            IntTy::I64 | IntTy::Isize => Some((64, true)),
            IntTy::I128 => None,
        },
        TyKind::Uint(kind) => match kind {
            UintTy::U8 => Some((8, false)),
            UintTy::U16 => Some((16, false)),
            UintTy::U32 => Some((32, false)),
            UintTy::U64 | UintTy::Usize => Some((64, false)),
            UintTy::U128 => None,
        },
        TyKind::Bool => Some((1, false)),
        TyKind::Char => Some((32, false)),
        _ => None,
    }
}

/// Whether a scalar type is a 64-bit integer word — the width the core's
/// unchecked/checked arithmetic, shifts, and negation encode exactly.
fn is_64bit_int(ty: rustc_middle::ty::Ty<'_>) -> bool {
    matches!(scalar_bits(ty), Some((64, _)))
}

/// Whether `ty` arrives in one 64-bit register word: a covered scalar up
/// to 64 bits, a function pointer, or a thin pointer/reference. Fat
/// pointers (`&str`, `&[T]`, trait objects) are two words and refuse.
fn is_one_word_ty<'tcx>(
    ty: rustc_middle::ty::Ty<'tcx>,
    tcx: TyCtxt<'tcx>,
    typing: rustc_middle::ty::TypingEnv<'tcx>,
) -> bool {
    use rustc_middle::ty::TyKind;
    if scalar_bits(ty).is_some() {
        return true;
    }
    match ty.kind() {
        TyKind::Ref(_, pointee, _) | TyKind::RawPtr(pointee, _) => pointee.is_sized(tcx, typing),
        TyKind::FnPtr(..) => true,
        _ => false,
    }
}

/// Every successor a terminator can hand control to (the predecessor
/// table's edge source).
fn successors(kind: &mir::TerminatorKind<'_>) -> Vec<mir::BasicBlock> {
    use rustc_middle::mir::TerminatorKind;
    match kind {
        TerminatorKind::SwitchInt { targets, .. } => {
            let mut list: Vec<_> = targets.iter().map(|(_, target)| target).collect();
            list.push(targets.otherwise());
            list
        }
        TerminatorKind::Call { target, .. } => target.iter().copied().collect(),
        TerminatorKind::Goto { target, .. }
        | TerminatorKind::Assert { target, .. }
        | TerminatorKind::Drop { target, .. } => vec![*target],
        _ => Vec::new(),
    }
}

/// Whether the assert rides the W53 panic path: the overflow family (the
/// W51 machine-flag shape, the W56 in-range shape, and — W57 — the
/// `Overflow(Div/Rem, ..)` MIN / -1 edge) plus the W57 zero-divisor
/// kinds, whose synthesized panic block reserves beside their block.
fn is_w53_panic_edge(msg: &mir::AssertMessage<'_>) -> bool {
    matches!(
        msg,
        mir::AssertKind::Overflow(..)
            | mir::AssertKind::OverflowNeg(_)
            | mir::AssertKind::DivisionByZero(_)
            | mir::AssertKind::RemainderByZero(_)
    )
}

/// Whether the assert is one of the W57 zero-divisor edges — the new
/// assert kinds the shifts never rode (the overflow edge is the W51
/// `Overflow` kind above).
fn is_div_zero_edge(msg: &mir::AssertMessage<'_>) -> bool {
    matches!(
        msg,
        mir::AssertKind::DivisionByZero(_) | mir::AssertKind::RemainderByZero(_)
    )
}

/// The stock zero-divisor message class for one W57 edge — the static
/// strings `core::panicking` prints (the runtime classes; the MIR
/// assert's own message formats the dividend, the same MIR-vs-runtime
/// divergence the W56 shifts documented).
fn div_zero_message(msg: &mir::AssertMessage<'_>) -> Result<&'static str, String> {
    match msg {
        mir::AssertKind::DivisionByZero(_) => Ok("attempt to divide by zero"),
        mir::AssertKind::RemainderByZero(_) => {
            Ok("attempt to calculate the remainder with a divisor of zero")
        }
        other => Err(format!(
            "the assert `{other:?}` carries no zero-divisor message class (the W57 edge \
             lowers the div/rem zero checks)"
        )),
    }
}
