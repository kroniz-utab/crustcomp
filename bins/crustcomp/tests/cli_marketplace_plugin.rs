use std::collections::BTreeMap;
use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;

use crustcomp_sdk::marketplace::{
    CatalogPluginEntry, MarketplaceCatalog, MarketplaceMeta, PluginArchiveInput, PluginManifest,
    build_plugin_archive_bytes, sha256_hex, sign_ed25519_hex,
};
use tempfile::TempDir;

fn crustcomp_bin() -> &'static str {
    env!("CARGO_BIN_EXE_crustcomp")
}

fn run_cli(root: &Path, args: &[&str]) -> std::process::Output {
    Command::new(crustcomp_bin())
        .arg("--root")
        .arg(root)
        .args(args)
        .output()
        .expect("execute crustcomp CLI")
}

fn init_root(root: &Path) {
    let out = run_cli(root, &["init"]);
    assert!(
        out.status.success(),
        "crustcomp init failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    // The official catalog is on the network; see cli_official_catalog.rs.
    let out = run_cli(root, &["marketplace", "remove", "official"]);
    assert!(out.status.success(), "remove official");
}

struct BuiltArchive {
    filename: String,
    bytes: Vec<u8>,
    sha256: String,
    signature_hex: String,
}

fn build_signed_plugin_archive(
    manifest: &PluginManifest,
    defaults_toml: Option<&str>,
    binary_payload: &[u8],
    secret_key: &[u8; 32],
) -> (String, BuiltArchive) {
    let bytes = build_plugin_archive_bytes(&PluginArchiveInput {
        manifest,
        defaults_toml,
        binary_bytes: binary_payload,
    })
    .expect("build .tar.zst archive");
    let sha256 = sha256_hex(&bytes);
    let (pub_hex, sig_hex) = sign_ed25519_hex(secret_key, &bytes);
    let filename = format!("{}-{}.tar.zst", manifest.name, manifest.version);
    (
        pub_hex,
        BuiltArchive {
            filename,
            bytes,
            sha256,
            signature_hex: sig_hex,
        },
    )
}

fn default_manifest(name: &str, version: &str) -> PluginManifest {
    PluginManifest {
        name: name.to_string(),
        version: version.to_string(),
        description: Some(format!("{name} plugin")),
        entrypoint: name.to_string(),
        crustcomp_api: "^0.1.0".to_string(),
        ipc_proto: "1.0".to_string(),
        os: "linux".to_string(),
        arch: "x86_64".to_string(),
        dependencies: Vec::new(),
        provides: vec![format!("{name}.v1")],
        consumes: Vec::new(),
    }
}

fn write_catalog_to_dir(dir: &Path, catalog: &MarketplaceCatalog) {
    fs::create_dir_all(dir).expect("create marketplace dir");
    let toml_str = catalog
        .to_toml_string()
        .expect("serialize marketplace.toml");
    fs::write(dir.join("marketplace.toml"), toml_str).expect("write marketplace.toml");
}

struct LoopbackHttpServer {
    addr: String,
    stop: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

impl LoopbackHttpServer {
    fn start(routes: BTreeMap<String, Vec<u8>>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback TcpListener");
        listener
            .set_nonblocking(true)
            .expect("set nonblocking listener");
        let addr = listener.local_addr().expect("local_addr").to_string();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_flag = Arc::clone(&stop);

        let handle = thread::spawn(move || {
            while !stop_flag.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let _ = stream.set_nonblocking(false);
                        let mut buf = [0_u8; 4096];
                        let n = stream.read(&mut buf).unwrap_or(0);
                        let req = String::from_utf8_lossy(&buf[..n]);
                        let path = req
                            .lines()
                            .next()
                            .and_then(|line| line.split_whitespace().nth(1))
                            .unwrap_or("/");

                        if let Some(body) = routes.get(path) {
                            let header = format!(
                                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                                body.len()
                            );
                            let _ = stream.write_all(header.as_bytes());
                            let _ = stream.write_all(body);
                        } else {
                            let body = b"not found";
                            let header = format!(
                                "HTTP/1.1 404 Not Found\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                                body.len()
                            );
                            let _ = stream.write_all(header.as_bytes());
                            let _ = stream.write_all(body);
                        }
                        let _ = stream.flush();
                    }
                    Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(std::time::Duration::from_millis(10));
                    }
                    Err(_) => break,
                }
            }
        });

        Self {
            addr,
            stop,
            handle: Some(handle),
        }
    }

    fn base_url(&self) -> String {
        format!("http://{}", self.addr)
    }
}

impl Drop for LoopbackHttpServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

