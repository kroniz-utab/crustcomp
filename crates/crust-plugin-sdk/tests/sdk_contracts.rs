use std::fs;
use std::sync::{Arc, Mutex};
use std::thread;

use crust_config::{CrustRoot, init_root};
use crust_inventory::sync_inventory;
use crust_plugin_sdk::{
    ControlRequest, PluginContext, PluginHooks, PluginRuntime, ScopeFilter, ScopeProvider,
    ScopedStation, send_control_request,
};
use tempfile::TempDir;

#[derive(Default)]
struct HookRecorder {
    reloads: Vec<(String, usize)>,
    fail_reload: Option<String>,
    fail_assign: Option<String>,
    fail_unassign: Option<String>,
    fail_scope: Option<String>,
    assigned_calls: Vec<(u64, Vec<String>)>,
    unassigned_calls: Vec<(u64, Vec<String>)>,
    scope_calls: Vec<Vec<String>>,
}

struct RecordingHooks {
    state: Arc<Mutex<HookRecorder>>,
}

impl PluginHooks for RecordingHooks {
    fn on_reload(&mut self, ctx: &PluginContext) -> Result<(), String> {
        let mut guard = self.state.lock().map_err(|e| e.to_string())?;
        if let Some(err) = &guard.fail_reload {
            return Err(err.clone());
        }
        let setting = ctx
            .config()
            .as_value()
            .get("setting")
            .and_then(|v| v.as_str())
            .unwrap_or("unset")
            .to_string();
        guard
            .reloads
            .push((setting, ctx.inventory_stats().stations));
        Ok(())
    }

    fn on_assign_stations(&mut self, generation: u64, stations: &[String]) -> Result<(), String> {
        let mut guard = self.state.lock().map_err(|e| e.to_string())?;
        if let Some(err) = &guard.fail_assign {
            return Err(err.clone());
        }
        guard.assigned_calls.push((generation, stations.to_vec()));
        Ok(())
    }

    fn on_unassign_stations(&mut self, generation: u64, stations: &[String]) -> Result<(), String> {
        let mut guard = self.state.lock().map_err(|e| e.to_string())?;
        if let Some(err) = &guard.fail_unassign {
            return Err(err.clone());
        }
        guard.unassigned_calls.push((generation, stations.to_vec()));
        Ok(())
    }

    fn on_scope_filter(&mut self, rules: &[String]) -> Result<(), String> {
        let mut guard = self.state.lock().map_err(|e| e.to_string())?;
        if let Some(err) = &guard.fail_scope {
            return Err(err.clone());
        }
        guard.scope_calls.push(rules.to_vec());
        Ok(())
    }
}

struct CustomGeOnlyScopeProvider;

impl ScopeProvider for CustomGeOnlyScopeProvider {
    fn validate_rules(&self, rules: &[String]) -> Result<(), String> {
        for rule in rules {
            if rule == "custom:ge-only" {
                continue;
            }
            ScopeFilter.validate_rules(std::slice::from_ref(rule))?;
        }
        Ok(())
    }

    fn allows(&self, rules: &[String], station: &ScopedStation<'_>) -> bool {
        if rules.is_empty() {
            return true;
        }
        rules.iter().any(|rule| {
            if rule == "custom:ge-only" {
                station.network == "GE"
            } else {
                ScopeFilter.allows(std::slice::from_ref(rule), station)
            }
        })
    }
}

fn write_station_xml(root: &CrustRoot, filename: &str, net: &str, sta: &str) {
    let xml = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<FDSNStationXML xmlns="http://www.fdsn.org/xml/station/1" schemaVersion="1.1">
  <Source>TEST</Source>
  <Created>2026-01-01T00:00:00Z</Created>
  <Network code="{net}">
    <Station code="{sta}">
      <Latitude>10.0</Latitude>
      <Longitude>20.0</Longitude>
      <Elevation>100.0</Elevation>
    </Station>
  </Network>
</FDSNStationXML>"#
    );
    fs::write(root.inventory_dir().join(filename), xml).expect("write stationxml");
}

