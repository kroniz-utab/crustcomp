use std::fs;
use std::path::Path;
use std::process::Command;

use serde_json::Value;
use tempfile::TempDir;

fn crustcomp_bin() -> &'static str {
    env!("CARGO_BIN_EXE_crustcomp")
}

fn write_file(path: &Path, contents: &[u8]) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("create parent directories");
    }
    fs::write(path, contents).expect("write test fixture file");
}

fn stationxml_fixture() -> &'static str {
    r#"<?xml version="1.0" encoding="UTF-8"?>
<FDSNStationXML xmlns="http://www.fdsn.org/xml/station/1" schemaVersion="1.1">
  <Source>IRIS-DMC</Source>
  <Created>2026-01-01T00:00:00Z</Created>
  <Network code="IU" startDate="1988-01-01T00:00:00Z">
    <Description>Global Seismograph Network (GSN - IRIS/USGS)</Description>
    <Station code="ANMO" startDate="2008-06-30T20:00:00Z">
      <Latitude>34.94591</Latitude>
      <Longitude>-106.4572</Longitude>
      <Elevation>1820.0</Elevation>
      <Site>
        <Name>Albuquerque, New Mexico, USA</Name>
      </Site>
      <Channel code="BHZ" locationCode="00" startDate="2008-06-30T20:00:00Z">
        <Latitude>34.94591</Latitude>
        <Longitude>-106.4572</Longitude>
        <Elevation>1820.0</Elevation>
        <Depth>100.0</Depth>
        <Azimuth>0.0</Azimuth>
        <Dip>-90.0</Dip>
        <SampleRate>20.0</SampleRate>
        <Sensor>
          <Description>Streckeisen STS-1V/VBB Seismometer</Description>
        </Sensor>
        <Response>
          <InstrumentSensitivity>
            <Value>3.31283e9</Value>
            <Frequency>0.02</Frequency>
            <InputUnits>
              <Name>M/S</Name>
            </InputUnits>
            <OutputUnits>
              <Name>COUNTS</Name>
            </OutputUnits>
          </InstrumentSensitivity>
        </Response>
      </Channel>
      <Channel code="BHN" locationCode="00" startDate="2008-06-30T20:00:00Z">
        <Latitude>34.94591</Latitude>
        <Longitude>-106.4572</Longitude>
        <Elevation>1820.0</Elevation>
        <Depth>100.0</Depth>
        <Azimuth>0.0</Azimuth>
        <Dip>0.0</Dip>
        <SampleRate>20.0</SampleRate>
        <Sensor>
          <Description>Streckeisen STS-1H/VBB Seismometer</Description>
        </Sensor>
        <Response>
          <InstrumentSensitivity>
            <Value>3.31283e9</Value>
            <Frequency>0.02</Frequency>
            <InputUnits>
              <Name>M/S</Name>
            </InputUnits>
          </InstrumentSensitivity>
        </Response>
      </Channel>
    </Station>
  </Network>
</FDSNStationXML>
"#
}

fn sc3ml_fixture() -> &'static str {
    r#"<?xml version="1.0" encoding="UTF-8"?>
<seiscomp xmlns="http://geofon.gfz-potsdam.de/ns/seiscomp3-schema/0.12" version="0.12">
  <Inventory>
    <sensor publicID="Sensor/STS-2">
      <name>STS-2</name>
      <description>Streckeisen STS-2 Seismometer</description>
      <unit>M/S</unit>
    </sensor>
    <datalogger publicID="Datalogger/Q330">
      <name>Q330</name>
      <gain>1.0</gain>
    </datalogger>
    <network publicID="Network/GE" code="GE">
      <start>1993-01-01T00:00:00Z</start>
      <description>GEOFON</description>
      <station publicID="Station/GE/APE" code="APE">
        <start>2001-01-01T00:00:00Z</start>
        <description>Apiranthos, Naxos, Greece</description>
        <latitude>37.0727</latitude>
        <longitude>25.523</longitude>
        <elevation>620.0</elevation>
        <sensorLocation publicID="SensorLocation/GE/APE/00" code="00">
          <latitude>37.0727</latitude>
          <longitude>25.523</longitude>
          <elevation>620.0</elevation>
          <stream code="HHZ" datalogger="Datalogger/Q330" sensor="Sensor/STS-2">
            <start>2001-01-01T00:00:00Z</start>
            <depth>0.0</depth>
            <azimuth>0.0</azimuth>
            <dip>-90.0</dip>
            <sampleRateNumerator>100</sampleRateNumerator>
            <sampleRateDenominator>1</sampleRateDenominator>
            <gain>6.29145e8</gain>
            <gainUnit>M/S</gainUnit>
          </stream>
        </sensorLocation>
      </station>
    </network>
  </Inventory>
