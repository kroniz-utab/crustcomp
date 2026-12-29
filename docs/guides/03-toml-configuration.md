# CrustComP TOML Configuration Reference

CrustComP stores all runtime configuration, startup lists, **Binding Profiles**, and **Station Bindings** as TOML files under `$CRUSTCOMP_ROOT`. Configuration is read directly at startup and on live `crustcomp reload` without an intermediate translation step.

## 1. The 6-Layer Precedence Model

When resolving configuration for a component `<name>` (optionally in the context of a specific seismic station `NET.STA`), CrustComP merges up to six layers in strict ascending precedence. Higher-numbered layers override earlier ones:

| Precedence | File or Source | Scope | Applies When |
| :--- | :--- | :--- | :--- |
| `1` (lowest) | `plugins/<name>/defaults.toml` | Component baseline defaults | Always (if present) |
| `2` | `etc/global.toml` | Node-wide settings | Always (if present) |
| `3` | `etc/plugins/<name>.toml` | Component overrides on this node | Always (if present) |
| `4` | `etc/bindings/profiles/<profile>.toml` | Shared **Binding Profiles** (in listed order) | Only when `--station NET.STA` is given and referenced in `profiles` |
| `5` | `etc/bindings/stations/<NET>_<STA>.toml` | Per-station **Station Binding** | Only when `--station NET.STA` is given and file exists |
| `6` (highest) | `--set key=value` CLI flags | Invocation-time overrides | When passed on CLI |

### Deep-Merge Rules

- **TOML tables merge recursively key-by-key:** Setting `[logging].level = "debug"` in `etc/global.toml` overrides only `level`, leaving other keys under `[logging]` (such as `format`) from earlier layers intact.
- **Scalars replace earlier values:** Strings, integers, floats, and booleans in a higher layer overwrite earlier values at the same key path.
- **Arrays replace earlier arrays completely:** Lists (`[...]`) are not concatenated or deduplicated across layers. If Layer 1 sets `streams = ["LHZ"]` and Layer 4 sets `streams = ["BHZ", "BHN", "BHE"]`, the resolved value is `["BHZ", "BHN", "BHE"]`.

### Reserved Directives in Binding Layers (`4` and `5`)

Three top-level keys receive special handling inside `etc/bindings/profiles/<profile>.toml` and `etc/bindings/stations/<NET>_<STA>.toml`:

- `profiles`: Array of strings (valid only in Layer 5 **Station Bindings**). Consumed to load Layer 4 **Binding Profiles** in order; removed from the final merged config. Nested `profiles` inside a **Binding Profile** is forbidden and returns an error.
- `plugins`: Table keyed by component name (`[plugins.<name>]`). Only the sub-table matching the target `<name>` is merged into the top level for `<name>`. Other `[plugins.<other>]` sub-tables are discarded so settings never leak across components. The `plugins` wrapper key itself is removed from the final output.
- `tags`: Must be an array of strings if present; validated during extraction and preserved in the resolved output.

---

## 2. `etc/global.toml` (Node-Wide Configuration)

`etc/global.toml` is Layer 2 and defines host-level identity, **Inventory** source/read behavior, global logging, shared-memory placement, and **Supervisor** stop timeouts.

Running `crustcomp init` creates this minimal starter file when `etc/global.toml` does not yet exist:

```toml
[node]
id = "default"

[inventory]
source = "files"
read_mode = "rkyv"

[logging]
level = "info"
```

### Complete Core Schema for `etc/global.toml`

#### `[node]`

| Key | Type | Default | Description |
| :--- | :--- | :--- | :--- |
| `id` | String | `"default"` | Logical identifier for this CrustComP node |

#### `[inventory]`

