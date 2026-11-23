use std::collections::HashMap;
use std::path::Path;

use quick_xml::Reader;
use quick_xml::events::Event;

use crate::error::InventoryError;
use crate::model::{Channel, InventorySnapshot, Network, Station};
use crate::parsers::xml_util::{attr_value, decode_general_ref, parse_f64, required_attr};

const FORMAT: &str = "SC3ML";

#[derive(Default, Clone)]
struct SensorMeta {
    name: String,
    description: String,
    model: String,
    unit: String,
}

impl SensorMeta {
    fn resolved_description(&self) -> String {
        if !self.description.is_empty() {
            self.description.clone()
        } else if !self.model.is_empty() {
            self.model.clone()
        } else {
            self.name.clone()
        }
    }
}

#[derive(Default, Clone)]
struct DataloggerMeta {
    gain: Option<f64>,
}

struct RawStream {
    location: String,
    code: String,
    latitude: f64,
    longitude: f64,
    elevation: f64,
    depth: f64,
    azimuth: f64,
    dip: f64,
    sample_rate: Option<f64>,
    sample_rate_num: Option<f64>,
    sample_rate_den: Option<f64>,
    gain: Option<f64>,
    gain_unit: String,
    sensor_ref: Option<String>,
    datalogger_ref: Option<String>,
    start: Option<String>,
    end: Option<String>,
}

struct LocationBuilder {
    code: String,
    latitude: Option<f64>,
    longitude: Option<f64>,
    elevation: Option<f64>,
}

struct StationBuilder {
    network: String,
    code: String,
    latitude: f64,
    longitude: f64,
    elevation: f64,
    site_name: String,
    start: Option<String>,
    end: Option<String>,
    streams: Vec<RawStream>,
}

struct NetworkBuilder {
    code: String,
    description: Option<String>,
    start: Option<String>,
    end: Option<String>,
    stations: Vec<StationBuilder>,
}

