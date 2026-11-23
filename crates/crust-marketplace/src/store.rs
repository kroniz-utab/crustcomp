use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};

use crust_config::CrustRoot;
use tempfile::TempDir;

use crate::archive::{extract_plugin_archive, sha256_hex};
use crate::error::MarketplaceError;
use crate::gate::{
    verify_catalog_archive_integrity, verify_catalog_matches_manifest,
    verify_manifest_compatibility,
};
use crate::manifest::{
    CatalogPluginEntry, InstalledPluginRecord, InstalledRegistry, MarketplaceCatalog,
    PluginManifest, RegisteredMarketplace, RegisteredMarketplaces, validate_identifier,
};
use crate::source::{
    classify_source, fetch_archive_bytes, load_cached_catalog, marketplace_cache_dir,
    sync_marketplace_catalog, write_file_atomic,
};

/// Search result entry returned by [`search_plugins`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginSearchHit {
    /// Marketplace alias name.
    pub marketplace: String,
    /// Catalog entry.
    pub entry: CatalogPluginEntry,
}

/// Summary of an installed or upgraded Plugin.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstalledPluginSummary {
    /// Installed record.
    pub record: InstalledPluginRecord,
    /// `true` if an existing installation was upgraded; `false` for fresh install.
    pub upgraded: bool,
}

/// Path to `$CRUSTCOMP_ROOT/etc/marketplaces.toml`.
pub fn marketplaces_registry_path(root: &CrustRoot) -> PathBuf {
    root.etc_dir().join("marketplaces.toml")
}

/// Path to `$CRUSTCOMP_ROOT/plugins/installed.toml`.
pub fn installed_registry_path(root: &CrustRoot) -> PathBuf {
    root.plugins_dir().join("installed.toml")
}

/// Load registered Marketplaces from `$CRUSTCOMP_ROOT/etc/marketplaces.toml` (empty if absent).
pub fn load_marketplaces(root: &CrustRoot) -> Result<RegisteredMarketplaces, MarketplaceError> {
    let path = marketplaces_registry_path(root);
    if !path.is_file() {
        return Ok(RegisteredMarketplaces::default());
    }
    let raw = fs::read_to_string(&path).map_err(|source| MarketplaceError::Io {
        path: path.clone(),
        source,
    })?;
    toml::from_str(&raw).map_err(|source| MarketplaceError::TomlParse { path, source })
}

/// Persist `$CRUSTCOMP_ROOT/etc/marketplaces.toml` atomically.
fn save_marketplaces(
    root: &CrustRoot,
    reg: &RegisteredMarketplaces,
) -> Result<(), MarketplaceError> {
    let path = marketplaces_registry_path(root);
    let rendered = toml::to_string_pretty(reg)?;
    write_file_atomic(&path, rendered.as_bytes())
}

/// Load installed Plugin records from `$CRUSTCOMP_ROOT/plugins/installed.toml` (empty if absent).
pub fn load_installed_registry(root: &CrustRoot) -> Result<InstalledRegistry, MarketplaceError> {
    let path = installed_registry_path(root);
    if !path.is_file() {
        return Ok(InstalledRegistry::default());
    }
    let raw = fs::read_to_string(&path).map_err(|source| MarketplaceError::Io {
        path: path.clone(),
        source,
    })?;
    toml::from_str(&raw).map_err(|source| MarketplaceError::TomlParse { path, source })
}

/// Persist `$CRUSTCOMP_ROOT/plugins/installed.toml` atomically.
fn save_installed_registry(
    root: &CrustRoot,
    reg: &InstalledRegistry,
) -> Result<(), MarketplaceError> {
    let path = installed_registry_path(root);
    let rendered = toml::to_string_pretty(reg)?;
    write_file_atomic(&path, rendered.as_bytes())
}

/// Register a new Marketplace under `name` pointing at `source`, syncing its `marketplace.toml`.
pub fn add_marketplace(
    root: &CrustRoot,
    name: &str,
    source: &str,
) -> Result<RegisteredMarketplace, MarketplaceError> {
    validate_identifier("marketplace", name)?;
    let mut reg = load_marketplaces(root)?;
    if reg.marketplaces.iter().any(|m| m.name == name) {
        return Err(MarketplaceError::MarketplaceAlreadyExists(name.to_string()));
    }

    let kind = classify_source(source)?;
    let _catalog = sync_marketplace_catalog(root, name, source, kind)?;
    let entry = RegisteredMarketplace {
        name: name.to_string(),
        source: source.to_string(),
        kind,
    };
    reg.marketplaces.push(entry.clone());
    save_marketplaces(root, &reg)?;
    Ok(entry)
}