| Key | Type | Default | Allowed / Description |
| :--- | :--- | :--- | :--- |
| `source` | String | `"files"` | Authoritative **Inventory** source: `"files"` (local `etc/inventory/`), `"orchestrator"`, `"sqlite"`, or `"postgres"`. Note: `crustcomp inventory sync` requires `source = "files"`. |
| `read_mode` | String | `"rkyv"` | Local read path: `"rkyv"` (zero-copy `mmap` cache at `var/cache/inventory.rkyv`) or `"sql"`. `"sql"` is reserved: nothing queries a database yet, and `inventory list` reads the files in `etc/inventory/` directly. |
| `endpoint` | String | _(none)_ | Optional endpoint URL when `source = "orchestrator"`. |
| `dsn` | String | _(none)_ | Optional SQLite path or PostgreSQL DSN when `source = "sqlite"` or `"postgres"`. |
| `sync_responses` | Boolean | `false` | When `true`, `crustcomp inventory sync` also compiles the opt-in Tier 2 response cache at `var/cache/inventory-responses.rkyv` (full response cascades and `restrictedStatus`). Leave `false` for lightweight `inventory.rkyv`-only acquisition nodes, or pass `--with-responses` per run. |

#### `[logging]`

| Key | Type | Default | Description |
| :--- | :--- | :--- | :--- |
| `level` | String | `"info"` | Node-wide default log level (such as `"error"`, `"warn"`, `"info"`, `"debug"`, `"trace"`). |

#### `[ipc]`

| Key | Type | Default | Description |
| :--- | :--- | :--- | :--- |
| `shm_dir` | String | _(auto-detected)_ | Explicit directory for `shm://` ringbuffer files. Absolute paths are used verbatim; relative paths resolve against `$CRUSTCOMP_ROOT`. Overridden by the `CRUSTCOMP_SHM_DIR` environment variable. When unset or empty, CrustComP auto-detects `/dev/shm/crustcomp-<uid>-<hash>` and falls back to `var/run/`. |

#### `[supervisor]` and `[supervisor.plugins.<name>]`

| Key | Type | Default | Valid Range & Behavior |
| :--- | :--- | :--- | :--- |
| `stop_grace_timeout_secs` | Integer | `10` | Seconds `crustcompd` waits after sending `SIGTERM` before forcefully killing a process. Valid range: `1` to `3600`. Values greater than `3600` are clamped to `3600` with a warning; non-integers or values `< 1` emit a warning and are ignored. |

You can set a global timeout under `[supervisor]` and per-service timeouts under `[supervisor.plugins.<name>]`. The **Supervisor** resolves the effective stop grace timeout for `<name>` in this exact ascending order:

1. Built-in default (`10` seconds)
2. `plugins/<name>/defaults.toml` -> `[supervisor].stop_grace_timeout_secs`
3. `etc/global.toml` -> `[supervisor].stop_grace_timeout_secs`
4. `etc/global.toml` -> `[supervisor.plugins.<name>].stop_grace_timeout_secs`
5. `etc/plugins/<name>.toml` -> `[supervisor].stop_grace_timeout_secs`

### Annotated `etc/global.toml` Example

```toml
[node]
id = "acq-node-01"

[inventory]
source = "files"
read_mode = "rkyv"
# Opt-in Tier 2 full-response & restrictedStatus cache (`var/cache/inventory-responses.rkyv`):
# sync_responses = false
# Optional when using external sources:
# endpoint = "https://coord.example.org:8443"
# dsn = "var/data/inventory.sqlite"

[logging]
level = "info"

[ipc]
# Leave unset to auto-use /dev/shm/crustcomp-<uid>-<hash>
# shm_dir = "/dev/shm/crustcomp-custom"

[supervisor]
stop_grace_timeout_secs = 15

[supervisor.plugins.archiver]
stop_grace_timeout_secs = 45
```

---

## 3. `etc/enabled.toml` (Supervisor Startup List)

`etc/enabled.toml` stores the list of installed services started automatically when `crustcomp start` is invoked without explicit positional arguments.

```toml
plugins = [
    "acq-svc",
    "archive-svc",
]
```