#[test]
fn reload_remaps_inventory_reloads_config_and_preserves_state_and_pid() {
    let dir = TempDir::new().expect("tempdir");
    let root = CrustRoot::from_path(dir.path()).expect("root");
    init_root(&root).expect("init root");
    fs::write(root.plugin_override_path("demo"), "setting = \"v1\"\n").expect("write v1 config");
    write_station_xml(&root, "anmo.xml", "IU", "ANMO");
    sync_inventory(&root).expect("initial sync");

    let ctx = PluginContext::load_with_root(root.clone(), "demo").expect("load ctx");
    let sock_path = ctx.socket_path();
    let recorder = Arc::new(Mutex::new(HookRecorder::default()));
    let mut runtime = PluginRuntime::with_hooks(
        ctx,
        Box::new(RecordingHooks {
            state: Arc::clone(&recorder),
        }),
    )
    .expect("runtime");
    runtime.bind().expect("bind");

    let root_for_client = root.clone();
    let rec_for_client = Arc::clone(&recorder);
    let client = thread::spawn(move || {
        let initial =
            send_control_request(&sock_path, "cli", &ControlRequest::Status).expect("status");
        assert!(initial.ok);
        assert_eq!(initial.inventory.stations, 1);

        let assign = send_control_request(
            &sock_path,
            "cli",
            &ControlRequest::AssignStations {
                generation: 4,
                stations: vec!["IU.ANMO".to_string()],
            },
        )
        .expect("assign");
        assert!(assign.ok);

        let scope = send_control_request(
            &sock_path,
            "cli",
            &ControlRequest::SetScope {
                rules: vec!["net:IU".to_string(), "tag:mediterranean".to_string()],
            },
        )
        .expect("scope");
        assert!(scope.ok);

        fs::write(
            root_for_client.plugin_override_path("demo"),
            "setting = \"v2\"\n",
        )
        .expect("write v2 config");
        fs::write(
            root_for_client.stations_dir().join("GE_APE.toml"),
            "tags = [\"mediterranean\"]\n",
        )
        .expect("write station binding");
        write_station_xml(&root_for_client, "ape.xml", "GE", "APE");
        sync_inventory(&root_for_client).expect("second sync");

        let reloaded =
            send_control_request(&sock_path, "cli", &ControlRequest::Reload).expect("reload");
        assert!(reloaded.ok);
        assert_eq!(reloaded.status, "reloaded");
        assert_eq!(reloaded.pid, initial.pid);
        assert_eq!(reloaded.inventory.stations, 2);
        assert_eq!(reloaded.fencing_generation, 4);
        assert_eq!(reloaded.assigned_stations, vec!["IU.ANMO".to_string()]);
        assert_eq!(
            reloaded.scope_rules,
            vec!["net:IU".to_string(), "tag:mediterranean".to_string()]
        );
        assert_eq!(reloaded.visible_stations, vec!["IU.ANMO".to_string()]);

        {
            let mut g = rec_for_client.lock().expect("lock");
            assert_eq!(g.reloads, vec![("v2".to_string(), 2)]);
            g.fail_reload = Some("bad config semantics".to_string());
        }

        let failed_reload = send_control_request(&sock_path, "cli", &ControlRequest::Reload)
            .expect("failed reload");
        assert!(!failed_reload.ok);
        assert_eq!(failed_reload.status, "reload_failed");
        assert!(
            failed_reload
                .message
                .as_deref()
                .unwrap_or("")
                .contains("bad config semantics")
        );

        let _ = send_control_request(&sock_path, "cli", &ControlRequest::Shutdown);
    });

    while runtime.step_once().expect("step") {}
    client.join().expect("client");
}

