# CrustComP Domain Glossary

Maps original SeisComP concepts, files, and protocol terms to canonical CrustComP Rust crate, module, and type names so every plugin uses one consistent vocabulary.

| SeisComP Term | Meaning in SeisComP | CrustComP Term / Location | Canonical Rust Name / Representation |
| :--- | :--- | :--- | :--- |
| `seiscomp` (CLI + `kernel.py`) | Python supervisor & CLI managing init scripts, `.auto` files, `.pid` locks | `crustcomp` / `crustcompd` (`bins/crustcomp`) | `Supervisor`, `PluginRegistry`, `PluginManifest` |
| Module (Trunk / Standalone) | Independently running daemon or CLI binary | **Plugin** (`plugins/<name>/`) | `PluginManifest` (`plugin.toml`), out-of-process binary |
| Trunk C++ `.so` Plugin | Dynamically `dlopen`ed factory library (`dbmysql`, `hypo71`) | **Plugin** or compile-time driver crate | Out-of-process binary plugin (or internal driver trait inside a plugin) |
| `seedlink` | Real-time SeedLink v3/v4 waveform acquisition server | **SeedCrust** (`plugins/seedcrust`) | `SeedCrustServer`, `SessionState`, `IngestionManager` |
| `slarchive` | SeedLink client writing daily SDS/BUD miniSEED files | **CrustArc** (`plugins/crustarc`) | `CrustArcService`, `SdsWriter`, `RetentionPolicy` |
| `slmon` | SeedLink latency/gap monitor generating static HTML | **CrustWatcher** (`plugins/crust-watcher`) | `WatcherService`, `LatencySnapshot`, `HtmlRenderer` |
| `scmaster` | Pub-sub parameter broker (`scmp://`) + `dbstore` DB writer | **CrustBus** (`plugins/crust-bus`) | `CrustBusBroker`, `BusTopic`, `BusEnvelope` |
| `BufferStore` | SeedLink RAM + disk segment ringbuffer | **CrustRing** (`crates/crust-ring`) | `RingBuffer`, `RingSegment`, `ShmReaderCursor` |
| `StreamProcessor` | Converts raw integer samples via FIR decimation into miniSEED | `StreamProcessor` (`plugins/seedcrust`) | `StreamProcessor`, `FirPipeline`, `SteimPacker` |
| `plugin.h` (`fd 63`) | Legacy pipe IPC (`send_raw3`, `send_mseed`, `send_log3`) | Legacy Plugin Shim (`plugins/seedcrust`) | `LegacyPipeBridge`, `RawSamplePacket` |
| `RecordStream` | URL-factory waveform reader (`slink://`, `sdsarchive://`, `fdsnws://`) | `RecordStream` (`crates/crust-ipc`) | `trait RecordStream`, `StreamUri` (`shm://`, `uds://`, `slink://`, `slinks://`, `sds://`) |
| `SDS` | SeisComP Data Structure (`YEAR/NET/STA/CHAN.D/...`) | `SDS` (`plugins/crustarc`, `crates/crust-ipc`) | `SdsPath`, `SdsArchive` |
| `SourceID` / NSLC | Stream identifier (`NET.STA.LOC.CHA` or `XFDSN:NET_STA_LOC_B_S_SS`) | `SourceId` (`crates/crust-mseed`) | `struct SourceId` (normalized FDSN Source ID + NSLC adapter) |
| `miniSEED` (v2 / v3) | Standard seismological time-series packet format | `MiniSeedRecord` (`crates/crust-mseed`) | `enum MiniSeedRecord { V2(..), V3(..) }`, `RecordHeader` |
| `SLPROTO` / `SE` / `SL` | SeedLink protocol version and framing headers | `FrameCodec` (`crates/crust-slink-proto`) | `enum ProtocolVersion { V3_1, V4_0 }`, `enum PacketFrame` |
| `INFO` (XML / JSON) | SeedLink server capability/station/stream/gap diagnostic query | `InfoQuery` / `InfoPayload` (`crates/crust-slink-proto`) | `enum InfoLevel`, `InfoResponse` (XML for v3, JSON for v4) |
| `Notifier` (`add`/`update`/`remove`) | Data model mutation event carried over `scmaster` | `BusEvent` (`crates/crust-ipc`) | `struct BusEnvelope { topic, op, seq, payload }` |
| `etc/key` Bindings & Profiles | Station-specific / profile-shared module parameter overrides | **Bindings** (`crates/crust-config`) | `BindingResolver`, `StationBinding`, `ProfileMap` |
| `SCML` / `StationXML` | Station metadata & instrument response XML schemas | `Inventory` (`plugins/crust-inv`) | `InventoryModel`, `MmapInventorySnapshot` (`rkyv`) |
