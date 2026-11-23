use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use crust_config::CrustRoot;

use crate::error::MarketplaceError;
use crate::manifest::{
    MarketplaceCatalog, MarketplaceKind, RegisteredMarketplace, validate_relative_path,
};

/// Classify a Marketplace `<source>` string into directory, HTTP(S), or Git transport.
pub fn classify_source(raw: &str) -> Result<MarketplaceKind, MarketplaceError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(MarketplaceError::FetchFailed {
            origin: raw.to_string(),
            reason: "marketplace source cannot be empty".to_string(),
        });
    }

    if trimmed.starts_with("git+")
        || trimmed.starts_with("git://")
        || trimmed.starts_with("ssh://")
        || trimmed.ends_with(".git")
    {
        return Ok(MarketplaceKind::Git);
    }

    if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        return Ok(MarketplaceKind::Http);
    }

    let local = strip_file_scheme(trimmed);
    let path = Path::new(local);
    if is_local_git_repo(path) {
        return Ok(MarketplaceKind::Git);
    }

    Ok(MarketplaceKind::Directory)
}

fn strip_file_scheme(raw: &str) -> &str {
    raw.strip_prefix("file://").unwrap_or(raw)
}

fn is_local_git_repo(path: &Path) -> bool {
    path.join(".git").exists() || (path.join("HEAD").is_file() && path.join("objects").is_dir())
}

/// Directory under `$CRUSTCOMP_ROOT/var/cache/marketplaces/<name>` storing synced catalog data.
pub fn marketplace_cache_dir(root: &CrustRoot, name: &str) -> PathBuf {
    root.var_cache_dir().join("marketplaces").join(name)
}

/// Cached `marketplace.toml` path for a registered Marketplace.
pub fn cached_catalog_path(root: &CrustRoot, name: &str) -> PathBuf {
    marketplace_cache_dir(root, name).join("marketplace.toml")
}

/// Fetch and validate `marketplace.toml` from `source` and write it into the local cache.
pub fn sync_marketplace_catalog(
    root: &CrustRoot,
    name: &str,
    source: &str,
    kind: MarketplaceKind,
) -> Result<MarketplaceCatalog, MarketplaceError> {
    let cache_dir = marketplace_cache_dir(root, name);
    fs::create_dir_all(&cache_dir).map_err(|source_err| MarketplaceError::Io {
        path: cache_dir.clone(),
        source: source_err,
    })?;

    let catalog = match kind {
        MarketplaceKind::Directory => {
            let dir = PathBuf::from(strip_file_scheme(source));
            let src_toml = dir.join("marketplace.toml");
            if !src_toml.is_file() {
                return Err(MarketplaceError::FetchFailed {
                    origin: source.to_string(),
                    reason: format!("missing {}", src_toml.display()),
                });
            }
            let raw = fs::read_to_string(&src_toml).map_err(|err| MarketplaceError::Io {
                path: src_toml.clone(),
                source: err,
            })?;
            MarketplaceCatalog::from_toml_str(&src_toml, &raw)?
        }
        MarketplaceKind::Http => {
            let url = format!("{}/marketplace.toml", source.trim_end_matches('/'));
            let bytes = fetch_http_bytes(&url)?;
            let raw = String::from_utf8(bytes).map_err(|err| MarketplaceError::FetchFailed {
                origin: url.clone(),
                reason: format!("marketplace.toml is not valid UTF-8: {err}"),
            })?;
            MarketplaceCatalog::from_toml_str(Path::new(&url), &raw)?
        }
        MarketplaceKind::Git => {
            let repo_dir = cache_dir.join("repo");
            let git_url = source.strip_prefix("git+").unwrap_or(source);
            sync_git_repo(git_url, &repo_dir)?;
            let src_toml = repo_dir.join("marketplace.toml");
            if !src_toml.is_file() {
                return Err(MarketplaceError::FetchFailed {
                    origin: source.to_string(),
                    reason: format!("git repository missing {}", src_toml.display()),
                });
            }
            let raw = fs::read_to_string(&src_toml).map_err(|err| MarketplaceError::Io {
                path: src_toml.clone(),
                source: err,
            })?;
            MarketplaceCatalog::from_toml_str(&src_toml, &raw)?
        }
    };

    let cached_toml = cached_catalog_path(root, name);
    let serialized = catalog.to_toml_string()?;
    write_file_atomic(&cached_toml, serialized.as_bytes())?;
    Ok(catalog)
}

/// Load a previously synced Marketplace catalog from the local cache.
pub fn load_cached_catalog(
    root: &CrustRoot,
    name: &str,
) -> Result<MarketplaceCatalog, MarketplaceError> {
    let path = cached_catalog_path(root, name);
    if !path.is_file() {
        return Err(MarketplaceError::MarketplaceNotFound(name.to_string()));
    }
    let raw = fs::read_to_string(&path).map_err(|source| MarketplaceError::Io {
        path: path.clone(),
        source,
    })?;
    MarketplaceCatalog::from_toml_str(&path, &raw)
}