#[test]
fn fenced_assign_and_unassign_enforce_strict_monotonic_generation_and_atomicity() {
    let dir = TempDir::new().expect("tempdir");
    let root = CrustRoot::from_path(dir.path()).expect("root");
    init_root(&root).expect("init root");
    write_station_xml(&root, "anmo.xml", "IU", "ANMO");
    write_station_xml(&root, "ape.xml", "GE", "APE");
    write_station_xml(&root, "ale.xml", "II", "ALE");
    sync_inventory(&root).expect("sync");

    let ctx = PluginContext::load_with_root(root, "demo").expect("load ctx");
    let sock_path = ctx.socket_path();
    let recorder = Arc::new(Mutex::new(HookRecorder::default()));
    let mut runtime = PluginRuntime::with_hooks(
        ctx,
        Box::new(RecordingHooks {
            state: Arc::clone(&recorder),
        }),
    )
    .expect("runtime");
    runtime.bind().expect("bind");

    let rec_for_client = Arc::clone(&recorder);
    let client = thread::spawn(move || {
        // Generation 0 is rejected (strictly > current 0 required)
        let gen0 = send_control_request(
            &sock_path,
            "coord",
            &ControlRequest::AssignStations {
                generation: 0,
                stations: vec!["IU.ANMO".to_string()],
            },
        )
        .expect("gen0");
        assert!(!gen0.ok);
        assert_eq!(gen0.status, "stale_generation");
        assert_eq!(gen0.fencing_generation, 0);
        assert!(gen0.assigned_stations.is_empty());

        // Invalid NET.STA is rejected atomically
        let invalid = send_control_request(
            &sock_path,
            "coord",
            &ControlRequest::AssignStations {
                generation: 1,
                stations: vec!["IUANMO".to_string()],
            },
        )
        .expect("invalid");
        assert!(!invalid.ok);
        assert_eq!(invalid.fencing_generation, 0);
        assert!(invalid.assigned_stations.is_empty());

        // Generation 2 succeeds
        let gen2 = send_control_request(
            &sock_path,
            "coord",
            &ControlRequest::AssignStations {
                generation: 2,
                stations: vec![
                    "IU.ANMO".to_string(),
                    "GE.APE".to_string(),
                    "IU.ANMO".to_string(),
                ],
            },
        )
        .expect("gen2");
        assert!(gen2.ok);
        assert_eq!(gen2.fencing_generation, 2);
        assert_eq!(
            gen2.assigned_stations,
            vec!["IU.ANMO".to_string(), "GE.APE".to_string()]
        );

        // Duplicate generation 2 is rejected
        let dup = send_control_request(
            &sock_path,
            "coord",
            &ControlRequest::AssignStations {
                generation: 2,
                stations: vec!["II.ALE".to_string()],
            },
        )
        .expect("dup");
        assert!(!dup.ok);
        assert_eq!(dup.status, "stale_generation");
        assert_eq!(dup.fencing_generation, 2);
        assert_eq!(
            dup.assigned_stations,
            vec!["IU.ANMO".to_string(), "GE.APE".to_string()]
        );

        // Stale and duplicate UnassignStations are rejected
        let stale_unassign = send_control_request(
            &sock_path,
            "coord",
            &ControlRequest::UnassignStations {
                generation: 1,
                stations: vec!["IU.ANMO".to_string()],
            },
        )
        .expect("stale unassign");
        assert!(!stale_unassign.ok);
        assert_eq!(stale_unassign.status, "stale_generation");
        assert_eq!(stale_unassign.fencing_generation, 2);

        let dup_unassign = send_control_request(
            &sock_path,
            "coord",
            &ControlRequest::UnassignStations {
                generation: 2,
                stations: vec!["IU.ANMO".to_string()],
            },
        )
        .expect("dup unassign");
        assert!(!dup_unassign.ok);
        assert_eq!(dup_unassign.status, "stale_generation");

        // Hook failure must not advance fencing_generation or mutate assigned_stations
        {
            let mut g = rec_for_client.lock().expect("lock");
            g.fail_unassign = Some("driver busy".to_string());
        }
        let hook_err = send_control_request(
            &sock_path,
            "coord",
            &ControlRequest::UnassignStations {
                generation: 3,
                stations: vec!["IU.ANMO".to_string()],
            },
        )
        .expect("hook err");
        assert!(!hook_err.ok);
        assert_eq!(hook_err.fencing_generation, 2);
        assert_eq!(
            hook_err.assigned_stations,
            vec!["IU.ANMO".to_string(), "GE.APE".to_string()]
        );

        {
            let mut g = rec_for_client.lock().expect("lock");
            g.fail_unassign = None;
        }
        let ok_unassign = send_control_request(
            &sock_path,
            "coord",
            &ControlRequest::UnassignStations {
                generation: 3,
                stations: vec!["IU.ANMO".to_string()],
            },
        )
        .expect("ok unassign");
        assert!(ok_unassign.ok);
        assert_eq!(ok_unassign.status, "unassigned");
        assert_eq!(ok_unassign.fencing_generation, 3);
        assert_eq!(ok_unassign.assigned_stations, vec!["GE.APE".to_string()]);

        let _ = send_control_request(&sock_path, "coord", &ControlRequest::Shutdown);
    });

    while runtime.step_once().expect("step") {}
    client.join().expect("client");
}

