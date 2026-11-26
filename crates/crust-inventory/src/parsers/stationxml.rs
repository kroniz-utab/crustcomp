use std::path::Path;

use quick_xml::Reader;
use quick_xml::events::Event;

use crate::error::InventoryError;
use crate::model::{Channel, InventorySnapshot, Network, Station};
use crate::parsers::xml_util::{attr_value, decode_general_ref, parse_f64, required_attr};

const FORMAT: &str = "StationXML";

#[derive(Default)]
struct ChannelBuilder {
    location: String,
    code: String,
    latitude: Option<f64>,
    longitude: Option<f64>,
    elevation: Option<f64>,
    depth: f64,
    azimuth: f64,
    dip: f64,
    sample_rate: Option<f64>,
    sample_rate_num: Option<f64>,
    sample_rate_den: Option<f64>,
    sensor_description: String,
    instrument_sensitivity: Option<f64>,
    stage_gain: Option<f64>,
    gain_units: String,
    start: Option<String>,
    end: Option<String>,
}

impl ChannelBuilder {
    fn build(self, sta_lat: f64, sta_lon: f64, sta_elev: f64) -> Channel {
        let sample_rate = match self.sample_rate {
            Some(rate) => rate,
            None => match (self.sample_rate_num, self.sample_rate_den) {
                (Some(num), Some(den)) if den != 0.0 => num / den,
                _ => 0.0,
            },
        };
        let stage_gain = self
            .instrument_sensitivity
            .or(self.stage_gain)
            .unwrap_or(0.0);

        Channel {
            location: self.location,
            code: self.code,
            latitude: self.latitude.unwrap_or(sta_lat),
            longitude: self.longitude.unwrap_or(sta_lon),
            elevation: self.elevation.unwrap_or(sta_elev),
            depth: self.depth,
            azimuth: self.azimuth,
            dip: self.dip,
            sample_rate,
            sensor_description: self.sensor_description,
            stage_gain,
            gain_units: self.gain_units,
            start: self.start,
            end: self.end,
        }
    }
}

#[derive(Default)]
struct StationBuilder {
    network: String,
    code: String,
    latitude: f64,
    longitude: f64,
    elevation: f64,
    site_name: String,
    start: Option<String>,
    end: Option<String>,
    channels: Vec<Channel>,
}

impl StationBuilder {
    fn build(self) -> Station {
        Station {
            network: self.network,
            code: self.code,
            latitude: self.latitude,
            longitude: self.longitude,
            elevation: self.elevation,
            site_name: self.site_name,
            start: self.start,
            end: self.end,
            channels: self.channels,
        }
    }
}

struct NetworkBuilder {
    code: String,
    description: Option<String>,
    start: Option<String>,
    end: Option<String>,
    stations: Vec<Station>,
}

impl NetworkBuilder {
    fn build(self) -> Network {
        Network {
            code: self.code,
            description: self.description,
            start: self.start,
            end: self.end,
            stations: self.stations,
        }
    }
}

