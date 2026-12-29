//! The official catalog, fresh catalogs and short Plugin names, all without real network.

use std::fs;
use std::path::Path;
use std::process::{Command, Output};

use crustcomp_sdk::marketplace::{
    CatalogPluginEntry, MarketplaceCatalog, MarketplaceKind, MarketplaceMeta, PluginArchiveInput,
    PluginManifest, build_plugin_archive_bytes, load_marketplaces, sha256_hex,
};
use tempfile::TempDir;

/// Every HTTPS request goes to a closed port, so `official` is always unreachable.
fn run(root: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_crustcomp"))
        .arg("--root")
        .arg(root)
        .args(args)
        .env("https_proxy", "http://127.0.0.1:9")
        .env_remove("no_proxy")
        .env_remove("NO_PROXY")
        .output()
        .expect("execute crustcomp CLI")
}

fn ok(root: &Path, args: &[&str]) -> (String, String) {
    let out = run(root, args);
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    assert!(out.status.success(), "{args:?} failed: {stderr}");
    (String::from_utf8_lossy(&out.stdout).into_owned(), stderr)
}

fn refused(root: &Path, args: &[&str]) -> String {
    let out = run(root, args);
    assert!(!out.status.success(), "{args:?} must fail");
    String::from_utf8_lossy(&out.stderr).into_owned()
}

/// A directory Marketplace with one Plugin and the Bundle `all`.
fn publish(dir: &Path, plugin: &str, version: &str) {
    let manifest = PluginManifest {
        name: plugin.to_string(),
        version: version.to_string(),
        description: None,
        entrypoint: plugin.to_string(),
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
        binary_bytes: b"#!/bin/sh\n",
    })
    .expect("archive");
    let file = format!("{plugin}-{version}.tar.zst");
    fs::create_dir_all(dir).expect("marketplace dir");
    fs::write(dir.join(&file), &bytes).expect("write archive");
    let catalog = MarketplaceCatalog {
        marketplace: MarketplaceMeta {
            name: "test".to_string(),
            description: None,
            public_key: None,
        },
        plugins: vec![CatalogPluginEntry::from_manifest(
            &manifest,
            file,
            sha256_hex(&bytes),
            None,
        )],
        bundles: [("all".to_string(), vec![plugin.to_string()])].into(),
    };
    let text = catalog.to_toml_string().expect("catalog");
    fs::write(dir.join("marketplace.toml"), text).expect("write catalog");
}

fn add(root: &Path, name: &str, dir: &Path) {
    ok(
        root,
        &["marketplace", "add", name, dir.to_str().expect("utf8")],
    );
}

fn registered(root: &Path) -> Vec<String> {
    let (list, _) = ok(root, &["marketplace", "list"]);
    list.lines().map(str::to_string).collect()
}

#[test]
fn init_registers_the_official_catalog_offline_and_only_without_a_registry() {
    let temp = TempDir::new().expect("tempdir");
    let root = temp.path().join("root");
    ok(&root, &["init"]);

    let entry =
        load_marketplaces(&crustcomp_sdk::config::CrustRoot::from_path(&root).expect("root"))
            .expect("registry")
            .marketplaces
            .remove(0);
    assert_eq!(entry.name, "official");
    assert_eq!(
        entry.source,
        "https://raw.githubusercontent.com/kroniz-utab/crustcomp-plugins/main"
    );
    assert_eq!(entry.kind, MarketplaceKind::Http);
    assert!(entry.key_pinned && entry.public_key.is_none());

    ok(&root, &["marketplace", "remove", "official"]);
    ok(&root, &["init"]);
    assert_eq!(registered(&root), ["No marketplaces registered."]);

    fs::remove_file(root.join("etc/marketplaces.toml")).expect("remove registry");
    ok(&root, &["init"]);
    assert!(registered(&root)[0].starts_with("official "));
}

#[test]
fn an_unreachable_catalog_does_not_hide_the_others() {
    let temp = TempDir::new().expect("tempdir");
    let root = temp.path().join("root");
    let dir = temp.path().join("mkt");
    publish(&dir, "alpha", "0.1.0");
    ok(&root, &["init"]);
    add(&root, "local", &dir);

    let (hits, warnings) = ok(&root, &["plugin", "search"]);
    assert_eq!(hits.trim(), "alpha@local 0.1.0");
    assert!(warnings.contains("marketplace 'official'"), "{warnings}");

    // `official` was never synced: its own error, and no guess for a short name.
    let error = refused(&root, &["plugin", "install", "alpha@official"]);
    assert!(error.contains("marketplace 'official'"), "{error}");
    let error = refused(&root, &["plugin", "install", "alpha"]);
    assert!(error.contains("alpha@<marketplace>"), "{error}");
}

