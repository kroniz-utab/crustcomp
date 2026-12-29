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

fn build_plugin_tarball(
    dir: &Path,
    name: &str,
    dependencies: Vec<String>,
    defaults_toml: Option<&str>,
) -> PathBuf {
    let bin_bytes = fs::read(ref_plugin_bin()).expect("read ref_plugin binary");
    build_tarball_with_bin(dir, name, dependencies, defaults_toml, &bin_bytes)
}

fn build_tarball_with_bin(
    dir: &Path,
    name: &str,
    dependencies: Vec<String>,
    defaults_toml: Option<&str>,
    bin_bytes: &[u8],
) -> PathBuf {
    let manifest = PluginManifest {
        name: name.to_string(),
        version: "0.1.0".to_string(),
        description: Some(format!("Reference test plugin {name}")),
        entrypoint: name.to_string(),
        crustcomp_api: "^0.1.0".to_string(),
        ipc_proto: "1.0".to_string(),
        os: "linux".to_string(),
        arch: "x86_64".to_string(),
        dependencies,
        provides: vec![format!("{name}.v1")],
        consumes: Vec::new(),
    };
    let archive_bytes = build_plugin_archive_bytes(&PluginArchiveInput {
        manifest: &manifest,
        defaults_toml,
        binary_bytes: bin_bytes,
    })
    .expect("build plugin .tar.zst");
    let archive_path = dir.join(format!("{name}-0.1.0.tar.zst"));
    fs::write(&archive_path, archive_bytes).expect("write archive");
    archive_path
}

#[test]
fn enable_requires_installed_plugin_and_persists_enabled_toml() {
    let tmp = TempDir::new().expect("tempdir");
    let root = tmp.path().join("root");
    assert!(run_cli(&root, &["init"]).status.success());

    let fail_enable = run_cli(&root, &["enable", "nonexistent"]);
    assert!(
        !fail_enable.status.success(),
        "enabling an uninstalled plugin must fail"
    );

    let archive = build_plugin_tarball(tmp.path(), "alpha", vec![], None);
    let install = run_cli(
        &root,
        &["plugin", "install", archive.to_str().expect("utf8")],
    );
    assert!(
        install.status.success(),
        "install failed: {}",
        String::from_utf8_lossy(&install.stderr)
    );

    let enable = run_cli(&root, &["enable", "alpha"]);
    assert!(
        enable.status.success(),
        "enable failed: {}",
        String::from_utf8_lossy(&enable.stderr)
    );
    let enabled_toml =
        fs::read_to_string(root.join("etc").join("enabled.toml")).expect("read etc/enabled.toml");
    assert!(enabled_toml.contains("alpha"));

    let disable = run_cli(&root, &["disable", "alpha"]);
    assert!(disable.status.success());
    let enabled_after = fs::read_to_string(root.join("etc").join("enabled.toml"))
        .expect("read etc/enabled.toml after disable");
    assert!(!enabled_after.contains("alpha"));
}

