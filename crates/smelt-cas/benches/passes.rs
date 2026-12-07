//! `-O2` pass-pipeline bench: drive the §2.4.3 pipeline over bodies of
//! growing size, with a callee table and a loop to hoist from.
//!
//! Run with `cargo bench` or `cargo test --benches`. It prints the
//! per-body cost of each pass — inline, mem2reg, CSE/GVN, LICM, BCE — at
//! sizes around a real monomorphization, and asserts the honest run is
//! clean and every pass fired, so `cargo test --benches` is green. The
//! plan deleted the copy-and-patch tier because the `-O0` delta is 2% of
//! the budget; the interesting number here is how the pass pipeline's cost
//! sits beside that same front-end-dominated budget.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::hint::black_box;
use std::time::Instant;

/// One bench step: the pass's display name and its site count closure.
type PassStep<'a> = (&'a str, &'a dyn Fn(&mut Body) -> usize);

use smelt_cas::{
    Body, CALLED_SYMBOL, Inst, Pass, bce, cse, drive_pipeline, inline, licm, mem2reg,
    pipeline_schedule,
};

/// The duplicate-instruction counts the bench sweeps: a small function, a
/// typical monomorphization, and a fat one.
const BODY_SIZES: [usize; 3] = [32, 256, 1_024];

/// A two-block body: a pre-loop section with duplicate pure adds and
/// stores, and a one-block loop closed by a back edge, so every pass has
/// real sites to work on.
fn body_of(duplicates: usize) -> Body {
    let mut body = Body::new(2); // h0 = ptr, h1 = limit
    let ten = body.push(Inst::const_(0, 10));
    let hundred = body.push(Inst::const_(0, 100));
    body.push(Inst::check(0, ten, hundred));
    let mut last = body.push(Inst::add(0, ten, ten));
    for _ in 1..duplicates.max(1) {
        let dup = body.push(Inst::add(0, ten, ten));
        last = body.push(Inst::add(0, last, dup));
    }
    let call = body.push(Inst::call(0, CALLED_SYMBOL, 1, ten));
    let mixed = body.push(Inst::add(0, last, call));
    let _ = mixed;
    body.push(Inst::store(0, 0, ten));
    body.push(Inst::br(0, 1));
    let reloaded = body.push(Inst::load(1, 0));
    let invariant = body.push(Inst::mul(1, reloaded, ten));
    body.push(Inst::store(1, 0, invariant));
    let used = body.push(Inst::add(1, invariant, 1));
    let _ = used;
    body.push(Inst::br(1, 1));
    body
}

fn callee_table() -> BTreeMap<u64, Body> {
    let mut callee = Body::new(2);
    let product = callee.push(Inst::mul(0, 0, 1));
    callee.push(Inst::ret(0, product));
    BTreeMap::from([(CALLED_SYMBOL, callee)])
}

fn main() {
    let callees = callee_table();

    for count in BODY_SIZES {
        let mut body = body_of(count);
        let steps: [PassStep; 5] = [
            ("inline", &|body: &mut Body| inline(body, &callees)),
            ("mem2reg", &mem2reg),
            ("CSE/GVN", &cse),
            ("LICM", &licm),
            ("BCE", &bce),
        ];
        let mut line = format!("dup={count:>4}");
        for (name, pass) in steps {
            let start = Instant::now();
            let sites = pass(&mut body);
            let _ = write!(line, " {name}={sites}({:8.2?})", start.elapsed());
        }
        println!("{line}");
        let _ = black_box(&body);
    }

    // The §2.4.3 fixture through the whole pipeline, honest and clean.
    let (fixture, callees) = pipeline_schedule();
    let start = Instant::now();
    let report = drive_pipeline(&fixture, &callees);
    let driven = start.elapsed();
    assert_eq!(
        report.violations,
        Vec::new(),
        "the honest pipeline is clean"
    );
    assert_eq!(report.applied.len(), Pass::ORDER.len());
    println!("fixture drive={driven:10.2?} applied={:?}", report.applied);
    let _ = black_box(&report);
}
