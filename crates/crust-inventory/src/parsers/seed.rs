use std::collections::HashMap;
use std::path::Path;

use crate::error::InventoryError;
use crate::model::{Channel, InventorySnapshot, Network, Station};

const FORMAT: &str = "Dataless SEED";

/// Quickly sniff whether a buffer begins with a SEED Volume Index Control Record (`000001V ` + `010`).
pub(crate) fn looks_like_seed_volume(bytes: &[u8]) -> bool {
    if bytes.len() < 15 {
        return false;
    }
    let header = &bytes[..8];
    header[..6].iter().all(u8::is_ascii_digit)
        && matches!(header[6], b'V' | b'A' | b'S' | b'T')
        && matches!(header[7], b' ' | b'*')
        && &bytes[8..11] == b"010"
}

pub(crate) fn parse_dataless_seed(
    bytes: &[u8],
    path: &Path,
) -> Result<InventorySnapshot, InventoryError> {
    if bytes.len() < 20 || !looks_like_seed_volume(bytes) {
        return Err(InventoryError::Parse {
            format: FORMAT,
            path: path.to_path_buf(),
            reason: "missing SEED Volume Identifier record (000001V / Blockette 010)".to_string(),
        });
    }

    let record_len = parse_logical_record_length(bytes, path)?;
    let records = split_control_records(bytes, record_len, path)?;
    let blockettes = extract_blockettes(&records, path)?;

    let mut abbreviations: HashMap<u32, String> = HashMap::new();
    let mut units: HashMap<u32, String> = HashMap::new();
    let mut stations: Vec<Station> = Vec::new();
    let mut current_station: Option<Station> = None;
    let mut current_channel_stage0: Option<(usize, u32)> = None;

    for (kind, payload) in blockettes {
        match kind.as_str() {
            "033" => {
                if let Some((code, desc)) = parse_b033(&payload) {
                    abbreviations.insert(code, desc);
                }
            }
            "034" => {
                if let Some((code, unit_name)) = parse_b034(&payload) {
                    units.insert(code, unit_name);
                }
            }
            "050" => {
                if let Some(sta) = current_station.take() {
                    stations.push(sta);
                }
                current_channel_stage0 = None;
                let sta = parse_b050(&payload, path)?;
                current_station = Some(sta);
            }
            "052" => {
                let sta = current_station
                    .as_mut()
                    .ok_or_else(|| InventoryError::Parse {
                        format: FORMAT,
                        path: path.to_path_buf(),
                        reason:
                            "Blockette 052 (Channel) encountered before Blockette 050 (Station)"
                                .to_string(),
                    })?;
                let ch = parse_b052(&payload, &abbreviations, &units, path)?;
                sta.channels.push(ch);
                current_channel_stage0 = Some((sta.channels.len() - 1, u32::MAX));
            }
            "058" => {
                if let (Some(sta), Some((ch_idx, prev_stage))) =
                    (current_station.as_mut(), current_channel_stage0.as_mut())
                {
                    let (stage, gain) = parse_b058(&payload, path)?;
                    if stage == 0
                        || *prev_stage == u32::MAX
                        || (stage < *prev_stage && *prev_stage != 0)
                    {
                        if let Some(ch) = sta.channels.get_mut(*ch_idx) {
                            ch.stage_gain = gain;
                        }
                        *prev_stage = stage;
                    }
                }
            }
            _ => {}
        }
    }

    if let Some(sta) = current_station.take() {
        stations.push(sta);
    }

    let mut snapshot = InventorySnapshot::empty("files");
    for sta in stations {
        if let Some(net) = snapshot.networks.iter_mut().find(|n| n.code == sta.network) {
            net.stations.push(sta);
        } else {
            snapshot.networks.push(Network {
                code: sta.network.clone(),
                description: None,
                start: None,
                end: None,
                stations: vec![sta],
            });
        }
    }

    Ok(snapshot)
}

