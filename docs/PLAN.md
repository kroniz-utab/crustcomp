# CrustComP & SeedCrust Master Architecture and Migration Plan

## 1. Vision & Objectives

**CrustComP** is a clean-room, modular Rust rewrite of the **SeisComP** seismological acquisition, archiving, monitoring, and real-time processing platform (`seiscomp` v7.5.0 used as behavioral reference).

Core objectives:
1. **Production Acquisition Parity First (`SeedCrust`):** Replace SeisComP's `seedlink` server with **SeedCrust**, supporting both **SeedLink v3.1** (drop-in compatibility with existing digitizers, `slinktool`, `slarchive`, `ObsPy`, and legacy SeisComP clients) and **FDSN SeedLink v4.0** (TLS `18500`, 64-bit sequence numbers, JSON `INFO`, FDSN SourceID selectors, miniSEED v2 & v3).
2. **True Modularity via Selective Plugin Installation:** Installing `crustcomp` gives a minimal supervisor & plugin manager. Operators install *only* the plugins required for a given server's role:
   - **Acquisition server:** `seedcrust` (SeedLink server) + `crustarc` (SDS/BUD archiver) + `crust-watcher` (latency/QC monitor).
   - **Processing server:** `crust-bus` + `crust-inv` + `crust-pick` + `crust-loc` + `crust-amp` + `crust-mag` + `crust-event`.
3. **Dramatically Lower Memory & Disk Footprint:** Static/minimal Rust binaries, `mmap`-backed circular ringbuffers with zero-copy local shared memory (`shm://`), shared read-only `rkyv` inventory snapshots, and zero mandatory Python/Boost/Qt/RDBMS overhead on acquisition nodes.
4. **Seamless Inter-Plugin Communication:** Transport-transparent `RecordStream` (`shm://` + UDS locally, `slinks://` / `slink://` across nodes) and binary pub-sub `crust-bus` (`uds://` locally, TLS TCP remotely).

---

## 2. Target System Architecture

```mermaid
flowchart LR
    subgraph ACQ["Acquisition Server Role (No DB Required)"]
        SRC["Digitizers / Chain / mseedscan / Legacy fd-63 Plugins"] --> SC["seedcrust (SeedLink v3/v4 Server)"]
        SC --> RING["crust-ring (mmap Disk Ringbuffer + Lock-Free SPMC SHM)"]
        RING -->|"shm:// + UDS (zero-copy)"| ARC["crustarc (SDS/BUD Archiver)"]
        SC -->|"UDS INFO JSON"| MON["crust-watcher (Web + Prometheus + HTML)"]
    end

    subgraph NET["Network Boundary"]
        SC -->|"TCP 18000 (SLv3/v4) / TLS 18500 (SLv4)"| PROC_IN["Remote SeedLink Clients & Processing Nodes"]
    end

    subgraph PROC["Processing Server Role"]
        PROC_IN -->|"slinks:// or local shm://"| PICK["crust-pick (STA/LTA / AIC)"]
        PICK -->|"UDS / TLS binary"| BUS["crust-bus (Pub-Sub Broker + SQLite/Postgres)"]
        BUS <--> INV["crust-inv (mmap StationXML / SC3ML)"]
        BUS <--> LOC["crust-loc (Hypocenter Locator)"]
        BUS <--> AMP["crust-amp (Amplitude)"]
        BUS <--> MAG["crust-mag (Magnitude)"]
        BUS <--> EVT["crust-event (Event Assoc)"]
    end

    SUP["crustcomp / crustcompd (CLI + Plugin Installer + Async Supervisor)"] -.->|"install, config, lifecycle"| ACQ
    SUP -.->|"install, config, lifecycle"| PROC
```

---

## 3. Cargo Workspace Layout (`/home/utabdev/seis-project/crustcomp`)

```text
crustcomp/
├── Cargo.toml                       # Workspace manifest (edition = 2024, strict clippy/lints)
├── docs/
│   ├── PLAN.md                      # This master roadmap
│   └── research/                    # Primary-source architecture & protocol notes
├── rust/                            # rust-anything whole-app tracking artifacts
│   ├── MAP.md                       # Unit status, wave claims, scope
│   ├── DECISIONS.md                 # Architectural Decision Records (ADRs)
│   ├── GLOSSARY.md                  # SeisComP <-> CrustComP domain mapping
│   ├── app-cases/                   # Protocol & CLI differential replay tests
│   └── units/                       # rust-anything C-ABI characterization bridges (libmseed, etc.)
├── crates/                          # Shared core libraries (compiled only as needed by bins/plugins)
│   ├── crust-mseed/                 # Pure Rust miniSEED v2 & v3 parser/packer (Steim-1/2, CRC-32C)
│   ├── crust-slink-proto/           # SeedLink v3.1 & v4.0 wire framing & command/INFO codecs
│   ├── crust-ring/                  # Crash-safe mmap circular buffer + SPMC SHM reader index
│   ├── crust-config/                # Layered TOML config + station bindings/profiles + SeisComP importer
│   ├── crust-ipc/                   # Unified RecordStream trait (shm/uds/slink/slinks/sds) & Bus client
│   └── crust-plugin-sdk/            # Manifest schema, IPC version handshake, health/metrics helpers
├── bins/
│   └── crustcomp/                   # Core CLI, plugin installer/verifier, & crustcompd supervisor
└── plugins/                         # Independently installable plugin binaries
    ├── seedcrust/                   # Phase 1: SeedLink v3/v4 acquisition server
    ├── crustarc/                    # Phase 3: SDS/BUD waveform archiver (replaces slarchive)
    ├── crust-watcher/               # Phase 3: Real-time latency & QC monitor (replaces slmon)
    ├── crust-bus/                   # Phase 4: Messaging broker & storage (replaces scmaster)
    ├── crust-inv/                   # Phase 4: StationXML / SC3ML inventory service
    └── ...                          # Phase 5: crust-pick, crust-loc, crust-amp, crust-mag, crust-event
```

