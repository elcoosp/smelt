//! CRC32C (Castagnoli), the checksum on head slots, segments, and index entries.
//!
//! Slice-by-8 over eight precomputed tables. [`Hasher`] streams several slices
//! without allocating a concatenation, which is the hot path for index checks.

use std::sync::LazyLock;

/// Reflected Castagnoli polynomial.
const POLY: u32 = 0x82F6_3B78;

fn byte_index(index: u8) -> usize {
    usize::from(index)
}

fn tables() -> [[u32; 256]; 8] {
    let mut out = [[0_u32; 256]; 8];
    let mut index = 0_u8;
    loop {
        let mut crc = u32::from(index);
        let mut bit = 0_u32;
        while bit < 8 {
            if crc & 1 == 1 {
                crc = (crc >> 1) ^ POLY;
            } else {
                crc >>= 1;
            }
            bit += 1;
        }
        out[0][byte_index(index)] = crc;
        if index == 255 {
            break;
        }
        index += 1;
    }
    let mut table = 1_u8;
    while table < 8 {
        let mut index = 0_u8;
        loop {
            let prior = out[byte_index(table - 1)][byte_index(index)];
            let low = u8::try_from(prior & 0xFF).unwrap_or(0);
            out[byte_index(table)][byte_index(index)] = (prior >> 8) ^ out[0][byte_index(low)];
            if index == 255 {
                break;
            }
            index += 1;
        }
        table += 1;
    }
    out
}

static TABLES: LazyLock<[[u32; 256]; 8]> = LazyLock::new(tables);

fn lane(mixed: u64, shift: u32) -> usize {
    let masked = (mixed >> shift) & 0xFF;
    usize::from(u8::try_from(masked).unwrap_or(0))
}

/// Streaming CRC32C.
#[derive(Clone, Debug)]
pub struct Hasher {
    state: u32,
    pending: [u8; 8],
    filled: usize,
}

impl Default for Hasher {
    fn default() -> Self {
        Self::new()
    }
}

impl Hasher {
    /// Starts from the Castagnoli initial value.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            state: !0,
            pending: [0; 8],
            filled: 0,
        }
    }

    /// Absorbs `data`.
    pub fn update(&mut self, mut data: &[u8]) {
        if self.filled > 0 {
            let need = 8 - self.filled;
            let take = need.min(data.len());
            self.pending[self.filled..self.filled + take].copy_from_slice(&data[..take]);
            self.filled += take;
            data = &data[take..];
            if self.filled == 8 {
                self.consume_word(self.pending);
                self.filled = 0;
            }
        }
        while data.len() >= 8 {
            let mut word = [0_u8; 8];
            word.copy_from_slice(&data[..8]);
            self.consume_word(word);
            data = &data[8..];
        }
        if !data.is_empty() {
            self.pending[..data.len()].copy_from_slice(data);
            self.filled = data.len();
        }
    }

    /// Finishes and returns the checksum. The hasher is left in the initial state.
    #[must_use]
    pub fn finish(&mut self) -> u32 {
        let filled = self.filled;
        if filled > 0 {
            let pending = self.pending;
            for &byte in pending.iter().take(filled) {
                self.consume_byte(byte);
            }
            self.filled = 0;
        }
        let out = !self.state;
        self.state = !0;
        out
    }

    fn consume_word(&mut self, word: [u8; 8]) {
        let mixed = u64::from_le_bytes(word) ^ u64::from(self.state);
        self.state = TABLES[7][lane(mixed, 0)]
            ^ TABLES[6][lane(mixed, 8)]
            ^ TABLES[5][lane(mixed, 16)]
            ^ TABLES[4][lane(mixed, 24)]
            ^ TABLES[3][lane(mixed, 32)]
            ^ TABLES[2][lane(mixed, 40)]
            ^ TABLES[1][lane(mixed, 48)]
            ^ TABLES[0][lane(mixed, 56)];
    }

    fn consume_byte(&mut self, byte: u8) {
        let mixed = (self.state ^ u32::from(byte)) & 0xFF;
        let idx = usize::from(u8::try_from(mixed).unwrap_or(0));
        self.state = TABLES[0][idx] ^ (self.state >> 8);
    }
}

/// CRC32C of `data`, with the usual `0xFFFF_FFFF` initial and final xor.
#[must_use]
pub fn crc32c(data: &[u8]) -> u32 {
    let mut hasher = Hasher::new();
    hasher.update(data);
    hasher.finish()
}

/// CRC32C of several slices, in order, without concatenating them.
#[must_use]
pub fn crc32c_parts(parts: &[&[u8]]) -> u32 {
    let mut hasher = Hasher::new();
    for part in parts {
        hasher.update(part);
    }
    hasher.finish()
}

#[cfg(test)]
mod tests {
    use super::{crc32c, crc32c_parts};

    #[test]
    fn checks_the_castagnoli_vector() {
        assert_eq!(crc32c(b"123456789"), 0xE306_9283);
    }

    #[test]
    fn empty_input_is_zero() {
        assert_eq!(crc32c(b""), 0);
    }

    #[test]
    fn split_parts_match_the_joined_buffer() {
        let joined = crc32c(b"abcdefghijklmnop");
        let split = crc32c_parts(&[b"abc", b"defghij", b"klmnop"]);
        assert_eq!(joined, split);
    }
}
