#![allow(dead_code)]

use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::fs;
use std::io::{ErrorKind, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, mpsc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crustcomp_sdk::ipc::{
    FrameConn, Handshake, TOPIC_EVENT, accept_tls, accept_uds, bind_uds_listener,
    tls_server_config_mtls,
};
use crustcomp_sdk::marketplace::{PluginArchiveInput, PluginManifest, build_plugin_archive_bytes};
use crustcomp_sdk::plugin::{
    ArrivalRecord, CAPABILITY_EVENT_STORE, EventBusNotification, EventErrorCode, EventIpcError,
    EventQuery, EventQueryPage, EventRecord, EventStoreHandler, EventStoreRequest,
    EventStoreResponse, EventSubscriptionFilter, MagnitudeRecord, OriginRecord,
    dispatch_event_request, expand_event_types, send_event_notification, send_event_response,
    sort_events,
};
use serde_json::Value;
use tempfile::{Builder, TempDir};

pub struct TestMtlsBundle {
    pub ca_cert_pem: String,
    pub server_cert_pem: String,
    pub server_key_pem: String,
    pub client_cert_pem: String,
    pub client_key_pem: String,
}

pub fn test_mtls_bundle() -> &'static TestMtlsBundle {
    static BUNDLE: OnceLock<TestMtlsBundle> = OnceLock::new();
    BUNDLE.get_or_init(|| {
        let mut ca_params = rcgen::CertificateParams::new(Vec::new()).expect("ca params");
        ca_params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
        ca_params
            .distinguished_name
            .push(rcgen::DnType::CommonName, "CrustComP E2E Test CA");
        let ca_key = rcgen::KeyPair::generate().expect("ca key");
        let ca_cert = ca_params.self_signed(&ca_key).expect("self-sign ca");

        let make_leaf = |sans: Vec<String>, cn: &str, eku: rcgen::ExtendedKeyUsagePurpose| {
            let mut params = rcgen::CertificateParams::new(sans).expect("leaf params");
            params
                .distinguished_name
                .push(rcgen::DnType::CommonName, cn);
            params.extended_key_usages = vec![eku];
            let key = rcgen::KeyPair::generate().expect("leaf key");
            let cert = params
                .signed_by(&key, &ca_cert, &ca_key)
                .expect("sign leaf");
            (cert.pem(), key.serialize_pem())
        };

        let (server_cert_pem, server_key_pem) = make_leaf(
            vec!["localhost".to_string(), "127.0.0.1".to_string()],
            "localhost",
            rcgen::ExtendedKeyUsagePurpose::ServerAuth,
        );
        let (client_cert_pem, client_key_pem) = make_leaf(
            Vec::new(),
            "e2e-client",
            rcgen::ExtendedKeyUsagePurpose::ClientAuth,
        );
        TestMtlsBundle {
            ca_cert_pem: ca_cert.pem(),
            server_cert_pem,
            server_key_pem,
            client_cert_pem,
            client_key_pem,
        }
    })
}

pub const FDSNWS_OVERRIDE_TOML: &str = "\
[http]
enabled = true
bind = \"127.0.0.1:0\"

[realtime]
enabled = false
";

pub const GLOBAL_SYNC_RESPONSES_TRUE_TOML: &str = "\
[node]
id = \"e2e-node\"

[inventory]
source = \"files\"
read_mode = \"rkyv\"
sync_responses = true

[logging]
level = \"info\"
";

pub const GLOBAL_SQLITE_SOURCE_TOML: &str = "\
[node]
id = \"e2e-node\"

[inventory]
source = \"sqlite\"
read_mode = \"sql\"

[logging]
level = \"info\"
";

pub fn crustcomp_bin() -> &'static str {
    env!("CARGO_BIN_EXE_crustcomp")
}

pub fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("bins dir")
        .parent()
        .expect("workspace root")
        .to_path_buf()
}

pub fn short_temp_root() -> (TempDir, PathBuf) {
    // Keep `<root>/var/run/<plugin>.sock` safely under the Linux 108-byte `sun_path` limit.
    let tmp = if env::temp_dir().as_os_str().len() >= 40 {
        Builder::new()
            .prefix("cc-e2e-")
            .tempdir_in("/tmp")
            .expect("create short tempdir in /tmp")
    } else {
        Builder::new()
            .prefix("cc-e2e-")
            .tempdir()
            .expect("create tempdir")
    };
    let root = tmp.path().join("r");
    (tmp, root)
}

pub struct SupervisorGuard {
    root: PathBuf,
}

impl SupervisorGuard {
    pub fn new(root: &Path) -> Self {
        Self {
            root: root.to_path_buf(),
        }
    }
}

impl Drop for SupervisorGuard {
    fn drop(&mut self) {
        let _ = Command::new(crustcomp_bin())
            .arg("--root")
            .arg(&self.root)
            .arg("stop")
            .output();
    }
}

pub fn run_cli(root: Option<&Path>, args: &[&str]) -> std::process::Output {
    let mut cmd = Command::new(crustcomp_bin());
    if let Some(root_dir) = root {
        cmd.arg("--root").arg(root_dir);
    }
    cmd.args(args).output().expect("execute crustcomp CLI")
}

fn dump_logs_and_status(root: &Path) -> String {
    let mut out = String::new();
    let status = run_cli(Some(root), &["status", "--json"]);
    out.push_str(&format!(
        "status(ok={}):\n{}\nstderr:\n{}\n",
        status.status.success(),
        String::from_utf8_lossy(&status.stdout),
        String::from_utf8_lossy(&status.stderr)
    ));
    let log_dir = root.join("var/log");
    if let Ok(entries) = fs::read_dir(&log_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_file() {
                let text = fs::read_to_string(&path).unwrap_or_default();
                out.push_str(&format!("--- {} ---\n{}\n", path.display(), text));
            }
        }
    }
    out
}

pub fn wait_plugins_healthy(root: &Path, names: &[&str], timeout: Duration) -> Value {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        let out = run_cli(Some(root), &["status", "--json"]);
        if out.status.success()
            && let Ok(parsed) = serde_json::from_slice::<Value>(&out.stdout)
            && let Some(plugins) = parsed["plugins"].as_array()
        {
            let all_ok = names.iter().all(|name| {
                plugins
                    .iter()
                    .any(|p| p["name"] == *name && p["state"] == "running" && p["healthy"] == true)
            });
            if all_ok {
                return parsed;
            }
        }
        thread::sleep(Duration::from_millis(50));
    }
    panic!(
        "timed out waiting for plugins {names:?} to become healthy:\n{}",
        dump_logs_and_status(root)
    );
}

pub fn parse_bound_http_addr(log_path: &Path, root: &Path, timeout: Duration) -> SocketAddr {
    let marker = "FDSNWS HTTP listener bound on http://";
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if let Ok(contents) = fs::read_to_string(log_path) {
            for line in contents.lines() {
                if let Some(idx) = line.find(marker) {
                    let rest = &line[idx + marker.len()..];
                    let addr_str = rest
                        .split(['"', ' ', '\r', '\n', ','])
                        .next()
                        .unwrap_or("")
                        .trim();
                    if let Ok(addr) = addr_str.parse::<SocketAddr>() {
                        return addr;
                    }
                }
            }
        }
        thread::sleep(Duration::from_millis(50));
    }
    panic!(
        "timed out waiting for '{marker}' in {}:\n{}",
        log_path.display(),
        dump_logs_and_status(root)
    );
}

fn decode_chunked_body(raw: &[u8]) -> String {
    let mut out = Vec::new();
    let mut rest = raw;
    while let Some(crlf) = rest.windows(2).position(|w| w == b"\r\n") {
        let size_line = std::str::from_utf8(&rest[..crlf]).unwrap_or("0");
        let hex_part = size_line.split(';').next().unwrap_or("0").trim();
        let size = usize::from_str_radix(hex_part, 16).unwrap_or(0);
        rest = &rest[crlf + 2..];
        if size == 0 || rest.len() < size {
            break;
        }
        out.extend_from_slice(&rest[..size]);
        rest = if rest.len() >= size + 2 {
            &rest[size + 2..]
        } else {
            b""
        };
    }
    String::from_utf8_lossy(&out).into_owned()
}

pub fn http_get_localhost(addr: SocketAddr, path_and_query: &str) -> (u16, String) {
    let mut stream =
        TcpStream::connect_timeout(&addr, Duration::from_secs(5)).expect("connect localhost HTTP");
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
    let req =
        format!("GET {path_and_query} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n");
    stream.write_all(req.as_bytes()).expect("write HTTP GET");

    let mut buf = Vec::new();
    stream.read_to_end(&mut buf).expect("read HTTP response");
    let hdr_end = buf
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .expect("HTTP header separator");
    let head = std::str::from_utf8(&buf[..hdr_end]).expect("UTF-8 HTTP headers");
    let status_line = head.lines().next().unwrap_or("");
    let status = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse::<u16>().ok())
        .expect("HTTP status code");
    let raw_body = &buf[hdr_end + 4..];

    let lower = head.to_ascii_lowercase();
    let body = if lower.contains("transfer-encoding: chunked") {
        decode_chunked_body(raw_body)
    } else if let Some(len_line) = lower
        .lines()
        .find(|l| l.starts_with("content-length:"))
        .and_then(|l| l.split(':').nth(1))
        .and_then(|v| v.trim().parse::<usize>().ok())
    {
        let take = len_line.min(raw_body.len());
        String::from_utf8_lossy(&raw_body[..take]).into_owned()
    } else {
        String::from_utf8_lossy(raw_body).into_owned()
    };
    (status, body)
}

pub fn mock_event_store_bin() -> &'static PathBuf {
    static BIN: OnceLock<PathBuf> = OnceLock::new();
    BIN.get_or_init(|| {
        let root = workspace_root();
        let target_dir = root.join("target").join("test-mock-event-store");
        let status = Command::new("cargo")
            .current_dir(&root)
            .args([
                "build",
                "--package",
                "crustcomp",
                "--example",
                "mock_event_store",
                "--target-dir",
            ])
            .arg(&target_dir)
            .status()
            .expect("build mock_event_store example");
        assert!(
            status.success(),
            "building mock_event_store example must succeed"
        );
        target_dir
            .join("debug")
            .join("examples")
            .join("mock_event_store")
    })
}

pub fn build_plugin_tarball(
    dir: &Path,
    name: &str,
    bin_path: &Path,
    provides: Vec<&str>,
    consumes: Vec<&str>,
    defaults_toml: Option<&str>,
) -> PathBuf {
    let bin_bytes = fs::read(bin_path).expect("read plugin binary");
    let manifest = PluginManifest {
        name: name.to_string(),
        version: "0.1.0".to_string(),
        description: Some(format!("E2E test plugin {name}")),
        entrypoint: name.to_string(),
        crustcomp_api: "^0.1.0".to_string(),
        ipc_proto: "1.0".to_string(),
        os: "linux".to_string(),
        arch: "x86_64".to_string(),
        dependencies: Vec::new(),
        provides: provides.into_iter().map(str::to_string).collect(),
        consumes: consumes.into_iter().map(str::to_string).collect(),
    };
    build_plugin_tarball_with_manifest(dir, &manifest, &bin_bytes, defaults_toml)
}

