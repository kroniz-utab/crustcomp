mod e2e_common;

use std::fs;
use std::io::Write;
use std::process::{Command, Stdio};

use crust_config::CrustRoot;
use crust_inventory::{INVENTORY_SCHEMA_VERSION, InventoryConfig, ReadMode};
use crust_ipc::IPC_PROTO_MAJOR;
use crust_marketplace::{CORE_API_VERSION, load_installed_registry};
use crust_plugin_sdk::CAPABILITY_EVENT_STORE;
use e2e_common::{
    build_plugin_tarball, crustcomp_bin, mock_event_store_bin, resolve_seedcrust_fdsnws, run_cli,
    short_temp_root, workspace_root,
};
use serde_json::{Value, json};
use tempfile::TempDir;

fn call_mcp_stdio(root: &std::path::Path, requests: &[&str]) -> Vec<Value> {
    let mut child = Command::new(crustcomp_bin())
        .args(["--root", root.to_str().expect("utf8"), "mcp"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("spawn crustcomp mcp");
    {
        let stdin = child.stdin.as_mut().expect("stdin");
        for req in requests {
            writeln!(stdin, "{req}").expect("write mcp line");
        }
    }
    let out = child.wait_with_output().expect("wait mcp");
    assert!(
        out.status.success(),
        "crustcomp mcp exited non-zero: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str::<Value>(l).expect("valid JSON-RPC response line"))
        .collect()
}

fn initialize_msg() -> &'static str {
    r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2024-11-05","capabilities":{},"clientInfo":{"name":"e2e","version":"0.1.0"}}}"#
}

#[test]
fn t1_f01_05_core_api_and_ipc_major_unchanged() {
    assert_eq!(CORE_API_VERSION, "0.1.0");
    assert_eq!(IPC_PROTO_MAJOR, 1);
    assert_eq!(INVENTORY_SCHEMA_VERSION, 1);
}

#[test]
fn t1_f11_01_agent_pack_show_contains_event_store_and_response_inventory() {
    let show = run_cli(None, &["agent-pack", "show"]);
    assert!(
        show.status.success(),
        "agent-pack show failed: {}",
        String::from_utf8_lossy(&show.stderr)
    );
    let text = String::from_utf8_lossy(&show.stdout);
    for token in [
        "event-store",
        "TOPIC_EVENT",
        "open_response_inventory",
        "MmapResponseInventory",
        "--with-responses",
    ] {
        assert!(text.contains(token), "agent-pack show missing '{token}'");
    }
}

#[test]
fn t1_f11_02_mcp_get_plugin_contract_json_and_markdown() {
    let tmp = TempDir::new().expect("tempdir");
    let root = tmp.path().join("r");
    assert!(run_cli(Some(&root), &["init"]).status.success());

    let resps = call_mcp_stdio(
        &root,
        &[
            initialize_msg(),
            r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"get_plugin_contract","arguments":{"format":"json"}}}"#,
            r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"get_plugin_contract","arguments":{"format":"markdown"}}}"#,
        ],
    );
    assert_eq!(resps.len(), 3);

    let json_text = resps[1]["result"]["content"][0]["text"]
        .as_str()
        .expect("json contract text");
    let contract: Value = serde_json::from_str(json_text).expect("valid contract json");
    assert_eq!(contract["ipc_topics"]["TOPIC_EVENT"], json!(4));
    assert_eq!(contract["event_contract"]["topic_id"], json!(4));
    assert!(json_text.contains("event-store"));
    assert!(json_text.contains("open_response_inventory"));

    let md_text = resps[2]["result"]["content"][0]["text"]
        .as_str()
        .expect("markdown contract text");
    let skill_disk = fs::read_to_string(
        workspace_root().join("docs/agent-pack/crustcomp-plugin-authoring/SKILL.md"),
    )
    .expect("read SKILL.md");
    assert_eq!(md_text, skill_disk);
}

