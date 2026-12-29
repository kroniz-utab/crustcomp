# Configuration File Recommendations and Best Practices

This guide outlines naming conventions, directory layouts, TOML hygiene, and change-validation workflows grounded in how CrustComP parses and resolves files on disk.

## 1. Inventory Files (`etc/inventory/`)

### Rules Enforced by the Core Parser

- `crustcomp inventory sync` traverses `etc/inventory/` recursively.
- Entries starting with `.` (dot-files and dot-directories such as `.git`, `.DS_Store`, or `.tmp`) are ignored.
- **Every non-dot regular file inside `etc/inventory/` is parsed.** Leaving `README.md`, `.txt`, `.bak`, `.old`, or archive files in `etc/inventory/` causes `crustcomp inventory sync` to fail with `unrecognized inventory format`.
- Format detection checks XML root tags (`<FDSNStationXML>`, `<seiscomp>`, `<Inventory>`) and SEED volume headers first, then falls back to filename suffixes (`.sc3ml`, `.dataless`, `.seed`, `.dlsv`).
- Duplicate `(network, station, start)` entries across files are merged; when looking up a single station, `find_station` prefers open-ended epochs (`end = None`), then the latest `start` and `end`.

### Recommended File Layouts and Naming

Keep `etc/inventory/` strictly limited to valid **Inventory** files, and use standard filename suffixes matching each format (`.xml` for StationXML, `.sc3ml` for SC3ML, `.dataless` for Dataless SEED):

- **Small to medium networks (under ~100 stations):** One file per network:
  ```text
  etc/inventory/
  ├── GE.sc3ml
  └── IU.xml
  ```
- **Large networks (100+ stations or multi-agency deployments):** One subdirectory per FDSN network code, one file per station using uppercase `<NET>_<STA>`:
  ```text
  etc/inventory/
  ├── GE/
  │   ├── GE_APE.sc3ml
  │   └── GE_MORC.sc3ml
  └── IU/
      ├── IU_ANMO.xml
      └── IU_COLA.xml
  ```

### Additional Inventory Recommendations

- Keep each station's complete epoch history inside one canonical file rather than duplicating the same `(NET, STA, start)` record across multiple files.
- Never store documentation notes, backups, or scratch exports inside `etc/inventory/`; store those outside `$CRUSTCOMP_ROOT/etc/inventory/`.

---

## 2. Binding Profiles (`etc/bindings/profiles/`)

### Rules Enforced by the Resolver