pub fn build_plugin_tarball_with_manifest(
    dir: &Path,
    manifest: &PluginManifest,
    bin_bytes: &[u8],
    defaults_toml: Option<&str>,
) -> PathBuf {
    let archive_bytes = build_plugin_archive_bytes(&PluginArchiveInput {
        manifest,
        defaults_toml,
        binary_bytes: bin_bytes,
    })
    .expect("build plugin .tar.zst");
    let archive_path = dir.join(format!("{}-{}.tar.zst", manifest.name, manifest.version));
    fs::write(&archive_path, archive_bytes).expect("write archive");
    archive_path
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SeedcrustPaths {
    pub repo_dir: PathBuf,
    pub fdsnws_bin: PathBuf,
    pub defaults_toml: PathBuf,
}

fn find_sibling_seedcrust() -> Option<(PathBuf, PathBuf)> {
    let parent = workspace_root().parent()?.to_path_buf();
    let main_repo = parent.join("seedcrust");
    let main_bin = main_repo.join("target/debug/crust-fdsnws");
    if main_repo.join("Cargo.toml").is_file() && main_bin.is_file() {
        return Some((main_repo, main_bin));
    }
    let worktree_root =
        env::var_os("HOME").map(|h| PathBuf::from(h).join(".t3/worktrees/seedcrust"));
    if let Some(worktree_root) = worktree_root
        && let Ok(entries) = fs::read_dir(&worktree_root)
    {
        let mut candidates: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with("feature-crust-fdsnws"))
            })
            .collect();
        candidates.sort();
        for dir in candidates {
            let bin = dir.join("target/debug/crust-fdsnws");
            if dir.join("Cargo.toml").is_file() && bin.is_file() {
                return Some((dir, bin));
            }
        }
    }
    None
}

pub fn resolve_seedcrust_fdsnws() -> Option<SeedcrustPaths> {
    let require = env::var("CRUSTCOMP_REQUIRE_SEEDCRUST").ok().as_deref() == Some("1");
    let env_bin = env::var("CRUST_FDSNWS_BIN")
        .ok()
        .filter(|s| !s.trim().is_empty());
    let env_dir = env::var("SEEDCRUST_FDSNWS_DIR")
        .ok()
        .filter(|s| !s.trim().is_empty());

    match resolve_seedcrust_from(
        require,
        env_bin.as_deref(),
        env_dir.as_deref(),
        find_sibling_seedcrust(),
    ) {
        Ok(paths) => paths,
        Err(msg) => panic!("{msg}"),
    }
}

pub fn resolve_seedcrust_from(
    require: bool,
    env_bin: Option<&str>,
    env_dir: Option<&str>,
    fallback: Option<(PathBuf, PathBuf)>,
) -> Result<Option<SeedcrustPaths>, String> {
    let bin_opt = env_bin.filter(|s| !s.trim().is_empty()).map(PathBuf::from);
    let dir_opt = env_dir.filter(|s| !s.trim().is_empty()).map(PathBuf::from);

    let resolved = match (bin_opt, dir_opt) {
        (Some(bin), Some(dir)) => Some((dir, bin)),
        (Some(bin), None) => bin
            .ancestors()
            .find(|a| a.join("plugins/crust-fdsnws/defaults.toml").is_file())
            .map(|a| (a.to_path_buf(), bin.clone())),
        (None, Some(dir)) => {
            let bin = dir.join("target/debug/crust-fdsnws");
            Some((dir, bin))
        }
        (None, None) => fallback,
    };

    let Some((repo_dir, fdsnws_bin)) = resolved else {
        if require {
            return Err(
                "CRUSTCOMP_REQUIRE_SEEDCRUST=1 is set, but CRUST_FDSNWS_BIN / SEEDCRUST_FDSNWS_DIR could not be resolved"
                    .to_string(),
            );
        }
        return Ok(None);
    };

    let defaults_toml = repo_dir.join("plugins/crust-fdsnws/defaults.toml");
    if !fdsnws_bin.is_file() || !repo_dir.join("Cargo.toml").is_file() || !defaults_toml.is_file() {
        if require {
            return Err(format!(
                "CRUSTCOMP_REQUIRE_SEEDCRUST=1 requires valid seedcrust paths: repo={}, bin={}, defaults={}",
                repo_dir.display(),
                fdsnws_bin.display(),
                defaults_toml.display()
            ));
        }
        return Ok(None);
    }

    Ok(Some(SeedcrustPaths {
        repo_dir,
        fdsnws_bin,
        defaults_toml,
    }))
}

pub fn fix_stxml_01() -> &'static str {
    r#"<?xml version="1.0" encoding="UTF-8"?>
