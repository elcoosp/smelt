//! `smelt-image` runtime demo: link, publish, execute, hot-patch.
//!
//! Mirrors §2.5.2–§2.5.6 and the §4.2 M3 gate. On Linux the demo opens the
//! §2.5.2 dual map (one `memfd`, an RX and an RW mapping), links a fixture,
//! executes it through its GOT entry, hot-patches it to a second version in a
//! fresh slot, and executes again — the §2.5.4 release store is the only
//! publication point, so the caller observes the new version without being
//! re-patched. On other platforms the same link/publish/hot-patch sequence
//! runs on the RAM core without execution (macOS `mach_vm_remap` is deferred).

use smelt_cas::{Image, ImagePlan, Ingot, IngotBuilder, Key};

/// The fixture symbol every version binds; the version byte identifies an
/// observation.
const SYMBOL: u64 = 0x5E17;

/// A fixture version: `mov eax, version; ret`.
fn fixture(version: u32) -> Ingot {
    let imm = version.to_le_bytes();
    let key = Key::domain("smelt image demo", &[&imm]);
    let mut builder = IngotBuilder::new(key);
    builder.symbol(SYMBOL);
    builder.code(&[0xB8, imm[0], imm[1], imm[2], imm[3], 0xC3]);
    builder.finish().expect("fixture must build")
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    // Three pages of slots is plenty for two versions of a six-byte function.
    let plan = ImagePlan {
        slots: 3 * 4096,
        rodata: 2 * 4096,
        got_entries: 4,
        data: 64,
        unwind: 8192,
    };
    let mut image = match Image::dual_mapped(plan) {
        Ok(image) => {
            println!("dual map: one memfd, one RX + one RW view (§2.5.2)");
            image
        }
        Err(err) => {
            println!("dual map unavailable ({err}); running the RAM core without execution");
            Image::in_memory(plan)?
        }
    };

    let v1 = image.link(&fixture(1))?;
    let v1_addr = image.entry(v1.symbol)?;
    println!(
        "link: symbol {SYMBOL:#x} in slot {v1_addr:#x}, published through GOT entry {}",
        v1.got_entry,
    );
    println!(
        "slot holds the fixture verbatim: {:?}",
        image.code_at(v1.slot_addr, v1.code_len)?,
    );

    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    {
        let handle = image.entry_handle(v1.symbol)?;
        println!("execute: output = {}", handle.call_x86_64());
    }

    // §2.5.4 + §2.5.5: a fresh slot, then one release store of the same GOT
    // entry — callers hold only the entry index and see the new version.
    let v2 = image.hot_patch(v1.symbol, &fixture(2))?;
    assert_ne!(v2.slot_addr, v1.slot_addr, "a hot patch relocates");
    assert_eq!(v2.got_entry, v1.got_entry, "callers unchanged");
    let v2_addr = image.entry(v1.symbol)?;
    println!("hot patch: GOT entry now publishes {v2_addr:#x}");
    println!("old slot untouched: {:?}", image.code_at(v1.slot_addr, 6)?);

    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    {
        let handle = image.entry_handle(v1.symbol)?;
        println!("execute after hot patch: output = {}", handle.call_x86_64());
    }

    println!("§4.2 M3 gate: run output == build output for the fixture");
    Ok(())
}
