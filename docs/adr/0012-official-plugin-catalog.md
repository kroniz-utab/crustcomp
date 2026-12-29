---
status: accepted
---

# Official Plugin catalog (2026-12-29)

Adds to [ADR-0009](0009-marketplace-plugin-distribution.md). There is one official Marketplace, `official`, in the public repository [kroniz-utab/crustcomp-plugins](https://github.com/kroniz-utab/crustcomp-plugins). It holds only `marketplace.toml`; the archives stay in the GitHub releases of each Plugin's repository. The catalog is not signed.

- `crustcomp init` registers it in a root that has no `etc/marketplaces.toml`, without network access. A user who removed it does not get it back.
- `plugin search`, `install` and `upgrade` refresh catalogs first and fall back to the cached copy with a warning.
- A Plugin name without `@<marketplace>` is accepted when exactly one registered Marketplace has it. A Marketplace that was never synced and cannot be reached makes this refuse, because it might have the name too.

Anyone can still publish a catalog, and users add it with `crustcomp marketplace add`.
