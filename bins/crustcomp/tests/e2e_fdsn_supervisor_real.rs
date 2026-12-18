mod e2e_common;

use std::fs;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use crustcomp_sdk::config::{CrustRoot, StationId};
use crustcomp_sdk::plugin::{
    CAPABILITY_EVENT_STORE, EventOrderBy, EventQuery, EventStoreRequest, EventStoreResponse,
    discover_event_store_providers, send_event_request_uds,
};
use e2e_common::{
    FDSNWS_OVERRIDE_TOML, SeedcrustPaths, SupervisorGuard, build_plugin_tarball, crustcomp_bin,
    fix_event_01, fix_quakeml_01, fix_stxml_01, http_get_localhost, mock_event_store_bin,
    parse_bound_http_addr, resolve_seedcrust_fdsnws, resolve_seedcrust_from, run_cli,
    short_temp_root, wait_plugins_healthy,
};
use serde_json::Value;
use tempfile::TempDir;

macro_rules! require_seedcrust_or_skip {
    () => {
        match resolve_seedcrust_fdsnws() {
            Some(paths) => paths,
            None => {
                eprintln!(
                    "skipping real seedcrust test (set CRUSTCOMP_REQUIRE_SEEDCRUST=1 to enforce)"
                );
                return;
            }
        }
    };
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct GitRepoSnapshot {
    head: String,
    status_porcelain: String,
    diff_unstaged: Vec<u8>,
    diff_staged: Vec<u8>,
}

fn run_git_capture(repo_dir: &Path, args: &[&str]) -> Vec<u8> {
    let out = Command::new("git")
        .arg("-C")
        .arg(repo_dir)
        .args(args)
        .output()
        .unwrap_or_else(|e| panic!("run git {args:?} in {}: {e}", repo_dir.display()));
    assert!(
        out.status.success(),
        "git {:?} failed in {}: {}",
        args,
        repo_dir.display(),
        String::from_utf8_lossy(&out.stderr)
    );
    out.stdout
}

fn capture_git_snapshot(repo_dir: &Path) -> GitRepoSnapshot {
    GitRepoSnapshot {
        head: String::from_utf8_lossy(&run_git_capture(repo_dir, &["rev-parse", "HEAD"]))
            .trim()
            .to_string(),
        status_porcelain: String::from_utf8_lossy(&run_git_capture(
            repo_dir,
            &["status", "--porcelain=v1", "--untracked-files=all"],
        ))
        .into_owned(),
        diff_unstaged: run_git_capture(repo_dir, &["diff", "--binary"]),
        diff_staged: run_git_capture(repo_dir, &["diff", "--cached", "--binary"]),
    }
}

fn verify_git_unmodified(repo_dir: &Path, before: &GitRepoSnapshot) -> Result<(), String> {
    let after = capture_git_snapshot(repo_dir);
    if &after == before {
        return Ok(());
    }
    Err(format!(
        "git repository mutated in {}:\nHEAD before: {}\nHEAD after: {}\nstatus before:\n{}\nstatus after:\n{}\nunstaged diff changed: {}\nstaged diff changed: {}",
        repo_dir.display(),
        before.head,
        after.head,
        before.status_porcelain,
        after.status_porcelain,
        before.diff_unstaged != after.diff_unstaged,
        before.diff_staged != after.diff_staged,
    ))
}

fn assert_git_unmodified(repo_dir: &Path, before: &GitRepoSnapshot) {
    if let Err(err) = verify_git_unmodified(repo_dir, before) {
        panic!("{err}");
    }
}

fn cached_crust_fdsnws_archive_bytes(seed: &SeedcrustPaths) -> &'static [u8] {
    static ARCHIVE_BYTES: OnceLock<Vec<u8>> = OnceLock::new();
    ARCHIVE_BYTES.get_or_init(|| {
        let defaults =
            fs::read_to_string(&seed.defaults_toml).expect("read seedcrust defaults.toml");
        let stage = TempDir::new().expect("stage tempdir for crust-fdsnws archive");
        let archive = build_plugin_tarball(
            stage.path(),
            "crust-fdsnws",
            &seed.fdsnws_bin,
            vec!["fdsnws"],
            vec![CAPABILITY_EVENT_STORE],
            Some(&defaults),
        );
        fs::read(&archive).expect("read staged crust-fdsnws archive")
    })
}

fn setup_crust_fdsnws(
    tmp_dir: &Path,
    root: &Path,
    seed: &SeedcrustPaths,
    extra_override_toml: Option<&str>,
) {
    let archive = tmp_dir.join("crust-fdsnws-0.1.0.tar.zst");
    fs::write(&archive, cached_crust_fdsnws_archive_bytes(seed))
        .expect("write cached crust-fdsnws archive");
    let inst = run_cli(
        Some(root),
        &["plugin", "install", archive.to_str().expect("utf8 archive")],
    );
    assert!(
        inst.status.success(),
        "install crust-fdsnws failed: {}",
        String::from_utf8_lossy(&inst.stderr)
    );
    assert!(
        run_cli(Some(root), &["enable", "crust-fdsnws"])
            .status
            .success()
    );
    let mut override_cfg = String::from(FDSNWS_OVERRIDE_TOML);
    if let Some(extra) = extra_override_toml {
        override_cfg.push('\n');
        override_cfg.push_str(extra);
        override_cfg.push('\n');
    }
    let plugin_cfg_dir = root.join("etc/plugins");
    fs::create_dir_all(&plugin_cfg_dir).expect("mkdir etc/plugins");
    fs::write(plugin_cfg_dir.join("crust-fdsnws.toml"), override_cfg)
        .expect("write etc/plugins/crust-fdsnws.toml");
}