#[test]
fn t1_f11_03_adr_and_decisions_index_consistent() {
    let repo = workspace_root();
    let adr10 =
        fs::read_to_string(repo.join("docs/adr/0010-opt-in-tier2-response-inventory-cache.md"))
            .expect("ADR 0010");
    let adr11 =
        fs::read_to_string(repo.join("docs/adr/0011-canonical-event-store-ipc-contract.md"))
            .expect("ADR 0011");
    assert!(adr10.to_ascii_lowercase().contains("accepted"));
    assert!(adr11.to_ascii_lowercase().contains("accepted"));

    let decisions = fs::read_to_string(repo.join("rust/DECISIONS.md")).expect("DECISIONS.md");
    assert!(decisions.contains("0010"));
    assert!(decisions.contains("0011"));

    let readme = fs::read_to_string(repo.join("README.md")).expect("README.md");
    let plan = fs::read_to_string(repo.join("docs/PLAN.md")).expect("PLAN.md");
    assert!(readme.contains("0011") || readme.contains("0010"));
    assert!(plan.contains("0011") || plan.contains("0010"));
}

#[test]
fn t1_f11_04_guides_and_glossary_reflect_secondary_cache_and_terms() {
    let repo = workspace_root();
    let glossary = fs::read_to_string(repo.join("GLOSSARY.md")).expect("GLOSSARY.md");
    let rust_glossary =
        fs::read_to_string(repo.join("rust/GLOSSARY.md")).expect("rust/GLOSSARY.md");
    let g2 = fs::read_to_string(repo.join("docs/guides/02-folder-architecture.md")).expect("g2");
    let g3 = fs::read_to_string(repo.join("docs/guides/03-toml-configuration.md")).expect("g3");
    let g5 = fs::read_to_string(repo.join("docs/guides/05-config-recommendations.md")).expect("g5");

    for doc in [&glossary, &rust_glossary] {
        assert!(doc.contains("event-store") || doc.contains("inventory-responses.rkyv"));
    }
    assert!(g2.contains("inventory-responses.rkyv"));
    assert!(g3.contains("sync_responses"));
    assert!(g3.contains("--with-responses"));
    assert!(g5.contains("inventory-responses.rkyv") || g5.contains("sync_responses"));
}

#[test]
fn t1_f11_05_research_and_migration_docs_reference_fdsn_contracts() {
    let repo = workspace_root();
    let research = fs::read_to_string(repo.join("docs/research/modular-plugin-ipc.md"))
        .expect("modular-plugin-ipc.md");
    let migration =
        fs::read_to_string(repo.join("docs/migration-from-seiscomp.md")).expect("migration.md");
    let g4 =
        fs::read_to_string(repo.join("docs/guides/04-migrating-from-seiscomp.md")).expect("g4");
    let map = fs::read_to_string(repo.join("rust/MAP.md")).expect("rust/MAP.md");

    assert!(research.contains("event-store"));
    assert!(research.contains("TOPIC_EVENT"));
    assert!(
        migration.contains("--with-responses") || migration.contains("inventory-responses.rkyv")
    );
    assert!(g4.contains("--with-responses") || g4.contains("inventory-responses.rkyv"));
    assert!(map.contains("inventory-responses.rkyv") && map.contains("crust_plugin_sdk::event"));
}

#[test]
fn t2_f01_04_missing_crustcomp_root_exits_cleanly() {
    let tmp = TempDir::new().expect("tempdir");
    let out = Command::new(crustcomp_bin())
        .current_dir(tmp.path())
        .env_remove("CRUSTCOMP_ROOT")
        .env_remove("HOME")
        .arg("status")
        .output()
        .expect("run status without root");
    assert!(!out.status.success());
    assert!(!tmp.path().join(".crustcomp").exists());
}

#[test]
fn t2_f11_01_mcp_malformed_jsonrpc_and_unknown_tool() {
    let tmp = TempDir::new().expect("tempdir");
    let root = tmp.path().join("r");
    assert!(run_cli(Some(&root), &["init"]).status.success());

    let resps = call_mcp_stdio(
        &root,
        &[
            "{invalid",
            r#"{"jsonrpc":"1.0","id":2,"method":"initialize","params":{}}"#,
            r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"no_such_tool","arguments":{}}}"#,
        ],
    );
    assert_eq!(resps.len(), 3);
    assert_eq!(resps[0]["error"]["code"], json!(-32700));
    assert_eq!(resps[1]["error"]["code"], json!(-32600));
    let code3 = resps[2]["error"]["code"].as_i64().expect("error code");
    assert!(
        code3 == -32601 || code3 == -32602,
        "unexpected code {code3}"
    );
}

