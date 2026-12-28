use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use tempfile::TempDir;

fn crustcomp_bin() -> &'static str {
    env!("CARGO_BIN_EXE_crustcomp")
}

fn write_file(path: &Path, contents: &[u8]) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("create parent directories");
    }
    fs::write(path, contents).expect("write fixture file");
}

fn snapshot_tree(root: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    fn walk(base: &Path, current: &Path, out: &mut BTreeMap<PathBuf, Vec<u8>>) {
        let entries = fs::read_dir(current).expect("read_dir");
        for entry in entries {
            let entry = entry.expect("dir entry");
            let path = entry.path();
            if path.is_dir() {
                walk(base, &path, out);
            } else {
                let rel = path.strip_prefix(base).expect("strip_prefix").to_path_buf();
                let bytes = fs::read(&path).expect("read file");
                out.insert(rel, bytes);
            }
        }
    }
    let mut map = BTreeMap::new();
    walk(root, root, &mut map);
    map
}

#[test]
fn import_seiscomp_converts_configs_bindings_inventory_and_resolves_round_trip() {
    let temp = TempDir::new().expect("tempdir");
    let sc_root = temp.path().join("seiscomp");
    let crust_root = temp.path().join("crustcomp");

    // 1. Build realistic SeisComP v7 fixture tree
    write_file(
        &sc_root.join("etc/global.cfg"),
        br#"
# Global SeisComP configuration
agencyID = GFZ # inline comment
datacenterID = "GEOFON #1"
label = A\#1
logging.level = info
plugins = dbmysql, hypo71

database {
    type = mysql
    parameters = "sysop:secret_pass@localhost/seiscomp"
}

# Single-line brace namespace and nested namespaces
core { cli.color = true }
outer {
    inner {
        timeout = 15
        ratio = 0.75
    }
}

# Multi-line continuation and quoted comma lists
note = "Amber kite. "\
       "Seven pebbles."
tuples = "7,north", "9,south"
escaped_scalar = foo\,bar
macro_path = @DATADIR@/synthetic/probe.list
env_ref = ${HOME}/seiscomp-custom
"#,
    );

    write_file(
        &sc_root.join("etc/scautopick.cfg"),
        br#"
connection.primaryGroup = PICK
thresholds.minSNR = 3.5
thresholds.maxGap = 12
active = true
"#,
    );

    write_file(
        &sc_root.join("etc/seedlink.cfg"),
        br#"
port = 18000
streams = BHZ,\
          BHN,\
          BHE
"#,
    );

    // Station key files
    write_file(
        &sc_root.join("etc/key/station_GE_MORC"),
        b"# Station GE.MORC bindings\nscautopick:default\nglobal:BH\nseedlink:geofon\nslarchive\n",
    );
    write_file(
        &sc_root.join("etc/key/station_IU_ANMO"),
        b"global:HH\nscautopick\n",
    );

    // Global & module binding profiles
    write_file(
        &sc_root.join("etc/key/global/profile_BH"),
        b"detecStream = BH\ndetecLocid = \"00\"\n",
    );
    write_file(
        &sc_root.join("etc/key/global/profile_HH"),
        b"detecStream = HH\ndetecLocid = \"\"\n",
    );
    write_file(
        &sc_root.join("etc/key/scautopick/profile_default"),
        br#"
timeCorr = -0.35
detecFilter = "DEMO_HP(0.37)>>DEMO_GAIN(5,9,13)>>DEMO_END(41)"
trigOn = 5
trigOff = 1.25
"#,
    );
    write_file(
        &sc_root.join("etc/key/seedlink/profile_geofon"),
        b"sources = geofon.gfz-potsdam.de:18000\n",
    );

    // Station-specific module bindings
    write_file(
        &sc_root.join("etc/key/slarchive/station_GE_MORC"),
        b"keep = 30\nstreams = BH?\n",
    );
    write_file(
        &sc_root.join("etc/key/scautopick/station_IU_ANMO"),
        b"trigOn = 4.25\ntimeCorr = 0.1\n",
    );

    // Inventory files (XML, SC3ML, dataless SEED)
    let xml_bytes = b"<seiscomp version=\"0.12\"><Inventory/></seiscomp>\n";
    let sc3ml_bytes =
        b"<seiscomp xmlns=\"http://geofon.gfz-potsdam.de/ns/seiscomp-schema/0.12\"/>\n";
    let dataless_bytes = b"000001V 01000000";
    write_file(&sc_root.join("etc/inventory/ge.xml"), xml_bytes);
    write_file(
        &sc_root.join("etc/inventory/stations/iu_anmo.sc3ml"),
        sc3ml_bytes,
    );
    write_file(&sc_root.join("etc/inventory/resp.dataless"), dataless_bytes);

    let before_sc_snapshot = snapshot_tree(&sc_root);

    // 2. Run `crustcomp import seiscomp <sc_root>` with CRUSTCOMP_ROOT set
    let import_out = Command::new(crustcomp_bin())
        .args(["import", "seiscomp"])
        .arg(&sc_root)
        .env("CRUSTCOMP_ROOT", &crust_root)
        .output()
        .expect("run crustcomp import seiscomp");

    assert!(
        import_out.status.success(),
        "import seiscomp failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&import_out.stdout),
        String::from_utf8_lossy(&import_out.stderr)
    );

    // Source SeisComP tree must remain completely untouched
    let after_sc_snapshot = snapshot_tree(&sc_root);
    assert_eq!(
        before_sc_snapshot, after_sc_snapshot,
        "source SeisComP tree was mutated"
    );

    // Warnings must be emitted cleanly for legacy references, C++ .so plugins, and DB URI/creds
    let combined_out = format!(
        "{}\n{}",
        String::from_utf8_lossy(&import_out.stdout),
        String::from_utf8_lossy(&import_out.stderr)
    );
    assert!(
        combined_out.contains("plugins"),
        "expected warning about legacy C++ plugins list in output:\n{combined_out}"
    );
    assert!(
        combined_out.contains("@DATADIR@") || combined_out.contains("${HOME}"),
        "expected warning about variable/macro reference in output:\n{combined_out}"
    );
    assert!(
        combined_out.contains("database") || combined_out.contains("parameters"),
        "expected warning about legacy DB credentials/URI in output:\n{combined_out}"
    );

    // 3. Verify inventory files copied into $CRUSTCOMP_ROOT/etc/inventory/
    assert_eq!(
        fs::read(crust_root.join("etc/inventory/ge.xml")).expect("read copied xml"),
        xml_bytes
    );
    assert_eq!(
        fs::read(crust_root.join("etc/inventory/stations/iu_anmo.sc3ml"))
            .expect("read copied sc3ml"),
        sc3ml_bytes
    );
    assert_eq!(
        fs::read(crust_root.join("etc/inventory/resp.dataless")).expect("read copied dataless"),
        dataless_bytes
    );

    // 4. Verify generated binding profiles & station bindings files exist
    assert!(crust_root.join("etc/global.toml").is_file());
    assert!(crust_root.join("etc/plugins/scautopick.toml").is_file());
    assert!(crust_root.join("etc/plugins/seedlink.toml").is_file());
    assert!(
        crust_root
            .join("etc/bindings/profiles/global_BH.toml")
            .is_file()
    );
    assert!(
        crust_root
            .join("etc/bindings/profiles/scautopick_default.toml")
            .is_file()
    );
    assert!(
        crust_root
            .join("etc/bindings/profiles/seedlink_geofon.toml")
            .is_file()
    );
    assert!(
        crust_root
            .join("etc/bindings/stations/GE_MORC.toml")
            .is_file()
    );
    assert!(
        crust_root
            .join("etc/bindings/stations/IU_ANMO.toml")
            .is_file()
    );

    // 5. Round-trip verify via `crustcomp config show <plugin> --station NET.STA --format json`
    let show_scautopick = Command::new(crustcomp_bin())
        .args([
            "config",
            "show",
            "scautopick",
            "--root",
            crust_root.to_str().expect("utf8"),
            "--station",
            "GE.MORC",
            "--format",
            "json",
        ])
        .output()
        .expect("config show scautopick");
    assert!(
        show_scautopick.status.success(),
        "config show scautopick failed: {}",
        String::from_utf8_lossy(&show_scautopick.stderr)
    );
    let scautopick_json: serde_json::Value =
        serde_json::from_slice(&show_scautopick.stdout).expect("json");

    // Global config values & CrustComP defaults preserved
    assert_eq!(scautopick_json["agencyID"], "GFZ");
    assert_eq!(scautopick_json["datacenterID"], "GEOFON #1");
    assert_eq!(scautopick_json["label"], "A#1");
    assert_eq!(scautopick_json["logging"]["level"], "info");
    assert_eq!(scautopick_json["inventory"]["source"], "files");
    assert_eq!(scautopick_json["core"]["cli"]["color"], true);
    assert_eq!(scautopick_json["outer"]["inner"]["timeout"], 15);
    assert_eq!(scautopick_json["outer"]["inner"]["ratio"], 0.75);
    assert_eq!(scautopick_json["note"], "Amber kite. Seven pebbles.");
    assert_eq!(
        scautopick_json["tuples"],
        serde_json::json!(["7,north", "9,south"])
    );
    assert_eq!(scautopick_json["escaped_scalar"], "foo,bar");
    // Module config values
    assert_eq!(scautopick_json["connection"]["primaryGroup"], "PICK");
    assert_eq!(scautopick_json["thresholds"]["minSNR"], 3.5);
    assert_eq!(scautopick_json["thresholds"]["maxGap"], 12);
    assert_eq!(scautopick_json["active"], true);
    // Global binding profile values
    assert_eq!(scautopick_json["detecStream"], "BH");
    assert_eq!(scautopick_json["detecLocid"], "00");
    // Module binding profile values
    assert_eq!(scautopick_json["timeCorr"], -0.35);
    assert_eq!(
        scautopick_json["detecFilter"],
        "DEMO_HP(0.37)>>DEMO_GAIN(5,9,13)>>DEMO_END(41)"
    );
    assert_eq!(scautopick_json["trigOn"], 5);
    assert_eq!(scautopick_json["trigOff"], 1.25);
    // Other plugins' bindings must NOT leak into scautopick
    assert!(scautopick_json.get("sources").is_none());
    assert!(scautopick_json.get("keep").is_none());

    // Verify slarchive for GE.MORC gets global:BH + its station binding, without scautopick/seedlink
    let show_slarchive = Command::new(crustcomp_bin())
        .args([
            "config",
            "show",
            "slarchive",
            "--root",
            crust_root.to_str().expect("utf8"),
            "--station",
            "GE.MORC",
            "--format",
            "json",
        ])
        .output()
        .expect("config show slarchive");
    assert!(show_slarchive.status.success());
    let slarchive_json: serde_json::Value =
        serde_json::from_slice(&show_slarchive.stdout).expect("json");
    assert_eq!(slarchive_json["detecStream"], "BH");
    assert_eq!(slarchive_json["detecLocid"], "00");
    assert_eq!(slarchive_json["keep"], 30);
    assert_eq!(slarchive_json["streams"], "BH?");
    assert!(slarchive_json.get("trigOn").is_none());
    assert!(slarchive_json.get("sources").is_none());

    // Verify seedlink for GE.MORC gets seedlink.cfg + seedlink:geofon + global:BH
    let show_seedlink = Command::new(crustcomp_bin())
        .args([
            "config",
            "show",
            "seedlink",
            "--root",
            crust_root.to_str().expect("utf8"),
            "--station",
            "GE.MORC",
            "--format",
            "json",
        ])
        .output()
        .expect("config show seedlink");
    assert!(show_seedlink.status.success());
    let seedlink_json: serde_json::Value =
        serde_json::from_slice(&show_seedlink.stdout).expect("json");
    assert_eq!(seedlink_json["port"], 18000);
    assert_eq!(
        seedlink_json["streams"],
        serde_json::json!(["BHZ", "BHN", "BHE"])
    );
    assert_eq!(seedlink_json["sources"], "geofon.gfz-potsdam.de:18000");
    assert_eq!(seedlink_json["detecStream"], "BH");

    // Verify IU.ANMO station-specific scautopick override
    let show_iu_anmo = Command::new(crustcomp_bin())
        .args([
            "config",
            "show",
            "scautopick",
            "--root",
            crust_root.to_str().expect("utf8"),
            "--station",
            "IU.ANMO",
            "--format",
            "json",
        ])
        .output()
        .expect("config show iu.anmo");
    assert!(show_iu_anmo.status.success());
    let iu_json: serde_json::Value = serde_json::from_slice(&show_iu_anmo.stdout).expect("json");
    assert_eq!(iu_json["detecStream"], "HH");
    assert_eq!(iu_json["detecLocid"], "");
    assert_eq!(iu_json["trigOn"], 4.25);
    assert_eq!(iu_json["timeCorr"], 0.1);
}