fn setup_mock_event_store(tmp_dir: &Path, root: &Path) {
    let archive = build_plugin_tarball(
        tmp_dir,
        "mock-event-store",
        mock_event_store_bin(),
        vec![CAPABILITY_EVENT_STORE],
        vec![],
        None,
    );
    let inst = run_cli(
        Some(root),
        &["plugin", "install", archive.to_str().expect("utf8 archive")],
    );
    assert!(
        inst.status.success(),
        "install mock-event-store failed: {}",
        String::from_utf8_lossy(&inst.stderr)
    );
    assert!(
        run_cli(Some(root), &["enable", "mock-event-store"])
            .status
            .success()
    );
}

fn import_quakeml_fixture(seed: &SeedcrustPaths, root: &Path, xml: &str, name: &str) {
    let qml_dir = root.join("tmp-quakeml");
    fs::create_dir_all(&qml_dir).expect("mkdir qml dir");
    fs::create_dir_all(root.join("var/data/crust-fdsnws")).expect("mkdir fdsnws data");
    let qml_path = qml_dir.join(name);
    fs::write(&qml_path, xml).expect("write quakeml");

    let out = Command::new(&seed.fdsnws_bin)
        .current_dir(root)
        .args([
            "--root",
            root.to_str().expect("utf8 root"),
            "event",
            "import",
            qml_path.to_str().expect("utf8 qml"),
        ])
        .output()
        .expect("run crust-fdsnws event import");
    assert!(
        out.status.success(),
        "crust-fdsnws event import failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn t1_f01_04_seedcrust_worktrees_unmodified() {
    let seed = require_seedcrust_or_skip!();
    let before_seed = capture_git_snapshot(&seed.repo_dir);
    let sibling_main = e2e_common::workspace_root().join("../seedcrust");
    let before_sibling = sibling_main
        .join(".git")
        .exists()
        .then(|| capture_git_snapshot(&sibling_main));

    let defaults = fs::read_to_string(&seed.defaults_toml).expect("read seedcrust defaults.toml");
    assert!(
        !defaults.trim().is_empty(),
        "seedcrust defaults.toml must be non-empty"
    );
    assert!(
        fs::metadata(&seed.fdsnws_bin)
            .expect("stat crust-fdsnws binary")
            .len()
            > 0,
        "crust-fdsnws binary must be non-empty"
    );

    assert_git_unmodified(&seed.repo_dir, &before_seed);
    if let Some(before) = before_sibling.as_ref() {
        assert_git_unmodified(&sibling_main, before);
    }
}

#[test]
fn t1_f12_01_crust_fdsnws_compiles_locked_against_updated_crustcomp_sdk() {
    let seed = require_seedcrust_or_skip!();
    let before = capture_git_snapshot(&seed.repo_dir);
    let scratch = tempfile::Builder::new()
        .prefix("cc-sc-")
        .tempdir_in("/tmp")
        .expect("scratch target");
    let out = Command::new("cargo")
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
        .expect("cargo check crust-fdsnws");
    assert!(
        out.status.success(),
        "cargo check --locked --offline -p crust-fdsnws failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    drop(scratch);
    assert_git_unmodified(&seed.repo_dir, &before);
}

#[test]
fn t1_f12_02_crust_fdsnws_starts_and_passes_health_under_crustcompd() {
    let seed = require_seedcrust_or_skip!();
    let (tmp, root) = short_temp_root();
    let _guard = SupervisorGuard::new(&root);
    assert!(run_cli(Some(&root), &["init"]).status.success());

    setup_crust_fdsnws(tmp.path(), &root, &seed, None);
    assert!(run_cli(Some(&root), &["start"]).status.success());

    let status = wait_plugins_healthy(&root, &["crust-fdsnws"], Duration::from_secs(15));
    assert_eq!(status["plugins"][0]["state"], "running");
    assert_eq!(status["plugins"][0]["healthy"], true);

    let log_path = CrustRoot::from_path(&root)
        .expect("crust root")
        .var_log_dir()
        .join("crust-fdsnws.log");
    let addr = parse_bound_http_addr(&log_path, &root, Duration::from_secs(10));
    let (code, _body) = http_get_localhost(addr, "/healthz");
    assert_eq!(code, 200);
}

#[test]
fn t1_f12_03_crust_fdsnws_serves_station_level_response_over_http() {
    let seed = require_seedcrust_or_skip!();
    let (tmp, root) = short_temp_root();
    let _guard = SupervisorGuard::new(&root);
    assert!(run_cli(Some(&root), &["init"]).status.success());
    let crust_root = CrustRoot::from_path(&root).expect("crust root");
    fs::write(crust_root.inventory_dir().join("stxml.xml"), fix_stxml_01()).expect("write stxml");
    assert!(
        run_cli(Some(&root), &["inventory", "sync", "--with-responses"])
            .status
            .success()
    );

    setup_crust_fdsnws(tmp.path(), &root, &seed, None);
    assert!(run_cli(Some(&root), &["start"]).status.success());
    wait_plugins_healthy(&root, &["crust-fdsnws"], Duration::from_secs(15));

    let addr = parse_bound_http_addr(
        &crust_root.var_log_dir().join("crust-fdsnws.log"),
        &root,
        Duration::from_secs(10),
    );
    let (code, body) = http_get_localhost(
        addr,
        "/fdsnws/station/1/query?net=IU&sta=ANMO&level=response",
    );
    assert_eq!(code, 200, "unexpected body: {body}");
    assert!(body.contains("<FDSNStationXML"));
    assert!(body.contains("<Response>"));
    assert!(body.contains("<PolesZeros>"));
    assert!(body.contains("<StageGain>"));
    assert!(body.contains("sourceID"));
    assert!(body.contains("restrictedStatus"));
}

#[test]
fn t1_f12_04_crust_fdsnws_event_contract_interop_with_event_store_provider() {
    let seed = require_seedcrust_or_skip!();
    let (tmp, root) = short_temp_root();
    let _guard = SupervisorGuard::new(&root);
    assert!(run_cli(Some(&root), &["init"]).status.success());
    let crust_root = CrustRoot::from_path(&root).expect("crust root");

    import_quakeml_fixture(&seed, &root, fix_quakeml_01(), "fix_quakeml_01.xml");
    setup_mock_event_store(tmp.path(), &root);
    setup_crust_fdsnws(tmp.path(), &root, &seed, None);
    assert!(run_cli(Some(&root), &["start"]).status.success());

    wait_plugins_healthy(
        &root,
        &["mock-event-store", "crust-fdsnws"],
        Duration::from_secs(15),
    );

    let providers = discover_event_store_providers(&crust_root).expect("discover");
    assert_eq!(providers.len(), 1);
    assert_eq!(providers[0].plugin_name, "mock-event-store");

    let mut ev = fix_event_01().into_iter().next().expect("ev-pref");
    ev.public_id = "ev-interop-live".to_string();
    match send_event_request_uds(
        &providers[0].socket_path,
        "crust-fdsnws",
        &EventStoreRequest::UpsertEvents { events: vec![ev] },
    )
    .expect("upsert via UDS")
    {
        EventStoreResponse::Upserted { count } => assert_eq!(count, 1),
        other => panic!("{other:?}"),
    }
    match send_event_request_uds(
        &providers[0].socket_path,
        "crust-fdsnws",
        &EventStoreRequest::Query(EventQuery {
            event_ids: vec!["ev-interop-live".to_string()],
            ..Default::default()
        }),
    )
    .expect("query via UDS")
    {
        EventStoreResponse::Events { events, .. } => {
            assert_eq!(events.len(), 1);
            assert_eq!(events[0].public_id, "ev-interop-live");
        }
        other => panic!("{other:?}"),
    }

    let addr = parse_bound_http_addr(
        &crust_root.var_log_dir().join("crust-fdsnws.log"),
        &root,
        Duration::from_secs(10),
    );
    let (xml_code, xml_body) = http_get_localhost(addr, "/fdsnws/event/1/query?eventid=ev-pref");
    assert_eq!(xml_code, 200, "xml event query body: {xml_body}");
    assert!(xml_body.contains("ev-pref"));

    let (txt_code, txt_body) =
        http_get_localhost(addr, "/fdsnws/event/1/query?eventid=ev-pref&format=text");
    assert_eq!(txt_code, 200, "text event query body: {txt_body}");
    assert!(txt_body.contains("ev-pref"));
}

#[test]
fn t1_f12_05_crust_fdsnws_reload_and_clean_stop_under_supervisor() {
    let seed = require_seedcrust_or_skip!();
    let (tmp, root) = short_temp_root();
    let _guard = SupervisorGuard::new(&root);
    assert!(run_cli(Some(&root), &["init"]).status.success());

    setup_crust_fdsnws(tmp.path(), &root, &seed, None);
    assert!(run_cli(Some(&root), &["start"]).status.success());
    wait_plugins_healthy(&root, &["crust-fdsnws"], Duration::from_secs(15));

    let rel = run_cli(Some(&root), &["reload", "--json"]);
    assert!(
        rel.status.success(),
        "reload failed: {}",
        String::from_utf8_lossy(&rel.stderr)
    );
    let parsed: Value = serde_json::from_slice(&rel.stdout).expect("reload json");
    assert_eq!(parsed["reloaded"][0]["plugin"], "crust-fdsnws");
    assert_eq!(parsed["reloaded"][0]["status"], "reloaded");

    let stop = run_cli(Some(&root), &["stop"]);
    assert!(
        stop.status.success(),
        "stop failed: {}",
        String::from_utf8_lossy(&stop.stderr)
    );
    let crust_root = CrustRoot::from_path(&root).expect("crust root");
    assert!(!crust_root.var_run_dir().join("crust-fdsnws.sock").exists());
    assert!(!crust_root.var_run_dir().join("crustcompd.pid").exists());
}

#[test]
fn t2_f01_01_dirty_seedcrust_abort_guard() {
    let tmp = TempDir::new().expect("tempdir");
    let repo = tmp.path();
    run_git_capture(repo, &["init"]);
    fs::write(repo.join("Cargo.toml"), "[workspace]\n").expect("write Cargo.toml");
    run_git_capture(repo, &["add", "Cargo.toml"]);
    run_git_capture(
        repo,
        &[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.com",
            "commit",
            "-m",
            "init",
        ],
    );

    let clean_snap = capture_git_snapshot(repo);
    assert!(verify_git_unmodified(repo, &clean_snap).is_ok());

    fs::write(repo.join("Cargo.toml"), "[workspace]\n# pre-existing wip\n")
        .expect("write pre-existing wip");
    let dirty_snap = capture_git_snapshot(repo);
    assert!(verify_git_unmodified(repo, &dirty_snap).is_ok());

    fs::write(
        repo.join("Cargo.toml"),
        "[workspace]\n# mutated during test\n",
    )
    .expect("mutate tracked file");
    assert!(verify_git_unmodified(repo, &dirty_snap).is_err());

    fs::write(repo.join("Cargo.toml"), "[workspace]\n# pre-existing wip\n").expect("restore wip");
    assert!(verify_git_unmodified(repo, &dirty_snap).is_ok());

    let untracked = repo.join("leaked_artifact.tmp");
    fs::write(&untracked, "leak\n").expect("write untracked");
    assert!(verify_git_unmodified(repo, &dirty_snap).is_err());
    fs::remove_file(&untracked).expect("remove untracked");
    assert!(verify_git_unmodified(repo, &dirty_snap).is_ok());

    run_git_capture(repo, &["add", "Cargo.toml"]);
    assert!(verify_git_unmodified(repo, &dirty_snap).is_err());
}

#[test]
fn t2_f01_05_var_run_perms_and_daemon_lock() {
    let (_tmp, root) = short_temp_root();
    let _guard = SupervisorGuard::new(&root);
    assert!(run_cli(Some(&root), &["init"]).status.success());
    setup_mock_event_store(_tmp.path(), &root);
    assert!(run_cli(Some(&root), &["start"]).status.success());
    wait_plugins_healthy(&root, &["mock-event-store"], Duration::from_secs(15));

    let crust_root = CrustRoot::from_path(&root).expect("crust root");
    let run_mode = fs::metadata(crust_root.var_run_dir())
        .expect("var/run stat")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(run_mode, 0o700, "var/run must be 0700");

    let sock_mode = fs::metadata(crust_root.var_run_dir().join("mock-event-store.sock"))
        .expect("plugin sock stat")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(sock_mode, 0o600, "plugin socket must be 0600");

    let second = run_cli(Some(&root), &["start", "--foreground"]);
    assert!(
        !second.status.success(),
        "second crustcompd foreground start must fail on crustcompd.lock"
    );
    let err = String::from_utf8_lossy(&second.stderr);
    assert!(
        err.contains("already running") || err.contains("crustcompd.lock"),
        "expected lock error in stderr, got: {err}"
    );
}

#[test]
fn t2_f12_01_crust_fdsnws_empty_inventory_nodata_204_vs_404() {
    let seed = require_seedcrust_or_skip!();
    let (tmp, root) = short_temp_root();
    let _guard = SupervisorGuard::new(&root);
    assert!(run_cli(Some(&root), &["init"]).status.success());
    setup_crust_fdsnws(tmp.path(), &root, &seed, None);
    assert!(run_cli(Some(&root), &["start"]).status.success());
    wait_plugins_healthy(&root, &["crust-fdsnws"], Duration::from_secs(15));

    let addr = parse_bound_http_addr(
        &CrustRoot::from_path(&root)
            .expect("crust root")
            .var_log_dir()
            .join("crust-fdsnws.log"),
        &root,
        Duration::from_secs(10),
    );
    let (c204, b204) = http_get_localhost(addr, "/fdsnws/station/1/query");
    assert_eq!(c204, 204);
    assert!(b204.is_empty());

    let (c404, b404) = http_get_localhost(addr, "/fdsnws/station/1/query?nodata=404");
    assert_eq!(c404, 404);
    for section in [
        "Error 404",
        "Usage details are available from",
        "Request:",
        "Request Submitted:",
        "Service version:",
    ] {
        assert!(
            b404.contains(section),
            "404 body missing '{section}':\n{b404}"
        );
    }
}

#[test]
fn t2_f12_02_crust_fdsnws_level_response_format_text_returns_400() {
    let seed = require_seedcrust_or_skip!();
    let (tmp, root) = short_temp_root();
    let _guard = SupervisorGuard::new(&root);
    assert!(run_cli(Some(&root), &["init"]).status.success());
    let crust_root = CrustRoot::from_path(&root).expect("crust root");
    fs::write(crust_root.inventory_dir().join("stxml.xml"), fix_stxml_01()).expect("write");
    setup_crust_fdsnws(tmp.path(), &root, &seed, None);
    assert!(run_cli(Some(&root), &["start"]).status.success());
    wait_plugins_healthy(&root, &["crust-fdsnws"], Duration::from_secs(15));

    let addr = parse_bound_http_addr(
        &crust_root.var_log_dir().join("crust-fdsnws.log"),
        &root,
        Duration::from_secs(10),
    );
    let (code, body) =
        http_get_localhost(addr, "/fdsnws/station/1/query?level=response&format=text");
    assert_eq!(code, 400, "unexpected body: {body}");
}

#[test]
fn t2_f12_03_crust_fdsnws_includerestricted_false_vs_true() {
    let seed = require_seedcrust_or_skip!();
    let (tmp, root) = short_temp_root();
    let _guard = SupervisorGuard::new(&root);
    assert!(run_cli(Some(&root), &["init"]).status.success());
    let crust_root = CrustRoot::from_path(&root).expect("crust root");
    fs::write(crust_root.inventory_dir().join("stxml.xml"), fix_stxml_01()).expect("write");
    assert!(
        run_cli(Some(&root), &["inventory", "sync", "--with-responses"])
            .status
            .success()
    );

    setup_crust_fdsnws(tmp.path(), &root, &seed, None);
    assert!(run_cli(Some(&root), &["start"]).status.success());
    wait_plugins_healthy(&root, &["crust-fdsnws"], Duration::from_secs(15));

    let addr = parse_bound_http_addr(
        &crust_root.var_log_dir().join("crust-fdsnws.log"),
        &root,
        Duration::from_secs(10),
    );
    let (c_false, _) = http_get_localhost(
        addr,
        "/fdsnws/station/1/query?net=IU&sta=PRIV&includerestricted=false",
    );
    assert_eq!(c_false, 204);

    let (c_true, b_true) = http_get_localhost(
        addr,
        "/fdsnws/station/1/query?net=IU&sta=PRIV&includerestricted=true",
    );
    assert_eq!(c_true, 200);
    assert!(b_true.contains("code=\"PRIV\""));
}

#[test]
fn t2_f12_04_crust_fdsnws_uri_over_2000_bytes_returns_414() {
    let seed = require_seedcrust_or_skip!();
    let (tmp, root) = short_temp_root();
    let _guard = SupervisorGuard::new(&root);
    assert!(run_cli(Some(&root), &["init"]).status.success());
    setup_crust_fdsnws(tmp.path(), &root, &seed, None);
    assert!(run_cli(Some(&root), &["start"]).status.success());
    wait_plugins_healthy(&root, &["crust-fdsnws"], Duration::from_secs(15));

    let addr = parse_bound_http_addr(
        &CrustRoot::from_path(&root)
            .expect("crust root")
            .var_log_dir()
            .join("crust-fdsnws.log"),
        &root,
        Duration::from_secs(10),
    );
    let long_param = "a".repeat(2050);
    let (code, _) = http_get_localhost(
        addr,
        &format!("/fdsnws/event/1/query?contributor={long_param}"),
    );
    assert_eq!(code, 414);
}

#[test]
fn t2_f12_05_crust_fdsnws_gating_require_seedcrust() {
    let bogus = "/nonexistent/seedcrust/path";
    assert!(
        resolve_seedcrust_from(false, Some(bogus), None, None)
            .expect("skip")
            .is_none()
    );
    let err = resolve_seedcrust_from(true, Some(bogus), Some(bogus), None)
        .expect_err("require=1 missing path must fail loudly");
    assert!(err.contains("CRUSTCOMP_REQUIRE_SEEDCRUST=1"));
    assert!(err.contains(bogus));

    let tmp = TempDir::new().expect("tempdir");
    let fake_repo = tmp.path().join("seedcrust");
    fs::create_dir_all(fake_repo.join("plugins/crust-fdsnws")).expect("mkdir");
    fs::create_dir_all(fake_repo.join("target/debug")).expect("mkdir");
    fs::write(fake_repo.join("Cargo.toml"), "[workspace]\n").expect("cargo");
    fs::write(fake_repo.join("plugins/crust-fdsnws/defaults.toml"), "").expect("defaults");
    let fake_bin = fake_repo.join("target/debug/crust-fdsnws");
    fs::write(&fake_bin, b"bin").expect("bin");

    let resolved = resolve_seedcrust_from(
        true,
        Some(fake_bin.to_str().expect("utf8")),
        Some(fake_repo.to_str().expect("utf8")),
        None,
    )
    .expect("valid paths")
    .expect("some");
    assert_eq!(resolved.fdsnws_bin, fake_bin);
}

#[test]
fn t3_03_event_store_ipc_scope_filter_and_crustcompd_reload() {
    let (tmp, root) = short_temp_root();
    let _guard = SupervisorGuard::new(&root);
    assert!(run_cli(Some(&root), &["init"]).status.success());
    let crust_root = CrustRoot::from_path(&root).expect("crust root");
    fs::write(crust_root.inventory_dir().join("stxml.xml"), fix_stxml_01()).expect("write");
    assert!(
        run_cli(Some(&root), &["inventory", "sync", "--with-responses"])
            .status
            .success()
    );
    fs::create_dir_all(crust_root.stations_dir()).expect("mkdir stations");
    fs::write(
        crust_root.station_binding_path(&StationId::parse("IU.ANMO").expect("station id")),
        "tags = [\"regional\"]\n",
    )
    .expect("write station binding");

    setup_mock_event_store(tmp.path(), &root);
    assert!(run_cli(Some(&root), &["start"]).status.success());
    wait_plugins_healthy(&root, &["mock-event-store"], Duration::from_secs(15));

    assert!(
        run_cli(
            Some(&root),
            &[
                "plugin",
                "set-scope",
                "mock-event-store",
                "net:IU",
                "tag:regional"
            ],
        )
        .status
        .success()
    );
    assert!(run_cli(Some(&root), &["reload", "--json"]).status.success());

    let vis = run_cli(
        Some(&root),
        &["plugin", "visible-stations", "mock-event-store"],
    );
    assert!(vis.status.success());
    let vis_txt = String::from_utf8_lossy(&vis.stdout);
    assert!(vis_txt.contains("IU.ANMO"), "visible={vis_txt}");
}

#[test]
fn t3_08_crust_fdsnws_control_plane_scope_assign_reload_stop() {
    let seed = require_seedcrust_or_skip!();
    let before = capture_git_snapshot(&seed.repo_dir);
    let (tmp, root) = short_temp_root();
    let _guard = SupervisorGuard::new(&root);
    assert!(run_cli(Some(&root), &["init"]).status.success());
    let crust_root = CrustRoot::from_path(&root).expect("crust root");
    fs::write(crust_root.inventory_dir().join("stxml.xml"), fix_stxml_01()).expect("write");
    assert!(
        run_cli(Some(&root), &["inventory", "sync", "--with-responses"])
            .status
            .success()
    );

    setup_crust_fdsnws(tmp.path(), &root, &seed, None);
    assert!(run_cli(Some(&root), &["start"]).status.success());
    wait_plugins_healthy(&root, &["crust-fdsnws"], Duration::from_secs(15));

    assert!(
        run_cli(
            Some(&root),
            &["plugin", "set-scope", "crust-fdsnws", "net:IU"]
        )
        .status
        .success()
    );
    assert!(
        run_cli(
            Some(&root),
            &[
                "plugin",
                "assign-stations",
                "crust-fdsnws",
                "--generation",
                "1",
                "IU.ANMO",
            ],
        )
        .status
        .success()
    );
    let vis = run_cli(Some(&root), &["plugin", "visible-stations", "crust-fdsnws"]);
    assert!(vis.status.success());
    let vis_txt = String::from_utf8_lossy(&vis.stdout);
    assert!(vis_txt.contains("IU.ANMO"));
    assert!(!vis_txt.contains("GE.APE"));

    let rel = run_cli(Some(&root), &["reload", "--json"]);
    assert!(rel.status.success());
    let stop = run_cli(Some(&root), &["stop"]);
    assert!(stop.status.success());
    assert_git_unmodified(&seed.repo_dir, &before);
}

#[test]
fn t3_09_inventory_sync_with_responses_and_crust_fdsnws_station_xml_vs_text() {
    let seed = require_seedcrust_or_skip!();
    let (tmp, root) = short_temp_root();
    let _guard = SupervisorGuard::new(&root);
    assert!(run_cli(Some(&root), &["init"]).status.success());
    let crust_root = CrustRoot::from_path(&root).expect("crust root");
    fs::write(crust_root.inventory_dir().join("stxml.xml"), fix_stxml_01()).expect("write");
    assert!(
        run_cli(Some(&root), &["inventory", "sync", "--with-responses"])
            .status
            .success()
    );

    setup_crust_fdsnws(tmp.path(), &root, &seed, None);
    assert!(run_cli(Some(&root), &["start"]).status.success());
    wait_plugins_healthy(&root, &["crust-fdsnws"], Duration::from_secs(15));

    let addr = parse_bound_http_addr(
        &crust_root.var_log_dir().join("crust-fdsnws.log"),
        &root,
        Duration::from_secs(10),
    );
    let (xml_code, xml_body) = http_get_localhost(
        addr,
        "/fdsnws/station/1/query?net=IU&sta=ANMO&level=response&format=xml",
    );
    assert_eq!(xml_code, 200);
    assert!(xml_body.contains("schemaVersion=\"1.2\""));
    assert!(xml_body.contains("<Response>"));

    let (txt_code, txt_body) = http_get_localhost(
        addr,
        "/fdsnws/station/1/query?net=IU&level=channel&format=text&includerestricted=false",
    );
    assert_eq!(txt_code, 200, "body: {txt_body}");
    assert!(!txt_body.contains("|PRIV|"));
    let data_line = txt_body
        .lines()
        .find(|l| !l.starts_with('#') && !l.trim().is_empty())
        .expect("channel text row");
    assert_eq!(
        data_line.split('|').count(),
        17,
        "expected 17 FDSN station level=channel text columns in '{data_line}'"
    );
}

#[test]
fn t3_10_event_query_contract_and_crust_fdsnws_event_semantic_parity() {
    let seed = require_seedcrust_or_skip!();
    let (tmp, root) = short_temp_root();
    let _guard = SupervisorGuard::new(&root);
    assert!(run_cli(Some(&root), &["init"]).status.success());
    let crust_root = CrustRoot::from_path(&root).expect("crust root");

    import_quakeml_fixture(&seed, &root, fix_quakeml_01(), "fix_quakeml_01.xml");
    setup_mock_event_store(tmp.path(), &root);
    setup_crust_fdsnws(
        tmp.path(),
        &root,
        &seed,
        Some("[limits]\nevent_max_results = 4"),
    );
    assert!(run_cli(Some(&root), &["start"]).status.success());
    wait_plugins_healthy(
        &root,
        &["mock-event-store", "crust-fdsnws"],
        Duration::from_secs(15),
    );

    let sock = discover_event_store_providers(&crust_root)
        .expect("discover")
        .into_iter()
        .next()
        .expect("provider")
        .socket_path;
    let addr = parse_bound_http_addr(
        &crust_root.var_log_dir().join("crust-fdsnws.log"),
        &root,
        Duration::from_secs(10),
    );

    let ipc_anti = send_event_request_uds(
        &sock,
        "p",
        &EventStoreRequest::Query(EventQuery {
            geo: Some(crustcomp_sdk::plugin::EventGeoFilter::BBox {
                min_lat: Some(-40.0),
                max_lat: Some(40.0),
                min_lon: Some(170.0),
                max_lon: Some(-170.0),
            }),
            ..Default::default()
        }),
    )
    .expect("ipc anti");
    let (_, http_anti) = http_get_localhost(
        addr,
        "/fdsnws/event/1/query?minlat=-40&maxlat=40&minlon=170&maxlon=-170&format=text",
    );
    if let EventStoreResponse::Events { events, .. } = ipc_anti {
        assert_eq!(events.len(), 2);
    }
    assert!(http_anti.contains("ev-antimeridian-e") && http_anti.contains("ev-antimeridian-w"));

    let (_, http_polar) = http_get_localhost(
        addr,
        "/fdsnws/event/1/query?lat=85&lon=10&maxradius=10&format=text",
    );
    assert!(http_polar.contains("ev-polar"));

    let (_, http_mw) = http_get_localhost(
        addr,
        "/fdsnws/event/1/query?magnitudetype=Mw&minmag=5.0&format=text",
    );
    assert!(http_mw.contains("ev-pref"));

    let ipc_page = match send_event_request_uds(
        &sock,
        "p",
        &EventStoreRequest::Query(EventQuery {
            order_by: EventOrderBy::MagnitudeDesc,
            limit: Some(2),
            offset: 1,
            ..Default::default()
        }),
    )
    .expect("ipc page")
    {
        EventStoreResponse::Events { events, .. } => events,
        other => panic!("{other:?}"),
    };
    let (p_code, http_page) = http_get_localhost(
        addr,
        "/fdsnws/event/1/query?orderby=magnitude&limit=2&offset=2&format=text",
    );
    assert_eq!(p_code, 200, "http_page: {http_page}");
    let http_ids: Vec<&str> = http_page
        .lines()
        .filter(|l| !l.starts_with('#') && !l.trim().is_empty())
        .filter_map(|l| l.split('|').next())
        .collect();
    let ipc_ids: Vec<&str> = ipc_page.iter().map(|e| e.public_id.as_str()).collect();
    assert_eq!(http_ids, ipc_ids);

    let (c413, _) = http_get_localhost(addr, "/fdsnws/event/1/query?limit=5");
    assert_eq!(c413, 413);
    let (c400, _) = http_get_localhost(addr, "/fdsnws/event/1/query?eventid=ev-pref&minmag=2.0");
    assert_eq!(c400, 400);
}

#[test]
fn t4_01_full_fdsn_station_level_response_and_includerestricted_workflow() {
    let seed = require_seedcrust_or_skip!();
    let (tmp, root) = short_temp_root();
    let _guard = SupervisorGuard::new(&root);
    assert!(run_cli(Some(&root), &["init"]).status.success());
    let crust_root = CrustRoot::from_path(&root).expect("crust root");
    fs::write(crust_root.inventory_dir().join("stxml.xml"), fix_stxml_01()).expect("write");
    assert!(
        run_cli(Some(&root), &["inventory", "sync", "--with-responses"])
            .status
            .success()
    );

    setup_crust_fdsnws(tmp.path(), &root, &seed, None);
    assert!(run_cli(Some(&root), &["start"]).status.success());
    wait_plugins_healthy(&root, &["crust-fdsnws"], Duration::from_secs(15));
    assert!(
        run_cli(
            Some(&root),
            &["plugin", "set-scope", "crust-fdsnws", "net:IU"]
        )
        .status
        .success()
    );

    let addr = parse_bound_http_addr(
        &crust_root.var_log_dir().join("crust-fdsnws.log"),
        &root,
        Duration::from_secs(10),
    );
    assert_eq!(
        http_get_localhost(addr, "/fdsnws/station/1/query?level=network").0,
        200
    );
    assert_eq!(
        http_get_localhost(addr, "/fdsnws/station/1/query?level=station&format=text").0,
        200
    );
    assert_eq!(
        http_get_localhost(addr, "/fdsnws/station/1/query?level=channel&format=xml").0,
        200
    );
    assert_eq!(
        http_get_localhost(addr, "/fdsnws/station/1/query?level=response&format=text").0,
        400
    );
    assert_eq!(
        http_get_localhost(
            addr,
            "/fdsnws/station/1/query?sta=PRIV&includerestricted=false"
        )
        .0,
        204
    );

    let (code, body) = http_get_localhost(
        addr,
        "/fdsnws/station/1/query?net=IU&sta=ANMO&level=response&includerestricted=true",
    );
    assert_eq!(code, 200);
    assert!(body.contains("<Response>"));
    assert!(body.contains("sourceID"));
    assert!(body.contains("restrictedStatus"));
    assert!(body.contains("<Frequency>0.02</Frequency>"));
}

#[test]
fn t4_05_end_to_end_crust_fdsnws_crustcompd_lifecycle_and_readonly_check() {
    let seed = require_seedcrust_or_skip!();
    let before = capture_git_snapshot(&seed.repo_dir);
    let scratch = tempfile::Builder::new()
        .prefix("cc-sc-")
        .tempdir_in("/tmp")
        .expect("scratch");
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
        .expect("check");
    assert!(
        check.status.success(),
        "seedcrust check failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&check.stdout),
        String::from_utf8_lossy(&check.stderr)
    );
    drop(scratch);

    let (tmp, root) = short_temp_root();
    let _guard = SupervisorGuard::new(&root);
    assert!(run_cli(Some(&root), &["init"]).status.success());
    let crust_root = CrustRoot::from_path(&root).expect("crust root");
    fs::write(crust_root.inventory_dir().join("stxml.xml"), fix_stxml_01()).expect("write");
    assert!(
        run_cli(Some(&root), &["inventory", "sync", "--with-responses"])
            .status
            .success()
    );
    import_quakeml_fixture(&seed, &root, fix_quakeml_01(), "fix_quakeml_01.xml");
    setup_crust_fdsnws(tmp.path(), &root, &seed, None);
    assert!(run_cli(Some(&root), &["start"]).status.success());

    let status = wait_plugins_healthy(&root, &["crust-fdsnws"], Duration::from_secs(15));
    assert_eq!(status["daemon_running"], true);

    let addr = parse_bound_http_addr(
        &crust_root.var_log_dir().join("crust-fdsnws.log"),
        &root,
        Duration::from_secs(10),
    );
    let (wadl_code, wadl_body) = http_get_localhost(addr, "/fdsnws/station/1/application.wadl");
    assert_eq!(wadl_code, 200);
    assert!(wadl_body.contains("application"));

    let (ver_code, ver_body) = http_get_localhost(addr, "/fdsnws/station/1/version");
    assert_eq!(ver_code, 200);
    assert!(!ver_body.trim().is_empty());

    assert_eq!(
        http_get_localhost(
            addr,
            "/fdsnws/station/1/query?net=IU&sta=ANMO&level=response&format=xml"
        )
        .0,
        200
    );
    assert_eq!(
        http_get_localhost(addr, "/fdsnws/event/1/query?eventid=ev-pref").0,
        200
    );

    assert!(run_cli(Some(&root), &["reload", "--json"]).status.success());
    assert!(
        run_cli(Some(&root), &["logs", "crust-fdsnws"])
            .status
            .success()
    );
    assert!(run_cli(Some(&root), &["stop"]).status.success());
    assert_git_unmodified(&seed.repo_dir, &before);
}

#[test]
fn t4_06_full_operator_workflow_init_mcp_sync_binding_event_store_fdsnws_reload() {
    let seed = require_seedcrust_or_skip!();
    let before = capture_git_snapshot(&seed.repo_dir);
    let (tmp, root) = short_temp_root();
    let _guard = SupervisorGuard::new(&root);
    assert!(run_cli(Some(&root), &["init"]).status.success());
    let crust_root = CrustRoot::from_path(&root).expect("crust root");

    let mut mcp = Command::new(crustcomp_bin())
        .args(["--root", root.to_str().expect("utf8"), "mcp"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("spawn mcp");
    {
        let stdin = mcp.stdin.as_mut().expect("stdin");
        let reqs = concat!(
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2024-11-05","capabilities":{},"clientInfo":{"name":"t","version":"1"}}}"#,
            "\n",
            r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"get_plugin_contract","arguments":{"format":"json"}}}"#,
            "\n"
        );
        stdin.write_all(reqs.as_bytes()).expect("write mcp reqs");
    }
    let mcp_out = mcp.wait_with_output().expect("mcp wait");
    assert!(mcp_out.status.success());
    assert!(String::from_utf8_lossy(&mcp_out.stdout).contains("event-store"));

    fs::create_dir_all(crust_root.profiles_dir()).expect("mkdir profiles");
    fs::create_dir_all(crust_root.stations_dir()).expect("mkdir stations");
    fs::write(
        crust_root.profile_path("regional"),
        "tags = [\"regional\"]\n",
    )
    .expect("profile");
    fs::write(
        crust_root.station_binding_path(&StationId::parse("IU.ANMO").expect("station id")),
        "profiles = [\"regional\"]\n",
    )
    .expect("station binding");
    fs::write(
        crust_root.inventory_dir().join("01_stxml.xml"),
        fix_stxml_01(),
    )
    .expect("stxml");
    import_quakeml_fixture(&seed, &root, fix_quakeml_01(), "fix_quakeml_01.xml");
    assert!(
        run_cli(Some(&root), &["inventory", "sync", "--with-responses"])
            .status
            .success()
    );

    setup_mock_event_store(tmp.path(), &root);
    setup_crust_fdsnws(tmp.path(), &root, &seed, None);
    assert!(run_cli(Some(&root), &["start"]).status.success());
    wait_plugins_healthy(
        &root,
        &["mock-event-store", "crust-fdsnws"],
        Duration::from_secs(15),
    );

    assert!(
        run_cli(
            Some(&root),
            &["plugin", "set-scope", "mock-event-store", "tag:regional"],
        )
        .status
        .success()
    );
    let vis = run_cli(
        Some(&root),
        &["plugin", "visible-stations", "mock-event-store"],
    );
    assert!(vis.status.success());
    let vis_txt = String::from_utf8_lossy(&vis.stdout);
    assert!(vis_txt.contains("IU.ANMO"));
    assert!(!vis_txt.contains("GE.APE"));

    assert!(
        run_cli(
            Some(&root),
            &["plugin", "set-scope", "crust-fdsnws", "net:IU"]
        )
        .status
        .success()
    );

    let cola_xml = fix_stxml_01().replacen("code=\"ANMO\"", "code=\"COLA\"", 1);
    fs::write(crust_root.inventory_dir().join("02_cola.xml"), cola_xml).expect("write cola");
    assert!(
        run_cli(Some(&root), &["inventory", "sync", "--with-responses"])
            .status
            .success()
    );
    assert!(run_cli(Some(&root), &["reload", "--json"]).status.success());

    let addr = parse_bound_http_addr(
        &crust_root.var_log_dir().join("crust-fdsnws.log"),
        &root,
        Duration::from_secs(10),
    );
    let deadline = Instant::now() + Duration::from_secs(15);
    let mut found_cola = false;
    while Instant::now() < deadline {
        let (code, body) = http_get_localhost(
            addr,
            "/fdsnws/station/1/query?net=IU&sta=COLA&level=station",
        );
        if code == 200 && body.contains("code=\"COLA\"") {
            found_cola = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    assert!(
        found_cola,
        "crust-fdsnws did not serve dynamically added IU.COLA within 15s"
    );

    let providers = discover_event_store_providers(&crust_root).expect("discover");
    let mut ev = fix_event_01().into_iter().next().expect("ev");
    ev.public_id = "ev-t4-06-live".to_string();
    assert_eq!(
        send_event_request_uds(
            &providers[0].socket_path,
            "crust-fdsnws",
            &EventStoreRequest::UpsertEvents { events: vec![ev] },
        )
        .expect("upsert"),
        EventStoreResponse::Upserted { count: 1 }
    );
    match send_event_request_uds(
        &providers[0].socket_path,
        "crust-fdsnws",
        &EventStoreRequest::Query(EventQuery {
            event_ids: vec!["ev-t4-06-live".to_string()],
            ..Default::default()
        }),
    )
    .expect("query")
    {
        EventStoreResponse::Events { events, .. } => {
            assert_eq!(events.len(), 1);
            assert_eq!(events[0].public_id, "ev-t4-06-live");
        }
        other => panic!("{other:?}"),
    }

    assert_git_unmodified(&seed.repo_dir, &before);
}
