use std::fs;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use crustcomp_sdk::marketplace::{MarketplaceCatalog, PluginManifest};
use serde_json::Value;
use tempfile::TempDir;

fn crustcomp_bin() -> &'static str {
    env!("CARGO_BIN_EXE_crustcomp")
}

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("bins dir")
        .parent()
        .expect("workspace root")
        .to_path_buf()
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

fn run_cli(root: Option<&Path>, args: &[&str]) -> std::process::Output {
    let mut cmd = Command::new(crustcomp_bin());
    if let Some(root_dir) = root {
        cmd.arg("--root").arg(root_dir);
    }
    cmd.args(args).output().expect("execute crustcomp CLI")
}

fn wait_for_healthy_plugin(root: &Path, name: &str) -> Value {
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        let out = run_cli(Some(root), &["status", "--json"]);
        if out.status.success()
            && let Ok(parsed) = serde_json::from_slice::<Value>(&out.stdout)
            && let Some(plugins) = parsed["plugins"].as_array()
            && let Some(entry) = plugins.iter().find(|p| p["name"] == name)
            && entry["state"] == "running"
            && entry["healthy"] == true
        {
            return parsed;
        }
        thread::sleep(Duration::from_millis(75));
    }
    panic!("plugin '{name}' did not become healthy in time");
}

fn read_vm_rss_kb(pid: u64) -> Option<u64> {
    let status = fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
    for line in status.lines() {
        if let Some(rest) = line.strip_prefix("VmRSS:") {
            let kb_str = rest.split_whitespace().next()?;
            return kb_str.parse::<u64>().ok();
        }
    }
    None
}