<FDSNStationXML xmlns="http://www.fdsn.org/xml/station/1" schemaVersion="1.2">
  <Source>IRIS-DMC</Source>
  <Created>2026-01-01T00:00:00Z</Created>
  <Network code="IU" startDate="1988-01-01T00:00:00Z" restrictedStatus="open" sourceID="FDSN:IU" alternateCode="GSN" historicalCode="WWSSN">
    <Description>Global Seismograph Network</Description>
    <Identifier type="DOI">10.7914/SN/IU</Identifier>
    <Operator>
      <Agency>USGS</Agency>
      <Contact><Name>Net Ops</Name><Email>ops@usgs.gov</Email></Contact>
      <WebSite>https://usgs.gov</WebSite>
    </Operator>
    <Comment id="1" subject="NetworkNote">
      <Value>Global seismograph network</Value>
      <BeginEffectiveTime>2020-01-01T00:00:00Z</BeginEffectiveTime>
      <EndEffectiveTime>2030-01-01T00:00:00Z</EndEffectiveTime>
      <Author><Name>Ops</Name></Author>
    </Comment>
    <Station code="ANMO" startDate="2008-06-30T20:00:00Z" restrictedStatus="open">
      <Latitude>34.94591</Latitude>
      <Longitude>-106.4572</Longitude>
      <Elevation>1820.0</Elevation>
      <WaterLevel>15.5</WaterLevel>
      <Vault>Borehole 100m</Vault>
      <Geology>Granite</Geology>
      <CreationDate>1989-08-29T00:00:00Z</CreationDate>
      <Site><Name>Albuquerque, New Mexico</Name></Site>
      <Equipment resourceId="Equip/V1">
        <Type>Vault</Type>
        <Description>Borehole vault</Description>
        <Manufacturer>Kinemetrics</Manufacturer>
        <Model>V1</Model>
        <SerialNumber>SN-1</SerialNumber>
      </Equipment>
      <Channel code="BHZ" locationCode="00" startDate="2008-06-30T20:00:00Z" restrictedStatus="open" sourceID="FDSN:IU_ANMO_00_B_H_Z">
        <Latitude>34.94591</Latitude>
        <Longitude>-106.4572</Longitude>
        <Elevation>1820.0</Elevation>
        <Depth>100.0</Depth>
        <Azimuth>0.0</Azimuth>
        <Dip>-90.0</Dip>
        <SampleRate>20.0</SampleRate>
        <SampleRateRatio><NumberSamples>20</NumberSamples><NumberSeconds>1</NumberSeconds></SampleRateRatio>
        <ClockDrift>0.0001</ClockDrift>
        <CalibrationUnits><Name>COUNT</Name></CalibrationUnits>
        <Sensor><Description>Streckeisen STS-2</Description></Sensor>
        <DataLogger><Model>Q330</Model></DataLogger>
        <Response>
          <InstrumentSensitivity>
            <Value>3.31283e9</Value><Frequency>0.02</Frequency>
            <InputUnits><Name>M/S</Name></InputUnits>
            <OutputUnits><Name>COUNTS</Name></OutputUnits>
          </InstrumentSensitivity>
          <Stage number="1">
            <PolesZeros>
              <InputUnits><Name>M/S</Name></InputUnits>
              <OutputUnits><Name>V</Name></OutputUnits>
              <PzTransferFunctionType>LAPLACE (RADIANS/SECOND)</PzTransferFunctionType>
              <NormalizationFactor>6.28e4</NormalizationFactor>
              <NormalizationFrequency>0.02</NormalizationFrequency>
              <Zero number="0"><Real>0.0</Real><Imaginary>0.0</Imaginary></Zero>
              <Zero number="1"><Real>0.0</Real><Imaginary>0.0</Imaginary></Zero>
              <Pole number="0"><Real>-0.037</Real><Imaginary>0.037</Imaginary></Pole>
              <Pole number="1"><Real>-0.037</Real><Imaginary>-0.037</Imaginary></Pole>
              <Pole number="2"><Real>-251.3</Real><Imaginary>0.0</Imaginary></Pole>
              <Pole number="3"><Real>-131.0</Real><Imaginary>467.0</Imaginary></Pole>
            </PolesZeros>
            <StageGain><Value>1500.0</Value><Frequency>0.02</Frequency></StageGain>
          </Stage>
          <Stage number="2">
            <Coefficients>
              <InputUnits><Name>V</Name></InputUnits>
              <OutputUnits><Name>COUNTS</Name></OutputUnits>
              <CfTransferFunctionType>DIGITAL</CfTransferFunctionType>
              <Numerator number="0">1.0</Numerator>
              <Numerator number="1">0.5</Numerator>
            </Coefficients>
            <Decimation>
              <InputSampleRate>200.0</InputSampleRate>
              <Factor>10</Factor><Offset>0</Offset><Delay>0.05</Delay><Correction>0.05</Correction>
            </Decimation>
            <StageGain><Value>419430.0</Value><Frequency>0.0</Frequency></StageGain>
          </Stage>
          <Stage number="3">
            <FIR>
              <InputUnits><Name>COUNTS</Name></InputUnits>
              <OutputUnits><Name>COUNTS</Name></OutputUnits>
              <Symmetry>EVEN</Symmetry>
              <NumeratorCoefficient i="1">0.1</NumeratorCoefficient>
              <NumeratorCoefficient i="2">0.2</NumeratorCoefficient>
              <NumeratorCoefficient i="3">0.4</NumeratorCoefficient>
              <NumeratorCoefficient i="4">0.2</NumeratorCoefficient>
              <NumeratorCoefficient i="5">0.1</NumeratorCoefficient>
            </FIR>
            <Decimation>
              <InputSampleRate>20.0</InputSampleRate>
              <Factor>1</Factor><Offset>0</Offset><Delay>0.1</Delay><Correction>0.1</Correction>
            </Decimation>
            <StageGain><Value>1.0</Value><Frequency>0.02</Frequency></StageGain>
          </Stage>
        </Response>
      </Channel>
      <Channel code="BHN" locationCode="00" startDate="2008-06-30T20:00:00Z" restrictedStatus="open" sourceID="FDSN:IU_ANMO_00_B_H_N">
        <Latitude>34.94591</Latitude>
        <Longitude>-106.4572</Longitude>
        <Elevation>1820.0</Elevation>
        <Depth>100.0</Depth>
        <Azimuth>0.0</Azimuth>
        <Dip>0.0</Dip>
        <SampleRate>20.0</SampleRate>
        <SampleRateRatio><NumberSamples>20</NumberSamples><NumberSeconds>1</NumberSeconds></SampleRateRatio>
        <Sensor><Description>Streckeisen STS-2</Description></Sensor>
        <Response>
          <InstrumentSensitivity>
            <Value>3.31283e9</Value><Frequency>0.02</Frequency>
            <InputUnits><Name>M/S</Name></InputUnits>
            <OutputUnits><Name>COUNTS</Name></OutputUnits>
          </InstrumentSensitivity>
          <Stage number="1">
            <PolesZeros>
              <InputUnits><Name>M/S</Name></InputUnits>
              <OutputUnits><Name>V</Name></OutputUnits>
              <PzTransferFunctionType>LAPLACE (RADIANS/SECOND)</PzTransferFunctionType>
              <NormalizationFactor>6.28e4</NormalizationFactor>
              <NormalizationFrequency>0.02</NormalizationFrequency>
              <Zero number="0"><Real>0.0</Real><Imaginary>0.0</Imaginary></Zero>
              <Zero number="1"><Real>0.0</Real><Imaginary>0.0</Imaginary></Zero>
              <Pole number="0"><Real>-0.037</Real><Imaginary>0.037</Imaginary></Pole>
              <Pole number="1"><Real>-0.037</Real><Imaginary>-0.037</Imaginary></Pole>
              <Pole number="2"><Real>-251.3</Real><Imaginary>0.0</Imaginary></Pole>
              <Pole number="3"><Real>-131.0</Real><Imaginary>467.0</Imaginary></Pole>
            </PolesZeros>
            <StageGain><Value>1500.0</Value><Frequency>0.02</Frequency></StageGain>
          </Stage>
          <Stage number="2">
            <Coefficients>
              <InputUnits><Name>V</Name></InputUnits>
              <OutputUnits><Name>COUNTS</Name></OutputUnits>
              <CfTransferFunctionType>DIGITAL</CfTransferFunctionType>
              <Numerator number="0">1.0</Numerator>
              <Numerator number="1">0.5</Numerator>
            </Coefficients>
            <Decimation>
              <InputSampleRate>200.0</InputSampleRate>
              <Factor>10</Factor><Offset>0</Offset><Delay>0.05</Delay><Correction>0.05</Correction>
            </Decimation>
            <StageGain><Value>419430.0</Value><Frequency>0.0</Frequency></StageGain>
          </Stage>
          <Stage number="3">
            <FIR>
              <InputUnits><Name>COUNTS</Name></InputUnits>
              <OutputUnits><Name>COUNTS</Name></OutputUnits>
              <Symmetry>EVEN</Symmetry>
              <NumeratorCoefficient i="1">0.1</NumeratorCoefficient>
              <NumeratorCoefficient i="2">0.2</NumeratorCoefficient>
              <NumeratorCoefficient i="3">0.4</NumeratorCoefficient>
              <NumeratorCoefficient i="4">0.2</NumeratorCoefficient>
              <NumeratorCoefficient i="5">0.1</NumeratorCoefficient>
            </FIR>
            <Decimation>
              <InputSampleRate>20.0</InputSampleRate>
              <Factor>1</Factor><Offset>0</Offset><Delay>0.1</Delay><Correction>0.1</Correction>
            </Decimation>
            <StageGain><Value>1.0</Value><Frequency>0.02</Frequency></StageGain>
          </Stage>
        </Response>
      </Channel>
      <Channel code="BHE" locationCode="00" startDate="2008-06-30T20:00:00Z">
        <Depth>100.0</Depth>
        <Azimuth>90.0</Azimuth>
        <Dip>0.0</Dip>
        <SampleRate>20.0</SampleRate>
        <Sensor><Description>Streckeisen STS-2</Description></Sensor>
        <Response>
          <InstrumentSensitivity>
            <Value>3.31283e9</Value><Frequency>0.02</Frequency>
            <InputUnits><Name>M/S</Name></InputUnits>
            <OutputUnits><Name>COUNTS</Name></OutputUnits>
          </InstrumentSensitivity>
        </Response>
      </Channel>
      <Channel code="LDO" locationCode="10" startDate="2008-06-30T20:00:00Z" sourceID="FDSN:IU_ANMO_10_L_D_O">
        <Latitude>34.94591</Latitude>
        <Longitude>-106.4572</Longitude>
        <Elevation>1820.0</Elevation>
        <SampleRate>1.0</SampleRate>
        <Sensor><Description>Barometer</Description></Sensor>
        <Response>
          <InstrumentPolynomial>
            <InputUnits><Name>PA</Name></InputUnits>
            <OutputUnits><Name>COUNTS</Name></OutputUnits>
            <ApproximationType>MACLAURIN</ApproximationType>
            <FrequencyLowerBound>0.0</FrequencyLowerBound>
            <FrequencyUpperBound>1.0</FrequencyUpperBound>
            <ApproximationLowerBound>600.0</ApproximationLowerBound>
            <ApproximationUpperBound>1100.0</ApproximationUpperBound>
            <MaximumError>0.01</MaximumError>
            <Coefficient number="1">0.0</Coefficient>
            <Coefficient number="2">1.0</Coefficient>
          </InstrumentPolynomial>
          <Stage number="1">
            <Polynomial>
              <InputUnits><Name>PA</Name></InputUnits>
              <OutputUnits><Name>COUNTS</Name></OutputUnits>
              <ApproximationType>MACLAURIN</ApproximationType>
              <FrequencyLowerBound>0.0</FrequencyLowerBound>
              <FrequencyUpperBound>1.0</FrequencyUpperBound>
              <ApproximationLowerBound>600.0</ApproximationLowerBound>
              <ApproximationUpperBound>1100.0</ApproximationUpperBound>
              <MaximumError>0.01</MaximumError>
              <Coefficient number="1">0.0</Coefficient>
              <Coefficient number="2">1.0</Coefficient>
            </Polynomial>
          </Stage>
        </Response>
      </Channel>
      <Channel code="LHZ" locationCode="10" startDate="2008-06-30T20:00:00Z">
        <Latitude>34.94591</Latitude>
        <Longitude>-106.4572</Longitude>
        <Elevation>1820.0</Elevation>
        <SampleRate>1.0</SampleRate>
        <Sensor><Description>Streckeisen STS-2</Description></Sensor>
        <Response>
          <InstrumentSensitivity>
            <Value>1.0</Value><Frequency>0.02</Frequency>
            <InputUnits><Name>M/S</Name></InputUnits>
            <OutputUnits><Name>COUNTS</Name></OutputUnits>
          </InstrumentSensitivity>
          <Stage number="1">
            <ResponseList>
              <InputUnits><Name>M/S</Name></InputUnits>
              <OutputUnits><Name>COUNTS</Name></OutputUnits>
              <ResponseListElement><Frequency>0.02</Frequency><Amplitude>1.0</Amplitude><Phase>0.0</Phase></ResponseListElement>
              <ResponseListElement><Frequency>1.0</Frequency><Amplitude>0.95</Amplitude><Phase>-10.0</Phase></ResponseListElement>
            </ResponseList>
            <StageGain><Value>1.0</Value><Frequency>0.02</Frequency></StageGain>
          </Stage>
        </Response>
      </Channel>
    </Station>
    <Station code="PRIV" startDate="2010-01-01T00:00:00Z" restrictedStatus="closed">
      <Latitude>35.0</Latitude>
      <Longitude>-105.0</Longitude>
      <Elevation>1500.0</Elevation>
      <Site><Name>Restricted Test Station</Name></Site>
      <Channel code="HHZ" locationCode="00" startDate="2010-01-01T00:00:00Z" restrictedStatus="closed">
        <SampleRate>100.0</SampleRate>
        <Sensor><Description>STS-2</Description></Sensor>
        <Response>
          <InstrumentSensitivity>
            <Value>1.0e9</Value><Frequency>1.0</Frequency>
            <InputUnits><Name>M/S</Name></InputUnits>
            <OutputUnits><Name>COUNTS</Name></OutputUnits>
          </InstrumentSensitivity>
        </Response>
      </Channel>
    </Station>
  </Network>
  <Network code="GE" startDate="1993-01-01T00:00:00Z" restrictedStatus="open">
    <Description>GEOFON</Description>
    <Station code="APE" startDate="2001-01-01T00:00:00Z" restrictedStatus="partial">
      <Latitude>37.0689</Latitude>
      <Longitude>25.5306</Longitude>
      <Elevation>620.0</Elevation>
      <Site><Name>Apiranthos, Greece</Name></Site>
      <Channel code="HHZ" locationCode="00" startDate="2001-01-01T00:00:00Z">
        <SampleRate>100.0</SampleRate>
        <Sensor><Description>STS-2</Description></Sensor>
        <Response>
          <InstrumentSensitivity>
            <Value>6.29e8</Value><Frequency>0.02</Frequency>
            <InputUnits><Name>M/S</Name></InputUnits>
            <OutputUnits><Name>COUNTS</Name></OutputUnits>
          </InstrumentSensitivity>
        </Response>
      </Channel>
    </Station>
  </Network>
</FDSNStationXML>
"#
}

pub fn fix_stxml_01_minimal() -> &'static str {
    r#"<?xml version="1.0" encoding="UTF-8"?>
