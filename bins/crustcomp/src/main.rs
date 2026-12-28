#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used))]

mod cmd_agent_pack;
mod cmd_import;
mod cmd_inventory;
mod cmd_marketplace;
mod cmd_mcp;
mod cmd_scaffold;
mod cmd_supervisor;
mod cmd_systemd;

use std::ffi::CStr;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::{Parser, Subcommand, ValueEnum};
use crustcomp_sdk::config::{
    CliOverride, CrustRoot, ResolveRequest, StationId, init_root, resolve_config,
};

const DISPLAY_VERSION: &str = match option_env!("CRUSTCOMP_BUILD_VERSION") {
    Some(v) if !v.is_empty() => v,
    _ => env!("CARGO_PKG_VERSION"),
};

#[derive(Debug, Parser)]
#[command(name = "crustcomp", version = DISPLAY_VERSION, about = "CrustComP core platform CLI")]
struct Cli {
    /// Root directory [default: $CRUSTCOMP_ROOT, else ~/.crustcomp if it exists, else /var/lib/crustcomp if it exists, else ~/.crustcomp]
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
    /// Enable one or more installed Plugins in etc/enabled.toml
    Enable {
        /// Plugin name(s) to enable
        #[arg(required = true)]
        plugins: Vec<String>,
    },
    /// Disable one or more Plugins in etc/enabled.toml
    Disable {
        /// Plugin name(s) to disable
        #[arg(required = true)]
        plugins: Vec<String>,
    },
    /// Start crustcompd Supervisor and enabled (or named) Plugins in dependency order
    Start {
        /// Run crustcompd in the foreground instead of detaching
        #[arg(long)]
        foreground: bool,
        /// Optional explicit Plugin name(s) to start (defaults to etc/enabled.toml)
        plugins: Vec<String>,
    },
    /// Stop named Plugins or all Plugins + crustcompd in reverse dependency order
    Stop {
        /// Optional explicit Plugin name(s) to stop (stops all + crustcompd when omitted)
        plugins: Vec<String>,
        /// Also remove this root's shared memory directory in /dev/shm (before an uninstall)
        #[arg(long, conflicts_with = "plugins")]
        remove_shm: bool,
    },
    /// Live-reload configuration and Inventory mappings on running Plugins without restarting
    Reload {
        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
        /// Optional explicit Plugin name(s) to reload (reloads all running Plugins when omitted)
        plugins: Vec<String>,
    },
    /// Report crustcompd Supervisor and Plugin status
    Status {
        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
    },
    /// Tail recent structured log lines from var/log/<plugin>.log
    Logs {
        /// Target Plugin name
        plugin: String,
        /// Number of trailing lines to print
        #[arg(long, default_value_t = 50)]
        lines: usize,
    },
    /// Generate systemd unit files for crustcompd
    Systemd {
        #[command(subcommand)]
        command: cmd_systemd::SystemdCommands,
    },
    /// Inspect or export the bundled AI agent Plugin authoring skill pack
    AgentPack {
        #[command(subcommand)]
        command: cmd_agent_pack::AgentPackCommands,
    },
    /// Run the stdio JSON-RPC 2.0 MCP server for Plugin contract inspection & scaffolding
    Mcp,
    /// Print CrustComP CLI version information
    Version,
    /// Internal detached crustcompd entrypoint
    #[command(name = "__daemon", hide = true)]
    Daemon {
        /// Target Plugin name(s) to supervise
        plugins: Vec<String>,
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

/// Whether `command` changes the root, and so must run as its owner.
// No catch-all arm: a new command has to decide.
fn changes_root(command: &Commands) -> bool {
    use cmd_agent_pack::AgentPackCommands as AgentPack;
    use cmd_import::ImportCommands as Import;
    use cmd_inventory::InventoryCommands as Inventory;
    use cmd_marketplace::{MarketplaceCommands as Marketplace, PluginCommands as Plugin};

    match command {
        Commands::Init
        | Commands::Enable { .. }
        | Commands::Disable { .. }
        | Commands::Stop { .. }
        | Commands::Reload { .. } => true,
        // Containers run `start --foreground` as whatever user the image sets.
        Commands::Start { foreground, .. } => !foreground,
        Commands::Import { command } => match command {
            Import::Seiscomp { .. } => true,
        },
        Commands::Inventory { command } => match command {
            Inventory::Sync { .. } => true,
            Inventory::List { .. } => false,
        },
        Commands::Marketplace { command } => match command {
            Marketplace::Add { .. } | Marketplace::Update { .. } | Marketplace::Remove { .. } => {
                true
            }
            Marketplace::List => false,
        },
        Commands::Plugin { command } => match command {
            Plugin::Install { .. }
            | Plugin::Upgrade { .. }
            | Plugin::Remove { .. }
            | Plugin::AssignStations { .. }
            | Plugin::UnassignStations { .. }
            | Plugin::SetScope { .. } => true,
            Plugin::Search { .. }
            | Plugin::List
            | Plugin::New { .. }
            | Plugin::Pack { .. }
            | Plugin::VisibleStations { .. } => false,
        },
        Commands::AgentPack { command } => match command {
            AgentPack::Export { out, .. } => out.is_none(),
            AgentPack::Show => false,
        },
        // `__daemon` is internal: `start`, which is checked, spawns it.
        Commands::Daemon { .. }
        | Commands::Config {
            command: ConfigCommands::Show { .. },
        }
        | Commands::Status { .. }
        | Commands::Logs { .. }
        | Commands::Systemd {
            command: cmd_systemd::SystemdCommands::Generate { .. },
        }
        | Commands::Mcp
        | Commands::Version => false,
    }
}

/// Refuse a user who does not own the root: what they write, the owner cannot replace.
fn refuse_wrong_user(root: &Path) -> Result<(), String> {
    // A root that does not exist yet has no owner.
    let Ok(metadata) = std::fs::metadata(root) else {
        return Ok(());
    };
    let owner = metadata.uid();
    // SAFETY: `geteuid()` has no failure mode.
    if owner == unsafe { libc::geteuid() } {
        return Ok(());
    }
    // SAFETY: the process is single-threaded here and the result is copied before any other call.
    let entry = unsafe { libc::getpwuid(owner) };
    let (name, sudo_user) = if entry.is_null() {
        (format!("uid {owner}"), format!("'#{owner}'"))
    } else {
        // SAFETY: `pw_name` of a non-null entry is a NUL-terminated string.
        let name = unsafe { CStr::from_ptr((*entry).pw_name) }
            .to_string_lossy()
            .into_owned();
        (name.clone(), name)
    };
    Err(format!(
        "{0} is owned by {name}; run this command as that user: \
         sudo -u {sudo_user} crustcomp ... (with --root {0})",
        root.display()
    ))
}

fn run(cli: Cli) -> Result<(), String> {
    if matches!(cli.command, Commands::Version) {
        println!("{} {}", env!("CARGO_PKG_NAME"), DISPLAY_VERSION);
        return Ok(());
    }

    let root = CrustRoot::resolve(cli.root.as_deref()).map_err(|e| e.to_string())?;
    if changes_root(&cli.command) {
        refuse_wrong_user(root.path())?;
    }

    match cli.command {
        Commands::Init => {
            let report = init_root(&root).map_err(|e| e.to_string())?;
            cmd_agent_pack::ensure_default_agent_pack(&root)?;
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
        Commands::Enable { plugins } => cmd_supervisor::run_enable(&root, plugins)?,
        Commands::Disable { plugins } => cmd_supervisor::run_disable(&root, plugins)?,
        Commands::Start {
            foreground,
            plugins,
        } => cmd_supervisor::run_start(&root, foreground, plugins)?,
        Commands::Stop {
            plugins,
            remove_shm,
        } => {
            cmd_supervisor::run_stop(&root, plugins)?;
            if remove_shm {
                cmd_supervisor::run_remove_shm(&root)?;
            }
        }
        Commands::Reload { json, plugins } => cmd_supervisor::run_reload(&root, json, plugins)?,
        Commands::Status { json } => cmd_supervisor::run_status(&root, json)?,
        Commands::Logs { plugin, lines } => cmd_supervisor::run_logs(&root, &plugin, lines)?,
        Commands::Systemd { command } => cmd_systemd::run(&root, command)?,
        Commands::AgentPack { command } => cmd_agent_pack::run(&root, command)?,
        Commands::Mcp => cmd_mcp::run()?,
        Commands::Version => unreachable!("handled before root resolution"),
        Commands::Daemon { plugins } => cmd_supervisor::run_daemon(&root, plugins)?,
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