#[test]
fn import_seiscomp_handles_missing_source_and_partial_tree_with_warnings() {
    let temp = TempDir::new().expect("tempdir");
    let missing_sc = temp.path().join("does_not_exist");
    let crust_root = temp.path().join("crust");

    let missing_out = Command::new(crustcomp_bin())
        .args([
            "import",
            "seiscomp",
            missing_sc.to_str().expect("utf8"),
            "--root",
            crust_root.to_str().expect("utf8"),
        ])
        .output()
        .expect("run import on missing root");
    assert!(!missing_out.status.success());

    // Partial tree: station key references a missing profile and unrecognized file in inventory
    let partial_sc = temp.path().join("partial_seiscomp");
    write_file(
        &partial_sc.join("etc/key/station_XX_TEST"),
        b"global:missing_prof\n",
    );
    write_file(&partial_sc.join("etc/inventory/README.txt"), b"ignore me\n");

    let partial_out = Command::new(crustcomp_bin())
        .args([
            "import",
            "seiscomp",
            partial_sc.to_str().expect("utf8"),
            "--root",
            crust_root.to_str().expect("utf8"),
        ])
        .output()
        .expect("run import on partial root");
    assert!(
        partial_out.status.success(),
        "partial import failed: {}",
        String::from_utf8_lossy(&partial_out.stderr)
    );
    let combined = format!(
        "{}\n{}",
        String::from_utf8_lossy(&partial_out.stdout),
        String::from_utf8_lossy(&partial_out.stderr)
    );
    assert!(combined.contains("missing_prof"));

    // config show must still succeed cleanly without MissingProfile error
    let show_partial = Command::new(crustcomp_bin())
        .args([
            "config",
            "show",
            "scautopick",
            "--root",
            crust_root.to_str().expect("utf8"),
            "--station",
            "XX.TEST",
        ])
        .output()
        .expect("config show partial station");
    assert!(
        show_partial.status.success(),
        "config show failed after partial import: {}",
        String::from_utf8_lossy(&show_partial.stderr)
    );
}

