---
status: accepted
---

# Pluggable Inventory source of truth with compiled `rkyv` read cache

CrustComP separates the Inventory source of truth (`inventory.source` in `etc/global.toml`) from the local read path (`inventory.read_mode`). Single-node deployments default to `source = "files"` (`etc/inventory/` reading StationXML, SC3ML, and Dataless SEED directly) with `read_mode = "rkyv"` compiling an atomic, read-only memory-mapped cache (`var/cache/inventory.rkyv`) shared across all co-located Plugins in physical RAM. Multi-node and clustered deployments can switch `inventory.source` to `"orchestrator"` (auto-synced versioned `inventory.rkyv` snapshots from `crust-coord`) or `"postgres"` / `"sqlite"`, with an optional `read_mode = "sql"` direct-query fallback.

## Consequences

- Single-node acquisition and edge servers require zero SQL database while achieving sub-millisecond Plugin startup and a single shared physical RAM image for station metadata.
- Clustered worker nodes stay synchronized with one canonical source of truth without hammering a central SQL database on pod restarts, and continue running from their local cached snapshot during brief Orchestrator restarts.
