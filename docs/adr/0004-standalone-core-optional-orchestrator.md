---
status: accepted
---

# Standalone single-node core with optional Orchestrator Plugin for clustering

By default, CrustComP operates as a completely standalone single-server or workstation system (like SeisComP) with zero Kubernetes or external cluster dependencies in core `crustcomp`. Multi-node clustered acquisition (e.g., 2,000+ stations on `k3s` with weighted load balancing and automatic worker failover) is enabled strictly by installing an optional Orchestrator Plugin (`crust-coord`).

## Consequences

- Core `crustcomp` and single-node Plugins stay minimal and free of Kubernetes/Raft client overhead.
- `crust-plugin-sdk` defines the live station Assignment RPC (`assign-stations` / `unassign-stations` with fencing generations) from day one so `seedcrust` and other Plugins work identically on a standalone server or inside a `crust-coord`-managed cluster without rewrites.