#[test]
fn plugin_new_single_builds_packs_installs_and_runs_under_crustcompd() {
    let tmp = TempDir::new().expect("tempdir");
    let plug_dir = tmp.path().join("demo-plug");

    let scaffold = run_cli(
        None,
        &[
            "plugin",
            "new",
            "demo-plug",
            "--out",
            plug_dir.to_str().expect("utf8 plug_dir"),
        ],
    );
    assert!(
        scaffold.status.success(),
        "plugin new failed: stdout={} stderr={}",
        String::from_utf8_lossy(&scaffold.stdout),
        String::from_utf8_lossy(&scaffold.stderr)
    );

    for rel in [
        "Cargo.toml",
        "LICENSE",
        "plugin.toml",
        "defaults.toml",
        "src/main.rs",
        "tests/smoke.rs",
    ] {
        assert!(
            plug_dir.join(rel).is_file(),
            "missing scaffolded file: {rel}"
        );
    }

    let manifest_raw = fs::read_to_string(plug_dir.join("plugin.toml")).expect("read plugin.toml");
    let manifest =
        PluginManifest::from_toml_str(&plug_dir.join("plugin.toml"), &manifest_raw).expect("parse");
    assert_eq!(manifest.name, "demo-plug");
    assert_eq!(manifest.crustcomp_api, "^0.1.0");
    assert_eq!(manifest.ipc_proto, "1.0");
    assert_eq!(manifest.os, "linux");
    assert_eq!(manifest.arch, "x86_64");

    let cargo_toml = fs::read_to_string(plug_dir.join("Cargo.toml")).expect("read Cargo.toml");
    assert!(cargo_toml.contains("crustcomp-sdk = \"0.3.0\""));
    let main_rs = fs::read_to_string(plug_dir.join("src/main.rs")).expect("read src/main.rs");
    assert!(main_rs.contains("PluginContext"));
    assert!(main_rs.contains("PluginRuntime::with_hooks"));
    assert!(main_rs.contains("PluginHooks"));

    // Generated project passes `cargo test` out of the box (offline via shared target-dir or --offline when lock is absent).
    let plug_target = workspace_root().join("target").join("test-scaffold-plug");
    let cargo_test = Command::new("cargo")
        .current_dir(&plug_dir)
        .args(["test", "--offline", "--target-dir"])
        .arg(&plug_target)
        .output()
        .expect("run cargo test on scaffolded plugin");
    assert!(
        cargo_test.status.success(),
        "scaffolded plugin `cargo test` failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&cargo_test.stdout),
        String::from_utf8_lossy(&cargo_test.stderr)
    );

    // Pack the compiled plugin into a .tar.zst archive
    let archive_path = tmp.path().join("demo-plug-0.1.0.tar.zst");
    let bin_path = plug_target.join("debug").join("demo-plug");
    let pack = run_cli(
        None,
        &[
            "plugin",
            "pack",
            plug_dir.to_str().expect("utf8 plug_dir"),
            "--bin",
            bin_path.to_str().expect("utf8 bin_path"),
            "--out",
            archive_path.to_str().expect("utf8 archive_path"),
        ],
    );
    assert!(
        pack.status.success(),
        "plugin pack failed: stderr={}",
        String::from_utf8_lossy(&pack.stderr)
    );
    assert!(archive_path.is_file());

    // Install, enable, start, status, reload, and stop in a fresh $CRUSTCOMP_ROOT
    let root = tmp.path().join("root");
    let _guard = SupervisorGuard::new(&root);
    assert!(run_cli(Some(&root), &["init"]).status.success());

    let install = run_cli(
        Some(&root),
        &[
            "plugin",
            "install",
            archive_path.to_str().expect("utf8 archive_path"),
        ],
    );
    assert!(
        install.status.success(),
        "plugin install failed: stderr={}",
        String::from_utf8_lossy(&install.stderr)
    );

    assert!(
        run_cli(Some(&root), &["enable", "demo-plug"])
            .status
            .success()
    );
    let start = run_cli(Some(&root), &["start"]);
    assert!(
        start.status.success(),
        "crustcomp start failed: stderr={}",
        String::from_utf8_lossy(&start.stderr)
    );

    let status = wait_for_healthy_plugin(&root, "demo-plug");
    assert_eq!(status["daemon_running"], true);
    let daemon_pid = status["daemon_pid"].as_u64().expect("daemon_pid");
    let rss_kb = read_vm_rss_kb(daemon_pid).expect("read crustcompd VmRSS from /proc");
    assert!(rss_kb > 0, "expected positive crustcompd VmRSS");
    eprintln!("measured crustcompd idle VmRSS: {rss_kb} KiB (pid={daemon_pid})");

    let reload = run_cli(Some(&root), &["reload", "--json"]);
    assert!(
        reload.status.success(),
        "reload failed: stderr={}",
        String::from_utf8_lossy(&reload.stderr)
    );
    let reload_json: Value = serde_json::from_slice(&reload.stdout).expect("reload json");
    let reloaded = reload_json["reloaded"].as_array().expect("reloaded array");
    assert_eq!(reloaded.len(), 1);
    assert_eq!(reloaded[0]["plugin"], "demo-plug");
    assert_eq!(reloaded[0]["status"], "reloaded");

    let stop = run_cli(Some(&root), &["stop"]);
    assert!(stop.status.success());
}

#[test]
fn plugin_new_marketplace_layout_compiles_and_validates_catalog() {
    let tmp = TempDir::new().expect("tempdir");
    let mkt_dir = tmp.path().join("acme-mkt");

    let scaffold = run_cli(
        None,
        &[
            "plugin",
            "new",
            "acme-plug",
            "--marketplace",
            "--out",
            mkt_dir.to_str().expect("utf8 mkt_dir"),
        ],
    );
    assert!(
        scaffold.status.success(),
        "marketplace scaffold failed: stderr={}",
        String::from_utf8_lossy(&scaffold.stderr)
    );

    assert!(mkt_dir.join("Cargo.toml").is_file());
    assert!(mkt_dir.join("marketplace.toml").is_file());
    assert!(mkt_dir.join("plugins/acme-plug/Cargo.toml").is_file());
    assert!(mkt_dir.join("plugins/acme-plug/plugin.toml").is_file());
    assert!(mkt_dir.join("plugins/acme-plug/src/main.rs").is_file());

    let catalog_raw =
        fs::read_to_string(mkt_dir.join("marketplace.toml")).expect("read marketplace.toml");
    let catalog =
        MarketplaceCatalog::from_toml_str(&mkt_dir.join("marketplace.toml"), &catalog_raw)
            .expect("valid marketplace.toml");
    assert!(catalog.find_plugin("acme-plug").is_some());
    assert!(!catalog.bundles.is_empty());

    let mkt_target = workspace_root().join("target").join("test-scaffold-mkt");
    let cargo_test = Command::new("cargo")
        .current_dir(&mkt_dir)
        .args(["test", "--offline", "--target-dir"])
        .arg(&mkt_target)
        .output()
        .expect("run cargo test on marketplace workspace");
    assert!(
        cargo_test.status.success(),
        "marketplace workspace `cargo test` failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&cargo_test.stdout),
        String::from_utf8_lossy(&cargo_test.stderr)
    );
}