fn parse_logical_record_length(bytes: &[u8], path: &Path) -> Result<usize, InventoryError> {
    let exp_str = std::str::from_utf8(bytes.get(19..21).unwrap_or(b"")).map_err(|err| {
        InventoryError::Parse {
            format: FORMAT,
            path: path.to_path_buf(),
            reason: format!("invalid Blockette 010 record length exponent: {err}"),
        }
    })?;
    let exp: u32 = exp_str
        .trim()
        .parse()
        .map_err(|err| InventoryError::Parse {
            format: FORMAT,
            path: path.to_path_buf(),
            reason: format!("invalid Blockette 010 record length exponent '{exp_str}': {err}"),
        })?;
    if !(8..=16).contains(&exp) {
        return Err(InventoryError::Parse {
            format: FORMAT,
            path: path.to_path_buf(),
            reason: format!(
                "unsupported SEED logical record length exponent {exp} (expected 8..=16)"
            ),
        });
    }
    Ok(1usize << exp)
}

struct ControlRecord<'a> {
    rec_type: u8,
    cont: bool,
    payload: &'a [u8],
}

fn split_control_records<'a>(
    bytes: &'a [u8],
    record_len: usize,
    path: &Path,
) -> Result<Vec<ControlRecord<'a>>, InventoryError> {
    if !bytes.len().is_multiple_of(record_len) {
        return Err(InventoryError::Parse {
            format: FORMAT,
            path: path.to_path_buf(),
            reason: format!(
                "SEED volume length {} is not a multiple of logical record size {record_len}",
                bytes.len()
            ),
        });
    }

    let mut records = Vec::with_capacity(bytes.len() / record_len);
    for (idx, chunk) in bytes.chunks_exact(record_len).enumerate() {
        let seq_ok = chunk[..6].iter().all(u8::is_ascii_digit);
        let rec_type = chunk[6];
        let cont_byte = chunk[7];
        if !seq_ok
            || !matches!(rec_type, b'V' | b'A' | b'S' | b'T')
            || !matches!(cont_byte, b' ' | b'*')
        {
            return Err(InventoryError::Parse {
                format: FORMAT,
                path: path.to_path_buf(),
                reason: format!("invalid SEED control record header at record {}", idx + 1),
            });
        }
        records.push(ControlRecord {
            rec_type,
            cont: cont_byte == b'*',
            payload: &chunk[8..],
        });
    }
    Ok(records)
}

fn extract_blockettes(
    records: &[ControlRecord<'_>],
    path: &Path,
) -> Result<Vec<(String, Vec<u8>)>, InventoryError> {
    // Group contiguous records of the same control type; continuation records extend the stream.
    let mut streams: Vec<Vec<u8>> = Vec::new();
    let mut prev_type: Option<u8> = None;

    for rec in records {
        if rec.cont {
            match streams.last_mut() {
                Some(last) if prev_type == Some(rec.rec_type) => {
                    last.extend_from_slice(rec.payload);
                    continue;
                }
                _ => {
                    return Err(InventoryError::Parse {
                        format: FORMAT,
                        path: path.to_path_buf(),
                        reason: "orphaned SEED continuation record ('*')".to_string(),
                    });
                }
            }
        }
        streams.push(rec.payload.to_vec());
        prev_type = Some(rec.rec_type);
    }

    let mut blockettes = Vec::new();
    for stream in streams {
        let mut cursor = 0usize;
        while cursor < stream.len() {
            // Trailing spaces pad the remainder of a fixed-length SEED control record.
            if stream[cursor..].iter().all(|b| *b == b' ' || *b == b'\0') {
                break;
            }
            if stream[cursor] == b' ' {
                cursor += 1;
                continue;
            }
            if cursor + 7 > stream.len() {
                return Err(InventoryError::Parse {
                    format: FORMAT,
                    path: path.to_path_buf(),
                    reason: "truncated SEED blockette header".to_string(),
                });
            }
            let kind = std::str::from_utf8(&stream[cursor..cursor + 3])
                .map_err(|err| InventoryError::Parse {
                    format: FORMAT,
                    path: path.to_path_buf(),
                    reason: format!("non-ASCII blockette type: {err}"),
                })?
                .to_string();
            let len_str = std::str::from_utf8(&stream[cursor + 3..cursor + 7]).map_err(|err| {
                InventoryError::Parse {
                    format: FORMAT,
                    path: path.to_path_buf(),
                    reason: format!("non-ASCII blockette length: {err}"),
                }
            })?;
            let total_len: usize = len_str
                .trim()
                .parse()
                .map_err(|err| InventoryError::Parse {
                    format: FORMAT,
                    path: path.to_path_buf(),
                    reason: format!("invalid blockette {kind} length '{len_str}': {err}"),
                })?;
            if total_len < 7 || cursor + total_len > stream.len() {
                return Err(InventoryError::Parse {
                    format: FORMAT,
                    path: path.to_path_buf(),
                    reason: format!("blockette {kind} length {total_len} out of bounds"),
                });
            }
            blockettes.push((kind, stream[cursor..cursor + total_len].to_vec()));
            cursor += total_len;
        }
    }

    Ok(blockettes)
}

fn slice_str<'a>(
    buf: &'a [u8],
    range: std::ops::Range<usize>,
    label: &str,
    path: &Path,
) -> Result<&'a str, InventoryError> {
    let bytes = buf.get(range).ok_or_else(|| InventoryError::Parse {
        format: FORMAT,
        path: path.to_path_buf(),
        reason: format!("truncated field '{label}' in SEED blockette"),
    })?;
    std::str::from_utf8(bytes).map_err(|err| InventoryError::Parse {
        format: FORMAT,
        path: path.to_path_buf(),
        reason: format!("invalid UTF-8/ASCII in SEED field '{label}': {err}"),
    })
}

