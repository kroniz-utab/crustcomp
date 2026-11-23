//! Legacy SeisComP `.cfg`, `etc/key/`, and `etc/inventory/` importer.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use thiserror::Error;

use crate::error::ConfigError;
use crate::merge::deep_merge;
use crate::root::{CrustRoot, StationId, init_root, validate_segment};

/// Supported inventory file extensions copied from `<seiscomp>/etc/inventory/`.
const INVENTORY_EXTENSIONS: &[&str] = &[
    "xml",
    "sc3ml",
    "scml",
    "stationxml",
    "dataless",
    "seed",
    "dlsv",
];

/// Non-fatal diagnostic emitted during SeisComP import when manual review is needed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportWarning {
    /// Source SeisComP file path where the condition was observed.
    pub source: PathBuf,
    /// Optional 1-based line number inside `source`.
    pub line: Option<usize>,
    /// Optional configuration key associated with the warning.
    pub key: Option<String>,
    /// Human-readable description of what needs review or was skipped.
    pub message: String,
}

impl fmt::Display for ImportWarning {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.source.display())?;
        if let Some(line) = self.line {
            write!(f, ":{line}")?;
        }
        if let Some(key) = &self.key {
            write!(f, " [{key}]")?;
        }
        write!(f, ": {}", self.message)
    }
}

/// Summary returned by [`import_seiscomp`].
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ImportReport {
    /// `true` if `<seiscomp>/etc/global.cfg` was present and merged into `etc/global.toml`.
    pub global_config_imported: bool,
    /// Module/Plugin names imported from `<seiscomp>/etc/<module>.cfg` into `etc/plugins/<module>.toml`.
    pub plugin_configs: Vec<String>,
    /// CrustComP Binding Profile names written to `etc/bindings/profiles/<name>.toml`.
    pub profiles: Vec<String>,
    /// Stations written to `etc/bindings/stations/<NET>_<STA>.toml`.
    pub stations: Vec<StationId>,
    /// Relative paths (under `etc/inventory/`) of copied inventory files.
    pub inventory_files: Vec<PathBuf>,
    /// Non-fatal warnings collected instead of silent data loss.
    pub warnings: Vec<ImportWarning>,
}

/// Errors returned by [`import_seiscomp`].
#[derive(Debug, Error)]
pub enum ImportError {
    /// Source `$SEISCOMP_ROOT` directory does not exist or is not a directory.
    #[error("SeisComP root directory not found or not a directory: {}", .0.display())]
    MissingSourceRoot(PathBuf),

