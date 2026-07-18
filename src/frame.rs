//! Framing for the OneControl gateway stream.
//!
//! The gateway multiplexes many messages over a single long-lived TCP
//! connection (default `192.168.1.1:6969`). Each message is a short byte
//! string delimited by `0x00`. On the wire the app brackets every frame with a
//! delimiter on *both* sides, so back-to-back frames appear as `00 <f> 00 00
//! <f> 00`. We reproduce that on send and tolerate empty frames on receive.
//!
//! NOTE: a raw `0x00` byte inside a frame's payload would collide with the
//! delimiter. No escaping mechanism was observed in the reference capture
//! (none of the decoded frames contained a `0x00`). [`encode`] therefore
//! rejects frames containing `0x00` rather than emit something the gateway
//! might mis-parse. If you ever hit that, an escaping scheme (likely COBS)
//! still needs to be reverse-engineered.

pub const DELIMITER: u8 = 0x00;

/// Error returned when a frame cannot be encoded for the wire.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FrameError {
    /// The frame contains a `0x00` byte, which collides with the delimiter.
    ContainsDelimiter,
}

impl std::fmt::Display for FrameError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            FrameError::ContainsDelimiter => {
                write!(f, "frame contains a 0x00 byte and cannot be delimited")
            }
        }
    }
}

impl std::error::Error for FrameError {}

/// Wrap a single frame for transmission: `0x00 <frame> 0x00`.
pub fn encode(frame: &[u8]) -> Result<Vec<u8>, FrameError> {
    if frame.contains(&DELIMITER) {
        return Err(FrameError::ContainsDelimiter);
    }
    let mut out = Vec::with_capacity(frame.len() + 2);
    out.push(DELIMITER);
    out.extend_from_slice(frame);
    out.push(DELIMITER);
    Ok(out)
}

/// Incremental de-framer. Feed it bytes as they arrive from the socket and it
/// yields complete frames (empty runs between delimiters are dropped).
#[derive(Default)]
pub struct Decoder {
    buf: Vec<u8>,
}

impl Decoder {
    pub fn new() -> Self {
        Self { buf: Vec::new() }
    }

    /// Push received bytes and drain any complete frames.
    pub fn push(&mut self, bytes: &[u8]) -> Vec<Vec<u8>> {
        self.buf.extend_from_slice(bytes);
        let mut frames = Vec::new();
        let mut start = 0usize;
        for i in 0..self.buf.len() {
            if self.buf[i] == DELIMITER {
                if i > start {
                    frames.push(self.buf[start..i].to_vec());
                }
                start = i + 1;
            }
        }
        // Keep the unterminated tail for the next call.
        self.buf.drain(..start);
        frames
    }
}