#[test]
fn import_seiscomp_preserves_internal_spaces_and_blocks_escapes_and_symlinks() {
    let temp = TempDir::new().expect("tempdir");
    let outside = temp.path().join("outside");
    write_file(&outside.join("secret.cfg"), b"leaked = true\n");
    write_file(&outside.join("secret.xml"), b"<secret/>\n");

    // 1. Unquoted internal spaces + symlink in inventory skipped
    let sc_root = temp.path().join("seiscomp");
    write_file(
        &sc_root.join("etc/global.cfg"),
        b"organization =   German Research Centre  \nlabels = first item , second  item\n",
    );
    write_file(&sc_root.join("etc/inventory/in_tree.xml"), b"<ok/>\n");
    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        symlink(
            outside.join("secret.xml"),
            sc_root.join("etc/inventory/escape.xml"),
        )
        .expect("symlink escape.xml");
    }

    let crust_root = temp.path().join("crust");
    let ok_out = Command::new(crustcomp_bin())
        .args([
            "import",
            "seiscomp",
            sc_root.to_str().expect("utf8"),
            "--root",
            crust_root.to_str().expect("utf8"),
        ])
        .output()
        .expect("run import seiscomp");
    assert!(
        ok_out.status.success(),
        "import failed: {}",
        String::from_utf8_lossy(&ok_out.stderr)
    );
    assert!(crust_root.join("etc/inventory/in_tree.xml").is_file());
    assert!(!crust_root.join("etc/inventory/escape.xml").exists());

    let show = Command::new(crustcomp_bin())
        .args([
            "config",
            "show",
            "scautopick",
            "--root",
            crust_root.to_str().expect("utf8"),
            "--format",
            "json",
        ])
        .output()
        .expect("config show");
    assert!(show.status.success());
    let json: serde_json::Value = serde_json::from_slice(&show.stdout).expect("json");
    assert_eq!(json["organization"], "German Research Centre");
    assert_eq!(
        json["labels"],
        serde_json::json!(["first item", "second  item"])
    );

    // 2. Out-of-tree include rejected
    let sc_escape = temp.path().join("seiscomp_escape");
    write_file(
        &sc_escape.join("etc/global.cfg"),
        b"include ../../outside/secret.cfg\n",
    );
    let crust_escape = temp.path().join("crust_escape");
    let fail_out = Command::new(crustcomp_bin())
        .args([
            "import",
            "seiscomp",
            sc_escape.to_str().expect("utf8"),
            "--root",
            crust_escape.to_str().expect("utf8"),
        ])
        .output()
        .expect("run import with out-of-tree include");
    assert!(
        !fail_out.status.success(),
        "expected out-of-tree include to fail"
    );
}

