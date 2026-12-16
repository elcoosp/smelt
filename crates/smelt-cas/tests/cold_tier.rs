//! Cold-tier acceptance tests: the remote CAS stores cold records
//! zstd-compressed and serves them decompressed.
//!
//! These pin the plan's §2.2.5 cold-tier sentence, quoted verbatim from
//! `docs/ARCHITECTURE.md`:
//!
//! > "Cold tier zstd; edit-loop records raw."
//!
//! The seam: [`ShardBuilder::push_cold`] stores a record's payload
//! zstd-compressed on the wire and marks the statement entry with the cold
//! bit; edit-loop records stay raw through [`ShardBuilder::push`]. Fetch
//! keeps the plan's check order over a cold record: the record checksum
//! covers the wire bytes (transport integrity), the frame decompresses, and
//! the sampled recompute verifies the *decompressed* payload against its
//! content key — a lying publisher cannot hide behind compression. The
//! planted control re-signs a statement over a corrupted cold frame with a
//! fixed CRC: fetch must fail, never serve wrong bytes (§3.6 invariant 5).

use smelt_cas::{
    COLD_LEVEL, COLD_MAGIC, COLD_WIRE_VERSION, ColdHeader, Error, Key, MachineScan, Recompute,
    ShardBuilder, SigningKey, Statement, Tag, cold_compress, cold_decompress, crc32c,
    place_is_cold, unpack_place,
};

const RAW: u16 = Tag::Blob.pack(false);

fn key() -> SigningKey {
    let mut raw = [0_u8; 32];
    raw[0] = 7;
    SigningKey::from_bytes(raw)
}

fn machine_root() -> MachineScan {
    MachineScan::with_denied(vec![b"/machine/alice".to_vec()])
}

/// Compressible payload: repeated 64-byte blocks, the shape of cold build
/// outputs. Compression must earn its keep on it.
fn payload(label: &[u8]) -> Vec<u8> {
    let block = [label[0]; 64];
    label.iter().copied().chain(block).chain(block).collect()
}

#[test]
fn cold_records_round_trip_through_the_shard() {
    // Plan: "Cold tier zstd; edit-loop records raw."
    let signing = key();
    let mut builder = ShardBuilder::new(machine_root());

    // The edit-loop record stays raw.
    let edit_body = payload(b"e");
    let edit_key = Key::of(&edit_body);
    builder.push(edit_key, RAW, &edit_body).unwrap();

    // The cold record is compressed on the wire.
    let cold_body = payload(b"c");
    let cold_key = Key::of(&cold_body);
    builder.push_cold(cold_key, RAW, &cold_body).unwrap();

    let (statement, shard) = builder.finish(&signing).unwrap();
    let verified =
        smelt_cas::open_statement(&statement.encode(), &signing.verifying_key()).unwrap();

    // The statement marks exactly one entry cold.
    let cold_entry = verified
        .entries()
        .iter()
        .find(|entry| entry.key == *cold_key.as_bytes())
        .expect("the cold record is claimed");
    assert!(
        place_is_cold(cold_entry.place),
        "the cold record's entry must carry the cold bit"
    );
    let edit_entry = verified
        .entries()
        .iter()
        .find(|entry| entry.key == *edit_key.as_bytes())
        .expect("the edit-loop record is claimed");
    assert!(
        !place_is_cold(edit_entry.place),
        "the edit-loop record must stay raw"
    );

    // The cold payload on the wire is zstd-compressed and smaller.
    let (offset, _tag) = unpack_place(cold_entry.place);
    let offset = usize::try_from(offset).unwrap();
    let len = usize::try_from(cold_entry.len).unwrap();
    let wire = &shard[offset..offset + len];
    assert_eq!(&wire[..4], COLD_MAGIC, "the cold payload is framed");
    assert!(
        wire.len() < cold_body.len(),
        "compression must shrink a compressible payload: {} vs {}",
        wire.len(),
        cold_body.len()
    );

    // Fetch serves the decompressed bytes and recomputes them against the
    // key: compression never weakens the trust model.
    let hit = verified
        .fetch(&shard, &cold_key, &Recompute::Always)
        .unwrap()
        .expect("the cold record is claimed");
    assert_eq!(hit.bytes, cold_body);
    assert!(hit.recomputed);
    let edit_hit = verified
        .fetch(&shard, &edit_key, &Recompute::Always)
        .unwrap()
        .expect("the edit-loop record is claimed");
    assert_eq!(edit_hit.bytes, edit_body);
    assert!(edit_hit.recomputed);
}

