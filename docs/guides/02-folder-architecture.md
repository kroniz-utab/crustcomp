# CrustComP Folder Architecture

CrustComP keeps all configuration, **Inventory** metadata, runtime sockets, caches, and logs inside a single self-contained root directory referred to as `$CRUSTCOMP_ROOT`. Separating user-authored configuration (`etc/`) from runtime state (`var/`) and compiled artifacts (`bin/`, `plugins/`) makes backups, multi-instance isolation, and clean upgrades straightforward.

## 1. Resolving `$CRUSTCOMP_ROOT`

Every `crustcomp` CLI invocation (except `crustcomp version`) resolves `$CRUSTCOMP_ROOT` and takes the first match:

1. **CLI flag:** `--root <PATH>` (highest priority; overrides environment variables)
2. **Environment variable:** `CRUSTCOMP_ROOT` (used when non-empty and `--root` is omitted)
3. **Own root:** `$HOME/.crustcomp`, if that directory exists
4. **System root:** `/var/lib/crustcomp`, if that directory exists
5. **New install:** `$HOME/.crustcomp`

If none of these gives a directory (`HOME` is unset or empty and there is no system root), `crustcomp` exits with an error rather than guessing one. `install.sh` does not use this order: it installs into `--root`, `CRUSTCOMP_ROOT` or `~/.crustcomp`, and with `--system` into `/var/lib/crustcomp`.

Because every path inside CrustComP derives from `$CRUSTCOMP_ROOT`, you can run multiple completely isolated CrustComP instances on a single Linux host (for example production vs staging) by pointing each instance at a different directory with `--root` or `CRUSTCOMP_ROOT`.

---

## 2. Complete Directory Tree

Running `crustcomp init` creates the base directory structure. Runtime state files under `var/` and `etc/enabled.toml` are written as services operate:

```text
$CRUSTCOMP_ROOT/                       # Location: see section 1
├── bin/
│   └── crustcomp                      # Core CLI and crustcompd Supervisor binary
├── etc/
│   ├── global.toml                    # Node-wide configuration (created by init if absent)
│   ├── enabled.toml                   # Ordered list of enabled components for crustcompd
│   ├── marketplaces.toml              # Registered Marketplaces (init adds "official")
│   ├── plugins/
│   │   └── <name>.toml                # User configuration overrides per component
│   ├── inventory/                     # Source FDSN StationXML, SC3ML, and Dataless SEED files
│   │   └── ...                        # Nested subdirectories supported
│   └── bindings/
│       ├── profiles/
│       │   └── <profile>.toml         # Reusable named Binding Profiles (flat directory)
│       └── stations/
│           └── <NET>_<STA>.toml       # Per-station Station Bindings (flat directory)
├── plugins/                           # Core-managed directory for installed runtime components
├── share/                             # Static assets exported during crustcomp init
└── var/
    ├── run/                           # Mode 0700: lock, PID, UDS sockets, SHM fallback
    │   ├── crustcompd.lock            # Exclusive flock file preventing duplicate Supervisors
    │   ├── crustcompd.pid             # Active crustcompd OS process ID
    │   ├── crustcompd.sock            # Mode 0600 Supervisor control socket
    │   └── <name>.sock                # Per-service UDS control socket
    ├── cache/
    │   ├── inventory.rkyv             # Compiled zero-copy read-only Inventory mmap image (Tier 1)
    │   └── inventory-responses.rkyv   # Opt-in Tier 2 response cascades and restrictedStatus cache
    ├── data/                          # Persistent local data storage (e.g., SQLite DB files)
    └── log/
        ├── crustcompd.log             # Supervisor stdout/stderr log (detached mode)
        └── <name>.log                 # Structured per-service runtime log
```

---

## 3. Directory-by-Directory Breakdown

### `bin/`