/// List all registered Marketplaces.
pub fn list_marketplaces(root: &CrustRoot) -> Result<Vec<RegisteredMarketplace>, MarketplaceError> {
    Ok(load_marketplaces(root)?.marketplaces)
}

/// Refresh cached `marketplace.toml` for one Marketplace, or all registered Marketplaces when `name` is `None`.
pub fn update_marketplaces(
    root: &CrustRoot,
    name: Option<&str>,
) -> Result<Vec<String>, MarketplaceError> {
    let reg = load_marketplaces(root)?;
    let mut updated = Vec::new();
    match name {
        Some(target) => {
            validate_identifier("marketplace", target)?;
            let mkt = reg
                .marketplaces
                .iter()
                .find(|m| m.name == target)
                .ok_or_else(|| MarketplaceError::MarketplaceNotFound(target.to_string()))?;
            sync_marketplace_catalog(root, &mkt.name, &mkt.source, mkt.kind)?;
            updated.push(mkt.name.clone());
        }
        None => {
            for mkt in &reg.marketplaces {
                sync_marketplace_catalog(root, &mkt.name, &mkt.source, mkt.kind)?;
                updated.push(mkt.name.clone());
            }
        }
    }
    Ok(updated)
}

/// Unregister a Marketplace and remove its local catalog cache.
pub fn remove_marketplace(root: &CrustRoot, name: &str) -> Result<(), MarketplaceError> {
    validate_identifier("marketplace", name)?;
    let mut reg = load_marketplaces(root)?;
    let before = reg.marketplaces.len();
    reg.marketplaces.retain(|m| m.name != name);
    if reg.marketplaces.len() == before {
        return Err(MarketplaceError::MarketplaceNotFound(name.to_string()));
    }
    save_marketplaces(root, &reg)?;

    let cache_dir = marketplace_cache_dir(root, name);
    if cache_dir.exists() {
        fs::remove_dir_all(&cache_dir).map_err(|source| MarketplaceError::Io {
            path: cache_dir,
            source,
        })?;
    }
    Ok(())
}

/// Search available Plugins across all registered Marketplaces (case-insensitive substring match).
pub fn search_plugins(
    root: &CrustRoot,
    query: Option<&str>,
) -> Result<Vec<PluginSearchHit>, MarketplaceError> {
    let reg = load_marketplaces(root)?;
    let needle = query.map(|q| q.to_ascii_lowercase());
    let mut hits = Vec::new();

    for mkt in &reg.marketplaces {
        let catalog = load_cached_catalog(root, &mkt.name)?;
        for entry in catalog.plugins {
            let matched = match &needle {
                None => true,
                Some(q) => {
                    entry.name.to_ascii_lowercase().contains(q)
                        || entry
                            .description
                            .as_deref()
                            .unwrap_or("")
                            .to_ascii_lowercase()
                            .contains(q)
                }
            };
            if matched {
                hits.push(PluginSearchHit {
                    marketplace: mkt.name.clone(),
                    entry,
                });
            }
        }
    }

    Ok(hits)
}

/// Install a Plugin (`<plugin>@<marketplace>` or `<path.tar.zst>`) or a Bundle (`--bundle <bundle>@<marketplace>`).
pub fn install_target(
    root: &CrustRoot,
    target: &str,
    bundle: bool,
    force: bool,
) -> Result<Vec<InstalledPluginSummary>, MarketplaceError> {
    if bundle {
        let (bundle_name, mkt_name) = parse_at_target(target)?;
        return install_bundle(root, bundle_name, mkt_name, force);
    }

    if let Some((plugin_name, mkt_name)) = try_parse_at_target(target)? {
        let summary = install_from_marketplace(root, plugin_name, mkt_name, false, force)?;
        return Ok(vec![summary]);
    }

    let tarball_path = Path::new(target);
    if target.ends_with(".tar.zst") || tarball_path.is_file() {
        let summary = install_from_local_tarball(root, tarball_path, false, force)?;
        return Ok(vec![summary]);
    }

    Err(MarketplaceError::InvalidTarget(target.to_string()))
}

