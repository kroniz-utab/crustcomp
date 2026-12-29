use std::io::Write;
use std::path::{Path, PathBuf};

use clap::{Args, Subcommand};
use crustcomp_sdk::config::CrustRoot;
use crustcomp_sdk::marketplace::{
    InstallOptions, MarketplaceCatalog, MarketplaceKind, RegisteredMarketplace,
    RegisteredMarketplaces, add_marketplace_with, escape_control, install_target_with,
    list_installed_plugins, list_marketplaces, marketplaces_registry_path, remove_marketplace,
    remove_plugin, update_marketplaces_with, upgrade_target_with, validate_identifier,
};

use crate::cmd_scaffold::{LicenseFiles, ScaffoldOptions, pack_plugin, scaffold_project};
use crate::cmd_supervisor::RunningPlugin;

const OFFICIAL_NAME: &str = "official";
const OFFICIAL_SOURCE: &str =
    "https://raw.githubusercontent.com/kroniz-utab/crustcomp-plugins/main";

/// Register the official catalog in a root that has no Marketplace registry yet, without any
/// network access. An existing registry, even an empty one, is left alone.
pub fn register_official(root: &CrustRoot) -> Result<(), String> {
    let path = marketplaces_registry_path(root);
    if path.exists() {
        return Ok(());
    }
    let registry = RegisteredMarketplaces {
        marketplaces: vec![RegisteredMarketplace {
            name: OFFICIAL_NAME.to_string(),
            source: OFFICIAL_SOURCE.to_string(),
            kind: MarketplaceKind::Http,
            public_key: None,
            key_pinned: true,
        }],
    };
    let text = toml::to_string_pretty(&registry).map_err(|e| e.to_string())?;
    let failed = |e: std::io::Error| format!("failed to write {}: {e}", path.display());
    // Mode 0600 like the SDK's file; whoever creates the file first wins.
    let mut file = tempfile::NamedTempFile::new_in(root.etc_dir()).map_err(failed)?;
    file.write_all(text.as_bytes()).map_err(failed)?;
    file.as_file().sync_all().map_err(failed)?;
    match file.persist_noclobber(&path) {
        Err(e) if e.error.kind() != std::io::ErrorKind::AlreadyExists => Err(failed(e.error)),
        _ => Ok(()),
    }
}

/// The path of a source on this host, or `None` for a URL or a Git remote.
fn local_path(source: &str) -> Option<&str> {
    let source = source.trim();
    let rest = source.strip_prefix("git+").unwrap_or(source);
    if let Some(path) = rest.strip_prefix("file://") {
        return Some(path);
    }
    // `scheme://`, `<helper>::<address>` or `[user@]host:path`.
    let colon_first = rest
        .split('/')
        .next()
        .is_some_and(|part| part.contains(':'));
    let remote = rest.contains("://") || rest.contains("::") || colon_first;
    (!remote).then_some(rest)
}

/// What `marketplace add` records: a local source as its canonical absolute path, so that a later
/// refresh from another directory reads the same place.
fn stored_source(source: &str) -> Result<String, String> {
    let Some(path) = local_path(source).filter(|path| Path::new(path).exists()) else {
        return Ok(source.to_string());
    };
    let full = std::fs::canonicalize(path).map_err(|e| format!("{path}: {e}"))?;
    let full = full
        .to_str()
        .ok_or_else(|| format!("{path}: the path is not UTF-8"))?;
    let git = if source.trim().starts_with("git+") {
        "git+"
    } else {
        ""
    };
    Ok(format!("{git}{full}"))
}

/// A relative source recorded by an earlier version would be read from the current directory.
fn refuse_relative_source(mkt: &RegisteredMarketplace) -> Result<(), String> {
    let path = match mkt.kind {
        MarketplaceKind::Http => None,
        MarketplaceKind::Directory => Some(mkt.source.trim().trim_start_matches("file://")),
        MarketplaceKind::Git => local_path(&mkt.source),
    };
    match path {
        Some(path) if Path::new(path).is_relative() => Err(format!(
            "marketplace '{0}' was added with the relative path '{path}'; add it again: \
             crustcomp marketplace remove {0} && crustcomp marketplace add {0} <path>",
            mkt.name
        )),
        _ => Ok(()),
    }
}

/// The SDK takes `<plugin>@<name>.tar.zst` for a local archive and skips the Marketplace checks.
const ARCHIVE_SUFFIX: &str = ".tar.zst";

