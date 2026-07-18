//! Blocking TCP client for the OneControl gateway.

use std::io::{self, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::time::Duration;

use crate::frame::{self, Decoder};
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

    /// Send an already-delimited byte buffer.
    fn send_wire(&mut self, wire: &[u8]) -> io::Result<()> {
        self.stream.write_all(wire)?;
        self.stream.flush()
    }

    /// Send one keepalive/subscribe burst (all frames the app repeats).
    pub fn send_keepalive(&mut self) -> io::Result<()> {
        for f in protocol::KEEPALIVE_FRAMES {
            let wire = frame::encode(f).expect("keepalive frames are delimiter-free");
            self.send_wire(&wire)?;
        }
        Ok(())
    }

    /// Send a raw, undelimited frame (checksum included). The delimiter
    /// wrapping is added here.
    pub fn set_state_raw(&mut self, raw_frame: &[u8]) -> io::Result<()> {
        let wire =
            frame::encode(raw_frame).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        self.send_wire(&wire)
    }

    /// Set a device on or off.
    pub fn set_state(&mut self, device: Device, on: bool) -> io::Result<()> {
        let wire = protocol::set_state_wire(device, on)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        self.send_wire(&wire)
    }

    /// Read for `dur`, invoking `on_frame` for every complete frame received.
    /// Useful for `monitor` and for discovering device ids / the control handle.
    pub fn read_frames_for<F: FnMut(&[u8])>(
        &mut self,
        dur: Duration,
        mut on_frame: F,
    ) -> io::Result<()> {
        self.stream
            .set_read_timeout(Some(Duration::from_millis(250)))?;
        let deadline = std::time::Instant::now() + dur;
        let mut buf = [0u8; 4096];
        while std::time::Instant::now() < deadline {
            match self.stream.read(&mut buf) {
                Ok(0) => break, // connection closed
                Ok(n) => {
                    for f in self.decoder.push(&buf[..n]) {
                        on_frame(&f);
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
