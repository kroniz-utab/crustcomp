use std::fs::{self, File};
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};

use crust_config::CrustRoot;
use memmap2::{Mmap, MmapOptions};
use rkyv::rancor::Error as RkyvError;
use serde::Serialize;

use crate::config::{InventoryConfig, InventorySourceConfig};
use crate::error::InventoryError;
use crate::model::{
    ArchivedChannel, ArchivedInventorySnapshot, ArchivedNetwork, ArchivedStation, Channel,
    ChannelView, INVENTORY_SCHEMA_VERSION, InventorySnapshot, Network, NetworkView, Station,
    StationView,
};
use crate::parsers::parse_inventory_file;

const CACHE_FILE_NAME: &str = "inventory.rkyv";
const CACHE_TMP_NAME: &str = "inventory.rkyv.tmp";

/// Read interface shared across zero-copy `rkyv` mmap caches (`MmapInventory`) and direct parsers (`DirectInventory`).
pub trait InventoryReader {
    /// Binary schema version of the loaded Inventory snapshot.
    fn schema_version(&self) -> u32;

    /// Source label of the loaded Inventory snapshot.
    fn source(&self) -> &str;

    /// Total number of networks.
    fn network_count(&self) -> usize;

    /// Total number of stations across all networks.
    fn station_count(&self) -> usize;

    /// Total number of channels across all stations.
    fn channel_count(&self) -> usize;

    /// Return zero-copy borrowed views of all networks.
    fn networks(&self) -> Vec<NetworkView<'_>>;

    /// Return zero-copy borrowed views of all stations.
    fn stations(&self) -> Vec<StationView<'_>>;

    /// Find a station by `NET` and `STA` codes without deserializing unrelated entries.
    fn find_station(&self, network: &str, station: &str) -> Option<StationView<'_>>;

    /// Return zero-copy borrowed channel views for `NET.STA`.
    fn channels_for_station(&self, network: &str, station: &str) -> Vec<ChannelView<'_>>;
}

/// Zero-copy memory-mapped `rkyv` Inventory reader (`var/cache/inventory.rkyv`).
///
/// Validates the archive via `rkyv::access` (`bytecheck`) on open and serves all queries
/// directly out of the mapped page cache with zero XML parsing or full-graph deserialization.
pub struct MmapInventory {
    path: PathBuf,
    mmap: Mmap,
}

impl MmapInventory {
    /// Open and bytecheck-validate a compiled `inventory.rkyv` cache file.
    pub fn open(path: impl AsRef<Path>) -> Result<Self, InventoryError> {
        let path = path.as_ref().to_path_buf();
        let file = File::open(&path).map_err(|source| InventoryError::Io {
            path: path.clone(),
            source,
        })?;
        // SAFETY: `sync_inventory` writes to `inventory.rkyv.tmp`, syncs, and atomically
        // replaces `inventory.rkyv` via `rename()`, never mutating an active cache file in place.
        let mmap =
            unsafe { MmapOptions::new().map(&file) }.map_err(|source| InventoryError::Io {
                path: path.clone(),
                source,
            })?;

        let archived =
            rkyv::access::<ArchivedInventorySnapshot, RkyvError>(&mmap).map_err(|err| {
                InventoryError::CacheValidation {
                    path: path.clone(),
                    reason: err.to_string(),
                }
            })?;

        let version = archived.schema_version.to_native();
        if version != INVENTORY_SCHEMA_VERSION {
            return Err(InventoryError::CacheValidation {
                path,
                reason: format!(
                    "unsupported inventory schema version {version} (expected {INVENTORY_SCHEMA_VERSION})"
                ),
            });
        }

        Ok(Self { path, mmap })
    }

    /// Open the default `$CRUSTCOMP_ROOT/var/cache/inventory.rkyv` cache file.
    pub fn open_root(root: &CrustRoot) -> Result<Self, InventoryError> {
        Self::open(root.var_cache_dir().join(CACHE_FILE_NAME))
    }

    /// Path to the mapped cache file.
    pub fn path(&self) -> &Path {
        &self.path
    }