<FDSNStationXML xmlns="http://www.fdsn.org/xml/station/1" schemaVersion="1.2">
  <Source>IRIS-DMC</Source>
  <Created>2026-01-01T00:00:00Z</Created>
  <Network code="IU" startDate="1988-01-01T00:00:00Z">
    <Description>Global Seismograph Network</Description>
    <Station code="ANMO" startDate="2008-06-30T20:00:00Z">
      <Latitude>34.94591</Latitude>
      <Longitude>-106.4572</Longitude>
      <Elevation>1820.0</Elevation>
      <Site><Name>Albuquerque, New Mexico</Name></Site>
      <Channel code="BHZ" locationCode="00" startDate="2008-06-30T20:00:00Z">
        <Latitude>34.94591</Latitude>
        <Longitude>-106.4572</Longitude>
        <Elevation>1820.0</Elevation>
        <Depth>100.0</Depth>
        <Azimuth>0.0</Azimuth>
        <Dip>-90.0</Dip>
        <SampleRate>20.0</SampleRate>
        <SampleRateRatio><NumberSamples>20</NumberSamples><NumberSeconds>1</NumberSeconds></SampleRateRatio>
        <Sensor><Description>Streckeisen STS-2</Description></Sensor>
        <Response>
          <InstrumentSensitivity>
            <Value>3.31283e9</Value><Frequency>0.02</Frequency>
            <InputUnits><Name>M/S</Name></InputUnits>
            <OutputUnits><Name>COUNTS</Name></OutputUnits>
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
        <SampleRateRatio><NumberSamples>20</NumberSamples><NumberSeconds>1</NumberSeconds></SampleRateRatio>
        <Sensor><Description>Streckeisen STS-2</Description></Sensor>
        <Response>
          <InstrumentSensitivity>
            <Value>3.31283e9</Value><Frequency>0.02</Frequency>
            <InputUnits><Name>M/S</Name></InputUnits>
            <OutputUnits><Name>COUNTS</Name></OutputUnits>
          </InstrumentSensitivity>
        </Response>
      </Channel>
      <Channel code="BHE" locationCode="00" startDate="2008-06-30T20:00:00Z">
        <Depth>100.0</Depth>
        <Azimuth>90.0</Azimuth>
        <Dip>0.0</Dip>
        <SampleRate>20.0</SampleRate>
        <Sensor><Description>Streckeisen STS-2</Description></Sensor>
        <Response>
          <InstrumentSensitivity>
            <Value>3.31283e9</Value><Frequency>0.02</Frequency>
            <InputUnits><Name>M/S</Name></InputUnits>
            <OutputUnits><Name>COUNTS</Name></OutputUnits>
          </InstrumentSensitivity>
        </Response>
      </Channel>
      <Channel code="LDO" locationCode="10" startDate="2008-06-30T20:00:00Z">
        <Latitude>34.94591</Latitude>
        <Longitude>-106.4572</Longitude>
        <Elevation>1820.0</Elevation>
        <SampleRate>1.0</SampleRate>
        <Sensor><Description>Barometer</Description></Sensor>
      </Channel>
      <Channel code="LHZ" locationCode="10" startDate="2008-06-30T20:00:00Z">
        <Latitude>34.94591</Latitude>
        <Longitude>-106.4572</Longitude>
        <Elevation>1820.0</Elevation>
        <SampleRate>1.0</SampleRate>
        <Sensor><Description>Streckeisen STS-2</Description></Sensor>
        <Response>
          <InstrumentSensitivity>
            <Value>1.0</Value><Frequency>0.02</Frequency>
            <InputUnits><Name>M/S</Name></InputUnits>
            <OutputUnits><Name>COUNTS</Name></OutputUnits>
          </InstrumentSensitivity>
        </Response>
      </Channel>
    </Station>
    <Station code="PRIV" startDate="2010-01-01T00:00:00Z">
      <Latitude>35.0</Latitude>
      <Longitude>-105.0</Longitude>
      <Elevation>1500.0</Elevation>
      <Site><Name>Restricted Test Station</Name></Site>
      <Channel code="HHZ" locationCode="00" startDate="2010-01-01T00:00:00Z">
        <SampleRate>100.0</SampleRate>
        <Sensor><Description>STS-2</Description></Sensor>
        <Response>
          <InstrumentSensitivity>
            <Value>1.0e9</Value><Frequency>1.0</Frequency>
            <InputUnits><Name>M/S</Name></InputUnits>
            <OutputUnits><Name>COUNTS</Name></OutputUnits>
          </InstrumentSensitivity>
        </Response>
      </Channel>
    </Station>
  </Network>
  <Network code="GE" startDate="1993-01-01T00:00:00Z">
    <Description>GEOFON</Description>
    <Station code="APE" startDate="2001-01-01T00:00:00Z">
      <Latitude>37.0689</Latitude>
      <Longitude>25.5306</Longitude>
      <Elevation>620.0</Elevation>
      <Site><Name>Apiranthos, Greece</Name></Site>
      <Channel code="HHZ" locationCode="00" startDate="2001-01-01T00:00:00Z">
        <SampleRate>100.0</SampleRate>
        <Sensor><Description>STS-2</Description></Sensor>
        <Response>
          <InstrumentSensitivity>
            <Value>6.29e8</Value><Frequency>0.02</Frequency>
            <InputUnits><Name>M/S</Name></InputUnits>
            <OutputUnits><Name>COUNTS</Name></OutputUnits>
          </InstrumentSensitivity>
        </Response>
      </Channel>
    </Station>
  </Network>
</FDSNStationXML>
"#
}

pub fn fix_stxml_dedup(channel_count: usize, unique_responses: usize) -> String {
    let mut xml = String::from(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<FDSNStationXML xmlns="http://www.fdsn.org/xml/station/1" schemaVersion="1.2">
  <Network code="DD"><Station code="DEDUP">
    <Latitude>10.0</Latitude><Longitude>20.0</Longitude><Elevation>100.0</Elevation>
    <Site><Name>Dedup Benchmark Station</Name></Site>
"#,
    );
    let uniq = unique_responses.max(1);
    for idx in 0..channel_count {
        let variant = idx % uniq;
        let sens = 1.0e9 + (variant as f64) * 1.0e7;
        let gain = 1500.0 + (variant as f64) * 10.0;
        let loc = format!("{:02}", (idx / 26) % 100);
        let ch_char = (b'A' + (idx % 26) as u8) as char;
        let code = format!("B{ch_char}{}", (idx / 260) % 10);
        xml.push_str(&format!(
            "    <Channel code=\"{code}\" locationCode=\"{loc}\">\n\
             <SampleRate>20.0</SampleRate>\n\
             <Sensor><Description>STS-2</Description></Sensor>\n\
             <Response>\n\
               <InstrumentSensitivity><Value>{sens}</Value><Frequency>0.02</Frequency><InputUnits><Name>M/S</Name></InputUnits><OutputUnits><Name>COUNTS</Name></OutputUnits></InstrumentSensitivity>\n\
               <Stage number=\"1\"><PolesZeros><InputUnits><Name>M/S</Name></InputUnits><OutputUnits><Name>V</Name></OutputUnits><PzTransferFunctionType>LAPLACE (RADIANS/SECOND)</PzTransferFunctionType><NormalizationFactor>1.0</NormalizationFactor><NormalizationFrequency>0.02</NormalizationFrequency><Zero number=\"0\"><Real>0.0</Real><Imaginary>0.0</Imaginary></Zero><Pole number=\"0\"><Real>-0.037</Real><Imaginary>0.037</Imaginary></Pole></PolesZeros><StageGain><Value>{gain}</Value><Frequency>0.02</Frequency></StageGain></Stage>\n\
               <Stage number=\"2\"><Coefficients><InputUnits><Name>V</Name></InputUnits><OutputUnits><Name>COUNTS</Name></OutputUnits><CfTransferFunctionType>DIGITAL</CfTransferFunctionType><Numerator number=\"0\">1.0</Numerator></Coefficients><Decimation><InputSampleRate>100.0</InputSampleRate><Factor>5</Factor><Offset>0</Offset><Delay>0.02</Delay><Correction>0.02</Correction></Decimation><StageGain><Value>419430.0</Value><Frequency>0.0</Frequency></StageGain></Stage>\n\
               <Stage number=\"3\"><FIR><InputUnits><Name>COUNTS</Name></InputUnits><OutputUnits><Name>COUNTS</Name></OutputUnits><Symmetry>EVEN</Symmetry><NumeratorCoefficient i=\"1\">0.25</NumeratorCoefficient><NumeratorCoefficient i=\"2\">0.5</NumeratorCoefficient><NumeratorCoefficient i=\"3\">0.25</NumeratorCoefficient></FIR><Decimation><InputSampleRate>20.0</InputSampleRate><Factor>1</Factor><Offset>0</Offset><Delay>0.05</Delay><Correction>0.05</Correction></Decimation><StageGain><Value>1.0</Value><Frequency>0.02</Frequency></StageGain></Stage>\n\
             </Response>\n\
             </Channel>\n"
        ));
    }
    xml.push_str("  </Station></Network>\n</FDSNStationXML>\n");
    xml
}

pub fn fix_sc3ml_01() -> &'static str {
    r#"<?xml version="1.0" encoding="UTF-8"?>
<seiscomp xmlns="http://geofon.gfz-potsdam.de/ns/seiscomp3-schema/0.12" version="0.12">
  <Inventory>
    <responsePAZ publicID="PAZ/STS2">
      <type>A</type>
      <gain>1500.0</gain>
      <gainFrequency>0.02</gainFrequency>
      <normalizationFactor>62831.85</normalizationFactor>
      <normalizationFrequency>0.02</normalizationFrequency>
      <zeros>(0,0) (0,0)</zeros>
      <poles>(-0.037,0.037) (-0.037,-0.037)</poles>
    </responsePAZ>
    <responseFIR publicID="FIR/Q330">
      <gain>1.0</gain>
      <gainFrequency>0.0</gainFrequency>
      <decimationFactor>5</decimationFactor>
      <delay>0.02</delay>
      <correction>0.02</correction>
      <symmetry>B</symmetry>
      <coefficients>0.1 0.2 0.4 0.2 0.1</coefficients>
    </responseFIR>
    <responseIIR publicID="IIR/1">
      <type>D</type>
      <gain>1.0</gain>
      <gainFrequency>0.0</gainFrequency>
      <decimationFactor>1</decimationFactor>
      <delay>0.0</delay>
      <correction>0.0</correction>
      <numerators>1.0 -0.5</numerators>
      <denominators>1.0 0.25</denominators>
    </responseIIR>
    <responsePolynomial publicID="POLY/1">
      <approximationType>M</approximationType>
      <frequencyLowerBound>0.0</frequencyLowerBound>
      <frequencyUpperBound>1.0</frequencyUpperBound>
      <approximationLowerBound>0.0</approximationLowerBound>
      <approximationUpperBound>100.0</approximationUpperBound>
      <approximationError>0.01</approximationError>
      <coefficients>0.0 1.0</coefficients>
    </responsePolynomial>
    <responseFAP publicID="FAP/1">
      <gain>1.0</gain>
      <gainFrequency>1.0</gainFrequency>
      <tuples>(0.01,1.0,0.0) (1.0,0.95,-12.0)</tuples>
    </responseFAP>
    <sensor publicID="Sensor/STS2" response="PAZ/STS2">
      <name>STS2</name>
      <description>Streckeisen STS-2</description>
      <model>STS-2</model>
      <manufacturer>Streckeisen</manufacturer>
      <unit>M/S</unit>
    </sensor>
    <sensor publicID="Sensor/BARO" response="POLY/1">
      <name>BARO</name>
      <description>Microbarograph</description>
      <unit>PA</unit>
    </sensor>
    <sensor publicID="Sensor/FAP" response="FAP/1">
      <name>FAP-Sensor</name>
      <description>FAP Test Sensor</description>
      <unit>M/S</unit>
    </sensor>
    <datalogger publicID="DL/Q330">
      <name>Q330</name>
      <description>Quanterra Q330</description>
      <digitizerModel>Q330</digitizerModel>
      <digitizerManufacturer>Kinemetrics</digitizerManufacturer>
      <gain>1.0</gain>
      <maxClockDrift>1e-4</maxClockDrift>
      <decimation>
        <sampleRateNumerator>100</sampleRateNumerator>
        <sampleRateDenominator>1</sampleRateDenominator>
        <digitalFilterChain>FIR/Q330 IIR/1</digitalFilterChain>
      </decimation>
    </datalogger>
    <network publicID="Net/SC" code="SC" restricted="false">
      <description>SC3ML Network</description>
      <start>1993-01-01T00:00:00Z</start>
      <station publicID="Sta/SC/APE" code="APE" restricted="true">
        <description>Apiranthos</description>
        <country>Greece</country>
        <latitude>37.0689</latitude>
        <longitude>25.5306</longitude>
        <elevation>620.0</elevation>
        <sensorLocation publicID="Loc/00" code="00">
          <stream code="HHZ" sensor="Sensor/STS2" datalogger="DL/Q330" restricted="false">
            <start>2001-01-01T00:00:00Z</start>
            <depth>0.0</depth>
            <azimuth>0.0</azimuth>
            <dip>-90.0</dip>
            <sampleRateNumerator>100</sampleRateNumerator>
            <sampleRateDenominator>1</sampleRateDenominator>
            <gain>6.29e8</gain>
            <gainFrequency>0.02</gainFrequency>
            <gainUnit>M/S</gainUnit>
          </stream>
          <stream code="LDO" sensor="Sensor/BARO" datalogger="DL/Q330">
            <start>2001-01-01T00:00:00Z</start>
            <sampleRateNumerator>1</sampleRateNumerator>
            <sampleRateDenominator>1</sampleRateDenominator>
            <gainUnit>PA</gainUnit>
          </stream>
          <stream code="BHZ" sensor="Sensor/FAP">
            <start>2001-01-01T00:00:00Z</start>
            <sampleRateNumerator>20</sampleRateNumerator>
            <sampleRateDenominator>1</sampleRateDenominator>
            <gain>1.0</gain>
            <gainFrequency>1.0</gainFrequency>
            <gainUnit>M/S</gainUnit>
          </stream>
        </sensorLocation>
      </station>
      <station publicID="Sta/SC/OPEN" code="OPEN" restricted="false">
        <latitude>38.0</latitude><longitude>24.0</longitude><elevation>100.0</elevation>
        <sensorLocation publicID="Loc/OPEN/00" code="00">
          <stream code="BHZ" sensor="Sensor/STS2" datalogger="DL/Q330">
            <start>2001-01-01T00:00:00Z</start>
            <sampleRateNumerator>20</sampleRateNumerator>
            <sampleRateDenominator>1</sampleRateDenominator>
            <gain>1.0e9</gain>
            <gainFrequency>0.02</gainFrequency>
            <gainUnit>M/S</gainUnit>
          </stream>
        </sensorLocation>
      </station>
      <station publicID="Sta/SC/DFLT" code="DFLT">
        <latitude>39.0</latitude><longitude>23.0</longitude><elevation>50.0</elevation>
        <sensorLocation publicID="Loc/DFLT/00" code="00">
          <stream code="BHZ" sensor="Sensor/STS2" datalogger="DL/Q330">
            <start>2001-01-01T00:00:00Z</start>
            <sampleRateNumerator>20</sampleRateNumerator>
            <sampleRateDenominator>1</sampleRateDenominator>
            <gain>1.0e9</gain>
            <gainFrequency>0.02</gainFrequency>
            <gainUnit>M/S</gainUnit>
          </stream>
        </sensorLocation>
      </station>
    </network>
  </Inventory>
