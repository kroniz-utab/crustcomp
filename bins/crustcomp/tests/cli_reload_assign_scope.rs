use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;
use std::thread;
use std::time::{Duration, Instant};

use crustcomp_sdk::marketplace::{PluginArchiveInput, PluginManifest, build_plugin_archive_bytes};
use serde_json::Value;
use tempfile::TempDir;

fn crustcomp_bin() -> &'static str {
    env!("CARGO_BIN_EXE_crustcomp")
}

fn ref_plugin_bin() -> &'static PathBuf {
    static BIN: OnceLock<PathBuf> = OnceLock::new();
    BIN.get_or_init(|| {
        let workspace_root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .expect("bins dir")
            .parent()
            .expect("workspace root");
        let target_dir = workspace_root.join("target").join("test-ref-plugin");
        let status = Command::new("cargo")
            .current_dir(workspace_root)
            .args([
                "build",
                "--package",
                "crustcomp",
                "--example",
                "ref_plugin",
                "--target-dir",
            ])
            .arg(&target_dir)
            .status()
            .expect("build ref_plugin example");
        assert!(status.success(), "building ref_plugin example must succeed");
        target_dir.join("debug").join("examples").join("ref_plugin")
    })
}

struct SupervisorGuard {
    root: PathBuf,
}

impl SupervisorGuard {
    fn new(root: &Path) -> Self {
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

fn run_cli(root: &Path, args: &[&str]) -> std::process::Output {
    Command::new(crustcomp_bin())
        .arg("--root")
        .arg(root)
        .args(args)
        .output()
        .expect("execute crustcomp CLI")
}

fn build_plugin_tarball(dir: &Path, name: &str, defaults_toml: Option<&str>) -> PathBuf {
    let bin_bytes = fs::read(ref_plugin_bin()).expect("read ref_plugin binary");
    let manifest = PluginManifest {
        name: name.to_string(),
        version: "0.1.0".to_string(),
        description: Some(format!("Reference test plugin {name}")),
        entrypoint: name.to_string(),
        crustcomp_api: "^0.1.0".to_string(),
        ipc_proto: "1.0".to_string(),
        os: "linux".to_string(),
        arch: "x86_64".to_string(),
        dependencies: Vec::new(),
        provides: vec![format!("{name}.v1")],
        consumes: Vec::new(),
    };
    let archive_bytes = build_plugin_archive_bytes(&PluginArchiveInput {
        manifest: &manifest,
        defaults_toml,
        binary_bytes: &bin_bytes,
    })
    .expect("build plugin .tar.zst");
    let archive_path = dir.join(format!("{name}-0.1.0.tar.zst"));
    fs::write(&archive_path, archive_bytes).expect("write archive");
    archive_path
}

fn write_station_xml(root: &Path, filename: &str, net: &str, sta: &str) {
    let xml = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<FDSNStationXML xmlns="http://www.fdsn.org/xml/station/1" schemaVersion="1.1">
  <Source>TEST</Source>
  <Created>2026-01-01T00:00:00Z</Created>
  <Network code="{net}">
    <Station code="{sta}">
      <Latitude>34.9</Latitude>
      <Longitude>-106.4</Longitude>
      <Elevation>1820.0</Elevation>
    </Station>
  </Network>
</FDSNStationXML>"#
    );
    fs::write(root.join("etc/inventory").join(filename), xml).expect("write stationxml");
}

fn wait_for_healthy_plugin(root: &Path, name: &str) -> Value {
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        let out = run_cli(root, &["status", "--json"]);
        if out.status.success() {
            let parsed: Value = serde_json::from_slice(&out.stdout).expect("status json");
            if let Some(plugins) = parsed["plugins"].as_array()
                && let Some(entry) = plugins.iter().find(|p| p["name"] == name)
                && entry["state"] == "running"
                && entry["healthy"] == true
            {
                return entry.clone();
            }
        }
        thread::sleep(Duration::from_millis(50));
    }
    panic!("timed out waiting for plugin '{name}' to become running & healthy");
}

