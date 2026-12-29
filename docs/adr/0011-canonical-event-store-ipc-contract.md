---
status: accepted
---

# Canonical `"event-store"` capability and `TOPIC_EVENT` IPC contract

To allow out-of-tree Marketplace Plugins such as `crust-fdsnws`, `crust-bus`, and processing services to interoperate without coupling CrustComP core (`crates/crust-plugin-sdk`) to SQLite, PostgreSQL, or HTTP frameworks, CrustComP defines a transport-agnostic event and catalog IPC contract over `TOPIC_EVENT` (`4`).

## Design

- **Canonical capability token:** `CAPABILITY_EVENT_STORE = "event-store"` (`crates/crust-plugin-sdk/src/event.rs`), declared in `plugin.toml` (`provides = ["event-store"]` / `consumes = ["event-store"]`) and discovered at runtime via `discover_event_store_providers(&root)` scanning `plugins/installed.toml` and `etc/enabled.toml`.
- **Wire framing:** Uses existing `crust-ipc` `FrameConn` (`IPC_MAGIC = b"CRST"`, `IPC_PROTO_MAJOR = 1`, `IPC_PROTO_MINOR = 0`) over Unix Domain Sockets (`var/run/<plugin>.sock`) or mutual-TLS TCP (`connect_tls` / `accept_tls`) on `TOPIC_EVENT = 4` with `FLAG_JSON` and `FLAG_ERROR`.
- **Canonical data model:** `EventRecord`, `OriginRecord`, `MagnitudeRecord`, and `ArrivalRecord` (with optional `quakeml_event_xml`), preserving signed nanosecond timestamps, secondary magnitudes/origins, and evaluation metadata.
- **Query & pub/sub envelopes:**
  - `EventStoreRequest`: `Query(EventQuery)`, `ListCatalogs`, `ListContributors`, `UpsertEvents`, `Subscribe { filter: EventSubscriptionFilter }`, `Unsubscribe { subscription_id }`. `EventQuery` uses 0-based `offset`, `EventGeoFilter` (`BBox` with antimeridian wrap and Haversine `Radial`), `EventOrderBy` (null magnitudes sorted last), mutual exclusion for `event_ids`, and `EventQuery::validate()`.
  - `EventStoreResponse`: `Events`, `Catalogs`, `Contributors`, `Upserted`, `Subscribed`, `Unsubscribed`, `Error(EventIpcError)` (`BadRequest`, `LimitExceeded`, `Unavailable`, `Internal`).
  - `EventBusNotification`: `EventUpserted`, `EventDeleted`, `Heartbeat` streamed on `TOPIC_EVENT`.
- **SDK helpers:** `EventStoreHandler` trait, `PluginRuntime::with_event_handler` (handling single-frame `TOPIC_EVENT` RPCs on `var/run/<plugin>.sock` alongside `TOPIC_CONTROL_REQ`), `dispatch_event_request`, `handle_event_connection`, `serve_event_connection` (for long-lived `Subscribe` streams), `send_event_request`, `send_event_request_uds`, `send_event_response`, `send_event_error`, `send_event_notification`, and `recv_event_notification`.

## Considered Options

- **Embedding SQLite/QuakeML storage or HTTP routing inside `crustcomp` core:** Rejected because ADR-0007 and ADR-0009 keep core strictly agnostic of storage engines and protocol-specific servers.
- **Ad-hoc per-Marketplace JSON payloads without core types:** Rejected because independent Plugins (`crust-bus`, `crust-fdsnws`, `crust-event`) cannot interoperate without a shared versioned contract.

## Consequences

- `crustcomp_api` (`"0.1.0"`) and `IPC_PROTO_MAJOR` (`1`) remain backward-compatible for existing Plugins.
- Providers and consumers declare `"event-store"` in `plugin.toml` and share one typed serde schema without adding database or async runtime dependencies to `crust-plugin-sdk`.
