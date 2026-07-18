//! # rv-onecontrol
//!
//! A reverse-engineered client for the Lippert **OneControl** / **MyRV** RV
//! automation gateway, as spoken over its local WiFi access point.
//!
//! The mobile app joins the coach's `MyRV_*` WiFi network and opens a single
//! long-lived TCP connection to the gateway on **port 6969**, over which it
//! exchanges short `0x00`-delimited frames (a CAN/RV-C-style bus bridged to
//! TCP). This crate implements that framing, the CRC-8 trailer, and the
//! device set-state command, plus a small CLI (`onecontrol`).
//!
//! Everything here was derived from packet captures, not vendor docs. See the
//! README for the confidence level of each piece and how to validate it on
//! your own coach.
//!
//! ```no_run
//! use rv_onecontrol::{client::Client, protocol::WATER_PUMP};
//!
//! let mut c = Client::connect("192.168.1.1:6969")?;
//! c.set_state(WATER_PUMP, true)?;   // pump on
//! # Ok::<(), std::io::Error>(())
//! ```

pub mod client;
pub mod crc;
pub mod frame;
pub mod protocol;
