use clap::{Subcommand, ValueEnum};
use crust_config::{CrustRoot, StationId};
use crust_inventory::{
    DirectInventory, InventoryConfig, InventoryReader, MmapInventory, ReadMode, StationView,
    stations_to_json_pretty, sync_inventory,
};

#[derive(Debug, Subcommand)]
pub enum InventoryCommands {
    /// Validate etc/inventory/ files and atomically rebuild var/cache/inventory.rkyv
    Sync,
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
        InventoryCommands::Sync => {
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