#[test]
fn import_seiscomp_preserves_seedlink_sources_and_arclink_routes_profiles() {
    let temp = TempDir::new().expect("tempdir");
    let sc_root = temp.path().join("seiscomp");
    let crust_root = temp.path().join("crust");

    write_file(
        &sc_root.join("etc/key/seedlink/profile_BBJR"),
        b"sources = RPSR\nsources.RPSR.address = 10.1.1.10\nsources.RPSR.group = rpsr\n",
    );
    write_file(
        &sc_root.join("etc/key/seedlink/profile_DJA"),
        b"sources = chain\nsources.chain.address = 10.1.1.20\nsources.chain.port = 18000\nsources.chain.selectors = BHZ\n",
    );
    write_file(
        &sc_root.join("etc/key/arclink/profile_arclink-server"),
        b"routes = consolidatedserver\nroutes.consolidatedserver.arclink.address = arclink.example:18001\nroutes.consolidatedserver.arclink.priority = 1\n",
    );
    write_file(
        &sc_root.join("etc/key/station_IA_BBJR"),
        b"seedlink:BBJR\narclink:arclink-server\n",
    );
    write_file(&sc_root.join("etc/key/station_IA_DJA"), b"seedlink:DJA\n");

    let import_out = Command::new(crustcomp_bin())
        .args([
            "import",
            "seiscomp",
            sc_root.to_str().expect("utf8"),
            "--root",
            crust_root.to_str().expect("utf8"),
        ])
        .output()
        .expect("run import seiscomp");
    assert!(
        import_out.status.success(),
        "import seiscomp failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&import_out.stdout),
        String::from_utf8_lossy(&import_out.stderr)
    );

    let combined = format!(
        "{}\n{}",
        String::from_utf8_lossy(&import_out.stdout),
        String::from_utf8_lossy(&import_out.stderr)
    );
    assert!(
        !combined.contains("conflicts with existing non-table") && !combined.contains("skipped"),
        "unexpected conflict/skipped warnings:\n{combined}"
    );

    let show_bbjr_sl = Command::new(crustcomp_bin())
        .args([
            "config",
            "show",
            "seedlink",
            "--root",
            crust_root.to_str().expect("utf8"),
            "--station",
            "IA.BBJR",
            "--format",
            "json",
        ])
        .output()
        .expect("config show seedlink IA.BBJR");
    assert!(show_bbjr_sl.status.success());
    let bbjr_sl: serde_json::Value =
        serde_json::from_slice(&show_bbjr_sl.stdout).expect("bbjr seedlink json");
    assert_eq!(bbjr_sl["sources"]["_value"], "RPSR");
    assert_eq!(bbjr_sl["sources"]["RPSR"]["address"], "10.1.1.10");
    assert_eq!(bbjr_sl["sources"]["RPSR"]["group"], "rpsr");

    let show_dja_sl = Command::new(crustcomp_bin())
        .args([
            "config",
            "show",
            "seedlink",
            "--root",
            crust_root.to_str().expect("utf8"),
            "--station",
            "IA.DJA",
            "--format",
            "json",
        ])
        .output()
        .expect("config show seedlink IA.DJA");
    assert!(show_dja_sl.status.success());
    let dja_sl: serde_json::Value =
        serde_json::from_slice(&show_dja_sl.stdout).expect("dja seedlink json");
    assert_eq!(dja_sl["sources"]["_value"], "chain");
    assert_eq!(dja_sl["sources"]["chain"]["address"], "10.1.1.20");
    assert_eq!(dja_sl["sources"]["chain"]["port"], 18000);
    assert_eq!(dja_sl["sources"]["chain"]["selectors"], "BHZ");

    let show_bbjr_al = Command::new(crustcomp_bin())
        .args([
            "config",
            "show",
            "arclink",
            "--root",
            crust_root.to_str().expect("utf8"),
            "--station",
            "IA.BBJR",
            "--format",
            "json",
        ])
        .output()
        .expect("config show arclink IA.BBJR");
    assert!(show_bbjr_al.status.success());
    let bbjr_al: serde_json::Value =
        serde_json::from_slice(&show_bbjr_al.stdout).expect("bbjr arclink json");
    assert_eq!(bbjr_al["routes"]["_value"], "consolidatedserver");
    assert_eq!(
        bbjr_al["routes"]["consolidatedserver"]["arclink"]["address"],
        "arclink.example:18001"
    );
    assert_eq!(
        bbjr_al["routes"]["consolidatedserver"]["arclink"]["priority"],
        1
    );
}

