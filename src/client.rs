//! Blocking TCP client for the OneControl / MyRvLink gateway.

use std::io::{self, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::time::Duration;

use crate::cobs::{self, Decoder};
use crate::protocol::{self, Device};

/// Default gateway endpoint observed in the capture.
pub const DEFAULT_ADDR: &str = "192.168.1.1:6969";

pub struct Client {
    stream: TcpStream,
    decoder: Decoder,
}

impl Client {
    /// Connect to the gateway.
    pub fn connect<A: ToSocketAddrs>(addr: A) -> io::Result<Self> {
        let stream = TcpStream::connect(addr)?;
        stream.set_nodelay(true).ok();
        Ok(Client {
            stream,
            decoder: Decoder::new(),
        })
    }

    fn send_wire(&mut self, wire: &[u8]) -> io::Result<()> {
        self.stream.write_all(wire)?;
        self.stream.flush()
    }

    /// Send a raw MyRvLink payload (without CRC/framing — this adds both).
    pub fn send_payload(&mut self, payload: &[u8]) -> io::Result<()> {
        self.send_wire(&cobs::encode(payload))
    }

    /// Send the app's connect/subscribe handshake (see
    /// [`protocol::SUBSCRIBE_PAYLOADS`]) to make the gateway stream the device
    /// table. Experimental / capture-specific.
    pub fn subscribe(&mut self) -> io::Result<()> {
        for p in protocol::SUBSCRIBE_PAYLOADS {
            self.send_payload(p)?;
        }
        Ok(())
    }

    /// Set a device on or off (default device table id).
    pub fn set_state(&mut self, device: Device, on: bool) -> io::Result<()> {
        self.send_wire(&protocol::set_state_wire(device, on))
    }

    /// Read raw socket bytes for `dur`, invoking `on_bytes` for each chunk.
    /// Unlike [`Self::read_payloads_for`] this does no COBS decoding, so it
    /// captures frames the decoder would drop (e.g. the device table).
    pub fn read_raw_for<F: FnMut(&[u8])>(
        &mut self,
        dur: Duration,
        mut on_bytes: F,
    ) -> io::Result<()> {
        self.stream
            .set_read_timeout(Some(Duration::from_millis(250)))?;
        let deadline = std::time::Instant::now() + dur;
        let mut buf = [0u8; 4096];
        while std::time::Instant::now() < deadline {
            match self.stream.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => on_bytes(&buf[..n]),
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => continue,
                Err(e) if e.kind() == io::ErrorKind::TimedOut => continue,
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }

    /// Read for `dur`, invoking `on_payload` for every complete, CRC-valid
    /// MyRvLink payload received. Useful for `monitor` and for discovering
    /// device ids / the device table id.
    pub fn read_payloads_for<F: FnMut(&[u8])>(
        &mut self,
        dur: Duration,
        mut on_payload: F,
    ) -> io::Result<()> {
        self.stream
            .set_read_timeout(Some(Duration::from_millis(250)))?;
        let deadline = std::time::Instant::now() + dur;
        let mut buf = [0u8; 4096];
        while std::time::Instant::now() < deadline {
            match self.stream.read(&mut buf) {
                Ok(0) => break, // connection closed
                Ok(n) => {
                    for p in self.decoder.push(&buf[..n]) {
                        on_payload(&p);
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => continue,
                Err(e) if e.kind() == io::ErrorKind::TimedOut => continue,
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }
}