#[test]
fn cli_reload_and_inventory_sync_update_running_plugin_without_restarting_pid() {
    let tmp = TempDir::new().expect("tempdir");
    let root = tmp.path().join("root");
    let _guard = SupervisorGuard::new(&root);

    assert!(run_cli(&root, &["init"]).status.success());
    write_station_xml(&root, "iu_anmo.xml", "IU", "ANMO");
    assert!(run_cli(&root, &["inventory", "sync"]).status.success());

    let reload_log = tmp.path().join("reload.log");
    let defaults = format!(
        "reload_log = \"{}\"\nreload_tag = \"v1\"\n",
        reload_log.display()
    );
    let archive = build_plugin_tarball(tmp.path(), "alpha", Some(&defaults));
    assert!(
        run_cli(
            &root,
            &["plugin", "install", archive.to_str().expect("utf8")]
        )
        .status
        .success()
    );
    assert!(run_cli(&root, &["enable", "alpha"]).status.success());
    assert!(run_cli(&root, &["start"]).status.success());

    let initial = wait_for_healthy_plugin(&root, "alpha");
    let pid_before = initial["pid"].as_u64().expect("alpha pid");
    assert_eq!(initial["inventory_mapped"], true);
    assert_eq!(initial["inventory_stations"], 1);

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let run_dir_mode = fs::metadata(root.join("var/run"))
            .expect("var/run metadata")
            .permissions()
            .mode()
            & 0o777;
        let sock_mode = fs::metadata(root.join("var/run/alpha.sock"))
            .expect("alpha.sock metadata")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(run_dir_mode, 0o700);
        assert_eq!(sock_mode, 0o600);
    }

    // Leave a stale socket in var/run/ to ensure reload/sync ignore stopped/stale sockets gracefully
    fs::write(root.join("var/run/stale-ghost.sock"), b"stale").expect("write stale sock");

    // Update plugin config layer and live-reload via `crustcomp reload`
    fs::write(root.join("etc/plugins/alpha.toml"), "reload_tag = \"v2\"\n")
        .expect("write plugin override");

    let reload_out = run_cli(&root, &["reload", "alpha", "--json"]);
    assert!(
        reload_out.status.success(),
        "crustcomp reload failed: stdout={} stderr={}",
        String::from_utf8_lossy(&reload_out.stdout),
        String::from_utf8_lossy(&reload_out.stderr)
    );
    let reload_json: Value = serde_json::from_slice(&reload_out.stdout).expect("reload json");
    assert_eq!(reload_json["reloaded"][0]["plugin"], "alpha");
    assert_eq!(reload_json["reloaded"][0]["pid"], pid_before);

    let reload_log_txt = fs::read_to_string(&reload_log).expect("read reload log");
    assert!(
        reload_log_txt.contains(&format!("alpha:{pid_before}:v2")),
        "expected reload hook to observe v2 config in same PID, got: {reload_log_txt}"
    );

    // Add a second station and run `crustcomp inventory sync` -> active plugin remaps live
    write_station_xml(&root, "ge_ape.xml", "GE", "APE");
    let sync_out = run_cli(&root, &["inventory", "sync"]);
    assert!(
        sync_out.status.success(),
        "inventory sync failed: {}",
        String::from_utf8_lossy(&sync_out.stderr)
    );

    let after_sync = wait_for_healthy_plugin(&root, "alpha");
    assert_eq!(after_sync["pid"], pid_before, "PID must remain unchanged");
    assert_eq!(after_sync["restart_count"], 0);
    assert_eq!(after_sync["inventory_mapped"], true);
    assert_eq!(after_sync["inventory_stations"], 2);

    // Reloading an explicit non-running plugin must fail
    let missing_reload = run_cli(&root, &["reload", "not-running"]);
    assert!(!missing_reload.status.success());
}

