# CrustComP Modular Plugin & Lightweight IPC Architecture

This research document defines how **CrustComP** achieves minimal disk footprint, ultra-low memory (RSS), selective **Plugin** installation (e.g., acquisition-only vs. processing-only nodes), and seamless zero-copy/low-overhead communication between installed **Plugins**.

---

## 1. Plugin Architecture Model: Out-of-Process Static Plugins vs. Dynamic `.so`

In SeisComP, "modules" (`seedlink`, `slarchive`, `scautopick`) are separate executables coordinated by Python scripts, while "plugins" (`dbmysql`, `hypo71`, `locnll`) are C++ `.so` shared libraries dynamically loaded (`dlopen`) into processes (`doc/base/concepts/plugins.rst:17-59`).

In Rust, choosing the right plugin boundary is critical:

| Option | Pros | Cons | Verdict |
| :--- | :--- | :--- | :--- |
| **A. Rust `cdylib` (`.so` dynamic loading)** | Single process memory space | **No stable Rust ABI** across `rustc` versions; `unsafe` FFI boundary; one plugin panic/OOM kills the entire server; impossible to mix plugins compiled at different times without C-ABI wrappers (`abi_stable`) | **Rejected** for service Plugins |
| **B. Monolithic binary with Cargo features** | Fast in-process calls | Cannot install new plugins dynamically after initial CrustComP deployment without recompiling/replacing the whole binary | **Rejected** (violates dynamic plugin install requirement) |
| **C. Out-of-Process Static Plugin Binaries + `plugin.toml` Manifest** | ABI-independent; zero unused code installed; crash & fault isolated; independent upgrades (`crustcomp plugin install seedcrust`); low RSS via stripped static Rust binaries + Linux shared text pages; easy per-plugin CPU/memory quotas | Requires explicit IPC boundary | **Primary Architecture** |
| **D. Embedded WASM (`wasmtime`) / Rhai** | Sandboxed in-process extensibility for math/filters | Runtime overhead (~5–15 MB for WASM JIT) unnecessary for core daemons | **Optional Phase 5 hook** for user-defined magnitude/filter scripts only |

### How CrustComP Plugins Work
- Installing **CrustComP Initial** installs only `crustcomp` (CLI + plugin manager + daemon supervisor) and core config/IPC libraries — **zero acquisition or processing binaries are present**.
- Each plugin (e.g., `seedcrust`, `crustarc`, `crust-watcher`, `crust-bus`, `crust-pick`, `crust-loc`) is distributed as an independently compiled, stripped Rust binary package containing:
  ```text
  $CRUSTCOMP_ROOT/plugins/<plugin-name>/
    ├── plugin.toml          # Name, semver, role, dependencies, IPC capabilities, entrypoint
    ├── <plugin-bin>         # Statically linked / minimal glibc binary
    └── defaults.toml        # Default configuration snippet (replaces etc/defaults/<mod>.cfg)
  ```
- Adding a plugin drops it into `plugins/<name>/` and registers it in the local manifest — no recompilation of `crustcomp` or existing plugins is needed.

---

## 2. Node Role Profiles & Resource Budgets

Because plugins are installed selectively, servers carry **only** what they actually run:

| Deployment Profile | Installed Components | Excluded Components | Estimated Disk Footprint | Target Steady-State RSS |
| :--- | :--- | :--- | :--- | :--- |
| **Initial Core Only** | `crustcomp` (CLI + supervisor + plugin installer) | All acquisition, archiving, DB, processing | ~4–6 MB | ~2–4 MB (supervisor idle) |
| **Acquisition Node** | Core + `seedcrust` + `crustarc` + `crust-watcher` | `crust-bus`, SQLite/Postgres, pickers, locators, GUIs | ~15–22 MB | ~15–35 MB total (ringbuffer backed by file `mmap`, not anonymous heap) |
| **Processing-Only Node** | Core + `crust-bus` + `crust-pick` + `crust-loc` + `crust-amp` + `crust-mag` + `crust-event` + `crust-fdsnws` | `seedcrust`, `crustarc`, hardware digitizer drivers | ~30–45 MB | ~40–90 MB total (varies with station count & velocity grids) |
| **All-in-One Node** | Core + Acquisition + Processing bundles | Unused optional digitizer/locator plugins | ~45–65 MB | ~60–120 MB total |