- `etc/bindings/profiles/` is a **flat** directory (`etc/bindings/profiles/<profile>.toml`); subdirectories are not resolved.
- `<profile>` must be a valid single path segment (non-empty, not `.` or `..`, no `/`, `\`, or NUL).
- **Nested `profiles = [...]` inside a Binding Profile are rejected.** Composition happens only in the **Station Binding**'s `profiles` array.

### Recommended Naming Conventions

Use lowercase ASCII with underscores (`snake_case`) consistently, and prefix filenames by scope so listings stay organized alphabetically:

| Prefix Pattern | Purpose | Examples |
| :--- | :--- | :--- |
| `global_<class>.toml` | Sensor/sampling settings shared across components | `global_broadband_100hz.toml`, `global_shortperiod.toml`, `global_strongmotion.toml` |
| `site_<trait>.toml` | Site or telemetry characteristics | `site_island.toml`, `site_borehole.toml`, `site_satellite_link.toml` |
| `<component>_<variant>.toml` | Component-specific presets (matches `import seiscomp` output) | `acq_highrate.toml`, `archiver_longterm.toml` |

### Composition Best Practices

- **Keep profiles small and orthogonal:** Separate instrumentation/stream settings (`global_broadband_100hz`) from operational traits (`site_satellite_link`) rather than duplicating huge monolithic profiles per combination.
- **Order `profiles` from general to specific:** Because Layer 4 merges profiles left-to-right, list broad baselines first and specialized overrides last:
  ```toml
  profiles = ["global_broadband_100hz", "site_satellite_link", "acq_highrate"]
  ```
- **Remember array replacement semantics:** Lists (`streams`, `tags`, etc.) replace earlier lists completely instead of merging elements. Do not split items of the same array across two profiles expecting them to combine.

---

## 3. Station Bindings (`etc/bindings/stations/`)

### Mandatory Naming Rule

Name every **Station Binding** file strictly as `<NET>_<STA>.toml` in uppercase matching the network and station codes in your **Inventory**:

- Correct: `IU_ANMO.toml`, `GE_APE.toml`
- Incorrect: `station_IU_ANMO.toml` (SeisComP naming), `iu_anmo.toml` (case mismatch), `IU.ANMO.toml` (dot instead of underscore)

### Minimal Station Binding Pattern

Treat **Station Bindings** as concise composition manifests rather than dumping duplicate parameters into every station file:

```toml
# etc/bindings/stations/IU_ANMO.toml
profiles = ["global_broadband_100hz", "tier_backbone"]
tags = ["region:namerica", "tier:1", "sensor:sts2"]

# Only include parameters genuinely unique to this station
[plugins.acq]
time_correction_secs = 0.015
```

### Station Tagging Recommendations

- Define `tags` in a single clear layer (typically the **Station Binding**, or a dedicated `tier_*` profile) because `tags` arrays replace earlier layers rather than appending.
- Use consistent `namespace:value` strings such as `region:sumatra`, `tier:1`, `agency:bmkg`, or `sensor:broadband`.

### Data-Type Hygiene

- **Always quote SEED location codes:** Write `"00"`, `"01"`, `"10"`, or `""`. Unquoted `00` in hand-written TOML is invalid TOML syntax (`0` is an integer, `00` fails to parse).
- **Use native TOML types:** Write booleans (`true` / `false`), numbers (`100`, `3.5`), and arrays (`["BHZ", "BHN", "BHE"]`) rather than comma-separated strings.

---

## 4. `etc/global.toml` and `etc/plugins/<name>.toml`

- **Set a unique `[node].id`:** Immediately replace `"default"` in `etc/global.toml` with a unique host or role name (for example `"edge-sumatra-01"` or `"core-archive-01"`).
- **Keep `etc/global.toml` strictly node-wide:** Only put settings that apply across the whole host (`[node]`, `[inventory]`, `[logging]`, `[ipc]`, `[supervisor]`) in `etc/global.toml`. Put single-component parameters in `etc/plugins/<name>.toml`.
- **Never edit `plugins/<name>/defaults.toml`:** Overrides belong in `etc/plugins/<name>.toml` (Layer 3), which survives upgrades untouched.
- **Leave `[ipc].shm_dir` unset by default:** On standard Linux hosts, CrustComP automatically isolates `/dev/shm/crustcomp-<uid>-<hash>` with mode `0700`. Only override `[ipc].shm_dir` (or `CRUSTCOMP_SHM_DIR`) on hosts with unusually small `/dev/shm` tmpfs limits or container restrictions.
- **Tune `stop_grace_timeout_secs` carefully:** Leave the global default at `10` seconds (or `15` seconds) and increase `[supervisor.plugins.<name>].stop_grace_timeout_secs` (or `[supervisor]` in `etc/plugins/<name>.toml`) only for services that flush buffered writes on exit. Keep values within `1` to `3600` seconds.

---

## 5. Version Control, Permissions, and Validation Workflow

### Git Tracking for `$CRUSTCOMP_ROOT`

Store `$CRUSTCOMP_ROOT/etc/` in Git for auditability and rollback, while ignoring generated runtime directories:

```gitignore
# Recommended .gitignore inside $CRUSTCOMP_ROOT
bin/
plugins/
share/
var/
```

Do not track `var/cache/inventory.rkyv`, `var/cache/inventory-responses.rkyv`, `var/run/`, `var/log/`, or `bin/` in Git.

### Secrets and File Permissions

- **Avoid plaintext secrets in Git:** If `[inventory].dsn` or a service override contains credentials (for example a PostgreSQL DSN), keep secret values out of version control or inject restricted config files with mode `0600`:
  ```bash
  chmod 0600 "$CRUSTCOMP_ROOT/etc/global.toml"
  ```
- **Leave `var/run/` at `0700`:** `crustcomp init` and `crustcompd` enforce `0700` on `var/run/` and `0600` on `crustcompd.sock`; do not relax these permissions manually.

### Safe Edit-and-Verify Workflow

Run this four-step loop whenever changing configuration or **Inventory** files:

1. **Validate resolved TOML across representative stations:**
   ```bash
   crustcomp config show <name> --station <NET.STA>
   # Optional machine-checkable JSON in CI:
   crustcomp config show <name> --station <NET.STA> --format json >/dev/null
   ```
   This catches syntax errors, broken `profiles` references, invalid `tags`/`plugins` types, and unintended array replacements before live services read them.

2. **Recompile and inspect Inventory after any `etc/inventory/` edit:**
   ```bash
   crustcomp inventory sync
   crustcomp inventory list --station <NET.STA>

   # On nodes running response-aware Plugins (e.g. crust-fdsnws), also build/inspect Tier 2:
   crustcomp inventory sync --with-responses
   crustcomp inventory list --with-responses --station <NET.STA>
   ```
   Keep `[inventory].sync_responses = false` on lightweight acquisition-only nodes so only `var/cache/inventory.rkyv` is generated; set `[inventory].sync_responses = true` (or pass `--with-responses`) on FDSN/response nodes. Because `inventory sync` validates and writes atomically, a parse error leaves the active `var/cache/inventory.rkyv` (and `var/cache/inventory-responses.rkyv`, when synced) untouched.

3. **Apply updates live without restarting `crustcompd`:**
   ```bash
   crustcomp reload
   ```
   (Note: `crustcomp inventory sync` also notifies currently running sockets to reload `inventory.rkyv` and pick up updated `inventory-responses.rkyv` on demand automatically.)

4. **Confirm runtime health and logs:**
   ```bash
   crustcomp status
   crustcomp logs <name> --lines 50
   ```
