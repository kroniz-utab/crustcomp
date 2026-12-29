---
status: accepted
---

# Marketplace-based multi-plugin distribution (supersedes ADR-0008)

`crustcomp` remains strictly the agnostic core platform (CLI, `crustcompd` Supervisor, and shared SDK crates), while Plugins are distributed through **Marketplaces** modeled after Claude Code's plugin marketplace system. A Marketplace is a repository, HTTP index, or local directory containing a `marketplace.toml` catalog that can publish **one or many Plugins** (and curated **Bundles**) from a single repository, while users register Marketplaces (`crustcomp marketplace add <source>`) and selectively install only the specific Plugins they choose (`crustcomp plugin install <plugin>@<marketplace>` or `--bundle <bundle>@<marketplace>`).

## Consequences

- Developers can build and version related Plugins together in one repository (e.g., an official acquisition/processing marketplace repo) OR publish a standalone single-plugin repository — both work seamlessly under the same catalog contract.
- Installing a single Plugin downloads and activates **only that Plugin's binary and manifest** (after passing the pre-install compatibility and SHA-256/signature gate), never pulling unused Plugins from the same Marketplace.
- `crustcomp plugin new` can scaffold either a single Plugin or a multi-plugin Marketplace repository.

2026-12-29: there is now one official catalog; see [ADR-0012](0012-official-plugin-catalog.md).
