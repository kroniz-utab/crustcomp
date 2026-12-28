# SeisComP Architecture Deep Dive (v7.5.0)

**Target Reference:** `seiscomp` (`git` tag `7.5.0`, commit `6354706`, branch `v7`, `SEISCOMP_VERSION_MAJOR=7`, `MINOR=5`, `PATCH=0` per `src/system/libs/seiscomp/version.h:27-29`).

**Provenance:** this note draws on SeisComP documentation and source code. SeisComP (AGPL-3.0) source was read directly; this was not a clean-room or black-box process (see [ADR-0005](../adr/0005-apache2-clean-room-linux-x86_64.md)).

---

## 1. Repository Layout & Multi-Repository Distribution Model

A critical structural finding of this audit is that `seiscomp` is **not** the entire SeisComP source tree; it is the **base system/build wrapper repository** (`SeisComP/seiscomp`).

Per `README.md:24-67`, SeisComP splits its source code across multiple independent Git repositories:

| Repository | Expected Local Path | Purpose | Local Status in Workspace |
| :--- | :--- | :--- | :--- |
| `SeisComP/seiscomp` | `seiscomp/` | CMake build system, `seiscomp` management CLI, C++ `config` library, C lock/watchdog utils, bundled 3rd-party `libmseed` & `fmt`, RST documentation | **Present** (`v7` / `7.5.0`) |
| `SeisComP/seedlink` | `seiscomp/src/base/seedlink/` | Core `seedlink` daemon, `libslink`, `slarchive`, digitizer & transport plugins (`chain_plugin`, `mseedscan_plugin`, `ewexport_plugin`, `lib330`, etc.) | **Not cloned** (`src/base/` contains only `CMakeLists.txt` and `README`; upstream `v7` branch verified via `git ls-remote`) |
| `SeisComP/common` | `seiscomp/src/base/common/` | Core C++ libraries (data model, messaging, `RecordStream`, IO, math), Python/SWIG wrappers, RDBMS plugins | **Not cloned** |
| `SeisComP/main` | `seiscomp/src/base/main/` | Core processing daemons (`scmaster`, `scautopick`, `scautoloc`, `scamp`, `scmag`, `scevent`) and interactive Qt GUIs (`scolv`, `scrttv`, `scconfig`) | **Not cloned** |
| `SeisComP/mainx` | `seiscomp/src/base/mainx/` | Extended processing/GUI modules | **Not cloned** |
| `SeisComP/extras` | `seiscomp/src/base/extras/` | Auxiliary tools including `slmon`, `nettab`, `msrtsimul` | **Not cloned** |

### What Exists Locally Right Now

1. **System Management CLI (`src/system/apps/seiscomp/`):**
   - `seiscomp` shell entrypoint, `seiscomp-control.py` (1,641 lines), `kernel.py`, and `src/system/libs/python/seiscomp/{kernel.py,setup.py,shell.py}`.
2. **Process Locking & Hardware Watchdog Utilities (`src/system/apps/utils/`):**
   - Small C programs: `trylock.c` (57 lines), `waitlock.c` (78 lines), `run_with_lock.c` (119 lines), `lockutil.c`, `timeout.c`, `cfr_watchdog.c`, `crr_watchdog.c`, `hesc_ups.c`, `set_led.c`, `set_lptout.c`.
3. **Configuration Library & Python SWIG Bindings (`src/system/libs/seiscomp/config/`, `src/system/libs/swig/`):**
   - C++ `Seiscomp::Config::Config` (`config.h:51-382`) and `SymbolTable` (`symboltable.h:69-132`), wrapped into Python via SWIG (`config.i`, `config_python_wrap.cxx`).
4. **Bundled 3rd-Party Libraries (`src/system/libs/3rd-party/`):**
   - `libmseed` version `3.1.11` (release `2025.303`, Apache-2.0, `libmseed.h:8-33`), wired via `src/CMakeLists.txt:1-14`.
   - `fmt` C++ formatting library (`src/CMakeLists.txt:16`).
