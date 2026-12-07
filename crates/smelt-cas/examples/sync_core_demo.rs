//! Sync-core publish-step demo: the §2.5.4 membarrier in the publish order.
//!
//! Mirrors the §2.5.4 publish ordering with its Linux step: link a fixture,
//! hot-patch it to a second version, and print the per-publish journal —
//! `true` where the sync-core membarrier was issued between the icache clean
//! and the GOT release store. A kernel that supports the call (Linux 4.14+,
//! the `PRIVATE_EXPEDITED_SYNC_CORE` mode registered) journals `true` for
//! every publish; a kernel that refuses it journals the degradation, and the
//! planted control shows the oracle catching a publish that skips the step
//! while the kernel supports it.

use smelt_cas::{
    Image, ImagePlan, Ingot, IngotBuilder, Key, Violation, drive_image, hot_patch_schedule,
    planted_sync_core_skip, sync_core_pipelines,
};

/// The fixture symbol every version binds; the version byte identifies an
/// observation.
const SYMBOL: u64 = 0x5E17;

/// A fixture version: `mov eax, version; ret`.
fn fixture(version: u32) -> Ingot {
    let imm = version.to_le_bytes();
    let key = Key::domain("smelt sync-core demo", &[&imm]);
    let mut builder = IngotBuilder::new(key);
    builder.symbol(SYMBOL);
    builder.code(&[0xB8, imm[0], imm[1], imm[2], imm[3], 0xC3]);
    builder.finish().expect("fixture must build")
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let available = sync_core_pipelines();
    println!(
        "§2.5.4 sync-core membarrier: {} (Linux 4.14+ with the \
         PRIVATE_EXPEDITED_SYNC_CORE mode registered)",
        if available { "issued" } else { "unavailable" }
    );

    // Two pages of slots is plenty for two versions of a six-byte function.
    let mut image = Image::in_memory(ImagePlan {
        slots: 2 * 4096,
        rodata: 4096,
        got_entries: 4,
        data: 64,
        unwind: 8192,
    })?;
    let v1 = image.link(&fixture(1))?;
    println!(
        "link: published slot {:#x} through GOT entry {}",
        v1.slot_addr, v1.got_entry
    );
    let v2 = image.hot_patch(SYMBOL, &fixture(2))?;
    println!(
        "hot patch: fresh slot {:#x}, the same GOT entry {} re-published",
        v2.slot_addr, v2.got_entry
    );
    println!(
        "publish journal: {:?} (one entry per publish, true = membarrier issued)",
        image.publish_journal()
    );

    let honest = drive_image(&hot_patch_schedule());
    println!(
        "soundness oracle, honest schedule: {} violations",
        honest.violations.len()
    );
    let planted = planted_sync_core_skip();
    let skipped = planted.violations.contains(&Violation::SkippedSyncCore);
    println!(
        "soundness oracle, planted skip: SkippedSyncCore caught = {skipped} \
         (the kernel supports the call: {available})"
    );
    Ok(())
}