/// Upgrade an already-installed Plugin (`<name>@<marketplace>` or local `<path.tar.zst>`).
pub fn upgrade_target(
    root: &CrustRoot,
    target: &str,
    force: bool,
) -> Result<InstalledPluginSummary, MarketplaceError> {
    if let Some((plugin_name, mkt_name)) = try_parse_at_target(target)? {
        return install_from_marketplace(root, plugin_name, mkt_name, true, force);
    }

    let tarball_path = Path::new(target);
    if target.ends_with(".tar.zst") || tarball_path.is_file() {
        return install_from_local_tarball(root, tarball_path, true, force);
    }

    Err(MarketplaceError::InvalidTarget(target.to_string()))
}

/// Remove an installed Plugin from `$CRUSTCOMP_ROOT/plugins/<name>/` and `installed.toml`.
///
/// User configuration overrides in `$CRUSTCOMP_ROOT/etc/plugins/<name>.toml` are preserved.
pub fn remove_plugin(root: &CrustRoot, name: &str) -> Result<(), MarketplaceError> {
    validate_identifier("plugin", name)?;
    let mut reg = load_installed_registry(root)?;
    let before = reg.plugins.len();
    reg.plugins.retain(|p| p.name != name);

    let plugin_dir = root.plugins_dir().join(name);
    if reg.plugins.len() == before && !plugin_dir.exists() {
        return Err(MarketplaceError::PluginNotInstalled(name.to_string()));
    }

    if plugin_dir.exists() {
        fs::remove_dir_all(&plugin_dir).map_err(|source| MarketplaceError::Io {
            path: plugin_dir,
            source,
        })?;
    }
    save_installed_registry(root, &reg)?;
    Ok(())
}

/// List all installed Plugins recorded in `$CRUSTCOMP_ROOT/plugins/installed.toml`.
pub fn list_installed_plugins(
    root: &CrustRoot,
) -> Result<Vec<InstalledPluginRecord>, MarketplaceError> {
    Ok(load_installed_registry(root)?.plugins)
}

fn try_parse_at_target(target: &str) -> Result<Option<(&str, &str)>, MarketplaceError> {
    if !target.contains('@') {
        return Ok(None);
    }
    parse_at_target(target).map(Some)
}

fn parse_at_target(target: &str) -> Result<(&str, &str), MarketplaceError> {
    let Some((lhs, rhs)) = target.split_once('@') else {
        return Err(MarketplaceError::InvalidTarget(target.to_string()));
    };
    if lhs.is_empty() || rhs.is_empty() || rhs.contains('@') {
        return Err(MarketplaceError::InvalidTarget(target.to_string()));
    }
    validate_identifier("target", lhs)?;
    validate_identifier("marketplace", rhs)?;
    Ok((lhs, rhs))
}

fn lookup_marketplace(
    root: &CrustRoot,
    mkt_name: &str,
) -> Result<(RegisteredMarketplace, MarketplaceCatalog), MarketplaceError> {
    let reg = load_marketplaces(root)?;
    let mkt = reg
        .marketplaces
        .into_iter()
        .find(|m| m.name == mkt_name)
        .ok_or_else(|| MarketplaceError::MarketplaceNotFound(mkt_name.to_string()))?;
    let catalog = load_cached_catalog(root, &mkt.name)?;
    Ok((mkt, catalog))
}

struct StagedPlugin {
    staged_dir: TempDir,
    record: InstalledPluginRecord,
}

