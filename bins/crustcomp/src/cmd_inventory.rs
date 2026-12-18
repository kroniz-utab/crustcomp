use std::io::ErrorKind;

use clap::{Subcommand, ValueEnum};
use crustcomp_sdk::config::{CrustRoot, StationId};
use crustcomp_sdk::inventory::{
    DirectInventory, DirectResponseInventory, InventoryConfig, InventoryError, InventoryReader,
    MmapInventory, MmapResponseInventory, RESPONSE_CACHE_FILE_NAME, ReadMode,
    ResponseInventoryReader, ResponseStation, RestrictedStatus, StationView,
    stations_to_json_pretty, sync_inventory, sync_inventory_with_responses,
};
use serde::Serialize;

#[derive(Debug, Subcommand)]
pub enum InventoryCommands {
    /// Validate etc/inventory/ files and atomically rebuild var/cache/inventory.rkyv
    Sync {
        /// Also validate and compile the opt-in Tier 2 response cache (var/cache/inventory-responses.rkyv)
        #[arg(long)]
        with_responses: bool,
    },
    /// List stations and channels from the compiled rkyv cache or directly from etc/inventory/
    List {
        /// Filter output to a single seismic station (NET.STA)
        #[arg(long, value_name = "NET.STA")]
        station: Option<String>,
        /// Select read path (`rkyv` zero-copy mmap cache or `direct` file parser)
        #[arg(long, value_enum)]
        read_mode: Option<CliReadMode>,
        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
        /// Inspect full Tier 2 response metadata and restrictedStatus
        #[arg(long)]
        with_responses: bool,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum CliReadMode {
    Rkyv,
    Direct,
}

impl CliReadMode {
    fn as_str(self) -> &'static str {
        match self {
            Self::Rkyv => "rkyv",
            Self::Direct => "direct",
        }
    }
}

pub fn run(root: &CrustRoot, command: InventoryCommands) -> Result<(), String> {
    match command {
        InventoryCommands::Sync { with_responses } => {
            let cfg = InventoryConfig::load_from_root(root).map_err(|e| e.to_string())?;
            if with_responses || cfg.sync_responses {
                let (report, resp_report) =
                    sync_inventory_with_responses(root).map_err(|e| e.to_string())?;
                println!(
                    "Synced inventory ({} file(s), {} network(s), {} station(s), {} channel(s), {} bytes) -> {}",
                    report.files_parsed,
                    report.networks,
                    report.stations,
                    report.channels,
                    report.bytes_written,
                    report.cache_path.display()
                );
                println!(
                    "Synced response inventory ({} file(s), {} network(s), {} station(s), {} channel(s), {} unique response(s), {} bytes) -> {}",
                    resp_report.files_parsed,
                    resp_report.networks,
                    resp_report.stations,
                    resp_report.channels,
                    resp_report.unique_responses,
                    resp_report.bytes_written,
                    resp_report.cache_path.display()
                );
            } else {
                let report = sync_inventory(root).map_err(|e| e.to_string())?;
                println!(
                    "Synced inventory ({} file(s), {} network(s), {} station(s), {} channel(s), {} bytes) -> {}",
                    report.files_parsed,
                    report.networks,
                    report.stations,
                    report.channels,
                    report.bytes_written,
                    report.cache_path.display()
                );
            }

            let reloaded = crate::cmd_supervisor::notify_live_plugins_reload(root);
            if !reloaded.is_empty() {
                println!("Reloaded running plugin(s): {}", reloaded.join(", "));
            }
            Ok(())
        }
        InventoryCommands::List {
            station,
            read_mode,
            json,
            with_responses,
        } => {
            let station_filter = station
                .as_deref()
                .map(StationId::parse)
                .transpose()
                .map_err(|e| e.to_string())?;

            let effective_mode = match read_mode {
                Some(mode) => mode,
                None => {
                    let cfg = InventoryConfig::load_from_root(root).map_err(|e| e.to_string())?;
                    match cfg.read_mode {
                        ReadMode::Rkyv => CliReadMode::Rkyv,
                        ReadMode::Sql => CliReadMode::Direct,
                    }
                }
            };

            if with_responses {
                return match effective_mode {
                    CliReadMode::Rkyv => {
                        let reader = match MmapResponseInventory::open_root(root) {
                            Ok(reader) => reader,
                            Err(InventoryError::Io { source, .. })
                                if source.kind() == ErrorKind::NotFound =>
                            {
                                return Err(format!(
                                    "response cache {} not found; run `crustcomp inventory sync --with-responses` or pass `--read-mode direct`",
                                    root.var_cache_dir()
                                        .join(RESPONSE_CACHE_FILE_NAME)
                                        .display()
                                ));
                            }
                            Err(err) => return Err(err.to_string()),
                        };
                        render_response_list(&reader, station_filter.as_ref(), effective_mode, json)
                    }
                    CliReadMode::Direct => {
                        let reader =
                            DirectResponseInventory::load_root(root).map_err(|e| e.to_string())?;
                        render_response_list(&reader, station_filter.as_ref(), effective_mode, json)
                    }
                };
            }

            match effective_mode {
                CliReadMode::Rkyv => {
                    let reader = MmapInventory::open_root(root).map_err(|e| e.to_string())?;
                    render_list(&reader, station_filter.as_ref(), effective_mode, json)
                }
                CliReadMode::Direct => {
                    let reader = DirectInventory::load_root(root).map_err(|e| e.to_string())?;
                    render_list(&reader, station_filter.as_ref(), effective_mode, json)
                }
            }
        }
    }
}

fn render_list(
    reader: &dyn InventoryReader,
    station_filter: Option<&StationId>,
    mode: CliReadMode,
    json: bool,
) -> Result<(), String> {
    let stations: Vec<StationView<'_>> = match station_filter {
        Some(id) => reader
            .find_station(id.network(), id.station())
            .into_iter()
            .collect(),
        None => reader.stations(),
    };

