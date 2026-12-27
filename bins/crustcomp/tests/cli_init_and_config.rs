use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use tempfile::TempDir;

fn crustcomp_bin() -> &'static str {
    env!("CARGO_BIN_EXE_crustcomp")
}

fn write_file(path: &Path, contents: &str) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("create parent directories");
    }
    fs::write(path, contents).expect("write test fixture file");
}

fn expected_subdirs() -> &'static [&'static str] {
    &[
        "bin",
        "plugins",
        "etc/plugins",
        "etc/inventory",
        "etc/bindings/profiles",
        "etc/bindings/stations",
        "var/run",
        "var/data",
        "var/cache",
        "var/log",
    ]
}

#[test]
fn init_creates_standard_layout_via_env_and_is_idempotent() {
    let temp = TempDir::new().expect("tempdir");
    let root = temp.path().join("crust-root");

    let output = Command::new(crustcomp_bin())
        .arg("init")
        .env("CRUSTCOMP_ROOT", &root)
        .output()
        .expect("run crustcomp init");

    assert!(
        output.status.success(),
        "init failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    for rel in expected_subdirs() {
        assert!(root.join(rel).is_dir(), "missing directory: {rel}");
    }

    let global_toml = root.join("etc/global.toml");
    assert!(global_toml.is_file(), "missing etc/global.toml");
    let initial_global = fs::read_to_string(&global_toml).expect("read global.toml");
    assert!(initial_global.contains("[inventory]"));
    assert!(initial_global.contains("source = \"files\""));
    assert!(initial_global.contains("read_mode = \"rkyv\""));

    // User edits global.toml; re-running init must preserve edits.
    let custom_global = "[node]\nid = \"edge-01\"\n\n[logging]\nlevel = \"warn\"\n";
    fs::write(&global_toml, custom_global).expect("overwrite global.toml");

    let rerun = Command::new(crustcomp_bin())
        .arg("init")
        .env("CRUSTCOMP_ROOT", &root)
        .output()
        .expect("rerun crustcomp init");
    assert!(rerun.status.success());

    let after_rerun = fs::read_to_string(&global_toml).expect("read global.toml after rerun");
    assert_eq!(after_rerun, custom_global);
}

#[test]
fn help_and_version_subcommands_succeed() {
    let help_out = Command::new(crustcomp_bin())
        .arg("help")
        .output()
        .expect("run crustcomp help");
    assert!(help_out.status.success(), "crustcomp help failed");
    let help_stdout = String::from_utf8_lossy(&help_out.stdout);
    assert!(
        help_stdout.contains("CrustComP core platform CLI"),
        "unexpected help output: {help_stdout}"
    );

    let ver_out = Command::new(crustcomp_bin())
        .arg("version")
        .output()
        .expect("run crustcomp version");
    assert!(ver_out.status.success(), "crustcomp version failed");
    let ver_stdout = String::from_utf8_lossy(&ver_out.stdout);
    assert!(
        ver_stdout.starts_with("crustcomp "),
        "unexpected version output: {ver_stdout}"
    );
}