fn stage_marketplace_plugin(
    root: &CrustRoot,
    mkt: &RegisteredMarketplace,
    catalog: &MarketplaceCatalog,
    entry: &CatalogPluginEntry,
    installed_names: &BTreeSet<String>,
    planned_names: &BTreeSet<String>,
    force: bool,
) -> Result<StagedPlugin, MarketplaceError> {
    validate_identifier("plugin", &entry.name)?;
    let archive_bytes = fetch_archive_bytes(root, mkt, &entry.archive)?;
    let verified_sha = verify_catalog_archive_integrity(catalog, entry, &archive_bytes, force)?;

    let plugins_dir = root.plugins_dir();
    fs::create_dir_all(&plugins_dir).map_err(|source| MarketplaceError::Io {
        path: plugins_dir.clone(),
        source,
    })?;
    let staged_dir = tempfile::Builder::new()
        .prefix(&format!(".staging-{}-", entry.name))
        .tempdir_in(&plugins_dir)
        .map_err(|source| MarketplaceError::Io {
            path: plugins_dir,
            source,
        })?;

    let manifest = extract_plugin_archive(&archive_bytes, staged_dir.path())?;
    verify_catalog_matches_manifest(entry, &manifest, force)?;
    verify_manifest_compatibility(&manifest, installed_names, planned_names, force)?;

    let record = InstalledPluginRecord {
        name: manifest.name.clone(),
        version: manifest.version.clone(),
        marketplace: Some(mkt.name.clone()),
        source_archive: entry.archive.clone(),
        sha256: verified_sha,
        entrypoint: manifest.entrypoint.clone(),
        crustcomp_api: manifest.crustcomp_api.clone(),
        ipc_proto: manifest.ipc_proto.clone(),
        os: manifest.os.clone(),
        arch: manifest.arch.clone(),
        dependencies: manifest.dependencies.clone(),
        provides: manifest.provides.clone(),
        consumes: manifest.consumes.clone(),
    };

    Ok(StagedPlugin { staged_dir, record })
}

fn install_from_marketplace(
    root: &CrustRoot,
    plugin_name: &str,
    mkt_name: &str,
    expect_upgrade: bool,
    force: bool,
) -> Result<InstalledPluginSummary, MarketplaceError> {
    validate_identifier("plugin", plugin_name)?;
    let (mkt, catalog) = lookup_marketplace(root, mkt_name)?;
    let entry = catalog
        .find_plugin(plugin_name)
        .ok_or_else(|| MarketplaceError::PluginNotFoundInMarketplace {
            plugin: plugin_name.to_string(),
            marketplace: mkt_name.to_string(),
        })?
        .clone();

    let installed = load_installed_registry(root)?;
    let is_installed = installed.plugins.iter().any(|p| p.name == plugin_name)
        || root.plugins_dir().join(plugin_name).exists();

    if expect_upgrade && !is_installed {
        return Err(MarketplaceError::PluginNotInstalled(
            plugin_name.to_string(),
        ));
    }
    if !expect_upgrade && is_installed && !force {
        return Err(MarketplaceError::PluginAlreadyInstalled(
            plugin_name.to_string(),
        ));
    }

    let installed_names: BTreeSet<String> =
        installed.plugins.iter().map(|p| p.name.clone()).collect();
    let planned_names = BTreeSet::new();

    let staged = stage_marketplace_plugin(
        root,
        &mkt,
        &catalog,
        &entry,
        &installed_names,
        &planned_names,
        force,
    )?;

    activate_staged_plugin(root, staged, is_installed, None)
}

fn install_from_local_tarball(
    root: &CrustRoot,
    tarball_path: &Path,
    expect_upgrade: bool,
    force: bool,
) -> Result<InstalledPluginSummary, MarketplaceError> {
    let archive_bytes = fs::read(tarball_path).map_err(|err| MarketplaceError::FetchFailed {
        origin: tarball_path.display().to_string(),
        reason: err.to_string(),
    })?;
    let actual_sha = sha256_hex(&archive_bytes);

    let plugins_dir = root.plugins_dir();
    fs::create_dir_all(&plugins_dir).map_err(|source| MarketplaceError::Io {
        path: plugins_dir.clone(),
        source,
    })?;
    let staged_dir = tempfile::Builder::new()
        .prefix(".staging-local-")
        .tempdir_in(&plugins_dir)
        .map_err(|source| MarketplaceError::Io {
            path: plugins_dir,
            source,
        })?;

    let manifest = extract_plugin_archive(&archive_bytes, staged_dir.path())?;
    let installed = load_installed_registry(root)?;
    let is_installed = installed.plugins.iter().any(|p| p.name == manifest.name)
        || root.plugins_dir().join(&manifest.name).exists();

    if expect_upgrade && !is_installed {
        return Err(MarketplaceError::PluginNotInstalled(manifest.name));
    }
    if !expect_upgrade && is_installed && !force {
        return Err(MarketplaceError::PluginAlreadyInstalled(manifest.name));
    }

    let installed_names: BTreeSet<String> =
        installed.plugins.iter().map(|p| p.name.clone()).collect();
    let planned_names = BTreeSet::new();
    verify_manifest_compatibility(&manifest, &installed_names, &planned_names, force)?;

    let record = InstalledPluginRecord {
        name: manifest.name,
        version: manifest.version,
        marketplace: None,
        source_archive: tarball_path.display().to_string(),
        sha256: actual_sha,
        entrypoint: manifest.entrypoint,
        crustcomp_api: manifest.crustcomp_api,
        ipc_proto: manifest.ipc_proto,
        os: manifest.os,
        arch: manifest.arch,
        dependencies: manifest.dependencies,
        provides: manifest.provides,
        consumes: manifest.consumes,
    };

    activate_staged_plugin(
        root,
        StagedPlugin { staged_dir, record },
        is_installed,
        None,
    )
}

