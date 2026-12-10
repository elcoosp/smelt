//! `smelt-image` unwind-info demo: the D-08 hand-off on the real image —
//! one publish registers both unwind legs (§5 W21).
//!
//! The demo links a fixture set into a real in-memory image, composes
//! each frame's `.eh_frame` chain, and hands the publish to
//! `register_image_unwind`: the Linux leg registers the chains with the
//! host unwinder (`__register_frame`) where the seam exists, and the
//! macOS leg composes the Apple compact unwind v1 `__unwind_info`
//! section over the same ranges — the bytes the macOS lane's unwinder
//! reader walks. The demo prints the section's layout (header, index,
//! regular second-level page, DWARF entries), re-parses it back to the
//! registered ranges, and probes the resolve walk, including the planted
//! skip's observable:
//!
//! ```sh
//! cargo run -p smelt-image --example unwind_info_demo
//! ```

use smelt_cas::{Image, ImagePlan, IngotBuilder, Key};
use smelt_image::unwind::{
    FrameRegistration, eh_frame_chain, eh_frame_fde_offset, parse_unwind_info_section,
    register_image_unwind, resolve_unwind_info,
};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    // A real image: the §2.5.1 dev reservation, in memory. A spacer
    // keeps the demo's frames off the region base, exactly as the W21
    // acceptance fixture does.
    let mut image = Image::in_memory(ImagePlan::dev())?;
    let spacer_key = Key::domain("smelt unwind demo", &[b"spacer"]);
    let mut spacer = IngotBuilder::new(spacer_key);
    spacer.symbol(0xD0);
    spacer.code(&[0xB8, 0x00, 0x00, 0x00, 0x00, 0xC3]);
    spacer.rodata(&0xD0_u64.to_le_bytes());
    image.link(&spacer.finish()?)?;

    let mut bindings = Vec::new();
    for symbol in [0xD1_u64, 0xD2] {
        let key = Key::domain("smelt unwind demo", &[&symbol.to_le_bytes()]);
        let mut builder = IngotBuilder::new(key);
        builder.symbol(symbol);
        builder.code(&[0xB8, 0x2A, 0x00, 0x00, 0x00, 0xC3]);
        builder.rodata(&symbol.to_le_bytes());
        let bound = image.link(&builder.finish()?)?;
        bindings.push((
            bound.slot_addr,
            u64::try_from(bound.code_len).expect("the code length fits u64"),
        ));
    }

    // The publish's chains, composed at registration time (an absptr
    // cannot be baked into CAS bytes under ASLR).
    let chains: Vec<&'static [u8]> = bindings
        .iter()
        .map(|(addr, len)| {
            let blob = eh_frame_chain(*addr, *len)?;
            Ok(Box::leak(blob.into_boxed_slice()) as &'static [u8])
        })
        .collect::<Result<Vec<&'static [u8]>, smelt_image::unwind::UnwindError>>()?;
    let registrations: Vec<FrameRegistration> = chains
        .into_iter()
        .zip(bindings.iter().copied())
        .map(|(chain, (frame_addr, _len))| FrameRegistration { frame_addr, chain })
        .collect();
    let text_end = u32::try_from(ImagePlan::dev().slots)?;

    // The hand-off: the Linux chains register beside the macOS section,
    // one publish, one registration (the section rides before the GOT
    // release store — the D-08 ordering).
    let section = register_image_unwind(&registrations, 0, text_end)?;
    println!(
        "the D-08 hand-off composed a {}-byte __unwind_info section over \
         {} registered frames (the Linux leg {} the chains with the host \
         unwinder on this host)",
        section.len(),
        registrations.len(),
        if smelt_image::unwind::d08_registration_available() {
            "registered"
        } else {
            "did not register"
        },
    );

    // The Apple layout the macOS reader walks: v1 header, one first-level
    // index range + sentinel, one regular second-level page.
    let parsed = parse_unwind_info_section(&section)?;
    println!("the section parses to the registered ranges, in order:");
    for (index, frame) in parsed.iter().enumerate() {
        println!(
            "  frame {index}: function_offset {:#x}, FDE at {} (DWARF entry)",
            frame.function_offset,
            eh_frame_fde_offset(index).unwrap_or(u32::MAX),
        );
    }

    // The resolve walk: each frame's own pc answers its own entry.
    for frame in &parsed {
        let (offset, encoding) = resolve_unwind_info(&section, frame.function_offset)?
            .expect("a registered range resolves");
        println!(
            "  resolve({:#x}) -> function_offset {:#x}, encoding {:#x}",
            frame.function_offset, offset, encoding,
        );
    }
    println!(
        "the macOS lane consumes exactly these bytes (the \
         mach-o/compact_unwind_encoding.h v1 layout); the Linux lane's \
         frames are walkable through the host unwinder beside them"
    );
    Ok(())
}