#[test]
fn supervisor_dependency_order_status_inventory_logs_crash_backoff_and_stop() {
    let tmp = TempDir::new().expect("tempdir");
    let root = tmp.path().join("root");
    let _guard = SupervisorGuard::new(&root);

    assert!(run_cli(&root, &["init"]).status.success());

    // Sync one station into inventory.rkyv
    let stationxml = r#"<?xml version="1.0" encoding="UTF-8"?>
<FDSNStationXML xmlns="http://www.fdsn.org/xml/station/1" schemaVersion="1.1">
  <Source>TEST</Source>
  <Created>2026-01-01T00:00:00Z</Created>
  <Network code="IU">
    <Station code="ANMO">
      <Latitude>34.9</Latitude>
      <Longitude>-106.4</Longitude>
      <Elevation>1820.0</Elevation>
    </Station>
  </Network>
</FDSNStationXML>"#;
    fs::write(root.join("etc/inventory/anmo.xml"), stationxml).expect("write stationxml");
    assert!(run_cli(&root, &["inventory", "sync"]).status.success());

    let startup_order_file = tmp.path().join("startup_order.log");
    let crash_marker = tmp.path().join("crash_once.marker");
    fs::write(&crash_marker, b"crash").expect("write crash marker");

    let defaults_a = format!("startup_log = \"{}\"\n", startup_order_file.display());
    let defaults_b = format!(
        "startup_log = \"{}\"\ncrash_once_marker = \"{}\"\n",
        startup_order_file.display(),
        crash_marker.display()
    );

    let archive_a = build_plugin_tarball(tmp.path(), "plug-a", vec![], Some(&defaults_a));
    let archive_b = build_plugin_tarball(
        tmp.path(),
        "plug-b",
        vec!["plug-a".to_string()],
        Some(&defaults_b),
    );

    assert!(
        run_cli(
            &root,
            &["plugin", "install", archive_a.to_str().expect("utf8")]
        )
        .status
        .success()
    );
    assert!(
        run_cli(
            &root,
            &["plugin", "install", archive_b.to_str().expect("utf8")]
        )
        .status
        .success()
    );

    // Enable in reverse dependency order to verify topological sort
    assert!(run_cli(&root, &["enable", "plug-b"]).status.success());
    assert!(run_cli(&root, &["enable", "plug-a"]).status.success());

    let start = run_cli(&root, &["start"]);
    assert!(
        start.status.success(),
        "crustcomp start failed: stdout={} stderr={}",
        String::from_utf8_lossy(&start.stdout),
        String::from_utf8_lossy(&start.stderr)
    );

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let run_mode = fs::metadata(root.join("var/run"))
            .expect("stat var/run")
            .permissions()
            .mode()
            & 0o777;
        let sock_mode = fs::metadata(root.join("var/run/crustcompd.sock"))
            .expect("stat crustcompd.sock")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(run_mode, 0o700, "var/run must be 0o700, got {run_mode:o}");
        assert_eq!(
            sock_mode, 0o600,
            "crustcompd.sock must be 0o600, got {sock_mode:o}"
        );
    }

    // Wait for plug-b to recover from its simulated crash via exponential backoff
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut final_status: Option<Value> = None;
    while Instant::now() < deadline {
        let out = run_cli(&root, &["status", "--json"]);
        if out.status.success() {
            let parsed: Value =
                serde_json::from_slice(&out.stdout).expect("valid status --json output");
            let plugins = parsed["plugins"].as_array().expect("plugins array");
            let b = plugins.iter().find(|p| p["name"] == "plug-b");
            if let Some(b_entry) = b
                && b_entry["state"] == "running"
                && b_entry["healthy"] == true
                && b_entry["restart_count"].as_u64().unwrap_or(0) >= 1
            {
                final_status = Some(parsed);
                break;
            }
        }
        thread::sleep(Duration::from_millis(100));
    }

    let status =
        final_status.expect("plug-b should recover and report running with restart_count >= 1");
    assert_eq!(status["daemon_running"], true);
    let plugins = status["plugins"].as_array().expect("plugins");
    let a = plugins
        .iter()
        .find(|p| p["name"] == "plug-a")
        .expect("plug-a");
    assert_eq!(a["state"], "running");
    assert_eq!(a["healthy"], true);
    assert_eq!(a["inventory_mapped"], true);
    assert_eq!(a["inventory_stations"], 1);

    // Verify dependency order: plug-a started before plug-b
    let order = fs::read_to_string(&startup_order_file).expect("read startup order");
    let lines: Vec<&str> = order.lines().collect();
    assert!(
        lines.len() >= 2 && lines[0] == "plug-a" && lines[1] == "plug-b",
        "expected plug-a before plug-b, got {lines:?}"
    );

    // Verify logs command
    let logs = run_cli(&root, &["logs", "plug-a", "--lines", "20"]);
    assert!(logs.status.success());
    let logs_txt = String::from_utf8_lossy(&logs.stdout);
    assert!(
        logs_txt.contains("plug-a"),
        "expected structured logs for plug-a, got: {logs_txt}"
    );

    // Stop one plugin selectively while keeping plug-a and crustcompd running
    let stop_b = run_cli(&root, &["stop", "plug-b"]);
    assert!(
        stop_b.status.success(),
        "crustcomp stop plug-b failed: {}",
        String::from_utf8_lossy(&stop_b.stderr)
    );
    let partial_status: Value =
        serde_json::from_slice(&run_cli(&root, &["status", "--json"]).stdout)
            .expect("status after partial stop");
    assert_eq!(partial_status["daemon_running"], true);
    let partial_plugins = partial_status["plugins"].as_array().expect("plugins");
    assert_eq!(
        partial_plugins
            .iter()
            .find(|p| p["name"] == "plug-b")
            .expect("plug-b")["state"],
        "stopped"
    );
    assert_eq!(
        partial_plugins
            .iter()
            .find(|p| p["name"] == "plug-a")
            .expect("plug-a")["state"],
        "running"
    );

    // Selective restart of dependent plugin succeeds when its dependency (plug-a) is still running
    let restart_b = run_cli(&root, &["start", "plug-b"]);
    assert!(
        restart_b.status.success(),
        "selective start plug-b failed: stdout={} stderr={}",
        String::from_utf8_lossy(&restart_b.stdout),
        String::from_utf8_lossy(&restart_b.stderr)
    );
    let after_restart_b: Value =
        serde_json::from_slice(&run_cli(&root, &["status", "--json"]).stdout)
            .expect("status after selective restart");
    assert_eq!(
        after_restart_b["plugins"]
            .as_array()
            .expect("plugins")
            .iter()
            .find(|p| p["name"] == "plug-b")
            .expect("plug-b")["state"],
        "running"
    );

    // Duplicate daemon startup is rejected by var/run/crustcompd.lock without clobbering pid
    let orig_pid = fs::read_to_string(root.join("var/run/crustcompd.pid")).expect("read pid");
    let dup_fg = run_cli(&root, &["start", "--foreground"]);
    assert!(
        !dup_fg.status.success(),
        "duplicate foreground crustcompd must be rejected"
    );
    assert_eq!(
        fs::read_to_string(root.join("var/run/crustcompd.pid")).expect("read pid after dup"),
        orig_pid
    );

    // Stop cleanly
    let stop = run_cli(&root, &["stop"]);
    assert!(
        stop.status.success(),
        "crustcomp stop failed: {}",
        String::from_utf8_lossy(&stop.stderr)
    );
    assert!(!root.join("var/run/crustcompd.pid").exists());
    assert!(!root.join("var/run/crustcompd.sock").exists());
    assert!(!root.join("var/run/plug-a.sock").exists());
    assert!(!root.join("var/run/plug-b.sock").exists());
}

