# Analysis scripts

Pure-Python (stdlib only) scripts used to reverse-engineer the protocol from a
decrypted packet capture. Set each script's `PATH` constant to your
`*-dec.pcap` (see ../docs/PROTOCOL.md for how to decrypt the original pcapng).

- `parse.py`    — dump port-6969 TCP payloads
- `frames.py`   — reassemble + split on 0x00, tally opcodes, list rare frames
- `timeline.py` — chronological command timeline with telemetry context
- `crc.py`      — brute-force the CRC-8 parameters from the 8 command frames