---

## 4. Phased Implementation Roadmap

### Phase 0 — Prerequisites & Baseline Setup
1. Freeze **ADR-001 through ADR-007** in `rust/DECISIONS.md` via user grilling.
2. Clone `SeisComP/seedlink` (branch `v7`) and `SeisComP/extras` (branch `v7`) into `seiscomp/src/base/` as **read-only reference sources** (with `--depth 1` so we can inspect `seedlink.cc`, `plugin.h`, `libslink`, `slarchive`, `slmon.py`, and run `rust-anything analyze` on `libslink` and `slarchive`).
3. Scaffold root `Cargo.toml`, CI lint/test scripts (`cargo fmt`, `cargo clippy -- -D warnings`, `cargo test`), and `rust-anything` baseline checks on `libmseed 3.1.11`.

### Phase 1 — SeedCrust (First Implementation Target)
Execute strictly in dependency waves, tracking claims in `rust/MAP.md`:

- **Wave 1A (`crates/crust-mseed`):**
  - Pure Rust miniSEED v2 (512-byte & power-of-2 records, big/little-endian, blockettes 1000/1001) and miniSEED v3 (variable-length, FDSN SourceID, CRC-32C, JSON extra headers) decoder & encoder.
  - Steim-1 & Steim-2 compression/decompression + uncompressed INT16/32, FLOAT32/64, ASCII.
  - **Verification:** Bridge key `libmseed 3.1.11` C units via `rust-anything` (`crc32c.c`, `lookup.c`, `packdata.c`, `unpackdata.c`, `pack.c`, `unpack.c`, `selection.c`, `parseutils.c`) and require 100% `rust-anything diff` & `gate` pass on generated + real seismic test records.

- **Wave 1B (`crates/crust-slink-proto`):**
  - Zero-copy `bytes`-based parser & serializer for SeedLink v3.1 ASCII commands + 8-byte `"SL"`/`"SLINFO"` framing and SeedLink v4.0 commands (`SLPROTO`, `AUTH`, `USERAGENT`, `ENDFETCH`) + 17-byte `"SE"` little-endian framing.
  - XML `INFO` serializer (v3 compatibility) and JSON `INFO` serializer (v4 standard) covering `ID`, `CAPABILITIES`, `FORMATS`, `STATIONS`, `STREAMS`, `GAPS`, `CONNECTIONS`, `ALL`.
  - Wildcard & negation selector matcher (`!00BHZ.D`, FDSN SourceID patterns).

- **Wave 1C (`crates/crust-ring`):**
  - Persistent `mmap`-backed circular segment ringbuffer with monotonic 64-bit sequence numbers, v3 24-bit wrapping projection (`seq & 0x00FF_FFFF`), time-index skip table (for `TIME` / `FETCH` seeks), and atomic crash-recovery header.
  - Single-writer / multi-reader lock-free shared-memory index for local zero-copy plugins (`shm://`).

- **Wave 1D (`plugins/seedcrust` Core Daemon):**
  - Tokio async server listening on TCP `18000` (auto-negotiating v3/v4), optional TLS `18500` via `rustls` (v4), and local Unix Domain Socket `var/run/seedcrust.sock`.
  - Per-connection state machine supporting `HELLO`, `SLPROTO`, `USERAGENT`, `AUTH`, `CAT`, `STATION`, `SELECT`, `DATA`, `TIME`, `FETCH`, `BATCH`, `END`, `ENDFETCH`, inline `INFO`, `BYE`, keepalive heartbeats, and per-IP/per-stream ACLs.
  - Graceful shutdown flushing ringbuffer metadata cleanly.

- **Wave 1E (Acquisition Ingestion Plugins & StreamProcessor):**
  - Native async `chain` source (SeedLink v3/v4 upstream cascade with sequence persistence & backoff).
  - Native `mseedscan` directory watcher (`notify` + inode/offset tracking) and `mseedfifo` / UDS push ingest.
  - Optional legacy SeisComP plugin runner shim (`fd 63` `PLUGIN_INTERFACE_VERSION = 3` pipe reading `send_raw3` / `send_mseed` / `send_log3`) plus FIR decimation + Steim packing `StreamProcessor` so existing hardware digitizer binaries (e.g., Q330/Scream) can still attach during migration.