fn install_bundle(
    root: &CrustRoot,
    bundle_name: &str,
    mkt_name: &str,
    force: bool,
) -> Result<Vec<InstalledPluginSummary>, MarketplaceError> {
    let (mkt, catalog) = lookup_marketplace(root, mkt_name)?;
    let members =
        catalog
            .bundles
            .get(bundle_name)
            .ok_or_else(|| MarketplaceError::BundleNotFound {
                bundle: bundle_name.to_string(),
                marketplace: mkt_name.to_string(),
            })?;

    let mut entries = Vec::with_capacity(members.len());
    for member in members {
        let entry = catalog
            .find_plugin(member)
            .ok_or_else(|| MarketplaceError::PluginNotFoundInMarketplace {
                plugin: member.clone(),
                marketplace: mkt_name.to_string(),
            })?
            .clone();
        entries.push(entry);
    }

    let ordered = order_bundle_entries(&entries)?;
    let installed = load_installed_registry(root)?;
    let installed_names: BTreeSet<String> =
        installed.plugins.iter().map(|p| p.name.clone()).collect();
    let mut planned_names = BTreeSet::new();

    // Stage and gate ALL bundle members before activating any of them.
    let mut staged_all = Vec::with_capacity(ordered.len());
    for entry in &ordered {
        let is_installed =
            installed_names.contains(&entry.name) || root.plugins_dir().join(&entry.name).exists();
        if is_installed && !force {
            return Err(MarketplaceError::PluginAlreadyInstalled(entry.name.clone()));
        }
        let staged = stage_marketplace_plugin(
            root,
            &mkt,
            &catalog,
            entry,
            &installed_names,
            &planned_names,
            force,
        )?;
        planned_names.insert(entry.name.clone());
        staged_all.push((staged, is_installed));
    }

    let mut summaries = Vec::with_capacity(staged_all.len());
    for (staged, is_installed) in staged_all {
        summaries.push(activate_staged_plugin(root, staged, is_installed, None)?);
    }
    Ok(summaries)
}

/// Topologically order bundle entries so dependencies appear before dependents.
fn order_bundle_entries(
    entries: &[CatalogPluginEntry],
) -> Result<Vec<CatalogPluginEntry>, MarketplaceError> {
    let by_name: BTreeMap<&str, &CatalogPluginEntry> =
        entries.iter().map(|e| (e.name.as_str(), e)).collect();

    let mut in_degree: BTreeMap<&str, usize> = BTreeMap::new();
    let mut dependents: BTreeMap<&str, Vec<&str>> = BTreeMap::new();

    for e in entries {
        in_degree.entry(e.name.as_str()).or_insert(0);
        for dep in &e.dependencies {
            if by_name.contains_key(dep.as_str()) {
                *in_degree.entry(e.name.as_str()).or_insert(0) += 1;
                dependents
                    .entry(dep.as_str())
                    .or_default()
                    .push(e.name.as_str());
            }
        }
    }

    let mut queue: VecDeque<&str> = in_degree
        .iter()
        .filter(|&(_, deg)| *deg == 0)
        .map(|(&name, _)| name)
        .collect();

    let mut ordered = Vec::with_capacity(entries.len());
    while let Some(name) = queue.pop_front() {
        if let Some(entry) = by_name.get(name) {
            ordered.push((*entry).clone());
        }
        if let Some(children) = dependents.get(name) {
            for &child in children {
                if let Some(deg) = in_degree.get_mut(child) {
                    *deg -= 1;
                    if *deg == 0 {
                        queue.push_back(child);
                    }
                }
            }
        }
    }

    if ordered.len() != entries.len() {
        let cycle_nodes: Vec<String> = in_degree
            .into_iter()
            .filter(|(_, deg)| *deg > 0)
            .map(|(n, _)| n.to_string())
            .collect();
        return Err(MarketplaceError::DependencyCycle(cycle_nodes));
    }

    Ok(ordered)
}

