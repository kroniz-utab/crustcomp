use clap::Subcommand;
use crust_config::CrustRoot;
use crust_marketplace::{
    add_marketplace, install_target, list_installed_plugins, list_marketplaces, remove_marketplace,
    remove_plugin, search_plugins, update_marketplaces, upgrade_target,
};

/// `crustcomp marketplace` subcommands for registering and syncing Plugin catalogs.
#[derive(Debug, Subcommand)]
pub enum MarketplaceCommands {
    /// Register a Marketplace catalog from a local directory, HTTP(S) index, or Git repository
    Add {
        /// Local alias name for this Marketplace
        name: String,
        /// Directory path, file:// URL, http(s):// URL, or Git repository URL
        source: String,
    },
    /// List registered Marketplaces
    List,
    /// Refresh cached marketplace.toml metadata for one or all Marketplaces
    Update {
        /// Optional Marketplace name (updates all registered Marketplaces when omitted)
        name: Option<String>,
    },
    /// Unregister a Marketplace and remove its cached catalog
    Remove {
        /// Marketplace alias name
        name: String,
    },
}

/// `crustcomp plugin` subcommands for searching, installing, upgrading, and removing Plugins.
#[derive(Debug, Subcommand)]
pub enum PluginCommands {
    /// Search available Plugins across registered Marketplaces
    Search {
        /// Optional case-insensitive substring filter
        query: Option<String>,
    },
    /// Install a Plugin (<plugin>@<marketplace> or <path.tar.zst>) or Bundle (--bundle <bundle>@<marketplace>)
    Install {
        /// Target specifier (<plugin>@<marketplace>, <bundle>@<marketplace> with --bundle, or <path.tar.zst>)
        target: String,
        /// Install every Plugin in the named Bundle from the target Marketplace
        #[arg(long)]
        bundle: bool,
        /// Override compatibility and integrity gates (for development testing only)
        #[arg(long)]
        force: bool,
    },
    /// Upgrade an installed Plugin (<name>@<marketplace> or <path.tar.zst>) while preserving overrides
    Upgrade {
        /// Target specifier (<name>@<marketplace> or <path.tar.zst>)
        target: String,
        /// Override compatibility and integrity gates (for development testing only)
        #[arg(long)]
        force: bool,
    },
    /// Remove an installed Plugin while preserving etc/plugins/<name>.toml
    Remove {
        /// Installed Plugin name
        name: String,
    },
    /// List currently installed Plugins
    List,
    /// Assign seismic stations to a running Plugin at a strict monotonic fencing generation
    AssignStations {
        /// Target running Plugin name
        plugin: String,
        /// Strict monotonic fencing generation (> current generation)
        #[arg(long)]
        generation: u64,
        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
        /// Station identifiers in NET.STA format
        stations: Vec<String>,
    },
    /// Unassign seismic stations from a running Plugin at a strict monotonic fencing generation
    UnassignStations {
        /// Target running Plugin name
        plugin: String,
        /// Strict monotonic fencing generation (> current generation)
        #[arg(long)]
        generation: u64,
        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
        /// Station identifiers in NET.STA format to remove
        stations: Vec<String>,
    },
    /// Set active Scope visibility rules on a running Plugin (empty clears rules)
    SetScope {
        /// Target running Plugin name
        plugin: String,
        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
        /// Scope filter rules (tag:<tag>, net:<NET>, station:<NET.STA>, or NET.STA wildcard)
        rules: Vec<String>,
    },
    /// Query visible stations computed by a running Plugin
    VisibleStations {
        /// Target running Plugin name
        plugin: String,
        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
    },
}