    fn archived(&self) -> &ArchivedInventorySnapshot {
        // SAFETY: `MmapInventory::open` validated `self.mmap` with `rkyv::access` (bytecheck),
        // and `self.mmap` is immutable for the lifetime of `self`.
        unsafe { rkyv::access_unchecked::<ArchivedInventorySnapshot>(&self.mmap) }
    }
}

impl InventoryReader for MmapInventory {
    fn schema_version(&self) -> u32 {
        self.archived().schema_version.to_native()
    }

    fn source(&self) -> &str {
        self.archived().source.as_str()
    }

    fn network_count(&self) -> usize {
        self.archived().networks.len()
    }

    fn station_count(&self) -> usize {
        self.archived()
            .networks
            .iter()
            .map(|net| net.stations.len())
            .sum()
    }

    fn channel_count(&self) -> usize {
        self.archived()
            .networks
            .iter()
            .flat_map(|net| net.stations.iter())
            .map(|sta| sta.channels.len())
            .sum()
    }

    fn networks(&self) -> Vec<NetworkView<'_>> {
        self.archived()
            .networks
            .iter()
            .map(archived_network_view)
            .collect()
    }

    fn stations(&self) -> Vec<StationView<'_>> {
        self.archived()
            .networks
            .iter()
            .flat_map(|net| net.stations.iter().map(archived_station_view))
            .collect()
    }

    fn find_station(&self, network: &str, station: &str) -> Option<StationView<'_>> {
        self.archived()
            .networks
            .iter()
            .find(|net| net.code.as_str() == network)
            .and_then(|net| {
                net.stations
                    .iter()
                    .find(|sta| sta.code.as_str() == station)
                    .map(archived_station_view)
            })
    }

    fn channels_for_station(&self, network: &str, station: &str) -> Vec<ChannelView<'_>> {
        self.find_station(network, station)
            .map(|sta| sta.channels)
            .unwrap_or_default()
    }
}

fn archived_network_view(net: &ArchivedNetwork) -> NetworkView<'_> {
    NetworkView {
        code: net.code.as_str(),
        description: net.description.as_deref(),
        start: net.start.as_deref(),
        end: net.end.as_deref(),
        stations: net.stations.iter().map(archived_station_view).collect(),
    }
}

fn archived_station_view(sta: &ArchivedStation) -> StationView<'_> {
    StationView {
        network: sta.network.as_str(),
        code: sta.code.as_str(),
        latitude: sta.latitude.to_native(),
        longitude: sta.longitude.to_native(),
        elevation: sta.elevation.to_native(),
        site_name: sta.site_name.as_str(),
        start: sta.start.as_deref(),
        end: sta.end.as_deref(),
        channels: sta.channels.iter().map(archived_channel_view).collect(),
    }
}

fn archived_channel_view(ch: &ArchivedChannel) -> ChannelView<'_> {
    ChannelView {
        location: ch.location.as_str(),
        code: ch.code.as_str(),
        latitude: ch.latitude.to_native(),
        longitude: ch.longitude.to_native(),
        elevation: ch.elevation.to_native(),
        depth: ch.depth.to_native(),
        azimuth: ch.azimuth.to_native(),
        dip: ch.dip.to_native(),
        sample_rate: ch.sample_rate.to_native(),
        sensor_description: ch.sensor_description.as_str(),
        stage_gain: ch.stage_gain.to_native(),
        gain_units: ch.gain_units.as_str(),
        start: ch.start.as_deref(),
        end: ch.end.as_deref(),
    }
}

/// Direct in-memory Inventory reader parsed from `etc/inventory/` files (parity reference for `MmapInventory`).
#[derive(Debug, Clone)]
pub struct DirectInventory {
    snapshot: InventorySnapshot,
}

impl DirectInventory {
    /// Parse all Inventory files in `dir` directly without touching the `rkyv` cache.
    pub fn load_dir(dir: impl AsRef<Path>) -> Result<Self, InventoryError> {
        let (snapshot, _) = compile_snapshot_from_dir(dir.as_ref(), "files")?;
        Ok(Self { snapshot })
    }

