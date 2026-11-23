use std::fs::{self, OpenOptions};
use std::io::{self, Cursor, Write};
use std::path::{Component, Path, PathBuf};

use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use sha2::{Digest, Sha256};

use crate::error::MarketplaceError;
use crate::manifest::{PluginManifest, validate_identifier, validate_relative_path};

/// Inputs for building a `.tar.zst` Plugin archive.
pub struct PluginArchiveInput<'a> {
    /// `plugin.toml` manifest.
    pub manifest: &'a PluginManifest,
    /// Optional `defaults.toml` contents.
    pub defaults_toml: Option<&'a str>,
    /// Executable binary payload bytes written at `manifest.entrypoint`.
    pub binary_bytes: &'a [u8],
}

/// Compute lowercase hex-encoded SHA-256 digest of `data`.
pub fn sha256_hex(data: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(data);
    hex::encode(hasher.finalize())
}

/// Sign `data` with a 32-byte Ed25519 secret key, returning `(public_key_hex, signature_hex)`.
pub fn sign_ed25519_hex(secret_key: &[u8; 32], data: &[u8]) -> (String, String) {
    let signing_key = SigningKey::from_bytes(secret_key);
    let verifying_key = signing_key.verifying_key();
    let signature = signing_key.sign(data);
    (
        hex::encode(verifying_key.to_bytes()),
        hex::encode(signature.to_bytes()),
    )
}

/// Verify an Ed25519 hex signature against `public_key_hex` over `data`.
pub fn verify_ed25519_hex(
    plugin_name: &str,
    public_key_hex: &str,
    data: &[u8],
    signature_hex: &str,
) -> Result<(), MarketplaceError> {
    let pk_bytes =
        hex::decode(public_key_hex).map_err(|err| MarketplaceError::InvalidSignature {
            plugin: plugin_name.to_string(),
            reason: format!("invalid public_key hex: {err}"),
        })?;
    let pk_array: [u8; 32] =
        pk_bytes
            .try_into()
            .map_err(|_| MarketplaceError::InvalidSignature {
                plugin: plugin_name.to_string(),
                reason: "public_key must be 32 bytes".to_string(),
            })?;
    let verifying_key =
        VerifyingKey::from_bytes(&pk_array).map_err(|err| MarketplaceError::InvalidSignature {
            plugin: plugin_name.to_string(),
            reason: format!("invalid Ed25519 public key: {err}"),
        })?;

    let sig_bytes =
        hex::decode(signature_hex).map_err(|err| MarketplaceError::InvalidSignature {
            plugin: plugin_name.to_string(),
            reason: format!("invalid signature hex: {err}"),
        })?;
    let sig_array: [u8; 64] =
        sig_bytes
            .try_into()
            .map_err(|_| MarketplaceError::InvalidSignature {
                plugin: plugin_name.to_string(),
                reason: "signature must be 64 bytes".to_string(),
            })?;
    let signature = Signature::from_bytes(&sig_array);

    verifying_key
        .verify_strict(data, &signature)
        .map_err(|err| MarketplaceError::InvalidSignature {
            plugin: plugin_name.to_string(),
            reason: format!("signature verification failed: {err}"),
        })
}

/// Package `plugin.toml`, optional `defaults.toml`, and `entrypoint` binary into `.tar.zst` bytes.
pub fn build_plugin_archive_bytes(
    input: &PluginArchiveInput<'_>,
) -> Result<Vec<u8>, MarketplaceError> {
    validate_identifier("plugin", &input.manifest.name)?;
    let entrypoint = validate_relative_path("entrypoint", &input.manifest.entrypoint)?;

    let mut tar_buf = Vec::new();
    {
        let mut builder = tar::Builder::new(&mut tar_buf);

        let manifest_toml = input.manifest.to_toml_string()?;
        append_tar_file(
            &mut builder,
            Path::new("plugin.toml"),
            manifest_toml.as_bytes(),
            0o644,
        )?;

        if let Some(defaults) = input.defaults_toml {
            append_tar_file(
                &mut builder,
                Path::new("defaults.toml"),
                defaults.as_bytes(),
                0o644,
            )?;
        }

        append_tar_file(&mut builder, &entrypoint, input.binary_bytes, 0o755)?;
        builder
            .finish()
            .map_err(|err| MarketplaceError::InvalidArchive {
                reason: format!("failed to finalize tar archive: {err}"),
            })?;
    }

    zstd::stream::encode_all(Cursor::new(tar_buf), 3).map_err(|err| {
        MarketplaceError::InvalidArchive {
            reason: format!("zstd compression failed: {err}"),
        }
    })
}

