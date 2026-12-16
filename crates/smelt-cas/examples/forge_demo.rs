//! Forge emit demo: the §2.4.3 `-O0` pipeline turns a Forge SSA body —
//! 32-byte instructions with `u32` handles — into machine code in an ingot
//! through verify → regalloc → direct encoding, with no assembler and no
//! textual round-trip; the same body emits byte-identical bytes (§3.6
//! invariant 3); a cross-function call reserves the §2.5.3 GOT-trampoline
//! span under one relocation, and the §2.5 image links the forged ingot and
//! publishes its entry through the GOT; the SSA verifier and the register
//! allocator carry the §3.7 planted-bug controls.

use smelt_cas::{
    CALLED_SYMBOL, CompileId, ImagePlan, IngotBuilder, Key, Panic, Producer, Target, Tier,
    drive_forge, emit, forge_schedule, planted_dangling_handle, planted_double_assign,
    planted_read_before_def, planted_register_overwrite, verify,
};

fn main() {
    // The §2.4.3 fixture body: guards, a branch, a load, a multiply, a
    // GOT-indirect call, and returns on both paths.
    let body = forge_schedule();
    println!(
        "blocks: {:?}",
        body.insts().iter().map(|i| i.block).collect::<Vec<_>>()
    );
    println!("values: {} · insts: {}", body.values(), body.insts().len());
    println!("verify: {:?}", verify(&body));

    // The -O0 pipeline end to end for both plan targets: the report holds
    // the facts a §4.1-style budget table reads.
    for target in [Target::LinuxArm64, Target::LinuxX86_64] {
        let report = drive_forge(&body, target);
        println!(
            "{target:?}: violations={:?} pressure={} code={}B relocs={}",
            report.violations, report.pressure, report.code_len, report.relocs
        );
    }

    // Direct encoding: the emitted bytes are the machine encodings, keyed
    // by the §2.4.2 compile key at the -O0 tier. Emitting twice is
    // byte-identical (§3.6 invariant 3).
    let id = CompileId::from_bytes(*Key::of(b"forge demo identity").as_bytes());
    let first = emit(
        &body,
        &id,
        Tier::Dev,
        0x5E18,
        Target::LinuxArm64,
        Panic::Unwind,
        Producer::new(1),
    )
    .expect("the fixture body must emit");
    let second = emit(
        &body,
        &id,
        Tier::Dev,
        0x5E18,
        Target::LinuxArm64,
        Panic::Unwind,
        Producer::new(1),
    )
    .expect("the fixture body must emit");
    println!(
        "key={:?} · deterministic={}",
        Key::from_bytes(first.header().key),
        first.to_bytes() == second.to_bytes()
    );

    // The forged ingot links into the §2.5 image: bind the callee, then
    // link the caller — the image writes the §2.5.3 GOT trampoline into the
    // reserved span and publishes the caller's entry through the GOT.
    let plan = ImagePlan {
        slots: 64 * 1024,
        rodata: 4 * 1024,
        got_entries: 8,
        data: 64,
        unwind: 8192,
    };
    let mut image = smelt_cas::Image::in_memory(plan).expect("the demo plan fits");
    let mut builder = IngotBuilder::new(Key::of(b"demo callee"));
    builder.symbol(CALLED_SYMBOL);
    builder.code(&0xD65F_03C0_u32.to_le_bytes()); // RET x30
    let callee = builder.finish().expect("the callee ingot builds");
    let callee_view = image.link(&callee).expect("the callee links");

    let published = image.link(&first).expect("the forged ingot links");
    let call_off = usize::try_from(first.relocs()[0].code_off).expect("fits usize");
    let site = published.slot_addr + call_off as u64;
    let got_addr = smelt_cas::Image::got_base_of(&plan) + callee_view.got_entry as u64 * 8;
    println!(
        "linked: caller slot {:?} · GOT entry {} · call site patched: {}",
        published.slot_addr,
        published.got_entry,
        image.code_at(site, 4).expect("in range")
            == smelt_cas::aarch64::adrp(16, site, got_addr).to_le_bytes()
    );

    // The planted controls show what the oracle catches (§3.7).
    println!(
        "planted read-before-def: {:?} · double assign: {:?} · dangling handle: {:?}",
        planted_read_before_def(),
        planted_double_assign(),
        planted_dangling_handle()
    );
    println!(
        "planted register overwrite: {:?}",
        planted_register_overwrite().violations
    );
}