    if json {
        let rendered =
            stations_to_json_pretty(mode.as_str(), &stations).map_err(|e| e.to_string())?;
        println!("{rendered}");
        return Ok(());
    }

    if stations.is_empty() {
        println!(
            "No matching stations in inventory (read_mode={}).",
            mode.as_str()
        );
        return Ok(());
    }

    for sta in stations {
        println!(
            "{}.{}  lat={:.5} lon={:.5} elev={:.1}m  \"{}\" ({} channel(s))",
            sta.network,
            sta.code,
            sta.latitude,
            sta.longitude,
            sta.elevation,
            sta.site_name,
            sta.channels.len()
        );
        for ch in &sta.channels {
            let loc = if ch.location.is_empty() {
                "--"
            } else {
                ch.location
            };
            println!(
                "  {}.{}  rate={:.2}Hz  gain={:.3e} {}  sensor=\"{}\"",
                loc, ch.code, ch.sample_rate, ch.stage_gain, ch.gain_units, ch.sensor_description
            );
        }
    }

    Ok(())
}

#[derive(Serialize)]
struct ResponseListJson<'a> {
    read_mode: &'a str,
    with_responses: bool,
    stations: Vec<ResponseStationListItem>,
}

#[derive(Serialize)]
struct ResponseStationListItem {
    network: String,
    code: String,
    latitude: f64,
    longitude: f64,
    elevation: f64,
    site_name: String,
    restricted_status: RestrictedStatus,
    source_id: Option<String>,
    start: Option<String>,
    end: Option<String>,
    channels: Vec<ResponseChannelListItem>,
}

#[derive(Serialize)]
struct ResponseChannelListItem {
    location: String,
    code: String,
    restricted_status: RestrictedStatus,
    source_id: String,
    sample_rate: f64,
    stage_gain: f64,
    gain_units: String,
    gain_frequency: Option<f64>,
    sensitivity_frequency: Option<f64>,
    response_stage_count: usize,
    response_id: Option<u32>,
    sensor_description: String,
    start: Option<String>,
    end: Option<String>,
}