#[test]
fn systemd_generate_emits_valid_unit_to_stdout_and_file() {
    let tmp = TempDir::new().expect("tempdir");
    let root = tmp.path().join("root");

    let stdout_res = run_cli(Some(&root), &["systemd", "generate", "--user"]);
    assert!(
        stdout_res.status.success(),
        "systemd generate failed: stderr={}",
        String::from_utf8_lossy(&stdout_res.stderr)
    );
    let unit = String::from_utf8_lossy(&stdout_res.stdout);
    assert!(unit.contains("[Unit]"));
    assert!(unit.contains("[Service]"));
    assert!(unit.contains("UMask=0077"));
    assert!(unit.contains("[Install]"));
    assert!(unit.contains(&format!("CRUSTCOMP_ROOT={}", root.display())));
    assert!(unit.contains("ExecStart="));
    assert!(unit.contains("start --foreground"));
    assert!(unit.contains("ExecReload="));
    assert!(unit.contains("reload"));
    assert!(unit.contains("Restart=on-failure"));
    assert!(unit.contains("NoNewPrivileges=yes"));
    assert!(!unit.contains("User="));
    assert!(unit.contains("WantedBy=default.target"));

    let out_dir = tmp.path().join("systemd-units");
    let file_res = run_cli(
        Some(&root),
        &[
            "systemd",
            "generate",
            "--user",
            "--out",
            out_dir.to_str().expect("utf8 out_dir"),
        ],
    );
    assert!(
        file_res.status.success(),
        "systemd generate --user --out failed: stderr={}",
        String::from_utf8_lossy(&file_res.stderr)
    );
    let unit_mode = fs::metadata(out_dir.join("crustcompd.service"))
        .expect("stat crustcompd.service")
        .permissions()
        .mode();
    assert_eq!(unit_mode & 0o777, 0o644);
    let unit_file = fs::read_to_string(out_dir.join("crustcompd.service"))
        .expect("read generated crustcompd.service");
    assert!(unit_file.contains("UMask=0077"));
    assert!(unit_file.contains("WantedBy=default.target"));
    assert!(unit_file.contains(&format!(
        "Environment=\"CRUSTCOMP_ROOT={}\"",
        root.display()
    )));

    // Control characters (\n, \r) in CRUSTCOMP_ROOT must be rejected to block unit injection
    for bad_suffix in ["bad\nExecStartPre=/bin/evil", "bad\rExecStartPre=/bin/evil"] {
        let bad_root = tmp.path().join(bad_suffix);
        let bad_res = run_cli(Some(&bad_root), &["systemd", "generate", "--user"]);
        assert!(
            !bad_res.status.success(),
            "systemd generate must reject control char root {bad_suffix:?}"
        );
    }
}