#[test]
fn cli_assign_unassign_fencing_and_scope_filtering() {
    let tmp = TempDir::new().expect("tempdir");
    let root = tmp.path().join("root");
    let _guard = SupervisorGuard::new(&root);

    assert!(run_cli(&root, &["init"]).status.success());
    write_station_xml(&root, "01_anmo.xml", "IU", "ANMO");
    write_station_xml(&root, "02_cola.xml", "IU", "COLA");
    write_station_xml(&root, "03_ape.xml", "GE", "APE");
    write_station_xml(&root, "04_ale.xml", "II", "ALE");
    assert!(run_cli(&root, &["inventory", "sync"]).status.success());

    fs::write(
        root.join("etc/bindings/stations/GE_APE.toml"),
        "tags = [\"mediterranean\", \"island\"]\n",
    )
    .expect("write GE.APE binding");
    fs::write(
        root.join("etc/bindings/stations/IU_ANMO.toml"),
        "tags = [\"americas\"]\n",
    )
    .expect("write IU.ANMO binding");

    let archive = build_plugin_tarball(tmp.path(), "alpha", None);
    assert!(
        run_cli(
            &root,
            &["plugin", "install", archive.to_str().expect("utf8")]
        )
        .status
        .success()
    );
    assert!(run_cli(&root, &["enable", "alpha"]).status.success());
    assert!(run_cli(&root, &["start"]).status.success());
    let _ = wait_for_healthy_plugin(&root, "alpha");

    // Assign stations at generation 2
    let assign_ok = run_cli(
        &root,
        &[
            "plugin",
            "assign-stations",
            "alpha",
            "--generation",
            "2",
            "--json",
            "IU.ANMO",
            "GE.APE",
        ],
    );
    assert!(
        assign_ok.status.success(),
        "assign-stations failed: {}",
        String::from_utf8_lossy(&assign_ok.stderr)
    );
    let assign_json: Value = serde_json::from_slice(&assign_ok.stdout).expect("assign json");
    assert_eq!(assign_json["fencing_generation"], 2);
    assert_eq!(
        assign_json["assigned_stations"],
        serde_json::json!(["GE.APE", "IU.ANMO"])
    );

    // Reject duplicate and stale generations
    let dup_gen = run_cli(
        &root,
        &[
            "plugin",
            "assign-stations",
            "alpha",
            "--generation",
            "2",
            "II.ALE",
        ],
    );
    assert!(!dup_gen.status.success());

    let stale_gen = run_cli(
        &root,
        &[
            "plugin",
            "assign-stations",
            "alpha",
            "--generation",
            "1",
            "II.ALE",
        ],
    );
    assert!(!stale_gen.status.success());

    let invalid_sta = run_cli(
        &root,
        &[
            "plugin",
            "assign-stations",
            "alpha",
            "--generation",
            "3",
            "BAD_FORMAT",
        ],
    );
    assert!(!invalid_sta.status.success());

    // Scope filtering by tag intersects with assigned_stations
    let scope_tag = run_cli(
        &root,
        &[
            "plugin",
            "set-scope",
            "alpha",
            "--json",
            "tag:mediterranean",
        ],
    );
    assert!(
        scope_tag.status.success(),
        "set-scope failed: {}",
        String::from_utf8_lossy(&scope_tag.stderr)
    );
    let scope_tag_json: Value = serde_json::from_slice(&scope_tag.stdout).expect("scope json");
    assert_eq!(
        scope_tag_json["visible_stations"],
        serde_json::json!(["GE.APE"])
    );

    // Scope filtering by network
    let scope_net = run_cli(&root, &["plugin", "set-scope", "alpha", "--json", "net:IU"]);
    assert!(scope_net.status.success());
    let scope_net_json: Value = serde_json::from_slice(&scope_net.stdout).expect("scope net json");
    assert_eq!(
        scope_net_json["visible_stations"],
        serde_json::json!(["IU.ANMO"])
    );

    // Fenced unassign at generation 3
    let unassign_ok = run_cli(
        &root,
        &[
            "plugin",
            "unassign-stations",
            "alpha",
            "--generation",
            "3",
            "--json",
            "IU.ANMO",
        ],
    );
    assert!(
        unassign_ok.status.success(),
        "unassign-stations failed: {}",
        String::from_utf8_lossy(&unassign_ok.stderr)
    );
    let unassign_json: Value = serde_json::from_slice(&unassign_ok.stdout).expect("unassign json");
    assert_eq!(unassign_json["fencing_generation"], 3);
    assert_eq!(
        unassign_json["assigned_stations"],
        serde_json::json!(["GE.APE"])
    );
    assert_eq!(unassign_json["visible_stations"], serde_json::json!([]));

    // Clear scope rules -> GE.APE becomes visible again
    let clear_scope = run_cli(&root, &["plugin", "set-scope", "alpha", "--json"]);
    assert!(clear_scope.status.success());
    let clear_json: Value = serde_json::from_slice(&clear_scope.stdout).expect("clear scope json");
    assert_eq!(
        clear_json["visible_stations"],
        serde_json::json!(["GE.APE"])
    );

    let visible_out = run_cli(&root, &["plugin", "visible-stations", "alpha", "--json"]);
    assert!(visible_out.status.success());
    let visible_json: Value = serde_json::from_slice(&visible_out.stdout).expect("visible json");
    assert_eq!(
        visible_json["visible_stations"],
        serde_json::json!(["GE.APE"])
    );

    // Supervisor status --json exposes fencing, assignments, and visible_stations
    let status_out = run_cli(&root, &["status", "--json"]);
    assert!(status_out.status.success());
    let status_json: Value = serde_json::from_slice(&status_out.stdout).expect("status json");
    let alpha = status_json["plugins"]
        .as_array()
        .expect("plugins")
        .iter()
        .find(|p| p["name"] == "alpha")
        .expect("alpha");
    assert_eq!(alpha["fencing_generation"], 3);
    assert_eq!(alpha["assigned_stations"], serde_json::json!(["GE.APE"]));
    assert_eq!(alpha["visible_stations"], serde_json::json!(["GE.APE"]));

    // Drain remaining station at generation 4 -> zero visible stations (must NOT expose full inventory)
    let drain_out = run_cli(
        &root,
        &[
            "plugin",
            "unassign-stations",
            "alpha",
            "--generation",
            "4",
            "--json",
            "GE.APE",
        ],
    );
    assert!(
        drain_out.status.success(),
        "drain unassign-stations failed: {}",
        String::from_utf8_lossy(&drain_out.stderr)
    );
    let drain_json: Value = serde_json::from_slice(&drain_out.stdout).expect("drain json");
    assert_eq!(drain_json["fencing_generation"], 4);
    assert_eq!(drain_json["assigned_stations"], serde_json::json!([]));
    assert_eq!(drain_json["visible_stations"], serde_json::json!([]));

    let visible_drained = run_cli(&root, &["plugin", "visible-stations", "alpha", "--json"]);
    assert!(visible_drained.status.success());
    let visible_drained_json: Value =
        serde_json::from_slice(&visible_drained.stdout).expect("visible drained json");
    assert_eq!(
        visible_drained_json["visible_stations"],
        serde_json::json!([])
    );
}
