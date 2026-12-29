# Migrating from SeisComP to CrustComP

CrustComP includes a non-destructive importer (`crustcomp import seiscomp`) that converts legacy SeisComP configuration trees (`etc/*.cfg`, `etc/key/`, and `etc/inventory/`) into CrustComP's unified TOML and native Inventory layout without modifying your existing `$SEISCOMP_ROOT`.

## Conceptual Mapping

| SeisComP | CrustComP | Notes |
| :--- | :--- | :--- |
| `seiscomp` Python CLI + `scmaster` | `crustcomp` CLI + `crustcompd` **Supervisor** | Single static binary (`crustcomp`); acquisition-only nodes need no central broker |
| `etc/global.cfg` + `etc/<module>.cfg` + `seiscomp update-config` | `etc/global.toml` + `etc/plugins/<name>.toml` | Parsed directly at startup and live `reload`; no translation step |
| `etc/key/<module>/profile_<name>` | `etc/bindings/profiles/<module>_<name>.toml` | Reusable **Binding Profiles**; `global` stays top-level, others scope under `[plugins.<module>]` |
| `etc/key/station_<NET>_<STA>` + `etc/key/<module>/station_<NET>_<STA>` | `etc/bindings/stations/<NET>_<STA>.toml` | **Station Bindings** referencing ordered `profiles = [...]` (`global` profiles ordered first) |
| `etc/inventory/` + `scxmldump` / SQL DB | `etc/inventory/` + `var/cache/inventory.rkyv` (+ opt-in `inventory-responses.rkyv`) | Native StationXML, SC3ML, and Dataless SEED compiled into shared zero-copy `mmap` caches (`--with-responses` for full responses) |
| C++ `.so` dynamic plugins (`plugins = ...`) | Out-of-process static Rust **Plugins** (`$CRUSTCOMP_ROOT/plugins/<name>/`) | Installed from **Marketplaces** or `.tar.zst` archives; C++ `.so` libs are not ABI-compatible |
| Loopback TCP / `scmp://` | UDS (`var/run/<plugin>.sock`), `shm://` (`CrustRoot::shm_dir()`), or TLS (`TOPIC_EVENT = 4`, `"event-store"`) | Transport-transparent dual-plane IPC |

## Step-by-Step Migration

### 1. Initialize `$CRUSTCOMP_ROOT` (Optional)