#[test]
fn marketplace_add_list_update_remove_and_plugin_search_local_directory() {
    let temp = TempDir::new().expect("tempdir");
    let root = temp.path().join("root");
    let mkt_dir = temp.path().join("official-marketplace");
    init_root(&root);

    let secret_key = [7_u8; 32];
    let seed_manifest = default_manifest("seedcrust", "0.1.0");
    let (pub_hex, seed_arc) = build_signed_plugin_archive(
        &seed_manifest,
        Some("port = 18000\n"),
        b"#!/bin/sh\necho seedcrust-0.1.0\n",
        &secret_key,
    );

    let mut arc_manifest = default_manifest("crustarc", "0.1.0");
    arc_manifest.dependencies = vec!["seedcrust".to_string()];
    let (_, arc_arc) = build_signed_plugin_archive(
        &arc_manifest,
        Some("archive_dir = \"/var/sds\"\n"),
        b"#!/bin/sh\necho crustarc-0.1.0\n",
        &secret_key,
    );

    fs::create_dir_all(mkt_dir.join("archives")).expect("create archives dir");
    fs::write(
        mkt_dir.join("archives").join(&seed_arc.filename),
        &seed_arc.bytes,
    )
    .expect("write seedcrust archive");
    fs::write(
        mkt_dir.join("archives").join(&arc_arc.filename),
        &arc_arc.bytes,
    )
    .expect("write crustarc archive");

    let mut bundles = BTreeMap::new();
    bundles.insert(
        "acquisition".to_string(),
        vec!["crustarc".to_string(), "seedcrust".to_string()],
    );

    let mut catalog = MarketplaceCatalog {
        marketplace: MarketplaceMeta {
            name: "official".to_string(),
            description: Some("Official CrustComP plugins".to_string()),
            public_key: Some(pub_hex.clone()),
        },
        plugins: vec![
            CatalogPluginEntry::from_manifest(
                &seed_manifest,
                format!("archives/{}", seed_arc.filename),
                seed_arc.sha256.clone(),
                Some(seed_arc.signature_hex.clone()),
            ),
            CatalogPluginEntry::from_manifest(
                &arc_manifest,
                format!("archives/{}", arc_arc.filename),
                arc_arc.sha256.clone(),
                Some(arc_arc.signature_hex.clone()),
            ),
        ],
        bundles,
    };
    write_catalog_to_dir(&mkt_dir, &catalog);

    let add_out = run_cli(
        &root,
        &[
            "marketplace",
            "add",
            "official",
            mkt_dir.to_str().expect("utf8 path"),
        ],
    );
    assert!(
        add_out.status.success(),
        "marketplace add failed: {}",
        String::from_utf8_lossy(&add_out.stderr)
    );

    assert!(root.join("etc/marketplaces.toml").is_file());

    let list_out = run_cli(&root, &["marketplace", "list"]);
    assert!(list_out.status.success());
    let list_stdout = String::from_utf8_lossy(&list_out.stdout);
    assert!(list_stdout.contains("official"), "stdout: {list_stdout}");

    let search_all = run_cli(&root, &["plugin", "search"]);
    assert!(search_all.status.success());
    let search_all_stdout = String::from_utf8_lossy(&search_all.stdout);
    assert!(search_all_stdout.contains("seedcrust@official"));
    assert!(search_all_stdout.contains("crustarc@official"));

    let search_filtered = run_cli(&root, &["plugin", "search", "seed"]);
    assert!(search_filtered.status.success());
    let search_filtered_stdout = String::from_utf8_lossy(&search_filtered.stdout);
    assert!(search_filtered_stdout.contains("seedcrust@official"));
    assert!(!search_filtered_stdout.contains("crustarc@official"));

    // Add a third plugin to marketplace.toml and run marketplace update
    let watcher_manifest = default_manifest("crust-watcher", "0.1.0");
    let (_, watcher_arc) = build_signed_plugin_archive(
        &watcher_manifest,
        None,
        b"#!/bin/sh\necho watcher\n",
        &secret_key,
    );
    fs::write(
        mkt_dir.join("archives").join(&watcher_arc.filename),
        &watcher_arc.bytes,
    )
    .expect("write watcher archive");
    catalog.plugins.push(CatalogPluginEntry::from_manifest(
        &watcher_manifest,
        format!("archives/{}", watcher_arc.filename),
        watcher_arc.sha256,
        Some(watcher_arc.signature_hex),
    ));
    write_catalog_to_dir(&mkt_dir, &catalog);

    let update_out = run_cli(&root, &["marketplace", "update", "official"]);
    assert!(
        update_out.status.success(),
        "marketplace update failed: {}",
        String::from_utf8_lossy(&update_out.stderr)
    );

    let search_watcher = run_cli(&root, &["plugin", "search", "watcher"]);
    assert!(search_watcher.status.success());
    assert!(String::from_utf8_lossy(&search_watcher.stdout).contains("crust-watcher@official"));

    let remove_out = run_cli(&root, &["marketplace", "remove", "official"]);
    assert!(remove_out.status.success());

    let list_after = run_cli(&root, &["marketplace", "list"]);
    assert!(list_after.status.success());
    assert!(!String::from_utf8_lossy(&list_after.stdout).contains("official"));
}

#[test]
fn compat_gate_rejects_incompatible_manifests_and_tampered_archives_unless_forced() {
    let temp = TempDir::new().expect("tempdir");
    let root = temp.path().join("root");
    let mkt_dir = temp.path().join("gate-mkt");
    init_root(&root);

    let secret_key = [11_u8; 32];
    fs::create_dir_all(mkt_dir.join("archives")).expect("archives dir");

    let mut bad_api = default_manifest("bad-api", "0.1.0");
    bad_api.crustcomp_api = "^0.2.0".to_string();

    let mut bad_ipc = default_manifest("bad-ipc", "0.1.0");
    bad_ipc.ipc_proto = "2.0".to_string();

    let mut bad_os = default_manifest("bad-os", "0.1.0");
    bad_os.os = "macos".to_string();

    let mut bad_arch = default_manifest("bad-arch", "0.1.0");
    bad_arch.arch = "aarch64".to_string();

    let mut missing_dep = default_manifest("needs-dep", "0.1.0");
    missing_dep.dependencies = vec!["nonexistent-core".to_string()];

    let bad_hash_manifest = default_manifest("bad-hash", "0.1.0");
    let bad_sig_manifest = default_manifest("bad-sig", "0.1.0");

    let mut pub_hex = String::new();
    let mut entries = Vec::new();

    for m in [&bad_api, &bad_ipc, &bad_os, &bad_arch, &missing_dep] {
        let (pk, arc) = build_signed_plugin_archive(m, None, b"#!/bin/sh\necho ok\n", &secret_key);
        pub_hex = pk;
        fs::write(mkt_dir.join("archives").join(&arc.filename), &arc.bytes).expect("write arc");
        entries.push(CatalogPluginEntry::from_manifest(
            m,
            format!("archives/{}", arc.filename),
            arc.sha256,
            Some(arc.signature_hex),
        ));
    }

    // Tampered sha256 entry
    let (_, bad_hash_arc) = build_signed_plugin_archive(
        &bad_hash_manifest,
        None,
        b"#!/bin/sh\necho badhash\n",
        &secret_key,
    );
    fs::write(
        mkt_dir.join("archives").join(&bad_hash_arc.filename),
        &bad_hash_arc.bytes,
    )
    .expect("write bad hash arc");
    entries.push(CatalogPluginEntry::from_manifest(
        &bad_hash_manifest,
        format!("archives/{}", bad_hash_arc.filename),
        "0".repeat(64),
        Some(bad_hash_arc.signature_hex),
    ));

    // Tampered Ed25519 signature entry
    let (_, bad_sig_arc) = build_signed_plugin_archive(
        &bad_sig_manifest,
        None,
        b"#!/bin/sh\necho badsig\n",
        &secret_key,
    );
    fs::write(
        mkt_dir.join("archives").join(&bad_sig_arc.filename),
        &bad_sig_arc.bytes,
    )
    .expect("write bad sig arc");
    entries.push(CatalogPluginEntry::from_manifest(
        &bad_sig_manifest,
        format!("archives/{}", bad_sig_arc.filename),
        bad_sig_arc.sha256,
        Some("f".repeat(128)),
    ));

    let catalog = MarketplaceCatalog {
        marketplace: MarketplaceMeta {
            name: "gate".to_string(),
            description: None,
            public_key: Some(pub_hex),
        },
        plugins: entries,
        bundles: BTreeMap::new(),
    };
    write_catalog_to_dir(&mkt_dir, &catalog);

    let add = run_cli(
        &root,
        &[
            "marketplace",
            "add",
            "gate",
            mkt_dir.to_str().expect("utf8 path"),
        ],
    );
    assert!(add.status.success());

    for target in [
        "bad-api@gate",
        "bad-ipc@gate",
        "bad-os@gate",
        "bad-arch@gate",
        "needs-dep@gate",
        "bad-hash@gate",
        "bad-sig@gate",
    ] {
        let plugin_name = target.split('@').next().expect("name");
        let out = run_cli(&root, &["plugin", "install", target]);
        assert!(
            !out.status.success(),
            "expected {target} to be rejected by compat/integrity gate"
        );
        assert!(
            !root.join("plugins").join(plugin_name).exists(),
            "rejected plugin {plugin_name} must not be activated"
        );
    }

    // --force never skips the integrity checks
    for (target, reason) in [
        ("bad-hash@gate", "SHA-256 mismatch"),
        ("bad-sig@gate", "invalid Ed25519 signature"),
    ] {
        let out = run_cli(&root, &["plugin", "install", target, "--force"]);
        assert!(!out.status.success(), "{target} installed with --force");
        assert!(stderr(&out).contains(reason), "{}", stderr(&out));
    }

    // Explicit --force overrides the gate for dev testing
    let forced = run_cli(&root, &["plugin", "install", "bad-api@gate", "--force"]);
    assert!(
        forced.status.success(),
        "forced install failed: {}",
        String::from_utf8_lossy(&forced.stderr)
    );
    assert!(root.join("plugins/bad-api/plugin.toml").is_file());
}

