# Step-by-Step Guide: Migrating from SeisComP to CrustComP

CrustComP includes a built-in, non-destructive importer (`crustcomp import seiscomp`) that translates legacy SeisComP v7 configuration trees (`etc/*.cfg`, `etc/key/`, and `etc/inventory/`) into CrustComP's TOML configuration layers and native **Inventory** directory without modifying `$SEISCOMP_ROOT`.

## 1. Conceptual and File Mapping

| SeisComP | CrustComP Core | Notes |
| :--- | :--- | :--- |
| `etc/global.cfg` | `etc/global.toml` | Deep-merged over CrustComP's starter `etc/global.toml` |
| `etc/<module>.cfg` | `etc/plugins/<module>.toml` | One TOML file per non-symlink `.cfg` file |
| `etc/key/<module>/profile_<name>` | `etc/bindings/profiles/<module>_<name>.toml` | Reusable **Binding Profiles**; `global` keys stay top-level, module keys nest under `[plugins.<module>]` |
| `etc/key/station_<NET>_<STA>` + `etc/key/<module>/station_<NET>_<STA>` | `etc/bindings/stations/<NET>_<STA>.toml` | **Station Bindings** with ordered `profiles = [...]` (`global_*` profiles ordered first) |
| `etc/inventory/` + SQL DB / `scxmldump` | `etc/inventory/` + `var/cache/inventory.rkyv` (and opt-in `inventory-responses.rkyv`) | Native StationXML, SC3ML, and Dataless SEED compiled into shared zero-copy `mmap` caches (`--with-responses` for FDSN response cascades) |
| `scmaster` XML `Notifier` (`scmp://`) | `"event-store"` capability over `TOPIC_EVENT` (`4`) | Canonical `EventRecord` / `EventQuery` / `EventBusNotification` JSON IPC over UDS or mTLS `FrameConn` |
| `seiscomp update-config` | _(eliminated)_ | CrustComP reads TOML directly at startup and on `crustcomp reload` |
| `seiscomp` CLI / startup scripts | `crustcomp` CLI + `crustcompd` **Supervisor** + `systemd` | Single static binary (`crustcomp`) and generated `crustcompd.service` unit |

---

## 2. Pre-Migration Checklist

Before running the importer:

1. **Verify `crustcomp` is installed:**
   ```bash
   crustcomp version
   ```
