---
status: accepted
---

# Opt-in Tier 2 instrument-response and `restrictedStatus` Inventory cache

CrustComP keeps its primary `var/cache/inventory.rkyv` cache (`INVENTORY_SCHEMA_VERSION = 1`) compact and unchanged for real-time acquisition, archiving, and monitoring Plugins, while adding an opt-in Tier 2 secondary cache (`var/cache/inventory-responses.rkyv`, `RESPONSE_INVENTORY_SCHEMA_VERSION = 1`) for FDSN and response-aware Plugins such as `crust-fdsnws`.

## Design

- **Tier 1 (`var/cache/inventory.rkyv`):** Compiled by default on `crustcomp inventory sync` and mapped at startup by `PluginContext::load_with_root` into `MmapInventory`. Contains only lightweight `Network`, `Station`, and `Channel` geometry, sample rates, sensor descriptions, and scalar `stage_gain` / `gain_units`.
- **Tier 2 (`var/cache/inventory-responses.rkyv`):** Compiled only when requested via `crustcomp inventory sync --with-responses` or when `[inventory].sync_responses = true` in `etc/global.toml` (default `false`). Captures `RestrictedStatus` (`Open`, `Closed`, `Partial`), `source_id`, `alternate_code`, `historical_code`, `identifiers`, comments, operators, equipment, `sample_rate_num`/`den`, `clock_drift`, `gain_frequency`, `InstrumentSensitivity`, `InstrumentPolynomial`, and multi-stage `ResponseStage` cascades (`ResponseFilter`: `PolesZeros`, `Coefficients`, `Fir`, `ResponseList`, `Polynomial`, plus `DecimationStage`) across StationXML, SC3ML, and Dataless SEED.
- **Deduplicated response pool:** `ResponseInventorySnapshot` interns identical `ChannelResponse` cascades via `ResponsePoolBuilder` into a shared `responses: Vec<ChannelResponse>` vector indexed by `response_id: Option<u32>`.
- **On-demand SDK & CLI access:** Plugins access Tier 2 opt-in via `PluginContext::open_response_inventory()` (`Result<Option<MmapResponseInventory>, PluginSdkError>`), returning `Ok(None)` when `inventory-responses.rkyv` is absent so acquisition Plugins incur zero memory or startup overhead. Operators inspect Tier 2 metadata via `crustcomp inventory list --with-responses` (`--read-mode rkyv` or `--read-mode direct`).

## Considered Options

- **Embedding full response cascades inside `inventory.rkyv`:** Rejected because `inventory.rkyv` schema v1 is shared across all real-time Plugins; bloating it with FIR taps, pole-zero tables, and XML comments increases memory footprint and breaks schema v1 compatibility.
- **Requiring an external SQL database for StationXML responses:** Rejected because single-node deployments should serve full `fdsnws-station` metadata directly from `etc/inventory/` without operating PostgreSQL or SQLite.

## Consequences

- `inventory.rkyv` remains byte-for-byte identical in structure and size regardless of response cascade complexity.
- Plugins requiring full responses (`crust-fdsnws`) map `inventory-responses.rkyv` on demand via `MmapResponseInventory` (`ResponseInventoryReader`) or read directly via `DirectResponseInventory`.
- `crustcomp inventory sync --with-responses` pre-validates Tier 2 before writing `inventory.rkyv` so parse errors in either tier preserve both prior caches atomically.