fn parse_seed_f64(
    buf: &[u8],
    range: std::ops::Range<usize>,
    label: &str,
    path: &Path,
) -> Result<f64, InventoryError> {
    let raw = slice_str(buf, range, label, path)?;
    raw.trim()
        .parse::<f64>()
        .map_err(|err| InventoryError::Parse {
            format: FORMAT,
            path: path.to_path_buf(),
            reason: format!("invalid float in SEED field '{label}' ('{raw}'): {err}"),
        })
}

fn read_tilde_field<'a>(
    buf: &'a [u8],
    cursor: &mut usize,
    label: &str,
    path: &Path,
) -> Result<&'a str, InventoryError> {
    let rest = buf.get(*cursor..).ok_or_else(|| InventoryError::Parse {
        format: FORMAT,
        path: path.to_path_buf(),
        reason: format!("unexpected end of SEED blockette reading '{label}'"),
    })?;
    let rel_end = rest
        .iter()
        .position(|b| *b == b'~')
        .ok_or_else(|| InventoryError::Parse {
            format: FORMAT,
            path: path.to_path_buf(),
            reason: format!("missing '~' terminator for SEED field '{label}'"),
        })?;
    let field = std::str::from_utf8(&rest[..rel_end]).map_err(|err| InventoryError::Parse {
        format: FORMAT,
        path: path.to_path_buf(),
        reason: format!("invalid text in SEED field '{label}': {err}"),
    })?;
    *cursor += rel_end + 1;
    Ok(field)
}

