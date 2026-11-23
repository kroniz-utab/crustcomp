use std::ffi::OsStr;
use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};

use crate::error::ConfigError;

/// Default minimal `etc/global.toml` written by `init_root` when absent.
const DEFAULT_GLOBAL_TOML: &str = "\
[node]
id = \"default\"

[inventory]
source = \"files\"
read_mode = \"rkyv\"

[logging]
level = \"info\"
";

/// Standard directory tree under `$CRUSTCOMP_ROOT`.
const ROOT_SUBDIRS: &[&str] = &[
    "bin",
    "plugins",
    "etc/plugins",
    "etc/inventory",
    "etc/bindings/profiles",
    "etc/bindings/stations",
    "var/run",
    "var/data",
    "var/cache",
    "var/log",
];

/// Validate a single path-safe identifier (plugin name, profile name, network, or station code).
pub(crate) fn validate_segment(kind: &'static str, value: &str) -> Result<(), ConfigError> {
    if value.is_empty()
        || value == "."
        || value == ".."
        || value.contains('/')
        || value.contains('\\')
        || value.contains('\0')
    {
        return Err(ConfigError::InvalidIdentifier {
            kind,
            value: value.to_string(),
        });
    }
    Ok(())
}

/// Canonical seismic station identifier in `NET.STA` format.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct StationId {
    network: String,
    station: String,
}

impl StationId {
    /// Parse a `NET.STA` station identifier (e.g. `"IU.ANMO"`).
    pub fn parse(raw: &str) -> Result<Self, ConfigError> {
        let Some((network, station)) = raw.split_once('.') else {
            return Err(ConfigError::InvalidStationId(raw.to_string()));
        };
        if station.contains('.')
            || validate_segment("network", network).is_err()
            || validate_segment("station", station).is_err()
        {
            return Err(ConfigError::InvalidStationId(raw.to_string()));
        }
        Ok(Self {
            network: network.to_string(),
            station: station.to_string(),
        })
    }

    /// Network code (`NET`).
    pub fn network(&self) -> &str {
        &self.network
    }

    /// Station code (`STA`).
    pub fn station(&self) -> &str {
        &self.station
    }

    /// File stem (`<NET>_<STA>`) used in `etc/bindings/stations/<NET>_<STA>.toml`.
    pub fn file_stem(&self) -> String {
        format!("{}_{}", self.network, self.station)
    }
}

impl fmt::Display for StationId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}", self.network, self.station)
    }
}

/// Resolved `$CRUSTCOMP_ROOT` directory and its canonical layout paths.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CrustRoot {
    root: PathBuf,
}

impl CrustRoot {
    /// Resolve `$CRUSTCOMP_ROOT` from an explicit path, `CRUSTCOMP_ROOT` env var, or `$HOME/.crustcomp`.
    pub fn resolve(explicit: Option<&Path>) -> Result<Self, ConfigError> {
        let env_root = std::env::var_os("CRUSTCOMP_ROOT");
        let home = std::env::var_os("HOME");
        Self::resolve_from(explicit, env_root.as_deref(), home.as_deref())
    }

    /// Construct a `CrustRoot` directly from an explicit path.
    pub fn from_path(path: impl Into<PathBuf>) -> Result<Self, ConfigError> {
        let path = path.into();
        if path.as_os_str().is_empty() {
            return Err(ConfigError::InvalidRootPath);
        }
        Ok(Self { root: path })
    }

    fn resolve_from(
        explicit: Option<&Path>,
        env_root: Option<&OsStr>,
        home: Option<&OsStr>,
    ) -> Result<Self, ConfigError> {
        if let Some(path) = explicit {
            return Self::from_path(path);
        }
        if let Some(val) = env_root
            && !val.is_empty()
        {
            return Ok(Self {
                root: PathBuf::from(val),
            });
        }
        if let Some(val) = home
            && !val.is_empty()
        {
            return Ok(Self {
                root: PathBuf::from(val).join(".crustcomp"),
            });
        }
        Err(ConfigError::MissingHomeDir)
    }

    /// Root directory path.
    pub fn path(&self) -> &Path {
        &self.root
    }

    /// `$CRUSTCOMP_ROOT/bin`.
    pub fn bin_dir(&self) -> PathBuf {
        self.root.join("bin")
    }

    /// `$CRUSTCOMP_ROOT/plugins`.
    pub fn plugins_dir(&self) -> PathBuf {
        self.root.join("plugins")
    }

    /// `$CRUSTCOMP_ROOT/plugins/<plugin>/defaults.toml`.
    pub fn plugin_defaults_path(&self, plugin: &str) -> PathBuf {
        self.plugins_dir().join(plugin).join("defaults.toml")
    }

    /// `$CRUSTCOMP_ROOT/etc`.
    pub fn etc_dir(&self) -> PathBuf {
        self.root.join("etc")
    }

    /// `$CRUSTCOMP_ROOT/etc/global.toml`.
    pub fn global_config_path(&self) -> PathBuf {
        self.etc_dir().join("global.toml")
    }

    /// `$CRUSTCOMP_ROOT/etc/plugins`.
    pub fn etc_plugins_dir(&self) -> PathBuf {
        self.etc_dir().join("plugins")
    }

    /// `$CRUSTCOMP_ROOT/etc/plugins/<plugin>.toml`.
    pub fn plugin_override_path(&self, plugin: &str) -> PathBuf {
        self.etc_plugins_dir().join(format!("{plugin}.toml"))
    }

    /// `$CRUSTCOMP_ROOT/etc/inventory`.
    pub fn inventory_dir(&self) -> PathBuf {
        self.etc_dir().join("inventory")
    }