</seiscomp>
"#
}

fn format_seed_blockette(kind: &str, body: &str) -> String {
    format!("{kind}{:04}{body}", 7 + body.len())
}

fn pack_seed_records(
    rec_len: usize,
    exp: &str,
    abbr_blockettes: &str,
    sta_blockettes: &str,
) -> Vec<u8> {
    let mut out = Vec::new();
    let mut seq = 1usize;
    let mut push_stream = |kind: char, payload: &[u8]| {
        let cap = rec_len - 8;
        if payload.is_empty() {
            let mut rec = format!("{seq:06}{kind} ").into_bytes();
            rec.resize(rec_len, b' ');
            out.extend_from_slice(&rec);
            seq += 1;
            return;
        }
        for (idx, chunk) in payload.chunks(cap).enumerate() {
            let cont = if idx == 0 { ' ' } else { '*' };
            let mut rec = format!("{seq:06}{kind}{cont}").into_bytes();
            rec.extend_from_slice(chunk);
            rec.resize(rec_len, b' ');
            out.extend_from_slice(&rec);
            seq += 1;
        }
    };

    let b010 = format_seed_blockette(
        "010",
        &format!("02.4{exp}1995,001,00:00:00~2030,001,00:00:00~2026,001,00:00:00~Org~Lbl~"),
    );
    push_stream('V', b010.as_bytes());
    push_stream('A', abbr_blockettes.as_bytes());
    push_stream('S', sta_blockettes.as_bytes());
    out
}

fn seed_abbr_dict() -> String {
    let b031_sta = format_seed_blockette("031", "0001SCalibration verified~000~");
    let b031_cha = format_seed_blockette("031", "0002CChannel verified~000~");
    let b033 = format_seed_blockette("033", "001STS-2~");
    let b034_ms = format_seed_blockette("034", "001M/S~Meters per Second~");
    let b034_v = format_seed_blockette("034", "002V~Volts~");
    let b034_cnt = format_seed_blockette("034", "003COUNTS~Digital Counts~");
    let b034_cal = format_seed_blockette("034", "004A~Amperes~");
    let b034_pa = format_seed_blockette("034", "005PA~Pascals~");
    let b041 = format_seed_blockette(
        "041",
        "0011FIR_DICT~C0030030002 5.0000000E-01 5.0000000E-01",
    );
    let b043 = format_seed_blockette(
        "043",
        "0013PAZ_DICT~A001002 1.00000E+00 1.00000E+00001 0.00000E+00 0.00000E+00 0.00000E+00 0.00000E+00001-3.70000E-02 3.70000E-02 0.00000E+00 0.00000E+00",
    );
    let b044 = format_seed_blockette("044", "0014CF_DICT~D0020030001 1.00000E+00 0.00000E+000000");
    let b045 = format_seed_blockette(
        "045",
        "0015RL_DICT~0010020001 1.00000E+00 2.00000E+00 0.00000E+00 4.50000E+01 0.00000E+00",
    );
    let b047 = format_seed_blockette(
        "047",
        "0017DEC_DICT~1.0000E+020000100000 0.0000E+00 0.0000E+00",
    );
    let b048 = format_seed_blockette("048", "0018GAIN_DICT~ 1.50000E+09 1.00000E+00");
    format!(
        "{b031_sta}{b031_cha}{b033}{b034_ms}{b034_v}{b034_cnt}{b034_cal}{b034_pa}{b041}{b043}{b044}{b045}{b047}{b048}"
    )
}

pub fn fix_seed_01() -> Vec<u8> {
    let abbr = seed_abbr_dict();

    let b050_1 = format_seed_blockette(
        "050",
        "SEED1 10.000000  20.000000  100.00002000Test Site 1~0003210212020,001,00:00:00~2038,019,03:14:07.0000~NXX",
    );
    let b051_1 = format_seed_blockette("051", "2020,001,00:00:00~~0001000000");
    let b052_1_1 = format_seed_blockette(
        "052",
        "00BHZ0000001~001004 10.000000  20.000000  100.0  0.0  0.0-90.00001092.0000E+011.0000E-040000CG~2020,001,00:00:00~~N",
    );
    let b059_1_1 = format_seed_blockette("059", "2020,001,00:00:00~~0002000000");
    let b053_1_1 = format_seed_blockette(
        "053",
        "A01001002 6.00000E+07 1.00000E+00001 0.00000E+00 0.00000E+00 0.00000E+00 0.00000E+00001-3.70000E-02 3.70000E-02 0.00000E+00 0.00000E+00",
    );
    let b054_1_1 = format_seed_blockette("054", "D020020030001 1.00000E+00 0.00000E+000000");
    let b057_1_1 = format_seed_blockette("057", "021.0000E+020000100000 0.0000E+00 0.0000E+00");
    let b058_1_0 = format_seed_blockette("058", "00 1.50000E+09 1.00000E+0000");
    let b058_1_1 = format_seed_blockette("058", "01 1.50000E+03 5.00000E-0100");
    let b061_1_1 = format_seed_blockette(
        "061",
        "03FIR_INLINE~C0030030002 5.0000000E-01 5.0000000E-01",
    );

    let b052_1_2 = format_seed_blockette(
        "052",
        "00BHN0000001~001000 10.000000  20.000000  100.0  0.0  0.0  0.00001092.0000E+010.0000E+000000CG~2020,001,00:00:00~~N",
    );
    let b060_1_2 = format_seed_blockette("060", "0500010018010100130202001400170301001504010011");

    let b052_1_3 = format_seed_blockette(
        "052",
        "30LDO0000001~005000 10.000000  20.000000  100.0  0.0  0.0  0.00001091.0000E+000.0000E+000000CG~2020,001,00:00:00~~N",
    );
    let b062_1_3 = format_seed_blockette(
        "062",
        "P01005003MH 0.00000E+00 5.00000E-01 0.00000E+00 1.00000E+02 1.00000E-02002 0.00000E+00 0.00000E+00 1.00000E+01 0.00000E+00",
    );

    let b050_2 = format_seed_blockette(
        "050",
        "SEED2 11.000000  21.000000  100.00000000Test Site 2~0003210212020,001,00:00:00~2500,001,00:00:00.0000~NXX",
    );
    let b050_3 = format_seed_blockette(
        "050",
        "SEED3 12.000000  22.000000  100.00000000Test Site 3~0003210212020,001,00:00:00~2038,019,03:14:06.0000~NXX",
    );
    let b050_4 = format_seed_blockette(
        "050",
        "SEED4 13.000000  23.000000  100.00000000Test Site 4~0003210212020,001,00:00:00~2499,365,23:59:59.0000~NXX",
    );

    let sta_raw = format!(
        "{b050_1}{b051_1}{b052_1_1}{b059_1_1}{b053_1_1}{b054_1_1}{b057_1_1}{b058_1_0}{b058_1_1}{b061_1_1}{b052_1_2}{b060_1_2}{b052_1_3}{b062_1_3}{b050_2}{b050_3}{b050_4}"
    );
    pack_seed_records(4096, "12", &abbr, &sta_raw)
}

pub fn fix_seed_dangling_dict() -> Vec<u8> {
    let abbr = seed_abbr_dict();
    let b050 = format_seed_blockette(
        "050",
        "DANG  10.000000  20.000000  100.00001000Dangling Site~0003210212020,001,00:00:00~~NXX",
    );
    let b052 = format_seed_blockette(
        "052",
        "00BHZ0000001~001000 10.000000  20.000000  100.0  0.0  0.0-90.00001092.0000E+010.0000E+000000CG~2020,001,00:00:00~~N",
    );
    let b060 = format_seed_blockette("060", "0101019999");
    pack_seed_records(4096, "12", &abbr, &format!("{b050}{b052}{b060}"))
}

pub fn fix_seed_malformed_stage() -> Vec<u8> {
    let abbr = seed_abbr_dict();
    let b050 = format_seed_blockette(
        "050",
        "BADST 10.000000  20.000000  100.00001000Bad Stage~0003210212020,001,00:00:00~~NXX",
    );
    let b052 = format_seed_blockette(
        "052",
        "00BHZ0000001~001000 10.000000  20.000000  100.0  0.0  0.0-90.00001092.0000E+010.0000E+000000CG~2020,001,00:00:00~~N",
    );
    // Truncated Blockette 053 body triggers InventoryError::Parse.
    let b053_bad = format_seed_blockette("053", "A01");
    pack_seed_records(4096, "12", &abbr, &format!("{b050}{b052}{b053_bad}"))
}

fn make_origin(
    id: &str,
    time_ns: i64,
    lat: f64,
    lon: f64,
    depth_km: Option<f64>,
    is_preferred: bool,
) -> OriginRecord {
    OriginRecord {
        public_id: id.to_string(),
        time_ns,
        latitude: lat,
        longitude: lon,
        depth_km,
        author: Some("CrustComP".to_string()),
        agency_id: Some("NEIC".to_string()),
        evaluation_mode: Some("manual".to_string()),
        evaluation_status: Some("reviewed".to_string()),
        horizontal_uncertainty_km: Some(1.2),
        depth_uncertainty_km: Some(2.0),
        time_uncertainty_s: Some(0.25),
        used_phase_count: Some(16),
        used_station_count: Some(12),
        standard_error: Some(0.15),
        azimuthal_gap: Some(62.0),
        minimum_distance_deg: Some(0.4),
        is_preferred,
    }
}