#[test]
fn http_marketplace_bundle_install_and_selective_plugin_installation() {
    let temp = TempDir::new().expect("tempdir");
    let root = temp.path().join("root");
    init_root(&root);

    let secret_key = [23_u8; 32];
    let seed_manifest = default_manifest("seedcrust", "0.1.0");
    let (pub_hex, seed_arc) = build_signed_plugin_archive(
        &seed_manifest,
        Some("port = 18000\n"),
        b"#!/bin/sh\necho seedcrust\n",
        &secret_key,
    );

    let mut arc_manifest = default_manifest("crustarc", "0.1.0");
    arc_manifest.dependencies = vec!["seedcrust".to_string()];
    let (_, arc_arc) = build_signed_plugin_archive(
        &arc_manifest,
        Some("retention_days = 30\n"),
        b"#!/bin/sh\necho crustarc\n",
        &secret_key,
    );

    let unused_manifest = default_manifest("crust-watcher", "0.1.0");
    let (_, unused_arc) = build_signed_plugin_archive(
        &unused_manifest,
        None,
        b"#!/bin/sh\necho unused\n",
        &secret_key,
    );

    let mut bundles = BTreeMap::new();
    // Reverse dependency order on purpose to verify topological bundle planning
    bundles.insert(
        "acquisition".to_string(),
        vec!["crustarc".to_string(), "seedcrust".to_string()],
    );

    let catalog = MarketplaceCatalog {
        marketplace: MarketplaceMeta {
            name: "remote".to_string(),
            description: Some("HTTP test marketplace".to_string()),
            public_key: Some(pub_hex),
        },
        plugins: vec![
            CatalogPluginEntry::from_manifest(
                &seed_manifest,
                format!("archives/{}", seed_arc.filename),
                seed_arc.sha256,
                Some(seed_arc.signature_hex),
            ),
            CatalogPluginEntry::from_manifest(
                &arc_manifest,
                format!("archives/{}", arc_arc.filename),
                arc_arc.sha256,
                Some(arc_arc.signature_hex),
            ),
            CatalogPluginEntry::from_manifest(
                &unused_manifest,
                format!("archives/{}", unused_arc.filename),
                unused_arc.sha256,
                Some(unused_arc.signature_hex),
            ),
        ],
        bundles,
    };

    let mut routes = BTreeMap::new();
    routes.insert(
        "/marketplace.toml".to_string(),
        catalog
            .to_toml_string()
            .expect("serialize catalog")
            .into_bytes(),
    );
    routes.insert(format!("/archives/{}", seed_arc.filename), seed_arc.bytes);
    routes.insert(format!("/archives/{}", arc_arc.filename), arc_arc.bytes);
    routes.insert(
        format!("/archives/{}", unused_arc.filename),
        unused_arc.bytes,
    );

    let server = LoopbackHttpServer::start(routes);

    let add_out = run_cli(&root, &["marketplace", "add", "remote", &server.base_url()]);
    assert!(
        add_out.status.success(),
        "http marketplace add failed: {}",
        String::from_utf8_lossy(&add_out.stderr)
    );

    let install_bundle = run_cli(
        &root,
        &["plugin", "install", "--bundle", "acquisition@remote"],
    );
    assert!(
        install_bundle.status.success(),
        "bundle install failed: {}",
        String::from_utf8_lossy(&install_bundle.stderr)
    );

    // Only bundle members installed; crust-watcher was not pulled
    assert!(root.join("plugins/seedcrust/plugin.toml").is_file());
    assert!(root.join("plugins/seedcrust/defaults.toml").is_file());
    assert!(root.join("plugins/seedcrust/seedcrust").is_file());
    assert!(root.join("plugins/crustarc/plugin.toml").is_file());
    assert!(root.join("plugins/crustarc/crustarc").is_file());
    assert!(!root.join("plugins/crust-watcher").exists());

    let installed_toml =
        fs::read_to_string(root.join("plugins/installed.toml")).expect("read installed.toml");
    assert!(installed_toml.contains("seedcrust"));
    assert!(installed_toml.contains("crustarc"));
    assert!(!installed_toml.contains("crust-watcher"));

    let list_out = run_cli(&root, &["plugin", "list"]);
    assert!(list_out.status.success());
    let list_stdout = String::from_utf8_lossy(&list_out.stdout);
    assert!(list_stdout.contains("seedcrust"));
    assert!(list_stdout.contains("crustarc"));
    assert!(!list_stdout.contains("crust-watcher"));
}