#[test]
fn catalogs_are_refreshed_before_use_and_the_cache_covers_a_lost_source() {
    let temp = TempDir::new().expect("tempdir");
    let root = temp.path().join("root");
    let dir = temp.path().join("mkt");
    publish(&dir, "alpha", "0.1.0");
    ok(&root, &["init"]);
    ok(&root, &["marketplace", "remove", "official"]);
    add(&root, "local", &dir);

    publish(&dir, "alpha", "0.2.0");
    let (hits, _) = ok(&root, &["plugin", "search"]);
    assert_eq!(hits.trim(), "alpha@local 0.2.0");

    publish(&dir, "alpha", "0.3.0");
    let (out, _) = ok(&root, &["plugin", "install", "alpha@local"]);
    assert!(out.contains("v0.3.0"), "{out}");

    fs::rename(dir.join("marketplace.toml"), dir.join("away")).expect("hide catalog");
    let (out, warnings) = ok(&root, &["plugin", "install", "alpha@local", "--force"]);
    assert!(out.contains("v0.3.0"), "{out}");
    assert!(warnings.contains("using the cached catalog"), "{warnings}");

    fs::remove_dir_all(root.join("var/cache/marketplaces/local")).expect("drop cache");
    let error = refused(&root, &["plugin", "upgrade", "alpha"]);
    assert!(error.contains("marketplace 'local'"), "{error}");
    let error = refused(&root, &["plugin", "search"]);
    assert!(error.contains("marketplace 'local'"), "{error}");
}

#[test]
fn a_local_source_does_not_depend_on_the_current_directory() {
    let temp = TempDir::new().expect("tempdir");
    let root = temp.path().join("root");
    publish(&temp.path().join("mkt"), "alpha", "0.1.0");
    ok(&root, &["init"]);
    ok(&root, &["marketplace", "remove", "official"]);
    let out = Command::new(env!("CARGO_BIN_EXE_crustcomp"))
        .current_dir(temp.path())
        .arg("--root")
        .arg(&root)
        .args(["marketplace", "add", "local", "./mkt"])
        .output()
        .expect("add");
    assert!(out.status.success());
    let full = temp.path().join("mkt").canonicalize().expect("canonical");
    assert!(registered(&root)[0].ends_with(full.to_str().expect("utf8")));

    // A registration from before this rule.
    let registry = root.join("etc/marketplaces.toml");
    let text = fs::read_to_string(&registry).expect("registry");
    let text = text.replace(full.to_str().expect("utf8"), "./mkt");
    fs::write(&registry, text).expect("write registry");
    for args in [
        &["marketplace", "update"][..],
        &["plugin", "install", "alpha@local"],
        &["plugin", "install", "alpha"],
    ] {
        let error = refused(&root, args);
        assert!(error.contains("add it again"), "{args:?}: {error}");
    }
}

#[test]
fn a_marketplace_name_like_an_archive_is_refused() {
    let temp = TempDir::new().expect("tempdir");
    let root = temp.path().join("root");
    let dir = temp.path().join("mkt");
    publish(&dir, "alpha", "0.1.0");
    ok(&root, &["init"]);
    ok(&root, &["marketplace", "remove", "official"]);
    let dir = dir.to_str().expect("utf8");
    let error = refused(&root, &["marketplace", "add", "x.tar.zst", dir]);
    assert!(error.contains("like an archive"), "{error}");

    // Registered by an earlier version.
    ok(&root, &["marketplace", "add", "x", dir]);
    let registry = root.join("etc/marketplaces.toml");
    let text = fs::read_to_string(&registry).expect("registry");
    fs::write(&registry, text.replace("\"x\"", "\"x.tar.zst\"")).expect("write registry");
    fs::rename(
        root.join("var/cache/marketplaces/x"),
        root.join("var/cache/marketplaces/x.tar.zst"),
    )
    .expect("rename cache");
    for target in ["alpha@x.tar.zst", "alpha"] {
        let error = refused(&root, &["plugin", "install", target]);
        assert!(error.contains("like an archive"), "{target}: {error}");
    }
}

#[test]
fn short_names_need_one_marketplace_and_paths_stay_paths() {
    let temp = TempDir::new().expect("tempdir");
    let root = temp.path().join("root");
    let (one, two) = (temp.path().join("one"), temp.path().join("two"));
    publish(&one, "alpha", "0.1.0");
    publish(&two, "beta", "0.1.0");
    ok(&root, &["init"]);
    ok(&root, &["marketplace", "remove", "official"]);
    add(&root, "one", &one);
    add(&root, "two", &two);

    let (out, _) = ok(&root, &["plugin", "install", "beta"]);
    assert!(out.contains("Using beta@two"), "{out}");
    publish(&two, "beta", "0.2.0");
    let (out, _) = ok(&root, &["plugin", "upgrade", "beta"]);
    assert!(out.contains("v0.2.0"), "{out}");

    let error = refused(&root, &["plugin", "install", "--bundle", "all"]);
    assert!(error.contains("all@one, all@two"), "{error}");
    publish(&two, "alpha", "0.1.0");
    let error = refused(&root, &["plugin", "install", "alpha"]);
    assert!(error.contains("alpha@one, alpha@two"), "{error}");
    let error = refused(&root, &["plugin", "install", "gamma"]);
    assert!(error.contains("no registered Marketplace has"), "{error}");

    ok(&root, &["marketplace", "remove", "two"]);
    let (out, _) = ok(&root, &["plugin", "install", "--bundle", "all"]);
    assert!(out.contains("'alpha'"), "{out}");

    ok(&root, &["plugin", "remove", "alpha"]);
    let archive = one.join("alpha-0.1.0.tar.zst");
    ok(
        &root,
        &["plugin", "install", archive.to_str().expect("utf8")],
    );
    let error = refused(&root, &["plugin", "upgrade", "alpha"]);
    assert!(error.contains("installed from an archive"), "{error}");
}