fn make_mag(
    id: &str,
    origin_id: &str,
    mag_type: &str,
    value: f64,
    is_preferred: bool,
) -> MagnitudeRecord {
    MagnitudeRecord {
        public_id: id.to_string(),
        origin_id: Some(origin_id.to_string()),
        mag_type: mag_type.to_string(),
        value,
        uncertainty: Some(0.1),
        station_count: Some(10),
        author: "NEIC".to_string(),
        is_preferred,
    }
}

fn make_arrival(id: &str, origin_id: &str, phase: &str, time_ns: i64) -> ArrivalRecord {
    ArrivalRecord {
        public_id: id.to_string(),
        origin_id: origin_id.to_string(),
        pick_id: Some(format!("{id}-pick")),
        network: "IU".to_string(),
        station: "ANMO".to_string(),
        location: "00".to_string(),
        channel: "BHZ".to_string(),
        phase: phase.to_string(),
        time_ns: Some(time_ns),
        azimuth: Some(45.0),
        distance_deg: Some(3.2),
        time_residual_s: Some(-0.08),
        time_weight: Some(1.0),
        takeoff_angle_deg: Some(52.0),
    }
}

pub fn fix_event_01() -> Vec<EventRecord> {
    vec![
        EventRecord {
            public_id: "ev-pref".to_string(),
            preferred_origin_id: Some("ev-pref-org-1".to_string()),
            preferred_magnitude_id: Some("ev-pref-mag-1".to_string()),
            preferred_focal_mechanism_id: None,
            catalog: "NEIC".to_string(),
            contributor: "US".to_string(),
            event_type: Some("earthquake".to_string()),
            author: "USGS".to_string(),
            region_name: "New Mexico".to_string(),
            updated_ns: 1_700_000_500_000_000_000,
            origins: vec![
                make_origin(
                    "ev-pref-org-2",
                    1_700_000_499_000_000_000,
                    34.90,
                    -106.40,
                    Some(10.0),
                    false,
                ),
                make_origin(
                    "ev-pref-org-1",
                    1_700_000_500_000_000_000,
                    34.95,
                    -106.46,
                    Some(12.345),
                    true,
                ),
            ],
            magnitudes: vec![
                make_mag("ev-pref-mag-1", "ev-pref-org-1", "ML", 4.1, true),
                make_mag("ev-pref-mag-2", "ev-pref-org-1", "Mw", 5.6, false),
            ],
            arrivals: vec![
                make_arrival(
                    "ev-pref-arr-1",
                    "ev-pref-org-1",
                    "Pn",
                    1_700_000_510_000_000_000,
                ),
                make_arrival(
                    "ev-pref-arr-2",
                    "ev-pref-org-1",
                    "Sn",
                    1_700_000_520_000_000_000,
                ),
                make_arrival(
                    "ev-pref-arr-3",
                    "ev-pref-org-1",
                    "Pg",
                    1_700_000_512_000_000_000,
                ),
                make_arrival(
                    "ev-pref-arr-4",
                    "ev-pref-org-1",
                    "Sg",
                    1_700_000_524_000_000_000,
                ),
            ],
            quakeml_event_xml: Some("<event publicID=\"smi:org/ev/ev-pref\"/>".to_string()),
        },
        EventRecord {
            public_id: "ev-antimeridian-e".to_string(),
            preferred_origin_id: Some("ev-ae-org-1".to_string()),
            preferred_magnitude_id: Some("ev-ae-mag-1".to_string()),
            preferred_focal_mechanism_id: None,
            catalog: "ISC".to_string(),
            contributor: "ISC".to_string(),
            event_type: Some("earthquake".to_string()),
            author: "ISC".to_string(),
            region_name: "Fiji Region".to_string(),
            updated_ns: 1_700_000_000_000_000_000,
            origins: vec![make_origin(
                "ev-ae-org-1",
                1_700_000_000_000_000_000,
                -18.5,
                179.8,
                Some(35.0),
                true,
            )],
            magnitudes: vec![make_mag("ev-ae-mag-1", "ev-ae-org-1", "Mw", 6.1, true)],
            arrivals: Vec::new(),
            quakeml_event_xml: None,
        },
        EventRecord {
            public_id: "ev-antimeridian-w".to_string(),
            preferred_origin_id: Some("ev-aw-org-1".to_string()),
            preferred_magnitude_id: Some("ev-aw-mag-1".to_string()),
            preferred_focal_mechanism_id: None,
            catalog: "ISC".to_string(),
            contributor: "ISC".to_string(),
            event_type: Some("earthquake".to_string()),
            author: "ISC".to_string(),
            region_name: "Tonga".to_string(),
            updated_ns: 1_700_000_100_000_000_000,
            origins: vec![make_origin(
                "ev-aw-org-1",
                1_700_000_100_000_000_000,
                -18.2,
                -179.7,
                Some(10.0),
                true,
            )],
            magnitudes: vec![make_mag("ev-aw-mag-1", "ev-aw-org-1", "Mb", 4.9, true)],
            arrivals: Vec::new(),
            quakeml_event_xml: None,
        },
        EventRecord {
            public_id: "ev-polar".to_string(),
            preferred_origin_id: Some("ev-pol-org-1".to_string()),
            preferred_magnitude_id: Some("ev-pol-mag-1".to_string()),
            preferred_focal_mechanism_id: None,
            catalog: "NEIC".to_string(),
            contributor: "US".to_string(),
            event_type: Some("earthquake".to_string()),
            author: "USGS".to_string(),
            region_name: "Arctic".to_string(),
            updated_ns: 1_700_000_200_000_000_000,
            origins: vec![make_origin(
                "ev-pol-org-1",
                1_700_000_200_000_000_000,
                89.5,
                -45.0,
                Some(5.0),
                true,
            )],
            magnitudes: vec![make_mag("ev-pol-mag-1", "ev-pol-org-1", "ML", 4.2, true)],
            arrivals: Vec::new(),
            quakeml_event_xml: None,
        },
        EventRecord {
            public_id: "ev-null-mag".to_string(),
            preferred_origin_id: Some("ev-nm-org-1".to_string()),
            preferred_magnitude_id: None,
            preferred_focal_mechanism_id: None,
            catalog: "NEIC".to_string(),
            contributor: "US".to_string(),
            event_type: Some("unknown".to_string()),
            author: "USGS".to_string(),
            region_name: "Atlantic".to_string(),
            updated_ns: 1_700_000_999_000_000_000,
            origins: vec![make_origin(
                "ev-nm-org-1",
                1_700_000_999_000_000_000,
                0.0,
                0.0,
                None,
                true,
            )],
            magnitudes: Vec::new(),
            arrivals: Vec::new(),
            quakeml_event_xml: None,
        },
        EventRecord {
            public_id: "ev-tie-a".to_string(),
            preferred_origin_id: Some("ev-ta-org-1".to_string()),
            preferred_magnitude_id: Some("ev-ta-mag-1".to_string()),
            preferred_focal_mechanism_id: None,
            catalog: "NEIC".to_string(),
            contributor: "US".to_string(),
            event_type: Some("earthquake".to_string()),
            author: "USGS".to_string(),
            region_name: "Tie A".to_string(),
            updated_ns: 1_700_000_200_000_000_000,
            origins: vec![make_origin(
                "ev-ta-org-1",
                1_700_000_200_000_000_000,
                10.0,
                20.0,
                Some(10.0),
                true,
            )],
            magnitudes: vec![make_mag("ev-ta-mag-1", "ev-ta-org-1", "ML", 5.0, true)],
            arrivals: Vec::new(),
            quakeml_event_xml: None,
        },
        EventRecord {
            public_id: "ev-tie-b".to_string(),
            preferred_origin_id: Some("ev-tb-org-1".to_string()),
            preferred_magnitude_id: Some("ev-tb-mag-1".to_string()),
            preferred_focal_mechanism_id: None,
            catalog: "NEIC".to_string(),
            contributor: "US".to_string(),
            event_type: Some("earthquake".to_string()),
            author: "USGS".to_string(),
            region_name: "Tie B".to_string(),
            updated_ns: 1_700_000_200_000_000_000,
            origins: vec![make_origin(
                "ev-tb-org-1",
                1_700_000_200_000_000_000,
                10.0,
                20.0,
                Some(10.0),
                true,
            )],
            magnitudes: vec![make_mag("ev-tb-mag-1", "ev-tb-org-1", "ML", 5.0, true)],
            arrivals: Vec::new(),
            quakeml_event_xml: None,
        },
        EventRecord {
            public_id: "ev-quarry".to_string(),
            preferred_origin_id: Some("ev-q-org-1".to_string()),
            preferred_magnitude_id: Some("ev-q-mag-1".to_string()),
            preferred_focal_mechanism_id: None,
            catalog: "LOCAL".to_string(),
            contributor: "LAB".to_string(),
            event_type: Some("quarry blast".to_string()),
            author: "LAB".to_string(),
            region_name: "Utah Quarry".to_string(),
            updated_ns: 1_700_000_300_000_000_000,
            origins: vec![make_origin(
                "ev-q-org-1",
                1_700_000_300_000_000_000,
                40.1,
                -111.5,
                Some(0.0),
                true,
            )],
            magnitudes: vec![make_mag("ev-q-mag-1", "ev-q-org-1", "ML", 2.3, true)],
            arrivals: Vec::new(),
            quakeml_event_xml: None,
        },
    ]
}

pub fn fix_quakeml_01() -> &'static str {
    r#"<?xml version="1.0" encoding="UTF-8"?>