5. **Conceptual & User Documentation (`doc/base/`):**
   - Complete architecture documentation under `doc/base/concepts/*.rst`, `doc/base/management.rst`, `doc/base/introduction.rst`.

---

## 2. Module Taxonomy: Trunk vs. Standalone

Per `doc/base/concepts/modules.rst:17-31` and `doc/base/concepts/configuration.rst:19-46`, SeisComP is not a single monolithic binary; it is a fleet of cooperating processes divided into two classes:

1. **Trunk Modules (`sc*` prefix, e.g., `scmaster`, `scautopick`, `scautoloc`, `scamp`, `scmag`, `scevent`, `scolv`):**
   - Built on the shared C++ `SeisComP` framework libraries (`common`).
   - Read the 6-file `.cfg` configuration cascade directly, connect to `scmaster` over messaging, and read station bindings/inventory from the SQL database (or SCML XML via `--config-db` / `--inventory-db`, `doc/base/concepts/configuration.rst:575-583`, `doc/base/concepts/inventory.rst:216-222`).
   - Split into **daemon modules** (background acquisition/processing) and **command-line/GUI tools** (`doc/base/concepts/modules.rst:21-22,46-86`).
2. **Standalone Modules (`seedlink`, `slarchive`, `slmon`):**
   - Explicitly listed as standalone examples in `doc/base/concepts/modules.rst:30` and `doc/base/concepts/configuration.rst:35-40`.
   - Predate or sit outside the C++ trunk framework; they do **not** read trunk `.cfg` files or database binding tables directly.
   - Read only 3 `.cfg` files (`etc/defaults/<mod>.cfg`, `etc/<mod>.cfg`, `~/.seiscomp/<mod>.cfg`, skipping `global.cfg`, `doc/base/concepts/modules.rst:136-155`).
   - Require Python init-script **translators** invoked during `seiscomp update-config` (`doc/base/management.rst:183-190`, `doc/base/concepts/configuration.rst:38-39`) to synthesize native config files such as `seedlink.ini`, `streams.xml`, or `slarchive` command-line parameters from `etc/key/*` bindings.

---

## 3. Process Control & Supervision Architecture

SeisComP manages module lifecycles through `bin/seiscomp` (`seiscomp-control.py`) and `seiscomp.kernel` (`src/system/libs/python/seiscomp/kernel.py:26-387`), avoiding `systemd` unit proliferation in favor of a self-contained Python + POSIX `fcntl` lockfile supervisor:

- **Environment Resolution (`kernel.py:26-128`):** Sets `SEISCOMP_ROOT`, prepends `bin/`, `sbin/`, `lib/` (`LD_LIBRARY_PATH`), and `lib/python/` (`PYTHONPATH`), and resolves macros (`@ROOTDIR@`, `@SYSTEMCONFIGDIR@`, `@DEFAULTCONFIGDIR@`, `@DATADIR@`, `@KEYDIR@`, `@CONFIGDIR@`, `@LOGDIR@`, `@HOMEDIR@`). Supports per-hostname overrides in `etc/env/by-hostname/$(hostname)` (`doc/base/management.rst:299-318`).
- **Dynamic Python Init Scripts (`seiscomp-control.py:146-196`):** Globs `etc/init/*.py` and dynamically imports each module's `Module` class (`importlib.import_module`), sorting start order by `(module.order, module.name)` (`order` defaults to `100`, `kernel.py:300`).
- **Core vs. Optional Modules (`kernel.py:385-387`, `doc/base/management.rst:453-462`):** Modules subclassing `CoreModule` (notably `scmaster`) are always enabled, started before regular modules, and stopped last (`seiscomp-control.py:287-300`). Regular modules are enabled via marker files `etc/init/<name>.auto` (`kernel.py:132-161`).
- **Daemonization & Lockfiles (`kernel.py:168-229`, `trylock.c:29-55`, `waitlock.c:44-76`):**
  - Daemons are launched via shell `nohup <binary> -D -l var/run/<mod>.pid > var/log/<mod>.log 2>&1 &` (`kernel.py:184-188,311-320`).
  - Liveness checks invoke the external `trylock` binary (`fcntl(fd, F_SETLK, F_WRLCK)`), returning `isRunning()` true when the lock is held (`kernel.py:193-203,325-326`).
  - Stopping sends `SIGTERM` to the PID in `var/run/<mod>.pid`, invokes `waitlock <timeout> <lockfile>` (`fcntl` `F_SETLKW` with `SIGALRM`), and falls back to `kill -9` on timeout (`kernel.py:204-229`).
  - Periodic supervision relies on cron running `seiscomp check` (checking existence of `var/run/<mod>.run` and restarting dead daemons, `seiscomp-control.py:224-244`, `doc/base/management.rst:63-66`).
