# Architectural Decision Records Index

All accepted Architectural Decision Records for CrustComP live in `docs/adr/` (per `docs/agents/domain.md`):

- [ADR-0001](../docs/adr/0001-out-of-process-static-plugins.md) — Out-of-process static Rust binaries for Plugins (`accepted`)
- [ADR-0002](../docs/adr/0002-dual-plane-transport-transparent-ipc.md) — Dual-plane transport-transparent IPC between Plugins (`accepted`)
- [ADR-0003](../docs/adr/0003-unified-toml-config-and-live-bindings.md) — Unified TOML configuration with native SeisComP metadata support (`accepted`)
- [ADR-0004](../docs/adr/0004-standalone-core-optional-orchestrator.md) — Standalone single-node core with optional Orchestrator Plugin for clustering (`accepted`)
- [ADR-0005](../docs/adr/0005-apache2-clean-room-linux-x86_64.md) — Apache-2.0 licensing, source provenance and Linux `x86_64` target (`accepted`)
- [ADR-0006](../docs/adr/0006-pluggable-inventory-source-and-rkyv-cache.md) — Pluggable Inventory source of truth with compiled `rkyv` read cache (`accepted`)
- [ADR-0007](../docs/adr/0007-agnostic-core-and-optional-scope-plugin.md) — Agnostic minimal core with optional Scope and Orchestrator Plugins (`accepted`)
- [ADR-0008](../docs/adr/0008-separate-repositories-for-plugins.md) — Separate repositories for Plugins outside CrustComP core (`superseded by ADR-0009`)
- [ADR-0009](../docs/adr/0009-marketplace-plugin-distribution.md) — Marketplace-based multi-plugin distribution (`accepted`)
- [ADR-0010](../docs/adr/0010-opt-in-tier2-response-inventory-cache.md) — Opt-in Tier 2 instrument-response and `restrictedStatus` Inventory cache (`accepted`)
- [ADR-0011](../docs/adr/0011-canonical-event-store-ipc-contract.md) — Canonical `"event-store"` capability and `TOPIC_EVENT` IPC contract (`accepted`)
