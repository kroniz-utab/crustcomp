use std::fs;
use std::io::ErrorKind;
use std::path::Path;

use serde::de::DeserializeOwned;

use crate::error::ConfigError;
use crate::merge::{CliOverride, apply_override, deep_merge};
use crate::root::{CrustRoot, StationId, validate_segment};

/// Inputs for resolving the 6-layer TOML configuration for a Plugin.
#[derive(Debug, Clone)]
pub struct ResolveRequest {
    /// Target Plugin name (determines `plugins/<plugin>/defaults.toml`, `etc/plugins/<plugin>.toml`,
    /// and `[plugins.<plugin>]` overrides in profiles/station bindings).
    pub plugin: String,
    /// Optional seismic station (`NET.STA`) enabling Binding Profile and Station Binding layers.
    pub station: Option<StationId>,
    /// Layer 6 CLI overrides (`--set key=value`).
    pub overrides: Vec<CliOverride>,
}

impl ResolveRequest {
    /// Create a resolution request for `plugin`.
    pub fn new(plugin: impl Into<String>) -> Self {
        Self {
            plugin: plugin.into(),
            station: None,
            overrides: Vec::new(),
        }
    }

    /// Attach an optional `StationId` for Layer 4 (Binding Profiles) and Layer 5 (Station Binding).
    pub fn with_station(mut self, station: Option<StationId>) -> Self {
        self.station = station;
        self
    }

    /// Attach Layer 6 CLI overrides.
    pub fn with_overrides(mut self, overrides: Vec<CliOverride>) -> Self {
        self.overrides = overrides;
        self
    }
}

/// Resolved 6-layer TOML configuration and preserved station `tags`.
#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedConfig {
    value: toml::Value,
    tags: Vec<String>,
}

impl ResolvedConfig {
    /// Borrow the resolved configuration as a `toml::Value` (always a `Table`).
    pub fn as_value(&self) -> &toml::Value {
        &self.value
    }

    /// Generic station `tags` metadata preserved from the resolved configuration.
    pub fn tags(&self) -> &[String] {
        &self.tags
    }

    /// Deserialize the resolved configuration into a typed struct `T`.
    pub fn deserialize<T: DeserializeOwned>(&self) -> Result<T, ConfigError> {
        Ok(self.value.clone().try_into()?)
    }

    /// Render the resolved configuration as pretty-printed TOML.
    pub fn to_toml_string(&self) -> Result<String, ConfigError> {
        Ok(toml::to_string_pretty(&self.value)?)
    }

    /// Render the resolved configuration as pretty-printed JSON.
    pub fn to_json_string(&self) -> Result<String, ConfigError> {
        Ok(serde_json::to_string_pretty(&self.value)?)
    }
}

/// Resolve configuration across all 6 CrustComP layers in strict ascending precedence:
///
/// 1. `plugins/<plugin>/defaults.toml`
/// 2. `etc/global.toml`
/// 3. `etc/plugins/<plugin>.toml`
/// 4. Referenced `Binding Profile`s (`etc/bindings/profiles/<profile>.toml`, in order)
/// 5. `Station Binding` (`etc/bindings/stations/<NET>_<STA>.toml`)
/// 6. CLI overrides (`--set key=value`)
pub fn resolve_config(
    root: &CrustRoot,
    req: &ResolveRequest,
) -> Result<ResolvedConfig, ConfigError> {
    validate_segment("plugin", &req.plugin)?;

    let mut merged = toml::Table::new();

    // Layer 1: plugins/<plugin>/defaults.toml
    if let Some(layer1) = read_optional_table(&root.plugin_defaults_path(&req.plugin))? {
        deep_merge(&mut merged, layer1);
    }

    // Layer 2: etc/global.toml
    if let Some(layer2) = read_optional_table(&root.global_config_path())? {
        deep_merge(&mut merged, layer2);
    }

    // Layer 3: etc/plugins/<plugin>.toml
    if let Some(layer3) = read_optional_table(&root.plugin_override_path(&req.plugin))? {
        deep_merge(&mut merged, layer3);
    }

    // Layers 4 & 5: Referenced Binding Profiles -> Station Binding
    if let Some(station) = &req.station {
        let station_path = root.station_binding_path(station);
        if let Some(station_raw) = read_optional_table(&station_path)? {
            let (profile_names, station_layer) =
                extract_binding_layer(station_raw, &req.plugin, &station_path)?;

            for profile_name in profile_names {
                validate_segment("profile", &profile_name)?;
                let profile_path = root.profile_path(&profile_name);
                let Some(profile_raw) = read_optional_table(&profile_path)? else {
                    return Err(ConfigError::MissingProfile {
                        profile: profile_name,
                        path: profile_path,
                    });
                };
                let (nested_profiles, profile_layer) =
                    extract_binding_layer(profile_raw, &req.plugin, &profile_path)?;
                if !nested_profiles.is_empty() {
                    return Err(ConfigError::InvalidBindingField {
                        path: profile_path,
                        field: "profiles",
                        reason: "nested 'profiles' inside a Binding Profile are not supported"
                            .to_string(),
                    });
                }
                deep_merge(&mut merged, profile_layer);
            }

            deep_merge(&mut merged, station_layer);
        }
    }

    // Layer 6: CLI overrides
    for item in &req.overrides {
        apply_override(&mut merged, item)?;
    }

    let tags = extract_resolved_tags(&merged);
    Ok(ResolvedConfig {
        value: toml::Value::Table(merged),
        tags,
    })
}

