use std::fs;
use std::path::Path;

use crate::error::InventoryError;
use crate::model::InventorySnapshot;
use crate::parsers::xml_util::format_system_time_iso;
use crate::response::ResponseInventorySnapshot;

mod response_xml;
mod sc3ml;
mod seed;
mod stationxml;
mod xml_util;

/// Supported native seismic Inventory file formats.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InventoryFormat {
    /// FDSN StationXML (`<FDSNStationXML>`).
    StationXml,
    /// SeisComP XML (`<seiscomp>` / `<Inventory>`).
    Sc3ml,
    /// SEED v2.x Dataless SEED logical volume.
    DatalessSeed,
}

impl InventoryFormat {
    /// Human-readable format name used in diagnostics.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::StationXml => "StationXML",
            Self::Sc3ml => "SC3ML",
            Self::DatalessSeed => "Dataless SEED",
        }
    }
}

/// Auto-detect Inventory format from file contents and optional file extension hint.
pub fn detect_format(path: Option<&Path>, bytes: &[u8]) -> Result<InventoryFormat, InventoryError> {
    let display_path = path.unwrap_or_else(|| Path::new("<memory>"));

    if let Ok(text) = std::str::from_utf8(bytes) {
        let trimmed = text.trim_start_matches('\u{feff}').trim_start();
        if trimmed.starts_with('<') {
            if contains_tag(trimmed, "FDSNStationXML") {
                return Ok(InventoryFormat::StationXml);
            }
            if contains_tag(trimmed, "seiscomp") || contains_tag(trimmed, "Inventory") {
                return Ok(InventoryFormat::Sc3ml);
            }
        }
    }

    if seed::looks_like_seed_volume(bytes) {
        return Ok(InventoryFormat::DatalessSeed);
    }

    if let Some(ext) = path.and_then(|p| p.extension()).and_then(|e| e.to_str()) {
        match ext.to_ascii_lowercase().as_str() {
            "sc3ml" => return Ok(InventoryFormat::Sc3ml),
            "dataless" | "seed" | "dlsv" => return Ok(InventoryFormat::DatalessSeed),
            _ => {}
        }
    }

    Err(InventoryError::UnknownFormat {
        path: display_path.to_path_buf(),
        reason: "expected FDSN StationXML (<FDSNStationXML>), SeisComP SC3ML (<seiscomp>), or Dataless SEED volume".to_string(),
    })
}

fn contains_tag(xml: &str, tag: &str) -> bool {
    let mut end = xml.len().min(4096);
    while end > 0 && !xml.is_char_boundary(end) {
        end -= 1;
    }
    let prefix = &xml[..end];
    prefix.contains(&format!("<{tag}")) || prefix.contains(&format!(":{tag}"))
}

/// Parse an Inventory payload from raw bytes, auto-detecting the native format.
pub fn parse_inventory_bytes(
    path: Option<&Path>,
    bytes: &[u8],
) -> Result<InventorySnapshot, InventoryError> {
    let display_path = path.unwrap_or_else(|| Path::new("<memory>"));
    let format = detect_format(path, bytes)?;
    match format {
        InventoryFormat::StationXml => {
            let text = std::str::from_utf8(bytes).map_err(|err| InventoryError::Parse {
                format: format.as_str(),
                path: display_path.to_path_buf(),
                reason: format!("invalid UTF-8: {err}"),
            })?;
            stationxml::parse_stationxml(text, display_path)
        }
        InventoryFormat::Sc3ml => {
            let text = std::str::from_utf8(bytes).map_err(|err| InventoryError::Parse {
                format: format.as_str(),
                path: display_path.to_path_buf(),
                reason: format!("invalid UTF-8: {err}"),
            })?;
            sc3ml::parse_sc3ml(text, display_path)
        }
        InventoryFormat::DatalessSeed => seed::parse_dataless_seed(bytes, display_path),
    }
}

/// Read and parse an Inventory file from disk, auto-detecting its native format.
pub fn parse_inventory_file(path: &Path) -> Result<InventorySnapshot, InventoryError> {
    let bytes = fs::read(path).map_err(|source| InventoryError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    parse_inventory_bytes(Some(path), &bytes)
}

fn parse_response_inventory_bytes_with_updated(
    path: Option<&Path>,
    bytes: &[u8],
    updated: Option<&str>,
) -> Result<ResponseInventorySnapshot, InventoryError> {
    let display_path = path.unwrap_or_else(|| Path::new("<memory>"));
    let format = detect_format(path, bytes)?;
    match format {
        InventoryFormat::StationXml => {
            let text = std::str::from_utf8(bytes).map_err(|err| InventoryError::Parse {
                format: format.as_str(),
                path: display_path.to_path_buf(),
                reason: format!("invalid UTF-8: {err}"),
            })?;
            stationxml::parse_stationxml_responses(text, display_path, updated)
        }
        InventoryFormat::Sc3ml => {
            let text = std::str::from_utf8(bytes).map_err(|err| InventoryError::Parse {
                format: format.as_str(),
                path: display_path.to_path_buf(),
                reason: format!("invalid UTF-8: {err}"),
            })?;
            sc3ml::parse_sc3ml_responses(text, display_path, updated)
        }
        InventoryFormat::DatalessSeed => {
            seed::parse_dataless_seed_responses(bytes, display_path, updated)
        }
    }
}

/// Parse full metadata and response cascades from raw bytes, auto-detecting the native format.
pub fn parse_response_inventory_bytes(
    path: Option<&Path>,
    bytes: &[u8],
) -> Result<ResponseInventorySnapshot, InventoryError> {
    parse_response_inventory_bytes_with_updated(path, bytes, None)
}

/// Read and parse full metadata and response cascades from disk, auto-detecting its native format.
pub fn parse_response_inventory_file(
    path: &Path,
) -> Result<ResponseInventorySnapshot, InventoryError> {
    let bytes = fs::read(path).map_err(|source| InventoryError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    let updated = fs::metadata(path)
        .ok()
        .and_then(|meta| meta.modified().ok())
        .and_then(format_system_time_iso);
    parse_response_inventory_bytes_with_updated(Some(path), &bytes, updated.as_deref())
}
