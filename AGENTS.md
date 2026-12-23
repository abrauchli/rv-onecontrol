# rv-onecontrol

Rust client and CLI (`onecontrol`) for the Lippert OneControl / MyRV gateway over
the coach's WiFi. Public repository, published on crates.io. `README.md` is for RV
owners, `docs/TECHNICAL.md` for developers, `docs/RE-STATUS.md` says which parts of
the protocol are confirmed.

## Safety

The gateway moves real hardware: awnings, slides, jacks, a generator, heaters.

- Never connect to a gateway, run `onecontrol discover` or
  `scripts/rv-lan-access.sh`, or send a command unless the owner asks for it.
  Everything else is tested against the fake gateway on the loopback interface
  (`tests/common/mod.rs`).
- A session acknowledgement doesn't prove that a command worked. Only the device's
  own status does (`command::confirmed_by`).
- Don't invent protocol details. What isn't in the docs or a capture goes under
  "Open questions" in `docs/RE-STATUS.md`, to be checked on the coach.

## Build and test

```sh
cargo test                       # the CLI tests listen for seconds, as the tool does
cargo clippy --all-targets -- -D warnings
bash -n scripts/*.sh
```

`rust-version` in `Cargo.toml` is tested in CI.

## Layout

- `src/cobs.rs`, `src/crc.rs` transport; `src/session.rs` CAN frames and the
  session handshake; `src/command.rs` command values; `src/descriptors.rs` device
  types and names; `src/status.rs` status decoding and rendering.
- `src/client.rs` the TCP client. Read everything you need from the stream in one
  pass (`Client::survey`): the gateway sends a burst right after connect, and an
  earlier pass swallows it.
- `src/protocol.rs` byte builders from the first captures, on a model that turned
  out wrong. Public API, unused by the CLI; don't build on it.
- `src/bin/onecontrol.rs` the CLI. A command that failed must not exit with 0.
- `analysis/` scripts that read a decrypted capture. Captures stay out of git.

## Release

Set the version in `Cargo.toml` and `Cargo.lock`, commit, and push an annotated tag
`vX.Y.Z` whose message is the changelog. CI then publishes to crates.io, which
can't be undone: only on the owner's word.