#[test]
fn offline_tarball_install_upgrade_preserves_overrides_with_rollback_and_remove() {
    let temp = TempDir::new().expect("tempdir");
    let root = temp.path().join("root");
    let mkt_dir = temp.path().join("upgrade-mkt");
    init_root(&root);

    let secret_key = [31_u8; 32];

    // 1. Install v0.1.0 from local offline .tar.zst tarball
    let v1_manifest = default_manifest("seedcrust", "0.1.0");
    let (pub_hex, v1_arc) = build_signed_plugin_archive(
        &v1_manifest,
        Some("port = 18000\n"),
        b"#!/bin/sh\necho v0.1.0\n",
        &secret_key,
    );
    let offline_tarball: PathBuf = temp.path().join("seedcrust-0.1.0.tar.zst");
    fs::write(&offline_tarball, &v1_arc.bytes).expect("write offline tarball");

    let install_v1 = run_cli(
        &root,
        &[
            "plugin",
            "install",
            offline_tarball.to_str().expect("utf8 tarball"),
        ],
    );
    assert!(
        install_v1.status.success(),
        "offline tarball install failed: {}",
        String::from_utf8_lossy(&install_v1.stderr)
    );
    assert_eq!(
        fs::read(root.join("plugins/seedcrust/seedcrust")).expect("read v1 bin"),
        b"#!/bin/sh\necho v0.1.0\n"
    );

    // User creates custom plugin override in etc/plugins/seedcrust.toml
    let user_override = "port = 19123\n";
    fs::write(root.join("etc/plugins/seedcrust.toml"), user_override).expect("write user override");

    // 2. Publish v0.2.0 in Marketplace and upgrade
    let v2_manifest = default_manifest("seedcrust", "0.2.0");
    let (_, v2_arc) = build_signed_plugin_archive(
        &v2_manifest,
        Some("port = 18000\n"),
        b"#!/bin/sh\necho v0.2.0\n",
        &secret_key,
    );
    fs::create_dir_all(mkt_dir.join("archives")).expect("archives dir");
    fs::write(
        mkt_dir.join("archives").join(&v2_arc.filename),
        &v2_arc.bytes,
    )
    .expect("write v2 archive");

    let mut catalog = MarketplaceCatalog {
        marketplace: MarketplaceMeta {
            name: "official".to_string(),
            description: None,
            public_key: Some(pub_hex.clone()),
        },
        plugins: vec![CatalogPluginEntry::from_manifest(
            &v2_manifest,
            format!("archives/{}", v2_arc.filename),
            v2_arc.sha256.clone(),
            Some(v2_arc.signature_hex.clone()),
        )],
        bundles: BTreeMap::new(),
    };
    write_catalog_to_dir(&mkt_dir, &catalog);

    let add_mkt = run_cli(
        &root,
        &[
            "marketplace",
            "add",
            "official",
            mkt_dir.to_str().expect("utf8 mkt"),
        ],
    );
    assert!(add_mkt.status.success());

    let upgrade_v2 = run_cli(&root, &["plugin", "upgrade", "seedcrust@official"]);
    assert!(
        upgrade_v2.status.success(),
        "upgrade v0.2.0 failed: {}",
        String::from_utf8_lossy(&upgrade_v2.stderr)
    );

    assert_eq!(
        fs::read(root.join("plugins/seedcrust/seedcrust")).expect("read v2 bin"),
        b"#!/bin/sh\necho v0.2.0\n"
    );
    assert_eq!(
        fs::read_to_string(root.join("etc/plugins/seedcrust.toml")).expect("read user override"),
        user_override
    );
    let installed_v2 =
        fs::read_to_string(root.join("plugins/installed.toml")).expect("read installed.toml");
    assert!(installed_v2.contains("0.2.0"));

    // 3. Publish a broken v0.3.0 (bad API) and verify failed upgrade leaves v0.2.0 intact
    let mut v3_manifest = default_manifest("seedcrust", "0.3.0");
    v3_manifest.crustcomp_api = "^0.9.0".to_string();
    let (_, v3_arc) = build_signed_plugin_archive(
        &v3_manifest,
        Some("port = 18000\n"),
        b"#!/bin/sh\necho v0.3.0\n",
        &secret_key,
    );
    fs::write(
        mkt_dir.join("archives").join(&v3_arc.filename),
        &v3_arc.bytes,
    )
    .expect("write v3 archive");
    catalog.plugins = vec![CatalogPluginEntry::from_manifest(
        &v3_manifest,
        format!("archives/{}", v3_arc.filename),
        v3_arc.sha256,
        Some(v3_arc.signature_hex),
    )];
    write_catalog_to_dir(&mkt_dir, &catalog);
    assert!(
        run_cli(&root, &["marketplace", "update", "official"])
            .status
            .success()
    );

    let upgrade_v3 = run_cli(&root, &["plugin", "upgrade", "seedcrust@official"]);
    assert!(!upgrade_v3.status.success());
    assert_eq!(
        fs::read(root.join("plugins/seedcrust/seedcrust")).expect("v2 bin preserved"),
        b"#!/bin/sh\necho v0.2.0\n"
    );
    assert_eq!(
        fs::read_to_string(root.join("etc/plugins/seedcrust.toml")).expect("override preserved"),
        user_override
    );

    // 4. Remove plugin and verify etc/plugins/seedcrust.toml stays preserved
    let remove_out = run_cli(&root, &["plugin", "remove", "seedcrust"]);
    assert!(
        remove_out.status.success(),
        "plugin remove failed: {}",
        String::from_utf8_lossy(&remove_out.stderr)
    );
    assert!(!root.join("plugins/seedcrust").exists());
    assert_eq!(
        fs::read_to_string(root.join("etc/plugins/seedcrust.toml")).expect("override preserved"),
        user_override
    );
    let installed_after =
        fs::read_to_string(root.join("plugins/installed.toml")).expect("read installed.toml");
    assert!(!installed_after.contains("seedcrust"));
}

