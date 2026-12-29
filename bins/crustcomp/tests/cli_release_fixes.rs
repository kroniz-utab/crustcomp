//! `plugin pack` file mode and the restart note after an upgrade.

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

use crustcomp_sdk::ipc::{Handshake, TOPIC_CONTROL_RESP, accept_uds};
use crustcomp_sdk::plugin::{ControlRequest, ControlResponse};
use tempfile::TempDir;

/// The CLI with a throwaway `HOME` and none of the caller's `CrustComP` variables.
fn cli(home: &Path) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_crustcomp"));
    cmd.env("HOME", home)
        .env_remove("CRUSTCOMP_ROOT")
        .env_remove("CRUSTCOMP_SHM_DIR");
    cmd
}

fn run_cli(root: &Path, args: &[&str]) -> Output {
    let home = root.parent().expect("root parent").join("home");
    cli(&home)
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
    fs::write(plugin.join("demo"), "#!/bin/sh\nexec sleep 60\n").expect("binary");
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

fn utf8(path: &Path) -> &str {
    path.to_str().expect("utf8")
}

#[test]
fn upgrade_of_a_hand_started_plugin_says_to_restart_it_by_hand() {
    let temp = TempDir::new().expect("tempdir");
    let root = temp.path().join("r");
    let [v1, v2, v3] = ["0.1.0", "0.2.0", "0.3.0"].map(|v| pack(temp.path(), v));
    ok(run_cli(&root, &["init"]));
    ok(run_cli(&root, &["plugin", "install", utf8(&v1)]));

    let stopped = ok(run_cli(&root, &["plugin", "upgrade", utf8(&v2)]));
    assert!(!stopped.contains("estart"), "{stopped}");

    fs::create_dir_all(root.join("var/run")).expect("var/run");
    let stop = Arc::new(AtomicBool::new(false));
    let fake = fake_running_plugin(&root.join("var/run/demo.sock"), Arc::clone(&stop));
    let running = ok(run_cli(&root, &["plugin", "upgrade", utf8(&v3)]));
    stop.store(true, Ordering::Relaxed);
    fake.join().expect("fake plugin");
    assert!(running.contains("Restart it by hand"), "{running}");
    assert!(!running.contains("still running"), "{running}");

    // A daemon socket that does not answer: whether crustcompd runs the Plugin is unknown.
    fs::write(root.join("var/run/crustcompd.sock"), "").expect("dead daemon socket");
    let stop = Arc::new(AtomicBool::new(false));
    let fake = fake_running_plugin(&root.join("var/run/demo2.sock"), Arc::clone(&stop));
    fs::rename(
        root.join("var/run/demo2.sock"),
        root.join("var/run/demo.sock"),
    )
    .expect("rename");
    let v4 = pack(temp.path(), "0.4.0");
    let unknown = ok(run_cli(&root, &["plugin", "upgrade", utf8(&v4)]));
    stop.store(true, Ordering::Relaxed);
    fake.join().expect("fake plugin");
    assert!(
        unknown.contains("Restart it so that the new version runs"),
        "{unknown}"
    );
    assert!(!unknown.contains("by hand"), "{unknown}");
}

/// Stops crustcompd even when an assertion fails.
struct StopDaemon<'a>(&'a Path);

impl Drop for StopDaemon<'_> {
    fn drop(&mut self) {
        let _ = run_cli(self.0, &["stop"]);
    }
}

#[test]
fn upgrade_of_a_supervised_plugin_names_the_restart_command() {
    let temp = TempDir::new().expect("tempdir");
    let root = temp.path().join("r");
    let home = temp.path().join("home");
    let [v1, v2, v3, v4] = ["0.1.0", "0.2.0", "0.3.0", "0.4.0"].map(|v| pack(temp.path(), v));
    ok(run_cli(&root, &["init"]));
    ok(run_cli(&root, &["plugin", "install", utf8(&v1)]));
    let _daemon = StopDaemon(&root);
    ok(run_cli(&root, &["start", "demo"]));

    // `--root` is not what a bare command would use here: the note carries it.
    let named = ok(run_cli(&root, &["plugin", "upgrade", utf8(&v2)]));
    let with_root = format!("crustcomp --root {}", utf8(&root));
    assert!(
        named.contains(&format!("{with_root} stop demo && {with_root} start demo")),
        "{named}"
    );

    // The same root from the environment is what a bare command uses.
    let bare = ok(cli(&home)
        .env("CRUSTCOMP_ROOT", &root)
        .args(["plugin", "upgrade", utf8(&v3)])
        .output()
        .expect("upgrade"));
    assert!(
        bare.contains("crustcomp stop demo && crustcomp start demo"),
        "{bare}"
    );

    ok(run_cli(&root, &["stop", "demo"]));
    let stopped = ok(run_cli(&root, &["plugin", "upgrade", utf8(&v4)]));
    assert!(!stopped.contains("estart"), "{stopped}");
}
