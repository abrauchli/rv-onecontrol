//! CRC-8 used by the OneControl frame trailer.
//!
//! Recovered by brute-forcing the checksum byte of the eight `44 01` command
//! frames observed in a packet capture. The parameters that reproduce every
//! sample are a reflected CRC-8 with polynomial `0x31` (the Dallas/Maxim
//! family) and an initial value of `0x9B` computed over the *entire* frame
//! (including the constant `44 01 80 d6` header). See `tests/protocol.rs`.

const POLY: u8 = 0x31;
const INIT: u8 = 0x9B;

#[inline]
fn reflect8(mut b: u8) -> u8 {
    let mut r = 0u8;
    for _ in 0..8 {
        r = (r << 1) | (b & 1);
        b >>= 1;
    }
    r
}

/// Compute the OneControl frame checksum over `buf` (the frame bytes without
/// the trailing checksum).
pub fn crc8(buf: &[u8]) -> u8 {
    let mut crc = INIT;
    for &byte in buf {
        crc ^= reflect8(byte);
        for _ in 0..8 {
            crc = if crc & 0x80 != 0 {
                (crc << 1) ^ POLY
            } else {
                crc << 1
            };
        }
    }
    reflect8(crc)
}