#[test]
fn git_marketplace_add_update_and_selective_install() {
    let temp = TempDir::new().expect("tempdir");
    let root = temp.path().join("root");
    let git_repo = temp.path().join("git-marketplace");
    init_root(&root);

    let secret_key = [42_u8; 32];
    let seed_manifest = default_manifest("seedcrust", "0.1.0");
    let (pub_hex, seed_arc) = build_signed_plugin_archive(
        &seed_manifest,
        Some("port = 18000\n"),
        b"#!/bin/sh\necho seed-git\n",
        &secret_key,
    );

    fs::create_dir_all(git_repo.join("archives")).expect("archives dir");
    fs::write(
        git_repo.join("archives").join(&seed_arc.filename),
        &seed_arc.bytes,
    )
    .expect("write seed archive");

    let mut catalog = MarketplaceCatalog {
        marketplace: MarketplaceMeta {
            name: "gitmkt".to_string(),
            description: Some("Git test marketplace".to_string()),
            public_key: Some(pub_hex),
        },
        plugins: vec![CatalogPluginEntry::from_manifest(
            &seed_manifest,
            format!("archives/{}", seed_arc.filename),
            seed_arc.sha256,
            Some(seed_arc.signature_hex),
        )],
        bundles: BTreeMap::new(),
    };
    write_catalog_to_dir(&git_repo, &catalog);

    let git_init = Command::new("git")
        .args(["init", "-q"])
        .current_dir(&git_repo)
        .status()
        .expect("git init");
    assert!(git_init.success());
    for args in [
        &["config", "user.email", "test@crustcomp.local"][..],
        &["config", "user.name", "CrustComP Test"][..],
        &["add", "."][..],
        &["commit", "-q", "-m", "init marketplace"][..],
    ] {
        let st = Command::new("git")
            .args(args)
            .current_dir(&git_repo)
            .status()
            .expect("git setup");
        assert!(st.success(), "git {:?} failed", args);
    }

    let git_url = format!("git+file://{}", git_repo.display());
    let add_out = run_cli(&root, &["marketplace", "add", "gitmkt", &git_url]);
    assert!(
        add_out.status.success(),
        "git marketplace add failed: {}",
        String::from_utf8_lossy(&add_out.stderr)
    );

    // Add another commit and verify `marketplace update` pulls it
    let arc_manifest = default_manifest("crustarc", "0.1.0");
    let (_, arc_arc) = build_signed_plugin_archive(
        &arc_manifest,
        None,
        b"#!/bin/sh\necho arc-git\n",
        &secret_key,
    );
    fs::write(
        git_repo.join("archives").join(&arc_arc.filename),
        &arc_arc.bytes,
    )
    .expect("write arc archive");
    catalog.plugins.push(CatalogPluginEntry::from_manifest(
        &arc_manifest,
        format!("archives/{}", arc_arc.filename),
        arc_arc.sha256,
        Some(arc_arc.signature_hex),
    ));
    write_catalog_to_dir(&git_repo, &catalog);
    for args in [
        &["add", "."][..],
        &["commit", "-q", "-m", "add crustarc"][..],
    ] {
        let st = Command::new("git")
            .args(args)
            .current_dir(&git_repo)
            .status()
            .expect("git commit 2");
        assert!(st.success());
    }

    let update_out = run_cli(&root, &["marketplace", "update"]);
    assert!(
        update_out.status.success(),
        "git marketplace update failed: {}",
        String::from_utf8_lossy(&update_out.stderr)
    );

    let install_out = run_cli(&root, &["plugin", "install", "crustarc@gitmkt"]);
    assert!(
        install_out.status.success(),
        "install from git marketplace failed: {}",
        String::from_utf8_lossy(&install_out.stderr)
    );
    assert!(root.join("plugins/crustarc/plugin.toml").is_file());
    assert!(!root.join("plugins/seedcrust").exists());
}

#[test]
fn local_tarball_paths_with_at_sign_install_and_upgrade() {
    let temp = TempDir::new().expect("tempdir");
    let root = temp.path().join("root");
    init_root(&root);

    let secret_key = [55_u8; 32];
    let at_dir = temp.path().join("builds@host");
    fs::create_dir_all(&at_dir).expect("create dir with @");

    let v1_manifest = default_manifest("seedcrust", "0.1.0");
    let (_, v1_arc) =
        build_signed_plugin_archive(&v1_manifest, None, b"#!/bin/sh\necho v1-at\n", &secret_key);
    let v1_path = at_dir.join("seedcrust@0.1.0.tar.zst");
    fs::write(&v1_path, &v1_arc.bytes).expect("write v1");

    let install_out = run_cli(
        &root,
        &["plugin", "install", v1_path.to_str().expect("utf8 path")],
    );
    assert!(
        install_out.status.success(),
        "install tarball with @ failed: {}",
        String::from_utf8_lossy(&install_out.stderr)
    );
    assert_eq!(
        fs::read(root.join("plugins/seedcrust/seedcrust")).expect("read v1"),
        b"#!/bin/sh\necho v1-at\n"
    );

    let v2_manifest = default_manifest("seedcrust", "0.2.0");
    let (_, v2_arc) =
        build_signed_plugin_archive(&v2_manifest, None, b"#!/bin/sh\necho v2-at\n", &secret_key);
    let v2_path = at_dir.join("seedcrust@0.2.0.tar.zst");
    fs::write(&v2_path, &v2_arc.bytes).expect("write v2");

    let upgrade_out = run_cli(
        &root,
        &["plugin", "upgrade", v2_path.to_str().expect("utf8 path")],
    );
    assert!(
        upgrade_out.status.success(),
        "upgrade tarball with @ failed: {}",
        String::from_utf8_lossy(&upgrade_out.stderr)
    );
    assert_eq!(
        fs::read(root.join("plugins/seedcrust/seedcrust")).expect("read v2"),
        b"#!/bin/sh\necho v2-at\n"
    );
}