| Key | Type | Default | Description |
| :--- | :--- | :--- | :--- |
| `plugins` | Array of strings | `[]` | Ordered list of component names managed on `crustcomp start` |

Use the CLI commands rather than editing manually so identifiers and installation state are validated and the file is written atomically:

```bash
crustcomp enable acq-svc archive-svc
crustcomp disable archive-svc
```

---

## 4. `etc/plugins/<name>.toml` (Per-Component Overrides)

Each file in `etc/plugins/<name>.toml` represents Layer 3 for the component named `<name>`. It overrides `plugins/<name>/defaults.toml` and `etc/global.toml`, and applies across all stations unless further refined by a **Binding Profile** or **Station Binding**.

Example `etc/plugins/acq.toml`:

```toml
# Overrides [logging].level from etc/global.toml for this service only
[logging]
level = "debug"

# Highest-precedence shutdown grace timeout for this service
[supervisor]
stop_grace_timeout_secs = 20

# Service-specific configuration keys
[acquisition]
port = 18000
buffer_kb = 128
```

User edits in `etc/plugins/<name>.toml` are preserved across `crustcomp init` and software upgrades.

---

## 5. `etc/bindings/profiles/<profile>.toml` (Binding Profiles)

A **Binding Profile** is a reusable named TOML file stored directly under `etc/bindings/profiles/<profile>.toml`. Station bindings reference profiles by filename stem (`<profile>` without `.toml`).

### Rules and Constraints

