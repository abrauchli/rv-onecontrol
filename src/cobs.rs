//! OneControl gateway transport framing: a custom COBS variant with a CRC-8 trailer.
//!
//! Ported directly from the official app's `IDS.Portable.Common.COBS`
//! (`CobsEncoder`/`CobsDecoder`, constructed as `numDataBits = 6`, `useCrc =
//! true`, frame byte `0x00`). Both the Wi-Fi (this crate) and BLE transports
//! wrap IDS-CAN payloads in this `CobsStream`.
//!
//! It is *not* standard COBS. Each code byte packs two counts using
//! `numDataBits = 6`:
//! - low 6 bits = number of literal (non-zero) data bytes that follow;
//! - each `0x40` (`1 << 6`) of the remaining value = one `0x00` byte emitted
//!   after those literals (run-length for zeros).
//!
//! A frame on the wire is: `0x00` (start) `<code><data>…` `0x00` (end), and the
//! last decoded byte is a CRC-8 ([`crate::crc::crc8`]) over everything before
//! it. Encoding [`encode`] reproduces the reference capture's command frames
//! byte-for-byte (see `tests/protocol.rs`).

use crate::crc::crc8;

const FRAME: u8 = 0x00;
const DATA_BITS: u32 = 6;
const LSB: i32 = 1 << DATA_BITS; // 64
const MAX_DATA: i32 = LSB - 1; // 63 literal bytes per block
const MAX_COMPRESSED: i32 = 255 - MAX_DATA; // 192

/// COBS-encode `payload` into a complete wire frame: a leading `0x00`, the
/// encoded `payload` + CRC-8, and a trailing `0x00`.
pub fn encode(payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(payload.len() + 4);
    out.push(FRAME); // prepend start frame

    let crc = crc8(payload);
    let count = payload.len();
    let total = count + 1; // + CRC byte

    let byte_at = |i: usize| -> u8 {
        if i < count {
            payload[i]
        } else {
            crc
        }
    };

    let mut i = 0usize;
    while i < total {
        let code_pos = out.len();
        out.push(0xFF); // placeholder
        let mut n6: i32 = 0;

        // literal (non-zero) bytes
        while i < total {
            let b = byte_at(i);
            if b == FRAME {
                break;
            }
            i += 1;
            out.push(b);
            n6 += 1;
            if n6 >= MAX_DATA {
                break;
            }
        }
        // run of zero bytes
        while i < total && byte_at(i) == FRAME {
            i += 1;
            n6 += LSB;
            if n6 >= MAX_COMPRESSED {
                break;
            }
        }
        out[code_pos] = n6 as u8;
    }

    out.push(FRAME); // trailing delimiter
    out
}

/// Streaming COBS decoder. Feed bytes as they arrive; it yields decoded
/// payloads (CRC verified and stripped). Frames that fail CRC or are malformed
/// are dropped.
#[derive(Default)]
pub struct Decoder {
    code: i32,
    out: Vec<u8>,
}

impl Decoder {
    pub fn new() -> Self {
        Self {
            code: 0,
            out: Vec::new(),
        }
    }

    fn reset(&mut self) {
        self.code = 0;
        self.out.clear();
    }

    /// Push received bytes; returns any complete, CRC-valid payloads.
    pub fn push(&mut self, bytes: &[u8]) -> Vec<Vec<u8>> {
        let mut frames = Vec::new();
        for &b in bytes {
            if let Some(p) = self.byte(b) {
                frames.push(p);
            }
        }
        frames
    }

    fn byte(&mut self, b: u8) -> Option<Vec<u8>> {
        if b == FRAME {
            let result = if self.code == 0 && self.out.len() > 1 {
                let got = *self.out.last().unwrap();
                let body = &self.out[..self.out.len() - 1];
                if crc8(body) == got {
                    Some(body.to_vec())
                } else {
                    None
                }
            } else {
                None
            };
            self.reset();
            return result;
        }

        if self.code <= 0 {
            self.code = b as i32;
        } else {
            self.code -= 1;
            self.out.push(b);
        }
        if self.code & MAX_DATA == 0 {
            while self.code > 0 {
                self.out.push(FRAME);
                self.code -= LSB;
            }
        }
        None
    }
}