</seiscomp>
"#
}

fn format_blockette(kind: &str, body: &str) -> String {
    let total_len = 7 + body.len();
    format!("{kind}{total_len:04}{body}")
}

fn pad_seed_record(
    seq: usize,
    rec_type: char,
    cont: char,
    payload: &str,
    rec_len: usize,
) -> Vec<u8> {
    let header = format!("{seq:06}{rec_type}{cont}");
    let mut rec = Vec::with_capacity(rec_len);
    rec.extend_from_slice(header.as_bytes());
    rec.extend_from_slice(payload.as_bytes());
    assert!(
        rec.len() <= rec_len,
        "SEED test payload exceeded record length {rec_len}: {}",
        rec.len()
    );
    rec.resize(rec_len, b' ');
    rec
}

fn dataless_seed_fixture() -> Vec<u8> {
    let rec_len = 512;
    let mut bytes = Vec::new();

    // Volume record (000001V ): Blockette 010 with logical record length exponent 09 (512 bytes)
    let b010 = format_blockette(
        "010",
        "02.4091995,001,00:00:00.0000~2030,001,00:00:00.0000~2026,001,00:00:00.0000~CrustComP~TestSEED~",
    );
    bytes.extend_from_slice(&pad_seed_record(1, 'V', ' ', &b010, rec_len));

    // Abbreviation Dictionary record (000002A ): Blockettes 033 and 034
    let b033 = format_blockette("033", "001Streckeisen STS-1 Seismometer~");
    let b034 = format_blockette("034", "001M/S~Meters per Second~");
    let abbr_payload = format!("{b033}{b034}");
    bytes.extend_from_slice(&pad_seed_record(2, 'A', ' ', &abbr_payload, rec_len));

    // Station Control record (000003S ): Blockettes 050, 052, 058
    let b050 = format_blockette(
        "050",
        "ALE   82.503300 -62.350000   60.00001000Alert, N.W.T., Canada~0003210211995,001,00:00:00~~NII",
    );
    let b052 = format_blockette(
        "052",
        "00BHZ0000001~001000 82.503300 -62.350000   60.0  0.0  0.0-90.00001092.0000E+010.0000E+000000CG~1995,001,00:00:00~~N",
    );
    let b058 = format_blockette("058", "00 3.35544E+09 2.00000E-0200");
    let sta_payload = format!("{b050}{b052}{b058}");
    bytes.extend_from_slice(&pad_seed_record(3, 'S', ' ', &sta_payload, rec_len));

    bytes
}