- **Wave 1F (Differential Interop & Benchmarking):**
  - Interoperability test suite verifying `seedcrust` against EarthScope `slinktool`, SeisComP `slarchive`, and Python `ObsPy` `EasySeedLinkClient` across v3 and v4 handshakes, reconnects (`DATA <seq>`), `TIME` windows, `FETCH`/`ENDFETCH`, and `INFO` queries.
  - Benchmark RSS memory, P99 packet forwarding latency, and sustained packets/sec against reference C++ `seedlink`.

### Phase 2 — `crustcomp` Core Supervisor & Plugin Manager
- Build `bins/crustcomp` (`clap` CLI + `crustcompd` Tokio daemon supervisor + `crust-config` TOML & station bindings loader).
- Implement `crustcomp plugin install|list|upgrade|remove` with `.tar.zst` archive unpacking, SHA-256 + Ed25519 signature verification, role bundles (`--bundle acquisition`, `--bundle processing`), and dependency resolution.
- Implement `crustcomp import seiscomp` for migrating `etc/global.cfg`, `etc/key/`, and `seedlink` bindings.

### Phase 3 — Remaining Acquisition Node Plugins
- **`crustarc` (`slarchive` replacement):**
  - Connects via `shm://` (local zero-copy) or `slinks://` / `slink://` (remote) through `crust-ipc`.
  - Writes SDS (`<YEAR>/<NET>/<STA>/<CHAN>.D/...`), BUD, or custom path templates with sequence checkpointing and retention pruning (`keep`).
  - Verify SDS directory/file layout parity using `rust-anything` against cloned `SeisComP/seedlink` `apps/slarchive` C logic.
- **`crust-watcher` (`slmon` replacement):**
  - Queries `seedcrust` via local UDS (`INFO STREAMS`/`CONNECTIONS`/`GAPS`) or remote SeedLink TCP/TLS.
  - Outputs static HTML snapshots (drop-in replacement for `slmon`), live JSON status API, and Prometheus `/metrics` endpoint.

### Phase 4 — Messaging Bus & Inventory (`crust-bus`, `crust-inv`)
- **`crust-bus` (`scmaster` replacement):** Async UDS + mTLS TCP pub-sub router (`PICK`, `AMPLITUDE`, `LOCATION`, `MAGNITUDE`, `EVENT`, `QC`), `postcard`/`rkyv` binary framing, single-writer SQLite WAL (or optional PostgreSQL) persistence, optional SCML XML bridge for hybrid SeisComP interop.
- **`crust-inv`:** StationXML 1.2 & SC3ML parser (`stationxml-rs`) compiling immutable `rkyv` memory-mapped station/response snapshots shared across all local processing plugins.

### Phase 5 — Processing & Dissemination Plugins
- `crust-pick` (STA/LTA + AIC phase picker), `crust-loc` (1D travel-time grid / iterative hypocenter locator), `crust-amp` & `crust-mag` (Wood-Anderson ML, mb, Mw), `crust-event` (origin/event associator), `crust-fdsnws` (`axum`-based FDSN dataselect/station/event HTTP service).

---

## 5. Key Technical Risks & Strategic Recommendations

1. **Endianness & Format Traps:** miniSEED v2 fixed headers and payloads are predominantly big-endian (while supporting little-endian flag bit), whereas miniSEED v3 headers and **SeedLink v4 17-byte headers (`payload_len`, `seq_num`) are strictly little-endian**. All codecs must enforce explicit `from_be_bytes` / `from_le_bytes` parsing with zero `unsafe` pointer casts.
2. **24-bit vs. 64-bit Sequence Mapping:** SeedLink v3 sequence numbers wrap every `16,777,216` (`0xFFFFFF`) packets, while SeedLink v4 uses `u64`. `crust-ring` must store monotonic `u64` sequence IDs internally and project `seq & 0x00FF_FFFF` for v3 sessions, resolving wrap ambiguity when a v3 client reconnects with `DATA <hex>`.
3. **Slow-Consumer Ringbuffer Backpressure:** Never allow one stalled TCP client or slow disk archiver to block `seedcrust` ingestion. Enforce non-blocking per-client write budgets, bounded channel queues, and automatic disconnect/gap-tracking on overflow.
4. **Clean-Room Licensing:** SeisComP's `config` library and core are **AGPL-3.0**. Writing CrustComP clean-room in Rust from public specifications (FDSN SeedLink v4, miniSEED v2/v3, StationXML) and Apache-2.0 (`libmseed` test oracle, `miniseed-rs` / `stationxml-rs`) lets CrustComP adopt **Apache-2.0 or dual MIT/Apache-2.0** if desired.
5. **Reference Cloning Hygiene:** Keep `/home/utabdev/seis-project/seiscomp` strictly read-only as the behavioral oracle; never build CrustComP artifacts inside `seiscomp/`.
