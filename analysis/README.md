# Analysis scripts

Python scripts used to reverse-engineer the protocol from a decrypted packet
capture. They need only the standard library, except `extract_dlls.py`, which
needs `lz4` (`pip install lz4`).

Pass the capture as the argument, e.g. `python3 cobs_decode.py in-dec.pcap`
(default: `oc-dec.pcap` in the current folder). See ../docs/PROTOCOL.md for how to
decrypt the original pcapng.

Transport decoded:

- `cobs_decode.py` — the COBS + CRC-8 decoder, and the commands the phone sent
- `gw_analyze.py`  — what the gateway sent: device-table records, payload shapes

Raw frames, from before the transport was understood (split on 0x00 only):

- `parse.py`     — dump port-6969 TCP payloads
- `frames.py`    — tally opcodes, list rare frames
- `timeline.py`  — chronological command timeline with telemetry context
- `enumdev.py`   — frames with ASCII text (part numbers)
- `sensors.py`   — look for battery and tank values
- `telemetry.py` — status frames with few distinct values

No capture needed:

- `crc.py`          — brute-force the CRC-8 parameters from the 8 command frames
- `extract_dlls.py` — unpack the assemblies of the app; pass the path of
  `libassemblies.arm64-v8a.blob.so`
