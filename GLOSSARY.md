# CrustComP

CrustComP is a modular, low-footprint seismological data acquisition, archiving, monitoring, and real-time processing platform written in Rust.

## Language

### Core & Packaging

**Plugin**:
An independently installable, out-of-process service or CLI binary managed under `$CRUSTCOMP_ROOT/plugins/<name>/` with a declarative `plugin.toml` manifest.
_Avoid_: Module, addon, extension

**Marketplace**:
A registered catalog source (Git repository, HTTP index, or local directory with `marketplace.toml`) that publishes one or more Plugins and optional Bundles for selective installation.
_Avoid_: Store, repo, feed

**Bundle**:
A curated group of Plugins installed together for a specific server role, such as `acquisition` or `processing`.
_Avoid_: Profile (reserved for Binding Profile), package group, suite

**Driver**:
An internal protocol, database, or hardware-digitizer backend implementation compiled inside a Plugin.
_Avoid_: Plugin (reserved for installable units), adapter

**Supervisor**:
The built-in `crustcompd` daemon responsible for starting enabled Plugins in dependency order, monitoring health, and restarting crashed Plugins.
_Avoid_: Init script, kernel, watchdog

### Configuration & Station Metadata

**Inventory**:
Station, channel, epoch, and instrument-response metadata stored in `$CRUSTCOMP_ROOT/etc/inventory/` (StationXML, SC3ML, or Dataless SEED), compiled into the shared lightweight cache `var/cache/inventory.rkyv` and the opt-in Tier 2 full-response and `restrictedStatus` cache `var/cache/inventory-responses.rkyv` (`--with-responses` or `[inventory].sync_responses = true`).
_Avoid_: Metadata DB, station list

**Station Binding**:
Per-station configuration overrides linking a specific seismic station (`NET.STA`) to one or more Plugins.
_Avoid_: Key file, station config

**Binding Profile**:
A reusable named set of Plugin parameters shared across multiple stations so common settings are defined once.
_Avoid_: Bundle (reserved for Plugin install groups), template

### Clustering (Optional)

**Orchestrator**:
An optional installable Plugin (`crust-coord`) that coordinates multiple CrustComP nodes in a cluster, distributing Inventory and station Assignments across workers with automatic failover.
_Avoid_: Master, controller

**Assignment**:
The subset of seismic stations dynamically allocated by an Orchestrator to a specific worker node at a given fencing generation.
_Avoid_: Partition, shard

**Scope**:
A station-visibility filter rule (such as geographic region, tag match, or network allowlist) enforced by serving Plugins to restrict which stations a client or regional office can see.
_Avoid_: Tenant, view, ACL

### Cross-Plugin Event & Catalog IPC

**Event Store (`"event-store"` capability)**:
The canonical `CAPABILITY_EVENT_STORE` (`"event-store"`) service role declared in `plugin.toml` (`provides`/`consumes`) for Plugins exchanging `EventRecord`, `OriginRecord`, `MagnitudeRecord`, and `ArrivalRecord` queries and `EventBusNotification` updates over `TOPIC_EVENT` (`4`).
_Avoid_: Central broker coupling, database driver leakage