fn optional_nonempty(s: &str) -> Option<String> {
    let trimmed = s.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

fn parse_b033(payload: &[u8]) -> Option<(u32, String)> {
    let code = std::str::from_utf8(payload.get(7..10)?)
        .ok()?
        .trim()
        .parse::<u32>()
        .ok()?;
    let rest = payload.get(10..)?;
    let end = rest.iter().position(|b| *b == b'~')?;
    let desc = std::str::from_utf8(&rest[..end]).ok()?.trim().to_string();
    Some((code, desc))
}

fn parse_b034(payload: &[u8]) -> Option<(u32, String)> {
    let code = std::str::from_utf8(payload.get(7..10)?)
        .ok()?
        .trim()
        .parse::<u32>()
        .ok()?;
    let rest = payload.get(10..)?;
    let end = rest.iter().position(|b| *b == b'~')?;
    let unit = std::str::from_utf8(&rest[..end]).ok()?.trim().to_string();
    Some((code, unit))
}

fn parse_b050(payload: &[u8], path: &Path) -> Result<Station, InventoryError> {
    let code = slice_str(payload, 7..12, "050.station", path)?
        .trim()
        .to_string();
    let latitude = parse_seed_f64(payload, 12..22, "050.latitude", path)?;
    let longitude = parse_seed_f64(payload, 22..33, "050.longitude", path)?;
    let elevation = parse_seed_f64(payload, 33..40, "050.elevation", path)?;
    // Skip 40..44 (channel count) and 44..47 (comment count)
    let mut cursor = 47usize;
    let site_name = read_tilde_field(payload, &mut cursor, "050.site_name", path)?
        .trim()
        .to_string();
    // Network id lookup (3) + 32-bit word order (4) + 16-bit word order (2) = 9 bytes
    cursor += 9;
    let start = optional_nonempty(read_tilde_field(payload, &mut cursor, "050.start", path)?);
    let end = optional_nonempty(read_tilde_field(payload, &mut cursor, "050.end", path)?);
    // Update flag (1 byte)
    cursor += 1;
    let network = if payload.len() >= cursor + 2 {
        slice_str(payload, cursor..cursor + 2, "050.network", path)?
            .trim()
            .to_string()
    } else {
        "XX".to_string()
    };

    Ok(Station {
        network,
        code,
        latitude,
        longitude,
        elevation,
        site_name,
        start,
        end,
        channels: Vec::new(),
    })
}

fn parse_b052(
    payload: &[u8],
    abbreviations: &HashMap<u32, String>,
    units: &HashMap<u32, String>,
    path: &Path,
) -> Result<Channel, InventoryError> {
    let location = slice_str(payload, 7..9, "052.location", path)?
        .trim()
        .to_string();
    let code = slice_str(payload, 9..12, "052.channel", path)?
        .trim()
        .to_string();
    // Skip 12..16 subchannel identifier
    let inst_code = slice_str(payload, 16..19, "052.instrument", path)?
        .trim()
        .parse::<u32>()
        .unwrap_or(0);
    let mut cursor = 19usize;
    let _comment = read_tilde_field(payload, &mut cursor, "052.comment", path)?;

    let signal_unit_code = slice_str(payload, cursor..cursor + 3, "052.signal_unit", path)?
        .trim()
        .parse::<u32>()
        .unwrap_or(0);
    cursor += 3;
    // Calibration input unit (3)
    cursor += 3;

    let latitude = parse_seed_f64(payload, cursor..cursor + 10, "052.latitude", path)?;
    cursor += 10;
    let longitude = parse_seed_f64(payload, cursor..cursor + 11, "052.longitude", path)?;
    cursor += 11;
    let elevation = parse_seed_f64(payload, cursor..cursor + 7, "052.elevation", path)?;
    cursor += 7;
    let depth = parse_seed_f64(payload, cursor..cursor + 5, "052.depth", path)?;
    cursor += 5;
    let azimuth = parse_seed_f64(payload, cursor..cursor + 5, "052.azimuth", path)?;
    cursor += 5;
    let dip = parse_seed_f64(payload, cursor..cursor + 5, "052.dip", path)?;
    cursor += 5;
    // Data format (4) + data record length (2)
    cursor += 6;
    let sample_rate = parse_seed_f64(payload, cursor..cursor + 10, "052.sample_rate", path)?;
    cursor += 10;
    // Max clock drift (10) + number of comments (4)
    cursor += 14;
    let _flags = read_tilde_field(payload, &mut cursor, "052.flags", path)?;
    let start = optional_nonempty(read_tilde_field(payload, &mut cursor, "052.start", path)?);
    let end = optional_nonempty(read_tilde_field(payload, &mut cursor, "052.end", path)?);

    let sensor_description = abbreviations.get(&inst_code).cloned().unwrap_or_default();
    let gain_units = units.get(&signal_unit_code).cloned().unwrap_or_default();

    Ok(Channel {
        location,
        code,
        latitude,
        longitude,
        elevation,
        depth,
        azimuth,
        dip,
        sample_rate,
        sensor_description,
        stage_gain: 0.0,
        gain_units,
        start,
        end,
    })
}

fn parse_b058(payload: &[u8], path: &Path) -> Result<(u32, f64), InventoryError> {
    let stage = slice_str(payload, 7..9, "058.stage", path)?
        .trim()
        .parse::<u32>()
        .map_err(|err| InventoryError::Parse {
            format: FORMAT,
            path: path.to_path_buf(),
            reason: format!("invalid Blockette 058 stage number: {err}"),
        })?;
    let gain = parse_seed_f64(payload, 9..21, "058.gain", path)?;
    Ok((stage, gain))
}
