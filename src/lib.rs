//! # rv-onecontrol
//!
//! A reverse-engineered client for the Lippert **OneControl** / **MyRV** RV
//! automation gateway, as spoken over its local WiFi access point.
//!
//! The mobile app joins the coach's `MyRV_*` WiFi network and opens a single
//! long-lived TCP connection to the gateway on **port 6969**, over which it
//! exchanges **IDS-CAN** messages framed with a custom **COBS** transport
//! (`0x00`-delimited, CRC-8 trailer). IDS-CAN is Lippert's RV-C-style vehicle
//! bus, here bridged onto TCP.
//!
//! This crate implements the COBS transport ([`cobs`]), the CRC-8 ([`crc`]),
//! the IDS-CAN session and command layer ([`session`], [`command`]), device
//! descriptors ([`descriptors`]), a blocking TCP client ([`client`]), and a
//! small CLI (`onecontrol`).
//!
//! The transport and command model were recovered from static analysis of the
//! official app and validated live on the coach; the encoder reproduces the
//! reference capture's frames byte-for-byte. Device ids are per-coach (enumerate
//! them with `onecontrol devices`). Note a **newer gateway generation
//! (MyRvLink)** exists that this crate detects but does not command — see the
//! README's compatibility section.
//!
//! ```no_run
//! use rv_onecontrol::{client::Client, protocol::WATER_PUMP};
//!
//! let mut c = Client::connect("192.168.1.1:6969")?;
//! c.set_state(WATER_PUMP, true)?;   // pump on
//! # Ok::<(), std::io::Error>(())
//! ```

pub mod client;
pub mod cobs;
pub mod command;
pub mod config;
pub mod crc;
pub mod descriptors;
pub mod discover;
pub mod protocol;
pub mod session;
pub mod status;