fn refuse_archive_like_target(root: &CrustRoot, target: &str) -> Result<(), String> {
    let Some((_, name)) = target.split_once('@') else {
        return Ok(());
    };
    if target.contains('/') || !name.ends_with(ARCHIVE_SUFFIX) {
        return Ok(());
    }
    let entries = list_marketplaces(root).map_err(|e| e.to_string())?;
    if entries.iter().any(|m| m.name == name) {
        return Err(archive_like_name(name));
    }
    Ok(())
}

fn archive_like_name(name: &str) -> String {
    format!(
        "marketplace name '{name}' ends in {ARCHIVE_SUFFIX}, like an archive; \
         remove it and add it under another name"
    )
}

/// The catalog last synced for `name`; the SDK does not export its reader.
fn cached_catalog(root: &CrustRoot, name: &str) -> Option<MarketplaceCatalog> {
    let path = root
        .var_cache_dir()
        .join("marketplaces")
        .join(name)
        .join("marketplace.toml");
    let text = std::fs::read_to_string(&path).ok()?;
    MarketplaceCatalog::from_toml_str(&path, &text).ok()
}

/// Sync `name` before it is read. A failure is only a warning while a cached catalog is there.
fn refresh(root: &CrustRoot, name: &str, allow_insecure: bool) -> Result<(), String> {
    let entries = list_marketplaces(root).map_err(|e| e.to_string())?;
    if let Some(mkt) = entries.iter().find(|m| m.name == name) {
        refuse_relative_source(mkt)?;
    }
    let Err(err) = update_marketplaces_with(root, Some(name), allow_insecure) else {
        return Ok(());
    };
    if cached_catalog(root, name).is_none() {
        return Err(format!("marketplace '{name}': {err}"));
    }
    eprintln!("warning: marketplace '{name}': {err}; using the cached catalog");
    Ok(())
}

/// Refresh the Marketplace of a `<name>@<marketplace>` target; the SDK reports unknown ones.
fn refresh_target(root: &CrustRoot, target: &str, allow_insecure: bool) -> Result<(), String> {
    let Some((_, name)) = target.split_once('@') else {
        return Ok(());
    };
    let entries = list_marketplaces(root).map_err(|e| e.to_string())?;
    if entries.iter().any(|m| m.name == name) {
        refresh(root, name, allow_insecure)?;
    }
    Ok(())
}

/// Same rule as the SDK for what is a local archive.
fn is_archive_path(target: &str) -> bool {
    target.ends_with(".tar.zst") || target.contains('/')
}

/// `<plugin>` (or `<bundle>`) to `<plugin>@<marketplace>`: the only registered Marketplace that
/// has it. One that cannot be read at all might have it too, so that is refused as well.
fn resolve_short_name(
    root: &CrustRoot,
    target: &str,
    bundle: bool,
    allow_insecure: bool,
) -> Result<String, String> {
    let kind = if bundle { "bundle" } else { "plugin" };
    validate_identifier(kind, target).map_err(|e| e.to_string())?;
    let mut found = Vec::new();
    let mut unreadable = None;
    for mkt in list_marketplaces(root).map_err(|e| e.to_string())? {
        if let Err(err) = refresh(root, &mkt.name, allow_insecure) {
            unreadable.get_or_insert(err);
            continue;
        }
        let has = cached_catalog(root, &mkt.name).is_some_and(|catalog| {
            if bundle {
                catalog.bundles.contains_key(target)
            } else {
                catalog.find_plugin(target).is_some()
            }
        });
        if has {
            found.push(format!("{target}@{}", mkt.name));
        }
    }
    if let Some(err) = unreadable {
        return Err(format!(
            "{err}\nname the Marketplace to use: {target}@<marketplace>"
        ));
    }
    match found.as_slice() {
        [only] => {
            println!("Using {only}");
            Ok(only.clone())
        }
        [] => Err(format!("no registered Marketplace has {kind} '{target}'")),
        _ => Err(format!(
            "several Marketplaces have {kind} '{target}'; choose one of: {}",
            found.join(", ")
        )),
    }
}

/// `<plugin>` to `<plugin>@<marketplace>` it was installed from.
fn installed_origin(root: &CrustRoot, name: &str) -> Result<String, String> {
    let installed = list_installed_plugins(root).map_err(|e| e.to_string())?;
    let record = installed
        .iter()
        .find(|p| p.name == name)
        .ok_or_else(|| format!("plugin '{name}' is not installed"))?;
    let marketplace = record.marketplace.as_ref().ok_or_else(|| {
        format!(
            "plugin '{name}' was installed from an archive; upgrade it with the new archive's path"
        )
    })?;
    if marketplace.ends_with(ARCHIVE_SUFFIX) {
        return Err(archive_like_name(marketplace));
    }
    Ok(format!("{name}@{marketplace}"))
}