    /// Wrapped `crust-config` root or serialization error.
    #[error(transparent)]
    Config(#[from] ConfigError),

    /// Filesystem I/O error with associated path.
    #[error("I/O error at {}: {source}", path.display())]
    Io {
        /// Path where I/O failed.
        path: PathBuf,
        /// Underlying OS error.
        #[source]
        source: std::io::Error,
    },

    /// Syntax error while parsing a SeisComP `.cfg` or binding parameter file.
    #[error("parse error in {}:{line}: {message}", path.display())]
    CfgParse {
        /// Source file path.
        path: PathBuf,
        /// 1-based line number.
        line: usize,
        /// Failure detail.
        message: String,
    },
}

/// Import a legacy SeisComP v7 tree (`etc/global.cfg`, `etc/<module>.cfg`, `etc/key/`, `etc/inventory/`)
/// into a CrustComP `$CRUSTCOMP_ROOT` directory without mutating `seiscomp_root`.
pub fn import_seiscomp(
    seiscomp_root: &Path,
    crust_root: &CrustRoot,
) -> Result<ImportReport, ImportError> {
    if !seiscomp_root.is_dir() {
        return Err(ImportError::MissingSourceRoot(seiscomp_root.to_path_buf()));
    }

    init_root(crust_root)?;
    let mut report = ImportReport::default();

    let sc_etc = seiscomp_root.join("etc");
    if sc_etc.is_dir() {
        import_etc_configs(&sc_etc, crust_root, &mut report)?;
    }

    let sc_key = sc_etc.join("key");
    if sc_key.is_dir() {
        import_key_bindings(&sc_key, crust_root, &mut report)?;
    }

    let sc_inventory = sc_etc.join("inventory");
    if sc_inventory.is_dir() {
        import_inventory(&sc_inventory, crust_root, &mut report)?;
    }

    Ok(report)
}

fn import_etc_configs(
    sc_etc: &Path,
    crust_root: &CrustRoot,
    report: &mut ImportReport,
) -> Result<(), ImportError> {
    let mut cfg_files = Vec::new();
    let entries = fs::read_dir(sc_etc).map_err(|source| ImportError::Io {
        path: sc_etc.to_path_buf(),
        source,
    })?;

    for entry in entries {
        let entry = entry.map_err(|source| ImportError::Io {
            path: sc_etc.to_path_buf(),
            source,
        })?;
        let path = entry.path();
        if path.is_file() && path.extension().and_then(|e| e.to_str()) == Some("cfg") {
            cfg_files.push(path);
        }
    }
    cfg_files.sort();

    for cfg_path in cfg_files {
        let Some(stem) = cfg_path.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        let parsed = parse_cfg_file(&cfg_path, &mut report.warnings)?;

        if stem == "global" {
            let global_path = crust_root.global_config_path();
            let mut existing = read_optional_toml_table(&global_path)?;
            deep_merge(&mut existing, parsed);
            write_toml_table(&global_path, &existing)?;
            report.global_config_imported = true;
        } else {
            validate_segment("plugin", stem)?;
            let plugin_path = crust_root.plugin_override_path(stem);
            write_toml_table(&plugin_path, &parsed)?;
            report.plugin_configs.push(stem.to_string());
        }
    }

    Ok(())
}

fn import_key_bindings(
    sc_key: &Path,
    crust_root: &CrustRoot,
    report: &mut ImportReport,
) -> Result<(), ImportError> {
    let mut station_index_files = Vec::new();
    let mut module_dirs = Vec::new();

    let entries = fs::read_dir(sc_key).map_err(|source| ImportError::Io {
        path: sc_key.to_path_buf(),
        source,
    })?;

    for entry in entries {
        let entry = entry.map_err(|source| ImportError::Io {
            path: sc_key.to_path_buf(),
            source,
        })?;
        let path = entry.path();
        if path.is_dir() {
            module_dirs.push(path);
        } else if path.is_file() {
            station_index_files.push(path);
        }
    }
    station_index_files.sort();
    module_dirs.sort();

    // 1. Convert all Binding Profiles (`etc/key/<module>/profile_<name>` -> `etc/bindings/profiles/<module>_<name>.toml`)
    let mut known_profiles: BTreeSet<String> = BTreeSet::new();
    let mut station_module_files: BTreeMap<(String, String), PathBuf> = BTreeMap::new();

    for module_dir in &module_dirs {
        let Some(module_name) = module_dir.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        if validate_segment("plugin", module_name).is_err() {
            report.warnings.push(ImportWarning {
                source: module_dir.clone(),
                line: None,
                key: None,
                message: format!("skipped invalid module directory name '{module_name}'"),
            });
            continue;
        }

        let mut mod_entries = Vec::new();
        let dir_iter = fs::read_dir(module_dir).map_err(|source| ImportError::Io {
            path: module_dir.clone(),
            source,
        })?;
        for entry in dir_iter {
            let entry = entry.map_err(|source| ImportError::Io {
                path: module_dir.clone(),
                source,
            })?;
            let path = entry.path();
            if path.is_file() {
                mod_entries.push(path);
            }
        }
        mod_entries.sort();

        for path in mod_entries {
            let Some(file_name) = path.file_name().and_then(|s| s.to_str()) else {
                continue;
            };
            if let Some(prof_name) = file_name.strip_prefix("profile_") {
                if validate_segment("profile", prof_name).is_err() {
                    report.warnings.push(ImportWarning {
                        source: path.clone(),
                        line: None,
                        key: None,
                        message: format!("skipped invalid profile name '{prof_name}'"),
                    });
                    continue;
                }
                let crust_profile = format!("{module_name}_{prof_name}");
                let parsed = parse_cfg_file(&path, &mut report.warnings)?;
                let wrapped = wrap_binding_table(module_name, parsed, &path, &mut report.warnings);
                write_toml_table(&crust_root.profile_path(&crust_profile), &wrapped)?;
                known_profiles.insert(crust_profile.clone());
                report.profiles.push(crust_profile);
            } else if let Some(sta_key) = file_name.strip_prefix("station_") {
                if parse_station_stem(sta_key).is_ok() {
                    station_module_files
                        .insert((module_name.to_string(), sta_key.to_string()), path);
                } else {
                    report.warnings.push(ImportWarning {
                        source: path.clone(),
                        line: None,
                        key: None,
                        message: format!("skipped malformed station binding file '{file_name}'"),
                    });
                }
            } else {
                report.warnings.push(ImportWarning {
                    source: path.clone(),
                    line: None,
                    key: None,
                    message: format!(
                        "ignored unrecognized file '{file_name}' in etc/key/{module_name}/"
                    ),
                });
            }
        }
    }

    // 2. Convert station index files (`etc/key/station_<NET>_<STA>` -> `etc/bindings/stations/<NET>_<STA>.toml`)
    let mut referenced_station_files: BTreeSet<(String, String)> = BTreeSet::new();

    for index_path in station_index_files {
        let Some(file_name) = index_path.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        let Some(sta_key) = file_name.strip_prefix("station_") else {
            report.warnings.push(ImportWarning {
                source: index_path.clone(),
                line: None,
                key: None,
                message: format!("ignored unrecognized key file '{file_name}' in etc/key/"),
            });
            continue;
        };

        let Ok(station_id) = parse_station_stem(sta_key) else {
            report.warnings.push(ImportWarning {
                source: index_path.clone(),
                line: None,
                key: None,
                message: format!(
                    "skipped malformed station key filename '{file_name}' (expected station_<NET>_<STA>)"
                ),
            });
            continue;
        };

        let refs = parse_station_index_file(&index_path, &mut report.warnings)?;
        let mut global_profiles = Vec::new();
        let mut module_profiles = Vec::new();
        let mut station_table = toml::Table::new();

        for binding_ref in refs {
            match binding_ref {
                BindingRef::Profile { module, profile } => {
                    let crust_profile = format!("{module}_{profile}");
                    if !known_profiles.contains(&crust_profile) {
                        report.warnings.push(ImportWarning {
                            source: index_path.clone(),
                            line: None,
                            key: None,
                            message: format!(
                                "station {station_id} references missing profile '{module}:{profile}'; skipped profile reference"
                            ),
                        });
                        continue;
                    }
                    if module == "global" {
                        if !global_profiles.contains(&crust_profile) {
                            global_profiles.push(crust_profile);
                        }
                    } else if !module_profiles.contains(&crust_profile) {
                        module_profiles.push(crust_profile);
                    }
                }
                BindingRef::Station { module } => {
                    let lookup = (module.clone(), sta_key.to_string());
                    let Some(mod_station_path) = station_module_files.get(&lookup) else {
                        report.warnings.push(ImportWarning {
                            source: index_path.clone(),
                            line: None,
                            key: None,
                            message: format!(
                                "station {station_id} binds module '{module}', but etc/key/{module}/station_{sta_key} was not found"
                            ),
                        });
                        continue;
                    };
                    referenced_station_files.insert(lookup);
                    let parsed = parse_cfg_file(mod_station_path, &mut report.warnings)?;
                    let wrapped =
                        wrap_binding_table(&module, parsed, mod_station_path, &mut report.warnings);
                    deep_merge(&mut station_table, wrapped);
                }
            }
        }

        // SeisComP evaluates `global` bindings before module-specific bindings.
        let mut ordered_profiles = global_profiles;
        ordered_profiles.extend(module_profiles);

        if !ordered_profiles.is_empty() {
            station_table.insert(
                "profiles".to_string(),
                toml::Value::Array(
                    ordered_profiles
                        .into_iter()
                        .map(toml::Value::String)
                        .collect(),
                ),
            );
        }

        write_toml_table(
            &crust_root.station_binding_path(&station_id),
            &station_table,
        )?;
        report.stations.push(station_id);
    }

    for ((module, sta_key), orphan_path) in station_module_files {
        if !referenced_station_files.contains(&(module.clone(), sta_key.clone())) {
            report.warnings.push(ImportWarning {
                source: orphan_path,
                line: None,
                key: None,
                message: format!(
                    "module station binding for '{module}' ({sta_key}) is not referenced by etc/key/station_{sta_key}"
                ),
            });
        }
    }

    Ok(())
}

fn import_inventory(
    sc_inventory: &Path,
    crust_root: &CrustRoot,
    report: &mut ImportReport,
) -> Result<(), ImportError> {
    copy_inventory_dir(
        sc_inventory,
        sc_inventory,
        &crust_root.inventory_dir(),
        report,
    )
}

fn copy_inventory_dir(
    base_src: &Path,
    current_src: &Path,
    dst_root: &Path,
    report: &mut ImportReport,
) -> Result<(), ImportError> {
    let mut entries = Vec::new();
    let dir_iter = fs::read_dir(current_src).map_err(|source| ImportError::Io {
        path: current_src.to_path_buf(),
        source,
    })?;
    for entry in dir_iter {
        let entry = entry.map_err(|source| ImportError::Io {
            path: current_src.to_path_buf(),
            source,
        })?;
        entries.push(entry.path());
    }
    entries.sort();

    for path in entries {
        if path.is_dir() {
            copy_inventory_dir(base_src, &path, dst_root, report)?;
            continue;
        }
        if !path.is_file() {
            continue;
        }

        let ext = path
            .extension()
            .and_then(|s| s.to_str())
            .map(str::to_ascii_lowercase);
        let is_supported = ext
            .as_deref()
            .is_some_and(|e| INVENTORY_EXTENSIONS.contains(&e));

        if !is_supported {
            report.warnings.push(ImportWarning {
                source: path,
                line: None,
                key: None,
                message: "skipped non-inventory file in etc/inventory/".to_string(),
            });
            continue;
        }

        let Ok(rel) = path.strip_prefix(base_src) else {
            continue;
        };
        let dst = dst_root.join(rel);
        if let Some(parent) = dst.parent() {
            fs::create_dir_all(parent).map_err(|source| ImportError::Io {
                path: parent.to_path_buf(),
                source,
            })?;
        }
        fs::copy(&path, &dst).map_err(|source| ImportError::Io {
            path: dst.clone(),
            source,
        })?;
        report.inventory_files.push(rel.to_path_buf());
    }

    Ok(())
}

/// Wrap parsed binding parameters into a CrustComP Binding layer table.
///
/// `global` bindings stay at top level so every Plugin inherits them; module-specific
/// bindings are nested under `[plugins.<module>]` so Plugins remain isolated.
fn wrap_binding_table(
    module: &str,
    mut parsed: toml::Table,
    source: &Path,
    warnings: &mut Vec<ImportWarning>,
) -> toml::Table {
    if module == "global" {
        if parsed.remove("plugins").is_some() {
            warnings.push(ImportWarning {
                source: source.to_path_buf(),
                line: None,
                key: Some("plugins".to_string()),
                message: "stripped reserved 'plugins' key from global binding (CrustComP reserves 'plugins' for plugin-scoped binding tables)".to_string(),
            });
        }
        if parsed.remove("profiles").is_some() {
            warnings.push(ImportWarning {
                source: source.to_path_buf(),
                line: None,
                key: Some("profiles".to_string()),
                message: "stripped reserved 'profiles' key from global binding".to_string(),
            });
        }
        return parsed;
    }

    let mut plugins_map = toml::Table::new();
    plugins_map.insert(module.to_string(), toml::Value::Table(parsed));
    let mut out = toml::Table::new();
    out.insert("plugins".to_string(), toml::Value::Table(plugins_map));
    out
}

enum BindingRef {
    Profile { module: String, profile: String },
    Station { module: String },
}

fn parse_station_stem(stem: &str) -> Result<StationId, ConfigError> {
    let Some((net, sta)) = stem.split_once('_') else {
        return Err(ConfigError::InvalidStationId(stem.to_string()));
    };
    StationId::parse(&format!("{net}.{sta}"))
}

fn parse_station_index_file(
    path: &Path,
    warnings: &mut Vec<ImportWarning>,
) -> Result<Vec<BindingRef>, ImportError> {
    let content = fs::read_to_string(path).map_err(|source| ImportError::Io {
        path: path.to_path_buf(),
        source,
    })?;

    let mut refs = Vec::new();
    for (idx, raw_line) in content.lines().enumerate() {
        let line_no = idx + 1;
        let without_comment = match raw_line.split_once('#') {
            Some((head, _)) => head,
            None => raw_line,
        };
        let entry = without_comment.trim();
        if entry.is_empty() {
            continue;
        }

        if let Some((module, profile)) = entry.split_once(':') {
            let module = module.trim();
            let profile = profile.trim();
            if validate_segment("plugin", module).is_err()
                || validate_segment("profile", profile).is_err()
            {
                warnings.push(ImportWarning {
                    source: path.to_path_buf(),
                    line: Some(line_no),
                    key: None,
                    message: format!("ignored malformed binding entry '{entry}'"),
                });
                continue;
            }
            refs.push(BindingRef::Profile {
                module: module.to_string(),
                profile: profile.to_string(),
            });
        } else {
            if validate_segment("plugin", entry).is_err() {
                warnings.push(ImportWarning {
                    source: path.to_path_buf(),
                    line: Some(line_no),
                    key: None,
                    message: format!("ignored malformed binding entry '{entry}'"),
                });
                continue;
            }
            refs.push(BindingRef::Station {
                module: entry.to_string(),
            });
        }
    }

    Ok(refs)
}

fn read_optional_toml_table(path: &Path) -> Result<toml::Table, ConfigError> {
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(toml::Table::new()),
        Err(source) => {
            return Err(ConfigError::Io {
                path: path.to_path_buf(),
                source,
            });
        }
    };
    toml::from_str::<toml::Table>(&text).map_err(|source| ConfigError::TomlParse {
        path: path.to_path_buf(),
        source,
    })
}