`crustcomp import seiscomp` creates `$CRUSTCOMP_ROOT` if needed. Run `crustcomp init` as well, which registers the official Plugin catalog (`--root` or `CRUSTCOMP_ROOT` chooses it; [lookup order](guides/02-folder-architecture.md#1-resolving-crustcomp_root)):

```bash
crustcomp init
```

### 2. Run the SeisComP Importer

Point `crustcomp import seiscomp` at your existing `$SEISCOMP_ROOT` directory:

```bash
crustcomp import seiscomp /opt/seiscomp
```

What the importer reads and writes (never mutating `/opt/seiscomp`). Re-running it never overwrites existing plugin overrides, binding profiles or station bindings (each is reported as a warning); pass `--force` to overwrite them:

- **Global config:** Parses `etc/global.cfg` and deep-merges it into `$CRUSTCOMP_ROOT/etc/global.toml` (preserving existing keys not overwritten by `global.cfg`).
- **SeisComP module configs:** Parses every non-symlink `etc/<module>.cfg` into `$CRUSTCOMP_ROOT/etc/plugins/<module>.toml`.
  - Handles SeisComP `{ ... }` namespace blocks, `#` comments, `\` line continuations, `include` directives (contained strictly inside `$SEISCOMP_ROOT`), `del <key>` removals, and comma-separated lists.
  - Preserves leading-zero strings such as location codes `"00"` and `"01"` as strings rather than integers.
- **Binding Profiles & Station Bindings (`etc/key/`):**
  - Converts `etc/key/<module>/profile_<name>` into `etc/bindings/profiles/<module>_<name>.toml`.
  - Converts `etc/key/station_<NET>_<STA>` index files and per-module `etc/key/<module>/station_<NET>_<STA>` overrides into `etc/bindings/stations/<NET>_<STA>.toml`.
  - `global` binding entries stay at the top level of the profile/station TOML so all Plugins inherit them; module-specific entries are scoped under `[plugins.<module>]`.
  - When a SeisComP prefix key has both a scalar/list value and nested dotted child keys (for example `sources = RPSR` together with `sources.RPSR.address = ...`, or `routes = ...` with `routes.<name>.*`), it is promoted into a TOML table with the prefix value preserved under `_value` alongside the nested child tables.
  - Skips symlinks in `etc/`, `etc/key/`, and `etc/inventory/`, emitting warnings instead of following external links.
- **Inventory (`etc/inventory/`):**
  - Recursively copies files with extensions `.xml`, `.sc3ml`, `.scml`, `.stationxml`, `.dataless`, `.seed`, and `.dlsv` into `$CRUSTCOMP_ROOT/etc/inventory/` (skipping symlinks and non-inventory files).

### 3. Review Importer Warnings

`crustcomp import seiscomp` prints non-fatal warnings whenever manual follow-up is required instead of silently dropping context:

- **Legacy C++ `.so` `plugins` keys:** Native C++ shared libraries are incompatible with CrustComP; replace them by installing the equivalent Rust Plugins/Drivers from a Marketplace.
- **Database & credential keys/URIs:** Keys under `database.*`, `db.*`, `*.password`, `*.passwd`, `*.secret`, or URIs using `mysql://`, `postgresql://`, `postgres://`, `sqlite3://`, `scmp://`, `scmps://`, or embedded `user:pass@` credentials are flagged for manual review before production use.
- **Unresolved variables/macros:** Values containing `${VAR}` or `@MACRO@` placeholders are preserved verbatim and flagged so you can replace them with concrete TOML values.
- **Orphaned or missing bindings:** References to missing profiles or unreferenced `etc/key/<module>/station_<NET>_<STA>` files are reported with file paths and line numbers.

### 4. Compile Inventory and Verify Configuration Resolution

Rebuild the shared `mmap` Inventory cache (`var/cache/inventory.rkyv`, or both Tier 1 and Tier 2 `var/cache/inventory-responses.rkyv` with `--with-responses`):

```bash
crustcomp inventory sync [--with-responses]
crustcomp inventory list [--with-responses]
```

Inspect the effective 6-layer TOML configuration for any Plugin and station before starting services:

```bash
crustcomp config show <plugin> --station <NET.STA>
```

The resolution order is:

1. `plugins/<plugin>/defaults.toml`
2. `etc/global.toml`
3. `etc/plugins/<plugin>.toml`
4. Referenced Binding Profiles (`etc/bindings/profiles/<profile>.toml`, in listed order)
5. Station Binding (`etc/bindings/stations/<NET>_<STA>.toml`)
6. CLI overrides (`--set key=value`)

### 5. Install Equivalent Plugins, Enable, and Start

Each Plugin must meet the Plugin contract (a valid `plugin.toml`, matching API and IPC versions and an answer to `Health`, through `crustcomp-sdk` or in any language), which covers compatibility, not safety: a wrong manifest or version is refused at install, and a Plugin that never answers `Health` keeps running but is reported by `crustcomp status`.

Install the required Plugins or Bundle from the official catalog (or [your own](guides/01-installation.md#8-installing-plugins)), enable them, and start `crustcompd`:

```bash
crustcomp plugin search
crustcomp plugin install --bundle acquisition
crustcomp enable <plugins...>
crustcomp start
crustcomp status
```

Use an `https://` or `ssh://` Marketplace source; plain `http://` is refused unless it is loopback or a signed Marketplace with `--allow-insecure`.

To run `crustcompd` as a system service, install with `--system`. It creates the user `crustcomp`, `/var/lib/crustcomp` and the `systemd` unit:

```bash
curl -fsSL https://raw.githubusercontent.com/kroniz-utab/crustcomp/stable/install.sh | sudo bash -s -- --system
```

For a root in another directory, see [the installation guide](guides/01-installation.md#install-as-a-system-service).
