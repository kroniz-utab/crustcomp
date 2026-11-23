# CrustComP Migration Map

**Goal:** Build **CrustComP**, a modular, low-footprint, pure-Rust replacement for **SeisComP** (`v7.5.0`), starting with **SeedCrust** (SeedLink v3/v4 server) and followed by the `crustcomp` plugin supervisor and acquisition/processing plugins (`crustarc`, `crust-watcher`, `crust-bus`, `crust-inv`, `crust-pick`, `crust-loc`, `crust-amp`, `crust-mag`, `crust-event`).

Reference oracle (kept untouched): `/home/utabdev/seis-project/seiscomp`

## Index

- Architectural Decisions: [DECISIONS.md](file:///home/utabdev/seis-project/crustcomp/rust/DECISIONS.md)
- Domain Glossary: [GLOSSARY.md](file:///home/utabdev/seis-project/crustcomp/rust/GLOSSARY.md)
- Master Plan: [PLAN.md](file:///home/utabdev/seis-project/crustcomp/docs/PLAN.md)
- Research Notes:
  - [seiscomp-architecture.md](file:///home/utabdev/seis-project/crustcomp/docs/research/seiscomp-architecture.md)
  - [seedlink-protocol-and-mseed.md](file:///home/utabdev/seis-project/crustcomp/docs/research/seedlink-protocol-and-mseed.md)
  - [modular-plugin-ipc.md](file:///home/utabdev/seis-project/crustcomp/docs/research/modular-plugin-ipc.md)

## Unit Plan & Claim Table (Phases 0 & 1)

| Wave | Unit / Crate | Oracle / Reference Source | Verification Method | Status | Session / Notes |
| ---: | :--- | :--- | :--- | :--- | :--- |
| 0 | `Phase 0: Reference Clone & Baseline` | `SeisComP/seedlink` (`v7`), `SeisComP/extras` (`v7`), local `libmseed 3.1.11` | `git clone --depth 1` into `seiscomp/src/base/` + `rust-anything` baseline | `open` | Blocked on Phase 0 user decisions (`DECISIONS.md`) |
| 1A | `crates/crust-mseed` | `seiscomp/src/system/libs/3rd-party/libmseed/` (`3.1.11`) | `rust-anything` C-ABI differential verification (`crc32c`, `lookup`, `packdata`, `unpackdata`, `pack`, `unpack`, `selection`, `parseutils`) + unit/fuzz tests | `open` | Pure Rust miniSEED v2/v3 + Steim-1/2 + CRC-32C |
| 1B | `crates/crust-slink-proto` | FDSN SeedLink v4 spec + `SeisComP/seedlink` (`libslink`) | Protocol frame/command characterization + differential codec tests | `open` | v3.1 (`SL`/`SLINFO`) & v4.0 (`SE` 17-byte LE) |
| 1C | `crates/crust-ring` | `SeisComP/seedlink` (`BufferStore`) + `EarthScope/ringserver` semantics | Crash-recovery, wraparound, & lock-free SPMC concurrency tests | `open` | `mmap` disk segments + atomic SHM reader index |
| 1D | `plugins/seedcrust` (core daemon) | `SeisComP/seedlink` (`apps/seedlink/seedlink.cc`) | Black-box TCP/TLS protocol replay (`rust/app-cases/`) against `seedlink`, `slinktool`, `ObsPy` | `open` | TCP `18000`, TLS `18500` (`rustls`), UDS `seedcrust.sock` |
| 1E | `plugins/seedcrust` (sources & StreamProcessor) | `SeisComP/seedlink` (`chain_plugin`, `mseedscan_plugin`, `mseedfifo_plugin`, `plugin.h` fd 63) | Differential ingestion & raw-to-miniSEED packing tests | `open` | Native async sources + optional legacy fd 63 shim |
| 1F | `SeedCrust Interop & Benchmark Gate` | `slinktool`, `slarchive`, `ObsPy`, SeisComP `seedlink` | End-to-end replay suite + RSS & throughput benchmark | `open` | Phase 1 completion checkpoint |

### Planned Future Phases (Queued After Phase 1 Gate)

| Phase | Unit / Plugin | Replaces | Status |
| ---: | :--- | :--- | :--- |
| 2 | `bins/crustcomp` + `crates/crust-config` + `crates/crust-ipc` + `crates/crust-plugin-sdk` | `seiscomp` Python CLI, `kernel.py`, `trylock`/`waitlock`, `Seiscomp::Config` | `open` |
| 3 | `plugins/crustarc` | `slarchive` (`SeisComP/seedlink`) | `open` |
| 3 | `plugins/crust-watcher` | `slmon` (`SeisComP/extras`) | `open` |
| 4 | `plugins/crust-bus` + `plugins/crust-inv` | `scmaster`, `scinv` (`SeisComP/common`, `SeisComP/main`) | `open` |
| 5 | `plugins/crust-pick`, `crust-loc`, `crust-amp`, `crust-mag`, `crust-event`, `crust-fdsnws` | `scautopick`, `scautoloc`, `scamp`, `scmag`, `scevent`, `fdsnws` | `open` |

## Open Questions

Awaiting Round 1 user grilling responses on `ADR-001` through `ADR-007` in [DECISIONS.md](file:///home/utabdev/seis-project/crustcomp/rust/DECISIONS.md).

## Explicitly Out of Scope

- Desktop Qt4/Qt5 graphical user interfaces (`scconfig`, `scolv`, `scrttv`, `scmv`) — CrustComP targets headless server/edge acquisition and processing nodes plus web-based monitoring (`crust-watcher`).
- Modifying or building inside `/home/utabdev/seis-project/seiscomp` (kept solely as a read-only reference and oracle).
