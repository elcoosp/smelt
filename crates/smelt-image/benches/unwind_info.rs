//! The D-08 macOS leg's `__unwind_info` emitter bench (§5 W21).
//!
//! Run with `cargo bench` or `cargo test --benches`. Ten thousand frames
//! ride one publish hand-off ([`smelt_image::unwind::register_image_unwind`]:
//! the Linux chains register through the host seam where it exists, and
//! the Apple compact unwind v1 section composes over the same ranges);
//! the bench times the compose and the host-neutral parse, probes the
//! resolve walk's sampled answers, and prints the INV-12 tuple. §4.1
//! assigns W21 no timing budget row — its acceptance is the registration
//! and the resolution (`m3_relayout.rs`, `m3_unwind_info.rs`), so the
//! measurement records the O(n) compose/parse cost for the INV-12
//! ledger and asserts correctness, never a timing gate.

use std::hint::black_box;
use std::time::Instant;

use smelt_image::unwind::{
    FrameRegistration, eh_frame_chain, parse_unwind_info_section, register_image_unwind,
    resolve_unwind_info,
};

const N: u64 = 10_000;

/// The frame stride: one composed chain (48 bytes) per slot, so the
/// section's entry set spans the whole stride table.
const STRIDE: u64 = 48;

fn main() {
    // The publish's chains: each frame's FDE names its own 48-byte-slot
    // address, composed at registration time (the absptr contract).
    let chains: Vec<&'static [u8]> = (0..N)
        .map(|frame| {
            let blob = eh_frame_chain(frame * STRIDE, 32).expect("the bench chain composes");
            let leaked: &'static [u8] = Box::leak(blob.into_boxed_slice());
            leaked
        })
        .collect();
    let registrations: Vec<FrameRegistration> = chains
        .into_iter()
        .enumerate()
        .map(|(frame, chain)| {
            let frame_addr = u64::try_from(frame).expect("the bench count fits usize") * STRIDE;
            FrameRegistration { frame_addr, chain }
        })
        .collect();
    let text_end = u32::try_from(N * STRIDE).expect("the bench text span fits u32");

    // The hand-off: the section compose (plus, on the Linux lane, the
    // 10,000 real `__register_frame` calls the same publish makes).
    let started = Instant::now();
    let section =
        register_image_unwind(&registrations, 0, text_end).expect("the hand-off composes");
    let composed = started.elapsed();
    black_box(&section);

    // The host-neutral parse: the macOS leg's bytes re-read everywhere.
    let started = Instant::now();
    let parsed = parse_unwind_info_section(&section).expect("the section parses");
    let read = started.elapsed();
    black_box(&parsed);
    assert_eq!(
        parsed.len(),
        usize::try_from(N).expect("the bench count fits usize"),
        "the section covers the whole frame set"
    );
    assert_eq!(
        parsed[usize::try_from(N - 1).expect("the bench count fits usize")].function_offset,
        u32::try_from((N - 1) * STRIDE).expect("the bench offsets fit u32"),
        "the last frame's range is its own slot"
    );

    // Sampled resolve probes: every sampled pc answers its own frame.
    let started = Instant::now();
    let step = N / 100;
    for frame in (0..N).step_by(usize::try_from(step).expect("the probe step fits usize")) {
        let pc = u32::try_from(frame * STRIDE + 5).expect("the probe pc fits u32");
        let (offset, _) = resolve_unwind_info(&section, pc)
            .expect("the section parses")
            .expect("the sampled frame resolves");
        assert_eq!(
            offset,
            u32::try_from(frame * STRIDE).expect("the bench offsets fit u32"),
            "the sampled pc answers its own frame"
        );
    }
    let probed = started.elapsed();
    black_box(probed);

    println!(
        "w21 __unwind_info emitter: {N} frames composed in {} µs ({} ns/frame) \
         and parsed in {} µs; 100 sampled resolves in {} µs — no §4.1 budget \
         row assigns the emitter (W21's acceptance is registration + \
         resolution), the O(n) compose/parse cost records for the INV-12 \
         ledger — runner: linux x86-64 sandbox (development class), corpus: \
         synthetic 10k frame set, command: cargo bench -p smelt-image \
         --bench unwind_info",
        composed.as_micros(),
        composed.as_nanos() / u128::from(N),
        read.as_micros(),
        probed.as_micros(),
    );
}