<q:quakeml xmlns:q="http://quakeml.org/xmlns/quakeml/1.2" xmlns="http://quakeml.org/xmlns/bed/1.2">
  <eventParameters publicID="smi:org/ep/fix-quakeml-01">
    <event publicID="ev-pref" catalog="NEIC">
      <preferredOriginID>ev-pref-org-1</preferredOriginID>
      <preferredMagnitudeID>ev-pref-mag-1</preferredMagnitudeID>
      <type>earthquake</type>
      <description><type>region name</type><text>New Mexico</text></description>
      <creationInfo><agencyID>US</agencyID><author>USGS</author></creationInfo>
      <origin publicID="ev-pref-org-1">
        <time><value>2023-11-14T22:21:40Z</value></time>
        <latitude><value>34.95</value></latitude>
        <longitude><value>-106.46</value></longitude>
        <depth><value>12345.0</value></depth>
      </origin>
      <magnitude publicID="ev-pref-mag-1">
        <mag><value>4.1</value></mag>
        <type>ML</type>
        <originID>ev-pref-org-1</originID>
      </magnitude>
      <magnitude publicID="ev-pref-mag-2">
        <mag><value>5.6</value></mag>
        <type>Mw</type>
        <originID>ev-pref-org-1</originID>
      </magnitude>
    </event>
    <event publicID="ev-antimeridian-e" catalog="ISC">
      <preferredOriginID>ev-ae-org-1</preferredOriginID>
      <preferredMagnitudeID>ev-ae-mag-1</preferredMagnitudeID>
      <type>earthquake</type>
      <creationInfo><agencyID>ISC</agencyID><author>ISC</author></creationInfo>
      <origin publicID="ev-ae-org-1">
        <time><value>2023-11-14T22:13:20Z</value></time>
        <latitude><value>-18.5</value></latitude>
        <longitude><value>179.8</value></longitude>
        <depth><value>35000.0</value></depth>
      </origin>
      <magnitude publicID="ev-ae-mag-1">
        <mag><value>6.1</value></mag>
        <type>Mw</type>
        <originID>ev-ae-org-1</originID>
      </magnitude>
    </event>
    <event publicID="ev-antimeridian-w" catalog="ISC">
      <preferredOriginID>ev-aw-org-1</preferredOriginID>
      <preferredMagnitudeID>ev-aw-mag-1</preferredMagnitudeID>
      <type>earthquake</type>
      <creationInfo><agencyID>ISC</agencyID><author>ISC</author></creationInfo>
      <origin publicID="ev-aw-org-1">
        <time><value>2023-11-14T22:15:00Z</value></time>
        <latitude><value>-18.2</value></latitude>
        <longitude><value>-179.7</value></longitude>
        <depth><value>10000.0</value></depth>
      </origin>
      <magnitude publicID="ev-aw-mag-1">
        <mag><value>4.9</value></mag>
        <type>Mb</type>
        <originID>ev-aw-org-1</originID>
      </magnitude>
    </event>
    <event publicID="ev-polar" catalog="NEIC">
      <preferredOriginID>ev-pol-org-1</preferredOriginID>
      <preferredMagnitudeID>ev-pol-mag-1</preferredMagnitudeID>
      <type>earthquake</type>
      <creationInfo><agencyID>US</agencyID><author>USGS</author></creationInfo>
      <origin publicID="ev-pol-org-1">
        <time><value>2023-11-14T22:16:40Z</value></time>
        <latitude><value>89.5</value></latitude>
        <longitude><value>-45.0</value></longitude>
        <depth><value>5000.0</value></depth>
      </origin>
      <magnitude publicID="ev-pol-mag-1">
        <mag><value>4.2</value></mag>
        <type>ML</type>
        <originID>ev-pol-org-1</originID>
      </magnitude>
    </event>
    <event publicID="ev-null-mag" catalog="NEIC">
      <preferredOriginID>ev-nm-org-1</preferredOriginID>
      <creationInfo><agencyID>US</agencyID><author>USGS</author></creationInfo>
      <origin publicID="ev-nm-org-1">
        <time><value>2023-11-14T22:29:59Z</value></time>
        <latitude><value>0.0</value></latitude>
        <longitude><value>0.0</value></longitude>
      </origin>
    </event>
    <event publicID="ev-tie-a" catalog="NEIC">
      <preferredOriginID>ev-ta-org-1</preferredOriginID>
      <preferredMagnitudeID>ev-ta-mag-1</preferredMagnitudeID>
      <type>earthquake</type>
      <creationInfo><agencyID>US</agencyID><author>USGS</author></creationInfo>
      <origin publicID="ev-ta-org-1">
        <time><value>2023-11-14T22:16:40Z</value></time>
        <latitude><value>10.0</value></latitude>
        <longitude><value>20.0</value></longitude>
        <depth><value>10000.0</value></depth>
      </origin>
      <magnitude publicID="ev-ta-mag-1">
        <mag><value>5.0</value></mag>
        <type>ML</type>
        <originID>ev-ta-org-1</originID>
      </magnitude>
    </event>
    <event publicID="ev-tie-b" catalog="NEIC">
      <preferredOriginID>ev-tb-org-1</preferredOriginID>
      <preferredMagnitudeID>ev-tb-mag-1</preferredMagnitudeID>
      <type>earthquake</type>
      <creationInfo><agencyID>US</agencyID><author>USGS</author></creationInfo>
      <origin publicID="ev-tb-org-1">
        <time><value>2023-11-14T22:16:40Z</value></time>
        <latitude><value>10.0</value></latitude>
        <longitude><value>20.0</value></longitude>
        <depth><value>10000.0</value></depth>
      </origin>
      <magnitude publicID="ev-tb-mag-1">
        <mag><value>5.0</value></mag>
        <type>ML</type>
        <originID>ev-tb-org-1</originID>
      </magnitude>
    </event>
    <event publicID="ev-quarry" catalog="LOCAL">
      <preferredOriginID>ev-q-org-1</preferredOriginID>
      <preferredMagnitudeID>ev-q-mag-1</preferredMagnitudeID>
      <type>quarry blast</type>
      <creationInfo><agencyID>LAB</agencyID><author>LAB</author></creationInfo>
      <origin publicID="ev-q-org-1">
        <time><value>2023-11-14T22:18:20Z</value></time>
        <latitude><value>40.1</value></latitude>
        <longitude><value>-111.5</value></longitude>
        <depth><value>0.0</value></depth>
      </origin>
      <magnitude publicID="ev-q-mag-1">
        <mag><value>2.3</value></mag>
        <type>ML</type>
        <originID>ev-q-org-1</originID>
      </magnitude>
    </event>
  </eventParameters>
</q:quakeml>
"#
}

pub fn provider_manifest(name: &str) -> PluginManifest {
    PluginManifest {
        name: name.to_string(),
        version: "0.1.0".to_string(),
        description: Some(format!("Event store provider {name}")),
        entrypoint: name.to_string(),
        crustcomp_api: "^0.1.0".to_string(),
        ipc_proto: "1.0".to_string(),
        os: "linux".to_string(),
        arch: "x86_64".to_string(),
        dependencies: Vec::new(),
        provides: vec![CAPABILITY_EVENT_STORE.to_string()],
        consumes: Vec::new(),
    }
}

pub fn consumer_manifest(name: &str) -> PluginManifest {
    PluginManifest {
        name: name.to_string(),
        version: "0.1.0".to_string(),
        description: Some(format!("FDSNWS consumer {name}")),
        entrypoint: name.to_string(),
        crustcomp_api: "^0.1.0".to_string(),
        ipc_proto: "1.0".to_string(),
        os: "linux".to_string(),
        arch: "x86_64".to_string(),
        dependencies: Vec::new(),
        provides: vec!["fdsnws".to_string()],
        consumes: vec![CAPABILITY_EVENT_STORE.to_string()],
    }
}

#[derive(Default)]
struct SharedEventState {
    events: BTreeMap<String, EventRecord>,
    subscribers: BTreeMap<String, (EventSubscriptionFilter, mpsc::Sender<EventBusNotification>)>,
    next_sub_id: u64,
    next_seq: u64,
}

impl SharedEventState {
    fn seeded() -> Self {
        let mut s = Self {
            next_sub_id: 1,
            next_seq: 1,
            ..Default::default()
        };
        for ev in fix_event_01() {
            s.events.insert(ev.public_id.clone(), ev);
        }
        s
    }

    fn trim_event(
        ev: &mut EventRecord,
        include_all_origins: bool,
        include_all_magnitudes: bool,
        include_arrivals: bool,
    ) {
        if !include_all_origins && ev.origins.len() > 1 {
            if let Some(pos) = ev.origins.iter().position(|o| {
                o.is_preferred || ev.preferred_origin_id.as_deref() == Some(o.public_id.as_str())
            }) {
                let pref = ev.origins.remove(pos);
                ev.origins = vec![pref];
            } else {
                ev.origins.truncate(1);
            }
        }
        if !include_all_magnitudes && ev.magnitudes.len() > 1 {
            if let Some(pos) = ev.magnitudes.iter().position(|m| {
                m.is_preferred || ev.preferred_magnitude_id.as_deref() == Some(m.public_id.as_str())
            }) {
                let pref = ev.magnitudes.remove(pos);
                ev.magnitudes = vec![pref];
            } else {
                ev.magnitudes.truncate(1);
            }
        }
        if !include_arrivals {
            ev.arrivals.clear();
        }
    }

    fn publish_upsert(&mut self, events: Vec<EventRecord>) -> usize {
        let count = events.len();
        for ev in events {
            self.events.insert(ev.public_id.clone(), ev.clone());
            let mut stale = Vec::new();
            for (sub_id, (filter, tx)) in &self.subscribers {
                if filter.matches(&ev) {
                    let mut pushed = ev.clone();
                    if !filter.include_arrivals {
                        pushed.arrivals.clear();
                    }
                    let seq = self.next_seq;
                    self.next_seq += 1;
                    let notif = EventBusNotification::EventUpserted {
                        seq,
                        timestamp_ns: 1_700_001_000_000_000_000 + (seq as i64),
                        event: pushed,
                    };
                    if tx.send(notif).is_err() {
                        stale.push(sub_id.clone());
                    }
                }
            }
            for id in stale {
                self.subscribers.remove(&id);
            }
        }
        count
    }

    fn publish_delete(&mut self, public_id: &str) {
        self.events.remove(public_id);
        let mut stale = Vec::new();
        for (sub_id, (_, tx)) in &self.subscribers {
            let seq = self.next_seq;
            self.next_seq += 1;
            let notif = EventBusNotification::EventDeleted {
                seq,
                timestamp_ns: 1_700_001_000_000_000_000 + (seq as i64),
                public_id: public_id.to_string(),
            };
            if tx.send(notif).is_err() {
                stale.push(sub_id.clone());
            }
        }
        for id in stale {
            self.subscribers.remove(&id);
        }
    }

    fn publish_heartbeat(&mut self) {
        let mut stale = Vec::new();
        for (sub_id, (_, tx)) in &self.subscribers {
            let notif = EventBusNotification::Heartbeat {
                timestamp_ns: 1_700_001_500_000_000_000,
            };
            if tx.send(notif).is_err() {
                stale.push(sub_id.clone());
            }
        }
        for id in stale {
            self.subscribers.remove(&id);
        }
    }
}

struct SharedStateHandler {
    state: Arc<Mutex<SharedEventState>>,
    sub_tx: Option<mpsc::Sender<(String, mpsc::Receiver<EventBusNotification>)>>,
}

impl EventStoreHandler for SharedStateHandler {
    fn query_events(&mut self, query: EventQuery) -> Result<EventQueryPage, EventIpcError> {
        let guard = self
            .state
            .lock()
            .map_err(|_| EventIpcError::internal("state lock poisoned"))?;
        let mut matched: Vec<EventRecord> = if !query.event_ids.is_empty() {
            query
                .event_ids
                .iter()
                .filter_map(|id| guard.events.get(id).cloned())
                .collect()
        } else {
            guard
                .events
                .values()
                .filter(|ev| event_matches_query(ev, &query))
                .cloned()
                .collect()
        };

        sort_events(&mut matched, query.order_by);
        let total = matched.len();
        let start = usize::try_from(query.offset).unwrap_or(usize::MAX);
        let mut page = if start >= total {
            Vec::new()
        } else {
            matched.split_off(start)
        };

        let cap = match (query.limit, query.max_results) {
            (Some(lim), Some(max_r)) => {
                if lim > max_r as u64 {
                    return Err(EventIpcError::new(
                        EventErrorCode::LimitExceeded,
                        format!("limit {lim} exceeds max_results {max_r}"),
                    ));
                }
                Some(usize::try_from(lim).unwrap_or(usize::MAX).min(max_r))
            }
            (Some(lim), None) => Some(usize::try_from(lim).unwrap_or(usize::MAX)),
            (None, Some(max_r)) => Some(max_r),
            (None, None) => None,
        };

        let mut truncated = false;
        if let Some(cap) = cap
            && page.len() > cap
        {
            page.truncate(cap);
            truncated = true;
        }
        for ev in &mut page {
            SharedEventState::trim_event(
                ev,
                query.include_all_origins,
                query.include_all_magnitudes,
                query.include_arrivals,
            );
        }

        Ok(EventQueryPage {
            events: page,
            total_count: Some(total as u64),
            truncated,
        })
    }

