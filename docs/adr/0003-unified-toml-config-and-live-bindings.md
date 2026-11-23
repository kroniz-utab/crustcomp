---
status: accepted
---

# Unified TOML configuration with native SeisComP metadata support

CrustComP stores all runtime configuration and station bindings in TOML under `$CRUSTCOMP_ROOT` (default `~/.crustcomp`) using strict ascending precedence (`plugins/<name>/defaults.toml` -> `etc/global.toml` -> `etc/plugins/<name>.toml` -> `etc/bindings/profiles/<profile>.toml` -> `etc/bindings/stations/<NET>_<STA>.toml` -> CLI flags), eliminating SeisComP's `update-config` translation step. For seamless migration from existing SeisComP deployments, `etc/inventory/` natively reads FDSN StationXML, SeisComP SC3ML, and Dataless SEED directly, while legacy `.cfg` and `etc/key/` files are converted once via `crustcomp import seiscomp`.

## Consequences

- Every Plugin links `crust-config` and parses one uniform TOML schema instead of maintaining per-tool config translators (`seedlink.ini`, `streams.xml`).
- `crustcomp plugin install` enforces a strict pre-install compatibility gate against `plugin.toml` (`crustcomp_api`, `ipc_proto`, OS/arch, dependencies, SHA-256 checksum/signature) before activating any Plugin.
- `crust-plugin-sdk` exposes a standard live `reload` / `assign-stations` control-socket RPC so binding changes apply without restarting running Plugins.