    /// Parse all Inventory files in `$CRUSTCOMP_ROOT/etc/inventory/`.
    pub fn load_root(root: &CrustRoot) -> Result<Self, InventoryError> {
        Self::load_dir(root.inventory_dir())
    }

    /// Wrap an already-constructed [`InventorySnapshot`].
    pub fn from_snapshot(mut snapshot: InventorySnapshot) -> Self {
        snapshot.normalize();
        Self { snapshot }
    }

    /// Borrow the underlying owned snapshot.
    pub fn snapshot(&self) -> &InventorySnapshot {
        &self.snapshot
    }
}

impl InventoryReader for DirectInventory {
    fn schema_version(&self) -> u32 {
        self.snapshot.schema_version
    }

    fn source(&self) -> &str {
        &self.snapshot.source
    }

    fn network_count(&self) -> usize {
        self.snapshot.networks.len()
    }

    fn station_count(&self) -> usize {
        self.snapshot
            .networks
            .iter()
            .map(|net| net.stations.len())
            .sum()
    }

    fn channel_count(&self) -> usize {
        self.snapshot
            .networks
            .iter()
            .flat_map(|net| net.stations.iter())
            .map(|sta| sta.channels.len())
            .sum()
    }

    fn networks(&self) -> Vec<NetworkView<'_>> {
        self.snapshot
            .networks
            .iter()
            .map(owned_network_view)
            .collect()
    }

    fn stations(&self) -> Vec<StationView<'_>> {
        self.snapshot
            .networks
            .iter()
            .flat_map(|net| net.stations.iter().map(owned_station_view))
            .collect()
    }

    fn find_station(&self, network: &str, station: &str) -> Option<StationView<'_>> {
        self.snapshot
            .networks
            .iter()
            .find(|net| net.code == network)
            .and_then(|net| {
                net.stations
                    .iter()
                    .find(|sta| sta.code == station)
                    .map(owned_station_view)
            })
    }

    fn channels_for_station(&self, network: &str, station: &str) -> Vec<ChannelView<'_>> {
        self.find_station(network, station)
            .map(|sta| sta.channels)
            .unwrap_or_default()
    }
}

fn owned_network_view(net: &Network) -> NetworkView<'_> {
    NetworkView {
        code: &net.code,
        description: net.description.as_deref(),
        start: net.start.as_deref(),
        end: net.end.as_deref(),
        stations: net.stations.iter().map(owned_station_view).collect(),
    }
}

fn owned_station_view(sta: &Station) -> StationView<'_> {
    StationView {
        network: &sta.network,
        code: &sta.code,
        latitude: sta.latitude,
        longitude: sta.longitude,
        elevation: sta.elevation,
        site_name: &sta.site_name,
        start: sta.start.as_deref(),
        end: sta.end.as_deref(),
        channels: sta.channels.iter().map(owned_channel_view).collect(),
    }
}

fn owned_channel_view(ch: &Channel) -> ChannelView<'_> {
    ChannelView {
        location: &ch.location,
        code: &ch.code,
        latitude: ch.latitude,
        longitude: ch.longitude,
        elevation: ch.elevation,
        depth: ch.depth,
        azimuth: ch.azimuth,
        dip: ch.dip,
        sample_rate: ch.sample_rate,
        sensor_description: &ch.sensor_description,
        stage_gain: ch.stage_gain,
        gain_units: &ch.gain_units,
        start: ch.start.as_deref(),
        end: ch.end.as_deref(),
    }
}

/// Summary returned by [`sync_inventory`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncReport {
    /// Number of inventory files parsed from `etc/inventory/`.
    pub files_parsed: usize,
    /// Number of networks in the compiled snapshot.
    pub networks: usize,
    /// Number of stations in the compiled snapshot.
    pub stations: usize,
    /// Number of channels in the compiled snapshot.
    pub channels: usize,
    /// Path to the compiled `var/cache/inventory.rkyv` file.
    pub cache_path: PathBuf,
    /// Size in bytes of the compiled `rkyv` image.
    pub bytes_written: usize,
}