#[test]
fn cli_rejects_git_flag_injection_and_remote_file_archive_urls() {
    let temp = TempDir::new().expect("tempdir");
    let root = temp.path().join("root");
    init_root(&root);

    let pwn_marker = temp.path().join("pwned");
    let evil_git = format!("git+--upload-pack=touch {}", pwn_marker.display());
    let add_evil = run_cli(&root, &["marketplace", "add", "evil", &evil_git]);
    assert!(
        !add_evil.status.success(),
        "expected git flag injection URL to be rejected"
    );
    assert!(
        !pwn_marker.exists(),
        "flag-injected git command must never execute"
    );

    // HTTP marketplace attempting to read a local file:// archive URL
    let secret_file = temp.path().join("secret.tar.zst");
    let secret_key = [61_u8; 32];
    let manifest = default_manifest("seedcrust", "0.1.0");
    let (pub_hex, arc) = build_signed_plugin_archive(&manifest, None, b"secret", &secret_key);
    fs::write(&secret_file, &arc.bytes).expect("write secret file");

    let catalog = MarketplaceCatalog {
        marketplace: MarketplaceMeta {
            name: "remote".to_string(),
            description: None,
            public_key: Some(pub_hex.clone()),
        },
        plugins: vec![CatalogPluginEntry::from_manifest(
            &manifest,
            format!("file://{}", secret_file.display()),
            arc.sha256.clone(),
            Some(arc.signature_hex.clone()),
        )],
        bundles: BTreeMap::new(),
    };
    let mut routes = BTreeMap::new();
    routes.insert(
        "/marketplace.toml".to_string(),
        catalog.to_toml_string().expect("toml").into_bytes(),
    );
    let server = LoopbackHttpServer::start(routes);

    let add_http = run_cli(&root, &["marketplace", "add", "remote", &server.base_url()]);
    assert!(add_http.status.success());

    let install_file_url = run_cli(&root, &["plugin", "install", "seedcrust@remote"]);
    assert!(
        !install_file_url.status.success(),
        "expected file:// archive pointer on HTTP marketplace to be rejected"
    );
    assert!(!root.join("plugins/seedcrust").exists());

    // Directory marketplace with a symlink escaping the marketplace root
    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;

        let dir_mkt = temp.path().join("symlink-mkt");
        fs::create_dir_all(dir_mkt.join("archives")).expect("archives dir");
        symlink(&secret_file, dir_mkt.join("archives").join(&arc.filename))
            .expect("create escaping symlink");
        let dir_catalog = MarketplaceCatalog {
            marketplace: MarketplaceMeta {
                name: "symmkt".to_string(),
                description: None,
                public_key: Some(pub_hex),
            },
            plugins: vec![CatalogPluginEntry::from_manifest(
                &manifest,
                format!("archives/{}", arc.filename),
                arc.sha256,
                Some(arc.signature_hex),
            )],
            bundles: BTreeMap::new(),
        };
        write_catalog_to_dir(&dir_mkt, &dir_catalog);

        let add_sym = run_cli(
            &root,
            &[
                "marketplace",
                "add",
                "symmkt",
                dir_mkt.to_str().expect("utf8"),
            ],
        );
        assert!(add_sym.status.success());

        let install_sym = run_cli(&root, &["plugin", "install", "seedcrust@symmkt"]);
        assert!(
            !install_sym.status.success(),
            "expected symlink escape inside Directory marketplace to be rejected"
        );
        assert!(!root.join("plugins/seedcrust").exists());
    }
}

fn run_cli_in(cwd: &Path, root: &Path, args: &[&str]) -> std::process::Output {
    Command::new(crustcomp_bin())
        .current_dir(cwd)
        .arg("--root")
        .arg(root)
        .args(args)
        .output()
        .expect("execute crustcomp CLI")
}

#[test]
fn at_target_ignores_same_named_local_file_on_install_and_upgrade() {
    let temp = TempDir::new().expect("tempdir");
    let root = temp.path().join("root");
    let cwd = temp.path().join("cwd");
    fs::create_dir_all(&cwd).expect("cwd");
    init_root(&root);
    let key = [71_u8; 32];

    // A real archive named like a `<plugin>@<marketplace>` target must not be treated as a path.
    let (_, arc) = build_signed_plugin_archive(&default_manifest("x", "0.1.0"), None, b"v1", &key);
    fs::write(cwd.join("x@y"), &arc.bytes).expect("write x@y");

    let out = run_cli_in(&cwd, &root, &["plugin", "install", "x@y"]);
    assert!(!out.status.success(), "install x@y must not use local file");
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("marketplace 'y' is not registered"),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(!root.join("plugins/x").exists());

    let local = temp.path().join("x-0.1.0.tar.zst");
    fs::write(&local, &arc.bytes).expect("write local");
    let ok = run_cli(&root, &["plugin", "install", local.to_str().expect("utf8")]);
    assert!(ok.status.success());
    let (_, v2) = build_signed_plugin_archive(&default_manifest("x", "0.2.0"), None, b"v2", &key);
    fs::write(cwd.join("x@y"), &v2.bytes).expect("write v2");
    let out = run_cli_in(&cwd, &root, &["plugin", "upgrade", "x@y"]);
    assert!(!out.status.success(), "upgrade x@y must not use local file");
    assert_eq!(fs::read(root.join("plugins/x/x")).expect("read"), b"v1");
}