#[test]
fn t2_f11_02_agent_pack_export_preserve_vs_force() {
    let tmp = TempDir::new().expect("tempdir");
    let root = tmp.path().join("r");
    assert!(run_cli(Some(&root), &["init"]).status.success());

    let skill_path = root.join("share/agent-pack/crustcomp-plugin-authoring/SKILL.md");
    fs::write(&skill_path, "custom-operator-edit").expect("write custom");

    let no_force = run_cli(Some(&root), &["agent-pack", "export"]);
    assert!(no_force.status.success());
    assert_eq!(
        fs::read_to_string(&skill_path).expect("read"),
        "custom-operator-edit"
    );

    let with_force = run_cli(Some(&root), &["agent-pack", "export", "--force"]);
    assert!(with_force.status.success());
    assert!(
        fs::read_to_string(&skill_path)
            .expect("read restored")
            .contains("event-store")
    );
}

#[test]
fn t2_f11_03_glossary_canonical_terminology_audit() {
    let repo = workspace_root();
    let check_files = [
        repo.join("README.md"),
        repo.join("docs/guides/02-folder-architecture.md"),
        repo.join("docs/guides/03-toml-configuration.md"),
        repo.join("docs/adr/0010-opt-in-tier2-response-inventory-cache.md"),
        repo.join("docs/adr/0011-canonical-event-store-ipc-contract.md"),
        repo.join("docs/agent-pack/crustcomp-plugin-authoring/SKILL.md"),
    ];
    for path in &check_files {
        let content =
            fs::read_to_string(path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
        for forbidden in [
            "station-config",
            "binding-group",
            "Binding Group",
            "master-key",
        ] {
            assert!(
                !content.contains(forbidden),
                "{} contains deprecated term '{forbidden}'",
                path.display()
            );
        }
    }
    let glossary = fs::read_to_string(repo.join("GLOSSARY.md")).expect("GLOSSARY.md");
    for canonical in [
        "Plugin",
        "Inventory",
        "Scope",
        "Supervisor",
        "Station Binding",
        "Binding Profile",
    ] {
        assert!(
            glossary.contains(canonical),
            "GLOSSARY.md missing '{canonical}'"
        );
    }
}

#[test]
fn t2_f11_04_toml_config_guide_inventory_defaults_match_code() {
    let defaults = InventoryConfig::default();
    assert_eq!(defaults.source.as_str(), "files");
    assert_eq!(defaults.read_mode, ReadMode::Rkyv);
    assert!(!defaults.sync_responses);

    let g3 = fs::read_to_string(workspace_root().join("docs/guides/03-toml-configuration.md"))
        .expect("read g3");
    assert!(g3.contains("source = \"files\""));
    assert!(g3.contains("read_mode = \"rkyv\""));
    assert!(g3.contains("sync_responses = false"));
}

#[test]
fn t2_f11_05_get_plugin_contract_json_schema_completeness() {
    let tmp = TempDir::new().expect("tempdir");
    let root = tmp.path().join("r");
    assert!(run_cli(Some(&root), &["init"]).status.success());

    let resps = call_mcp_stdio(
        &root,
        &[
            initialize_msg(),
            r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"get_plugin_contract","arguments":{"format":"json"}}}"#,
        ],
    );
    let text = resps[1]["result"]["content"][0]["text"]
        .as_str()
        .expect("contract text");
    for key in [
        "event-store",
        "TOPIC_EVENT",
        "open_response_inventory",
        "MmapResponseInventory",
        "EventStoreHandler",
    ] {
        assert!(text.contains(key), "contract JSON missing '{key}'");
    }
}