#[test]
fn systemd_generate_quotes_env_and_escapes_percent_in_paths() {
    let tmp = TempDir::new().expect("tempdir");
    let root = tmp.path().join("my root 100%data");
    let bin_dir = tmp.path().join("bin dir 100%");
    fs::create_dir_all(&bin_dir).expect("mkdir bin_dir");
    let copied_bin = bin_dir.join("crustcomp");
    fs::copy(crustcomp_bin(), &copied_bin).expect("copy crustcomp binary");

    let out = Command::new(&copied_bin)
        .arg("--root")
        .arg(&root)
        .args(["systemd", "generate", "--user"])
        .output()
        .expect("run copied crustcomp systemd generate");
    assert!(
        out.status.success(),
        "systemd generate failed: stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );

    let unit = String::from_utf8_lossy(&out.stdout);
    let expected_root = root.to_string_lossy().replace('%', "%%");
    let expected_bin = copied_bin.to_string_lossy().replace('%', "%%");
    assert!(
        unit.contains(&format!("Environment=\"CRUSTCOMP_ROOT={expected_root}\"")),
        "unexpected unit:\n{unit}"
    );
    assert!(
        unit.contains(&format!("ExecStart=\"{expected_bin}\" start --foreground")),
        "unexpected unit:\n{unit}"
    );
    assert!(
        unit.contains(&format!("ExecReload=\"{expected_bin}\" reload")),
        "unexpected unit:\n{unit}"
    );
    assert!(
        unit.contains(&format!("ExecStop=\"{expected_bin}\" stop")),
        "unexpected unit:\n{unit}"
    );
}

#[test]
fn systemd_generate_system_unit_fails_without_the_service_user() {
    let has_user = Command::new("id")
        .args(["-u", "crustcomp"])
        .output()
        .expect("run id")
        .status
        .success();
    if has_user {
        return;
    }
    let tmp = TempDir::new().expect("tempdir");
    let out_dir = tmp.path().join("units");

    let res = run_cli(
        Some(&tmp.path().join("root")),
        &[
            "systemd",
            "generate",
            "--out",
            out_dir.to_str().expect("utf8 out_dir"),
        ],
    );
    let stderr = String::from_utf8_lossy(&res.stderr);
    assert!(!res.status.success());
    assert!(
        stderr.contains("sudo useradd --system --user-group --home-dir /var/lib/crustcomp --shell /usr/sbin/nologin crustcomp"),
        "got:\n{stderr}"
    );
    assert!(res.stdout.is_empty());
    assert!(!out_dir.exists(), "nothing may be written");
}

#[test]
fn agent_pack_init_export_show_and_mcp_stdio_roundtrip() {
    let tmp = TempDir::new().expect("tempdir");
    let root = tmp.path().join("root");

    // `crustcomp init` writes the bundled agent pack under $CRUSTCOMP_ROOT/share/agent-pack/
    let init = run_cli(Some(&root), &["init"]);
    assert!(init.status.success());
    let bundled_skill = root.join("share/agent-pack/crustcomp-plugin-authoring/SKILL.md");
    assert!(
        bundled_skill.is_file(),
        "expected bundled SKILL.md at {}",
        bundled_skill.display()
    );

    // Re-running init preserves existing skill pack without error
    fs::write(&bundled_skill, "custom-preserved").expect("write custom");
    assert!(run_cli(Some(&root), &["init"]).status.success());
    assert_eq!(
        fs::read_to_string(&bundled_skill).expect("read"),
        "custom-preserved"
    );

    // `agent-pack show` prints full embedded SKILL.md
    let show = run_cli(Some(&root), &["agent-pack", "show"]);
    assert!(
        show.status.success(),
        "agent-pack show failed: stderr={}",
        String::from_utf8_lossy(&show.stderr)
    );
    let skill_text = String::from_utf8_lossy(&show.stdout);
    for expected in [
        "plugin.toml",
        "marketplace.toml",
        "PluginContext",
        "PluginRuntime",
        "with_event_handler",
        "PluginHooks",
        "ScopeFilter",
        "IPC_PROTO_MAJOR",
        "TOPIC_EVENT",
        "event-store",
        "CAPABILITY_EVENT_STORE",
        "EventStoreHandler",
        "open_response_inventory",
        "MmapResponseInventory",
        "inventory-responses.rkyv",
        "--with-responses",
        "cargo clippy",
    ] {
        assert!(
            skill_text.contains(expected),
            "SKILL.md missing '{expected}'"
        );
    }

    // `agent-pack export --force` restores the canonical SKILL.md
    let force_export = run_cli(Some(&root), &["agent-pack", "export", "--force"]);
    assert!(force_export.status.success());
    assert!(
        fs::read_to_string(&bundled_skill)
            .expect("read restored")
            .contains("plugin.toml")
    );

    // `crustcomp mcp` stdio JSON-RPC 2.0 roundtrip
    let mcp_plug_dir = tmp.path().join("mcp-plug");
    let requests = [
        serde_json::json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": "2024-11-05",
                "capabilities": {},
                "clientInfo": { "name": "test-client", "version": "0.1.0" }
            }
        }),
        serde_json::json!({
            "jsonrpc": "2.0",
            "method": "notifications/initialized"
        }),
        serde_json::json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/list",
            "params": {}
        }),
        serde_json::json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": {
                "name": "get_plugin_contract",
                "arguments": { "format": "json" }
            }
        }),
        serde_json::json!({
            "jsonrpc": "2.0",
            "id": 4,
            "method": "tools/call",
            "params": {
                "name": "scaffold_plugin",
                "arguments": {
                    "name": "mcp-plug",
                    "out_dir": mcp_plug_dir.to_str().expect("utf8")
                }
            }
        }),
    ];

    let mut child = Command::new(crustcomp_bin())
        .arg("mcp")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn crustcomp mcp");

    {
        let stdin = child.stdin.as_mut().expect("stdin");
        for req in &requests {
            writeln!(stdin, "{req}").expect("write json-rpc line");
        }
    }

    let output = child.wait_with_output().expect("wait crustcomp mcp");
    assert!(
        output.status.success(),
        "crustcomp mcp exited with error: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let stdout_str = String::from_utf8_lossy(&output.stdout);
    let responses: Vec<Value> = stdout_str
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).expect("valid JSON-RPC line"))
        .collect();
    // Notification (no id) produces no response -> exactly 4 responses
    assert_eq!(
        responses.len(),
        4,
        "expected 4 JSON-RPC responses: {responses:?}"
    );

    assert_eq!(responses[0]["id"], 1);
    assert_eq!(
        responses[0]["result"]["serverInfo"]["name"],
        "crustcomp-mcp"
    );

    assert_eq!(responses[1]["id"], 2);
    let tools = responses[1]["result"]["tools"]
        .as_array()
        .expect("tools array");
    let tool_names: Vec<&str> = tools.iter().filter_map(|t| t["name"].as_str()).collect();
    assert!(tool_names.contains(&"get_plugin_contract"));
    assert!(tool_names.contains(&"scaffold_plugin"));

    assert_eq!(responses[2]["id"], 3);
    assert_eq!(responses[2]["result"]["isError"], false);
    let contract_text = responses[2]["result"]["content"][0]["text"]
        .as_str()
        .expect("contract text");
    let contract_json: Value = serde_json::from_str(contract_text).expect("contract json payload");
    assert_eq!(contract_json["ipc_proto_major"], 1);
    assert_eq!(contract_json["ipc_proto_minor"], 0);
    assert_eq!(contract_json["crustcomp_api"], "^0.1.0");
    assert_eq!(contract_json["capabilities"]["event_store"], "event-store");
    assert_eq!(contract_json["ipc_topics"]["TOPIC_EVENT"], 4);
    assert_eq!(contract_json["event_contract"]["capability"], "event-store");
    assert_eq!(contract_json["event_contract"]["topic_id"], 4);
    assert_eq!(
        contract_json["event_contract"]["handler_trait"],
        "EventStoreHandler"
    );
    assert_eq!(
        contract_json["event_contract"]["runtime_hook"],
        "PluginRuntime::with_event_handler"
    );
    assert_eq!(
        contract_json["inventory_caches"]["response"]["file"],
        "inventory-responses.rkyv"
    );
    assert_eq!(
        contract_json["inventory_caches"]["response"]["sdk_accessor"],
        "PluginContext::open_response_inventory"
    );
    let primitives: Vec<&str> = contract_json["sdk_primitives"]
        .as_array()
        .expect("sdk_primitives array")
        .iter()
        .filter_map(|v| v.as_str())
        .collect();
    for expected in [
        "PluginContext::open_response_inventory",
        "MmapResponseInventory",
        "EventStoreHandler",
        "CAPABILITY_EVENT_STORE",
        "crustcomp_sdk::plugin::event",
    ] {
        assert!(
            primitives.contains(&expected),
            "sdk_primitives missing '{expected}'"
        );
    }
    let verify_cmds: Vec<&str> = contract_json["verification_commands"]
        .as_array()
        .expect("verification_commands array")
        .iter()
        .filter_map(|v| v.as_str())
        .collect();
    assert!(
        verify_cmds
            .iter()
            .any(|cmd| cmd.contains("--with-responses")),
        "verification_commands missing --with-responses"
    );

    assert_eq!(responses[3]["id"], 4);
    assert_eq!(responses[3]["result"]["isError"], false);
    assert!(mcp_plug_dir.join("Cargo.toml").is_file());
    assert!(mcp_plug_dir.join("plugin.toml").is_file());
    assert!(mcp_plug_dir.join("src/main.rs").is_file());
}