fn write_toml_table(path: &Path, table: &toml::Table) -> Result<(), ConfigError> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|source| ConfigError::Io {
            path: parent.to_path_buf(),
            source,
        })?;
    }
    let serialized = toml::to_string_pretty(table)?;
    fs::write(path, serialized).map_err(|source| ConfigError::Io {
        path: path.to_path_buf(),
        source,
    })
}

/// Parse a SeisComP `.cfg` file (supporting `include` relative to its directory) into a TOML table.
pub fn parse_cfg_file(
    path: &Path,
    warnings: &mut Vec<ImportWarning>,
) -> Result<toml::Table, ImportError> {
    let mut symbols: Vec<(String, toml::Value, usize)> = Vec::new();
    let mut visited = BTreeSet::new();
    parse_cfg_recursive(path, &[], &mut visited, &mut symbols, warnings)?;
    Ok(symbols_to_toml_table(path, symbols, warnings))
}

/// Parse an in-memory SeisComP `.cfg` snippet into a TOML table and warnings.
pub fn parse_cfg_str(
    content: &str,
    source_path: &Path,
) -> Result<(toml::Table, Vec<ImportWarning>), ImportError> {
    let mut warnings = Vec::new();
    let mut symbols = Vec::new();
    let mut visited = BTreeSet::new();
    parse_cfg_content(
        content,
        source_path,
        &[],
        &mut visited,
        &mut symbols,
        &mut warnings,
    )?;
    let table = symbols_to_toml_table(source_path, symbols, &mut warnings);
    Ok((table, warnings))
}

