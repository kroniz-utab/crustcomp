---
status: accepted
---

# Apache-2.0 clean-room implementation targeting Linux x86_64

CrustComP is licensed under Apache-2.0 and built natively for Linux `x86_64` (headless server and edge deployments, excluding desktop Qt GUIs). All CrustComP code is written clean-room in Rust from public seismological specifications (FDSN SeedLink v3/v4, miniSEED v2/v3, StationXML) and Apache-2.0 reference libraries (`libmseed` as a test oracle), without copying SeisComP's AGPL-3.0 C++ source code.

## Consequences

- Prevents AGPL-3.0 copyleft contamination while allowing permissive open-source and commercial adoption.
- Keeps reference SeisComP code in `/home/utabdev/seis-project/seiscomp` strictly as a black-box behavioral oracle and protocol reference, never as copied source.