pub(crate) fn parse_stationxml(
    xml: &str,
    path: &Path,
) -> Result<InventorySnapshot, InventoryError> {
    // Preserve whitespace across Text/GeneralRef boundaries; trim only on element close.
    let mut reader = Reader::from_str(xml);

    let mut snapshot = InventorySnapshot::empty("files");
    let mut stack: Vec<String> = Vec::new();
    let mut text_buf = String::new();
    let mut saw_root = false;

    let mut cur_net: Option<NetworkBuilder> = None;
    let mut cur_sta: Option<StationBuilder> = None;
    let mut cur_chan: Option<ChannelBuilder> = None;
    let mut cur_stage_num: Option<u32> = None;

    loop {
        match reader.read_event() {
            Ok(Event::Start(e)) => {
                let name = e.local_name().as_ref().to_string();
                text_buf.clear();

                if !saw_root && name == "FDSNStationXML" {
                    saw_root = true;
                }

                match name.as_str() {
                    "Network" => {
                        let code = required_attr(&e, "code", "Network", FORMAT, path)?;
                        let start = attr_value(&e, "startDate", FORMAT, path)?;
                        let end = attr_value(&e, "endDate", FORMAT, path)?;
                        cur_net = Some(NetworkBuilder {
                            code,
                            description: None,
                            start,
                            end,
                            stations: Vec::new(),
                        });
                    }
                    "Station" => {
                        let net_code =
                            cur_net.as_ref().map(|n| n.code.clone()).ok_or_else(|| {
                                InventoryError::Parse {
                                    format: FORMAT,
                                    path: path.to_path_buf(),
                                    reason: "<Station> encountered outside <Network>".to_string(),
                                }
                            })?;
                        let code = required_attr(&e, "code", "Station", FORMAT, path)?;
                        let start = attr_value(&e, "startDate", FORMAT, path)?;
                        let end = attr_value(&e, "endDate", FORMAT, path)?;
                        cur_sta = Some(StationBuilder {
                            network: net_code,
                            code,
                            start,
                            end,
                            ..StationBuilder::default()
                        });
                    }
                    "Channel" => {
                        if cur_sta.is_none() {
                            return Err(InventoryError::Parse {
                                format: FORMAT,
                                path: path.to_path_buf(),
                                reason: "<Channel> encountered outside <Station>".to_string(),
                            });
                        }
                        let code = required_attr(&e, "code", "Channel", FORMAT, path)?;
                        let location = attr_value(&e, "locationCode", FORMAT, path)?
                            .unwrap_or_default()
                            .trim()
                            .to_string();
                        let start = attr_value(&e, "startDate", FORMAT, path)?;
                        let end = attr_value(&e, "endDate", FORMAT, path)?;
                        cur_chan = Some(ChannelBuilder {
                            location,
                            code,
                            start,
                            end,
                            ..ChannelBuilder::default()
                        });
                    }
                    "Stage" => {
                        cur_stage_num = attr_value(&e, "number", FORMAT, path)?
                            .and_then(|v| v.trim().parse::<u32>().ok());
                    }
                    _ => {}
                }
                stack.push(name);
            }
            Ok(Event::Empty(e)) => {
                let local = e.local_name();
                let name = local.as_ref();
                if !saw_root && name == "FDSNStationXML" {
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
                let grandparent = stack
                    .len()
                    .checked_sub(2)
                    .and_then(|i| stack.get(i))
                    .map(String::as_str);
                let trimmed = text_buf.trim();

                if let Some(chan) = cur_chan.as_mut() {
                    match (grandparent, parent, end_name) {
                        (_, Some("Channel"), "Latitude") if !trimmed.is_empty() => {
                            chan.latitude = Some(parse_f64(trimmed, "Latitude", FORMAT, path)?);
                        }
                        (_, Some("Channel"), "Longitude") if !trimmed.is_empty() => {
                            chan.longitude = Some(parse_f64(trimmed, "Longitude", FORMAT, path)?);
                        }
                        (_, Some("Channel"), "Elevation") if !trimmed.is_empty() => {
                            chan.elevation = Some(parse_f64(trimmed, "Elevation", FORMAT, path)?);
                        }
                        (_, Some("Channel"), "Depth") if !trimmed.is_empty() => {
                            chan.depth = parse_f64(trimmed, "Depth", FORMAT, path)?;
                        }
                        (_, Some("Channel"), "Azimuth") if !trimmed.is_empty() => {
                            chan.azimuth = parse_f64(trimmed, "Azimuth", FORMAT, path)?;
                        }
                        (_, Some("Channel"), "Dip") if !trimmed.is_empty() => {
                            chan.dip = parse_f64(trimmed, "Dip", FORMAT, path)?;
                        }
                        (_, Some("Channel"), "SampleRate") if !trimmed.is_empty() => {
                            chan.sample_rate =
                                Some(parse_f64(trimmed, "SampleRate", FORMAT, path)?);
                        }
                        (_, Some("SampleRateRatio"), "NumberSamples") if !trimmed.is_empty() => {
                            chan.sample_rate_num =
                                Some(parse_f64(trimmed, "NumberSamples", FORMAT, path)?);
                        }
                        (_, Some("SampleRateRatio"), "NumberSeconds") if !trimmed.is_empty() => {
                            chan.sample_rate_den =
                                Some(parse_f64(trimmed, "NumberSeconds", FORMAT, path)?);
                        }
                        (_, Some("Sensor"), "Description") if !trimmed.is_empty() => {
                            chan.sensor_description = trimmed.to_string();
                        }
                        (_, Some("Sensor"), "Model")
                            if chan.sensor_description.is_empty() && !trimmed.is_empty() =>
                        {
                            chan.sensor_description = trimmed.to_string();
                        }
                        (_, Some("Sensor"), "Type")
                            if chan.sensor_description.is_empty() && !trimmed.is_empty() =>
                        {
                            chan.sensor_description = trimmed.to_string();
                        }
                        (Some("Response"), Some("InstrumentSensitivity"), "Value")
                            if !trimmed.is_empty() =>
                        {
                            chan.instrument_sensitivity =
                                Some(parse_f64(trimmed, "Value", FORMAT, path)?);
                        }
                        (Some("InstrumentSensitivity"), Some("InputUnits"), "Name")
                            if !trimmed.is_empty() =>
                        {
                            chan.gain_units = trimmed.to_string();
                        }
                        (Some("Stage"), Some("StageGain"), "Value")
                            if !trimmed.is_empty()
                                && (chan.stage_gain.is_none() || cur_stage_num == Some(1)) =>
                        {
                            chan.stage_gain = Some(parse_f64(trimmed, "StageGain", FORMAT, path)?);
                        }
                        _ => {}
                    }
                } else if let Some(sta) = cur_sta.as_mut() {
                    match (parent, end_name) {
                        (Some("Station"), "Latitude") if !trimmed.is_empty() => {
                            sta.latitude = parse_f64(trimmed, "Latitude", FORMAT, path)?;
                        }
                        (Some("Station"), "Longitude") if !trimmed.is_empty() => {
                            sta.longitude = parse_f64(trimmed, "Longitude", FORMAT, path)?;
                        }
                        (Some("Station"), "Elevation") if !trimmed.is_empty() => {
                            sta.elevation = parse_f64(trimmed, "Elevation", FORMAT, path)?;
                        }
                        (Some("Site"), "Name") if !trimmed.is_empty() => {
                            sta.site_name = trimmed.to_string();
                        }
                        _ => {}
                    }
                } else if let Some(net) = cur_net.as_mut() {
                    match (parent, end_name) {
                        (Some("Network"), "Description") if !trimmed.is_empty() => {
                            net.description = Some(trimmed.to_string());
                        }
                        _ => {}
                    }
                }

                match end_name {
                    "Stage" => cur_stage_num = None,
                    "Channel" => {
                        if let (Some(sta), Some(chan)) = (cur_sta.as_mut(), cur_chan.take()) {
                            sta.channels.push(chan.build(
                                sta.latitude,
                                sta.longitude,
                                sta.elevation,
                            ));
                        }
                    }
                    "Station" => {
                        if let (Some(net), Some(sta)) = (cur_net.as_mut(), cur_sta.take()) {
                            net.stations.push(sta.build());
                        }
                    }
                    "Network" => {
                        if let Some(net) = cur_net.take() {
                            snapshot.networks.push(net.build());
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
            reason: "missing <FDSNStationXML> root element".to_string(),
        });
    }

    Ok(snapshot)
}
