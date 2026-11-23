# Architectural Decision Records (ADRs)

Decisions follow the `rust-anything` whole-app ADR format. Rules are numbered sequentially and never renumbered; superseded decisions keep their number and reference their replacement.

---

## ADR-001: SeedLink Protocol Scope for SeedCrust (v3.1 + v4.0)
- **Status:** Proposed (awaiting user approval — Q1)
- **Context:** SeisComP v7 supports both SeedLink v3.1 (520-byte `"SL"` frames, XML `INFO`, 24-bit hex sequences) used by legacy clients (`slarchive`, `slinktool`, `ObsPy`, hardware chain feeds) and FDSN SeedLink v4.0 (17-byte `"SE"` LE frames, TLS on port `18500`, 64-bit decimal sequences, JSON `INFO`, miniSEED v2 & v3).
- **Proposed Decision:** Implement full SeedLink **v3.1 and v4.0** dual-mode support in `crates/crust-slink-proto` and `plugins/seedcrust` from day one (TCP `18000` negotiating v3/v4, TLS `18500` via `rustls` for v4).
- **Consequences:** Ensures drop-in compatibility with existing SeisComP deployments while supporting modern miniSEED v3 and TLS streaming without a later protocol rewrite.

## ADR-002: Clean-Room Pure Rust vs. Bundled C `libmseed` FFI
- **Status:** Proposed (awaiting user approval — Q2)
- **Context:** `seiscomp/src/system/libs/3rd-party/libmseed/` (`v3.1.11`, Apache-2.0) is C code with manual pointers, whereas SeisComP's own libraries are AGPL-3.0. Rust crates (`miniseed-rs`, `seedlink-rs-protocol`) exist at `0.x`, and `rust-anything` can characterize pure-Rust implementations directly against C `libmseed 3.1.11`.
- **Proposed Decision:** Implement `crust-mseed` and `crust-slink-proto` in **100% pure Rust (`#![forbid(unsafe_code)]` for parsers/codecs)** with zero runtime C FFI dependencies, using local C `libmseed 3.1.11` as a `rust-anything` characterization/differential test oracle. (Approve pure-Rust license choice: Apache-2.0 / MIT vs AGPL-3.0.)
- **Consequences:** Eliminates C toolchain runtime coupling and memory-safety risks on untrusted sockets while guaranteeing bit-level miniSEED v2/v3 parity with EarthScope `libmseed`.

## ADR-003: Modular Plugin Architecture & Installation Mechanism
- **Status:** Proposed (awaiting user approval — Q3)
- **Context:** The user requires installing minimal `crustcomp` first and then selectively installing only needed plugins (e.g., `seedcrust`, `crustarc`, `crust-watcher` on acquisition nodes; processing plugins on processing nodes). Rust lacks a stable `.so` dynamic ABI.
- **Proposed Decision:** Each plugin is an **independently compiled static Rust binary + `plugin.toml` manifest** managed under `$CRUSTCOMP_ROOT/plugins/<name>/` via `crustcomp plugin install <name|--bundle acquisition|processing>`, supervised by `crustcompd`.
- **Consequences:** Zero unused code on disk/RAM, ABI-independent upgrades, crash isolation between plugins, and straightforward per-plugin resource control.

## ADR-004: Inter-Plugin Communication (Dual-Plane IPC)
- **Status:** Proposed (awaiting user approval — Q4)
- **Context:** Loopback TCP + XML serialization in SeisComP wastes memory and CPU when plugins are co-located, yet plugins must still talk seamlessly across separate acquisition and processing servers.
- **Proposed Decision:** Use a **Dual-Plane Transport-Transparent IPC** design (`crates/crust-ipc`):
  1. **Waveform Plane:** Local zero-copy `mmap` shared-memory ringbuffer (`shm://`) + UDS control/wakeup (`var/run/seedcrust.sock`), falling back transparently to `slinks://` / `slink://` over the network.
  2. **Control/Event Plane:** Optional `crust-bus` using UDS locally and mTLS TCP remotely with compact `postcard`/`rkyv` binary frames (and an optional SCML XML compatibility bridge). Acquisition-only nodes require **no** `crust-bus` or DB.
- **Consequences:** Minimal RSS and near-zero latency locally without sacrificing multi-host distributed deployments.

## ADR-005: Legacy SeisComP Digitizer Plugin Compatibility (`fd 63`)
- **Status:** Proposed (awaiting user approval — Q5)
- **Context:** SeisComP `seedlink` spawns external C/C++ digitizer plugins (`chain_plugin`, `lib330`, `scream_plugin`, `ewexport_plugin`) communicating via `plugin.h` v3 on file descriptor `63` (`send_raw3` / `send_mseed` / `send_log3`).
- **Proposed Decision:** Build native pure-Rust async ingestion plugins (`chain`, `mseedscan`, `mseedfifo`/UDS) first in Phase 1, and include an **optional legacy `fd 63` plugin bridge + `StreamProcessor` (FIR + Steim)** in Wave 1E (or feature-gated) so existing SeisComP binary digitizer plugins continue working seamlessly until ported.
- **Consequences:** Allows immediate field deployment on real stations before every proprietary digitizer protocol (`Q330`, `Scream`, `RefTek`) is rewritten in Rust.

## ADR-006: Configuration Format & Migration Strategy
- **Status:** Proposed (awaiting user approval — Q6)
- **Context:** SeisComP splits configuration between trunk `.cfg` files + SQL-backed `etc/key/` bindings and standalone `update-config` translators (`seedlink.ini`, `streams.xml`).
- **Proposed Decision:** Adopt a single unified **TOML** schema (`etc/defaults/<plugin>.toml`, `etc/global.toml`, `etc/<plugin>.toml`, `etc/bindings/`) read directly by all plugins without translation daemons or mandatory SQL, plus a one-way `crustcomp import seiscomp <$SEISCOMP_ROOT>` migration tool.
- **Consequences:** Eliminates `update-config` sync bugs and removes Python/DB requirements on acquisition nodes while easing migration from existing SeisComP configs.

## ADR-007: Target Platforms, Database & Verification Bar
- **Status:** Proposed (awaiting user approval — Q7)
- **Context:** CrustComP targets Linux servers/edge nodes and needs a crisp verification bar for `$rust-anything` and end-to-end equivalence.
- **Proposed Decision:**
  - **Primary targets:** Linux `x86_64` and `aarch64` (single static `musl` or minimal `glibc` builds; optional SQLite WAL default / PostgreSQL for Phase 4 processing nodes; no desktop Qt GUIs).
  - **Equivalence & Checkpoint Bar:** Bit-exact miniSEED v2/v3 encoding/decoding against `libmseed 3.1.11`; differential SeedLink wire protocol compatibility against `slinktool`, `slarchive`, and `ObsPy`; stop for user sign-off at the completion of each Wave/Phase checkpoint.
- **Consequences:** Clear, measurable `gate` criteria for every crate and plugin before moving to the next phase.