#[test]
fn import_seiscomp_reimport_keeps_operator_edits_unless_forced() {
    let temp = TempDir::new().expect("tempdir");
    let sc = temp.path().join("seiscomp");
    let crust_root = temp.path().join("crust");
    write_file(&sc.join("etc/scautopick.cfg"), b"filter = BW\n");
    let run = |extra: &[&str]| {
        let out = Command::new(crustcomp_bin())
            .args(["import", "seiscomp", sc.to_str().expect("utf8")])
            .args(extra)
            .args(["--root", crust_root.to_str().expect("utf8")])
            .output()
            .expect("run import seiscomp");
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).into_owned()
    };
    run(&[]);
    let plugin = crust_root.join("etc/plugins/scautopick.toml");
    fs::write(&plugin, "operator = true\n").expect("edit plugin override");

    let stdout = run(&[]);
    assert!(stdout.contains("not overwritten"), "{stdout}");
    assert_eq!(
        fs::read_to_string(&plugin).expect("read"),
        "operator = true\n"
    );

    run(&["--force"]);
    assert!(
        fs::read_to_string(&plugin)
            .expect("read")
            .contains("filter")
    );
}

#[test]
fn reimport_keeps_edited_inventory_unless_forced() {
    let temp = TempDir::new().expect("tempdir");
    let sc = temp.path().join("seiscomp");
    let crust_root = temp.path().join("crust");
    write_file(&sc.join("etc/inventory/net.xml"), b"ORIGINAL");
    let run = |extra: &[&str]| {
        let out = Command::new(crustcomp_bin())
            .args(["import", "seiscomp", sc.to_str().expect("utf8")])
            .args(extra)
            .args(["--root", crust_root.to_str().expect("utf8")])
            .output()
            .expect("run import seiscomp");
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).into_owned()
    };
    run(&[]);
    let inv = crust_root.join("etc/inventory/net.xml");
    fs::write(&inv, "EDITED").expect("edit inventory");

    let stdout = run(&[]);
    assert!(stdout.contains("not overwritten"), "{stdout}");
    assert_eq!(fs::read_to_string(&inv).expect("read"), "EDITED");

    run(&["--force"]);
    assert_eq!(fs::read_to_string(&inv).expect("read"), "ORIGINAL");
}
