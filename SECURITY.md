# Security Policy

## Report a vulnerability

Please do not open a public issue. Use the [private report form](https://github.com/kroniz-utab/crustcomp/security/advisories/new) on GitHub, which only the maintainers can read.

Tell us the version (`crustcomp version`), how it was installed, the steps to reproduce the problem, and what an attacker gains. Leave out real credentials and station data.

This is a small project without a fixed response time. We answer in the report, agree on a date for publishing the details with you, and name you in the advisory if you wish.

## Supported versions

Fixes go into the newest release. Older releases get no separate fixes.

## Scope

In scope: the `crustcomp` CLI, the `crustcompd` Supervisor, `install.sh`, the generated systemd unit, and the release archives. Report problems in the SDK crates or in a Plugin in the same way, in their own repository.

Plugins are programs that run with the rights of the Supervisor's user. The Plugin contract covers compatibility, not safety, so harm done by a Plugin that an operator chose to install is not a vulnerability in CrustComP. Skipping the signature, checksum or version checks of a Marketplace is.