#[test]
fn cli_logs_tails_large_files_and_stop_scales_across_multiple_slow_plugins() {
    let tmp = TempDir::new().expect("tempdir");
    let root = tmp.path().join("root");
    let _guard = SupervisorGuard::new(&root);

    assert!(run_cli(&root, &["init"]).status.success());

    // Large-file log tailing (> 512 KiB) returns exact trailing lines
    let mut big_log = String::new();
    for idx in 0..12_000 {
        big_log.push_str(&format!(
            "{{\"level\":\"INFO\",\"plugin\":\"alpha\",\"msg\":\"entry-{idx:05}-padding-0123456789abcdef\"}}\n"
        ));
    }
    fs::write(root.join("var/log/alpha.log"), big_log.as_bytes()).expect("write big log");
    let logs = run_cli(&root, &["logs", "alpha", "--lines", "3"]);
    assert!(
        logs.status.success(),
        "logs failed: {}",
        String::from_utf8_lossy(&logs.stderr)
    );
    let log_out = String::from_utf8_lossy(&logs.stdout);
    let tail_lines: Vec<&str> = log_out.lines().collect();
    assert_eq!(tail_lines.len(), 3);
    assert!(tail_lines[0].contains("entry-11997"));
    assert!(tail_lines[1].contains("entry-11998"));
    assert!(tail_lines[2].contains("entry-11999"));

    // Multi-plugin shutdown scaling: 4 plugins * 2.7s shutdown delay = ~10.8s (> old 10s limit)
    let defaults = "shutdown_delay_ms = 2700\n";
    let names = ["slow-1", "slow-2", "slow-3", "slow-4"];
    for name in names {
        let archive = build_plugin_tarball(tmp.path(), name, vec![], Some(defaults));
        assert!(
            run_cli(
                &root,
                &["plugin", "install", archive.to_str().expect("utf8")]
            )
            .status
            .success()
        );
        assert!(run_cli(&root, &["enable", name]).status.success());
    }

    let start = run_cli(&root, &["start"]);
    assert!(
        start.status.success(),
        "start failed: {}",
        String::from_utf8_lossy(&start.stderr)
    );

    let stop = run_cli(&root, &["stop"]);
    assert!(
        stop.status.success(),
        "scaled multi-plugin stop failed: stdout={} stderr={}",
        String::from_utf8_lossy(&stop.stdout),
        String::from_utf8_lossy(&stop.stderr)
    );
    assert!(!root.join("var/run/crustcompd.pid").exists());
    assert!(!root.join("var/run/crustcompd.sock").exists());
}