#[test]
fn root_lookup_prefers_flag_then_env_then_existing_home_root() {
    let fake_home = TempDir::new().expect("fake home");
    let env_root = TempDir::new().expect("env root");
    let flag_root = TempDir::new().expect("flag root");
    // It exists, so the lookup never reaches the host's /var/lib/crustcomp.
    let home_root = fake_home.path().join(".crustcomp");
    fs::create_dir(&home_root).expect("home root");

    let init = |flag: Option<&Path>, env: Option<&Path>| {
        let mut cmd = Command::new(crustcomp_bin());
        cmd.arg("init")
            .env("HOME", fake_home.path())
            .env_remove("CRUSTCOMP_ROOT");
        if let Some(path) = flag {
            cmd.arg("--root").arg(path);
        }
        if let Some(path) = env {
            cmd.env("CRUSTCOMP_ROOT", path);
        }
        let out = cmd.output().expect("run crustcomp init");
        assert!(
            out.status.success(),
            "init failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    };
    let initialized = |root: &Path| root.join("etc/global.toml").is_file();

    init(Some(flag_root.path()), Some(env_root.path()));
    assert!(initialized(flag_root.path()));
    assert!(!initialized(env_root.path()) && !initialized(&home_root));

    init(None, Some(env_root.path()));
    assert!(initialized(env_root.path()));
    assert!(!initialized(&home_root));

    init(None, None);
    assert!(initialized(&home_root));

    let help = Command::new(crustcomp_bin())
        .arg("--help")
        .output()
        .expect("run crustcomp --help");
    assert!(String::from_utf8_lossy(&help.stdout).contains("/var/lib/crustcomp"));
}

#[test]
fn config_show_enforces_strict_six_layer_precedence_and_preserves_station_tags() {
    let temp = TempDir::new().expect("tempdir");
    let root = temp.path();

    let init = Command::new(crustcomp_bin())
        .args(["init", "--root"])
        .arg(root)
        .output()
        .expect("init");
    assert!(init.status.success());

    // Layer 1: plugins/seedcrust/defaults.toml
    write_file(
        &root.join("plugins/seedcrust/defaults.toml"),
        r#"
port = 18000
timeout_ms = 5000
streams = ["LHZ"]

[logging]
level = "error"
format = "text"

[acquisition]
buffer_kb = 64
reconnect_ms = 1000
source = "layer1"
"#,
    );

    // Layer 2: etc/global.toml (overrides logging.level, leaves logging.format & layer 1 intact)
    write_file(
        &root.join("etc/global.toml"),
        r#"
[node]
id = "node-alpha"

[logging]
level = "info"

[acquisition]
source = "layer2"
"#,
    );

    // Layer 3: etc/plugins/seedcrust.toml
    write_file(
        &root.join("etc/plugins/seedcrust.toml"),
        r#"
port = 18001

[acquisition]
buffer_kb = 128
source = "layer3"
"#,
    );

    // Layer 4a & 4b: Binding Profiles referenced in order by station binding
    write_file(
        &root.join("etc/bindings/profiles/base_bb.toml"),
        r#"
streams = ["BHZ", "BHN", "BHE"]

[acquisition]
buffer_kb = 256
source = "layer4a"

[plugins.seedcrust]
timeout_ms = 8000

[plugins.crustarc]
retention_days = 30
"#,
    );

    write_file(
        &root.join("etc/bindings/profiles/realtime.toml"),
        r#"
[acquisition]
reconnect_ms = 250
source = "layer4b"

[plugins.seedcrust]
timeout_ms = 9000
"#,
    );

    // Layer 5: Station Binding etc/bindings/stations/IU_ANMO.toml
    write_file(
        &root.join("etc/bindings/stations/IU_ANMO.toml"),
        r#"
profiles = ["base_bb", "realtime"]
tags = ["region:namerica", "backbone", "tier:1"]

[acquisition]
source = "layer5"

[plugins.seedcrust]
port = 18005

[plugins.crustarc]
retention_days = 365
"#,
    );

    // Layer 6: CLI overrides (--set)
    let out = Command::new(crustcomp_bin())
        .args([
            "config",
            "show",
            "seedcrust",
            "--root",
            root.to_str().expect("utf8 root"),
            "--station",
            "IU.ANMO",
            "--format",
            "json",
            "--set",
            "acquisition.source=layer6",
            "--set",
            "cli_flag=true",
        ])
        .output()
        .expect("run config show");

    assert!(
        out.status.success(),
        "config show failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    let json: serde_json::Value =
        serde_json::from_slice(&out.stdout).expect("valid JSON output from config show");

    // Layer 1 preserved where untouched
    assert_eq!(json["logging"]["format"], "text");
    // Layer 2 overrides layer 1
    assert_eq!(json["logging"]["level"], "info");
    assert_eq!(json["node"]["id"], "node-alpha");
    // Layer 3 overrides layer 1
    assert_eq!(json["acquisition"]["buffer_kb"], 256); // overridden by layer 4a
    // Layer 4a array replaces layer 1 array; Layer 4b overrides layer 4a timeout_ms & reconnect_ms
    assert_eq!(json["streams"], serde_json::json!(["BHZ", "BHN", "BHE"]));
    assert_eq!(json["timeout_ms"], 9000);
    assert_eq!(json["acquisition"]["reconnect_ms"], 250);
    // Layer 5 overrides layer 3 port and preserves generic tags
    assert_eq!(json["port"], 18005);
    assert_eq!(
        json["tags"],
        serde_json::json!(["region:namerica", "backbone", "tier:1"])
    );
    // Layer 6 CLI override beats layer 5
    assert_eq!(json["acquisition"]["source"], "layer6");
    assert_eq!(json["cli_flag"], true);
    // Other plugin overrides and internal directives do not leak into seedcrust config
    assert!(json.get("profiles").is_none());
    assert!(json.get("plugins").is_none());
    assert!(json.get("retention_days").is_none());
}

#[test]
fn config_show_toml_output_works_without_station_and_rejects_bad_inputs() {
    let temp = TempDir::new().expect("tempdir");
    let root = temp.path();

    let init = Command::new(crustcomp_bin())
        .args(["init", "--root"])
        .arg(root)
        .output()
        .expect("init");
    assert!(init.status.success());

    write_file(
        &root.join("plugins/crustarc/defaults.toml"),
        "archive_dir = \"/var/sds\"\n",
    );

    let toml_out = Command::new(crustcomp_bin())
        .args(["config", "show", "crustarc", "--root"])
        .arg(root)
        .output()
        .expect("config show toml");
    assert!(toml_out.status.success());
    let stdout = String::from_utf8_lossy(&toml_out.stdout);
    assert!(stdout.contains("archive_dir = \"/var/sds\""));
    assert!(stdout.contains("[inventory]"));

    // Invalid station format fails cleanly
    let bad_station = Command::new(crustcomp_bin())
        .args([
            "config",
            "show",
            "crustarc",
            "--root",
            root.to_str().expect("utf8 root"),
            "--station",
            "INVALID",
        ])
        .output()
        .expect("bad station");
    assert!(!bad_station.status.success());

    // Missing referenced Binding Profile fails cleanly
    write_file(
        &root.join("etc/bindings/stations/IU_COR.toml"),
        "profiles = [\"does_not_exist\"]\n",
    );
    let missing_profile = Command::new(crustcomp_bin())
        .args([
            "config",
            "show",
            "crustarc",
            "--root",
            root.to_str().expect("utf8 root"),
            "--station",
            "IU.COR",
        ])
        .output()
        .expect("missing profile");
    assert!(!missing_profile.status.success());

    // Invalid --set syntax fails cleanly
    let bad_set = Command::new(crustcomp_bin())
        .args([
            "config",
            "show",
            "crustarc",
            "--root",
            root.to_str().expect("utf8 root"),
            "--set",
            "no_equals_sign",
        ])
        .output()
        .expect("bad set");
    assert!(!bad_set.status.success());
}

#[allow(dead_code)]
fn _assert_pathbuf(_: PathBuf) {}