fn parse_cfg_recursive(
    path: &Path,
    initial_ns: &[String],
    visited: &mut BTreeSet<PathBuf>,
    symbols: &mut Vec<(String, toml::Value, usize)>,
    warnings: &mut Vec<ImportWarning>,
) -> Result<(), ImportError> {
    let canonical = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    if !visited.insert(canonical) {
        return Ok(());
    }
    let content = fs::read_to_string(path).map_err(|source| ImportError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    parse_cfg_content(&content, path, initial_ns, visited, symbols, warnings)
}

fn parse_cfg_content(
    content: &str,
    path: &Path,
    initial_ns: &[String],
    visited: &mut BTreeSet<PathBuf>,
    symbols: &mut Vec<(String, toml::Value, usize)>,
    warnings: &mut Vec<ImportWarning>,
) -> Result<(), ImportError> {
    let logical_lines = collect_logical_lines(content, path)?;
    let mut ns_stack: Vec<Vec<String>> = if initial_ns.is_empty() {
        Vec::new()
    } else {
        vec![initial_ns.to_vec()]
    };

    for (line_no, line) in logical_lines {
        parse_logical_line(
            &line,
            line_no,
            path,
            &mut ns_stack,
            visited,
            symbols,
            warnings,
        )?;
    }

    if !ns_stack.is_empty() && ns_stack.len() > usize::from(!initial_ns.is_empty()) {
        return Err(ImportError::CfgParse {
            path: path.to_path_buf(),
            line: content.lines().count().max(1),
            message: "unclosed namespace block '{'".to_string(),
        });
    }

    Ok(())
}

/// Strip `#` comments outside quotes/escapes and join `\` line continuations.
fn collect_logical_lines(content: &str, path: &Path) -> Result<Vec<(usize, String)>, ImportError> {
    let mut out = Vec::new();
    let mut acc = String::new();
    let mut start_line = 1usize;
    let mut in_quotes = false;
    let mut in_continuation = false;

    for (idx, raw_line) in content.lines().enumerate() {
        let line_no = idx + 1;
        let trimmed = raw_line.trim();

        if !in_continuation {
            start_line = line_no;
        }

        if trimmed.is_empty() && !in_continuation {
            continue;
        }

        let mut continued = false;
        let mut chars = trimmed.chars().peekable();
        while let Some(ch) = chars.next() {
            if in_quotes {
                if ch == '\\' {
                    match chars.peek().copied() {
                        Some('"') => {
                            acc.push('\\');
                            acc.push('"');
                            chars.next();
                        }
                        Some('\\') => {
                            acc.push('\\');
                            acc.push('\\');
                            chars.next();
                        }
                        None => {
                            continued = true;
                        }
                        Some(_) => {
                            acc.push('\\');
                        }
                    }
                } else if ch == '"' {
                    in_quotes = false;
                    acc.push('"');
                } else {
                    acc.push(ch);
                }
            } else if ch == '\\' {
                match chars.next() {
                    Some(next) => {
                        acc.push('\\');
                        acc.push(next);
                    }
                    None => {
                        continued = true;
                    }
                }
            } else if ch == '"' {
                in_quotes = true;
                acc.push('"');
            } else if ch == '#' {
                break;
            } else {
                acc.push(ch);
            }
        }

        if continued {
            in_continuation = true;
            continue;
        }

        in_continuation = false;
        if in_quotes {
            return Err(ImportError::CfgParse {
                path: path.to_path_buf(),
                line: start_line,
                message: "unterminated '\"' string literal".to_string(),
            });
        }

        let final_line = acc.trim();
        if !final_line.is_empty() {
            out.push((start_line, final_line.to_string()));
        }
        acc.clear();
    }

    if in_quotes {
        return Err(ImportError::CfgParse {
            path: path.to_path_buf(),
            line: start_line,
            message: "unterminated '\"' string literal".to_string(),
        });
    }

    let final_line = acc.trim();
    if !final_line.is_empty() {
        out.push((start_line, final_line.to_string()));
    }

    Ok(out)
}

fn parse_logical_line(
    line: &str,
    line_no: usize,
    path: &Path,
    ns_stack: &mut Vec<Vec<String>>,
    visited: &mut BTreeSet<PathBuf>,
    symbols: &mut Vec<(String, toml::Value, usize)>,
    warnings: &mut Vec<ImportWarning>,
) -> Result<(), ImportError> {
    let bytes = line.as_bytes();
    let mut pos = 0usize;

    while pos < bytes.len() {
        while pos < bytes.len() && bytes[pos].is_ascii_whitespace() {
            pos += 1;
        }
        if pos >= bytes.len() {
            break;
        }

        if bytes[pos] == b'}' {
            if ns_stack.pop().is_none() {
                return Err(ImportError::CfgParse {
                    path: path.to_path_buf(),
                    line: line_no,
                    message: "unexpected closing brace '}'".to_string(),
                });
            }
            pos += 1;
            continue;
        }

        let (lhs, after_lhs) = read_lhs_token(line, pos);
        if lhs.is_empty() {
            return Err(ImportError::CfgParse {
                path: path.to_path_buf(),
                line: line_no,
                message: format!("unexpected token near '{}'", &line[pos..]),
            });
        }
        pos = after_lhs;

        while pos < bytes.len() && bytes[pos].is_ascii_whitespace() {
            pos += 1;
        }

        if lhs == "include" && !starts_with_op(&line[pos..]) {
            let (raw_rval, next_pos) = read_rvalue_slice(line, pos, !ns_stack.is_empty());
            pos = next_pos;
            let parsed = parse_rvalue(raw_rval.trim(), path, line_no)?;
            if let Some(first) = parsed.items.first() {
                handle_include(
                    &first.text,
                    path,
                    line_no,
                    ns_stack,
                    visited,
                    symbols,
                    warnings,
                )?;
            }
            continue;
        }

        if lhs == "del" && !starts_with_op(&line[pos..]) {
            let (raw_rval, next_pos) = read_rvalue_slice(line, pos, !ns_stack.is_empty());
            pos = next_pos;
            let parsed = parse_rvalue(raw_rval.trim(), path, line_no)?;
            let prefix = flatten_ns_prefix(ns_stack);
            for item in parsed.items {
                let target = if prefix.is_empty() {
                    item.text
                } else {
                    format!("{prefix}.{}", item.text)
                };
                symbols.retain(|(k, _, _)| k != &target);
            }
            continue;
        }

        if pos < bytes.len() && bytes[pos] == b'{' {
            let segments: Vec<String> = lhs
                .split('.')
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect();
            if segments.is_empty() {
                return Err(ImportError::CfgParse {
                    path: path.to_path_buf(),
                    line: line_no,
                    message: "empty namespace name before '{'".to_string(),
                });
            }
            ns_stack.push(segments);
            pos += 1;
            continue;
        }

        if pos < bytes.len() && bytes[pos] == b'=' {
            pos += 1;
            let (raw_rval, next_pos) = read_rvalue_slice(line, pos, !ns_stack.is_empty());
            pos = next_pos;

            let prefix = flatten_ns_prefix(ns_stack);
            let full_key = if prefix.is_empty() {
                lhs
            } else {
                format!("{prefix}.{lhs}")
            };

            let trimmed_rval = raw_rval.trim();
            if trimmed_rval.is_empty() {
                warnings.push(ImportWarning {
                    source: path.to_path_buf(),
                    line: Some(line_no),
                    key: Some(full_key),
                    message: "empty value in assignment; skipped".to_string(),
                });
                continue;
            }

            let parsed = parse_rvalue(trimmed_rval, path, line_no)?;
            let value = parsed.into_toml_value();
            collect_legacy_warnings(path, line_no, &full_key, &value, warnings);
            upsert_symbol(symbols, full_key, value, line_no);
            continue;
        }

        return Err(ImportError::CfgParse {
            path: path.to_path_buf(),
            line: line_no,
            message: format!("expected '=' or '{{' after '{lhs}'"),
        });
    }

    Ok(())
}

fn starts_with_op(rest: &str) -> bool {
    rest.starts_with('=') || rest.starts_with('{')
}

fn flatten_ns_prefix(ns_stack: &[Vec<String>]) -> String {
    ns_stack
        .iter()
        .flat_map(|group| group.iter().map(String::as_str))
        .collect::<Vec<_>>()
        .join(".")
}

fn read_lhs_token(line: &str, start: usize) -> (String, usize) {
    let mut token = String::new();
    let mut escaped = false;
    let mut end = start;

    for (offset, ch) in line[start..].char_indices() {
        if escaped {
            token.push(ch);
            escaped = false;
            end = start + offset + ch.len_utf8();
            continue;
        }
        if ch == '\\' {
            escaped = true;
            end = start + offset + 1;
            continue;
        }
        if ch.is_ascii_whitespace() || ch == '=' || ch == '{' || ch == '}' {
            break;
        }
        token.push(ch);
        end = start + offset + ch.len_utf8();
    }

    (token, end)
}

fn read_rvalue_slice(line: &str, start: usize, inside_ns: bool) -> (&str, usize) {
    let mut in_quotes = false;
    let mut escaped = false;
    let mut var_brace_depth = 0usize;
    let mut iter = line[start..].char_indices().peekable();

    while let Some((offset, ch)) = iter.next() {
        if escaped {
            escaped = false;
            continue;
        }
        if in_quotes {
            if ch == '\\' {
                if matches!(iter.peek(), Some((_, '"' | '\\'))) {
                    iter.next();
                }
            } else if ch == '"' {
                in_quotes = false;
            }
            continue;
        }

        match ch {
            '\\' => {
                escaped = true;
            }
            '"' => {
                in_quotes = true;
            }
            '$' => {
                if let Some((_, '{')) = iter.peek().copied() {
                    iter.next();
                    var_brace_depth += 1;
                }
            }
            '}' => {
                if var_brace_depth > 0 {
                    var_brace_depth -= 1;
                } else if inside_ns {
                    let end = start + offset;
                    return (&line[start..end], end);
                }
            }
            _ => {}
        }
    }

    (&line[start..], line.len())
}

fn handle_include(
    target: &str,
    current_path: &Path,
    line_no: usize,
    ns_stack: &[Vec<String>],
    visited: &mut BTreeSet<PathBuf>,
    symbols: &mut Vec<(String, toml::Value, usize)>,
    warnings: &mut Vec<ImportWarning>,
) -> Result<(), ImportError> {
    let resolved = if Path::new(target).is_absolute() {
        PathBuf::from(target)
    } else if let Some(parent) = current_path.parent() {
        parent.join(target)
    } else {
        PathBuf::from(target)
    };

    if !resolved.is_file() {
        warnings.push(ImportWarning {
            source: current_path.to_path_buf(),
            line: Some(line_no),
            key: None,
            message: format!("included file '{}' not found; skipped", resolved.display()),
        });
        return Ok(());
    }

    let inherited_ns: Vec<String> = ns_stack.iter().flat_map(|g| g.iter().cloned()).collect();
    parse_cfg_recursive(&resolved, &inherited_ns, visited, symbols, warnings)
}

fn upsert_symbol(
    symbols: &mut Vec<(String, toml::Value, usize)>,
    key: String,
    value: toml::Value,
    line_no: usize,
) {
    if let Some(existing) = symbols.iter_mut().find(|(k, _, _)| k == &key) {
        existing.1 = value;
        existing.2 = line_no;
    } else {
        symbols.push((key, value, line_no));
    }
}

struct RValueItem {
    text: String,
    quoted_or_escaped: bool,
}

struct ParsedRValue {
    items: Vec<RValueItem>,
    is_list: bool,
}

impl ParsedRValue {
    fn into_toml_value(mut self) -> toml::Value {
        if self.is_list {
            toml::Value::Array(self.items.into_iter().map(item_to_toml_value).collect())
        } else if let Some(single) = self.items.pop() {
            item_to_toml_value(single)
        } else {
            toml::Value::String(String::new())
        }
    }
}

fn parse_rvalue(raw: &str, path: &Path, line_no: usize) -> Result<ParsedRValue, ImportError> {
    let mut items = Vec::new();
    let mut current = String::new();
    let mut current_quoted_or_escaped = false;
    let mut in_quotes = false;
    let mut is_list = false;
    let mut has_content = false;
    let mut chars = raw.chars().peekable();

    while let Some(ch) = chars.next() {
        if in_quotes {
            if ch == '\\' {
                match chars.peek().copied() {
                    Some('"') => {
                        current.push('"');
                        chars.next();
                    }
                    Some('\\') => {
                        current.push('\\');
                        chars.next();
                    }
                    _ => current.push('\\'),
                }
            } else if ch == '"' {
                in_quotes = false;
            } else {
                current.push(ch);
            }
            continue;
        }

        match ch {
            '\\' => {
                current_quoted_or_escaped = true;
                has_content = true;
                match chars.next() {
                    Some('n') => current.push('\n'),
                    Some('t') => current.push('\t'),
                    Some(other) => current.push(other),
                    None => {
                        return Err(ImportError::CfgParse {
                            path: path.to_path_buf(),
                            line: line_no,
                            message: "dangling escape '\\' in value".to_string(),
                        });
                    }
                }
            }
            '"' => {
                in_quotes = true;
                current_quoted_or_escaped = true;
                has_content = true;
            }
            ',' => {
                if !has_content {
                    return Err(ImportError::CfgParse {
                        path: path.to_path_buf(),
                        line: line_no,
                        message: "empty element before ',' in list".to_string(),
                    });
                }
                items.push(RValueItem {
                    text: std::mem::take(&mut current),
                    quoted_or_escaped: current_quoted_or_escaped,
                });
                current_quoted_or_escaped = false;
                has_content = false;
                is_list = true;
            }
            c if c.is_ascii_whitespace() => {}
            other => {
                current.push(other);
                has_content = true;
            }
        }
    }

    if in_quotes {
        return Err(ImportError::CfgParse {
            path: path.to_path_buf(),
            line: line_no,
            message: "unterminated '\"' in value".to_string(),
        });
    }

    if is_list && !has_content {
        return Err(ImportError::CfgParse {
            path: path.to_path_buf(),
            line: line_no,
            message: "trailing ',' in list".to_string(),
        });
    }

    if has_content {
        items.push(RValueItem {
            text: current,
            quoted_or_escaped: current_quoted_or_escaped,
        });
    }

    Ok(ParsedRValue { items, is_list })
}

fn item_to_toml_value(item: RValueItem) -> toml::Value {
    if item.quoted_or_escaped {
        return toml::Value::String(item.text);
    }

    if item.text.eq_ignore_ascii_case("true") {
        return toml::Value::Boolean(true);
    }
    if item.text.eq_ignore_ascii_case("false") {
        return toml::Value::Boolean(false);
    }
    if let Some(int_val) = parse_clean_i64(&item.text) {
        return toml::Value::Integer(int_val);
    }
    if let Some(float_val) = parse_clean_f64(&item.text) {
        return toml::Value::Float(float_val);
    }

    toml::Value::String(item.text)
}

fn parse_clean_i64(s: &str) -> Option<i64> {
    let digits = s
        .strip_prefix('-')
        .or_else(|| s.strip_prefix('+'))
        .unwrap_or(s);
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    // Preserve leading-zero codes such as location code `00` or `01` as strings.
    if digits.len() > 1 && digits.starts_with('0') {
        return None;
    }
    s.parse::<i64>().ok()
}

fn parse_clean_f64(s: &str) -> Option<f64> {
    if !s.contains('.') && !s.contains('e') && !s.contains('E') {
        return None;
    }
    let unsigned = s
        .strip_prefix('-')
        .or_else(|| s.strip_prefix('+'))
        .unwrap_or(s);
    if !unsigned.bytes().next().is_some_and(|b| b.is_ascii_digit()) {
        return None;
    }
    let int_part = unsigned.split(['.', 'e', 'E']).next().unwrap_or(unsigned);
    if int_part.len() > 1 && int_part.starts_with('0') {
        return None;
    }
    s.parse::<f64>().ok().filter(|v| v.is_finite())
}

fn symbols_to_toml_table(
    path: &Path,
    symbols: Vec<(String, toml::Value, usize)>,
    warnings: &mut Vec<ImportWarning>,
) -> toml::Table {
    let mut root = toml::Table::new();
    for (key, value, line_no) in symbols {
        insert_dotted_symbol(&mut root, &key, value, line_no, path, warnings);
    }
    root
}

fn insert_dotted_symbol(
    root: &mut toml::Table,
    key: &str,
    value: toml::Value,
    line_no: usize,
    path: &Path,
    warnings: &mut Vec<ImportWarning>,
) {
    let segments: Vec<&str> = key.split('.').filter(|s| !s.is_empty()).collect();
    let Some((leaf, parents)) = segments.split_last() else {
        return;
    };

    let mut cursor = root;
    for segment in parents {
        if cursor
            .get(*segment)
            .is_some_and(|existing| !existing.is_table())
        {
            warnings.push(ImportWarning {
                source: path.to_path_buf(),
                line: Some(line_no),
                key: Some(key.to_string()),
                message: format!(
                    "key '{key}' conflicts with existing non-table value at '{segment}'; skipped"
                ),
            });
            return;
        }
        if !cursor.contains_key(*segment) {
            cursor.insert(
                (*segment).to_string(),
                toml::Value::Table(toml::Table::new()),
            );
        }
        let Some(toml::Value::Table(next)) = cursor.get_mut(*segment) else {
            return;
        };
        cursor = next;
    }

    if cursor.get(*leaf).is_some_and(toml::Value::is_table) {
        warnings.push(ImportWarning {
            source: path.to_path_buf(),
            line: Some(line_no),
            key: Some(key.to_string()),
            message: "scalar key conflicts with existing sub-table; skipped".to_string(),
        });
        return;
    }
    cursor.insert((*leaf).to_string(), value);
}

fn collect_legacy_warnings(
    path: &Path,
    line_no: usize,
    key: &str,
    value: &toml::Value,
    warnings: &mut Vec<ImportWarning>,
) {
    if key == "plugins" {
        warnings.push(ImportWarning {
            source: path.to_path_buf(),
            line: Some(line_no),
            key: Some(key.to_string()),
            message: format!(
                "legacy C++ .so 'plugins' setting ({value}) is not binary-compatible with CrustComP; review and install equivalent CrustComP Plugins/Drivers"
            ),
        });
    }

    if is_database_or_secret_key(key) {
        warnings.push(ImportWarning {
            source: path.to_path_buf(),
            line: Some(line_no),
            key: Some(key.to_string()),
            message: "legacy database/credential option imported; review and migrate secrets or DB URIs before production use".to_string(),
        });
    }

    let mut string_values = Vec::new();
    collect_strings(value, &mut string_values);

    for s in &string_values {
        let refs = find_variable_refs(s);
        if !refs.is_empty() {
            warnings.push(ImportWarning {
                source: path.to_path_buf(),
                line: Some(line_no),
                key: Some(key.to_string()),
                message: format!(
                    "contains unresolved SeisComP variable/macro reference(s) {} that need manual review",
                    refs.join(", ")
                ),
            });
        }

        if !is_database_or_secret_key(key) && has_uri_credentials_or_db_scheme(s) {
            warnings.push(ImportWarning {
                source: path.to_path_buf(),
                line: Some(line_no),
                key: Some(key.to_string()),
                message: "contains legacy database/messaging URI or embedded credentials; review before use".to_string(),
            });
        }
    }
}

fn is_database_or_secret_key(key: &str) -> bool {
    let lower = key.to_ascii_lowercase();
    lower == "database"
        || lower.starts_with("database.")
        || lower.starts_with("db.")
        || lower.ends_with(".password")
        || lower.ends_with(".passwd")
        || lower.ends_with(".secret")
        || lower == "password"
        || lower == "passwd"
}

fn has_uri_credentials_or_db_scheme(s: &str) -> bool {
    let lower = s.to_ascii_lowercase();
    const LEGACY_SCHEMES: &[&str] = &[
        "mysql://",
        "postgresql://",
        "postgres://",
        "sqlite3://",
        "scmp://",
        "scmps://",
    ];
    if LEGACY_SCHEMES.iter().any(|scheme| lower.contains(scheme)) {
        return true;
    }
    s.split_once('@')
        .is_some_and(|(before_at, _)| before_at.contains(':') && !before_at.contains(' '))
}

fn collect_strings<'a>(val: &'a toml::Value, out: &mut Vec<&'a str>) {
    match val {
        toml::Value::String(s) => out.push(s.as_str()),
        toml::Value::Array(arr) => {
            for item in arr {
                collect_strings(item, out);
            }
        }
        _ => {}
    }
}