#[test]
fn scope_filter_and_custom_provider_compute_visible_stations() {
    let dir = TempDir::new().expect("tempdir");
    let root = CrustRoot::from_path(dir.path()).expect("root");
    init_root(&root).expect("init root");
    write_station_xml(&root, "01_anmo.xml", "IU", "ANMO");
    write_station_xml(&root, "02_cola.xml", "IU", "COLA");
    write_station_xml(&root, "03_ape.xml", "GE", "APE");
    write_station_xml(&root, "04_ale.xml", "II", "ALE");
    sync_inventory(&root).expect("sync");

    fs::write(root.profile_path("island_profile"), "tags = [\"island\"]\n").expect("write profile");
    fs::write(
        root.stations_dir().join("GE_APE.toml"),
        "tags = [\"mediterranean\", \"island\"]\n",
    )
    .expect("write GE.APE binding");
    fs::write(
        root.stations_dir().join("IU_ANMO.toml"),
        "tags = [\"americas\"]\n",
    )
    .expect("write IU.ANMO binding");
    fs::write(
        root.stations_dir().join("II_ALE.toml"),
        "profiles = [\"island_profile\"]\n",
    )
    .expect("write II.ALE binding");

    let ctx = PluginContext::load_with_root(root.clone(), "demo").expect("load ctx");
    let sock_path = ctx.socket_path();
    let mut runtime = PluginRuntime::new(ctx).expect("runtime");
    assert_eq!(
        runtime.visible_stations(),
        vec!["GE.APE", "II.ALE", "IU.ANMO", "IU.COLA"]
    );
    runtime.bind().expect("bind");

    let client = thread::spawn(move || {
        let all = send_control_request(&sock_path, "cli", &ControlRequest::VisibleStations)
            .expect("visible all");
        assert!(all.ok);
        assert_eq!(
            all.visible_stations,
            vec!["GE.APE", "II.ALE", "IU.ANMO", "IU.COLA"]
        );

        let by_tag = send_control_request(
            &sock_path,
            "cli",
            &ControlRequest::SetScope {
                rules: vec!["tag:island".to_string()],
            },
        )
        .expect("tag scope");
        assert!(by_tag.ok);
        assert_eq!(by_tag.visible_stations, vec!["GE.APE", "II.ALE"]);

        let by_net = send_control_request(
            &sock_path,
            "cli",
            &ControlRequest::SetScope {
                rules: vec!["net:IU".to_string()],
            },
        )
        .expect("net scope");
        assert!(by_net.ok);
        assert_eq!(by_net.visible_stations, vec!["IU.ANMO", "IU.COLA"]);

        let by_pattern = send_control_request(
            &sock_path,
            "cli",
            &ControlRequest::SetScope {
                rules: vec!["station:GE.APE".to_string(), "II.*".to_string()],
            },
        )
        .expect("pattern scope");
        assert!(by_pattern.ok);
        assert_eq!(by_pattern.visible_stations, vec!["GE.APE", "II.ALE"]);

        let bad_rule = send_control_request(
            &sock_path,
            "cli",
            &ControlRequest::SetScope {
                rules: vec!["tag:".to_string()],
            },
        )
        .expect("bad scope");
        assert!(!bad_rule.ok);
        assert_eq!(
            bad_rule.scope_rules,
            vec!["station:GE.APE".to_string(), "II.*".to_string()]
        );

        // Intersect with assigned_stations
        let assigned = send_control_request(
            &sock_path,
            "cli",
            &ControlRequest::AssignStations {
                generation: 1,
                stations: vec!["IU.ANMO".to_string(), "GE.APE".to_string()],
            },
        )
        .expect("assign");
        assert!(assigned.ok);
        assert_eq!(assigned.visible_stations, vec!["GE.APE"]);

        let cleared = send_control_request(
            &sock_path,
            "cli",
            &ControlRequest::SetScope { rules: Vec::new() },
        )
        .expect("clear scope");
        assert!(cleared.ok);
        assert_eq!(cleared.visible_stations, vec!["GE.APE", "IU.ANMO"]);

        let _ = send_control_request(&sock_path, "cli", &ControlRequest::Shutdown);
    });

    while runtime.step_once().expect("step") {}
    client.join().expect("client");

    // Verify custom ScopeProvider override
    let ctx2 = PluginContext::load_with_root(root, "demo2").expect("load ctx2");
    let sock2 = ctx2.socket_path();
    let mut runtime2 = PluginRuntime::new(ctx2)
        .expect("runtime2")
        .with_scope_provider(Box::new(CustomGeOnlyScopeProvider));
    runtime2.bind().expect("bind2");

    let client2 = thread::spawn(move || {
        let resp = send_control_request(
            &sock2,
            "cli",
            &ControlRequest::SetScope {
                rules: vec!["custom:ge-only".to_string()],
            },
        )
        .expect("custom scope");
        assert!(resp.ok);
        assert_eq!(resp.visible_stations, vec!["GE.APE"]);
        let _ = send_control_request(&sock2, "cli", &ControlRequest::Shutdown);
    });

    while runtime2.step_once().expect("step2") {}
    client2.join().expect("client2");
}
