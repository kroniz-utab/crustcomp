# CrustComP Core Guides

This directory documents how to install, structure, configure, and migrate to the CrustComP core platform (`crustcomp` CLI and `crustcompd` **Supervisor**). These guides focus strictly on the core runtime layout, TOML configuration layers, native **Inventory** compilation, **Binding Profiles**, **Station Bindings**, and SeisComP migration.

## Guides

| Guide | Topic | Summary |
| :--- | :--- | :--- |
| [01-installation.md](01-installation.md) | Installation from zero | System requirements, one-line installer, source builds, `$CRUSTCOMP_ROOT` initialization, `systemd` service setup, upgrades, and removal |
| [02-folder-architecture.md](02-folder-architecture.md) | Folder architecture | `$CRUSTCOMP_ROOT` resolution order, directory tree breakdown, file permissions, `var/` runtime artifacts, and `shm_dir` placement |
| [03-toml-configuration.md](03-toml-configuration.md) | TOML configuration reference | The 6-layer precedence model, deep-merge semantics, `etc/global.toml`, `etc/enabled.toml`, `etc/plugins/<name>.toml`, **Binding Profiles**, **Station Bindings**, and `--set` overrides |
| [04-migrating-from-seiscomp.md](04-migrating-from-seiscomp.md) | Migrating from SeisComP | Non-destructive import with `crustcomp import seiscomp`, `.cfg` and `etc/key/` translation rules, warning resolution, **Inventory** sync, verification, and cutover |
| [05-config-recommendations.md](05-config-recommendations.md) | Configuration recommendations | Naming conventions and operational guidelines for **Inventory** files, **Binding Profiles**, **Station Bindings**, node defaults, Git tracking, and validation workflows |

## Prerequisites and Terminology

- **Target platform:** CrustComP targets Linux `x86_64` (`x86_64-unknown-linux-musl`) for headless server and edge deployments.
- **Canonical vocabulary:** Terms such as **Supervisor**, **Inventory**, **Binding Profile**, **Station Binding**, and **Plugin** carry fixed meanings across CrustComP configuration and documentation. See [GLOSSARY.md](../../GLOSSARY.md) for the complete reference.