#[test]
fn inventory_sync_and_list_support_stationxml_sc3ml_and_dataless_seed_with_parity() {
    let temp = TempDir::new().expect("tempdir");
    let root = temp.path();

    let init = Command::new(crustcomp_bin())
        .args(["init", "--root"])
        .arg(root)
        .output()
        .expect("init");
    assert!(init.status.success());

    // Before sync, rkyv mode should fail cleanly while direct mode still succeeds (empty)
    let pre_sync_rkyv = Command::new(crustcomp_bin())
        .args(["inventory", "list", "--root"])
        .arg(root)
        .output()
        .expect("list before sync");
    assert!(!pre_sync_rkyv.status.success());

    write_file(
        &root.join("etc/inventory/iu_anmo.xml"),
        stationxml_fixture().as_bytes(),
    );
    write_file(
        &root.join("etc/inventory/ge_ape.sc3ml"),
        sc3ml_fixture().as_bytes(),
    );
    write_file(
        &root.join("etc/inventory/ii_ale.dataless"),
        &dataless_seed_fixture(),
    );

    let sync_out = Command::new(crustcomp_bin())
        .args(["inventory", "sync", "--root"])
        .arg(root)
        .output()
        .expect("inventory sync");
    assert!(
        sync_out.status.success(),
        "inventory sync failed: {}",
        String::from_utf8_lossy(&sync_out.stderr)
    );

    let cache_file = root.join("var/cache/inventory.rkyv");
    assert!(cache_file.is_file(), "var/cache/inventory.rkyv missing");
    let cache_entries: Vec<String> = fs::read_dir(root.join("var/cache"))
        .expect("read var/cache")
        .map(|entry| {
            entry
                .expect("cache dir entry")
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    assert_eq!(
        cache_entries,
        vec!["inventory.rkyv".to_string()],
        "temp file must be atomically persisted with no leftovers in var/cache"
    );

    // List via default rkyv mmap mode
    let rkyv_out = Command::new(crustcomp_bin())
        .args(["inventory", "list", "--json", "--root"])
        .arg(root)
        .output()
        .expect("inventory list rkyv");
    assert!(
        rkyv_out.status.success(),
        "inventory list rkyv failed: {}",
        String::from_utf8_lossy(&rkyv_out.stderr)
    );
    let rkyv_json: Value = serde_json::from_slice(&rkyv_out.stdout).expect("valid JSON");

    // List via direct mode and verify exact parity
    let direct_out = Command::new(crustcomp_bin())
        .args([
            "inventory",
            "list",
            "--read-mode",
            "direct",
            "--json",
            "--root",
        ])
        .arg(root)
        .output()
        .expect("inventory list direct");
    assert!(
        direct_out.status.success(),
        "inventory list direct failed: {}",
        String::from_utf8_lossy(&direct_out.stderr)
    );
    let direct_json: Value = serde_json::from_slice(&direct_out.stdout).expect("valid JSON");

    assert_eq!(
        rkyv_json["stations"], direct_json["stations"],
        "rkyv and direct readers must produce identical station payloads"
    );

    let stations = rkyv_json["stations"].as_array().expect("stations array");
    assert_eq!(stations.len(), 3);

    let find_sta = |net: &str, code: &str| -> &Value {
        stations
            .iter()
            .find(|s| s["network"] == net && s["code"] == code)
            .unwrap_or_else(|| panic!("missing station {net}.{code}"))
    };

    // StationXML assertions
    let anmo = find_sta("IU", "ANMO");
    assert_eq!(anmo["site_name"], "Albuquerque, New Mexico, USA");
    assert!((anmo["latitude"].as_f64().unwrap() - 34.94591).abs() < 1e-5);
    let anmo_chans = anmo["channels"].as_array().unwrap();
    assert_eq!(anmo_chans.len(), 2);
    assert_eq!(anmo_chans[0]["location"], "00");
    assert_eq!(anmo_chans[0]["sample_rate"], 20.0);
    assert_eq!(anmo_chans[0]["gain_units"], "M/S");

    // SC3ML assertions
    let ape = find_sta("GE", "APE");
    assert_eq!(ape["site_name"], "Apiranthos, Naxos, Greece");
    let ape_chans = ape["channels"].as_array().unwrap();
    assert_eq!(ape_chans.len(), 1);
    assert_eq!(ape_chans[0]["code"], "HHZ");
    assert_eq!(ape_chans[0]["sample_rate"], 100.0);
    assert_eq!(
        ape_chans[0]["sensor_description"],
        "Streckeisen STS-2 Seismometer"
    );
    assert_eq!(ape_chans[0]["gain_units"], "M/S");

    // Dataless SEED assertions
    let ale = find_sta("II", "ALE");
    assert_eq!(ale["site_name"], "Alert, N.W.T., Canada");
    let ale_chans = ale["channels"].as_array().unwrap();
    assert_eq!(ale_chans.len(), 1);
    assert_eq!(ale_chans[0]["location"], "00");
    assert_eq!(ale_chans[0]["code"], "BHZ");
    assert_eq!(ale_chans[0]["sample_rate"], 20.0);
    assert_eq!(
        ale_chans[0]["sensor_description"],
        "Streckeisen STS-1 Seismometer"
    );
    assert_eq!(ale_chans[0]["gain_units"], "M/S");
    assert!((ale_chans[0]["stage_gain"].as_f64().unwrap() - 3.35544e9).abs() < 1.0);

    // Filter by --station NET.STA
    let filtered = Command::new(crustcomp_bin())
        .args([
            "inventory",
            "list",
            "--station",
            "GE.APE",
            "--json",
            "--root",
        ])
        .arg(root)
        .output()
        .expect("filtered list");
    assert!(filtered.status.success());
    let filtered_json: Value = serde_json::from_slice(&filtered.stdout).expect("valid JSON");
    let filtered_stations = filtered_json["stations"].as_array().unwrap();
    assert_eq!(filtered_stations.len(), 1);
    assert_eq!(filtered_stations[0]["network"], "GE");
    assert_eq!(filtered_stations[0]["code"], "APE");
}

#[test]
fn inventory_sync_rejects_corrupt_files_without_clobbering_existing_cache() {
    let temp = TempDir::new().expect("tempdir");
    let root = temp.path();

    assert!(
        Command::new(crustcomp_bin())
            .args(["init", "--root"])
            .arg(root)
            .status()
            .expect("init")
            .success()
    );

    write_file(
        &root.join("etc/inventory/iu_anmo.xml"),
        stationxml_fixture().as_bytes(),
    );
    assert!(
        Command::new(crustcomp_bin())
            .args(["inventory", "sync", "--root"])
            .arg(root)
            .status()
            .expect("initial sync")
            .success()
    );

    let cache_before = fs::read(root.join("var/cache/inventory.rkyv")).expect("read initial cache");

    // Introduce a corrupt file in etc/inventory/
    write_file(
        &root.join("etc/inventory/broken.xml"),
        b"<FDSNStationXML><unclosed>",
    );
    let bad_sync = Command::new(crustcomp_bin())
        .args(["inventory", "sync", "--root"])
        .arg(root)
        .output()
        .expect("bad sync");
    assert!(!bad_sync.status.success());

    let cache_after =
        fs::read(root.join("var/cache/inventory.rkyv")).expect("read preserved cache");
    assert_eq!(
        cache_before, cache_after,
        "failed sync must preserve previous valid cache"
    );
}

#[test]
fn inventory_sync_handles_subdirs_entities_epochs_and_concurrent_syncs() {
    let temp = TempDir::new().expect("tempdir");
    let root = temp.path();

    assert!(
        Command::new(crustcomp_bin())
            .args(["init", "--root"])
            .arg(root)
            .status()
            .expect("init")
            .success()
    );

    // Subdirectory StationXML with XML entities + multi-epoch station
    let subdir_stationxml = r#"<?xml version="1.0" encoding="UTF-8"?>
<FDSNStationXML xmlns="http://www.fdsn.org/xml/station/1" schemaVersion="1.1">
  <Network code="IU" startDate="1988-01-01T00:00:00Z">
    <Description>  IRIS &amp; USGS &apos;Network&apos;  </Description>
    <Station code="ANMO" startDate="1989-08-29T00:00:00Z" endDate="2008-06-30T20:00:00Z">
      <Latitude>34.945</Latitude>
      <Longitude>-106.457</Longitude>
      <Elevation>1820.0</Elevation>
      <Site><Name>Historical Albuquerque</Name></Site>
      <Channel code="BHZ" locationCode="00" startDate="1989-08-29T00:00:00Z">
        <SampleRate>10.0</SampleRate>
      </Channel>
    </Station>
    <Station code="ANMO" startDate="2008-06-30T20:00:00Z">
      <Latitude>34.94591</Latitude>
      <Longitude>-106.4572</Longitude>
      <Elevation>1820.0</Elevation>
      <Site><Name>M&#252;nchen &amp; O&apos;Connor Active</Name></Site>
      <Channel code="BHZ" locationCode="00" startDate="2008-06-30T20:00:00Z">
        <SampleRate>20.0</SampleRate>
        <Sensor><Description>STS-1 &amp; Q330</Description></Sensor>
      </Channel>
    </Station>
  </Network>
</FDSNStationXML>"#;

    // Nested subdirectory SC3ML with entities + dot-directory decoy that must be skipped
    let subdir_sc3ml = r#"<?xml version="1.0" encoding="UTF-8"?>
<seiscomp xmlns="http://geofon.gfz-potsdam.de/ns/seiscomp3-schema/0.12" version="0.12">
  <Inventory>
    <sensor publicID="Sensor/STS-2">
      <description>  Streckeisen &amp; Partners &apos;STS-2&apos;  </description>
      <unit>M/S</unit>
    </sensor>
    <network publicID="Network/GE" code="GE">
      <station publicID="Station/GE/MUC" code="MUC">
        <start>2020-01-01T00:00:00Z</start>
        <description>  M&#252;nchen &amp; Bayern  </description>
        <latitude>48.1351</latitude>
        <longitude>11.5820</longitude>
        <elevation>519.0</elevation>
        <sensorLocation publicID="SensorLocation/GE/MUC/00" code="00">
          <stream code="HHZ" sensor="Sensor/STS-2">
            <sampleRateNumerator>100</sampleRateNumerator>
            <sampleRateDenominator>1</sampleRateDenominator>
            <gain>5.0e8</gain>
          </stream>
        </sensorLocation>
      </station>
    </network>
  </Inventory>
</seiscomp>"#;

    write_file(
        &root.join("etc/inventory/imported/fdsn/iu_anmo.xml"),
        subdir_stationxml.as_bytes(),
    );
    write_file(
        &root.join("etc/inventory/imported/sc3ml/ge_muc.sc3ml"),
        subdir_sc3ml.as_bytes(),
    );
    write_file(&root.join("etc/inventory/.hidden/broken.xml"), b"<broken>");

    // Run concurrent CLI sync processes
    let mut children = Vec::new();
    for _ in 0..4 {
        children.push(
            Command::new(crustcomp_bin())
                .args(["inventory", "sync", "--root"])
                .arg(root)
                .spawn()
                .expect("spawn concurrent sync"),
        );
    }
    for mut child in children {
        let status = child.wait().expect("wait for sync");
        assert!(status.success(), "concurrent inventory sync failed");
    }

    let cache_entries: Vec<String> = fs::read_dir(root.join("var/cache"))
        .expect("read var/cache")
        .map(|e| e.expect("entry").file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(cache_entries, vec!["inventory.rkyv".to_string()]);

    // Query active epoch via --station IU.ANMO in both rkyv and direct modes
    for extra_args in [vec![], vec!["--read-mode", "direct"]] {
        let mut args = vec!["inventory", "list", "--station", "IU.ANMO", "--json"];
        args.extend(extra_args);
        args.push("--root");
        let out = Command::new(crustcomp_bin())
            .args(&args)
            .arg(root)
            .output()
            .expect("list IU.ANMO");
        assert!(out.status.success());
        let json: Value = serde_json::from_slice(&out.stdout).expect("valid JSON");
        let stations = json["stations"].as_array().unwrap();
        assert_eq!(stations.len(), 1);
        assert_eq!(stations[0]["site_name"], "München & O'Connor Active");
        assert_eq!(stations[0]["channels"][0]["sample_rate"], 20.0);
        assert_eq!(
            stations[0]["channels"][0]["sensor_description"],
            "STS-1 & Q330"
        );
    }

    // Verify SC3ML entity decoding
    let ge_out = Command::new(crustcomp_bin())
        .args([
            "inventory",
            "list",
            "--station",
            "GE.MUC",
            "--json",
            "--root",
        ])
        .arg(root)
        .output()
        .expect("list GE.MUC");
    assert!(ge_out.status.success());
    let ge_json: Value = serde_json::from_slice(&ge_out.stdout).expect("valid JSON");
    let ge_sta = &ge_json["stations"].as_array().unwrap()[0];
    assert_eq!(ge_sta["site_name"], "München & Bayern");
    assert_eq!(
        ge_sta["channels"][0]["sensor_description"],
        "Streckeisen & Partners 'STS-2'"
    );
}

fn rich_stationxml_fixture(net: &str, sta: &str, restricted: &str) -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<FDSNStationXML xmlns="http://www.fdsn.org/xml/station/1" schemaVersion="1.1">
  <Source>IRIS-DMC</Source>
  <Created>2026-01-01T00:00:00Z</Created>
  <Network code="{net}" startDate="1988-01-01T00:00:00Z">
    <Station code="{sta}" restrictedStatus="{restricted}" sourceID="FDSN:{net}_{sta}" startDate="2008-06-30T20:00:00Z">
      <Latitude>34.94591</Latitude>
      <Longitude>-106.4572</Longitude>
      <Elevation>1820.0</Elevation>
      <Site><Name>Albuquerque</Name></Site>
      <Channel code="BHZ" locationCode="00" restrictedStatus="{restricted}" sourceID="FDSN:{net}_{sta}_00_B_H_Z" startDate="2008-06-30T20:00:00Z">
        <Latitude>34.94591</Latitude>
        <Longitude>-106.4572</Longitude>
        <Elevation>1820.0</Elevation>
        <Depth>100.0</Depth>
        <Azimuth>0.0</Azimuth>
        <Dip>-90.0</Dip>
        <SampleRate>20.0</SampleRate>
        <Sensor><Description>Streckeisen STS-1</Description></Sensor>
        <Response>
          <InstrumentSensitivity>
            <Value>3.31283e9</Value>
            <Frequency>0.02</Frequency>
            <InputUnits><Name>M/S</Name></InputUnits>
            <OutputUnits><Name>COUNTS</Name></OutputUnits>
          </InstrumentSensitivity>
          <Stage number="1">
            <PolesZeros>
              <InputUnits><Name>M/S</Name></InputUnits>
              <OutputUnits><Name>V</Name></OutputUnits>
              <PzTransferFunctionType>LAPLACE (RADIANS/SECOND)</PzTransferFunctionType>
              <NormalizationFactor>1.0</NormalizationFactor>
              <NormalizationFrequency>0.02</NormalizationFrequency>
              <Pole number="0"><Real>-0.01234</Real><Imaginary>0.01234</Imaginary></Pole>
            </PolesZeros>
            <StageGain><Value>1500.0</Value><Frequency>0.02</Frequency></StageGain>
          </Stage>
        </Response>
      </Channel>
    </Station>
  </Network>
</FDSNStationXML>
"#
    )
}

fn seed_dangling_b060_fixture() -> Vec<u8> {
    let rec_len = 512;
    let mut bytes = Vec::new();
    let b010 = format_blockette(
        "010",
        "02.4091995,001,00:00:00.0000~2030,001,00:00:00.0000~2026,001,00:00:00.0000~CrustComP~Dangling~",
    );
    bytes.extend_from_slice(&pad_seed_record(1, 'V', ' ', &b010, rec_len));
    let b033 = format_blockette("033", "001STS-1~");
    let b034 = format_blockette("034", "001M/S~Meters per Second~");
    bytes.extend_from_slice(&pad_seed_record(
        2,
        'A',
        ' ',
        &format!("{b033}{b034}"),
        rec_len,
    ));
    let b050 = format_blockette(
        "050",
        "DANG  10.000000  20.000000  100.00001000Dangling~0003210211995,001,00:00:00~~NXX",
    );
    let b052 = format_blockette(
        "052",
        "00BHZ0000001~001000 10.000000  20.000000  100.0  0.0  0.0-90.00001092.0000E+010.0000E+000000CG~1995,001,00:00:00~~N",
    );
    let b060 = format_blockette("060", "01019999");
    bytes.extend_from_slice(&pad_seed_record(
        3,
        'S',
        ' ',
        &format!("{b050}{b052}{b060}"),
        rec_len,
    ));
    bytes
}

#[test]
fn inventory_sync_and_list_with_responses_support_json_text_and_direct_fallback() {
    let temp = TempDir::new().expect("tempdir");
    let root = temp.path();

    assert!(
        Command::new(crustcomp_bin())
            .args(["init", "--root"])
            .arg(root)
            .status()
            .expect("init")
            .success()
    );

    write_file(
        &root.join("etc/inventory/iu_priv.xml"),
        rich_stationxml_fixture("IU", "PRIV", "closed").as_bytes(),
    );

    // Default sync writes ONLY inventory.rkyv.
    assert!(
        Command::new(crustcomp_bin())
            .args(["inventory", "sync", "--root"])
            .arg(root)
            .status()
            .expect("default sync")
            .success()
    );
    assert!(root.join("var/cache/inventory.rkyv").is_file());
    assert!(!root.join("var/cache/inventory-responses.rkyv").exists());

    // `list --with-responses` in rkyv mode fails clearly with sync instruction, while direct succeeds.
    let missing_resp_rkyv = Command::new(crustcomp_bin())
        .args(["inventory", "list", "--with-responses", "--root"])
        .arg(root)
        .output()
        .expect("list --with-responses missing cache");
    assert!(!missing_resp_rkyv.status.success());
    let stderr_msg = String::from_utf8_lossy(&missing_resp_rkyv.stderr);
    assert!(
        stderr_msg.contains("--with-responses"),
        "expected --with-responses hint in stderr, got: {stderr_msg}"
    );

    let direct_fallback = Command::new(crustcomp_bin())
        .args([
            "inventory",
            "list",
            "--with-responses",
            "--read-mode",
            "direct",
            "--json",
            "--root",
        ])
        .arg(root)
        .output()
        .expect("list --with-responses direct");
    assert!(
        direct_fallback.status.success(),
        "direct fallback failed: {}",
        String::from_utf8_lossy(&direct_fallback.stderr)
    );

    // Sync with `--with-responses` writes both caches.
    let sync_resp = Command::new(crustcomp_bin())
        .args(["inventory", "sync", "--with-responses", "--root"])
        .arg(root)
        .output()
        .expect("sync --with-responses");
    assert!(
        sync_resp.status.success(),
        "sync --with-responses failed: {}",
        String::from_utf8_lossy(&sync_resp.stderr)
    );
    assert!(root.join("var/cache/inventory.rkyv").is_file());
    assert!(root.join("var/cache/inventory-responses.rkyv").is_file());

    // Compare `list --with-responses --json` across rkyv and direct modes.
    let rkyv_resp_out = Command::new(crustcomp_bin())
        .args(["inventory", "list", "--with-responses", "--json", "--root"])
        .arg(root)
        .output()
        .expect("list --with-responses rkyv json");
    assert!(rkyv_resp_out.status.success());
    let rkyv_json: Value = serde_json::from_slice(&rkyv_resp_out.stdout).expect("rkyv resp json");
    let direct_json: Value =
        serde_json::from_slice(&direct_fallback.stdout).expect("direct resp json");
    assert_eq!(rkyv_json["with_responses"], true);
    assert_eq!(rkyv_json["read_mode"], "rkyv");
    assert_eq!(direct_json["read_mode"], "direct");
    assert_eq!(rkyv_json["stations"], direct_json["stations"]);

    let sta = &rkyv_json["stations"][0];
    assert_eq!(sta["restricted_status"], "closed");
    assert_eq!(sta["source_id"], "FDSN:IU_PRIV");
    let ch = &sta["channels"][0];
    assert_eq!(ch["restricted_status"], "closed");
    assert_eq!(ch["source_id"], "FDSN:IU_PRIV_00_B_H_Z");
    assert_eq!(ch["sensitivity_frequency"], 0.02);
    assert_eq!(ch["response_stage_count"], 1);
    assert_eq!(ch["response_id"], 0);
    assert_eq!(ch["gain_units"], "M/S");
    assert_eq!(ch["sensor_description"], "Streckeisen STS-1");

    // Human-readable text includes restrictedStatus, source_id, sensitivity frequency, and stages.
    let text_out = Command::new(crustcomp_bin())
        .args(["inventory", "list", "--with-responses", "--root"])
        .arg(root)
        .output()
        .expect("list --with-responses text");
    assert!(text_out.status.success());
    let text = String::from_utf8_lossy(&text_out.stdout);
    assert!(text.contains("restrictedStatus=closed"), "text: {text}");
    assert!(
        text.contains("source_id=FDSN:IU_PRIV_00_B_H_Z"),
        "text: {text}"
    );
    assert!(text.contains("sens_freq=0.0200Hz"), "text: {text}");
    assert!(text.contains("stages=1"), "text: {text}");
}

#[test]
fn inventory_sync_responses_config_default_sync_and_atomic_preservation() {
    let temp = TempDir::new().expect("tempdir");
    let root = temp.path();

    assert!(
        Command::new(crustcomp_bin())
            .args(["init", "--root"])
            .arg(root)
            .status()
            .expect("init")
            .success()
    );
    write_file(
        &root.join("etc/inventory/01_anmo.xml"),
        rich_stationxml_fixture("IU", "ANMO", "open").as_bytes(),
    );

    // Enable `[inventory].sync_responses = true` -> default `sync` builds both caches.
    let global_toml = r#"[node]
id = "test-node"

[inventory]
source = "files"
read_mode = "rkyv"
sync_responses = true

[logging]
level = "info"
"#;
    write_file(&root.join("etc/global.toml"), global_toml.as_bytes());
    let cfg_sync = Command::new(crustcomp_bin())
        .args(["inventory", "sync", "--root"])
        .arg(root)
        .output()
        .expect("config-driven sync");
    assert!(
        cfg_sync.status.success(),
        "config-driven sync failed: {}",
        String::from_utf8_lossy(&cfg_sync.stderr)
    );
    assert!(root.join("var/cache/inventory.rkyv").is_file());
    assert!(root.join("var/cache/inventory-responses.rkyv").is_file());

    // Disable `sync_responses`, add a second station, run default `sync`:
    // `inventory.rkyv` updates to 2 stations while `inventory-responses.rkyv` remains at 1 station.
    let global_toml_off = global_toml.replace("sync_responses = true", "sync_responses = false");
    write_file(&root.join("etc/global.toml"), global_toml_off.as_bytes());
    write_file(
        &root.join("etc/inventory/02_ape.xml"),
        rich_stationxml_fixture("GE", "APE", "closed").as_bytes(),
    );
    assert!(
        Command::new(crustcomp_bin())
            .args(["inventory", "sync", "--root"])
            .arg(root)
            .status()
            .expect("default sync after --with-responses")
            .success()
    );

    let primary_list: Value = serde_json::from_slice(
        &Command::new(crustcomp_bin())
            .args(["inventory", "list", "--json", "--root"])
            .arg(root)
            .output()
            .expect("primary list")
            .stdout,
    )
    .expect("primary json");
    assert_eq!(primary_list["stations"].as_array().unwrap().len(), 2);

    let stale_resp_list: Value = serde_json::from_slice(
        &Command::new(crustcomp_bin())
            .args(["inventory", "list", "--with-responses", "--json", "--root"])
            .arg(root)
            .output()
            .expect("resp list")
            .stdout,
    )
    .expect("resp json");
    assert_eq!(stale_resp_list["stations"].as_array().unwrap().len(), 1);

    // Re-sync both caches cleanly, then verify atomic preservation across malformed XML and Tier-2-only SEED failure.
    assert!(
        Command::new(crustcomp_bin())
            .args(["inventory", "sync", "--with-responses", "--root"])
            .arg(root)
            .status()
            .expect("resync both")
            .success()
    );
    let inv_before = fs::read(root.join("var/cache/inventory.rkyv")).expect("inv_before");
    let resp_before =
        fs::read(root.join("var/cache/inventory-responses.rkyv")).expect("resp_before");

    // 1) Malformed XML preserves both caches.
    let broken_xml = root.join("etc/inventory/99_broken.xml");
    write_file(&broken_xml, b"<FDSNStationXML><unclosed>");
    let bad_xml_sync = Command::new(crustcomp_bin())
        .args(["inventory", "sync", "--with-responses", "--root"])
        .arg(root)
        .output()
        .expect("bad xml sync");
    assert!(!bad_xml_sync.status.success());
    assert_eq!(
        fs::read(root.join("var/cache/inventory.rkyv")).unwrap(),
        inv_before
    );
    assert_eq!(
        fs::read(root.join("var/cache/inventory-responses.rkyv")).unwrap(),
        resp_before
    );
    fs::remove_file(&broken_xml).expect("remove broken xml");

    // 2) Tier-2-only SEED dangling Blockette 060 preserves BOTH inventory.rkyv and inventory-responses.rkyv.
    let bad_seed = root.join("etc/inventory/99_dangling.dataless");
    write_file(&bad_seed, &seed_dangling_b060_fixture());
    let bad_seed_sync = Command::new(crustcomp_bin())
        .args(["inventory", "sync", "--with-responses", "--root"])
        .arg(root)
        .output()
        .expect("bad seed sync");
    assert!(!bad_seed_sync.status.success());
    assert_eq!(
        fs::read(root.join("var/cache/inventory.rkyv")).unwrap(),
        inv_before
    );
    assert_eq!(
        fs::read(root.join("var/cache/inventory-responses.rkyv")).unwrap(),
        resp_before
    );
}
