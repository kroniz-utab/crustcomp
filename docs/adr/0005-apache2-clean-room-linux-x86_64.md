---
status: accepted
---

# Apache-2.0 licensing, source provenance and Linux x86_64 target

CrustComP's own code is offered under Apache-2.0 and built natively for Linux `x86_64` (headless server and edge deployments, excluding desktop Qt GUIs). Third-party material keeps its own terms. The file name of this record predates the correction below and is kept so that existing links still work.

## Source inspection and provenance

This project does not claim a clean-room process. AI tools read SeisComP source directly during development. The [architecture notes](../research/seiscomp-architecture.md) record specific references. The review of possible copying or translation is incomplete.

The SDK's `crust-mseed` crate contains a Rust translation of libmseed time-conversion code, including `gmtime64.c`, which carries an MIT notice. That notice and its permission text must travel with the affected source and distributions.

## Rules for new work

- Do not copy or translate SeisComP source. Other third-party material requires prior approval, compatible terms and preservation of applicable notices.
- Disclose the sources consulted, their versions, any adaptation and the origin of test fixtures.

## Consequences

- Choosing Apache-2.0 for this project does not relicense third-party material or settle whether earlier code is derived from it.
- Unresolved derivation and past distributions need a qualified open-source licensing review.