Stores the single static core executable `bin/crustcomp`. During installation via [install.sh](../../install.sh), the binary is placed here as well as in your user or system `$BIN_DIR` (`~/.local/bin` or `/usr/local/bin`). A [system install](01-installation.md#install-as-a-system-service) (`--system`) puts it in `/usr/local/bin` only. The same executable provides both the operator CLI and the `crustcompd` **Supervisor**.

### `etc/`

Contains all operator-authored configuration and station metadata. Nothing outside `etc/` should require manual editing during normal operations.

- **`etc/global.toml`** (`Layer 2` in config resolution): Holds node identity (`[node]`), **Inventory** backend settings (`[inventory]`), global log verbosity (`[logging]`), shared-memory override (`[ipc]`), and **Supervisor** shutdown grace defaults (`[supervisor]`). `crustcomp init` creates a minimal `etc/global.toml` only when missing and never overwrites user edits.
- **`etc/enabled.toml`**: Tracks the list of services started automatically when `crustcomp start` runs without explicit arguments. Managed via `crustcomp enable` and `crustcomp disable`.
- **`etc/marketplaces.toml`**: The registered Marketplaces and their pinned keys. Managed via `crustcomp marketplace add` and `remove`.
- **`etc/plugins/<name>.toml`** (`Layer 3`): Holds node-level configuration overrides for a specific component `<name>`. Files here are preserved across upgrades and removals.
- **`etc/inventory/`**: Stores raw seismological station metadata in any combination of **FDSN StationXML**, **SeisComP SC3ML**, and **Dataless SEED** files.
  - Subdirectories are scanned recursively during `crustcomp inventory sync` and `DirectInventory::load_root`.
  - Dot-files and dot-directories (entries whose filename begins with `.`, such as `.git` or `.hidden.xml`) are skipped automatically.
  - Directory symlink loops and dangling symlinks are skipped safely, while regular files and valid file/dir symlinks are deduplicated by canonical path.
- **`etc/bindings/profiles/<profile>.toml`** (`Layer 4`): Flat directory containing reusable **Binding Profiles** referenced by **Station Bindings**. Subdirectories inside `profiles/` are not used.
- **`etc/bindings/stations/<NET>_<STA>.toml`** (`Layer 5`): Flat directory mapping individual seismic stations (`NET.STA`) to ordered `profiles`, generic `tags`, and per-station parameter overrides.

### `plugins/`

Reserved core-managed directory created by `crustcomp init`. When runtime components are installed into an instance, their directories (`plugins/<name>/`, containing `defaults.toml` at `Layer 1`) reside here. Operators should treat `plugins/` as read-only managed state and place all customizations in `etc/plugins/<name>.toml` and `etc/bindings/`.

### `var/`

Holds mutable runtime artifacts, sockets, compiled binary caches, local data files, and logs. Everything under `var/` can be regenerated or recreated at runtime (except stateful databases or data files placed explicitly in `var/data/`).

#### `var/run/`

- **Permissions:** Both `crustcomp init` and `crustcompd` startup enforce mode `0700` on `var/run/` so only the owning user can access control sockets.
- **`crustcompd.lock`:** Held with a non-blocking exclusive `flock(LOCK_EX | LOCK_NB)` by the active **Supervisor**. Starting a second `crustcompd` against the same `$CRUSTCOMP_ROOT` fails immediately instead of corrupting state.
- **`crustcompd.pid`:** Written atomically (`write_file_atomic`) with the running **Supervisor** PID and removed on clean shutdown.
- **`crustcompd.sock`:** Unix Domain Socket (`0600`) used by `crustcomp start`, `crustcomp stop`, and `crustcomp status` to communicate with the running **Supervisor**.
- **`<name>.sock`:** Per-service Unix Domain Socket used by `crustcomp reload` and `crustcomp inventory sync` to trigger live reloads without process restarts.
- **SHM fallback role:** If `/dev/shm` is unavailable or fails security checks, shared-memory ringbuffers fall back to `var/run/`.

#### `var/cache/`

- **`inventory.rkyv`:** Compiled lightweight binary snapshot of everything in `etc/inventory/` (schema version `1`), produced by default on `crustcomp inventory sync` for real-time acquisition Plugins.
- **`inventory-responses.rkyv` (opt-in Tier 2):** Compiled deduplicated instrument-response cascades and `restrictedStatus` metadata (schema version `1`), produced only when passing `crustcomp inventory sync --with-responses` or setting `[inventory].sync_responses = true` in `etc/global.toml`, and opened on demand by Plugins via `PluginContext::open_response_inventory()`.
- **Zero-copy sharing:** Local processes open `var/cache/inventory.rkyv` (and optionally `var/cache/inventory-responses.rkyv`) via read-only `mmap` and validate on open using `rkyv` `bytecheck`. All co-located processes share the same OS page-cache memory pages.
- **Atomic updates:** `crustcomp inventory sync` (and `--with-responses`) serializes and writes to a temporary file inside `var/cache/`, calls `sync_all()`, and atomically replaces the target cache. When `--with-responses` or `sync_responses = true` is active, Tier 2 is pre-validated before updating `inventory.rkyv` so a parse error in any input file preserves both prior valid caches intact.

#### `var/data/`

Reserved for persistent local data files generated at runtime (for example, local SQLite database files when `[inventory].source = "sqlite"` or local state persisted across restarts).

#### `var/log/`

- **`crustcompd.log`:** Captures **Supervisor** stdout and stderr when running in detached mode.
- **`<name>.log`:** Structured per-service runtime log lines, inspected via `crustcomp logs <name> [--lines 50]`.

### `share/`

Populated by `crustcomp init` with static read-only core assets without overwriting existing files.

---

## 4. External Shared Memory Directory (`shm_dir`)

For high-throughput local IPC ringbuffers (`shm://` URIs), CrustComP avoids writing ringbuffer files onto disk-backed filesystems when Linux `tmpfs` is available. `CrustRoot::shm_dir()` resolves the directory in strict 4-step precedence:

1. **`CRUSTCOMP_SHM_DIR` environment variable:** Used when set and non-empty.
2. **`[ipc].shm_dir` in `etc/global.toml`:** Relative paths resolve against `$CRUSTCOMP_ROOT`; absolute paths are used as configured.
3. **Auto-detected `/dev/shm` directory:** On Linux, if `/dev/shm` is a writable `tmpfs`, CrustComP uses:
   ```text
   /dev/shm/crustcomp-<uid>-<fnv1a64_hex>
   ```
   where `<uid>` is the effective user ID (`geteuid()`) and `<fnv1a64_hex>` is a deterministic 16-character hexadecimal FNV-1a 64-bit hash of the canonical `$CRUSTCOMP_ROOT` path. This guarantees separate `$CRUSTCOMP_ROOT` instances on the same host never collide in `/dev/shm`.
4. **Safe fallback to `$CRUSTCOMP_ROOT/var/run/`:** Used if `/dev/shm` is missing, read-only, not backed by `tmpfs`, or fails ownership/symlink checks.

When auto-creating the `/dev/shm` directory (`ensure_shm_dir()`), CrustComP opens the path with `O_NOFOLLOW | O_DIRECTORY`, verifies `S_ISDIR`, confirms `st_uid == geteuid()`, verifies `TMPFS_MAGIC` without `ST_RDONLY`, and enforces mode `0700` via `fchmod`. If an attacker or another user pre-created a symlink or foreign directory at that path, CrustComP rejects it and falls back cleanly to `$CRUSTCOMP_ROOT/var/run/` (`0700`).

---

## 5. Ownership, Permissions, and Backup Summary

A command that changes the root (for example `init`, `import`, `plugin install`, `enable`, `start`, `stop` and `reload`) must run as the user who owns the root directory. Anyone else, `root` included, is refused before anything changes, and the message names the command to run, for a system install `sudo -u crustcomp crustcomp ...`. `sudo` drops `CRUSTCOMP_ROOT`, so pass `--root` as the message shows. Commands that only read, and `start --foreground` (for containers), skip the check; file permissions still apply to them.

| Path | Managed By | Typical Permissions | Back Up / Track in Git |
| :--- | :--- | :--- | :--- |
| `bin/crustcomp` | Installer (`install.sh`) | `0755` | No (reinstallable binary) |
| `etc/global.toml` | Operator (seeded by `init`) | Standard user read/write | **Yes** (exclude secrets if any) |
| `etc/enabled.toml` | CLI (`enable` / `disable`) | Standard user read/write | **Yes** |
| `etc/plugins/*.toml` | Operator | Standard user read/write (`0600` if holding credentials) | **Yes** |
| `etc/inventory/` | Operator / `import seiscomp` | Standard user read/write | **Yes** |
| `etc/bindings/` | Operator / `import seiscomp` | Standard user read/write | **Yes** |
| `plugins/` | Core installation tools | Managed | No |
| `share/` | `crustcomp init` | Managed | No |
| `var/run/` | `crustcompd` **Supervisor** | **`0700`** (sockets `0600`) | No (ephemeral runtime state) |
| `var/cache/inventory.rkyv` | `crustcomp inventory sync` | Generated file | No (rebuild with `inventory sync`) |
| `var/cache/inventory-responses.rkyv` | `crustcomp inventory sync --with-responses` | Generated file (opt-in) | No (rebuild with `inventory sync --with-responses`) |
| `var/data/` | Local runtime services | User-owned | Depends on workload (back up DB/state if used) |
| `var/log/` | `crustcompd` | User-owned | Optional (log retention/archival only) |

## Next Steps

- [03-toml-configuration.md](03-toml-configuration.md): Full schema and precedence rules for every TOML file under `etc/`.
- [05-config-recommendations.md](05-config-recommendations.md): Recommended `.gitignore` rules, file naming patterns, and edit validation workflows.