    /// `$CRUSTCOMP_ROOT/etc/bindings/profiles`.
    pub fn profiles_dir(&self) -> PathBuf {
        self.etc_dir().join("bindings").join("profiles")
    }

    /// `$CRUSTCOMP_ROOT/etc/bindings/profiles/<profile>.toml`.
    pub fn profile_path(&self, profile: &str) -> PathBuf {
        self.profiles_dir().join(format!("{profile}.toml"))
    }

    /// `$CRUSTCOMP_ROOT/etc/bindings/stations`.
    pub fn stations_dir(&self) -> PathBuf {
        self.etc_dir().join("bindings").join("stations")
    }

    /// `$CRUSTCOMP_ROOT/etc/bindings/stations/<NET>_<STA>.toml`.
    pub fn station_binding_path(&self, station: &StationId) -> PathBuf {
        self.stations_dir()
            .join(format!("{}.toml", station.file_stem()))
    }

    /// `$CRUSTCOMP_ROOT/var/run`.
    pub fn var_run_dir(&self) -> PathBuf {
        self.root.join("var").join("run")
    }

    /// `$CRUSTCOMP_ROOT/var/data`.
    pub fn var_data_dir(&self) -> PathBuf {
        self.root.join("var").join("data")
    }

    /// `$CRUSTCOMP_ROOT/var/cache`.
    pub fn var_cache_dir(&self) -> PathBuf {
        self.root.join("var").join("cache")
    }

    /// `$CRUSTCOMP_ROOT/var/log`.
    pub fn var_log_dir(&self) -> PathBuf {
        self.root.join("var").join("log")
    }
}

/// Summary returned by [`init_root`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InitReport {
    /// Initialized `$CRUSTCOMP_ROOT` path.
    pub root: PathBuf,
    /// `true` if `etc/global.toml` was freshly created; `false` if it already existed.
    pub global_config_created: bool,
}

/// Idempotently initialize the standard `$CRUSTCOMP_ROOT` directory tree and default `etc/global.toml`.
///
/// Existing `etc/global.toml` contents are never overwritten.
pub fn init_root(root: &CrustRoot) -> Result<InitReport, ConfigError> {
    for rel in ROOT_SUBDIRS {
        let dir = root.path().join(rel);
        fs::create_dir_all(&dir).map_err(|source| ConfigError::Io {
            path: dir.clone(),
            source,
        })?;
        #[cfg(unix)]
        if *rel == "var/run" {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&dir, fs::Permissions::from_mode(0o700))
                .map_err(|source| ConfigError::Io { path: dir, source })?;
        }
    }

    let global_path = root.global_config_path();
    let global_config_created = match OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&global_path)
    {
        Ok(mut file) => {
            file.write_all(DEFAULT_GLOBAL_TOML.as_bytes())
                .map_err(|source| ConfigError::Io {
                    path: global_path.clone(),
                    source,
                })?;
            true
        }
        Err(err) if err.kind() == ErrorKind::AlreadyExists => false,
        Err(source) => {
            return Err(ConfigError::Io {
                path: global_path,
                source,
            });
        }
    };

    Ok(InitReport {
        root: root.path().to_path_buf(),
        global_config_created,
    })
}

/// Atomically write `bytes` to `path` via a unique temp file in the parent directory,
/// `sync_all()`, and `persist()`.
pub fn write_file_atomic(path: &Path, bytes: &[u8]) -> Result<(), ConfigError> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent).map_err(|source| ConfigError::Io {
            path: parent.to_path_buf(),
            source,
        })?;
    }
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let mut tmp = tempfile::NamedTempFile::new_in(parent).map_err(|source| ConfigError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    tmp.write_all(bytes).map_err(|source| ConfigError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    tmp.as_file().sync_all().map_err(|source| ConfigError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    tmp.persist(path).map_err(|err| ConfigError::Io {
        path: path.to_path_buf(),
        source: err.error,
    })?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_precedence_and_station_id_validation() {
        let explicit = Path::new("/custom/root");
        let resolved = CrustRoot::resolve_from(
            Some(explicit),
            Some(OsStr::new("/env/root")),
            Some(OsStr::new("/home/user")),
        )
        .expect("explicit root");
        assert_eq!(resolved.path(), explicit);

        let from_env = CrustRoot::resolve_from(
            None,
            Some(OsStr::new("/env/root")),
            Some(OsStr::new("/home/u")),
        )
        .expect("env root");
        assert_eq!(from_env.path(), Path::new("/env/root"));

        let from_home =
            CrustRoot::resolve_from(None, Some(OsStr::new("")), Some(OsStr::new("/home/u")))
                .expect("home fallback");
        assert_eq!(from_home.path(), Path::new("/home/u/.crustcomp"));

        assert!(CrustRoot::resolve_from(None, None, None).is_err());

        let sta = StationId::parse("IU.ANMO").expect("valid station");
        assert_eq!(sta.file_stem(), "IU_ANMO");
        assert!(StationId::parse("IUANMO").is_err());
        assert!(StationId::parse("IU.ANMO.00").is_err());
        assert!(StationId::parse("../IU.ANMO").is_err());
    }

    #[cfg(unix)]
    #[test]
    fn init_root_sets_var_run_permissions_to_0700() {
        use std::os::unix::fs::PermissionsExt;

        let tmp = tempfile::TempDir::new().expect("tempdir");
        let root = CrustRoot::from_path(tmp.path()).expect("root");
        init_root(&root).expect("init_root");

        let mode = fs::metadata(root.var_run_dir())
            .expect("stat var/run")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o700, "var/run must be 0o700, got {mode:o}");
    }
}