fn append_tar_file<W: Write>(
    builder: &mut tar::Builder<W>,
    rel_path: &Path,
    bytes: &[u8],
    mode: u32,
) -> Result<(), MarketplaceError> {
    let mut header = tar::Header::new_gnu();
    header.set_size(bytes.len() as u64);
    header.set_mode(mode);
    header.set_mtime(0);
    header.set_entry_type(tar::EntryType::Regular);
    header.set_cksum();
    builder
        .append_data(&mut header, rel_path, bytes)
        .map_err(|err| MarketplaceError::InvalidArchive {
            reason: format!("failed to append '{}' to tar: {err}", rel_path.display()),
        })
}

/// Safely extract a `.tar.zst` Plugin archive into `dest_dir`, validating `plugin.toml` and `entrypoint`.
pub fn extract_plugin_archive(
    archive_bytes: &[u8],
    dest_dir: &Path,
) -> Result<PluginManifest, MarketplaceError> {
    let decoder = zstd::stream::read::Decoder::new(Cursor::new(archive_bytes)).map_err(|err| {
        MarketplaceError::InvalidArchive {
            reason: format!("invalid zstd stream: {err}"),
        }
    })?;
    let mut archive = tar::Archive::new(decoder);

    let entries = archive
        .entries()
        .map_err(|err| MarketplaceError::InvalidArchive {
            reason: format!("failed to read tar entries: {err}"),
        })?;

    for entry_res in entries {
        let mut entry = entry_res.map_err(|err| MarketplaceError::InvalidArchive {
            reason: format!("corrupt tar entry: {err}"),
        })?;

        let entry_type = entry.header().entry_type();
        if entry_type.is_symlink() || entry_type.is_hard_link() {
            return Err(MarketplaceError::InvalidArchive {
                reason: "symlinks and hard links are not allowed in plugin archives".to_string(),
            });
        }

        let raw_path = entry
            .path()
            .map_err(|err| MarketplaceError::InvalidArchive {
                reason: format!("invalid entry path: {err}"),
            })?;
        let rel_path = sanitize_tar_path(&raw_path)?;
        if rel_path.as_os_str().is_empty() {
            continue;
        }

        let out_path = dest_dir.join(&rel_path);
        if entry_type.is_dir() {
            fs::create_dir_all(&out_path).map_err(|source| MarketplaceError::Io {
                path: out_path,
                source,
            })?;
        } else if entry_type.is_file() {
            if let Some(parent) = out_path.parent() {
                fs::create_dir_all(parent).map_err(|source| MarketplaceError::Io {
                    path: parent.to_path_buf(),
                    source,
                })?;
            }
            let mut file = OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .open(&out_path)
                .map_err(|source| MarketplaceError::Io {
                    path: out_path.clone(),
                    source,
                })?;
            io::copy(&mut entry, &mut file).map_err(|source| MarketplaceError::Io {
                path: out_path.clone(),
                source,
            })?;
            file.flush().map_err(|source| MarketplaceError::Io {
                path: out_path.clone(),
                source,
            })?;
            #[cfg(unix)]
            if let Ok(mode) = entry.header().mode() {
                use std::os::unix::fs::PermissionsExt;
                let perms = fs::Permissions::from_mode(mode & 0o777);
                fs::set_permissions(&out_path, perms).map_err(|source| MarketplaceError::Io {
                    path: out_path,
                    source,
                })?;
            }
        }
    }

    unwrap_single_top_dir_if_needed(dest_dir)?;

    let manifest_path = dest_dir.join("plugin.toml");
    if !manifest_path.is_file() {
        return Err(MarketplaceError::InvalidArchive {
            reason: "archive is missing plugin.toml".to_string(),
        });
    }
    let manifest_raw =
        fs::read_to_string(&manifest_path).map_err(|source| MarketplaceError::Io {
            path: manifest_path.clone(),
            source,
        })?;
    let manifest = PluginManifest::from_toml_str(&manifest_path, &manifest_raw)?;

    validate_identifier("plugin", &manifest.name)?;
    let entrypoint_rel = validate_relative_path("entrypoint", &manifest.entrypoint)?;
    let entrypoint_path = dest_dir.join(&entrypoint_rel);
    if !entrypoint_path.is_file() {
        return Err(MarketplaceError::MissingEntrypoint {
            plugin: manifest.name.clone(),
            entrypoint: manifest.entrypoint.clone(),
        });
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let meta = fs::metadata(&entrypoint_path).map_err(|source| MarketplaceError::Io {
            path: entrypoint_path.clone(),
            source,
        })?;
        let mut mode = meta.permissions().mode();
        if mode & 0o111 == 0 {
            mode |= 0o755;
            fs::set_permissions(&entrypoint_path, fs::Permissions::from_mode(mode)).map_err(
                |source| MarketplaceError::Io {
                    path: entrypoint_path,
                    source,
                },
            )?;
        }
    }

    Ok(manifest)
}