2. **Locate and inspect `$SEISCOMP_ROOT`:** Typically `/opt/seiscomp` or `~/seiscomp`. Ensure your current user has read permissions on `$SEISCOMP_ROOT/etc/`.
3. **Check for symlinks inside `$SEISCOMP_ROOT/etc/`:** For safety, `crustcomp import seiscomp` skips symlinks in `etc/`, `etc/key/`, and `etc/inventory/` and emits a warning. If you rely on symlinked `.cfg` or inventory files, resolve or copy the real target files first, or copy them manually afterward.
4. **Check for `include` paths escaping `$SEISCOMP_ROOT`:** The importer parses `include` directives recursively, but enforces strict path containment inside `$SEISCOMP_ROOT`. Any `include` pointing outside `$SEISCOMP_ROOT` aborts the import with a parse error.
5. **Choose a target `$CRUSTCOMP_ROOT`:** For your first pass, test against a staging directory using `--root /tmp/crustcomp-staging` before importing into your production `$CRUSTCOMP_ROOT` (see the [lookup order](02-folder-architecture.md#1-resolving-crustcomp_root)).

---

## 3. Step 1: Initialize Target `$CRUSTCOMP_ROOT` (Optional)

`crustcomp import seiscomp` creates the directory layout if the target is uninitialized. Run `crustcomp init` as well: only `init` registers the [official Plugin catalog](01-installation.md#8-installing-plugins).

```bash
crustcomp --root /srv/crustcomp init
```

Existing keys in `etc/global.toml` are preserved and merged when `import seiscomp` runs.

Re-running `import seiscomp` never overwrites existing plugin overrides, binding profiles, station bindings or inventory files (each is reported as a warning); pass `--force` to overwrite them.

---

## 4. Step 2: Run `crustcomp import seiscomp`

Run the importer pointing at your legacy `$SEISCOMP_ROOT`:

```bash
crustcomp --root /srv/crustcomp import seiscomp /opt/seiscomp
```

Or without `--root`, using the [lookup order](02-folder-architecture.md#1-resolving-crustcomp_root):

```bash
crustcomp import seiscomp /opt/seiscomp
```

Example command output:

```text
Imported SeisComP from /opt/seiscomp into /srv/crustcomp:
  global config: etc/global.toml (merged)
  plugin configs (3): scautopick, seedlink, slarchive
  binding profiles: 6
  station bindings: 42
  inventory files copied: 14
Warnings (4):
  - /opt/seiscomp/etc/global.cfg:12 [plugins]: legacy C++ .so 'plugins' setting (...) is not binary-compatible with CrustComP; review and install equivalent CrustComP Plugins/Drivers
  - ...
```

### How the Importer Converts Files

#### 1. `.cfg` Files (`etc/global.cfg` and `etc/<module>.cfg`)

The importer reads every non-symlink `etc/*.cfg` file and translates SeisComP syntax into TOML:

- **Comments and continuations:** Strips `#` comments outside quotes/escapes and joins trailing `\` line continuations.
- **Namespace blocks:** Converts `ns { key = val }` and nested `{ ... }` blocks into TOML `[ns]` tables.
- **`include` directives:** Expands included files inline (contained strictly within `$SEISCOMP_ROOT`).
- **`del` directives:** Removes previously defined keys matching `del <key>` in the active namespace.
- **Types and comma lists:** Converts unquoted `true`/`false` (case-insensitive) to booleans, clean integers/floats to numbers, and comma-separated values (`a, b, c`) to TOML arrays.
- **Leading-zero preservation:** Location codes such as `"00"` or unquoted `00` / `01` are kept as TOML strings (`"00"`, `"01"`), never converted to integer `0` or `1`.
- **Prefix scalar + child promotion (`_value`):** When a SeisComP config sets both a value on a key and child keys under that same prefix (common in `seedlink` `sources` and `arclink` `routes`), TOML cannot store a scalar and a table at the same path. The importer promotes the prefix into a table and preserves the scalar/list under `_value`:

  Legacy `.cfg`:
  ```text
  sources = RPSR
  sources.RPSR.address = 10.1.1.10
  sources.RPSR.group = rpsr
  ```

  Generated TOML:
  ```toml
  [sources]
  _value = "RPSR"

  [sources.RPSR]
  address = "10.1.1.10"
  group = "rpsr"
  ```

#### 2. Binding Profiles and Station Bindings (`etc/key/`)

- **Profiles (`etc/key/<module>/profile_<name>`):**
  - `etc/key/global/profile_<name>` becomes `etc/bindings/profiles/global_<name>.toml` with keys placed at the top level so every component inherits them. Reserved keys `plugins` and `profiles` are stripped with a warning if present.
  - `etc/key/<module>/profile_<name>` becomes `etc/bindings/profiles/<module>_<name>.toml` with its parameters wrapped under `[plugins.<module>]`.
- **Station index files (`etc/key/station_<NET>_<STA>`):**
  - Becomes `etc/bindings/stations/<NET>_<STA>.toml`.
  - Profile entries (`<module>:<profile>`) populate `profiles = [...]`, with `global_*` profiles automatically ordered before module-specific profiles (matching SeisComP's evaluation order).
  - Station-specific binding files (`etc/key/<module>/station_<NET>_<STA>`) are parsed and merged directly into `[plugins.<module>]` inside `etc/bindings/stations/<NET>_<STA>.toml`.

#### 3. Inventory Files (`etc/inventory/`)

The importer recursively walks `$SEISCOMP_ROOT/etc/inventory/` and copies regular files (preserving relative subdirectories) whose filename suffix matches one of:

- `.xml`
- `.sc3ml`
- `.scml`
- `.stationxml`
- `.dataless`
- `.seed`
- `.dlsv`

Non-matching files (such as `README.txt`) and symlinks are skipped with warnings so they do not break `crustcomp inventory sync`.

---

## 5. Step 3: Review and Resolve Importer Warnings

Review every line printed under `Warnings (...)` before putting the configuration into service. The importer flags conditions instead of silently dropping context:

| Warning Category | Cause | Action to Take |
| :--- | :--- | :--- |
| **Legacy C++ `.so` `plugins` setting** | `plugins = dbmysql, hypo71` in `.cfg` | C++ shared libraries are not binary-compatible with CrustComP. Remove the legacy `plugins` key from `etc/global.toml` or `etc/plugins/<name>.toml`. |
| **Database / credential options or URIs** | Keys like `database.*`, `db.*`, `*.password`, `*.passwd`, `*.secret`, or values containing `mysql://`, `postgresql://`, `postgres://`, `sqlite3://`, `scmp://`, `scmps://`, or `user:pass@` | Review `[inventory]` in `etc/global.toml`. If you use file-based **Inventory**, keep `source = "files"` and `read_mode = "rkyv"` and remove unused legacy database credentials. Never leave cleartext passwords in tracked config files. |
| **Unresolved `${VAR}` or `@MACRO@` references** | Values containing `${HOME}`, `${plugins}`, `@DATADIR@`, `@ROOTDIR@`, etc. | Values are preserved verbatim. Replace each macro/variable with a concrete path or literal value valid on the CrustComP host. |
| **Missing profile references** | `station_<NET>_<STA>` lists `<module>:<profile>` where `profile_<name>` was missing | Either create `etc/bindings/profiles/<module>_<profile>.toml` or remove the broken entry from `profiles` in `etc/bindings/stations/<NET>_<STA>.toml`. |
| **Orphaned module station bindings** | `etc/key/<module>/station_<NET>_<STA>` exists, but `etc/key/station_<NET>_<STA>` does not reference `<module>` | Inspect the orphaned source file and merge any needed settings into `[plugins.<module>]` inside `etc/bindings/stations/<NET>_<STA>.toml`, or discard if obsolete. |
| **Skipped symlinks or non-inventory files** | Symlinks in `etc/`, `etc/key/`, `etc/inventory/`, or non-inventory files like `.txt` | Copy real files manually if they are actually required, keeping non-inventory files out of `etc/inventory/`. |
| **Empty value or `_value` conflicts** | Empty assignment (`key =`) or explicit `_value` collision during prefix promotion | Verify whether an intentional empty string (`""`) was meant and fix in the generated TOML. |

---

## 6. Step 4: Clean Up `etc/global.toml` and Compile Inventory

1. **Inspect `etc/global.toml`:** Ensure `[node].id` is set to a meaningful host/node identifier and `[inventory]` matches your deployment:

   ```toml
   [node]
   id = "prod-acq-01"

   [inventory]
   source = "files"
   read_mode = "rkyv"

   [logging]
   level = "info"
   ```

   If your SeisComP inventory previously lived only inside a SQL database rather than XML files in `etc/inventory/`, export it from SeisComP using `scxmldump` (FDSN StationXML or SC3ML) and drop the exported `.xml` / `.sc3ml` file into `$CRUSTCOMP_ROOT/etc/inventory/` before running `sync`.

2. **Compile the shared memory-mapped **Inventory** cache:**

   ```bash
   crustcomp --root /srv/crustcomp inventory sync
   # Or, if running FDSN/response-consuming Plugins such as crust-fdsnws:
   crustcomp --root /srv/crustcomp inventory sync --with-responses
   ```

   `inventory sync` parses every file in `etc/inventory/` and writes `var/cache/inventory.rkyv` atomically. Passing `--with-responses` (or setting `[inventory].sync_responses = true` in `etc/global.toml`) also compiles `var/cache/inventory-responses.rkyv` with full instrument-response cascades and `restrictedStatus`. If any XML or SEED file has malformed syntax, `inventory sync` reports the exact file and reason and aborts without writing a broken cache.

3. **Verify parsed networks, stations, and channels:**

   ```bash
   crustcomp --root /srv/crustcomp inventory list
   crustcomp --root /srv/crustcomp inventory list --station GE.MORC
   crustcomp --root /srv/crustcomp inventory list --with-responses --station GE.MORC
   ```

   You can also compare `--read-mode rkyv` and `--read-mode direct` or inspect JSON output with `--json`.

---

## 7. Step 5: Verify Effective Configuration per Station

Test how all layers resolve for representative stations across your networks:

```bash
crustcomp --root /srv/crustcomp config show scautopick --station GE.MORC
crustcomp --root /srv/crustcomp config show seedlink --station IA.BBJR --format json
```

Verify:

- Global settings from `etc/global.toml` and `global_*` profiles apply as expected.
- Parameters from `etc/plugins/<name>.toml`, component-scoped **Binding Profiles**, and per-station overrides stay isolated to the target component.
- Quoted leading-zero strings (`"00"`, `"01"`) remained strings.
- Promoted `_value` tables (`sources`, `routes`) look right.
- No unresolved `${VAR}` or `@MACRO@` placeholders remain.

---

## 8. Step 6: Cutover, Service Setup, and Rollback

### Cutover Checklist

1. Install CrustComP as a system service, which creates the user `crustcomp` and the unit, then give your target `$CRUSTCOMP_ROOT` to that user and point the service at it (see [01-installation.md](01-installation.md#install-as-a-system-service)):
   ```bash
   curl -fsSL https://raw.githubusercontent.com/kroniz-utab/crustcomp/stable/install.sh | sudo bash -s -- --system
   sudo chown -R crustcomp:crustcomp /srv/crustcomp
   sudo systemctl edit crustcompd.service   # add: [Service] and Environment="CRUSTCOMP_ROOT=/srv/crustcomp"
   ```
   From here on, run every command for this root as that user: `sudo -u crustcomp /usr/local/bin/crustcomp --root /srv/crustcomp ...`.
2. Verify that `crustcomp inventory sync` (add `--with-responses` if serving response metadata) and `crustcomp config show` succeed cleanly with zero errors.
3. On a staging host or maintenance window, start `crustcompd`, inspect `crustcomp status`, and tail `crustcomp logs <name>`.
4. Stop legacy SeisComP services once the CrustComP node is validated.

### Rollback Procedure

Because `crustcomp import seiscomp` never writes to `$SEISCOMP_ROOT`:

1. Stop `crustcompd`:
   ```bash
   sudo -u crustcomp /usr/local/bin/crustcomp --root /srv/crustcomp stop
   ```
2. Disable `crustcompd.service` if registered in `systemd`.
3. Re-enable and start your original SeisComP installation from `$SEISCOMP_ROOT`.

## Next Steps

- [05-config-recommendations.md](05-config-recommendations.md): Refine the imported directory structure, profile naming, and version-control practices.