#[test]
fn start_scales_timeout_for_multiple_slow_plugins_on_running_daemon() {
    let tmp = TempDir::new().expect("tempdir");
    let root = tmp.path().join("root");
    let _guard = SupervisorGuard::new(&root);

    assert!(run_cli(&root, &["init"]).status.success());

    let anchor_archive = build_plugin_tarball(tmp.path(), "anchor", vec![], None);
    assert!(
        run_cli(
            &root,
            &["plugin", "install", anchor_archive.to_str().expect("utf8")]
        )
        .status
        .success()
    );
    assert!(run_cli(&root, &["enable", "anchor"]).status.success());
    assert!(run_cli(&root, &["start"]).status.success());

    // Two slow plugins that never bind a health socket take 2 * STARTUP_READY_TIMEOUT (~10s > old 5s timeout).
    let sleep_script = b"#!/bin/sh\nexec sleep 30\n";
    for name in ["slow-start-1", "slow-start-2"] {
        let manifest = PluginManifest {
            name: name.to_string(),
            version: "0.1.0".to_string(),
            description: Some(format!("Slow startup plugin {name}")),
            entrypoint: name.to_string(),
            crustcomp_api: "^0.1.0".to_string(),
            ipc_proto: "1.0".to_string(),
            os: "linux".to_string(),
            arch: "x86_64".to_string(),
            dependencies: Vec::new(),
            provides: Vec::new(),
            consumes: Vec::new(),
        };
        let bytes = build_plugin_archive_bytes(&PluginArchiveInput {
            manifest: &manifest,
            defaults_toml: None,
            binary_bytes: sleep_script,
        })
        .expect("build slow plugin archive");
        let archive_path = tmp.path().join(format!("{name}-0.1.0.tar.zst"));
        fs::write(&archive_path, bytes).expect("write slow plugin archive");
        assert!(
            run_cli(
                &root,
                &["plugin", "install", archive_path.to_str().expect("utf8")]
            )
            .status
            .success()
        );
    }

    let orig_pid = fs::read_to_string(root.join("var/run/crustcompd.pid")).expect("read pid");
    let start_slow = run_cli(&root, &["start", "slow-start-1", "slow-start-2"]);
    assert!(
        start_slow.status.success(),
        "scaled multi-plugin start via running daemon failed: stdout={} stderr={}",
        String::from_utf8_lossy(&start_slow.stdout),
        String::from_utf8_lossy(&start_slow.stderr)
    );
    assert_eq!(
        fs::read_to_string(root.join("var/run/crustcompd.pid")).expect("read pid after start"),
        orig_pid,
        "running daemon must not be replaced"
    );

    assert!(run_cli(&root, &["stop"]).status.success());
}