- **Aliases (`doc/base/concepts/modules.rst:188-198`):** Symlinks + duplicated config identities allow multiple instances of a module (e.g., two `seedlink` or `slarchive` instances) to run with independent configs.

---

## 4. Configuration Cascade & Station Bindings

### 4.1 Module Parameter Cascade
Per `doc/base/concepts/configuration.rst:133-145` and `doc/base/concepts/modules.rst:136-156`, trunk modules merge up to six files in ascending precedence (later assignments win):
1. `$SEISCOMP_ROOT/etc/defaults/global.cfg` *(trunk only)*
2. `$SEISCOMP_ROOT/etc/defaults/<module>.cfg`
3. `$SEISCOMP_ROOT/etc/global.cfg` *(trunk only)*
4. `$SEISCOMP_ROOT/etc/<module>.cfg`
5. `$HOME/.seiscomp/global.cfg` *(trunk only, or `$SEISCOMP_LOCAL_CONFIG`)*
6. `$HOME/.seiscomp/<module>.cfg`
7. **CLI overrides:** `--section.param=value` (`doc/base/concepts/configuration.rst:182-192`).

The parser (`src/system/libs/seiscomp/config/config.h` and `symboltable.h:37-132`) stores case-sensitive dotted keys, comma-separated lists, backslash continuations, brace-scoped namespaces (`ns { var = val }`), `${var}` / `@VAR@` substitution, and tracks stage/origin URI per symbol without enforcing types at parse time (`doc/base/concepts/configuration.rst:645-858`).

### 4.2 Station Bindings & Profiles
Per `doc/base/concepts/configuration.rst:196-442`:
- Bindings supply station- and stream-specific overrides (acquisition sources, preferred detection channel `detecStream`/`detecLocid`, picker filters, archiver retention `keep`).
- Station index files at `etc/key/station_<NET>_<STA>` map a station to module bindings or shared profiles (synthetic example):
  ```properties
  global:demo_broad
  scautopick:lab_picker
  seedlink:lab_relay
  slarchive
  ```
- Referenced parameters live in `etc/key/<module>/profile_<name>` (shared across many stations) or `etc/key/<module>/station_<NET>_<STA>` (station-specific).
- **Synchronization step:** Trunk modules **never** read `etc/key/` at runtime (`doc/base/concepts/configuration.rst:568,631`). Instead, `seiscomp update-config` pushes `etc/key/` into SQL tables (`ConfigModule`, `ConfigStation`, `Setup`, `ParameterSet`, `Parameter`) and triggers standalone translators (`seedlink`, `slarchive`, `slmon`) to rewrite their native runtime configs.

---

## 5. C++ Runtime Plugin Architecture