type ActivationHook<'a> = Option<&'a dyn Fn(&Path) -> Result<(), MarketplaceError>>;

/// Atomically swap a staged Plugin into `$CRUSTCOMP_ROOT/plugins/<name>/` and update `installed.toml`,
/// rolling back cleanly if activation or registry persistence fails.
fn activate_staged_plugin(
    root: &CrustRoot,
    staged: StagedPlugin,
    replace_existing: bool,
    post_swap_hook: ActivationHook<'_>,
) -> Result<InstalledPluginSummary, MarketplaceError> {
    let plugin_name = staged.record.name.clone();
    let plugins_dir = root.plugins_dir();
    let target_dir = plugins_dir.join(&plugin_name);
    let previous_registry = load_installed_registry(root)?;

    let backup_dir = if target_dir.exists() {
        if !replace_existing {
            return Err(MarketplaceError::PluginAlreadyInstalled(plugin_name));
        }
        let backup_tmp = tempfile::Builder::new()
            .prefix(&format!(".backup-{plugin_name}-"))
            .tempdir_in(&plugins_dir)
            .map_err(|source| MarketplaceError::Io {
                path: plugins_dir.clone(),
                source,
            })?;
        let backup_path = backup_tmp.keep();
        // Remove the empty placeholder dir so rename() can atomically move target_dir here.
        fs::remove_dir(&backup_path).map_err(|source| MarketplaceError::Io {
            path: backup_path.clone(),
            source,
        })?;
        fs::rename(&target_dir, &backup_path).map_err(|source| MarketplaceError::Io {
            path: target_dir.clone(),
            source,
        })?;
        Some(backup_path)
    } else {
        None
    };

    let staged_path = staged.staged_dir.keep();
    if let Err(err) = fs::rename(&staged_path, &target_dir) {
        let _ = fs::remove_dir_all(&staged_path);
        if let Some(ref backup) = backup_dir {
            let _ = fs::rename(backup, &target_dir);
        }
        return Err(MarketplaceError::Io {
            path: target_dir,
            source: err,
        });
    }

    let activation_res: Result<(), MarketplaceError> = (|| {
        verify_activated_plugin_dir(&target_dir, &staged.record)?;
        if let Some(hook) = post_swap_hook {
            hook(&target_dir)?;
        }
        let mut updated_reg = previous_registry.clone();
        updated_reg.plugins.retain(|p| p.name != plugin_name);
        updated_reg.plugins.push(staged.record.clone());
        save_installed_registry(root, &updated_reg)?;
        Ok(())
    })();

    if let Err(err) = activation_res {
        let _ = fs::remove_dir_all(&target_dir);
        if let Some(ref backup) = backup_dir {
            let _ = fs::rename(backup, &target_dir);
        }
        let _ = save_installed_registry(root, &previous_registry);
        return Err(err);
    }

    if let Some(backup) = backup_dir {
        let _ = fs::remove_dir_all(backup);
    }

    Ok(InstalledPluginSummary {
        record: staged.record,
        upgraded: replace_existing,
    })
}

