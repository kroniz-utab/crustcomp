# Release Versioning

CrustComP release and build display versions follow the format `x.y.za-stage` (with `a` and `-stage` omitted on `stable`):

```text
x.y.z[a-<stage>]
```

## Components

| Field | Meaning | Allowed / Example |
| :--- | :--- | :--- |
| `x` | Major version number | `0`, `1`, ... |
| `y` | Minor version number | `1`, `2`, ... |
| `z` | Patch version number | `0`, `1`, ... |
| `a` | Experiment alphabet suffix (`a`, `b`, `c`, ...) | **Only** on `development` and `nightly`; omitted on `stable` |
| `stage` | Release channel suffix | `dev` on `development`, `nightly` on `nightly`, omitted (`null`) on `stable` |

## Branch Examples

| Branch | Format | Example |
| :--- | :--- | :--- |
| `development` | `x.y.za-dev` | `0.1.0a-dev`, `0.1.0b-dev` |
| `nightly` | `x.y.za-nightly` | `0.1.0a-nightly`, `0.1.0b-nightly` |
| `stable` | `x.y.z` | `0.1.0` |

## Build & Cargo SemVer Notes

- Keep `[workspace.package].version` in `Cargo.toml` as valid SemVer `x.y.z` (and `CRUSTCOMP_API_VERSION` as `x.y.z` so Plugin `crustcomp_api` compatibility checks remain valid).
- For `development` and `nightly` release builds, pass `CRUSTCOMP_BUILD_VERSION=<x.y.za-stage>` at compile time (handled by `DISPLAY_VERSION` in `bins/crustcomp/src/main.rs`) and name release archives `crustcomp-<version>-x86_64-unknown-linux-musl.tar.gz`.
- For `stable` builds, leave `CRUSTCOMP_BUILD_VERSION` unset (or set to `x.y.z`).