/// Fetch raw `.tar.zst` bytes for a catalog entry's `archive` field.
pub fn fetch_archive_bytes(
    root: &CrustRoot,
    mkt: &RegisteredMarketplace,
    archive_ref: &str,
) -> Result<Vec<u8>, MarketplaceError> {
    if archive_ref.starts_with("http://") || archive_ref.starts_with("https://") {
        return fetch_http_bytes(archive_ref);
    }

    if let Some(local) = archive_ref.strip_prefix("file://") {
        let path = PathBuf::from(local);
        return fs::read(&path).map_err(|err| MarketplaceError::FetchFailed {
            origin: archive_ref.to_string(),
            reason: err.to_string(),
        });
    }

    let rel = validate_relative_path("archive", archive_ref)?;
    match mkt.kind {
        MarketplaceKind::Directory => {
            let base = PathBuf::from(strip_file_scheme(&mkt.source));
            let path = base.join(&rel);
            fs::read(&path).map_err(|err| MarketplaceError::FetchFailed {
                origin: path.display().to_string(),
                reason: err.to_string(),
            })
        }
        MarketplaceKind::Git => {
            let repo_dir = marketplace_cache_dir(root, &mkt.name).join("repo");
            let path = repo_dir.join(&rel);
            fs::read(&path).map_err(|err| MarketplaceError::FetchFailed {
                origin: path.display().to_string(),
                reason: err.to_string(),
            })
        }
        MarketplaceKind::Http => {
            let rel_slash = rel.to_string_lossy().replace('\\', "/");
            let url = format!("{}/{}", mkt.source.trim_end_matches('/'), rel_slash);
            fetch_http_bytes(&url)
        }
    }
}

fn fetch_http_bytes(url: &str) -> Result<Vec<u8>, MarketplaceError> {
    let output = Command::new("curl")
        .args(["-fsSL", "--connect-timeout", "10", "--max-time", "60", url])
        .output()
        .map_err(|err| MarketplaceError::FetchFailed {
            origin: url.to_string(),
            reason: format!("failed to execute curl: {err}"),
        })?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        return Err(MarketplaceError::FetchFailed {
            origin: url.to_string(),
            reason: if stderr.is_empty() {
                format!("curl exited with status {}", output.status)
            } else {
                stderr
            },
        });
    }
    Ok(output.stdout)
}

fn sync_git_repo(git_url: &str, repo_dir: &Path) -> Result<(), MarketplaceError> {
    if repo_dir.join(".git").exists() {
        let output = Command::new("git")
            .args(["-C"])
            .arg(repo_dir)
            .args(["pull", "--ff-only", "-q"])
            .output()
            .map_err(|err| MarketplaceError::FetchFailed {
                origin: git_url.to_string(),
                reason: format!("failed to execute git pull: {err}"),
            })?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
            return Err(MarketplaceError::FetchFailed {
                origin: git_url.to_string(),
                reason: if stderr.is_empty() {
                    format!("git pull exited with status {}", output.status)
                } else {
                    stderr
                },
            });
        }
        return Ok(());
    }

    if repo_dir.exists() {
        fs::remove_dir_all(repo_dir).map_err(|source| MarketplaceError::Io {
            path: repo_dir.to_path_buf(),
            source,
        })?;
    }
    let output = Command::new("git")
        .args(["clone", "--depth", "1", "-q", git_url])
        .arg(repo_dir)
        .output()
        .map_err(|err| MarketplaceError::FetchFailed {
            origin: git_url.to_string(),
            reason: format!("failed to execute git clone: {err}"),
        })?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        return Err(MarketplaceError::FetchFailed {
            origin: git_url.to_string(),
            reason: if stderr.is_empty() {
                format!("git clone exited with status {}", output.status)
            } else {
                stderr
            },
        });
    }
    Ok(())
}

/// Atomically write `contents` to `dest` via a temporary file in the same directory.
pub fn write_file_atomic(dest: &Path, contents: &[u8]) -> Result<(), MarketplaceError> {
    let parent = dest.parent().ok_or_else(|| MarketplaceError::Io {
        path: dest.to_path_buf(),
        source: std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "destination path has no parent directory",
        ),
    })?;
    fs::create_dir_all(parent).map_err(|source| MarketplaceError::Io {
        path: parent.to_path_buf(),
        source,
    })?;

    let mut tmp =
        tempfile::NamedTempFile::new_in(parent).map_err(|source| MarketplaceError::Io {
            path: parent.to_path_buf(),
            source,
        })?;
    std::io::Write::write_all(&mut tmp, contents).map_err(|source| MarketplaceError::Io {
        path: dest.to_path_buf(),
        source,
    })?;
    tmp.as_file()
        .sync_all()
        .map_err(|source| MarketplaceError::Io {
            path: dest.to_path_buf(),
            source,
        })?;
    tmp.persist(dest).map_err(|err| MarketplaceError::Io {
        path: dest.to_path_buf(),
        source: err.error,
    })?;
    Ok(())
}