*Contrast with SeisComP:* A standard SeisComP installation typically spans several hundred MB to >1 GB on disk with Python, Boost, Qt, libxml2, OpenSSL, and an external MariaDB/PostgreSQL server, and co-located modules duplicate Inventory/XML/TCP buffers across processes.

---

## 3. Dual-Plane Seamless Inter-Plugin IPC

To retain SeisComP's architectural clarity (separating high-throughput waveforms from structured parametric events) while eliminating loopback TCP/XML overhead, CrustComP uses a **Dual-Plane Transport-Transparent IPC** layer (`crates/crust-ipc`):

### 3.1 Waveform Plane (Zero-Copy Local + Transparent Network Fallback)

Every waveform consumer (`crustarc`, `crust-watcher`, `crust-pick`, `crust-amp`) uses a unified Rust `RecordStream` trait configured by URL or auto-discovered from installed local plugins:

1. **Co-located Zero-Copy Mode (`shm://` + `uds://var/run/seedcrust.sock`):**
   - `seedcrust` is the **single writer** to an `mmap`-backed circular segment ringbuffer (`crates/crust-ring`, via `memmap2`) stored under `var/run/ring/` or `var/lib/seedcrust/ring/`.
   - Packet metadata + raw miniSEED frames sit in fixed or framed slots inside shared memory indexed by an atomic sequence table (`AtomicU64` write sequence + slot offset + length + SourceID hash).
   - Downstream local plugins (`crustarc`, `crust-pick`) open the ringbuffer file **`MAP_SHARED | PROT_READ`** (zero data copies into plugin heap!) and attach to `var/run/seedcrust.sock` (Unix Domain Socket) only for subscription negotiation, `INFO` metadata queries, and low-latency wakeup notifications (`eventfd` / UDS byte ping, avoiding polling).
   - **Slow-reader safety:** Readers hold lock-free atomic cursors. If a slow consumer falls behind the ring head, it detects an overwritten generation counter and reports a gap cleanly without ever blocking `seedcrust` or starving real-time ingestion.
2. **Remote / Distributed Mode (`slink://`, `slinks://`):**
   - When `crustarc` or `crust-pick` runs on a **separate processing server** (where `seedcrust` is not installed locally), the exact same `RecordStream` configuration automatically connects over SeedLink v4 TLS (`18500`) or SeedLink v3/v4 TCP (`18000`) to the acquisition server's `seedcrust` endpoint.
   - Operators configure `source = "auto"` (prefers local `shm://` if `seedcrust` is local, else falls back to configured remote `slinks://acq-host:18500`).

### 3.2 Control, Event & Telemetry Plane (`crust-bus`)

Replaces `scmaster` (`scmp://`, XML `Notifier`, and mandatory RDBMS coupling) for nodes that install processing or centralized monitoring:

- **Transport:**
  - **Local:** Unix Domain Socket (`var/run/<plugin>.sock`) using length-prefixed binary frames (`[u32 len][u16 topic_id][u8 flags][payload]`) with `FLAG_JSON` / `FLAG_ERROR` JSON payloads for control RPCs (`TOPIC_CONTROL_REQ = 1`, `TOPIC_CONTROL_RESP = 2`) and canonical event/catalog RPCs and pub/sub notifications (`TOPIC_EVENT = 4`, capability `CAPABILITY_EVENT_STORE = "event-store"`), plus `rkyv` `mmap` snapshots (`var/cache/`) for zero-copy Inventory sharing.
  - **Remote:** Mutual-TLS TCP (`connect_tls` / `accept_tls`) using the identical `FrameConn` protocol, allowing distributed processing nodes to join the same bus seamlessly.