/// Validate all files in `$CRUSTCOMP_ROOT/etc/inventory/` and atomically compile `var/cache/inventory.rkyv`.
///
/// Writes to `var/cache/inventory.rkyv.tmp`, syncs to disk, and atomically renames over
/// `var/cache/inventory.rkyv` so any validation failure preserves the previous valid cache.
pub fn sync_inventory(root: &CrustRoot) -> Result<SyncReport, InventoryError> {
    let config = InventoryConfig::load_from_root(root)?;
    if config.source != InventorySourceConfig::Files {
        return Err(InventoryError::UnsupportedSource {
            source_kind: config.source.as_str(),
            reason:
                "local sync compiles from etc/inventory/ only when inventory.source = \"files\""
                    .to_string(),
        });
    }

    let (snapshot, files_parsed) =
        compile_snapshot_from_dir(&root.inventory_dir(), config.source.as_str())?;

    let networks = snapshot.networks.len();
    let stations: usize = snapshot.networks.iter().map(|n| n.stations.len()).sum();
    let channels: usize = snapshot
        .networks
        .iter()
        .flat_map(|n| n.stations.iter())
        .map(|s| s.channels.len())
        .sum();

    let encoded = rkyv::to_bytes::<RkyvError>(&snapshot)
        .map_err(|err| InventoryError::Serialize(err.to_string()))?;

    let cache_dir = root.var_cache_dir();
    fs::create_dir_all(&cache_dir).map_err(|source| InventoryError::Io {
        path: cache_dir.clone(),
        source,
    })?;

    let tmp_path = cache_dir.join(CACHE_TMP_NAME);
    let final_path = cache_dir.join(CACHE_FILE_NAME);

    let write_result = (|| -> Result<(), InventoryError> {
        let mut file = File::create(&tmp_path).map_err(|source| InventoryError::Io {
            path: tmp_path.clone(),
            source,
        })?;
        file.write_all(&encoded)
            .map_err(|source| InventoryError::Io {
                path: tmp_path.clone(),
                source,
            })?;
        file.sync_all().map_err(|source| InventoryError::Io {
            path: tmp_path.clone(),
            source,
        })?;
        fs::rename(&tmp_path, &final_path).map_err(|source| InventoryError::Io {
            path: final_path.clone(),
            source,
        })?;
        Ok(())
    })();

    if let Err(err) = write_result {
        let _ = fs::remove_file(&tmp_path);
        return Err(err);
    }

    Ok(SyncReport {
        files_parsed,
        networks,
        stations,
        channels,
        cache_path: final_path,
        bytes_written: encoded.len(),
    })
}

fn compile_snapshot_from_dir(
    dir: &Path,
    source_label: &str,
) -> Result<(InventorySnapshot, usize), InventoryError> {
    let entries = match fs::read_dir(dir) {
        Ok(rd) => rd,
        Err(err) if err.kind() == ErrorKind::NotFound => {
            return Ok((InventorySnapshot::empty(source_label), 0));
        }
        Err(source) => {
            return Err(InventoryError::Io {
                path: dir.to_path_buf(),
                source,
            });
        }
    };

    let mut files = Vec::new();
    for entry_res in entries {
        let entry = entry_res.map_err(|source| InventoryError::Io {
            path: dir.to_path_buf(),
            source,
        })?;
        let path = entry.path();
        let file_name = entry.file_name();
        if file_name.to_string_lossy().starts_with('.') {
            continue;
        }
        let file_type = entry.file_type().map_err(|source| InventoryError::Io {
            path: path.clone(),
            source,
        })?;
        if file_type.is_file() {
            files.push(path);
        }
    }
    files.sort();

    let mut combined = InventorySnapshot::empty(source_label);
    for path in &files {
        let parsed = parse_inventory_file(path)?;
        combined.merge_from(parsed);
    }
    combined.normalize();

    Ok((combined, files.len()))
}

#[derive(Serialize)]
struct StationListJson<'a> {
    read_mode: &'a str,
    stations: &'a [StationView<'a>],
}