#[test]
fn the_cold_wire_self_describes_its_raw_length() {
    let raw = payload(b"h");
    let wire = cold_compress(&raw).unwrap();
    assert_eq!(&wire[..4], COLD_MAGIC);
    let header = ColdHeader::decode(&wire).unwrap();
    assert_eq!(header.raw_len, u64::try_from(raw.len()).unwrap());
    assert_eq!(header.version, COLD_WIRE_VERSION);
    assert_eq!(cold_decompress(&wire).unwrap(), raw);

    // Empty and large raw payloads round-trip too.
    assert_eq!(
        cold_decompress(&cold_compress(&[]).unwrap()).unwrap(),
        Vec::<u8>::new()
    );
    let big = vec![7_u8; 100_000];
    assert_eq!(cold_decompress(&cold_compress(&big).unwrap()).unwrap(), big);

    // A raw payload is not a cold frame; a wrong version is not accepted;
    // a truncated frame and a wrong raw length both fail.
    assert_eq!(
        cold_decompress(&raw).unwrap_err(),
        Error::Cold,
        "a raw payload must not decompress"
    );
    let mut wrong_version = wire.clone();
    wrong_version[4..8].copy_from_slice(&(COLD_WIRE_VERSION + 1).to_le_bytes());
    assert_eq!(cold_decompress(&wrong_version).unwrap_err(), Error::Cold);
    assert_eq!(
        cold_decompress(&wire[..wire.len() - 1]).unwrap_err(),
        Error::Cold
    );
    let _wrong_len = wire.clone();
    let mut header = ColdHeader::decode(&wire).unwrap();
    header.raw_len += 1;
    let tail = &wire[16..];
    let mut reframed = Vec::new();
    reframed.extend_from_slice(COLD_MAGIC);
    reframed.extend_from_slice(&header.version.to_le_bytes());
    reframed.extend_from_slice(&header.raw_len.to_le_bytes());
    reframed.extend_from_slice(tail);
    assert_eq!(cold_decompress(&reframed).unwrap_err(), Error::Cold);
    // The bench measures level 3; the wire does not depend on it.
    assert_eq!(COLD_LEVEL, 3);
}

#[test]
fn a_tampered_cold_frame_is_never_served() {
    // Planted control (§3.7): a lying publisher corrupts the compressed
    // frame and re-signs the statement with the CRC recomputed over the
    // corrupt wire bytes. Transport checks pass; the frame must still not
    // be served: decompression fails, or the recompute rejects the garbage
    // — never wrong bytes.
    let signing = key();
    let cold_body = payload(b"t");
    let cold_key = Key::of(&cold_body);
    let mut builder = ShardBuilder::new(machine_root());
    builder.push_cold(cold_key, RAW, &cold_body).unwrap();
    let (statement, mut shard) = builder.finish(&signing).unwrap();

    // Corrupt one byte deep inside the compressed frame.
    let verified_plain =
        smelt_cas::open_statement(&statement.encode(), &signing.verifying_key()).unwrap();
    let entry = verified_plain
        .entries()
        .iter()
        .find(|entry| entry.key == *cold_key.as_bytes())
        .copied()
        .unwrap();
    let (offset, _tag) = unpack_place(entry.place);
    let offset = usize::try_from(offset).unwrap();
    let frame_byte = offset + 16 + 4;
    shard[frame_byte] ^= 0xFF;

    // Rebuild the statement with the CRC fixed over the corrupt wire bytes,
    // then re-sign: every transport check now passes.
    let mut entries = verified_plain.entries().to_vec();
    for candidate in &mut entries {
        if candidate.key == *cold_key.as_bytes() {
            let (place_offset, tag) = unpack_place(candidate.place);
            let place_offset = usize::try_from(place_offset).unwrap();
            let place_len = usize::try_from(candidate.len).unwrap();
            candidate.crc = crc32c(
                &candidate
                    .key
                    .iter()
                    .copied()
                    .chain(tag.to_le_bytes())
                    .chain(
                        shard[place_offset..place_offset + place_len]
                            .iter()
                            .copied(),
                    )
                    .collect::<Vec<u8>>(),
            );
        }
    }
    let fixed = Statement::build(entries).unwrap();
    let mut signed = fixed;
    signed.sign(&signing);
    let verified = smelt_cas::open_statement(&signed.encode(), &signing.verifying_key()).unwrap();

    let result = verified.fetch(&shard, &cold_key, &Recompute::Always);
    match result {
        Err(Error::Cold | Error::Recompute | Error::Integrity) => {}
        Ok(Some(hit)) => {
            panic!("a corrupted cold frame must not be served: {:?}", hit.bytes)
        }
        Ok(None) => panic!("a claimed record must not vanish"),
        Err(other) => panic!("unexpected error class: {other:?}"),
    }
}