fn verify_activated_plugin_dir(
    target_dir: &Path,
    record: &InstalledPluginRecord,
) -> Result<(), MarketplaceError> {
    let manifest_path = target_dir.join("plugin.toml");
    if !manifest_path.is_file() {
        return Err(MarketplaceError::ActivationFailed {
            plugin: record.name.clone(),
            reason: "activated directory missing plugin.toml".to_string(),
        });
    }
    let raw = fs::read_to_string(&manifest_path).map_err(|source| MarketplaceError::Io {
        path: manifest_path.clone(),
        source,
    })?;
    let _parsed = PluginManifest::from_toml_str(&manifest_path, &raw)?;

    let entrypoint_path = target_dir.join(&record.entrypoint);
    if !entrypoint_path.is_file() {
        return Err(MarketplaceError::ActivationFailed {
            plugin: record.name.clone(),
            reason: format!(
                "activated directory missing entrypoint '{}'",
                record.entrypoint
            ),
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::archive::{PluginArchiveInput, build_plugin_archive_bytes};

    fn sample_manifest(name: &str, version: &str) -> PluginManifest {
        PluginManifest {
            name: name.to_string(),
            version: version.to_string(),
            description: Some("test plugin".to_string()),
            entrypoint: name.to_string(),
            crustcomp_api: "^0.1.0".to_string(),
            ipc_proto: "1.0".to_string(),
            os: "linux".to_string(),
            arch: "x86_64".to_string(),
            dependencies: Vec::new(),
            provides: Vec::new(),
            consumes: Vec::new(),
        }
    }

    #[test]
    fn upgrade_rollback_restores_previous_plugin_and_preserves_overrides() {
        let temp = TempDir::new().expect("tempdir");
        let root = CrustRoot::from_path(temp.path()).expect("root");
        crust_config::init_root(&root).expect("init root");

        let v1_manifest = sample_manifest("seedcrust", "0.1.0");
        let v1_bytes = build_plugin_archive_bytes(&PluginArchiveInput {
            manifest: &v1_manifest,
            defaults_toml: Some("port = 18000\n"),
            binary_bytes: b"v1-bin",
        })
        .expect("v1 archive");
        let v1_path = temp.path().join("v1.tar.zst");
        fs::write(&v1_path, &v1_bytes).expect("write v1");

        install_target(&root, v1_path.to_str().expect("utf8"), false, false).expect("install v1");
        let override_path = root.plugin_override_path("seedcrust");
        fs::write(&override_path, "port = 19999\n").expect("write override");

        // Stage v2 and inject a post-swap activation failure to test rollback.
        let v2_manifest = sample_manifest("seedcrust", "0.2.0");
        let v2_bytes = build_plugin_archive_bytes(&PluginArchiveInput {
            manifest: &v2_manifest,
            defaults_toml: Some("port = 18000\n"),
            binary_bytes: b"v2-bin",
        })
        .expect("v2 archive");

        let staged_dir = tempfile::Builder::new()
            .prefix(".staging-test-")
            .tempdir_in(root.plugins_dir())
            .expect("staged dir");
        extract_plugin_archive(&v2_bytes, staged_dir.path()).expect("extract v2");
        let v2_record = InstalledPluginRecord {
            name: "seedcrust".to_string(),
            version: "0.2.0".to_string(),
            marketplace: None,
            source_archive: "v2.tar.zst".to_string(),
            sha256: sha256_hex(&v2_bytes),
            entrypoint: "seedcrust".to_string(),
            crustcomp_api: "^0.1.0".to_string(),
            ipc_proto: "1.0".to_string(),
            os: "linux".to_string(),
            arch: "x86_64".to_string(),
            dependencies: Vec::new(),
            provides: Vec::new(),
            consumes: Vec::new(),
        };

        let failing_hook = |_: &Path| -> Result<(), MarketplaceError> {
            Err(MarketplaceError::ActivationFailed {
                plugin: "seedcrust".to_string(),
                reason: "simulated activation failure".to_string(),
            })
        };

        let res = activate_staged_plugin(
            &root,
            StagedPlugin {
                staged_dir,
                record: v2_record,
            },
            true,
            Some(&failing_hook),
        );
        assert!(res.is_err());

        // Verify v1 binary, installed.toml, and etc/plugins/seedcrust.toml are all preserved.
        assert_eq!(
            fs::read(root.plugins_dir().join("seedcrust/seedcrust")).expect("read v1 bin"),
            b"v1-bin"
        );
        let reg = load_installed_registry(&root).expect("load installed");
        assert_eq!(reg.plugins.len(), 1);
        assert_eq!(reg.plugins[0].version, "0.1.0");
        assert_eq!(
            fs::read_to_string(&override_path).expect("read override"),
            "port = 19999\n"
        );
    }

    #[test]
    fn bundle_topological_order_detects_cycles() {
        let mut a = sample_manifest("a", "0.1.0");
        a.dependencies = vec!["b".to_string()];
        let mut b = sample_manifest("b", "0.1.0");
        b.dependencies = vec!["a".to_string()];

        let entries = vec![
            CatalogPluginEntry::from_manifest(&a, "a.tar.zst".into(), "0".repeat(64), None),
            CatalogPluginEntry::from_manifest(&b, "b.tar.zst".into(), "0".repeat(64), None),
        ];
        let err = order_bundle_entries(&entries).expect_err("expected cycle error");
        assert!(matches!(err, MarketplaceError::DependencyCycle(_)));
    }
}