fn find_variable_refs(s: &str) -> Vec<String> {
    let mut found = Vec::new();
    let mut i = 0usize;

    while i < s.len() {
        let rest = &s[i..];
        if let Some(rel_end) = rest.strip_prefix("${").and_then(|inner| inner.find('}')) {
            let end = i + 2 + rel_end + 1;
            found.push(s[i..end].to_string());
            i = end;
            continue;
        }
        if let Some(rel_end) = rest.strip_prefix('@').and_then(|inner| inner.find('@')) {
            let candidate = &rest[1..1 + rel_end];
            if is_macro_name(candidate) {
                let end = i + 1 + rel_end + 1;
                found.push(s[i..end].to_string());
                i = end;
                continue;
            }
        }
        let step = rest.chars().next().map_or(1, char::len_utf8);
        i += step;
    }

    found
}

fn is_macro_name(candidate: &str) -> bool {
    !candidate.is_empty()
        && candidate
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_')
        && candidate
            .bytes()
            .next()
            .is_some_and(|b| b.is_ascii_alphabetic() || b == b'_')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_cfg_syntax_comments_continuations_namespaces_lists_and_types() {
        let raw = r#"
# Full line comment
agencyID = GFZ # inline comment
quoted_hash = "A # B"
escaped_hash = A\#B
multi = "Hello "\
        "World"
ns {
    flag = true
    off = FALSE
    count = 42
    neg = -7
    ratio = 1.25
    locid = "00"
    locid_unquoted_zero_pad = 01
    items = 1, 2.5, true, "a, b", foo\,bar
}
single_ns { nested { k = "v" } }
"#;
        let path = Path::new("test.cfg");
        let (tbl, warnings) = parse_cfg_str(raw, path).expect("parse_cfg_str");
        assert!(warnings.is_empty(), "unexpected warnings: {warnings:?}");

        assert_eq!(tbl["agencyID"], toml::Value::String("GFZ".to_string()));
        assert_eq!(tbl["quoted_hash"], toml::Value::String("A # B".to_string()));
        assert_eq!(tbl["escaped_hash"], toml::Value::String("A#B".to_string()));
        assert_eq!(tbl["multi"], toml::Value::String("Hello World".to_string()));

        let ns = tbl["ns"].as_table().expect("ns table");
        assert_eq!(ns["flag"], toml::Value::Boolean(true));
        assert_eq!(ns["off"], toml::Value::Boolean(false));
        assert_eq!(ns["count"], toml::Value::Integer(42));
        assert_eq!(ns["neg"], toml::Value::Integer(-7));
        assert_eq!(ns["ratio"], toml::Value::Float(1.25));
        assert_eq!(ns["locid"], toml::Value::String("00".to_string()));
        assert_eq!(
            ns["locid_unquoted_zero_pad"],
            toml::Value::String("01".to_string())
        );
        assert_eq!(
            ns["items"],
            toml::Value::Array(vec![
                toml::Value::Integer(1),
                toml::Value::Float(2.5),
                toml::Value::Boolean(true),
                toml::Value::String("a, b".to_string()),
                toml::Value::String("foo,bar".to_string()),
            ])
        );

        assert_eq!(
            tbl["single_ns"]["nested"]["k"],
            toml::Value::String("v".to_string())
        );
    }

    #[test]
    fn collects_warnings_for_legacy_options_and_references() {
        let raw = r#"
plugins = ${plugins}, dbmysql, hypo71
database.type = mysql
database.parameters = sysop:pass@localhost/seiscomp
autoloc.stationConfig = @DATADIR@/autoloc/station.conf
"#;
        let (tbl, warnings) = parse_cfg_str(raw, Path::new("global.cfg")).expect("parse");
        assert!(tbl.contains_key("plugins"));
        assert!(
            warnings
                .iter()
                .any(|w| w.key.as_deref() == Some("plugins") && w.message.contains(".so"))
        );
        assert!(warnings.iter().any(|w| w.message.contains("${plugins}")));
        assert!(
            warnings
                .iter()
                .any(|w| w.key.as_deref() == Some("database.parameters"))
        );
        assert!(warnings.iter().any(|w| w.message.contains("@DATADIR@")));
    }

    #[test]
    fn supports_later_override_and_del_operator() {
        let raw = r#"
a = 1
a = 2
b = 3
del b
"#;
        let (tbl, _) = parse_cfg_str(raw, Path::new("override.cfg")).expect("parse");
        assert_eq!(tbl["a"], toml::Value::Integer(2));
        assert!(!tbl.contains_key("b"));
    }

    #[test]
    fn import_seiscomp_round_trips_through_resolve_config_and_copies_inventory() {
        use crate::resolve::{ResolveRequest, resolve_config};
        use tempfile::TempDir;

        let temp = TempDir::new().expect("tempdir");
        let sc_root = temp.path().join("seiscomp");
        let crust_dir = temp.path().join("crust");

        fs::create_dir_all(sc_root.join("etc/includes")).expect("mkdir includes");
        fs::create_dir_all(sc_root.join("etc/key/global")).expect("mkdir key global");
        fs::create_dir_all(sc_root.join("etc/key/scautopick")).expect("mkdir key scautopick");
        fs::create_dir_all(sc_root.join("etc/inventory")).expect("mkdir inventory");

        fs::write(
            sc_root.join("etc/includes/included.cfg"),
            "logging.level = debug\n",
        )
        .expect("write included.cfg");
        fs::write(
            sc_root.join("etc/global.cfg"),
            "include includes/included.cfg\nagencyID = GFZ\n",
        )
        .expect("write global.cfg");
        fs::write(
            sc_root.join("etc/scautopick.cfg"),
            "thresholds.minSNR = 4.0\n",
        )
        .expect("write scautopick.cfg");
        fs::write(
            sc_root.join("etc/key/station_GE_MORC"),
            "global:BH\nscautopick:default\n",
        )
        .expect("write station index");
        fs::write(
            sc_root.join("etc/key/global/profile_BH"),
            "detecStream = BH\ndetecLocid = \"00\"\n",
        )
        .expect("write global profile");
        fs::write(
            sc_root.join("etc/key/scautopick/profile_default"),
            "trigOn = 3\n",
        )
        .expect("write scautopick profile");
        fs::write(
            sc_root.join("etc/inventory/ge.xml"),
            "<seiscomp version=\"0.12\"/>",
        )
        .expect("write inventory");

        let crust_root = CrustRoot::from_path(&crust_dir).expect("crust root");
        let report = import_seiscomp(&sc_root, &crust_root).expect("import_seiscomp");
        assert!(report.global_config_imported);
        assert_eq!(report.plugin_configs, vec!["scautopick"]);
        assert_eq!(report.stations.len(), 1);
        assert_eq!(report.inventory_files, vec![PathBuf::from("ge.xml")]);
        assert!(crust_root.inventory_dir().join("ge.xml").is_file());

        let station = StationId::parse("GE.MORC").expect("station");
        let resolved = resolve_config(
            &crust_root,
            &ResolveRequest::new("scautopick").with_station(Some(station)),
        )
        .expect("resolve_config");
        let tbl = resolved.as_value().as_table().expect("table");
        assert_eq!(tbl["agencyID"], toml::Value::String("GFZ".to_string()));
        assert_eq!(
            tbl["logging"]["level"],
            toml::Value::String("debug".to_string())
        );
        assert_eq!(tbl["thresholds"]["minSNR"], toml::Value::Float(4.0));
        assert_eq!(tbl["detecStream"], toml::Value::String("BH".to_string()));
        assert_eq!(tbl["detecLocid"], toml::Value::String("00".to_string()));
        assert_eq!(tbl["trigOn"], toml::Value::Integer(3));
    }
}