- **Canonical Event/Catalog Contract (`"event-store"` / `TOPIC_EVENT = 4`):** Implemented in `crates/crust-plugin-sdk/src/event.rs` (`EventRecord`, `OriginRecord`, `MagnitudeRecord`, `ArrivalRecord`, `EventQuery`, `EventStoreRequest`, `EventStoreResponse`, `EventBusNotification`, `EventStoreHandler`, `PluginRuntime::with_event_handler`, `discover_event_store_providers`) so `crust-bus`, `crust-fdsnws`, and processing Plugins interoperate without coupling CrustComP core to SQLite, Postgres, or HTTP servers.
- **Acquisition-Only Independence:** Unlike SeisComP where `scmaster` is a mandatory `CoreModule`, **`crust-bus` is an optional plugin**. An acquisition node running `seedcrust` + `crustarc` + `crust-watcher` operates with **zero database and zero `crust-bus`**. `crust-watcher` inspects `seedcrust` directly via `var/run/seedcrust.sock` (`INFO STREAMS` / `CONNECTIONS` / `GAPS` JSON over UDS) and optionally publishes `QC`/`HEALTH` events if `crust-bus` is later installed.
- **Storage & Two-Tier Inventory Sharing:**
  - Default embedded store in event-store Plugins: **SQLite in WAL mode** (zero external DB daemon), with **PostgreSQL** optional for multi-terabyte national/global centers.
  - **Shared Two-Tier Inventory Cache (`crates/crust-inventory`):** Compiles StationXML / SC3ML / Dataless SEED into a lightweight memory-mapped binary snapshot (`var/cache/inventory.rkyv`, opened via `MmapInventory`) for real-time acquisition Plugins, plus an opt-in Tier 2 full-response and `restrictedStatus` cache (`var/cache/inventory-responses.rkyv`, built via `crustcomp inventory sync --with-responses` or `[inventory].sync_responses = true` and opened on demand via `PluginContext::open_response_inventory()` / `MmapResponseInventory`) for FDSN/response consumers such as `crust-fdsnws`.

---

## 4. Plugin Package Lifecycle, Versioning & Supervision

### 4.1 CLI User Experience (`crustcomp`)
```sh
crustcomp init /opt/crustcomp                     # Bootstrap clean directory layout
crustcomp plugin install seedcrust crustarc       # Install only acquisition plugins
crustcomp plugin install --bundle acquisition     # Convenience alias: seedcrust + crustarc + crust-watcher
crustcomp plugin install --bundle processing      # Convenience alias: crust-bus + pick/loc/amp/mag/event
crustcomp plugin list / upgrade / remove <name>   # Manage installed Plugins
crustcomp enable seedcrust crustarc               # Enable auto-start (no Python required)
crustcomp start / stop / status / logs            # Built-in async supervisor + journald/systemd export
```

### 4.2 Compatibility & Safety Contracts
1. **Strict IPC Wire Versioning:** Every UDS/SHM/Bus handshake exchanges `{ magic, proto_major, proto_minor, min_supported_major, plugin_semver }`. Minor additions are backward compatible; major mismatches return an actionable diagnostic (`upgrade plugin X`) before reading frames.
2. **Package Integrity:** Plugin archives (`.tar.zst`) ship with a `SHA-256` checksum and `Ed25519` signature verified by `crustcomp` before extraction; atomic symlink/directory swap enables safe rollbacks.
3. **Built-In Supervisor (`crustcompd`):**
   - Replaces Python `seiscomp-control.py` + `trylock`/`waitlock` + `cron`.
   - Single ~3 MB Tokio daemon spawning enabled plugins in topological dependency order (`crust-bus` -> `seedcrust` -> `crustarc`/`crust-watcher` -> processing plugins), tracking `pidfd`/child handles directly, enforcing exponential crash restart backoff, and collecting structured `tracing` logs + `/healthz` + Prometheus metrics.
   - Optionally generates standard `systemd` unit files (`crustcomp systemd generate`) for production Linux deployments.
4. **Unified Configuration Without Two-World Translation:**
   - Uses clean TOML config layers (`plugins/<plugin>/defaults.toml` -> `etc/global.toml` -> `etc/plugins/<plugin>.toml` -> CLI flags) plus `etc/bindings/` TOML station/profile rules.
   - **Zero `update-config` translation step:** `seedcrust`, `crustarc`, and processing Plugins natively read the same `crust-config` crate, and `crustcomp reload` signals active Plugins via UDS `ControlRequest::Reload` to hot-reload station bindings and inventory without dropping existing TCP client connections where supported.
   - Ships a one-way migration command (`crustcomp import seiscomp <$SEISCOMP_ROOT>`) to convert existing `etc/key/`, `global.cfg`, and `seedlink` bindings into CrustComP TOML configs.
