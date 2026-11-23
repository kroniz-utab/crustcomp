---
status: superseded by ADR-0009
---

# Separate repositories for Plugins outside CrustComP core

The `crustcomp` repository contains strictly the agnostic core platform: the `crustcomp` CLI and `crustcompd` Supervisor, plus the shared core and SDK crates (`crust-config`, `crust-inventory`, `crust-ipc`, `crust-plugin-sdk`). Every installable Plugin (`seedcrust`, `crustarc`, `crust-watcher`, `crust-bus`, `crust-coord`, `crust-scope`, processing Plugins) lives in its own independent repository and builds against `crust-plugin-sdk`.

## Consequences

- Proves true third-party plugin decoupling from day one: first-party and community Plugins use the exact same `plugin.toml` manifest, `crust-plugin-sdk`, and `crustcomp plugin install` workflow.
- Keeps `crustcomp` core small, fast to compile, and free of protocol-specific dependencies (SeedLink, miniSEED, digitizer drivers, Kubernetes).
- `crustcomp` core (CLI, Supervisor, config/inventory, IPC primitives, plugin manager, and template scaffolding) is built and stabilized first before starting the separate `seedcrust` repository.
