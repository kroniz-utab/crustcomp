//! `plugin pack` file mode, the restart note after an upgrade, and `stop --remove-shm`.

use std::fs;
use std::io::ErrorKind;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::Duration;

use crustcomp_sdk::config::CrustRoot;
use crustcomp_sdk::ipc::{Handshake, TOPIC_CONTROL_RESP, accept_uds};
use crustcomp_sdk::plugin::{ControlRequest, ControlResponse};
use tempfile::TempDir;

fn run_cli(root: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_crustcomp"))
        .env_remove("CRUSTCOMP_SHM_DIR")
        .arg("--root")
        .arg(root)
        .args(args)
        .output()
        .expect("execute crustcomp CLI")
}

fn ok(out: Output) -> String {
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// Write a Plugin directory and pack it.
fn pack(dir: &Path, version: &str) -> PathBuf {
    let plugin = dir.join(format!("demo-src-{version}"));
    fs::create_dir_all(&plugin).expect("plugin dir");
    fs::write(
        plugin.join("plugin.toml"),
        format!(
            "name = \"demo\"\nversion = \"{version}\"\nentrypoint = \"demo\"\ncrustcomp_api = \"^0.1.0\"\nipc_proto = \"1.0\"\nos = \"linux\"\narch = \"x86_64\"\n"
        ),
    )
    .expect("manifest");
    fs::write(plugin.join("LICENSE"), "test licence\n").expect("licence");
    fs::write(plugin.join("demo"), "#!/bin/sh\n").expect("binary");
    let archive = dir.join(format!("demo-{version}.tar.zst"));
    ok(Command::new(env!("CARGO_BIN_EXE_crustcomp"))
        .args(["plugin", "pack"])
        .arg(&plugin)
        .arg("--bin")
        .arg(plugin.join("demo"))
        .arg("--out")
        .arg(&archive)
        .output()
        .expect("pack"));
    archive
}

#[test]
fn packed_archive_has_the_mode_of_an_ordinary_file() {
    let temp = TempDir::new().expect("tempdir");
    let plain = temp.path().join("plain");
    fs::File::create(&plain).expect("plain file");
    let mode = |p: &Path| fs::metadata(p).expect("stat").permissions().mode() & 0o777;
    assert_eq!(mode(&pack(temp.path(), "0.1.0")), mode(&plain));
}

/// Answers `Ping` on a Plugin control socket, as a running Plugin does.
fn fake_running_plugin(sock: &Path, stop: Arc<AtomicBool>) -> thread::JoinHandle<()> {
    let listener = UnixListener::bind(sock).expect("bind");
    listener.set_nonblocking(true).expect("nonblocking");
    thread::spawn(move || {
        while !stop.load(Ordering::Relaxed) {
            let stream = match listener.accept() {
                Ok((stream, _)) => stream,
                Err(e) if e.kind() == ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(5));
                    continue;
                }
                Err(e) => panic!("accept: {e}"),
            };
            stream.set_nonblocking(false).expect("blocking");
            let (mut conn, _) = accept_uds(stream, &Handshake::new("demo")).expect("handshake");
            let _: (u16, u8, ControlRequest) = conn.recv_json().expect("request");
            let resp = ControlResponse {
                ok: true,
                plugin: "demo".to_string(),
                status: "running".to_string(),
                pid: 0,
                uptime_secs: 0,
                inventory: Default::default(),
                assigned_stations: Vec::new(),
                fencing_generation: 0,
                scope_rules: Vec::new(),
                visible_stations: Vec::new(),
                message: None,
            };
            conn.send_json(TOPIC_CONTROL_RESP, &resp).expect("response");
        }
    })
}

#[test]
fn upgrade_of_a_running_plugin_says_how_to_restart_it() {
    let temp = TempDir::new().expect("tempdir");
    let root = temp.path().join("r");
    let [v1, v2, v3] = ["0.1.0", "0.2.0", "0.3.0"].map(|v| pack(temp.path(), v));
    let utf8 = |p: &Path| p.to_str().expect("utf8").to_string();
    ok(run_cli(&root, &["init"]));
    ok(run_cli(&root, &["plugin", "install", &utf8(&v1)]));

    let stopped = ok(run_cli(&root, &["plugin", "upgrade", &utf8(&v2)]));
    assert!(!stopped.contains("Restart it"), "{stopped}");

    fs::create_dir_all(root.join("var/run")).expect("var/run");
    let stop = Arc::new(AtomicBool::new(false));
    let fake = fake_running_plugin(&root.join("var/run/demo.sock"), Arc::clone(&stop));
    let running = ok(run_cli(&root, &["plugin", "upgrade", &utf8(&v3)]));
    stop.store(true, Ordering::Relaxed);
    fake.join().expect("fake plugin");
    assert!(
        running.contains("crustcomp stop demo && crustcomp start demo"),
        "{running}"
    );
}

#[test]
fn stop_remove_shm_removes_only_the_directory_of_this_root() {
    let temp = TempDir::new().expect("tempdir");
    let [mine, other] = ["a", "b"].map(|name| {
        let root = temp.path().join(name);
        ok(run_cli(&root, &["init"]));
        let root = CrustRoot::from_path(&root).expect("root");
        let shm = root.ensure_shm_dir().expect("shm dir");
        fs::write(shm.join("ring.shm"), b"x").expect("ring");
        (root, shm)
    });
    if !mine.1.starts_with("/dev/shm") {
        return; // No tmpfs at /dev/shm: the directory lives inside the root.
    }

    ok(run_cli(mine.0.path(), &["stop"]));
    assert!(mine.1.exists(), "a plain stop keeps the ring");

    ok(run_cli(mine.0.path(), &["stop", "--remove-shm"]));
    assert!(!mine.1.exists(), "{} is left", mine.1.display());
    assert!(other.1.join("ring.shm").exists(), "another root's ring");

    // A configured directory is the operator's: left alone.
    let configured = other.1.to_str().expect("utf8");
    fs::write(
        mine.0.path().join("etc/global.toml"),
        format!("[ipc]\nshm_dir = \"{configured}\"\n"),
    )
    .expect("global.toml");
    ok(run_cli(mine.0.path(), &["stop", "--remove-shm"]));
    assert!(other.1.join("ring.shm").exists(), "configured directory");

    ok(run_cli(other.0.path(), &["stop", "--remove-shm"]));
    assert!(!other.1.exists());
}