#[test]
fn t3_07_mcp_contract_matches_event_store_install_gate() {
    let (tmp, root_path) = short_temp_root();
    assert!(run_cli(Some(&root_path), &["init"]).status.success());
    let crust_root = CrustRoot::from_path(&root_path).expect("crust root");

    let resps = call_mcp_stdio(
        &root_path,
        &[
            initialize_msg(),
            r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"get_plugin_contract","arguments":{"format":"json"}}}"#,
        ],
    );
    let contract: Value = serde_json::from_str(
        resps[1]["result"]["content"][0]["text"]
            .as_str()
            .expect("text"),
    )
    .expect("json");
    assert_eq!(
        contract["core_api_version"].as_str(),
        Some(CORE_API_VERSION)
    );
    assert_eq!(
        contract["ipc_proto_major"].as_u64(),
        Some(u64::from(IPC_PROTO_MAJOR))
    );

    let archive = build_plugin_tarball(
        tmp.path(),
        "contract-bus",
        mock_event_store_bin(),
        vec![CAPABILITY_EVENT_STORE],
        vec![],
        None,
    );
    assert!(
        run_cli(
            Some(&root_path),
            &["plugin", "install", archive.to_str().expect("utf8")],
        )
        .status
        .success()
    );
    let reg = load_installed_registry(&crust_root).expect("reg");
    let rec = reg
        .plugins
        .iter()
        .find(|p| p.name == "contract-bus")
        .expect("installed");
    assert_eq!(rec.provides, vec![CAPABILITY_EVENT_STORE]);
}

#[test]
fn t3_13_plugin_new_scaffold_with_event_store_and_open_response_inventory_compiles_offline() {
    let tmp = TempDir::new().expect("tempdir");
    let plug_dir = tmp.path().join("fdsn-plug");
    let sdk = workspace_root().join("crates/crust-plugin-sdk");
    let scaffold = run_cli(
        None,
        &[
            "plugin",
            "new",
            "fdsn-plug",
            "--out",
            plug_dir.to_str().expect("utf8"),
            "--sdk-path",
            sdk.to_str().expect("utf8"),
        ],
    );
    assert!(
        scaffold.status.success(),
        "scaffold failed: {}",
        String::from_utf8_lossy(&scaffold.stderr)
    );

    let mut main_rs = fs::read_to_string(plug_dir.join("src/main.rs")).expect("read main.rs");
    main_rs.push_str(
        r#"
#[allow(dead_code)]
fn _fdsn_contract_smoke(ctx: &crust_plugin_sdk::PluginContext) -> &'static str {
    let _ = ctx.open_response_inventory();
    crust_plugin_sdk::CAPABILITY_EVENT_STORE
}
"#,
    );
    fs::write(plug_dir.join("src/main.rs"), main_rs).expect("write updated main.rs");

    let target_dir = workspace_root()
        .join("target")
        .join("test-scaffold-fdsn-plug");
    let cargo_check = Command::new("cargo")
        .current_dir(&plug_dir)
        .args(["check", "--offline", "--target-dir"])
        .arg(&target_dir)
        .output()
        .expect("run cargo check --offline");
    assert!(
        cargo_check.status.success(),
        "scaffolded plugin cargo check failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&cargo_check.stdout),
        String::from_utf8_lossy(&cargo_check.stderr)
    );
}

#[test]
fn t3_15_cross_check_docs_mcp_sdk_and_optional_seedcrust_check() {
    let tmp = TempDir::new().expect("tempdir");
    let root = tmp.path().join("r");
    assert!(run_cli(Some(&root), &["init"]).status.success());

    let resps = call_mcp_stdio(
        &root,
        &[
            initialize_msg(),
            r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"get_plugin_contract","arguments":{"format":"markdown"}}}"#,
        ],
    );
    let md = resps[1]["result"]["content"][0]["text"]
        .as_str()
        .expect("md");
    assert!(md.contains(CAPABILITY_EVENT_STORE));
    assert!(md.contains("open_response_inventory"));

    if let Some(seed) = resolve_seedcrust_fdsnws() {
        let scratch = tempfile::Builder::new()
            .prefix("cc-sc-")
            .tempdir_in("/tmp")
            .expect("scratch target in /tmp");
        let check = Command::new("cargo")
            .env("TMPDIR", "/tmp")
            .args([
                "check",
                "--manifest-path",
                seed.repo_dir.join("Cargo.toml").to_str().expect("utf8"),
                "--locked",
                "--offline",
                "-p",
                "crust-fdsnws",
                "--target-dir",
                scratch.path().to_str().expect("utf8"),
            ])
            .output()
            .expect("cargo check seedcrust");
        assert!(
            check.status.success(),
            "seedcrust check failed:\nstdout={}\nstderr={}",
            String::from_utf8_lossy(&check.stdout),
            String::from_utf8_lossy(&check.stderr)
        );
    }
}