/// Serialize a borrowed slice of [`StationView`]s to pretty JSON with the active read mode label.
pub fn stations_to_json_pretty(
    read_mode: &str,
    stations: &[StationView<'_>],
) -> Result<String, InventoryError> {
    let payload = StationListJson {
        read_mode,
        stations,
    };
    serde_json::to_string_pretty(&payload).map_err(|err| InventoryError::Serialize(err.to_string()))
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;

    use super::*;
    use crate::config::ReadMode;
    use crate::parsers::parse_inventory_bytes;

    fn format_blockette(kind: &str, body: &str) -> String {
        format!("{kind}{:04}{body}", 7 + body.len())
    }

    fn make_seed_volume(rec_len: usize, exp: &str, span_continuation: bool) -> Vec<u8> {
        let mut out = Vec::new();
        let pad = |seq: usize, kind: char, cont: char, payload: &[u8]| -> Vec<u8> {
            let mut rec = format!("{seq:06}{kind}{cont}").into_bytes();
            rec.extend_from_slice(payload);
            rec.resize(rec_len, b' ');
            rec
        };

        let b010 = format_blockette(
            "010",
            &format!("02.4{exp}1995,001,00:00:00~2030,001,00:00:00~2026,001,00:00:00~Org~Lbl~"),
        );
        out.extend_from_slice(&pad(1, 'V', ' ', b010.as_bytes()));

        let b033 = format_blockette("033", "001Guralp CMG-3T~");
        let b034 = format_blockette("034", "001M/S~Meters per Second~");
        let abbr = format!("{b033}{b034}");
        out.extend_from_slice(&pad(2, 'A', ' ', abbr.as_bytes()));

        let b050 = format_blockette(
            "050",
            "TEST  10.000000  20.000000  100.00002000Test Site Name~0003210212020,001,00:00:00~~NXX",
        );
        let b052_1 = format_blockette(
            "052",
            "00HHZ0000001~001000 10.000000  20.000000  100.0  0.0  0.0-90.00001091.0000E+020.0000E+000000CG~2020,001,00:00:00~~N",
        );
        let b058_1 = format_blockette("058", "00 1.50000E+09 1.00000E+0000");
        let b052_2 = format_blockette(
            "052",
            "00HHN0000001~001000 10.000000  20.000000  100.0  0.0  0.0  0.00001091.0000E+020.0000E+000000CG~2020,001,00:00:00~~N",
        );
        let b058_2 = format_blockette("058", "00 1.50000E+09 1.00000E+0000");
        let sta_payload = format!("{b050}{b052_1}{b058_1}{b052_2}{b058_2}");
        let raw = sta_payload.as_bytes();
        let payload_cap = rec_len - 8;
        if span_continuation && raw.len() > payload_cap {
            out.extend_from_slice(&pad(3, 'S', ' ', &raw[..payload_cap]));
            out.extend_from_slice(&pad(4, 'S', '*', &raw[payload_cap..]));
        } else {
            out.extend_from_slice(&pad(3, 'S', ' ', raw));
        }
        out
    }

    #[test]
    fn dataless_seed_supports_256_512_4096_and_continuation_records() {
        for (rec_len, exp, cont) in [
            (256usize, "08", true),
            (512usize, "09", false),
            (4096usize, "12", false),
        ] {
            let bytes = make_seed_volume(rec_len, exp, cont);
            let snap = parse_inventory_bytes(Some(Path::new("test.dataless")), &bytes)
                .expect("parse SEED volume");
            assert_eq!(snap.networks.len(), 1);
            assert_eq!(snap.networks[0].code, "XX");
            let sta = &snap.networks[0].stations[0];
            assert_eq!(sta.code, "TEST");
            assert_eq!(sta.site_name, "Test Site Name");
            assert_eq!(sta.channels.len(), 2);
            let ch = &sta.channels[0];
            assert_eq!(ch.code, "HHZ");
            assert_eq!(ch.sample_rate, 100.0);
            assert_eq!(ch.sensor_description, "Guralp CMG-3T");
            assert_eq!(ch.gain_units, "M/S");
            assert!((ch.stage_gain - 1.5e9).abs() < 1.0);
        }
    }

    #[test]
    fn mmap_and_direct_inventory_have_exact_parity_and_reject_corrupt_cache() {
        let temp = TempDir::new().expect("tempdir");
        let root = CrustRoot::from_path(temp.path()).expect("root");
        crust_config::init_root(&root).expect("init");

        let xml = r#"<?xml version="1.0"?>
<FDSNStationXML xmlns="http://www.fdsn.org/xml/station/1" schemaVersion="1.1">
  <Network code="IU"><Station code="COLA">
    <Latitude>64.8736</Latitude><Longitude>-147.8616</Longitude><Elevation>84.0</Elevation>
    <Site><Name>College Outpost, Alaska</Name></Site>
    <Channel code="BHZ" locationCode="10">
      <Depth>0.0</Depth><Azimuth>0.0</Azimuth><Dip>-90.0</Dip>
      <SampleRateRatio><NumberSamples>40</NumberSamples><NumberSeconds>1</NumberSeconds></SampleRateRatio>
      <Sensor><Model>STS-2</Model></Sensor>
      <Response><Stage number="1"><StageGain><Value>2.5e9</Value></StageGain></Stage></Response>
    </Channel>
  </Station></Network>
</FDSNStationXML>"#;
        fs::write(root.inventory_dir().join("iu_cola.xml"), xml).expect("write xml");

        let report = sync_inventory(&root).expect("sync");
        assert_eq!(report.files_parsed, 1);
        assert_eq!(report.stations, 1);
        assert_eq!(report.channels, 1);

        let mmap_reader = MmapInventory::open_root(&root).expect("open mmap");
        let direct_reader = DirectInventory::load_root(&root).expect("load direct");

        assert_eq!(mmap_reader.schema_version(), direct_reader.schema_version());
        assert_eq!(mmap_reader.network_count(), direct_reader.network_count());
        assert_eq!(mmap_reader.station_count(), direct_reader.station_count());
        assert_eq!(mmap_reader.channel_count(), direct_reader.channel_count());
        assert_eq!(mmap_reader.networks(), direct_reader.networks());
        assert_eq!(mmap_reader.stations(), direct_reader.stations());
        assert_eq!(
            mmap_reader.find_station("IU", "COLA"),
            direct_reader.find_station("IU", "COLA")
        );
        assert_eq!(
            mmap_reader.channels_for_station("IU", "COLA"),
            direct_reader.channels_for_station("IU", "COLA")
        );

        let ch = &mmap_reader.channels_for_station("IU", "COLA")[0];
        assert_eq!(ch.sample_rate, 40.0);
        assert_eq!(ch.sensor_description, "STS-2");
        assert_eq!(ch.stage_gain, 2.5e9);

        // Corrupt cache bytes must fail bytecheck validation cleanly
        let corrupt_path = root.var_cache_dir().join("corrupt.rkyv");
        fs::write(&corrupt_path, b"not a valid rkyv archive").expect("write corrupt");
        assert!(matches!(
            MmapInventory::open(&corrupt_path),
            Err(InventoryError::CacheValidation { .. })
        ));
    }

    #[test]
    fn inventory_config_parses_all_source_and_read_mode_variants() {
        let temp = TempDir::new().expect("tempdir");
        let root = CrustRoot::from_path(temp.path()).expect("root");
        crust_config::init_root(&root).expect("init");

        let default_cfg = InventoryConfig::load_from_root(&root).expect("default cfg");
        assert_eq!(default_cfg.source, InventorySourceConfig::Files);
        assert_eq!(default_cfg.read_mode, ReadMode::Rkyv);

        for (src_str, expected) in [
            ("files", InventorySourceConfig::Files),
            ("orchestrator", InventorySourceConfig::Orchestrator),
            ("sqlite", InventorySourceConfig::Sqlite),
            ("postgres", InventorySourceConfig::Postgres),
        ] {
            fs::write(
                root.global_config_path(),
                format!("[inventory]\nsource = \"{src_str}\"\nread_mode = \"sql\"\n"),
            )
            .expect("write global.toml");
            let cfg = InventoryConfig::load_from_root(&root).expect("parse cfg");
            assert_eq!(cfg.source, expected);
            assert_eq!(cfg.read_mode, ReadMode::Sql);
        }
    }
}
