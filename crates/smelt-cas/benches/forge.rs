//! Forge `-O0` emit bench: drive the §2.4.3 pipeline over bodies of growing
//! instruction counts and key the compile identity.
//!
//! Run with `cargo bench` or `cargo test --benches`. It prints the
//! per-function emit cost at sizes around the plan's "—30–50 µs/function"
//! `-O0` budget (§2.4.3) — a small leaf function carries a dozen SSA
//! instructions, a fat monomorphization can carry thousands — and asserts
//! the honest run is clean and deterministic (§3.6 invariant 3: the same
//! body emits byte-identical bytes), so `cargo test --benches` is green.
//! The interesting numbers are how the verify → regalloc → encode pipeline
//! scales with the instruction count and how the keying cost sits beside
//! it.

use std::hint::black_box;
use std::time::Instant;

use smelt_cas::{
    CompileId, ForgeViolation, Panic, Producer, Target, Tier, drive_forge, emit, forge_schedule,
};
/// The instruction counts the bench sweeps: a leaf function, a typical
/// monomorphization, and a fat one.
const BODY_SIZES: [usize; 3] = [16, 256, 2_048];

/// A straight-line body of `instructions` SSA adds over the two arriving
/// arguments, ending in a return — the `-O0` hot path is arithmetic over
/// allocated registers, so this is the shape the budget names.
fn body_of(instructions: usize) -> smelt_cas::Body {
    let mut body = smelt_cas::Body::new(2);
    let mut acc = body.push(smelt_cas::Inst::add(0, 0, 1));
    for _ in 1..instructions.max(2) {
        acc = body.push(smelt_cas::Inst::add(0, acc, acc));
    }
    body.push(smelt_cas::Inst::ret(0, acc));
    body
}

fn main() {
    let id = CompileId::from_bytes(*smelt_cas::Key::of(b"forge bench identity").as_bytes());

    for count in BODY_SIZES {
        let body = body_of(count);

        let start = Instant::now();
        let report = drive_forge(&body, Target::LinuxArm64);
        let driven = start.elapsed();

        let start = Instant::now();
        let first = emit(
            &body,
            &id,
            Tier::Dev,
            0x5E18,
            Target::LinuxArm64,
            Panic::Unwind,
            Producer::new(1),
        );
        let emitted = start.elapsed();

        let start = Instant::now();
        let second = emit(
            &body,
            &id,
            Tier::Dev,
            0x5E18,
            Target::LinuxArm64,
            Panic::Unwind,
            Producer::new(1),
        );
        let again = start.elapsed();

        assert_eq!(report.violations, Vec::<ForgeViolation>::new());
        let first = first.expect("the bench body must emit");
        let second = second.expect("the bench body must emit");
        assert_eq!(
            first.to_bytes(),
            second.to_bytes(),
            "§3.6 invariant 3: the same body emits byte-identical bytes"
        );
        println!(
            "insts={count:>5} drive={driven:10.2?} emit={emitted:10.2?} re-emit={again:10.2?} code={:>6}B",
            first.code().len()
        );
        let _ = black_box(&report);
    }

    // The §2.4.3 fixture over both plan targets, for the budget table.
    for target in [Target::LinuxArm64, Target::LinuxX86_64] {
        let start = Instant::now();
        let report = drive_forge(&forge_schedule(), target);
        let driven = start.elapsed();
        assert_eq!(report.violations, Vec::<ForgeViolation>::new());
        println!(
            "fixture {target:?}: drive={driven:10.2?} code={:>6}B relocs={}",
            report.code_len, report.relocs
        );
        let _ = black_box(&report);
    }
}