fn sanitize_tar_path(raw: &Path) -> Result<PathBuf, MarketplaceError> {
    if raw.is_absolute() {
        return Err(MarketplaceError::InvalidArchive {
            reason: format!("absolute path '{}' not allowed in archive", raw.display()),
        });
    }
    let mut clean = PathBuf::new();
    for comp in raw.components() {
        match comp {
            Component::CurDir => {}
            Component::Normal(seg) => clean.push(seg),
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(MarketplaceError::InvalidArchive {
                    reason: format!("unsafe path traversal '{}' in archive", raw.display()),
                });
            }
        }
    }
    Ok(clean)
}

/// If `plugin.toml` is not at `dest_dir/plugin.toml` and `dest_dir` contains exactly one subdirectory
/// holding `plugin.toml`, lift its entries to `dest_dir`.
fn unwrap_single_top_dir_if_needed(dest_dir: &Path) -> Result<(), MarketplaceError> {
    if dest_dir.join("plugin.toml").is_file() {
        return Ok(());
    }
    let mut entries = Vec::new();
    for item in fs::read_dir(dest_dir).map_err(|source| MarketplaceError::Io {
        path: dest_dir.to_path_buf(),
        source,
    })? {
        let entry = item.map_err(|source| MarketplaceError::Io {
            path: dest_dir.to_path_buf(),
            source,
        })?;
        entries.push(entry.path());
    }
    if entries.len() != 1 || !entries[0].is_dir() {
        return Ok(());
    }
    let inner = &entries[0];
    if !inner.join("plugin.toml").is_file() {
        return Ok(());
    }
    let tmp_dir = dest_dir.join(".unwrap-single-top-dir");
    fs::rename(inner, &tmp_dir).map_err(|source| MarketplaceError::Io {
        path: tmp_dir.clone(),
        source,
    })?;
    for item in fs::read_dir(&tmp_dir).map_err(|source| MarketplaceError::Io {
        path: tmp_dir.clone(),
        source,
    })? {
        let entry = item.map_err(|source| MarketplaceError::Io {
            path: tmp_dir.clone(),
            source,
        })?;
        let target = dest_dir.join(entry.file_name());
        fs::rename(entry.path(), &target).map_err(|source| MarketplaceError::Io {
            path: target,
            source,
        })?;
    }
    fs::remove_dir(&tmp_dir).map_err(|source| MarketplaceError::Io {
        path: tmp_dir,
        source,
    })?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn extract_unwraps_single_top_dir_even_when_entrypoint_shares_dir_name() {
        let manifest = PluginManifest {
            name: "seedcrust".to_string(),
            version: "0.1.0".to_string(),
            description: None,
            entrypoint: "seedcrust".to_string(),
            crustcomp_api: "^0.1.0".to_string(),
            ipc_proto: "1.0".to_string(),
            os: "linux".to_string(),
            arch: "x86_64".to_string(),
            dependencies: Vec::new(),
            provides: Vec::new(),
            consumes: Vec::new(),
        };

        let mut tar_buf = Vec::new();
        {
            let mut builder = tar::Builder::new(&mut tar_buf);
            let toml_bytes = manifest.to_toml_string().expect("toml").into_bytes();
            append_tar_file(
                &mut builder,
                Path::new("seedcrust/plugin.toml"),
                &toml_bytes,
                0o644,
            )
            .expect("append manifest");
            append_tar_file(
                &mut builder,
                Path::new("seedcrust/seedcrust"),
                b"#!/bin/sh\necho ok\n",
                0o755,
            )
            .expect("append binary");
            builder.finish().expect("finish tar");
        }
        let zst_bytes = zstd::stream::encode_all(Cursor::new(tar_buf), 3).expect("zstd encode");

        let dest = TempDir::new().expect("tempdir");
        let extracted = extract_plugin_archive(&zst_bytes, dest.path()).expect("extract");
        assert_eq!(extracted.name, "seedcrust");
        assert!(dest.path().join("plugin.toml").is_file());
        assert!(dest.path().join("seedcrust").is_file());
    }

    #[test]
    fn extract_rejects_path_traversal_and_symlinks() {
        let mut tar_buf = Vec::new();
        {
            let mut builder = tar::Builder::new(&mut tar_buf);
            let mut header = tar::Header::new_gnu();
            header.set_entry_type(tar::EntryType::Symlink);
            header.set_size(0);
            header.set_mode(0o777);
            header.set_link_name("/etc/passwd").expect("link name");
            header.set_cksum();
            builder
                .append_data(&mut header, Path::new("evil"), &[][..])
                .expect("append symlink");
            builder.finish().expect("finish tar");
        }
        let zst_bytes = zstd::stream::encode_all(Cursor::new(tar_buf), 3).expect("zstd");
        let dest = TempDir::new().expect("tempdir");
        let err = extract_plugin_archive(&zst_bytes, dest.path()).expect_err("reject symlink");
        assert!(matches!(err, MarketplaceError::InvalidArchive { .. }));
    }
}