/// Execute a `crustcomp marketplace` subcommand against `$CRUSTCOMP_ROOT`.
pub fn run_marketplace(root: &CrustRoot, command: MarketplaceCommands) -> Result<(), String> {
    match command {
        MarketplaceCommands::Add { name, source } => {
            let entry = add_marketplace(root, &name, &source).map_err(|e| e.to_string())?;
            println!(
                "Added marketplace '{}' ({}: {})",
                entry.name,
                entry.kind.as_str(),
                entry.source
            );
        }
        MarketplaceCommands::List => {
            let entries = list_marketplaces(root).map_err(|e| e.to_string())?;
            if entries.is_empty() {
                println!("No marketplaces registered.");
            } else {
                for entry in entries {
                    println!("{} [{}] {}", entry.name, entry.kind.as_str(), entry.source);
                }
            }
        }
        MarketplaceCommands::Update { name } => {
            let updated = update_marketplaces(root, name.as_deref()).map_err(|e| e.to_string())?;
            if updated.is_empty() {
                println!("No marketplaces registered.");
            } else {
                for mkt in updated {
                    println!("Updated marketplace '{mkt}'");
                }
            }
        }
        MarketplaceCommands::Remove { name } => {
            remove_marketplace(root, &name).map_err(|e| e.to_string())?;
            println!("Removed marketplace '{name}'");
        }
    }
    Ok(())
}

/// Execute a `crustcomp plugin` subcommand against `$CRUSTCOMP_ROOT`.
pub fn run_plugin(root: &CrustRoot, command: PluginCommands) -> Result<(), String> {
    match command {
        PluginCommands::Search { query } => {
            let hits = search_plugins(root, query.as_deref()).map_err(|e| e.to_string())?;
            if hits.is_empty() {
                println!("No matching plugins found.");
            } else {
                for hit in hits {
                    let desc = hit.entry.description.as_deref().unwrap_or("");
                    if desc.is_empty() {
                        println!(
                            "{}@{} {}",
                            hit.entry.name, hit.marketplace, hit.entry.version
                        );
                    } else {
                        println!(
                            "{}@{} {} - {}",
                            hit.entry.name, hit.marketplace, hit.entry.version, desc
                        );
                    }
                }
            }
        }
        PluginCommands::Install {
            target,
            bundle,
            force,
        } => {
            let installed =
                install_target(root, &target, bundle, force).map_err(|e| e.to_string())?;
            for item in installed {
                let verb = if item.upgraded {
                    "Upgraded"
                } else {
                    "Installed"
                };
                println!(
                    "{verb} plugin '{}' v{}",
                    item.record.name, item.record.version
                );
            }
        }
        PluginCommands::Upgrade { target, force } => {
            let upgraded = upgrade_target(root, &target, force).map_err(|e| e.to_string())?;
            println!(
                "Upgraded plugin '{}' to v{}",
                upgraded.record.name, upgraded.record.version
            );
        }
        PluginCommands::Remove { name } => {
            remove_plugin(root, &name).map_err(|e| e.to_string())?;
            println!("Removed plugin '{name}'");
        }
        PluginCommands::List => {
            let installed = list_installed_plugins(root).map_err(|e| e.to_string())?;
            if installed.is_empty() {
                println!("No plugins installed.");
            } else {
                for plugin in installed {
                    let origin = plugin.marketplace.as_deref().unwrap_or("local");
                    println!("{} {} ({})", plugin.name, plugin.version, origin);
                }
            }
        }
        PluginCommands::AssignStations {
            plugin,
            generation,
            json,
            stations,
        } => {
            crate::cmd_supervisor::run_plugin_assign_stations(
                root, &plugin, generation, stations, json,
            )?;
        }
        PluginCommands::UnassignStations {
            plugin,
            generation,
            json,
            stations,
        } => {
            crate::cmd_supervisor::run_plugin_unassign_stations(
                root, &plugin, generation, stations, json,
            )?;
        }
        PluginCommands::SetScope {
            plugin,
            json,
            rules,
        } => {
            crate::cmd_supervisor::run_plugin_set_scope(root, &plugin, rules, json)?;
        }
        PluginCommands::VisibleStations { plugin, json } => {
            crate::cmd_supervisor::run_plugin_visible_stations(root, &plugin, json)?;
        }
    }
    Ok(())
}
