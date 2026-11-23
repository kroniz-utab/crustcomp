# SeedCrust — Parked Design Frontier (Separate Plugin Repository)

**Status:** Parked until `crustcomp` core (CLI, Supervisor, `crust-config`, `crust-inventory`, `crust-ipc`, `crust-plugin-sdk`, and plugin template/installer) is complete.

Per [ADR-0009](file:///home/utabdev/seis-project/crustcomp/docs/adr/0009-marketplace-plugin-distribution.md), **SeedCrust** will be developed outside `crustcomp` core inside a Plugin **Marketplace** repository (alongside companion Plugins such as `crustarc` and `crust-watcher`, or in its own Marketplace repo) consuming `crust-plugin-sdk` and installed selectively via `crustcomp plugin install seedcrust@<marketplace>`.

## Saved Research & Reference Pointers

- Primary-source SeedLink v3.1 & FDSN v4.0 wire specs, `SeisComP/seedlink` internals, `libmseed 3.1.11` (`rust-anything` analysis), and Rust crate evaluation: [seedlink-protocol-and-mseed.md](file:///home/utabdev/seis-project/crustcomp/docs/research/seedlink-protocol-and-mseed.md).

## Open Brainstorming Frontier (To Revisit When Starting `seedcrust`)

1. **S1 — Canonical Stream Identity (`SourceId` vs. NSLC):** Use FDSN `SourceId` internally everywhere, converting to/from 4-part NSLC strictly at SeedLink v3 and SDS boundaries.
2. **S2 — Protocol Versions:** Dual-mode SeedLink v3.1 (TCP `18000`, 520-byte `"SL"` frames, 24-bit hex seq, XML `INFO`, miniSEED v2) and FDSN SeedLink v4.0 (TCP `18000` + TLS `18500` via `rustls`, 17-byte `"SE"` LE frames, 64-bit seq, JSON `INFO`, miniSEED v2 & v3).
3. **S3 — Pure Rust `crust-mseed` + `$rust-anything` Oracle:** Pure Rust miniSEED v2/v3 & SeedLink codecs verified bit-for-bit against local Apache-2.0 C `seiscomp/src/system/libs/3rd-party/libmseed` (`v3.1.11`) via `$rust-anything`.
4. **S4 — Persistent `mmap` Ringbuffer:** Crash-recoverable circular disk segments with lock-free SPMC shared-memory readers for co-located Plugins (`crustarc`, `crust-watcher`).
5. **S5 — Ingestion Sources & Legacy `fd 63` Shim:** Native async `chain`, `mseedscan`, and `mseedfifo`/UDS sources first, plus an optional legacy SeisComP `fd 63` (`plugin.h` v3) bridge + FIR `StreamProcessor`.
6. **S6 — Reference Clone & Interop Gate:** Shallow-clone `SeisComP/seedlink` (`v7`) as read-only reference for `$rust-anything` analysis and black-box interop testing against `slinktool`, `slarchive`, and `ObsPy`.