Per `doc/base/concepts/plugins.rst:14-91`, trunk modules extend behavior via C++ shared object libraries (`.so`) stored in `$SEISCOMP_ROOT/share/plugins/` and listed in `plugins = ...` in `.cfg` files.
- At startup, the application calls `dlopen()` on configured `.so` files.
- Static initializers inside each plugin register factory implementations into global C++ registries (e.g., `DatabaseInterface::Create("mysql")`, `RecordStream::Create("slink")`).
- Extensible factories include: `Messaging`, `Database`, `RecordStream`, record formats, map projections, time-domain filters, importers/exporters, amplitude processors, magnitude processors, and locators (`doc/base/concepts/plugins.rst:60-74`, `doc/base/concepts/locators.rst:28-32`).
- Note the limitation: **trunk plugins must be compiled against the exact C++ ABI/data-model version and loaded dynamically as `.so` libraries** (`doc/base/concepts/plugins.rst:58-59`), and configuring `plugins = x` without `${plugins}` replaces defaults (`doc/base/concepts/plugins.rst:85-91`).

---

## 6. Dual-Plane Data Flow: Messaging (`scmaster`) & Waveform (`RecordStream`)

SeisComP strictly separates **parametric/event messaging** from **continuous waveform transport**:

### 6.1 Messaging Plane (`scmaster`)
Per `doc/base/concepts/messaging.rst:15-248`:
- **Pattern:** Centralized pub-sub broker (`scmaster`, running as a `CoreModule`).
- **Protocols & Ports:** `scmp://` (unencrypted, port `18180` default) and `scmps://` (TLS encrypted, port `18181`), plus an HTTP/WebSocket frontend and database proxy on port `18180` (`messaging.rst:121-160,225-241`).
- **Queues & Topics (Groups):** Clients connect to a named FIFO queue (e.g., `localhost/production`) and subscribe to topic groups (`PICK`, `AMPLITUDE`, `LOCATION`, `MAGNITUDE`, `EVENT`, etc.).
- **Payload Language (`Notifier`):** Messages wrap SeisComP Data Model objects (`Pick`, `Origin`, `Amplitude`, `Magnitude`, `Event`) inside `<Notifier parentID="..." operation="add|update|remove">` SCML XML envelopes (`messaging.rst:33-53`).
- **Single-Writer Database Guarantee:** `scmaster` attaches a `dbstore` queue processor plugin that persists Notifiers to the RDBMS *before* dispatching them to downstream subscribers (`messaging.rst:80-83,112-114,164-177`). Client modules receive DB read-only credentials during the `scmaster` handshake (`messaging.rst:175-177,213-214`).
- **Distribution Rule:** Because `dbstore` is stateful and sequential, distributed multi-host deployments must share **one** central `scmaster` per database (`messaging.rst:188-222`).

### 6.2 Waveform Plane (`RecordStream` & SDS Archives)
Per `doc/base/concepts/recordstream.rst:15-68` and `doc/base/concepts/waveformarchives.rst:15-67`:
- **Unified Abstraction:** Applications retrieve time-series records through a URL-driven factory (`RecordStream::Create(scheme)`):
  - `slink://host:port` (SeedLink real-time/ringbuffer)
  - `sdsarchive:///path` (local SeisComP Data Structure files)
  - `fdsnws://...` (bounded time-window HTTP service)
  - `file://...` (static miniSEED file)
  - `combined://...` / `balanced://...` (chaining real-time + archive fallback)
- **SDS Disk Layout (`waveformarchives.rst:30-49`):**
  `<SDSdir>/<YEAR>/<NET>/<STA>/<CHAN>.D/<NET>.<STA>.<LOC>.<CHAN>.D.<YEAR>.<DOY>` (one daily miniSEED file per channel/location). Written in real time by `slarchive`, offline by `scart`, and indexed for availability by `scardac`.

---

## 7. Inventory, Database & Processing Pipeline