    fn list_catalogs(&mut self) -> Result<Vec<String>, EventIpcError> {
        let guard = self
            .state
            .lock()
            .map_err(|_| EventIpcError::internal("state lock poisoned"))?;
        let set: BTreeSet<String> = guard
            .events
            .values()
            .map(|e| e.catalog.trim().to_string())
            .filter(|c| !c.is_empty())
            .collect();
        Ok(set.into_iter().collect())
    }

    fn list_contributors(&mut self) -> Result<Vec<String>, EventIpcError> {
        let guard = self
            .state
            .lock()
            .map_err(|_| EventIpcError::internal("state lock poisoned"))?;
        let set: BTreeSet<String> = guard
            .events
            .values()
            .map(|e| e.contributor.trim().to_string())
            .filter(|c| !c.is_empty())
            .collect();
        Ok(set.into_iter().collect())
    }

    fn upsert_events(&mut self, events: Vec<EventRecord>) -> Result<usize, EventIpcError> {
        let mut guard = self
            .state
            .lock()
            .map_err(|_| EventIpcError::internal("state lock poisoned"))?;
        Ok(guard.publish_upsert(events))
    }

    fn subscribe(&mut self, filter: EventSubscriptionFilter) -> Result<String, EventIpcError> {
        let mut guard = self
            .state
            .lock()
            .map_err(|_| EventIpcError::internal("state lock poisoned"))?;
        let id = format!("sub-{}", guard.next_sub_id);
        guard.next_sub_id += 1;
        let (tx, rx) = mpsc::channel();
        guard.subscribers.insert(id.clone(), (filter, tx));
        if let Some(sub_tx) = &self.sub_tx {
            let _ = sub_tx.send((id.clone(), rx));
        }
        Ok(id)
    }

    fn unsubscribe(&mut self, subscription_id: &str) -> Result<(), EventIpcError> {
        let mut guard = self
            .state
            .lock()
            .map_err(|_| EventIpcError::internal("state lock poisoned"))?;
        guard.subscribers.remove(subscription_id);
        Ok(())
    }
}

fn event_matches_query(ev: &EventRecord, query: &EventQuery) -> bool {
    if !query.catalogs.is_empty()
        && !query
            .catalogs
            .iter()
            .any(|c| c.eq_ignore_ascii_case(&ev.catalog))
    {
        return false;
    }
    if !query.contributors.is_empty()
        && !query
            .contributors
            .iter()
            .any(|c| c.eq_ignore_ascii_case(&ev.contributor))
    {
        return false;
    }
    if let Some(ua) = query.updated_after_ns
        && ev.updated_ns <= ua
    {
        return false;
    }
    if !query.event_types.is_empty() {
        let (include_null, expanded) = expand_event_types(&query.event_types);
        let et = ev
            .event_type
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let ok = match et {
            None => include_null,
            Some(v) => expanded.iter().any(|name| name.eq_ignore_ascii_case(v)),
        };
        if !ok {
            return false;
        }
    }
    if query.start_time_ns.is_some()
        || query.end_time_ns.is_some()
        || query.geo.is_some()
        || query.min_depth_km.is_some()
        || query.max_depth_km.is_some()
    {
        let Some(org) = ev.preferred_origin() else {
            return false;
        };
        if let Some(start) = query.start_time_ns
            && org.time_ns < start
        {
            return false;
        }
        if let Some(end) = query.end_time_ns
            && org.time_ns > end
        {
            return false;
        }
        if let Some(geo) = &query.geo
            && !geo.contains(org.latitude, org.longitude)
        {
            return false;
        }
        if query.min_depth_km.is_some() || query.max_depth_km.is_some() {
            let Some(d) = org.depth_km else {
                return false;
            };
            if let Some(min_d) = query.min_depth_km
                && d < min_d
            {
                return false;
            }
            if let Some(max_d) = query.max_depth_km
                && d > max_d
            {
                return false;
            }
        }
    }
    if let Some(mag_type) = &query.magnitude_type {
        let target = mag_type.trim();
        let matched = ev.magnitudes.iter().any(|m| {
            m.mag_type.eq_ignore_ascii_case(target)
                && query.min_magnitude.is_none_or(|min_m| m.value >= min_m)
                && query.max_magnitude.is_none_or(|max_m| m.value <= max_m)
        });
        if !matched {
            return false;
        }
    } else if query.min_magnitude.is_some() || query.max_magnitude.is_some() {
        let Some(val) = ev.primary_magnitude_value().filter(|v| v.is_finite()) else {
            return false;
        };
        if let Some(min_m) = query.min_magnitude
            && val < min_m
        {
            return false;
        }
        if let Some(max_m) = query.max_magnitude
            && val > max_m
        {
            return false;
        }
    }
    true
}

fn serve_conn<S: Read + Write>(
    mut conn: FrameConn<S>,
    state: Arc<Mutex<SharedEventState>>,
    stop: Arc<AtomicBool>,
    set_read_timeout: &dyn Fn(&S, Option<Duration>),
) {
    let (sub_tx, sub_rx) = mpsc::channel();
    let mut handler = SharedStateHandler {
        state,
        sub_tx: Some(sub_tx),
    };
    let mut active_rx: Option<mpsc::Receiver<EventBusNotification>> = None;
    set_read_timeout(conn.get_ref(), Some(Duration::from_millis(50)));

    while !stop.load(Ordering::Relaxed) {
        if let Some(rx) = &active_rx {
            while let Ok(notif) = rx.try_recv() {
                if send_event_notification(&mut conn, &notif).is_err() {
                    return;
                }
            }
        }

        match conn.try_recv_frame() {
            Ok(Some(frame)) => {
                if frame.topic_id != TOPIC_EVENT {
                    let _ = crustcomp_sdk::plugin::send_event_error(
                        &mut conn,
                        &EventIpcError::bad_request(format!(
                            "expected event topic {TOPIC_EVENT}, got {}",
                            frame.topic_id
                        )),
                    );
                    continue;
                }
                let req: EventStoreRequest = match serde_json::from_slice(&frame.payload) {
                    Ok(r) => r,
                    Err(e) => {
                        let _ = crustcomp_sdk::plugin::send_event_error(
                            &mut conn,
                            &EventIpcError::bad_request(format!("invalid event JSON: {e}")),
                        );
                        continue;
                    }
                };
                let resp = dispatch_event_request(&mut handler, req);
                if send_event_response(&mut conn, &resp).is_err() {
                    return;
                }
                if let Ok((_, rx)) = sub_rx.try_recv() {
                    active_rx = Some(rx);
                }
                if matches!(resp, EventStoreResponse::Unsubscribed) {
                    active_rx = None;
                }
            }
            Ok(None) => return,
            Err(crustcomp_sdk::ipc::IpcError::Io(ref err))
                if matches!(err.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {}
            Err(_) => return,
        }
    }
}

pub struct EventStoreMockServer {
    state: Arc<Mutex<SharedEventState>>,
    stop: Arc<AtomicBool>,
    tls_addr: Option<SocketAddr>,
    handle: Option<JoinHandle<()>>,
}

fn spawn_event_accept_loop<T, A, S>(
    mut accept_one: A,
    serve_stream: S,
    state: Arc<Mutex<SharedEventState>>,
    stop: Arc<AtomicBool>,
) -> JoinHandle<()>
where
    T: Send + 'static,
    A: FnMut() -> std::io::Result<T> + Send + 'static,
    S: Fn(T, Arc<Mutex<SharedEventState>>, Arc<AtomicBool>) + Send + Sync + 'static,
{
    let serve_fn = Arc::new(serve_stream);
    thread::spawn(move || {
        let mut conns = Vec::new();
        while !stop.load(Ordering::Relaxed) {
            match accept_one() {
                Ok(stream) => {
                    let st = Arc::clone(&state);
                    let fl = Arc::clone(&stop);
                    let serve = Arc::clone(&serve_fn);
                    conns.push(thread::spawn(move || serve(stream, st, fl)));
                }
                Err(err) if err.kind() == ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(10));
                }
                Err(_) => break,
            }
        }
        for h in conns {
            let _ = h.join();
        }
    })
}

impl EventStoreMockServer {
    pub fn start_uds(socket_path: &Path) -> Self {
        let listener = bind_uds_listener(socket_path).expect("bind mock UDS listener");
        listener
            .set_nonblocking(true)
            .expect("nonblocking UDS listener");
        let state = Arc::new(Mutex::new(SharedEventState::seeded()));
        let stop = Arc::new(AtomicBool::new(false));
        let handle = spawn_event_accept_loop(
            move || listener.accept().map(|(stream, _)| stream),
            |stream, st, fl| {
                let _ = stream.set_nonblocking(false);
                let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
                if let Ok((conn, _)) = accept_uds(stream, &Handshake::new("mock-bus")) {
                    serve_conn(conn, st, fl, &|s, d| {
                        let _ = s.set_read_timeout(d);
                    });
                }
            },
            Arc::clone(&state),
            Arc::clone(&stop),
        );

        Self {
            state,
            stop,
            tls_addr: None,
            handle: Some(handle),
        }
    }

    pub fn start_mtls() -> Self {
        let bundle = test_mtls_bundle();
        let srv_cfg = tls_server_config_mtls(
            bundle.server_cert_pem.as_bytes(),
            bundle.server_key_pem.as_bytes(),
            bundle.ca_cert_pem.as_bytes(),
        )
        .expect("build test mTLS server config");
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock TLS listener");
        let addr = listener.local_addr().expect("local TLS addr");
        listener
            .set_nonblocking(true)
            .expect("nonblocking TLS listener");
        let state = Arc::new(Mutex::new(SharedEventState::seeded()));
        let stop = Arc::new(AtomicBool::new(false));
        let handle = spawn_event_accept_loop(
            move || listener.accept().map(|(stream, _)| stream),
            move |stream, st, fl| {
                let _ = stream.set_nonblocking(false);
                let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
                if let Ok((conn, _)) =
                    accept_tls(stream, Arc::clone(&srv_cfg), &Handshake::new("mock-bus"))
                {
                    serve_conn(conn, st, fl, &|tls, d| {
                        let _ = tls.sock.set_read_timeout(d);
                    });
                }
            },
            Arc::clone(&state),
            Arc::clone(&stop),
        );

        Self {
            state,
            stop,
            tls_addr: Some(addr),
            handle: Some(handle),
        }
    }

    pub fn tls_addr(&self) -> SocketAddr {
        self.tls_addr.expect("TLS mock server addr")
    }

    pub fn upsert_and_notify(&self, events: Vec<EventRecord>) -> usize {
        self.state
            .lock()
            .expect("lock state")
            .publish_upsert(events)
    }

    pub fn delete_and_notify(&self, public_id: &str) {
        self.state
            .lock()
            .expect("lock state")
            .publish_delete(public_id);
    }

    pub fn send_heartbeat(&self) {
        self.state.lock().expect("lock state").publish_heartbeat();
    }
}

impl Drop for EventStoreMockServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}
