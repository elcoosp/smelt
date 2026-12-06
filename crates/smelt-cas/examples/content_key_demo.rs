//! `content-key` demo: derive compile keys and show profile/target isolation.
//!
//! Mirrors §2.4.2 `compile_key = BLAKE3("smelt code 1", compile_id, tier,
//! target, panic_strategy, producer_id)`. The same compile identity built for
//! dev vs release, and for arm64 vs x86-64, reopens under distinct keys — the
//! foundation of cross-worktree byte-identity.

use smelt_cas::{CompileId, Panic, Producer, Target, Tier, compile_key};

fn main() {
    let compile_id = CompileId::from_bytes([0xAB; 32]);

    let dev = compile_key(
        &compile_id,
        Tier::Dev,
        Target::AppleSilicon,
        Panic::Unwind,
        Producer::new(1),
    );
    let release = compile_key(
        &compile_id,
        Tier::Release,
        Target::AppleSilicon,
        Panic::Unwind,
        Producer::new(1),
    );
    let x86 = compile_key(
        &compile_id,
        Tier::Dev,
        Target::LinuxX86_64,
        Panic::Unwind,
        Producer::new(1),
    );

    println!("compile identity: {}", compile_id.as_bytes()[0]);
    println!(
        "  {} {} on {} (panic={}): {dev}",
        Tier::Dev.opt_level(),
        Target::AppleSilicon.triple(),
        Target::AppleSilicon.triple(),
        Panic::Unwind.strategy(),
    );
    println!(
        "  {} on {}:           {release}",
        Tier::Release.opt_level(),
        Target::AppleSilicon.triple(),
    );
    println!(
        "  {} on {}: {x86}",
        Tier::Dev.opt_level(),
        Target::LinuxX86_64.triple()
    );

    println!();
    println!("dev != release: {}", dev != release);
    println!("dev != x86:     {}", dev != x86);
    println!(
        "dev stable:     {}",
        dev == compile_key(
            &compile_id,
            Tier::Dev,
            Target::AppleSilicon,
            Panic::Unwind,
            Producer::new(1),
        )
    );
}