fn render_response_list(
    reader: &dyn ResponseInventoryReader,
    station_filter: Option<&StationId>,
    mode: CliReadMode,
    json: bool,
) -> Result<(), String> {
    let raw_stations: Vec<ResponseStation> = match station_filter {
        Some(id) => reader
            .find_station(id.network(), id.station())
            .into_iter()
            .collect(),
        None => reader.stations(),
    };

    let stations: Vec<ResponseStationListItem> = raw_stations
        .into_iter()
        .map(|sta| {
            let channels = sta
                .channels
                .into_iter()
                .map(|ch| {
                    let response = ch.response_id.and_then(|id| reader.channel_response(id));
                    let sensitivity_frequency = response
                        .as_ref()
                        .and_then(|r| r.sensitivity.as_ref().map(|s| s.frequency))
                        .or(ch.gain_frequency);
                    let response_stage_count = response.as_ref().map_or(0, |r| r.stages.len());
                    ResponseChannelListItem {
                        location: ch.location,
                        code: ch.code,
                        restricted_status: ch.restricted_status,
                        source_id: ch.source_id,
                        sample_rate: ch.sample_rate,
                        stage_gain: ch.stage_gain,
                        gain_units: ch.gain_units,
                        gain_frequency: ch.gain_frequency,
                        sensitivity_frequency,
                        response_stage_count,
                        response_id: ch.response_id,
                        sensor_description: ch.sensor_description,
                        start: ch.start,
                        end: ch.end,
                    }
                })
                .collect();
            ResponseStationListItem {
                network: sta.network,
                code: sta.code,
                latitude: sta.latitude,
                longitude: sta.longitude,
                elevation: sta.elevation,
                site_name: sta.site_name,
                restricted_status: sta.restricted_status,
                source_id: sta.source_id,
                start: sta.start,
                end: sta.end,
                channels,
            }
        })
        .collect();

    if json {
        let payload = ResponseListJson {
            read_mode: mode.as_str(),
            with_responses: true,
            stations,
        };
        let rendered = serde_json::to_string_pretty(&payload).map_err(|e| e.to_string())?;
        println!("{rendered}");
        return Ok(());
    }

    if stations.is_empty() {
        println!(
            "No matching stations in response inventory (read_mode={}).",
            mode.as_str()
        );
        return Ok(());
    }

    for sta in stations {
        let sta_source = sta.source_id.as_deref().unwrap_or("-");
        println!(
            "{}.{}  lat={:.5} lon={:.5} elev={:.1}m  restrictedStatus={}  source_id={}  \"{}\" ({} channel(s))",
            sta.network,
            sta.code,
            sta.latitude,
            sta.longitude,
            sta.elevation,
            sta.restricted_status.as_str(),
            sta_source,
            sta.site_name,
            sta.channels.len()
        );
        for ch in &sta.channels {
            let loc = if ch.location.is_empty() {
                "--"
            } else {
                &ch.location
            };
            let sens_freq = ch
                .sensitivity_frequency
                .map(|f| format!("{f:.4}Hz"))
                .unwrap_or_else(|| "-".to_string());
            let gain_freq = ch
                .gain_frequency
                .map(|f| format!("{f:.4}Hz"))
                .unwrap_or_else(|| "-".to_string());
            let resp_id = ch
                .response_id
                .map(|id| id.to_string())
                .unwrap_or_else(|| "-".to_string());
            println!(
                "  {}.{}  rate={:.2}Hz  gain={:.3e} {}  gain_freq={}  sens_freq={}  stages={}  resp_id={}  restrictedStatus={}  source_id={}  sensor=\"{}\"",
                loc,
                ch.code,
                ch.sample_rate,
                ch.stage_gain,
                ch.gain_units,
                gain_freq,
                sens_freq,
                ch.response_stage_count,
                resp_id,
                ch.restricted_status.as_str(),
                ch.source_id,
                ch.sensor_description
            );
        }
    }

    Ok(())
}
