//! W64 acceptance (docs/ARCHITECTURE.md §5, Phase P14 — S3, the live
//! hot-patch demo):
//!
//! A long-lived process holds its state word in the caller, never in the
//! image, and executes one bound function symbol through its GOT entry.
//! One hundred consecutive hot patches replace that symbol's body: every
//! version returns a different computed value (`a + b + version`), the
//! caller's state survives every patch untouched, each version lands in a
//! fresh slot (the superseded slot's bytes stay intact), the GOT entry
//! index and the handle created before the first patch never move, and
//! the image is never restarted. The test prints the INV-12 measured line:
//! total wall over the 100 patches and the average / p50 patch-to-visible
//! latency.
//!
//! The bodies are real machine code for the host ISA (`host_isa()`): on
//! `AArch64`, `add x0, x0, x1; add x0, x0, #version; ret`; on x86-64,
//! `lea rax, [rdi + rsi]; add rax, imm8; ret`. The same two-word calling
//! convention the image's `call_aarch64_words` / `call_x86_64_words`
//! helpers implement.

#![cfg(all(
    any(target_os = "linux", target_os = "macos"),
    any(target_arch = "aarch64", target_arch = "x86_64")
))]

use std::time::{Duration, Instant};

use smelt_cas::{EntryHandle, Image, ImagePlan, Ingot, IngotBuilder, Isa, Key};
use smelt_image::{dev_image_for, host_isa};

/// The one long-lived symbol every version replaces.
const HOT_SYMBOL: u64 = 0x6400;
/// The second arriving word — a runtime operand, not state the image holds.
const SALT: u64 = 0x5A17;
/// The flagship loop's patch count.
const PATCHES: u64 = 100;

/// The host ISA's name for the measured line.
fn isa_name(isa: Isa) -> &'static str {
    match isa {
        Isa::Aarch64 => "aarch64",
        Isa::X86_64 => "x86-64",
    }
}

/// A real executable body for `isa`: return `a + b + version`.
fn version_body(isa: Isa, version: u64) -> Vec<u8> {
    let version_word = u32::try_from(version).expect("the version fits the encoding's immediate");
    match isa {
        Isa::Aarch64 => {
            let mut body = Vec::with_capacity(12);
            // add x0, x0, x1
            body.extend_from_slice(&0x8B01_0000_u32.to_le_bytes());
            // add x0, x0, #version (imm12, shift 0)
            body.extend_from_slice(&(0x9100_0000_u32 | (version_word << 10)).to_le_bytes());
            // ret
            body.extend_from_slice(&0xD65F_03C0_u32.to_le_bytes());
            body
        }
        Isa::X86_64 => {
            let imm8 = u8::try_from(version_word).expect("the version fits the imm8 encoding");
            vec![
                // lea rax, [rdi + rsi]
                0x48, 0x8D, 0x04, 0x37, // add rax, imm8
                0x48, 0x83, 0xC0, imm8, // ret
                0xC3,
            ]
        }
    }
}

/// A Forge-format ingot whose body is the host ISA's `a + b + version`.
fn version_ingot(isa: Isa, version: u64) -> Ingot {
    let key = Key::domain(
        "smelt image w64 live hot reload",
        &[&HOT_SYMBOL.to_le_bytes(), &version.to_le_bytes()],
    );
    let mut builder = IngotBuilder::new(key);
    builder.symbol(HOT_SYMBOL);
    builder.code(&version_body(isa, version));
    builder.rodata(&version.to_le_bytes());
    builder.finish().expect("the version ingot builds")
}

/// Execute the published version through the entry handle with the mini
/// ABI's two arriving words and the 64-bit return word.
fn call(handle: &EntryHandle, a: u64, b: u64, isa: Isa) -> u64 {
    match isa {
        Isa::Aarch64 => handle.call_aarch64_words(a, b),
        Isa::X86_64 => handle.call_x86_64_words(a, b),
    }
}

