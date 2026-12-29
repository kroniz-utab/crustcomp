# Contributing to CrustComP

Thank you for helping. Bug reports, questions, documentation and code are all welcome, and so are first contributions.

By taking part you agree to the [Code of Conduct](CODE_OF_CONDUCT.md). Report security problems privately: see [SECURITY.md](SECURITY.md).

## Where a change belongs

| You want to change | Repository |
| :--- | :--- |
| The `crustcomp` CLI, the Supervisor, `install.sh`, these guides | this one |
| Configuration, Inventory, IPC, Marketplace or Plugin SDK crates | [`crustcomp-sdk`](https://github.com/kroniz-utab/crustcomp-sdk) |
| A Plugin | the repository of that Plugin |
| Its entry in the official catalog | [`crustcomp-plugins`](https://github.com/kroniz-utab/crustcomp-plugins) |

[docs/dependency-footprint.md](docs/dependency-footprint.md) lists every SDK crate. To write your own Plugin you do not need to change this repository: run `crustcomp plugin new <name>`.

## Report a bug or suggest a change

Search the [issues](https://github.com/kroniz-utab/crustcomp/issues) first, then open one with the matching form. For anything larger than a small fix, open an issue before you write code, so that we can agree on the approach. To take an issue, say so in a comment.

Remove station credentials, internal host names and addresses from configuration and logs before you post them.

## Provenance rule

CrustComP is Apache-2.0. SeisComP is AGPL-3.0. **Do not copy or translate SeisComP source**, by hand or with an AI tool. Work from public specifications and observed behaviour. For other third-party material, obtain prior approval, check licence compatibility and preserve applicable notices.

In every pull request, list the sources you or your AI tool consulted (including any SeisComP source), their versions, what you adapted and where test fixtures and examples come from. Earlier work on this project read SeisComP source, so it is not a clean-room implementation. See [ADR-0005](docs/adr/0005-apache2-clean-room-linux-x86_64.md).

[PROVENANCE.md](PROVENANCE.md) records where the code comes from; update it when that changes. To replace code whose origin is a problem, follow [independent implementation](docs/licensing/independent-implementation.md). Maintainers tick the [release checklist](docs/licensing/release-checklist.md) before a release.

## Set up

You need Linux `x86_64`, a current stable Rust toolchain, a C compiler and `git`.

```bash
git clone https://github.com/<you>/crustcomp.git
cd crustcomp
git switch -c my-change origin/development
cargo test --workspace --locked
```

Work from `development`, not from `stable`, which GitHub shows first. Tests use temporary directories and never touch your own `~/.crustcomp`.

## Make the change

- Keep it small: one topic per pull request.
- Add a test that fails without your change. Documentation-only changes need none.
- Use the terms in [GLOSSARY.md](GLOSSARY.md), and read the [decision records](docs/adr/) for the part you touch.
- Outside tests, code must not panic: `unwrap` and `expect` are refused by the lint settings.
- Update the guides in the same pull request. If operators notice the change, add a line to the newest entry of [CHANGELOG.md](CHANGELOG.md).

Before you push:

```bash
cargo fmt --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
```

## Open the pull request

Choose **`development`** as the base branch and fill in the template. CI runs the same three commands, builds the static binary, and starts and installs it on several distributions. A maintainer has to approve the CI run of a first-time contributor.

For changes under `bins/` or to `Cargo.toml` and `Cargo.lock`, a maintainer also runs the [compat gate](docs/agents/compat-gate.md), which tests SeedCrust against your change. You do not have to.

AI tools are fine. You are responsible for what you submit: understand it, test it, and keep the provenance rule.

Unless you say otherwise, a contribution you submit is licensed under [Apache-2.0](LICENSE), as section 5 of the licence describes. There is no separate agreement to sign.

## Branches and releases

Changes go to `development`, then `nightly`, then `stable`. A merge to `stable` publishes a release, so only maintainers move those two branches. See [docs/agents/versioning.md](docs/agents/versioning.md).
