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
        let _ = normalize_git_url(trimmed)?;
        return Ok(MarketplaceKind::Git);
    }

    if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        return Ok(MarketplaceKind::Http);
    }

    let local = strip_file_scheme(trimmed);
    let path = Path::new(local);
    if is_local_git_repo(path) {
        validate_git_url(trimmed)?;
        return Ok(MarketplaceKind::Git);
    }

    Ok(MarketplaceKind::Directory)
}

fn normalize_git_url(raw: &str) -> Result<&str, MarketplaceError> {
    let trimmed = raw.trim();
    let git_url = trimmed.strip_prefix("git+").unwrap_or(trimmed).trim();
    validate_git_url(git_url)?;
    Ok(git_url)
}

fn validate_git_url(git_url: &str) -> Result<(), MarketplaceError> {
    if git_url.is_empty() {
        return Err(MarketplaceError::FetchFailed {
            origin: git_url.to_string(),
            reason: "git marketplace URL cannot be empty".to_string(),
        });
    }
    if git_url.starts_with('-') {
        return Err(MarketplaceError::FetchFailed {
            origin: git_url.to_string(),
            reason: "git marketplace URL cannot start with '-'".to_string(),
        });
    }
    Ok(())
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
            let dir = PathBuf::from(strip_file_scheme(source.trim()));
            let src_toml = resolve_contained_path(&dir, &dir.join("marketplace.toml"), source)?;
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
            let git_url = normalize_git_url(source)?;
            sync_git_repo(git_url, &repo_dir)?;
            let src_toml =
                resolve_contained_path(&repo_dir, &repo_dir.join("marketplace.toml"), source)?;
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

/// Resolve `candidate` canonically and verify it stays strictly within canonical `base_dir`.
fn resolve_contained_path(
    base_dir: &Path,
    candidate: &Path,
    origin: &str,
) -> Result<PathBuf, MarketplaceError> {
    let canonical_base =
        fs::canonicalize(base_dir).map_err(|err| MarketplaceError::FetchFailed {
            origin: origin.to_string(),
            reason: format!(
                "failed to resolve marketplace base directory {}: {err}",
                base_dir.display()
            ),
        })?;
    let canonical_target =
        fs::canonicalize(candidate).map_err(|err| MarketplaceError::FetchFailed {
            origin: origin.to_string(),
            reason: format!("failed to resolve {}: {err}", candidate.display()),
        })?;
    if !canonical_target.starts_with(&canonical_base) || canonical_target == canonical_base {
        return Err(MarketplaceError::FetchFailed {
            origin: origin.to_string(),
            reason: format!(
                "path {} escapes marketplace directory {}",
                canonical_target.display(),
                canonical_base.display()
            ),
        });
    }
    if !canonical_target.is_file() {
        return Err(MarketplaceError::FetchFailed {
            origin: origin.to_string(),
            reason: format!("{} is not a regular file", canonical_target.display()),
        });
    }
    Ok(canonical_target)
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
        if mkt.kind != MarketplaceKind::Directory {
            return Err(MarketplaceError::FetchFailed {
                origin: archive_ref.to_string(),
                reason: format!(
                    "file:// archive URLs are not allowed for {} marketplaces",
                    mkt.kind.as_str()
                ),
            });
        }
        let base = PathBuf::from(strip_file_scheme(mkt.source.trim()));
        let path = resolve_contained_path(&base, Path::new(local), archive_ref)?;
        return fs::read(&path).map_err(|err| MarketplaceError::FetchFailed {
            origin: archive_ref.to_string(),
            reason: err.to_string(),
        });
    }

    let rel = validate_relative_path("archive", archive_ref)?;
    match mkt.kind {
        MarketplaceKind::Directory => {
            let base = PathBuf::from(strip_file_scheme(mkt.source.trim()));
            let path = resolve_contained_path(&base, &base.join(&rel), archive_ref)?;
            fs::read(&path).map_err(|err| MarketplaceError::FetchFailed {
                origin: path.display().to_string(),
                reason: err.to_string(),
            })
        }
        MarketplaceKind::Git => {
            let repo_dir = marketplace_cache_dir(root, &mkt.name).join("repo");
            let path = resolve_contained_path(&repo_dir, &repo_dir.join(&rel), archive_ref)?;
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
        .args([
            "-fsSL",
            "--connect-timeout",
            "10",
            "--max-time",
            "60",
            "--",
            url,
        ])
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
    validate_git_url(git_url)?;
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
        .args(["clone", "--depth", "1", "-q", "--", git_url])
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

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn rejects_flag_injected_git_urls() {
        for bad in [
            "git+--upload-pack=touch /tmp/pwn",
            "git+ -u/tmp/evil",
            "--upload-pack=evil.git",
            "-ufoo.git",
            "git+",
        ] {
            let err = classify_source(bad).expect_err(&format!("expected rejection for {bad}"));
            assert!(
                matches!(err, MarketplaceError::FetchFailed { .. }),
                "unexpected error for {bad}: {err:?}"
            );
        }

        let temp = TempDir::new().expect("tempdir");
        let dest = temp.path().join("repo");
        for bad in ["--upload-pack=evil", "-ufoo", ""] {
            let err =
                sync_git_repo(bad, &dest).expect_err(&format!("expected rejection for {bad}"));
            assert!(matches!(err, MarketplaceError::FetchFailed { .. }));
        }
    }

    #[cfg(unix)]
    #[test]
    fn rejects_file_urls_for_non_directory_and_symlink_escapes() {
        use std::os::unix::fs::symlink;

        let temp = TempDir::new().expect("tempdir");
        let root = CrustRoot::from_path(temp.path().join("root")).expect("root");
        crust_config::init_root(&root).expect("init root");

        let outside = temp.path().join("outside-secret.txt");
        fs::write(&outside, b"top-secret").expect("write outside");

        let http_mkt = RegisteredMarketplace {
            name: "httpmkt".to_string(),
            source: "http://127.0.0.1:9999".to_string(),
            kind: MarketplaceKind::Http,
        };
        let err = fetch_archive_bytes(&root, &http_mkt, &format!("file://{}", outside.display()))
            .expect_err("reject file:// on http marketplace");
        assert!(matches!(err, MarketplaceError::FetchFailed { .. }));

        let git_mkt = RegisteredMarketplace {
            name: "gitmkt".to_string(),
            source: "git+https://example.invalid/repo.git".to_string(),
            kind: MarketplaceKind::Git,
        };
        let err = fetch_archive_bytes(&root, &git_mkt, &format!("file://{}", outside.display()))
            .expect_err("reject file:// on git marketplace");
        assert!(matches!(err, MarketplaceError::FetchFailed { .. }));

        // Git cache repo symlink escape
        let git_repo_dir = marketplace_cache_dir(&root, "gitmkt").join("repo");
        fs::create_dir_all(git_repo_dir.join("archives")).expect("git archives");
        symlink(&outside, git_repo_dir.join("archives/escape.tar.zst")).expect("git symlink");
        let err = fetch_archive_bytes(&root, &git_mkt, "archives/escape.tar.zst")
            .expect_err("reject git symlink escape");
        assert!(matches!(err, MarketplaceError::FetchFailed { .. }));

        // Directory marketplace canonical containment & symlink escape
        let dir_mkt_path = temp.path().join("dir-mkt");
        fs::create_dir_all(dir_mkt_path.join("archives")).expect("dir archives");
        let inside_file = dir_mkt_path.join("archives/valid.tar.zst");
        fs::write(&inside_file, b"ok-bytes").expect("write inside");
        symlink(&outside, dir_mkt_path.join("archives/escape.tar.zst")).expect("dir symlink");

        let dir_mkt = RegisteredMarketplace {
            name: "dirmkt".to_string(),
            source: dir_mkt_path.to_str().expect("utf8").to_string(),
            kind: MarketplaceKind::Directory,
        };

        // Allowed: file:// inside Directory marketplace
        let ok_bytes = fetch_archive_bytes(
            &root,
            &dir_mkt,
            &format!("file://{}", inside_file.display()),
        )
        .expect("allow contained file:// on directory marketplace");
        assert_eq!(ok_bytes, b"ok-bytes");

        // Rejected: file:// outside Directory marketplace
        let err = fetch_archive_bytes(&root, &dir_mkt, &format!("file://{}", outside.display()))
            .expect_err("reject uncontained file:// on directory marketplace");
        assert!(matches!(err, MarketplaceError::FetchFailed { .. }));

        // Rejected: relative path symlink escape inside Directory marketplace
        let err = fetch_archive_bytes(&root, &dir_mkt, "archives/escape.tar.zst")
            .expect_err("reject directory symlink escape");
        assert!(matches!(err, MarketplaceError::FetchFailed { .. }));

        // Rejected: marketplace.toml symlink escape during sync
        symlink(&outside, dir_mkt_path.join("marketplace.toml")).expect("toml symlink");
        let err =
            sync_marketplace_catalog(&root, "dirmkt", &dir_mkt.source, MarketplaceKind::Directory)
                .expect_err("reject marketplace.toml symlink escape");
        assert!(matches!(err, MarketplaceError::FetchFailed { .. }));
    }
}