- **Inventory (`doc/base/concepts/inventory.rst:17-226`):** Station metadata and full sensor/datalogger pole-zero/FIR responses are managed as SCML XML (`etc/inventory/*.xml`), merged and synced to the database by `scinv sync` (`seiscomp update-config inventory`). Converting external StationXML/dataless SEED uses `fdsnxml2inv`, `dlsv2inv`, or `import_inv`.
- **Database (`doc/base/concepts/database.rst:14-106`):** RDBMS backends via plugins `dbmysql`, `dbpostgresql`, `dbsqlite3`. Stores six schema domains (`Config`, `DataAvailability`, `EventParameters`, `Inventory`, `Journaling`, `QualityControl`). Current schema version in v7.x (`database.rst:101` example shows `0.12`).
- **Automatic Processing Pipeline (`doc/base/concepts/magnitudes.rst:21-47`, `locators.rst:6-32`, `messaging.rst:55-60,110-119`):**
  1. `seedlink` acquires waveforms -> serves via TCP `18000`.
  2. `slarchive` pulls SeedLink -> writes SDS daily files.
  3. `scautopick` reads `RecordStream` -> filters + STA/LTA picks -> publishes `Pick` to `PICK` group (and preliminary `Amplitude`).
  4. `scautoloc` consumes `PICK` -> associates phases & runs `LOCSAT` (`locators.rst:17,77`) -> publishes `Origin` to `LOCATION` group.
  5. `scamp` consumes `LOCATION` + waveforms -> measures distance-windowed amplitudes (e.g., Wood-Anderson ML, mb, mB) -> publishes `Amplitude`.
  6. `scmag` consumes `LOCATION` + `AMPLITUDE` -> computes station/network magnitudes -> publishes `Magnitude`.
  7. `scevent` consumes `LOCATION` + `MAGNITUDE` -> associates/creates `Event` objects and preferred origins/magnitudes.

---

## 8. Root-Cause Footprint & Architectural Bottlenecks (Why CrustComP Improves on SeisComP)

Based on the SeisComP architecture above, the primary sources of memory bloat, deployment weight, and operational friction are:

1. **Monolithic Distribution & Coupled Dependencies:** Installing SeisComP pulls the full tree (C++ trunk libs, Boost, libxml2, OpenSSL, Qt4/Qt5 GUI libs, Python 3 + SWIG + NumPy, RDBMS client/server packages, per `README.md:75-105`), even on an acquisition-only field station or edge relay that only needs `seedlink` + `slarchive` + `slmon`.
2. **Duplicate Per-Process Memory Graphs:** Every C++ trunk daemon independently boots its own process, loads shared libraries, parses config files, and often loads large slices of the `Inventory` / `Config` object tree into heap memory rather than sharing memory-mapped structures.
3. **Loopback Serialization & Copy Overhead:**
   - Co-located `seedlink` -> `slarchive` / `scautopick` / `slmon` communicate exclusively over loopback TCP sockets (`127.0.0.1:18000`), repeatedly framing, serializing, kernel-copying, and re-parsing 520-byte SeedLink packets and polling `INFO STREAMS` XML.
   - `scmaster` serializes/deserializes XML `Notifier` trees and mediates database writes through external RDBMS network sockets (`MySQL`/`PostgreSQL`), creating latency and memory spikes during seismic swarms.
4. **Two-World Config Friction (`trunk` vs `standalone`):** Operators must run `seiscomp update-config` (requiring Python + DB connectivity) to translate `etc/key/` files into both SQL rows and legacy `seedlink.ini`/`streams.xml` files before changes take effect.
5. **Process Supervision Fragmentation:** Relying on shell `nohup` + `cron` polling `seiscomp check` + external C lock binaries (`trylock`, `waitlock`) adds startup latency and weak failure telemetry compared to an integrated async supervisor.
6. **Licensing:** SeisComP's core framework and `config` library are licensed under **AGPL-3.0** (`README.md:12`, `src/system/libs/seiscomp/config/config.h:6-18`), whereas EarthScope's `libmseed` (`3.1.11`) is **Apache-2.0** (`src/system/libs/3rd-party/libmseed/README.md:20-25`). Some libmseed files carry their own terms (`gmtime64.c` has an MIT notice). Writing CrustComP in Rust does not by itself settle licensing; see [ADR-0005](../adr/0005-apache2-clean-room-linux-x86_64.md).
