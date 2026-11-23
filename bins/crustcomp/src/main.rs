mod cmd_import;
mod cmd_inventory;
mod cmd_marketplace;

use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, Subcommand, ValueEnum};
use crust_config::{CliOverride, CrustRoot, ResolveRequest, StationId, init_root, resolve_config};

#[derive(Debug, Parser)]
#[command(name = "crustcomp", version, about = "CrustComP core platform CLI")]
struct Cli {
    /// Override $CRUSTCOMP_ROOT directory (defaults to $CRUSTCOMP_ROOT or ~/.crustcomp)
    #[arg(long, global = true, value_name = "PATH")]
    root: Option<PathBuf>,

    #[command(subcommand)]
    command: Commands,
}

#[derive(Debug, Subcommand)]
enum Commands {
    /// Initialize a $CRUSTCOMP_ROOT directory layout and default etc/global.toml
    Init,
    /// Configuration inspection commands
    Config {
        #[command(subcommand)]
        command: ConfigCommands,
    },
    /// Import configuration and metadata from external formats
    Import {
        #[command(subcommand)]
        command: cmd_import::ImportCommands,
    },
    /// Inventory synchronization and inspection commands
    Inventory {
        #[command(subcommand)]
        command: cmd_inventory::InventoryCommands,
    },
    /// Marketplace catalog management commands
    Marketplace {
        #[command(subcommand)]
        command: cmd_marketplace::MarketplaceCommands,
    },
    /// Plugin installation and management commands
    Plugin {
        #[command(subcommand)]
        command: cmd_marketplace::PluginCommands,
    },
}

#[derive(Debug, Subcommand)]
enum ConfigCommands {
    /// Show the resolved 6-layer TOML configuration for a Plugin
    Show {
        /// Target Plugin name
        plugin: String,
        /// Optional seismic station identifier (NET.STA)
        #[arg(long, value_name = "NET.STA")]
        station: Option<String>,
        /// Output serialization format
        #[arg(long, value_enum, default_value_t = OutputFormat::Toml)]
        format: OutputFormat,
        /// CLI configuration override (repeatable, e.g. --set logging.level=debug)
        #[arg(long = "set", value_name = "KEY=VALUE")]
        sets: Vec<String>,
    },
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum OutputFormat {
    Toml,
    Json,
}

fn run(cli: Cli) -> Result<(), String> {
    let root = CrustRoot::resolve(cli.root.as_deref()).map_err(|e| e.to_string())?;

    match cli.command {
        Commands::Init => {
            let report = init_root(&root).map_err(|e| e.to_string())?;
            if report.global_config_created {
                println!(
                    "Initialized CrustComP root at {} (created etc/global.toml)",
                    report.root.display()
                );
            } else {
                println!(
                    "Verified CrustComP root at {} (preserved existing etc/global.toml)",
                    report.root.display()
                );
            }
        }
        Commands::Config {
            command:
                ConfigCommands::Show {
                    plugin,
                    station,
                    format,
                    sets,
                },
        } => {
            let station_id = station
                .as_deref()
                .map(StationId::parse)
                .transpose()
                .map_err(|e| e.to_string())?;
            let overrides = sets
                .iter()
                .map(|raw| CliOverride::parse(raw))
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| e.to_string())?;

            let req = ResolveRequest::new(plugin)
                .with_station(station_id)
                .with_overrides(overrides);
            let resolved = resolve_config(&root, &req).map_err(|e| e.to_string())?;

            let rendered = match format {
                OutputFormat::Toml => resolved.to_toml_string().map_err(|e| e.to_string())?,
                OutputFormat::Json => resolved.to_json_string().map_err(|e| e.to_string())?,
            };
            print!("{rendered}");
            if !rendered.ends_with('\n') {
                println!();
            }
        }
        Commands::Import { command } => cmd_import::run(&root, command)?,
        Commands::Inventory { command } => cmd_inventory::run(&root, command)?,
        Commands::Marketplace { command } => cmd_marketplace::run_marketplace(&root, command)?,
        Commands::Plugin { command } => cmd_marketplace::run_plugin(&root, command)?,
    }

    Ok(())
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    match run(cli) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("error: {err}");
            ExitCode::FAILURE
        }
    }
}
