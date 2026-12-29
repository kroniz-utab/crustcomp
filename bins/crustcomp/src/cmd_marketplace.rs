use std::path::PathBuf;

use clap::{Args, Subcommand};
use crustcomp_sdk::config::CrustRoot;
use crustcomp_sdk::marketplace::{
    InstallOptions, add_marketplace_with, escape_control, install_target_with,
    list_installed_plugins, list_marketplaces, remove_marketplace, remove_plugin, search_plugins,
    update_marketplaces_with, upgrade_target_with,
};

use crate::cmd_scaffold::{LicenseFiles, ScaffoldOptions, pack_plugin, scaffold_project};
use crate::cmd_supervisor::RunningPlugin;

/// `crustcomp marketplace` subcommands for registering and syncing Plugin catalogs.
#[derive(Debug, Subcommand)]
pub enum MarketplaceCommands {
    /// Register a Marketplace catalog from a local directory, HTTP(S) index, or Git repository
    Add {
        /// Local alias name for this Marketplace
        name: String,
        /// Directory path, file:// URL, http(s):// URL, or Git repository URL
        source: String,
        /// Accept an unencrypted source URL, only from a signed Marketplace
        #[arg(long)]
        allow_insecure: bool,
    },
    /// List registered Marketplaces
    List,
    /// Refresh cached marketplace.toml metadata for one or all Marketplaces
    Update {
        /// Optional Marketplace name (updates all registered Marketplaces when omitted)
        name: Option<String>,
        /// Accept an unencrypted source URL, only from a signed Marketplace
        #[arg(long)]
        allow_insecure: bool,
    },
    /// Unregister a Marketplace and remove its cached catalog
    Remove {
        /// Marketplace alias name
        name: String,
    },
}

/// Trust opt-ins shared by `plugin install` and `plugin upgrade`.
#[derive(Debug, Args)]
pub struct TrustArgs {
    /// Accept a Marketplace version that is lower than, or not comparable with, the installed one
    #[arg(long)]
    allow_downgrade: bool,
    /// Accept an unencrypted source or archive URL, only from a signed Marketplace
    #[arg(long)]
    allow_insecure: bool,
}