/// The S3 flagship loop: 100 hot patches of the same symbol, the caller's
/// state preserved across every one, the GOT entry constant, the slots
/// fresh, the image never restarted.
#[test]
fn one_hundred_hot_patches_preserve_state_and_never_restart() {
    let isa = host_isa();
    let mut image = dev_image_for(isa).expect("the §2.5.1 dev image opens");
    let first = image
        .link(&version_ingot(isa, 0))
        .expect("the first version links");
    let got_entry = first.got_entry;
    let handle = image
        .entry_handle(HOT_SYMBOL)
        .expect("the GOT entry publishes the first version");

    // The long-lived process's state word: held by the caller, never in
    // the image, advanced once per tick around the patch.
    let mut state: u64 = 0;
    let mut previous_slot = first.slot_addr;
    let mut previous_code = version_body(isa, 0);
    let mut latencies: Vec<Duration> = Vec::with_capacity(usize::try_from(PATCHES).unwrap_or(0));

    let wall = Instant::now();
    for version in 1..=PATCHES {
        // The running tick before the patch observes the version that was
        // published when this iteration started.
        let tick = state.wrapping_add(1);
        assert_eq!(
            call(&handle, tick, SALT, isa),
            tick.wrapping_add(SALT).wrapping_add(version - 1),
            "version {} executes the previous body before the patch",
            version - 1
        );
        state = tick;

        let started = Instant::now();
        let patched = image
            .hot_patch(HOT_SYMBOL, &version_ingot(isa, version))
            .expect("the hot patch applies");
        let visible = call(&handle, state, SALT, isa);
        let latency = started.elapsed();
        latencies.push(latency);

        assert_eq!(
            visible,
            state.wrapping_add(SALT).wrapping_add(version),
            "the caller observes version {version} through the same GOT entry"
        );
        assert_eq!(
            image.binding(HOT_SYMBOL).expect("bound").got_entry,
            got_entry,
            "the GOT entry index is constant across every patch"
        );
        assert_eq!(
            image.entry(HOT_SYMBOL).expect("the entry reads"),
            patched.slot_addr,
            "the GOT entry re-publishes the fresh slot"
        );
        assert!(
            patched.slot_addr > previous_slot,
            "version {version} lands in a fresh slot under the dev plan"
        );
        assert_eq!(
            image
                .code_at(previous_slot, first.code_len)
                .expect("the superseded slot reads"),
            previous_code,
            "the superseded slot's bytes are never mutated"
        );
        assert_eq!(
            state, tick,
            "the caller's state word is preserved across the patch"
        );
        previous_slot = patched.slot_addr;
        previous_code = version_body(isa, version);
    }
    let total_wall = wall.elapsed();

    let expected_publishes = 1 + usize::try_from(PATCHES).expect("the patch count fits usize");
    assert_eq!(
        image.publish_journal().len(),
        expected_publishes,
        "one publish per link and patch, with no relayout or restart"
    );
    assert_eq!(
        image.binding(HOT_SYMBOL).expect("bound").got_entry,
        got_entry,
        "the same GOT entry published all 101 versions"
    );

    let patched_total: Duration = latencies.iter().sum();
    latencies.sort_unstable();
    let p50 = latencies[latencies.len() / 2];
    let average = patched_total / u32::try_from(latencies.len()).expect("the patch count fits u32");
    println!(
        "W64 INV-12 live hot reload: {} patches, total wall {} µs, \
         patch-to-visible avg {} µs p50 {} µs — runner: {} host, \
         corpus: one long-lived symbol, {} versions, state preserved every \
         patch, GOT entry {} constant, 0 restarts, command: whizzler test \
         -p smelt-image --test m9_w64_live_hot_reload -- --test-threads=1",
        PATCHES,
        total_wall.as_micros(),
        average.as_micros(),
        p50.as_micros(),
        isa_name(isa),
        PATCHES + 1,
        got_entry,
    );
}

/// §2.5.5 on the same loop: a hot patch that outgrows the slots region
/// triggers the W21 relayout, and the handle created before the relayout
/// still observes the new version through the same GOT entry with the
/// caller's state preserved.
#[test]
fn a_patch_that_outgrows_the_slots_relayouts_and_the_same_handle_sees_it() {
    let isa = host_isa();
    // Two 64-byte granules: v0 sits at 0, v1 at 64, and v2's placement
    // overflows the region, so the §2.5.5 relayout compacts the live set
    // before v2 lands.
    let plan = ImagePlan {
        slots: 128,
        rodata: 1 << 12,
        got_entries: 8,
        data: 1 << 12,
        unwind: 1 << 12,
    };
    let mut image = Image::dual_mapped(plan)
        .expect("the fixture image opens")
        .with_isa(isa);
    let first = image.link(&version_ingot(isa, 0)).expect("v0 links");
    let got_entry = first.got_entry;
    let handle = image
        .entry_handle(HOT_SYMBOL)
        .expect("the entry publishes v0");
    let state = 0x1234_u64;
    assert_eq!(call(&handle, state, SALT, isa), state + SALT);

    let v1 = image
        .hot_patch(HOT_SYMBOL, &version_ingot(isa, 1))
        .expect("v1 takes the second granule");
    assert_eq!(v1.slot_addr, 64, "v1 lands in the second granule");
    assert_eq!(
        image.publish_journal().len(),
        2,
        "v1 patched without a relayout"
    );
    assert_eq!(call(&handle, state, SALT, isa), state + SALT + 1);

    let v2 = image
        .hot_patch(HOT_SYMBOL, &version_ingot(isa, 2))
        .expect("the overflowing placement relayouts and patches");
    assert_eq!(
        image.publish_journal().len(),
        4,
        "the relayout re-published the relocated live set, then v2 published"
    );
    assert_eq!(
        image.binding(HOT_SYMBOL).expect("bound").got_entry,
        got_entry,
        "the relayout keeps the GOT entry index"
    );
    assert_eq!(
        image.entry(HOT_SYMBOL).expect("the entry reads"),
        v2.slot_addr,
        "the GOT entry re-publishes the post-relayout slot"
    );
    assert_eq!(
        call(&handle, state, SALT, isa),
        state + SALT + 2,
        "the pre-relayout handle observes v2 with the state preserved"
    );
}