- `<profile>` must be a single valid identifier (non-empty, not `.` or `..`, and free of `/`, `\`, or NUL).
- Keys placed at the top level of the profile apply to **every** component resolving a station that references the profile.
- Tables under `[plugins.<name>]` apply **only** when resolving `<name>`.
- `tags` (array of strings) may be defined either at top level or inside `[plugins.<name>]`.
- **Forbidden:** A **Binding Profile** cannot contain a `profiles = [...]` key. Referencing profiles inside profiles fails with an `InvalidBindingField` error.

### Annotated Example (`etc/bindings/profiles/broadband_100hz.toml`)

```toml
# Shared across all services for stations using this profile
streams = ["HHZ", "HHN", "HHE"]
sample_rate = 100
tags = ["sensor:broadband", "rate:100hz"]

# Scoped only to a service named "acq"
[plugins.acq]
timeout_ms = 8000
reconnect_ms = 250

# Scoped only to a service named "archiver"
[plugins.archiver]
retention_days = 90
```

---

## 6. `etc/bindings/stations/<NET>_<STA>.toml` (Station Bindings)

A **Station Binding** defines Layer 5 overrides for one seismic station identified by `NET.STA`.

### Filename Mapping

`NET.STA` maps strictly to `<NET>_<STA>.toml` inside `etc/bindings/stations/`:

- `IU.ANMO` -> `etc/bindings/stations/IU_ANMO.toml`
- `GE.APE` -> `etc/bindings/stations/GE_APE.toml`

Both `<NET>` and `<STA>` must be single valid segments without `.`, `/`, `\`, or NUL.

### Profile Ordering and Overrides

- `profiles = ["profile_a", "profile_b"]` loads `profile_a.toml` first and `profile_b.toml` second. Because later merges overwrite earlier keys, `profile_b` wins on conflicting keys, and the **Station Binding** itself overrides all listed profiles.
- Every profile listed in `profiles` must exist on disk at `etc/bindings/profiles/<profile>.toml`, or `resolve_config` fails with `MissingProfile`.
- `tags = [...]` replaces any `tags` array from earlier layers.

### Worked Example Tracing All 6 Layers

Suppose you have:

1. `plugins/acq/defaults.toml`:
   ```toml
   port = 18000
   timeout_ms = 5000
   streams = ["LHZ"]

   [logging]
   level = "error"
   format = "text"
   ```
2. `etc/global.toml`:
   ```toml
   [node]
   id = "node-alpha"

   [logging]
   level = "info"
   ```
3. `etc/plugins/acq.toml`:
   ```toml
   port = 18001
   ```
4. `etc/bindings/profiles/broadband_100hz.toml` and `etc/bindings/profiles/island_link.toml`:
   ```toml
   # broadband_100hz.toml
   streams = ["BHZ", "BHN", "BHE"]

   [plugins.acq]
   timeout_ms = 8000
   ```
   ```toml
   # island_link.toml
   [plugins.acq]
   timeout_ms = 12000
   ```
5. `etc/bindings/stations/GE_APE.toml`:
   ```toml
   profiles = ["broadband_100hz", "island_link"]
   tags = ["region:mediterranean", "island"]

   [plugins.acq]
   port = 18005

   [plugins.archiver]
   retention_days = 365
   ```
6. CLI override: `--set logging.level=debug`

Inspect the merged result for `acq` at station `GE.APE`:

```bash
crustcomp config show acq --station GE.APE --set logging.level=debug
```

Resolved output:

```toml
port = 18005
streams = ["BHZ", "BHN", "BHE"]
tags = ["region:mediterranean", "island"]
timeout_ms = 12000

[logging]
format = "text"
level = "debug"

[node]
id = "node-alpha"
```

Notice:

- `logging.format = "text"` survived from Layer 1 while `logging.level` resolved from `"error"` -> `"info"` -> `"debug"` (Layer 6).
- `timeout_ms` resolved to `12000` because `island_link` appears after `broadband_100hz` in `profiles`.
- `port` resolved to `18005` from Layer 5.
- `profiles`, `plugins`, and `[plugins.archiver]` (`retention_days`) do not appear in the resolved output for `acq`.

---

## 7. CLI Inspection and `--set` Parsing Rules

### `crustcomp config show`

```bash
crustcomp config show <NAME> [--station NET.STA] [--format toml|json] [--set KEY=VALUE ...]
```

- Omit `--station` to inspect Layers 1, 2, 3, and 6 only (node-level effective config).
- Pass `--format json` to emit machine-readable JSON for automation or CI checks.
- Repeat `--set KEY=VALUE` to apply multiple Layer 6 overrides.

### `--set` Type Parsing

`--set key=value` accepts dotted path segments (for example `logging.level=debug`) and parses the right-hand side as a TOML value first, falling back to a plain string if it is not a valid TOML literal:

- `--set port=18000` -> integer `18000`
- `--set enabled=true` -> boolean `true`
- `--set 'tags=["a","b"]'` -> string array `["a", "b"]`
- `--set 'loc="00"'` -> string `"00"` (use quotes around leading-zero codes so they are not parsed as integer `0`)
- `--set logging.level=debug` -> string `"debug"` (unquoted non-literal fallback)

### Live Reload vs Restart

- Run `crustcomp reload [--json] [names...]` after editing TOML files or running `crustcomp inventory sync` (with or without `--with-responses`) to apply configuration, `inventory.rkyv`, and `inventory-responses.rkyv` updates without restarting running processes.
- Changes to `[ipc].shm_dir` or `[supervisor]` stop grace timeouts take effect on next **Supervisor** start/stop lifecycle (`crustcomp stop` followed by `crustcomp start`).

---

## 8. Core-Managed State Files (Do Not Hand-Edit)

Depending on which core commands you run, CrustComP also maintains internal state manifests such as `etc/marketplaces.toml` and `plugins/installed.toml`. These files are written atomically by `crustcomp` itself and are not part of operator-authored configuration.

## Next Steps

- [04-migrating-from-seiscomp.md](04-migrating-from-seiscomp.md): Convert an existing SeisComP tree into CrustComP TOML and **Inventory** files.
- [05-config-recommendations.md](05-config-recommendations.md): Naming conventions, profile design patterns, and operational checklists.