impl TrustArgs {
    fn options(&self, force: bool) -> InstallOptions {
        InstallOptions {
            force,
            allow_downgrade: self.allow_downgrade,
            allow_insecure: self.allow_insecure,
        }
    }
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
        /// Overwrite an existing install and skip platform, API, IPC and dependency checks. Never
        /// skips a Marketplace's SHA-256, signature or catalog-to-manifest checks, and does not
        /// replace --allow-downgrade. A local archive has no catalog to be checked against
        #[arg(long)]
        force: bool,
        #[command(flatten)]
        trust: TrustArgs,
    },
    /// Upgrade an installed Plugin (<name>@<marketplace> or <path.tar.zst>) while preserving overrides
    Upgrade {
        /// Target specifier (<name>@<marketplace> or <path.tar.zst>)
        target: String,
        /// Skip platform, API, IPC and dependency checks. Never skips a Marketplace's SHA-256,
        /// signature or catalog-to-manifest checks, and does not replace --allow-downgrade.
        /// A local archive has no catalog to be checked against
        #[arg(long)]
        force: bool,
        #[command(flatten)]
        trust: TrustArgs,
    },
    /// Remove an installed Plugin while preserving etc/plugins/<name>.toml
    Remove {
        /// Installed Plugin name
        name: String,
    },
    /// List currently installed Plugins
    List,
    /// Scaffold a new standalone Plugin or multi-plugin Marketplace repository
    New {
        /// Plugin (or Marketplace) name
        name: String,
        /// Generate a multi-plugin Marketplace repository layout (marketplace.toml + [bundles] + workspace)
        #[arg(long)]
        marketplace: bool,
        /// Target output directory (defaults to ./<name>)
        #[arg(long, value_name = "DIR")]
        out: Option<PathBuf>,
        /// Optional local path override to a crustcomp-sdk checkout
        #[arg(long, value_name = "PATH")]
        sdk_path: Option<PathBuf>,
    },
    /// Package a compiled Plugin directory (plugin.toml + binary) into a .tar.zst archive
    Pack {
        /// Path to the Plugin source directory containing plugin.toml
        plugin_dir: PathBuf,
        /// Optional path to the compiled Plugin binary (auto-detected under target/ when omitted)
        #[arg(long, value_name = "PATH")]
        bin: Option<PathBuf>,
        /// Output archive file path (defaults to <plugin_dir>/<name>-<version>.tar.zst)
        #[arg(long, value_name = "FILE")]
        out: Option<PathBuf>,
        /// Licence file to pack as LICENSE (default: <plugin_dir>/LICENSE)
        #[arg(long, value_name = "FILE")]
        license: Option<PathBuf>,
        /// Notice file to pack as NOTICE (default: <plugin_dir>/NOTICE, when present)
        #[arg(long, value_name = "FILE")]
        notice: Option<PathBuf>,
        /// Licence texts of everything linked into the binary (default:
        /// <plugin_dir>/THIRD-PARTY-LICENSES.txt, when present)
        #[arg(long, value_name = "FILE")]
        third_party_licenses: Option<PathBuf>,
    },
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
        MarketplaceCommands::Add {
            name,
            source,
            allow_insecure,
        } => {
            let entry = add_marketplace_with(root, &name, &source, allow_insecure)
                .map_err(|e| e.to_string())?;
            if entry.public_key.is_none() {
                warn_unsigned(&entry.name);
            }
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
        MarketplaceCommands::Update {
            name,
            allow_insecure,
        } => {
            let updated = update_marketplaces_with(root, name.as_deref(), allow_insecure)
                .map_err(|e| e.to_string())?;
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

fn warn_unsigned(marketplace: &str) {
    eprintln!(
        "warning: marketplace '{marketplace}' is unsigned (no pinned public_key), so its publisher \
         is not verified; if it has a key by now, run `crustcomp marketplace update {marketplace}`"
    );
}

/// Warn before installing from an unsigned Marketplace. Local archives and unknown Marketplaces
/// stay silent; the SDK reports the latter.
fn warn_if_unsigned_target(root: &CrustRoot, target: &str, bundle: bool) {
    // Same rule as the SDK for what is a local archive.
    if !bundle && (target.ends_with(".tar.zst") || target.contains('/')) {
        return;
    }
    let Some((_, name)) = target.split_once('@') else {
        return;
    };
    let unsigned = list_marketplaces(root).is_ok_and(|entries| {
        entries
            .iter()
            .any(|m| m.name == name && m.public_key.is_none())
    });
    if unsigned {
        warn_unsigned(name);
    }
}

/// Execute a `crustcomp plugin` subcommand against `$CRUSTCOMP_ROOT`.
/// Replacing the files does not touch a running process: say how to restart it.
fn note_restart(root: &CrustRoot, name: &str) {
    match crate::cmd_supervisor::running_plugin(root, name) {
        Some(RunningPlugin::Supervised) => {
            let cli = bare_command(root);
            println!(
                "Plugin '{name}' is still running the old version. Restart it with: {cli} stop {name} && {cli} start {name}"
            );
        }
        Some(RunningPlugin::Unmanaged) => println!(
            "Plugin '{name}' answers on its control socket, but crustcompd does not run it. Restart it by hand to use the new version."
        ),
        Some(RunningPlugin::Unknown) => {
            println!("Plugin '{name}' is running. Restart it so that the new version runs.")
        }
        None => {}
    }
}

/// `crustcomp`, with `--root` when a bare command would use another root.
fn bare_command(root: &CrustRoot) -> String {
    if CrustRoot::resolve(None).is_ok_and(|default| default.path() == root.path()) {
        return "crustcomp".to_string();
    }
    let path = root.path().display().to_string();
    let plain = path
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || "/._-".contains(c));
    if plain {
        format!("crustcomp --root {path}")
    } else {
        format!("crustcomp --root '{}'", path.replace('\'', r"'\''"))
    }
}

pub fn run_plugin(root: &CrustRoot, command: PluginCommands) -> Result<(), String> {
    match command {
        PluginCommands::Search { query } => {
            let hits = search_plugins(root, query.as_deref()).map_err(|e| e.to_string())?;
            if hits.is_empty() {
                println!("No matching plugins found.");
            } else {
                for hit in hits {
                    let desc = escape_control(hit.entry.description.as_deref().unwrap_or(""));
                    let version = escape_control(&hit.entry.version);
                    if desc.is_empty() {
                        println!("{}@{} {}", hit.entry.name, hit.marketplace, version);
                    } else {
                        println!(
                            "{}@{} {} - {}",
                            hit.entry.name, hit.marketplace, version, desc
                        );
                    }
                }
            }
        }
        PluginCommands::Install {
            target,
            bundle,
            force,
            trust,
        } => {
            warn_if_unsigned_target(root, &target, bundle);
            let installed = install_target_with(root, &target, bundle, &trust.options(force))
                .map_err(|e| e.to_string())?;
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
                if item.upgraded {
                    note_restart(root, &item.record.name);
                }
            }
        }
        PluginCommands::Upgrade {
            target,
            force,
            trust,
        } => {
            warn_if_unsigned_target(root, &target, false);
            let upgraded = upgrade_target_with(root, &target, &trust.options(force))
                .map_err(|e| e.to_string())?;
            println!(
                "Upgraded plugin '{}' to v{}",
                upgraded.record.name, upgraded.record.version
            );
            note_restart(root, &upgraded.record.name);
        }
        PluginCommands::Remove { name } => {
            remove_plugin(root, &name).map_err(|e| e.to_string())?;
            crate::cmd_supervisor::remove_from_enabled(root, &name)?;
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
        PluginCommands::New {
            name,
            marketplace,
            out,
            sdk_path,
        } => {
            let report = scaffold_project(&ScaffoldOptions {
                name,
                marketplace,
                out_dir: out,
                sdk_path,
            })?;
            println!(
                "Scaffolded {} ({} file(s))",
                report.root_dir.display(),
                report.files_created.len()
            );
        }
        PluginCommands::Pack {
            plugin_dir,
            bin,
            out,
            license,
            notice,
            third_party_licenses,
        } => {
            let texts = LicenseFiles {
                license: license.as_deref(),
                notice: notice.as_deref(),
                third_party: third_party_licenses.as_deref(),
            };
            let report = pack_plugin(&plugin_dir, bin.as_deref(), out.as_deref(), texts)?;
            if report.missing_third_party {
                eprintln!(
                    "warning: no THIRD-PARTY-LICENSES.txt: add the licence texts of everything \
                     linked into the binary, or pass --third-party-licenses <file>"
                );
            }
            println!(
                "Packed {} v{} ({} bytes, sha256={}) -> {}",
                report.plugin_name,
                report.version,
                report.size_bytes,
                report.sha256,
                report.archive_path.display()
            );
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