#[test]
fn explicit_local_archive_paths_still_install() {
    let temp = TempDir::new().expect("tempdir");
    let root = temp.path().join("root");
    let cwd = temp.path().join("cwd");
    fs::create_dir_all(&cwd).expect("cwd");
    init_root(&root);
    let key = [72_u8; 32];

    let (_, a) = build_signed_plugin_archive(&default_manifest("x", "0.1.0"), None, b"a", &key);
    let (_, b) = build_signed_plugin_archive(&default_manifest("z", "0.1.0"), None, b"b", &key);
    fs::write(cwd.join("x@y"), &a.bytes).expect("write");
    fs::write(cwd.join("foo.tar.zst"), &b.bytes).expect("write");

    for (target, plugin) in [("./x@y", "x"), ("foo.tar.zst", "z")] {
        let out = run_cli_in(&cwd, &root, &["plugin", "install", target]);
        assert!(
            out.status.success(),
            "{target}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(root.join("plugins").join(plugin).is_dir());
    }
}

#[test]
fn plugin_search_escapes_catalog_control_characters() {
    let temp = TempDir::new().expect("tempdir");
    let root = temp.path().join("root");
    let mkt_dir = temp.path().join("mkt");
    init_root(&root);

    let entry = |name: &str, version: &str, desc: &str| {
        let mut e = CatalogPluginEntry::from_manifest(
            &default_manifest("good", "1.0.0"),
            "archives/x.tar.zst".to_string(),
            "00".repeat(32),
            None,
        );
        e.name = name.to_string();
        e.version = version.to_string();
        e.description = Some(desc.to_string());
        e
    };
    let catalog = MarketplaceCatalog {
        marketplace: MarketplaceMeta {
            name: "m".to_string(),
            description: None,
            public_key: None,
        },
        plugins: vec![
            entry("good", "1.0.0\u{7}", "a\u{1b}[2Jb Gempa ü 地震"),
            entry("bad\u{1b}name", "1.0.0", "evil"),
        ],
        bundles: BTreeMap::new(),
    };
    write_catalog_to_dir(&mkt_dir, &catalog);
    let add = run_cli(
        &root,
        &["marketplace", "add", "m", mkt_dir.to_str().expect("utf8")],
    );
    assert!(
        add.status.success(),
        "{}",
        String::from_utf8_lossy(&add.stderr)
    );

    let out = run_cli(&root, &["plugin", "search"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        !out.stdout.iter().any(|b| *b == 0x1b || *b == 0x07),
        "{stdout:?}"
    );
    assert!(stdout.contains("a\\u{1b}[2Jb Gempa ü 地震"), "{stdout}");
    assert!(!stdout.contains("evil"), "{stdout}");
}

/// Install a local tarball for `name` (with `deps`) and return nothing; asserts success.
fn install_local_plugin(root: &Path, scratch: &Path, name: &str, deps: &[&str]) {
    let mut manifest = default_manifest(name, "0.1.0");
    manifest.dependencies = deps.iter().map(|d| d.to_string()).collect();
    let (_pub, arc) =
        build_signed_plugin_archive(&manifest, None, b"#!/bin/sh\nexit 0\n", &[7_u8; 32]);
    let tarball = scratch.join(&arc.filename);
    fs::write(&tarball, &arc.bytes).expect("write tarball");
    let out = run_cli(
        root,
        &["plugin", "install", tarball.to_str().expect("utf8 path")],
    );
    assert!(
        out.status.success(),
        "install {name}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn remove_drops_plugin_from_enabled_toml() {
    let temp = TempDir::new().expect("tempdir");
    let root = temp.path().join("root");
    init_root(&root);
    install_local_plugin(&root, temp.path(), "alpha", &[]);
    assert!(run_cli(&root, &["enable", "alpha"]).status.success());

    let out = run_cli(&root, &["plugin", "remove", "alpha"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );

    let enabled = fs::read_to_string(root.join("etc/enabled.toml")).expect("enabled.toml");
    assert!(!enabled.contains("alpha"), "stale entry left: {enabled}");
}

#[test]
fn remove_refuses_when_an_installed_plugin_depends_on_it() {
    let temp = TempDir::new().expect("tempdir");
    let root = temp.path().join("root");
    init_root(&root);
    install_local_plugin(&root, temp.path(), "alpha", &[]);
    install_local_plugin(&root, temp.path(), "beta", &["alpha"]);
    assert!(
        run_cli(&root, &["enable", "alpha", "beta"])
            .status
            .success()
    );
    let installed_before = fs::read(root.join("plugins/installed.toml")).expect("installed.toml");
    let enabled_before = fs::read(root.join("etc/enabled.toml")).expect("enabled.toml");

    let out = run_cli(&root, &["plugin", "remove", "alpha"]);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("beta"));
    assert!(root.join("plugins/alpha").exists());
    assert_eq!(
        installed_before,
        fs::read(root.join("plugins/installed.toml")).unwrap()
    );
    assert_eq!(
        enabled_before,
        fs::read(root.join("etc/enabled.toml")).unwrap()
    );
}

#[test]
fn remove_of_not_enabled_plugin_leaves_enabled_toml_untouched() {
    let temp = TempDir::new().expect("tempdir");
    let root = temp.path().join("root");
    init_root(&root);
    install_local_plugin(&root, temp.path(), "alpha", &[]);
    install_local_plugin(&root, temp.path(), "beta", &[]);
    assert!(run_cli(&root, &["enable", "beta"]).status.success());
    let enabled_before = fs::read(root.join("etc/enabled.toml")).expect("enabled.toml");

    let out = run_cli(&root, &["plugin", "remove", "alpha"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        enabled_before,
        fs::read(root.join("etc/enabled.toml")).unwrap()
    );
}

fn stderr(out: &std::process::Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

/// Run with `proxy` as the only route for plain HTTP, so `.invalid` hosts stay on this machine.
fn run_cli_proxied(root: &Path, proxy: &str, args: &[&str]) -> std::process::Output {
    Command::new(crustcomp_bin())
        .env("http_proxy", proxy)
        .env("no_proxy", "127.0.0.1")
        .arg("--root")
        .arg(root)
        .args(args)
        .output()
        .expect("execute crustcomp CLI")
}

/// Catalog and archive for one `seedcrust` release. `archive_base` prefixes the archive field.
fn release(version: &str, signed: bool, archive_base: &str) -> (MarketplaceCatalog, BuiltArchive) {
    let manifest = default_manifest("seedcrust", version);
    let (pub_hex, arc) = build_signed_plugin_archive(&manifest, None, b"bin", &[81_u8; 32]);
    let catalog = MarketplaceCatalog {
        marketplace: MarketplaceMeta {
            name: "m".to_string(),
            description: None,
            public_key: signed.then_some(pub_hex),
        },
        plugins: vec![CatalogPluginEntry::from_manifest(
            &manifest,
            format!("{archive_base}{}", arc.filename),
            arc.sha256.clone(),
            signed.then(|| arc.signature_hex.clone()),
        )],
        bundles: BTreeMap::from([("all".to_string(), vec!["seedcrust".to_string()])]),
    };
    (catalog, arc)
}

fn publish(dir: &Path, version: &str, signed: bool) {
    let (catalog, arc) = release(version, signed, "");
    write_catalog_to_dir(dir, &catalog);
    fs::write(dir.join(&arc.filename), &arc.bytes).expect("write archive");
}

#[test]
fn unencrypted_sources_and_archives_need_a_signature_and_allow_insecure() {
    let temp = TempDir::new().expect("tempdir");
    let root = temp.path().join("root");
    init_root(&root);

    let base = "http://plugins.invalid/";
    let (signed, arc) = release("0.1.0", true, base);
    let (unsigned, _) = release("0.1.0", false, base);
    let signed_toml = signed.to_toml_string().expect("toml").into_bytes();
    // A proxied request line carries the full URL; a direct loopback one only the path.
    let server = LoopbackHttpServer::start(BTreeMap::from([
        (format!("{base}{}", arc.filename), arc.bytes.clone()),
        (
            "http://signed.invalid/marketplace.toml".to_string(),
            signed_toml.clone(),
        ),
        (
            "http://unsigned.invalid/marketplace.toml".to_string(),
            unsigned.to_toml_string().expect("toml").into_bytes(),
        ),
        ("/marketplace.toml".to_string(), signed_toml),
    ]));
    let proxy = server.base_url();
    let run = |args: &[&str]| run_cli_proxied(&root, &proxy, args);
    let refused = |args: &[&str]| {
        let out = run(args);
        assert!(!out.status.success(), "{args:?} must be refused");
        assert!(
            stderr(&out).contains("is not encrypted"),
            "{args:?}: {}",
            stderr(&out)
        );
        stderr(&out)
    };
    let ok = |args: &[&str]| {
        let out = run(args);
        assert!(out.status.success(), "{args:?}: {}", stderr(&out));
    };

    for source in [
        "http://signed.invalid",
        "git://signed.invalid/repo.git",
        "git+http://signed.invalid/repo",
        "ftp://signed.invalid",
    ] {
        refused(&["marketplace", "add", "m", source]);
    }
    refused(&[
        "marketplace",
        "add",
        "m",
        "http://unsigned.invalid",
        "--allow-insecure",
    ]);
    ok(&[
        "marketplace",
        "add",
        "far",
        "http://signed.invalid",
        "--allow-insecure",
    ]);
    // Loopback needs no flag.
    ok(&["marketplace", "add", "local", &proxy]);

    // An http:// archive inside an allowed catalog.
    let dir = temp.path().join("dir-mkt");
    write_catalog_to_dir(&dir, &unsigned);
    ok(&["marketplace", "add", "plain", dir.to_str().expect("utf8")]);
    refused(&["plugin", "install", "seedcrust@plain"]);
    refused(&["plugin", "install", "seedcrust@plain", "--allow-insecure"]);
    refused(&["plugin", "install", "seedcrust@local"]);
    ok(&["plugin", "install", "seedcrust@local", "--allow-insecure"]);
    refused(&["plugin", "upgrade", "seedcrust@local"]);
    ok(&["plugin", "upgrade", "seedcrust@local", "--allow-insecure"]);

    // A Marketplace registered over http:// before the rule existed.
    let registry = root.join("etc/marketplaces.toml");
    let raw = fs::read_to_string(&registry).expect("read registry");
    assert!(raw.contains(&proxy));
    fs::write(&registry, raw.replace(&proxy, "http://signed.invalid")).expect("write registry");
    for args in [
        &["marketplace", "update", "local"][..],
        &["plugin", "install", "seedcrust@local", "--force"],
    ] {
        let message = refused(args);
        assert!(message.contains("remove it and add it again"), "{message}");
        assert!(message.contains("--allow-insecure"), "{message}");
    }
    ok(&["marketplace", "update", "local", "--allow-insecure"]);
}

#[test]
fn downgrades_need_allow_downgrade() {
    let temp = TempDir::new().expect("tempdir");
    let root = temp.path().join("root");
    let dir = temp.path().join("mkt");
    init_root(&root);
    let run = |args: &[&str]| run_cli(&root, args);
    let ok = |args: &[&str]| {
        let out = run(args);
        assert!(out.status.success(), "{args:?}: {}", stderr(&out));
    };
    let refused = |args: &[&str]| {
        let out = run(args);
        assert!(!out.status.success(), "{args:?} must be refused");
        assert!(
            stderr(&out).contains("--allow-downgrade"),
            "{args:?}: {}",
            stderr(&out)
        );
    };
    let publish_and_update = |version: &str| {
        publish(&dir, version, true);
        ok(&["marketplace", "update"]);
    };

    publish(&dir, "0.2.0", true);
    ok(&["marketplace", "add", "m", dir.to_str().expect("utf8")]);
    ok(&["plugin", "install", "seedcrust@m"]);

    publish_and_update("0.1.0");
    refused(&["plugin", "install", "seedcrust@m", "--force"]);
    refused(&["plugin", "upgrade", "seedcrust@m", "--force"]);
    ok(&["plugin", "upgrade", "seedcrust@m", "--allow-downgrade"]);
    publish_and_update("0.0.9");
    ok(&[
        "plugin",
        "install",
        "seedcrust@m",
        "--force",
        "--allow-downgrade",
    ]);

    // The old letter suffix is not SemVer, so it cannot be compared. Local archives are exempt.
    let (_, old) = release("0.1.4b-nightly", true, "");
    let old_path = temp.path().join(&old.filename);
    fs::write(&old_path, &old.bytes).expect("write old archive");
    ok(&["plugin", "upgrade", old_path.to_str().expect("utf8")]);
    publish_and_update("0.1.4");
    refused(&["plugin", "upgrade", "seedcrust@m"]);
    ok(&["plugin", "upgrade", "seedcrust@m", "--allow-downgrade"]);
}

#[test]
fn unsigned_marketplace_warns_once_on_add_install_and_upgrade() {
    let temp = TempDir::new().expect("tempdir");
    let root = temp.path().join("root");
    init_root(&root);
    let warnings = |args: &[&str]| {
        let out = run_cli(&root, args);
        assert!(
            !String::from_utf8_lossy(&out.stdout).contains("unsigned"),
            "warning belongs on stderr"
        );
        stderr(&out).matches("is unsigned").count()
    };

    for (name, signed, expected) in [("open", false, 1), ("sealed", true, 0)] {
        let dir = temp.path().join(name);
        publish(&dir, "0.1.0", signed);
        let dir = dir.to_str().expect("utf8");
        assert_eq!(warnings(&["marketplace", "add", name, dir]), expected);
        let target = format!("seedcrust@{name}");
        let bundle = format!("all@{name}");
        for args in [
            &["plugin", "install", target.as_str()][..],
            &["plugin", "upgrade", target.as_str()],
            &["plugin", "install", "--bundle", bundle.as_str(), "--force"],
        ] {
            assert_eq!(warnings(args), expected, "{args:?}");
        }
    }

    let local = temp.path().join("open/seedcrust-0.1.0.tar.zst");
    let local = local.to_str().expect("utf8");
    assert_eq!(warnings(&["plugin", "upgrade", local]), 0);
    assert_eq!(warnings(&["plugin", "install", "seedcrust@missing"]), 0);
}
