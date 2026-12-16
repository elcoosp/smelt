//! M2 `content-key` acceptance tests.
//!
//! These pin the plan's §2.4.2 content-key spec, quoted verbatim from
//! `docs/ARCHITECTURE.md`:
//!
//! > "compile_key = BLAKE3("smelt code 1", compile_id, tier, target,
//! > panic_strategy, producer_id)"
//!
//! and the surrounding identity definition:
//!
//! > "Compile identity (keys code records + ICF): normalized MIR body + callee
//! > interfaces + consts-by-value + codegen settings."
//!
//! `compile_key` is the content key under which the codegen backend stores an
//! ingot ([`Tag::Ingot`](smelt_cas::Tag::Ingot)); its determinism is the
//! foundation of the M2 gate's "cross-worktree byte-identity"; the cross-tier
//! and cross-target discrimination below is what keeps dev/release and
//! arm64/x86-64 code records from ever aliasing.

use smelt_cas::{CompileId, Key, Panic, Producer, Target, Tier, compile_key};

fn compile_id(seed: u8) -> CompileId {
    let mut raw = [0_u8; 32];
    raw[0] = seed;
    CompileId::from_bytes(raw)
}

#[test]
fn compile_key_matches_the_plan_formula() {
    // Plan: `compile_key = BLAKE3("smelt code 1", compile_id, tier, target,
    // panic_strategy, producer_id)` — the exact domain-separated construction.
    let id = compile_id(7);
    let key = compile_key(
        &id,
        Tier::Dev,
        Target::LinuxX86_64,
        Panic::Unwind,
        Producer::new(1),
    );
    let tier_byte = [Tier::Dev.code()];
    let panic_byte = [Panic::Unwind.code()];
    let producer_bytes = 1_u64.to_le_bytes();
    let expected = Key::domain(
        "smelt code 1",
        &[
            id.as_bytes(),
            &tier_byte,
            Target::LinuxX86_64.triple().as_bytes(),
            &panic_byte,
            &producer_bytes,
        ],
    );
    assert_eq!(key, expected);
}

#[test]
fn compile_key_is_deterministic() {
    let id = compile_id(3);
    let a = compile_key(
        &id,
        Tier::Dev,
        Target::AppleSilicon,
        Panic::Unwind,
        Producer::new(9),
    );
    let b = compile_key(
        &id,
        Tier::Dev,
        Target::AppleSilicon,
        Panic::Unwind,
        Producer::new(9),
    );
    assert_eq!(a, b, "same inputs must reopen under one key");
}

#[test]
fn each_plan_dimension_discriminates_the_key() {
    let id = compile_id(1);
    let base = compile_key(
        &id,
        Tier::Dev,
        Target::LinuxX86_64,
        Panic::Unwind,
        Producer::new(1),
    );
    assert_ne!(
        base,
        compile_key(
            &compile_id(2),
            Tier::Dev,
            Target::LinuxX86_64,
            Panic::Unwind,
            Producer::new(1)
        ),
        "compile_id must discriminate"
    );
    assert_ne!(
        base,
        compile_key(
            &id,
            Tier::Release,
            Target::LinuxX86_64,
            Panic::Unwind,
            Producer::new(1)
        ),
        "tier must discriminate"
    );
    assert_ne!(
        base,
        compile_key(
            &id,
            Tier::Dev,
            Target::LinuxArm64,
            Panic::Unwind,
            Producer::new(1)
        ),
        "target must discriminate"
    );
    assert_ne!(
        base,
        compile_key(
            &id,
            Tier::Dev,
            Target::LinuxX86_64,
            Panic::Abort,
            Producer::new(1)
        ),
        "panic strategy must discriminate"
    );
    assert_ne!(
        base,
        compile_key(
            &id,
            Tier::Dev,
            Target::LinuxX86_64,
            Panic::Unwind,
            Producer::new(2)
        ),
        "producer must discriminate"
    );
}

#[test]
fn cross_tier_and_cross_target_keys_never_collide() {
    // Foundation of "cross-worktree byte-identity": distinct profiles and
    // targets of the same compile identity are distinct code records.
    let id = compile_id(42);
    let dev = compile_key(
        &id,
        Tier::Dev,
        Target::AppleSilicon,
        Panic::Unwind,
        Producer::new(1),
    );
    let release = compile_key(
        &id,
        Tier::Release,
        Target::AppleSilicon,
        Panic::Unwind,
        Producer::new(1),
    );
    let x86 = compile_key(
        &id,
        Tier::Dev,
        Target::LinuxX86_64,
        Panic::Unwind,
        Producer::new(1),
    );
    assert_ne!(dev, release);
    assert_ne!(dev, x86);
}

#[test]
fn the_domain_label_is_load_bearing() {
    // Domain separation: a different label must produce a different key, so a
    // code key can never alias a read-list or blob key hashed from the same
    // bytes.
    let id = compile_id(5);
    let key = compile_key(
        &id,
        Tier::Dev,
        Target::LinuxX86_64,
        Panic::Unwind,
        Producer::new(1),
    );
    let tier_byte = [Tier::Dev.code()];
    let panic_byte = [Panic::Unwind.code()];
    let producer_bytes = 1_u64.to_le_bytes();
    let wrong = Key::domain(
        "smelt code 2",
        &[
            id.as_bytes(),
            &tier_byte,
            Target::LinuxX86_64.triple().as_bytes(),
            &panic_byte,
            &producer_bytes,
        ],
    );
    assert_ne!(
        key, wrong,
        "the \"smelt code 1\" label must be load-bearing"
    );
}
