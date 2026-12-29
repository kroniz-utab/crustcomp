---
status: accepted
---

# Dual-plane transport-transparent IPC between Plugins

Plugins declare their provided and consumed capabilities in `plugin.toml` and communicate across two planes: a high-throughput waveform plane and an optional control/event plane (`crust-bus`). Co-located Plugins on the same host automatically use Unix Domain Sockets (`var/run/<plugin>.sock`) and zero-copy `mmap` shared memory (`shm://`), while distributed Plugins across separate hosts transparently switch to TLS network endpoints without changing Plugin business logic. Acquisition-only nodes require neither `crust-bus` nor a SQL database.

## Considered Options

- **Loopback TCP + XML (SeisComP model):** Rejected because repeated kernel copies, socket framing, and XML parsing waste CPU and RAM on co-located Plugins.
- **Mandatory central broker (NATS/Kafka/scmaster) on every node:** Rejected because acquisition-only edge nodes should run with minimal footprint and zero external broker dependencies.

## Consequences

- All waveform consumers share one `RecordStream` abstraction covering local `shm://`/`uds://` and remote `slinks://`/`slink://`.
- IPC handshakes must negotiate explicit `proto_major.proto_minor` versions so independently upgraded Plugins fail fast on incompatible contracts.
