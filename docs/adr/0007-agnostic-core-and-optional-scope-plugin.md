---
status: accepted
---

# Agnostic minimal core with optional Scope and Orchestrator Plugins

Fundamental CrustComP stays minimal, infrastructure-agnostic, and focused on replacing SeisComP's core acquisition and processing architecture. Core crates (`crust-config`, `crust-plugin-sdk`) expose only generic station `tags` and an optional `Scope` filter hook, without embedding regionalization policies, GeoJSON logic, or Kubernetes dependencies. Features such as regional office visibility filtering (`crust-scope`) and multi-node clustering (`crust-coord` with pluggable cluster Drivers) are strictly optional Plugins installed only where needed.

## Consequences

- Single-node and edge servers carry zero overhead from clustering or regional access-control features.
- Plugins may declare dependencies on other Plugins in `plugin.toml` (e.g., serving Plugins optionally integrating with `crust-scope` when installed), while core `crustcomp` depends on none of them.