pub(crate) fn parse_sc3ml(xml: &str, path: &Path) -> Result<InventorySnapshot, InventoryError> {
    // Preserve whitespace across Text/GeneralRef boundaries; trim only on element close.
    let mut reader = Reader::from_str(xml);

    let mut stack: Vec<String> = Vec::new();
    let mut text_buf = String::new();
    let mut saw_root = false;

    let mut sensors: HashMap<String, SensorMeta> = HashMap::new();
    let mut dataloggers: HashMap<String, DataloggerMeta> = HashMap::new();
    let mut networks: Vec<NetworkBuilder> = Vec::new();

    let mut cur_sensor: Option<(String, SensorMeta)> = None;
    let mut cur_datalogger: Option<(String, DataloggerMeta)> = None;
    let mut cur_net: Option<NetworkBuilder> = None;
    let mut cur_sta: Option<StationBuilder> = None;
    let mut cur_loc: Option<LocationBuilder> = None;
    let mut cur_stream: Option<RawStream> = None;

    loop {
        match reader.read_event() {
            Ok(Event::Start(e)) => {
                let name = e.local_name().as_ref().to_string();
                text_buf.clear();

                if !saw_root && (name == "seiscomp" || name == "Inventory") {
                    saw_root = true;
                }

                match name.as_str() {
                    "sensor" if cur_stream.is_none() => {
                        if let Some(id) = attr_value(&e, "publicID", FORMAT, path)? {
                            cur_sensor = Some((id, SensorMeta::default()));
                        }
                    }
                    "datalogger" if cur_stream.is_none() => {
                        if let Some(id) = attr_value(&e, "publicID", FORMAT, path)? {
                            cur_datalogger = Some((id, DataloggerMeta::default()));
                        }
                    }
                    "network" => {
                        let code = required_attr(&e, "code", "network", FORMAT, path)?;
                        cur_net = Some(NetworkBuilder {
                            code,
                            description: None,
                            start: None,
                            end: None,
                            stations: Vec::new(),
                        });
                    }
                    "station" => {
                        let net_code =
                            cur_net.as_ref().map(|n| n.code.clone()).ok_or_else(|| {
                                InventoryError::Parse {
                                    format: FORMAT,
                                    path: path.to_path_buf(),
                                    reason: "<station> encountered outside <network>".to_string(),
                                }
                            })?;
                        let code = required_attr(&e, "code", "station", FORMAT, path)?;
                        cur_sta = Some(StationBuilder {
                            network: net_code,
                            code,
                            latitude: 0.0,
                            longitude: 0.0,
                            elevation: 0.0,
                            site_name: String::new(),
                            start: None,
                            end: None,
                            streams: Vec::new(),
                        });
                    }
                    "sensorLocation" => {
                        let code = attr_value(&e, "code", FORMAT, path)?
                            .unwrap_or_default()
                            .trim()
                            .to_string();
                        cur_loc = Some(LocationBuilder {
                            code,
                            latitude: None,
                            longitude: None,
                            elevation: None,
                        });
                    }
                    "stream" => {
                        let sta = cur_sta.as_ref().ok_or_else(|| InventoryError::Parse {
                            format: FORMAT,
                            path: path.to_path_buf(),
                            reason: "<stream> encountered outside <station>".to_string(),
                        })?;
                        let code = required_attr(&e, "code", "stream", FORMAT, path)?;
                        let sensor_ref = attr_value(&e, "sensor", FORMAT, path)?;
                        let datalogger_ref = attr_value(&e, "datalogger", FORMAT, path)?;
                        let (loc_code, loc_lat, loc_lon, loc_elev) = match cur_loc.as_ref() {
                            Some(loc) => (
                                loc.code.clone(),
                                loc.latitude.unwrap_or(sta.latitude),
                                loc.longitude.unwrap_or(sta.longitude),
                                loc.elevation.unwrap_or(sta.elevation),
                            ),
                            None => (String::new(), sta.latitude, sta.longitude, sta.elevation),
                        };
                        cur_stream = Some(RawStream {
                            location: loc_code,
                            code,
                            latitude: loc_lat,
                            longitude: loc_lon,
                            elevation: loc_elev,
                            depth: 0.0,
                            azimuth: 0.0,
                            dip: 0.0,
                            sample_rate: None,
                            sample_rate_num: None,
                            sample_rate_den: None,
                            gain: None,
                            gain_unit: String::new(),
                            sensor_ref,
                            datalogger_ref,
                            start: None,
                            end: None,
                        });
                    }
                    _ => {}
                }

                stack.push(name);
            }
            Ok(Event::Empty(e)) => {
                let local = e.local_name();
                let name = local.as_ref();
                if !saw_root && (name == "seiscomp" || name == "Inventory") {
                    saw_root = true;
                }
            }
            Ok(Event::Text(e)) => {
                text_buf.push_str(&e.xml10_content());
            }
            Ok(Event::CData(e)) => {
                text_buf.push_str(&e.xml10_content());
            }
            Ok(Event::GeneralRef(e)) => {
                decode_general_ref(&e, FORMAT, path, &mut text_buf)?;
            }
            Ok(Event::End(e)) => {
                let local = e.local_name();
                let end_name = local.as_ref();
                let expected = stack.pop();
                if expected.as_deref() != Some(end_name) {
                    return Err(InventoryError::Parse {
                        format: FORMAT,
                        path: path.to_path_buf(),
                        reason: format!("mismatched closing tag </{end_name}>"),
                    });
                }

                let parent = stack.last().map(String::as_str);
                let trimmed = text_buf.trim();

                if let Some((_, sensor)) = cur_sensor.as_mut() {
                    if parent == Some("sensor") {
                        match end_name {
                            "name" if !trimmed.is_empty() => sensor.name = trimmed.to_string(),
                            "description" if !trimmed.is_empty() => {
                                sensor.description = trimmed.to_string()
                            }
                            "model" if !trimmed.is_empty() => sensor.model = trimmed.to_string(),
                            "unit" if !trimmed.is_empty() => sensor.unit = trimmed.to_string(),
                            _ => {}
                        }
                    }
                } else if let Some((_, dl)) = cur_datalogger.as_mut() {
                    if parent == Some("datalogger") && end_name == "gain" && !trimmed.is_empty() {
                        dl.gain = Some(parse_f64(trimmed, "gain", FORMAT, path)?);
                    }
                } else if let Some(stream) = cur_stream.as_mut() {
                    if parent == Some("stream") && !trimmed.is_empty() {
                        match end_name {
                            "start" => stream.start = Some(trimmed.to_string()),
                            "end" => stream.end = Some(trimmed.to_string()),
                            "depth" => stream.depth = parse_f64(trimmed, "depth", FORMAT, path)?,
                            "azimuth" => {
                                stream.azimuth = parse_f64(trimmed, "azimuth", FORMAT, path)?
                            }
                            "dip" => stream.dip = parse_f64(trimmed, "dip", FORMAT, path)?,
                            "sampleRate" => {
                                stream.sample_rate =
                                    Some(parse_f64(trimmed, "sampleRate", FORMAT, path)?)
                            }
                            "sampleRateNumerator" => {
                                stream.sample_rate_num =
                                    Some(parse_f64(trimmed, "sampleRateNumerator", FORMAT, path)?)
                            }
                            "sampleRateDenominator" => {
                                stream.sample_rate_den =
                                    Some(parse_f64(trimmed, "sampleRateDenominator", FORMAT, path)?)
                            }
                            "gain" => stream.gain = Some(parse_f64(trimmed, "gain", FORMAT, path)?),
                            "gainUnit" => stream.gain_unit = trimmed.to_string(),
                            "sensor" => stream.sensor_ref = Some(trimmed.to_string()),
                            "datalogger" => stream.datalogger_ref = Some(trimmed.to_string()),
                            _ => {}
                        }
                    }
                } else if let Some(loc) = cur_loc.as_mut() {
                    if parent == Some("sensorLocation") && !trimmed.is_empty() {
                        match end_name {
                            "latitude" => {
                                loc.latitude = Some(parse_f64(trimmed, "latitude", FORMAT, path)?)
                            }
                            "longitude" => {
                                loc.longitude = Some(parse_f64(trimmed, "longitude", FORMAT, path)?)
                            }
                            "elevation" => {
                                loc.elevation = Some(parse_f64(trimmed, "elevation", FORMAT, path)?)
                            }
                            _ => {}
                        }
                    }
                } else if let Some(sta) = cur_sta.as_mut() {
                    if parent == Some("station") && !trimmed.is_empty() {
                        match end_name {
                            "start" => sta.start = Some(trimmed.to_string()),
                            "end" => sta.end = Some(trimmed.to_string()),
                            "description" => sta.site_name = trimmed.to_string(),
                            "place" if sta.site_name.is_empty() => {
                                sta.site_name = trimmed.to_string()
                            }
                            "latitude" => {
                                sta.latitude = parse_f64(trimmed, "latitude", FORMAT, path)?
                            }
                            "longitude" => {
                                sta.longitude = parse_f64(trimmed, "longitude", FORMAT, path)?
                            }
                            "elevation" => {
                                sta.elevation = parse_f64(trimmed, "elevation", FORMAT, path)?
                            }
                            _ => {}
                        }
                    }
                } else if let Some(net) = cur_net.as_mut() {
                    match (parent, end_name) {
                        (Some("network"), "start") if !trimmed.is_empty() => {
                            net.start = Some(trimmed.to_string())
                        }
                        (Some("network"), "end") if !trimmed.is_empty() => {
                            net.end = Some(trimmed.to_string())
                        }
                        (Some("network"), "description") if !trimmed.is_empty() => {
                            net.description = Some(trimmed.to_string())
                        }
                        _ => {}
                    }
                }

                match end_name {
                    "sensor" if cur_stream.is_none() => {
                        if let Some((id, sensor)) = cur_sensor.take() {
                            sensors.insert(id, sensor);
                        }
                    }
                    "datalogger" if cur_stream.is_none() => {
                        if let Some((id, dl)) = cur_datalogger.take() {
                            dataloggers.insert(id, dl);
                        }
                    }
                    "stream" => {
                        if let (Some(sta), Some(stream)) = (cur_sta.as_mut(), cur_stream.take()) {
                            sta.streams.push(stream);
                        }
                    }
                    "sensorLocation" => {
                        cur_loc = None;
                    }
                    "station" => {
                        if let (Some(net), Some(sta)) = (cur_net.as_mut(), cur_sta.take()) {
                            net.stations.push(sta);
                        }
                    }
                    "network" => {
                        if let Some(net) = cur_net.take() {
                            networks.push(net);
                        }
                    }
                    _ => {}
                }

                text_buf.clear();
            }
            Ok(Event::Eof) => break,
            Err(err) => {
                return Err(InventoryError::Parse {
                    format: FORMAT,
                    path: path.to_path_buf(),
                    reason: format!("XML parse error: {err}"),
                });
            }
            _ => {}
        }
    }

    if !stack.is_empty() {
        return Err(InventoryError::Parse {
            format: FORMAT,
            path: path.to_path_buf(),
            reason: format!("unclosed XML element(s): {}", stack.join(", ")),
        });
    }
    if !saw_root {
        return Err(InventoryError::Parse {
            format: FORMAT,
            path: path.to_path_buf(),
            reason: "missing <seiscomp> or <Inventory> root element".to_string(),
        });
    }

    let mut snapshot = InventorySnapshot::empty("files");
    for net in networks {
        let mut resolved_stations = Vec::with_capacity(net.stations.len());
        for sta in net.stations {
            let mut channels = Vec::with_capacity(sta.streams.len());
            for stream in sta.streams {
                let sensor_meta = stream.sensor_ref.as_deref().and_then(|id| sensors.get(id));
                let dl_meta = stream
                    .datalogger_ref
                    .as_deref()
                    .and_then(|id| dataloggers.get(id));

                let sample_rate = match stream.sample_rate {
                    Some(r) => r,
                    None => match (stream.sample_rate_num, stream.sample_rate_den) {
                        (Some(num), Some(den)) if den != 0.0 => num / den,
                        _ => 0.0,
                    },
                };

                let sensor_description = sensor_meta
                    .map(SensorMeta::resolved_description)
                    .unwrap_or_default();
                let gain_units = if !stream.gain_unit.is_empty() {
                    stream.gain_unit
                } else {
                    sensor_meta.map(|s| s.unit.clone()).unwrap_or_default()
                };
                let stage_gain = stream
                    .gain
                    .or_else(|| dl_meta.and_then(|d| d.gain))
                    .unwrap_or(0.0);

                channels.push(Channel {
                    location: stream.location,
                    code: stream.code,
                    latitude: stream.latitude,
                    longitude: stream.longitude,
                    elevation: stream.elevation,
                    depth: stream.depth,
                    azimuth: stream.azimuth,
                    dip: stream.dip,
                    sample_rate,
                    sensor_description,
                    stage_gain,
                    gain_units,
                    start: stream.start,
                    end: stream.end,
                });
            }

            resolved_stations.push(Station {
                network: sta.network,
                code: sta.code,
                latitude: sta.latitude,
                longitude: sta.longitude,
                elevation: sta.elevation,
                site_name: sta.site_name,
                start: sta.start,
                end: sta.end,
                channels,
            });
        }

        snapshot.networks.push(Network {
            code: net.code,
            description: net.description,
            start: net.start,
            end: net.end,
            stations: resolved_stations,
        });
    }

    Ok(snapshot)
}