fn read_optional_table(path: &Path) -> Result<Option<toml::Table>, ConfigError> {
    let contents = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(None),
        Err(source) => {
            return Err(ConfigError::Io {
                path: path.to_path_buf(),
                source,
            });
        }
    };

    let table =
        toml::from_str::<toml::Table>(&contents).map_err(|source| ConfigError::TomlParse {
            path: path.to_path_buf(),
            source,
        })?;
    Ok(Some(table))
}

fn extract_binding_layer(
    mut raw: toml::Table,
    plugin: &str,
    path: &Path,
) -> Result<(Vec<String>, toml::Table), ConfigError> {
    let profiles = match raw.remove("profiles") {
        Some(val) => parse_string_array(val, "profiles", path)?,
        None => Vec::new(),
    };

    if let Some(tags_val) = raw.get("tags") {
        parse_string_array(tags_val.clone(), "tags", path)?;
    }

    let plugin_override = match raw.remove("plugins") {
        Some(toml::Value::Table(mut plugins_tbl)) => match plugins_tbl.remove(plugin) {
            Some(toml::Value::Table(tbl)) => Some(tbl),
            Some(_) => {
                return Err(ConfigError::InvalidBindingField {
                    path: path.to_path_buf(),
                    field: "plugins",
                    reason: format!("plugins.{plugin} must be a TOML table"),
                });
            }
            None => None,
        },
        Some(_) => {
            return Err(ConfigError::InvalidBindingField {
                path: path.to_path_buf(),
                field: "plugins",
                reason: "'plugins' must be a TOML table".to_string(),
            });
        }
        None => None,
    };

    if let Some(plugin_tbl) = plugin_override {
        deep_merge(&mut raw, plugin_tbl);
    }

    Ok((profiles, raw))
}

fn parse_string_array(
    val: toml::Value,
    field: &'static str,
    path: &Path,
) -> Result<Vec<String>, ConfigError> {
    let toml::Value::Array(items) = val else {
        return Err(ConfigError::InvalidBindingField {
            path: path.to_path_buf(),
            field,
            reason: "expected an array of strings".to_string(),
        });
    };

    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let toml::Value::String(s) = item else {
            return Err(ConfigError::InvalidBindingField {
                path: path.to_path_buf(),
                field,
                reason: "all array entries must be strings".to_string(),
            });
        };
        out.push(s);
    }
    Ok(out)
}

fn extract_resolved_tags(table: &toml::Table) -> Vec<String> {
    let Some(toml::Value::Array(items)) = table.get("tags") else {
        return Vec::new();
    };
    items
        .iter()
        .filter_map(|v| v.as_str().map(str::to_string))
        .collect()
}

#[cfg(test)]
mod tests {
    use serde::Deserialize;
    use tempfile::TempDir;

    use super::*;
    use crate::root::init_root;

    #[derive(Debug, Deserialize, PartialEq)]
    struct DummyPluginConfig {
        port: u16,
        tags: Vec<String>,
        logging: LoggingConfig,
    }

    #[derive(Debug, Deserialize, PartialEq)]
    struct LoggingConfig {
        level: String,
    }

    #[test]
    fn typed_deserialization_and_tags_accessor_work() {
        let dir = TempDir::new().expect("tempdir");
        let root = CrustRoot::from_path(dir.path()).expect("root");
        init_root(&root).expect("init");

        fs::create_dir_all(root.plugins_dir().join("dummy")).expect("mkdir");
        fs::write(root.plugin_defaults_path("dummy"), "port = 18000\n").expect("write defaults");
        fs::write(
            root.station_binding_path(&StationId::parse("GE.APE").expect("station")),
            "tags = [\"mediterranean\", \"island\"]\n[plugins.dummy]\nport = 18010\n",
        )
        .expect("write station");

        let req = ResolveRequest::new("dummy")
            .with_station(Some(StationId::parse("GE.APE").expect("station")))
            .with_overrides(vec![
                CliOverride::parse("logging.level=debug").expect("cli"),
            ]);
        let resolved = resolve_config(&root, &req).expect("resolve");

        assert_eq!(resolved.tags(), &["mediterranean", "island"]);
        let typed: DummyPluginConfig = resolved.deserialize().expect("typed deserialize");
        assert_eq!(
            typed,
            DummyPluginConfig {
                port: 18010,
                tags: vec!["mediterranean".to_string(), "island".to_string()],
                logging: LoggingConfig {
                    level: "debug".to_string(),
                },
            }
        );
    }
}
