# Dependency Footprint

`crustcomp` builds from crates.io only. There are no path or git dependencies on
the Rust crates under `bins/crustcomp` or in `Cargo.lock`; the sole workspace
member is `bins/crustcomp`.

## Runtime / build dependency graph

```text
crustcomp 0.1.0 (this repository)
└── crustcomp-sdk 0.3.0 (crates.io facade)
    ├── crust-auth 0.2.1
    ├── crust-config 0.1.3
    ├── crust-inventory 0.1.2
    ├── crust-ipc 0.1.2
    ├── crust-logging 0.1.2
    ├── crust-marketplace 0.2.1
    ├── crust-plugin-sdk 0.2.0
    │   ├── crust-config 0.1.3
    │   ├── crust-inventory 0.1.2
    │   └── crust-ipc 0.1.2
    └── crust-recordstream 0.1.4
        ├── crust-ipc 0.1.2
        ├── crust-mseed 0.1.4
        └── crust-slink-proto 0.1.5
```

Every `crust-*` entry in `Cargo.lock` resolves from
`registry+https://github.com/rust-lang/crates.io-index`.

## Direct crates

| Crate | Version | Used by `crustcomp` via | Upstream repository |
| :--- | :--- | :--- | :--- |
| `crustcomp-sdk` | `0.3.0` | direct dependency (facade) | `https://github.com/kroniz-utab/crustcomp-sdk` |
| `crust-config` | `0.1.3` | `crustcomp_sdk::config` | `https://github.com/kroniz-utab/crustcomp-sdk` |
| `crust-inventory` | `0.1.2` | `crustcomp_sdk::inventory` | `https://github.com/kroniz-utab/crustcomp-sdk` |
| `crust-ipc` | `0.1.2` | `crustcomp_sdk::ipc` | `https://github.com/kroniz-utab/crustcomp-sdk` |
| `crust-marketplace` | `0.2.1` | `crustcomp_sdk::marketplace` | `https://github.com/kroniz-utab/crustcomp-sdk` |
| `crust-plugin-sdk` | `0.2.0` | `crustcomp_sdk::plugin` | `https://github.com/kroniz-utab/crustcomp-sdk` |
| `crust-logging` | `0.1.2` | `crustcomp_sdk::logging` | `https://github.com/kroniz-utab/crustcomp-sdk` |
| `crust-auth` | `0.2.1` | `crustcomp_sdk::auth` | `https://github.com/kroniz-utab/crustcomp-sdk` |
| `crust-recordstream` | `0.1.4` | `crustcomp_sdk::recordstream` | `https://github.com/kroniz-utab/crustcomp-sdk` |
| `crust-mseed` | `0.1.4` | transitive (`crust-recordstream`) | `https://github.com/kroniz-utab/seedcrust-sdk` |
| `crust-slink-proto` | `0.1.5` | transitive (`crust-recordstream`) | `https://github.com/kroniz-utab/seedcrust-sdk` |

## Plugin scaffolding output

`crustcomp plugin new` (and the generated MCP `scaffold_plugin` tool) writes an Apache-2.0 `LICENSE` and this dependency:

```toml
[dependencies]
crustcomp-sdk = "0.3.0"
```

Pass `--sdk-path <path>` only when testing an unpublished local `crustcomp-sdk`
checkout; it emits `crustcomp-sdk = { path = "..." }`.

## Crate-level bug tickets

If a bug requires a fix inside a crate, open a GitHub issue on that crate's
facade repository **before** patching anything downstream:

| Failing crate | File the issue at |
| :--- | :--- |
| `crustcomp-sdk` | `kroniz-utab/crustcomp-sdk` |
| `crust-config`, `crust-inventory`, `crust-ipc`, `crust-plugin-sdk`, `crust-marketplace`, `crust-logging`, `crust-auth`, `crust-recordstream` | `kroniz-utab/crustcomp-sdk` (the crate's source repo) |
| `crust-mseed`, `crust-slink-proto` | `kroniz-utab/seedcrust-sdk` (the crate's source repo) |

Use `gh issue create --repo <owner/repo> --title "..." --body "..."`. Include
the crate name and version, the `crustcomp` version that exposed it, a minimal
reproduction, and the expected/actual behavior. After the facade repo publishes
a fixed patch version, bump the version here (and run `scripts/compat-gate.sh`).
