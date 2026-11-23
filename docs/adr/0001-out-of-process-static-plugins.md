---
status: accepted
---

# Out-of-process static Rust binaries for Plugins

CrustComP distributes every Plugin (`seedcrust`, `crustarc`, `crust-watcher`, `crust-bus`, processing Plugins) as an independently compiled static Rust binary paired with a `plugin.toml` manifest under `$CRUSTCOMP_ROOT/plugins/<name>/`, supervised by `crustcompd`. We rejected dynamic `.so` (`cdylib`) plugins because Rust has no stable ABI across compiler versions and an in-process panic or memory leak in one plugin would crash the entire node; we also rejected a single monolithic feature-flagged binary because operators must be able to install only the Plugins needed for a node's role (e.g., acquisition-only vs. processing-only) and upgrade them independently.

## Consequences

- `crustcomp plugin install` must validate compatibility (target OS/arch, manifest schema, IPC `proto_major.proto_minor`, and SHA-256 signature) before activating a Plugin.
- Cross-plugin communication happens over explicit versioned IPC rather than in-process function calls (see ADR-0002).
- Each Plugin runs in its own isolated OS process, making containerization (including `k3s` worker pods) and per-plugin memory limits straightforward.
