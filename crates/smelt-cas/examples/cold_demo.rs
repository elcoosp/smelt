//! Cold-tier demo: publish a shard with one raw edit-loop record and one
//! zstd-compressed cold record, then fetch both through the signed
//! statement — the cold record decompresses before the recompute.

use smelt_cas::{
    Key, MachineScan, Recompute, ShardBuilder, SigningKey, Tag, cold_compress, cold_decompress,
    open_statement, place_is_cold, unpack_place,
};

fn key(seed: u8) -> SigningKey {
    let mut raw = [0_u8; 32];
    raw[0] = seed;
    SigningKey::from_bytes(raw)
}

fn block_payload(label: u8) -> Vec<u8> {
    let mut raw = vec![label; 32];
    raw.extend(std::iter::repeat_n(label, 960));
    raw
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let signing = key(11);
    let mut builder = ShardBuilder::new(MachineScan::with_denied(Vec::new()));

    // The edit-loop record stays raw (§2.2.5: "edit-loop records raw").
    let edit = block_payload(b'e');
    let edit_key = Key::of(&edit);
    builder.push(edit_key, Tag::Blob.pack(false), &edit)?;

    // The cold record rides the zstd tier (§2.2.5: "Cold tier zstd").
    let cold = block_payload(b'c');
    let cold_key = Key::of(&cold);
    let cold_wire = cold_compress(&cold)?;
    builder.push_cold(cold_key, Tag::Blob.pack(false), &cold)?;

    let (statement, shard) = builder.finish(&signing)?;
    let verified = open_statement(&statement.encode(), &signing.verifying_key())?;
    println!(
        "shard={}B statement claims {} records",
        shard.len(),
        verified.len()
    );

    let edit_hit = verified
        .fetch(&shard, &edit_key, &Recompute::Always)?
        .expect("claimed");
    println!("edit-loop record: {}B served raw", edit_hit.bytes.len());

    let entry = verified
        .entries()
        .iter()
        .find(|entry| entry.key == *cold_key.as_bytes())
        .expect("claimed");
    let (offset, _tag) = unpack_place(entry.place);
    let len = usize::try_from(entry.len)?;
    println!(
        "cold record: {}B raw -> {}B on the wire (place cold bit: {})",
        cold.len(),
        len,
        place_is_cold(entry.place)
    );
    assert_eq!(
        &shard[usize::try_from(offset)?..usize::try_from(offset)? + len],
        &cold_wire[..]
    );

    let cold_hit = verified
        .fetch(&shard, &cold_key, &Recompute::Always)?
        .expect("claimed");
    assert_eq!(
        cold_hit.bytes, cold,
        "fetch serves the decompressed payload"
    );
    assert_eq!(cold_decompress(&cold_wire)?, cold);
    println!(
        "fetched {}B decompressed, recomputed={} — trust checks run on raw bytes",
        cold_hit.bytes.len(),
        cold_hit.recomputed
    );
    Ok(())
}