#[test]
fn stop_honors_global_and_per_plugin_grace_timeout_overrides() {
    let tmp = TempDir::new().expect("tempdir");
    let root = tmp.path().join("root");
    let _guard = SupervisorGuard::new(&root);

    assert!(run_cli(&root, &["init"]).status.success());

    // Configure global [supervisor] grace = 5s (> old 3s default) and per-plugin override for grace-fast = 1s.
    fs::write(
        root.join("etc/global.toml"),
        "[supervisor]\nstop_grace_timeout_secs = 5\n",
    )
    .expect("write global.toml");
    fs::write(
        root.join("etc/plugins/grace-fast.toml"),
        "[supervisor]\nstop_grace_timeout_secs = 1\n",
    )
    .expect("write grace-fast.toml");

    let defaults = "shutdown_delay_ms = 3500\n";
    for name in ["grace-fast", "grace-slow"] {
        let archive = build_plugin_tarball(tmp.path(), name, vec![], Some(defaults));
        assert!(
            run_cli(
                &root,
                &["plugin", "install", archive.to_str().expect("utf8")]
            )
            .status
            .success()
        );
        assert!(run_cli(&root, &["enable", name]).status.success());
    }

    let start = run_cli(&root, &["start"]);
    assert!(
        start.status.success(),
        "start failed: stdout={} stderr={}",
        String::from_utf8_lossy(&start.stdout),
        String::from_utf8_lossy(&start.stderr)
    );

    // Selective stop of grace-fast (1s grace < 3.5s shutdown delay) triggers SIGKILL and logs WARN.
    let stop_fast = run_cli(&root, &["stop", "grace-fast"]);
    assert!(
        stop_fast.status.success(),
        "stop grace-fast failed: {}",
        String::from_utf8_lossy(&stop_fast.stderr)
    );
    let fast_log = fs::read_to_string(root.join("var/log/grace-fast.log")).expect("read fast log");
    assert!(
        fast_log.contains("sending SIGKILL"),
        "expected SIGKILL warning for grace-fast, got: {fast_log}"
    );

    // Stop-all waits for grace-slow (5s grace from etc/global.toml > 3.5s shutdown delay) to exit cleanly.
    let stop_all = run_cli(&root, &["stop"]);
    assert!(
        stop_all.status.success(),
        "stop all failed: stdout={} stderr={}",
        String::from_utf8_lossy(&stop_all.stdout),
        String::from_utf8_lossy(&stop_all.stderr)
    );
    let slow_log = fs::read_to_string(root.join("var/log/grace-slow.log")).unwrap_or_default();
    assert!(
        !slow_log.contains("sending SIGKILL"),
        "grace-slow should exit cleanly within 5s grace timeout without SIGKILL: {slow_log}"
    );
    assert!(!root.join("var/run/crustcompd.pid").exists());
    assert!(!root.join("var/run/crustcompd.sock").exists());
}

/// Kills the recorded pid on drop so a red run leaks no `sleep`.
struct KillPid(PathBuf);

impl Drop for KillPid {
    fn drop(&mut self) {
        if let Some(pid) = fs::read_to_string(&self.0)
            .ok()
            .and_then(|s| s.trim().parse::<i32>().ok())
        {
            unsafe { libc::kill(pid, libc::SIGKILL) };
        }
    }
}

#[test]
fn plugin_receives_sigterm_when_supervisor_is_sigkilled() {
    let tmp = TempDir::new().expect("tempdir");
    let root = tmp.path().join("root");
    let _guard = SupervisorGuard::new(&root);
    let plugin_pid_file = root.join("plugin.pid");
    let _kill = KillPid(plugin_pid_file.clone());

    assert!(run_cli(&root, &["init"]).status.success());
    let script = b"#!/bin/sh\necho $$ > \"$CRUSTCOMP_ROOT/plugin.pid\"\nexec sleep 1000\n";
    let archive = build_tarball_with_bin(tmp.path(), "sleeper", vec![], None, script);
    assert!(
        run_cli(
            &root,
            &["plugin", "install", archive.to_str().expect("utf8")]
        )
        .status
        .success()
    );
    assert!(run_cli(&root, &["enable", "sleeper"]).status.success());
    let start = run_cli(&root, &["start"]);
    assert!(
        start.status.success(),
        "{}",
        String::from_utf8_lossy(&start.stderr)
    );

    let read_pid = |p: &Path| -> Option<i32> { fs::read_to_string(p).ok()?.trim().parse().ok() };
    let deadline = Instant::now() + Duration::from_secs(5);
    while read_pid(&plugin_pid_file).is_none() && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(50));
    }
    let plugin_pid = read_pid(&plugin_pid_file).expect("plugin wrote its pid");
    let daemon_pid = read_pid(&root.join("var/run/crustcompd.pid")).expect("daemon pid file");

    assert_eq!(unsafe { libc::kill(daemon_pid, libc::SIGKILL) }, 0);

    let deadline = Instant::now() + Duration::from_secs(3);
    // A killed child may linger as a zombie until its reaper wakes; /proc state "Z" counts as gone.
    let gone = |pid: i32| {
        fs::read_to_string(format!("/proc/{pid}/stat"))
            .map(|s| s.rsplit(") ").next().is_some_and(|r| r.starts_with('Z')))
            .unwrap_or(true)
    };
    while !gone(plugin_pid) && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(50));
    }
    assert!(
        gone(plugin_pid),
        "plugin {plugin_pid} outlived a SIGKILLed supervisor"
    );
}