/// List the Plugins of every Marketplace that can be read.
fn search(root: &CrustRoot, query: Option<&str>) -> Result<(), String> {
    // Refreshing writes to the root, which only its owner may do.
    let owner = crate::refuse_wrong_user(root.path());
    let needle = query.map(str::to_ascii_lowercase);
    let entries = list_marketplaces(root).map_err(|e| e.to_string())?;
    let mut readable = entries.is_empty();
    let mut hits = 0;
    for mkt in &entries {
        if owner.is_ok()
            && let Err(err) = refresh(root, &mkt.name, false)
        {
            eprintln!("warning: {err}");
        }
        let Some(catalog) = cached_catalog(root, &mkt.name) else {
            continue;
        };
        readable = true;
        for entry in catalog.plugins {
            // A hostile catalog must not break (or inject into) the whole search.
            if validate_identifier("plugin", &entry.name).is_err() {
                continue;
            }
            let description = entry.description.as_deref().unwrap_or("");
            if let Some(q) = &needle
                && !entry.name.to_ascii_lowercase().contains(q)
                && !description.to_ascii_lowercase().contains(q)
            {
                continue;
            }
            hits += 1;
            let version = escape_control(&entry.version);
            if description.is_empty() {
                println!("{}@{} {}", entry.name, mkt.name, version);
            } else {
                let description = escape_control(description);
                println!("{}@{} {} - {}", entry.name, mkt.name, version, description);
            }
        }
    }
    if !readable {
        owner?;
        return Err("no Marketplace catalog could be read".to_string());
    }
    if hits == 0 {
        println!("No matching plugins found.");
    }
    Ok(())
}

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
    /// Install a Plugin (<plugin>[@<marketplace>] or <path.tar.zst>) or Bundle (--bundle <bundle>[@<marketplace>])
    Install {
        /// <plugin>[@<marketplace>], <bundle>[@<marketplace>] with --bundle, or <path.tar.zst>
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
    /// Upgrade an installed Plugin (<name>[@<marketplace>] or <path.tar.zst>) while preserving overrides
    Upgrade {
        /// <name>[@<marketplace>] or <path.tar.zst>; without @: the Marketplace it came from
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
            if name.ends_with(ARCHIVE_SUFFIX) {
                return Err(archive_like_name(&name));
            }
            let source = stored_source(&source)?;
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
            for mkt in list_marketplaces(root).map_err(|e| e.to_string())? {
                if name.as_ref().is_none_or(|n| *n == mkt.name) {
                    refuse_relative_source(&mkt)?;
                }
            }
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
    if !bundle && is_archive_path(target) {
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

/// Execute a `crustcomp plugin` subcommand against `$CRUSTCOMP_ROOT`.
pub fn run_plugin(root: &CrustRoot, command: PluginCommands) -> Result<(), String> {
    match command {
        PluginCommands::Search { query } => search(root, query.as_deref())?,
        PluginCommands::Install {
            target,
            bundle,
            force,
            trust,
        } => {
            let target = if is_archive_path(&target) && !bundle {
                target
            } else if target.contains('@') {
                refresh_target(root, &target, trust.allow_insecure)?;
                target
            } else {
                resolve_short_name(root, &target, bundle, trust.allow_insecure)?
            };
            refuse_archive_like_target(root, &target)?;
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
            let target = if is_archive_path(&target) {
                target
            } else {
                let target = if target.contains('@') {
                    target
                } else {
                    installed_origin(root, &target)?
                };
                refresh_target(root, &target, trust.allow_insecure)?;
                target
            };
            refuse_archive_like_target(root, &target)?;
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_an_unambiguous_local_path_is_made_absolute() {
        let dir = tempfile::tempdir().expect("tempdir");
        let real = dir.path().canonicalize().expect("canonicalize");
        std::fs::create_dir(real.join("host:repo.git")).expect("dir");
        let dotted = format!("{}/./host:repo.git", real.display());
        assert_eq!(
            stored_source(&dotted).expect("local"),
            format!("{}/host:repo.git", real.display())
        );
        for remote in [
            "host:repo.git",
            "git@host:repo.git",
            "https://example.org/x",
        ] {
            assert_eq!(stored_source(remote).expect("remote"), remote);
            assert!(local_path(remote).is_none());
        }
    }
}