#[test]
fn status_answers_within_1s_while_a_stubborn_plugin_stops() {
    let tmp = TempDir::new().expect("tempdir");
    let root = tmp.path().join("root");
    let _guard = SupervisorGuard::new(&root);
    let pid_file = root.join("plugin.pid");
    let _kill = KillPid(pid_file.clone());

    assert!(run_cli(&root, &["init"]).status.success());
    fs::write(
        root.join("etc/plugins/gamma.toml"),
        "[supervisor]\nstop_grace_timeout_secs = 4\n",
    )
    .expect("write grace override");
    let script = b"#!/bin/sh\ntrap '' TERM\necho $$ > \"$CRUSTCOMP_ROOT/plugin.pid\"\nwhile :; do sleep 1; done\n";
    let archive = build_tarball_with_bin(tmp.path(), "gamma", vec![], None, script);
    assert!(
        run_cli(
            &root,
            &["plugin", "install", archive.to_str().expect("utf8")]
        )
        .status
        .success()
    );
    assert!(run_cli(&root, &["enable", "gamma"]).status.success());
    assert!(run_cli(&root, &["start"]).status.success());
    let deadline = Instant::now() + Duration::from_secs(5);
    while !pid_file.exists() && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(50));
    }
    let pid: i32 = fs::read_to_string(&pid_file)
        .expect("plugin pid")
        .trim()
        .parse()
        .expect("pid");
    thread::sleep(Duration::from_millis(200)); // let the shell install its TERM trap

    let stop_started = Instant::now();
    let stopper = Command::new(crustcomp_bin())
        .arg("--root")
        .arg(&root)
        .args(["stop", "gamma"])
        .spawn()
        .expect("spawn stop");
    thread::sleep(Duration::from_millis(300));

    let t = Instant::now();
    let status = run_cli(&root, &["status"]);
    assert!(status.status.success());
    assert!(
        t.elapsed() < Duration::from_secs(1),
        "status blocked {:?} behind a stopping plugin",
        t.elapsed()
    );

    let out = stopper.wait_with_output().expect("wait stop");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    // `stop` returns only after the plugin is gone, i.e. after the SIGKILL at the 4 s grace.
    assert!(stop_started.elapsed() >= Duration::from_secs(3));
    assert_ne!(
        unsafe { libc::kill(pid, 0) },
        0,
        "plugin still alive after stop returned"
    );
}

#[test]
fn stop_with_stale_socket_reports_not_running() {
    let tmp = TempDir::new().expect("tempdir");
    let root = tmp.path().join("root");
    assert!(run_cli(&root, &["init"]).status.success());
    // Bind then drop: leaves a socket file nobody listens on, like a crashed daemon.
    drop(
        std::os::unix::net::UnixListener::bind(root.join("var/run/crustcompd.sock")).expect("bind"),
    );

    let all = run_cli(&root, &["stop"]);
    assert!(
        all.status.success(),
        "{}",
        String::from_utf8_lossy(&all.stderr)
    );
    assert!(String::from_utf8_lossy(&all.stdout).contains("crustcompd is not running."));

    let one = run_cli(&root, &["stop", "alpha"]);
    assert!(!one.status.success());
    let stderr = String::from_utf8_lossy(&one.stderr);
    assert!(stderr.contains("crustcompd is not running"), "{stderr}");
    assert!(!stderr.contains("Connection refused"), "{stderr}");
}
