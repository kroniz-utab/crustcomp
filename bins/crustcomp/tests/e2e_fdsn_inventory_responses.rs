mod e2e_common;

use std::fs;
use std::os::unix::fs::symlink;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, SystemTime};

use crustcomp_sdk::config::{
    CrustRoot, ResolveRequest, StationId, resolve_config, resolve_station_tags_batch,
};
use crustcomp_sdk::inventory::{
    ChannelResponse, DirectInventory, DirectResponseInventory, INVENTORY_SCHEMA_VERSION,
    InventoryConfig, InventoryError, InventoryReader, MmapInventory, MmapResponseInventory,
    RESPONSE_CACHE_FILE_NAME, RESPONSE_INVENTORY_SCHEMA_VERSION, ResponseFilter,
    ResponseInventoryReader, RestrictedStatus, sync_inventory, sync_response_inventory,
};
use crustcomp_sdk::plugin::{PluginContext, PluginSdkError, ScopeFilter, ScopeRule, ScopedStation};
use e2e_common::{
    GLOBAL_SQLITE_SOURCE_TOML, GLOBAL_SYNC_RESPONSES_TRUE_TOML, fix_sc3ml_01, fix_seed_01,
    fix_seed_dangling_dict, fix_seed_malformed_stage, fix_stxml_01, fix_stxml_01_minimal,
    fix_stxml_dedup, run_cli,
};
use serde_json::Value;
use tempfile::TempDir;

fn init_temp_root() -> (TempDir, CrustRoot) {
    let tmp = TempDir::new().expect("create tempdir");
    let root_path = tmp.path().join("root");
    let init = run_cli(Some(&root_path), &["init"]);
    assert!(
        init.status.success(),
        "crustcomp init failed: {}",
        String::from_utf8_lossy(&init.stderr)
    );
    let crust_root = CrustRoot::from_path(&root_path).expect("crust root");
    (tmp, crust_root)
}

fn write_inv_file(root: &CrustRoot, name: &str, bytes: &[u8]) {
    fs::write(root.inventory_dir().join(name), bytes).expect("write inventory file");
}

fn cache_filenames(root: &CrustRoot) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(root.var_cache_dir())
        .expect("read var/cache")
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok())
        .collect();
    names.sort();
    names
}

fn assert_approx(actual: f64, expected: f64, label: &str) {
    let tol = (expected.abs() * 1e-6).max(1e-9);
    assert!(
        (actual - expected).abs() <= tol,
        "{label}: expected ~{expected}, got {actual}"
    );
}

fn assert_contains_filter<F: Fn(&ResponseFilter) -> bool>(
    resp: &ChannelResponse,
    pred: F,
    label: &str,
) {
    assert!(
        resp.stages
            .iter()
            .filter_map(|s| s.filter.as_ref())
            .any(pred),
        "expected {label} filter in response stages: {:?}",
        resp.stages
    );
}

/// Patch the little-endian `u32` schema version (`1` -> `99`) inside a minimal empty `rkyv` cache.
fn patch_empty_archive_schema_version_to_99(bytes: &mut [u8]) {
    let one = 1u32.to_le_bytes();
    let ninety_nine = 99u32.to_le_bytes();
    let mut patched = false;
    for chunk_start in (0..bytes.len().saturating_sub(3)).rev() {
        if chunk_start % 4 == 0 && bytes[chunk_start..chunk_start + 4] == one {
            bytes[chunk_start..chunk_start + 4].copy_from_slice(&ninety_nine);
            patched = true;
            break;
        }
    }
    assert!(
        patched,
        "failed to locate aligned schema_version=1 in empty archive"
    );
}

#[test]
fn t1_f07_01_default_sync_writes_only_inventory_rkyv() {
    let (_tmp, root) = init_temp_root();
    write_inv_file(&root, "stxml.xml", fix_stxml_01().as_bytes());

    let out = run_cli(Some(root.path()), &["inventory", "sync"]);
    assert!(
        out.status.success(),
        "default sync failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(cache_filenames(&root), vec!["inventory.rkyv"]);
    assert!(!root.var_cache_dir().join(RESPONSE_CACHE_FILE_NAME).exists());
}

#[test]
fn t1_f07_02_inventory_rkyv_schema_version_and_counts_unchanged() {
    let (_tmp, root) = init_temp_root();
    write_inv_file(&root, "stxml.xml", fix_stxml_01().as_bytes());
    sync_inventory(&root).expect("sync default inventory");

    let mmap = MmapInventory::open_root(&root).expect("open mmap");
    let direct = DirectInventory::load_root(&root).expect("load direct");
    assert_eq!(mmap.schema_version(), INVENTORY_SCHEMA_VERSION);
    assert_eq!(mmap.schema_version(), 1);
    assert_eq!(mmap.network_count(), direct.network_count());
    assert_eq!(mmap.station_count(), direct.station_count());
    assert_eq!(mmap.channel_count(), direct.channel_count());

    let mmap_chs = mmap.channels_for_station("IU", "ANMO");
    let direct_chs = direct.channels_for_station("IU", "ANMO");
    assert_eq!(mmap_chs, direct_chs);
    let bhz = mmap_chs.iter().find(|c| c.code == "BHZ").expect("BHZ");
    assert_approx(bhz.stage_gain, 3.31283e9, "ANMO.BHZ stage_gain");
    assert_eq!(bhz.gain_units, "M/S");
}

#[test]
fn t1_f07_03_inventory_rkyv_size_unaffected_by_response_cascades() {
    let (_tmp_min, root_min) = init_temp_root();
    write_inv_file(&root_min, "stxml.xml", fix_stxml_01_minimal().as_bytes());
    let rep_min = sync_inventory(&root_min).expect("sync minimal");

    let (_tmp_full, root_full) = init_temp_root();
    write_inv_file(&root_full, "stxml.xml", fix_stxml_01().as_bytes());
    let rep_full = sync_inventory(&root_full).expect("sync full");

    let len_min = fs::metadata(&rep_min.cache_path).expect("meta min").len();
    let len_full = fs::metadata(&rep_full.cache_path).expect("meta full").len();
    assert_eq!(len_min, len_full);
}

#[test]
fn t1_f07_04_mmap_and_direct_inventory_parity_with_rich_inputs() {
    let (_tmp, root) = init_temp_root();
    write_inv_file(&root, "01_stxml.xml", fix_stxml_01().as_bytes());
    write_inv_file(&root, "02_sc3ml.xml", fix_sc3ml_01().as_bytes());
    write_inv_file(&root, "03_seed.dataless", &fix_seed_01());
    sync_inventory(&root).expect("sync rich multi-format");

    let mmap = MmapInventory::open_root(&root).expect("mmap");
    let direct = DirectInventory::load_root(&root).expect("direct");
    assert_eq!(mmap.networks(), direct.networks());
    assert_eq!(mmap.stations(), direct.stations());
    for sta in direct.stations() {
        assert_eq!(
            mmap.find_station(sta.network, sta.code),
            direct.find_station(sta.network, sta.code)
        );
        assert_eq!(
            mmap.channels_for_station(sta.network, sta.code),
            direct.channels_for_station(sta.network, sta.code)
        );
    }
}

#[test]
fn t1_f07_05_existing_acquisition_plugin_context_loads_without_response_cache() {
    let (_tmp, root) = init_temp_root();
    write_inv_file(&root, "stxml.xml", fix_stxml_01().as_bytes());
    sync_inventory(&root).expect("sync");

    let ctx = PluginContext::load_with_root(root.clone(), "acq-plug").expect("load PluginContext");
    assert!(ctx.inventory().is_some());
    assert!(ctx.inventory_stats().mapped);
    assert_eq!(ctx.inventory_stats().networks, 2);
    assert!(
        ctx.open_response_inventory()
            .expect("open optional")
            .is_none()
    );
}

#[test]
fn t1_f08_01_stationxml_base_node_restricted_and_source_id() {
    let (_tmp, root) = init_temp_root();
    write_inv_file(&root, "stxml.xml", fix_stxml_01().as_bytes());
    sync_response_inventory(&root).expect("sync response inventory");

    let reader = MmapResponseInventory::open_root(&root).expect("open");
    let iu = reader
        .networks()
        .into_iter()
        .find(|n| n.code == "IU")
        .expect("IU");
    assert_eq!(iu.restricted_status, RestrictedStatus::Open);
    assert_eq!(iu.source_id.as_deref(), Some("FDSN:IU"));
    assert_eq!(iu.alternate_code.as_deref(), Some("GSN"));
    assert_eq!(iu.historical_code.as_deref(), Some("WWSSN"));
    assert!(iu.identifiers.iter().any(|id| id.contains("10.7914/SN/IU")));

    let anmo = reader.find_station("IU", "ANMO").expect("IU.ANMO");
    assert_eq!(anmo.restricted_status, RestrictedStatus::Open);
    let bhz = anmo.channels.iter().find(|c| c.code == "BHZ").expect("BHZ");
    assert_eq!(bhz.restricted_status, RestrictedStatus::Open);
    assert_eq!(bhz.source_id, "FDSN:IU_ANMO_00_B_H_Z");

    let priv_sta = reader.find_station("IU", "PRIV").expect("IU.PRIV");
    assert_eq!(priv_sta.restricted_status, RestrictedStatus::Closed);
    let ape = reader.find_station("GE", "APE").expect("GE.APE");
    assert_eq!(ape.restricted_status, RestrictedStatus::Partial);
}

#[test]
fn t1_f08_02_stationxml_comments_operators_equipment_and_site() {
    let (_tmp, root) = init_temp_root();
    write_inv_file(&root, "stxml.xml", fix_stxml_01().as_bytes());
    sync_response_inventory(&root).expect("sync response inventory");

    let reader = MmapResponseInventory::open_root(&root).expect("open");
    let iu = reader
        .networks()
        .into_iter()
        .find(|n| n.code == "IU")
        .expect("IU");
    assert_eq!(iu.operators.len(), 1);
    assert_eq!(iu.operators[0].agency, "USGS");
    assert_eq!(iu.operators[0].website.as_deref(), Some("https://usgs.gov"));
    assert!(!iu.operators[0].contacts.is_empty());
    assert_eq!(iu.comments.len(), 1);
    assert_eq!(iu.comments[0].id, Some(1));
    assert_eq!(iu.comments[0].subject.as_deref(), Some("NetworkNote"));
    assert_eq!(iu.comments[0].value, "Global seismograph network");

    let anmo = reader.find_station("IU", "ANMO").expect("ANMO");
    assert_eq!(anmo.site_name, "Albuquerque, New Mexico");
    assert_approx(anmo.water_level.expect("water_level"), 15.5, "water_level");
    assert_eq!(anmo.vault.as_deref(), Some("Borehole 100m"));
    assert_eq!(anmo.geology.as_deref(), Some("Granite"));
    assert_eq!(anmo.equipment.len(), 1);
    assert_eq!(anmo.equipment[0].resource_id.as_deref(), Some("Equip/V1"));
    assert_eq!(anmo.equipment[0].eq_type.as_deref(), Some("Vault"));
    assert_eq!(anmo.equipment[0].serial_number.as_deref(), Some("SN-1"));
}

#[test]
fn t1_f08_03_channel_sample_rate_ratio_clock_drift_and_sensitivity() {
    let (_tmp, root) = init_temp_root();
    write_inv_file(&root, "stxml.xml", fix_stxml_01().as_bytes());
    sync_response_inventory(&root).expect("sync response inventory");

    let reader = MmapResponseInventory::open_root(&root).expect("open");
    let chs = reader.channels_for_station("IU", "ANMO");
    let bhz = chs.iter().find(|c| c.code == "BHZ").expect("BHZ");
    assert_eq!(bhz.sample_rate_num, Some(20));
    assert_eq!(bhz.sample_rate_den, Some(1));
    assert_approx(bhz.clock_drift.expect("clock_drift"), 1e-4, "clock_drift");
    assert_approx(bhz.stage_gain, 3.31283e9, "stage_gain");
    assert_eq!(bhz.gain_frequency, Some(0.02));
    assert_eq!(bhz.gain_units, "M/S");
    assert_eq!(
        bhz.calibration_units.as_ref().map(|(u, _)| u.as_str()),
        Some("COUNT")
    );
    assert_eq!(
        bhz.data_logger.as_ref().and_then(|d| d.model.as_deref()),
        Some("Q330")
    );

    let resp = reader
        .channel_response(bhz.response_id.expect("response_id"))
        .expect("channel response");
    let sens = resp.sensitivity.expect("InstrumentSensitivity");
    assert_approx(sens.value, 3.31283e9, "sens.value");
    assert_approx(sens.frequency, 0.02, "sens.frequency");
    assert_eq!(sens.input_units, "M/S");
    assert_eq!(sens.output_units, "COUNTS");
}

#[test]
fn t1_f08_04_sc3ml_restricted_sensor_datalogger_and_source_id() {
    let (_tmp, root) = init_temp_root();
    write_inv_file(&root, "sc3ml.xml", fix_sc3ml_01().as_bytes());
    sync_response_inventory(&root).expect("sync sc3ml");

    let reader = MmapResponseInventory::open_root(&root).expect("open");
    let sc = reader
        .networks()
        .into_iter()
        .find(|n| n.code == "SC")
        .expect("SC");
    assert_eq!(sc.restricted_status, RestrictedStatus::Open);

    let ape = reader.find_station("SC", "APE").expect("SC.APE");
    assert_eq!(ape.restricted_status, RestrictedStatus::Closed);
    let hhz = ape.channels.iter().find(|c| c.code == "HHZ").expect("HHZ");
    assert_eq!(hhz.restricted_status, RestrictedStatus::Open);
    assert_eq!(hhz.source_id, "FDSN:SC_APE_00_H_H_Z");
    assert!(hhz.sensor_description.contains("STS-2"));
    assert_eq!(
        hhz.sensor.as_ref().and_then(|s| s.model.as_deref()),
        Some("STS-2")
    );
    assert_eq!(
        hhz.data_logger.as_ref().and_then(|d| d.model.as_deref()),
        Some("Q330")
    );
    assert_approx(hhz.clock_drift.expect("clock_drift"), 1e-4, "clock_drift");
}

#[test]
fn t1_f08_05_dataless_seed_comments_and_channel_metadata() {
    let (_tmp, root) = init_temp_root();
    write_inv_file(&root, "seed.dataless", &fix_seed_01());
    sync_response_inventory(&root).expect("sync seed");

    let reader = MmapResponseInventory::open_root(&root).expect("open");
    let seed1 = reader.find_station("XX", "SEED1").expect("XX.SEED1");
    assert_approx(seed1.latitude, 10.0, "SEED1 lat");
    assert_approx(seed1.longitude, 20.0, "SEED1 lon");
    assert_approx(seed1.elevation, 100.0, "SEED1 elev");
    assert!(
        seed1
            .comments
            .iter()
            .any(|c| c.value.contains("Calibration verified")),
        "expected station blockette 051 comment, got {:?}",
        seed1.comments
    );

    let bhz = seed1
        .channels
        .iter()
        .find(|c| c.code == "BHZ")
        .expect("BHZ");
    assert_eq!(bhz.sample_rate, 20.0);
    assert_eq!(bhz.source_id, "FDSN:XX_SEED1_00_B_H_Z");
    assert!(bhz.sensor_description.contains("STS-2"));
    assert!(
        bhz.comments
            .iter()
            .any(|c| c.value.contains("Channel verified")),
        "expected channel blockette 059 comment, got {:?}",
        bhz.comments
    );
}

#[test]
fn t1_f09_01_stationxml_all_five_filter_types_parsed_and_mapped() {
    let (_tmp, root) = init_temp_root();
    write_inv_file(&root, "stxml.xml", fix_stxml_01().as_bytes());
    sync_response_inventory(&root).expect("sync");

    let reader = MmapResponseInventory::open_root(&root).expect("open");
    let chs = reader.channels_for_station("IU", "ANMO");

    let bhz = chs.iter().find(|c| c.code == "BHZ").expect("BHZ");
    let bhz_resp = reader
        .channel_response(bhz.response_id.expect("bhz resp"))
        .expect("bhz response");
    assert_eq!(bhz_resp.stages.len(), 3);
    assert!(bhz_resp.sensitivity.is_some());
    assert!(matches!(
        bhz_resp.stages[0].filter,
        Some(ResponseFilter::PolesZeros { .. })
    ));
    assert!(matches!(
        bhz_resp.stages[1].filter,
        Some(ResponseFilter::Coefficients { .. })
    ));
    assert!(bhz_resp.stages[1].decimation.is_some());
    assert!(matches!(
        bhz_resp.stages[2].filter,
        Some(ResponseFilter::Fir { .. })
    ));
    assert!(bhz_resp.stages[2].decimation.is_some());

    let ldo = chs.iter().find(|c| c.code == "LDO").expect("LDO");
    let ldo_resp = reader
        .channel_response(ldo.response_id.expect("ldo resp"))
        .expect("ldo response");
    assert!(ldo_resp.polynomial.is_some());
    assert!(matches!(
        ldo_resp.stages[0].filter,
        Some(ResponseFilter::Polynomial(_))
    ));

    let lhz = chs.iter().find(|c| c.code == "LHZ").expect("LHZ");
    let lhz_resp = reader
        .channel_response(lhz.response_id.expect("lhz resp"))
        .expect("lhz response");
    assert!(matches!(
        lhz_resp.stages[0].filter,
        Some(ResponseFilter::ResponseList { .. })
    ));
}

#[test]
fn t1_f09_02_sc3ml_response_references_compiled_to_stages() {
    let (_tmp, root) = init_temp_root();
    write_inv_file(&root, "sc3ml.xml", fix_sc3ml_01().as_bytes());
    sync_response_inventory(&root).expect("sync");

    let reader = MmapResponseInventory::open_root(&root).expect("open");
    let chs = reader.channels_for_station("SC", "APE");

    let hhz = chs.iter().find(|c| c.code == "HHZ").expect("HHZ");
    let hhz_resp = reader
        .channel_response(hhz.response_id.expect("hhz id"))
        .expect("hhz resp");
    assert_contains_filter(
        &hhz_resp,
        |f| matches!(f, ResponseFilter::PolesZeros { .. }),
        "PolesZeros",
    );
    assert_contains_filter(
        &hhz_resp,
        |f| matches!(f, ResponseFilter::Fir { .. }),
        "Fir",
    );
    assert_contains_filter(
        &hhz_resp,
        |f| matches!(f, ResponseFilter::Coefficients { .. }),
        "Coefficients(IIR)",
    );

    let ldo = chs.iter().find(|c| c.code == "LDO").expect("LDO");
    let ldo_resp = reader
        .channel_response(ldo.response_id.expect("ldo id"))
        .expect("ldo resp");
    assert!(ldo_resp.polynomial.is_some());
    assert_contains_filter(
        &ldo_resp,
        |f| matches!(f, ResponseFilter::Polynomial(_)),
        "Polynomial",
    );

    let bhz = chs.iter().find(|c| c.code == "BHZ").expect("BHZ");
    let bhz_resp = reader
        .channel_response(bhz.response_id.expect("bhz id"))
        .expect("bhz resp");
    assert_contains_filter(
        &bhz_resp,
        |f| matches!(f, ResponseFilter::ResponseList { .. }),
        "ResponseList(FAP)",
    );
}

#[test]
fn t1_f09_03_dataless_seed_response_blockettes_and_dict_refs() {
    let (_tmp, root) = init_temp_root();
    write_inv_file(&root, "seed.dataless", &fix_seed_01());
    sync_response_inventory(&root).expect("sync");

    let reader = MmapResponseInventory::open_root(&root).expect("open");
    let chs = reader.channels_for_station("XX", "SEED1");

    let bhz = chs.iter().find(|c| c.code == "BHZ").expect("BHZ");
    let bhz_resp = reader
        .channel_response(bhz.response_id.expect("bhz id"))
        .expect("bhz resp");
    assert!(bhz_resp.sensitivity.is_some());
    assert!(bhz_resp.stages.len() >= 3);
    assert_contains_filter(
        &bhz_resp,
        |f| matches!(f, ResponseFilter::PolesZeros { .. }),
        "inline 053",
    );
    assert_contains_filter(
        &bhz_resp,
        |f| matches!(f, ResponseFilter::Fir { .. }),
        "inline 061",
    );

    let bhn = chs.iter().find(|c| c.code == "BHN").expect("BHN");
    let bhn_resp = reader
        .channel_response(bhn.response_id.expect("bhn id"))
        .expect("bhn resp");
    assert!(bhn_resp.sensitivity.is_some());
    assert_eq!(bhn_resp.stages.len(), 4);
    assert_contains_filter(
        &bhn_resp,
        |f| matches!(f, ResponseFilter::PolesZeros { .. }),
        "dict 043",
    );
    assert_contains_filter(
        &bhn_resp,
        |f| matches!(f, ResponseFilter::Coefficients { .. }),
        "dict 044",
    );
    assert_contains_filter(
        &bhn_resp,
        |f| matches!(f, ResponseFilter::ResponseList { .. }),
        "dict 045",
    );
    assert_contains_filter(
        &bhn_resp,
        |f| matches!(f, ResponseFilter::Fir { .. }),
        "dict 041",
    );

    let ldo = chs.iter().find(|c| c.code == "LDO").expect("LDO");
    let ldo_resp = reader
        .channel_response(ldo.response_id.expect("ldo id"))
        .expect("ldo resp");
    assert!(ldo_resp.polynomial.is_some());
    assert_contains_filter(
        &ldo_resp,
        |f| matches!(f, ResponseFilter::Polynomial(_)),
        "inline 062",
    );
}

#[test]
fn t1_f09_04_response_pool_deduplicates_identical_responses() {
    let (_tmp, root) = init_temp_root();
    write_inv_file(&root, "dedup.xml", fix_stxml_dedup(20, 2).as_bytes());
    let direct = DirectResponseInventory::load_root(&root).expect("load direct");
    assert_eq!(direct.channel_count(), 20);
    assert_eq!(direct.response_count(), 2);
    assert_eq!(direct.snapshot().responses.len(), 2);

    let chs = direct.stations()[0].channels.clone();
    assert!(
        chs.iter()
            .all(|c| matches!(c.response_id, Some(0) | Some(1)))
    );
}

#[test]
fn t1_f09_05_mmap_and_direct_response_inventory_exact_parity() {
    let (_tmp, root) = init_temp_root();
    write_inv_file(&root, "01_stxml.xml", fix_stxml_01().as_bytes());
    write_inv_file(&root, "02_sc3ml.xml", fix_sc3ml_01().as_bytes());
    write_inv_file(&root, "03_seed.dataless", &fix_seed_01());
    sync_response_inventory(&root).expect("sync");

    let mmap = MmapResponseInventory::open_root(&root).expect("mmap");
    let direct = DirectResponseInventory::load_root(&root).expect("direct");
    assert_eq!(mmap.schema_version(), direct.schema_version());
    assert_eq!(mmap.source(), direct.source());
    assert_eq!(mmap.network_count(), direct.network_count());
    assert_eq!(mmap.station_count(), direct.station_count());
    assert_eq!(mmap.channel_count(), direct.channel_count());
    assert_eq!(mmap.response_count(), direct.response_count());
    assert_eq!(mmap.networks(), direct.networks());
    assert_eq!(mmap.stations(), direct.stations());
    for id in 0..u32::try_from(mmap.response_count()).expect("u32 count") {
        assert_eq!(mmap.channel_response(id), direct.channel_response(id));
    }
}

#[test]
fn t1_f10_01_cli_sync_with_responses_writes_both_caches() {
    let (_tmp, root) = init_temp_root();
    write_inv_file(&root, "stxml.xml", fix_stxml_01().as_bytes());
    let out = run_cli(
        Some(root.path()),
        &["inventory", "sync", "--with-responses"],
    );
    assert!(
        out.status.success(),
        "sync --with-responses failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        cache_filenames(&root),
        vec!["inventory-responses.rkyv", "inventory.rkyv"]
    );
    assert!(MmapInventory::open_root(&root).is_ok());
    assert!(MmapResponseInventory::open_root(&root).is_ok());
}

#[test]
fn t1_f10_02_config_sync_responses_true_triggers_secondary_cache() {
    let (_tmp, root) = init_temp_root();
    fs::write(root.global_config_path(), GLOBAL_SYNC_RESPONSES_TRUE_TOML)
        .expect("write global.toml");
    write_inv_file(&root, "stxml.xml", fix_stxml_01().as_bytes());

    let cfg = InventoryConfig::load_from_root(&root).expect("load config");
    assert!(cfg.sync_responses);

    let out = run_cli(Some(root.path()), &["inventory", "sync"]);
    assert!(
        out.status.success(),
        "sync failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        cache_filenames(&root),
        vec!["inventory-responses.rkyv", "inventory.rkyv"]
    );
}

#[test]
fn t1_f10_03_cli_inventory_list_with_responses_shows_metadata() {
    let (_tmp, root) = init_temp_root();
    write_inv_file(&root, "stxml.xml", fix_stxml_01().as_bytes());
    assert!(
        run_cli(
            Some(root.path()),
            &["inventory", "sync", "--with-responses"]
        )
        .status
        .success()
    );

    let text_out = run_cli(
        Some(root.path()),
        &["inventory", "list", "--with-responses"],
    );
    assert!(text_out.status.success());
    let text = String::from_utf8_lossy(&text_out.stdout);
    assert!(text.contains("FDSN:IU_ANMO_00_B_H_Z"));
    assert!(text.contains("closed"));
    assert!(text.contains("partial"));

    let json_out = run_cli(
        Some(root.path()),
        &["inventory", "list", "--with-responses", "--json"],
    );
    assert!(json_out.status.success());
    let parsed: Value = serde_json::from_slice(&json_out.stdout).expect("valid JSON");
    assert_eq!(parsed["with_responses"], true);
    assert!(
        parsed["stations"]
            .as_array()
            .is_some_and(|stations| !stations.is_empty())
    );
    let dumped = serde_json::to_string(&parsed).expect("reserialize");
    assert!(dumped.contains("FDSN:IU_ANMO_00_B_H_Z"));
    assert!(dumped.contains("0.02"));
    assert!(dumped.contains("\"response_stage_count\":3"));
    assert!(dumped.contains("\"restricted_status\":\"closed\""));
}

#[test]
fn t1_f10_04_plugin_context_open_response_inventory_returns_some() {
    let (_tmp, root) = init_temp_root();
    write_inv_file(&root, "stxml.xml", fix_stxml_01().as_bytes());
    assert!(
        run_cli(
            Some(root.path()),
            &["inventory", "sync", "--with-responses"]
        )
        .status
        .success()
    );

    let ctx = PluginContext::load_with_root(root.clone(), "fdsn").expect("load ctx");
    let resp_inv = ctx
        .open_response_inventory()
        .expect("open")
        .expect("response cache present");
    assert_eq!(resp_inv.schema_version(), RESPONSE_INVENTORY_SCHEMA_VERSION);
    let anmo = resp_inv.find_station("IU", "ANMO").expect("ANMO");
    let bhz = anmo.channels.iter().find(|c| c.code == "BHZ").expect("BHZ");
    let resp = resp_inv
        .channel_response(bhz.response_id.expect("id"))
        .expect("resp");
    assert_eq!(resp.stages.len(), 3);
    assert_eq!(
        resp_inv
            .find_station("IU", "PRIV")
            .expect("PRIV")
            .restricted_status,
        RestrictedStatus::Closed
    );
}

#[test]
fn t1_f10_05_sync_response_inventory_atomic_update_preserves_on_error() {
    let (_tmp, root) = init_temp_root();
    write_inv_file(&root, "stxml.xml", fix_stxml_01().as_bytes());
    sync_response_inventory(&root).expect("initial sync");
    let before = fs::read(root.var_cache_dir().join(RESPONSE_CACHE_FILE_NAME)).expect("read");

    write_inv_file(&root, "broken.xml", b"<FDSNStationXML><unclosed");
    let err = sync_response_inventory(&root).expect_err("malformed xml must fail");
    assert!(matches!(err, InventoryError::Parse { .. }), "got {err:?}");

    let after = fs::read(root.var_cache_dir().join(RESPONSE_CACHE_FILE_NAME)).expect("read");
    assert_eq!(before, after);
    assert!(MmapResponseInventory::open_root(&root).is_ok());
}

#[test]
fn t2_f07_01_inventory_rkyv_wrong_schema_version() {
    let (_tmp, root) = init_temp_root();
    let report = sync_inventory(&root).expect("sync empty inventory");
    let mut bytes = fs::read(&report.cache_path).expect("read inventory.rkyv");
    patch_empty_archive_schema_version_to_99(&mut bytes);
    fs::write(&report.cache_path, bytes).expect("write patched inventory.rkyv");

    let err = match MmapInventory::open_root(&root) {
        Ok(_) => panic!("wrong schema_version must fail"),
        Err(err) => err,
    };
    assert!(
        matches!(err, InventoryError::CacheValidation { .. }),
        "{err:?}"
    );
    assert!(err.to_string().contains("99"));
}

#[test]
fn t2_f07_02_empty_inventory_dir_sync() {
    let (_tmp, root) = init_temp_root();
    let out = run_cli(Some(root.path()), &["inventory", "sync"]);
    assert!(out.status.success());
    assert_eq!(cache_filenames(&root), vec!["inventory.rkyv"]);

    let mmap = MmapInventory::open_root(&root).expect("open empty");
    assert_eq!(mmap.network_count(), 0);
    assert_eq!(mmap.station_count(), 0);
    assert_eq!(mmap.channel_count(), 0);
}

#[test]
fn t2_f07_03_dotfiles_and_dangling_symlinks_ignored() {
    let (_tmp, root) = init_temp_root();
    write_inv_file(&root, "stxml.xml", fix_stxml_01().as_bytes());
    write_inv_file(&root, ".hidden.xml", b"<broken");
    fs::create_dir_all(root.inventory_dir().join(".git")).expect("mkdir .git");
    fs::write(root.inventory_dir().join(".git/foo.xml"), b"<broken").expect("write .git file");
    symlink(
        "/nonexistent/target.xml",
        root.inventory_dir().join("dangling.xml"),
    )
    .expect("dangling symlink");

    let out = run_cli(Some(root.path()), &["inventory", "sync"]);
    assert!(
        out.status.success(),
        "sync must ignore dotfiles and dangling symlinks: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let mmap = MmapInventory::open_root(&root).expect("open");
    assert_eq!(mmap.network_count(), 2);
}

#[test]
fn t2_f07_04_inventory_source_not_files_guard() {
    let (_tmp, root) = init_temp_root();
    fs::write(root.global_config_path(), GLOBAL_SQLITE_SOURCE_TOML).expect("write sqlite config");
    write_inv_file(&root, "stxml.xml", fix_stxml_01().as_bytes());

    let cli_out = run_cli(Some(root.path()), &["inventory", "sync"]);
    assert!(!cli_out.status.success());
    assert!(cache_filenames(&root).is_empty());

    assert!(matches!(
        sync_inventory(&root),
        Err(InventoryError::UnsupportedSource { .. })
    ));
    assert!(matches!(
        sync_response_inventory(&root),
        Err(InventoryError::UnsupportedSource { .. })
    ));
}

#[test]
fn t2_f07_05_inventory_rkyv_footprint_invariant_on_500_tap_fir() {
    let (_tmp_base, root_base) = init_temp_root();
    write_inv_file(&root_base, "stxml.xml", fix_stxml_01_minimal().as_bytes());
    let base_rep = sync_inventory(&root_base).expect("sync baseline");

    let mut taps = String::new();
    for i in 1..=500 {
        taps.push_str(&format!(
            "<NumeratorCoefficient i=\"{i}\">0.002</NumeratorCoefficient>"
        ));
    }
    let mut comments = String::new();
    for i in 1..=20 {
        comments.push_str(&format!(
            "<Comment id=\"{i}\"><Value>Extra comment payload #{i} padding text</Value></Comment>"
        ));
    }
    let heavy_final = fix_stxml_01_minimal()
        .replacen(
            "</InstrumentSensitivity>",
            &format!(
                "</InstrumentSensitivity><Stage number=\"1\"><FIR><InputUnits><Name>M/S</Name></InputUnits><OutputUnits><Name>COUNTS</Name></OutputUnits><Symmetry>NONE</Symmetry>{taps}</FIR><StageGain><Value>1.0</Value><Frequency>0.02</Frequency></StageGain></Stage>"
            ),
            1,
        )
        .replacen(
            "<Channel code=\"BHZ\"",
            &format!("{comments}<Channel code=\"BHZ\""),
            1,
        );

    let (_tmp_heavy, root_heavy) = init_temp_root();
    write_inv_file(&root_heavy, "stxml.xml", heavy_final.as_bytes());
    let heavy_rep = sync_inventory(&root_heavy).expect("sync 500-tap");

    assert_eq!(
        fs::metadata(&base_rep.cache_path).expect("meta base").len(),
        fs::metadata(&heavy_rep.cache_path)
            .expect("meta heavy")
            .len()
    );
}

#[test]
fn t2_f08_01_restricted_status_parse_missing_case_unknown() {
    assert_eq!(RestrictedStatus::parse(""), RestrictedStatus::Open);
    assert_eq!(RestrictedStatus::parse("open"), RestrictedStatus::Open);
    assert_eq!(RestrictedStatus::parse("CLOSED"), RestrictedStatus::Closed);
    assert_eq!(
        RestrictedStatus::parse("  Partial "),
        RestrictedStatus::Partial
    );
    assert_eq!(RestrictedStatus::parse("unknown"), RestrictedStatus::Open);
}

#[test]
fn t2_f08_02_restricted_status_merge_9_cell_truth_table() {
    use RestrictedStatus::{Closed, Open, Partial};
    let expected = [
        (Open, Open, Open),
        (Open, Closed, Partial),
        (Open, Partial, Partial),
        (Closed, Open, Partial),
        (Closed, Closed, Closed),
        (Closed, Partial, Partial),
        (Partial, Open, Partial),
        (Partial, Closed, Partial),
        (Partial, Partial, Partial),
    ];
    for (a, b, exp) in expected {
        assert_eq!(a.merge(b), exp, "merge({a:?}, {b:?})");
    }
}

#[test]
fn t2_f08_03_seed_sentinel_end_dates() {
    let (_tmp, root) = init_temp_root();
    write_inv_file(&root, "seed.dataless", &fix_seed_01());
    sync_response_inventory(&root).expect("sync seed");

    let reader = MmapResponseInventory::open_root(&root).expect("open");
    assert_eq!(reader.find_station("XX", "SEED1").expect("SEED1").end, None);
    assert_eq!(reader.find_station("XX", "SEED2").expect("SEED2").end, None);
    assert!(
        reader
            .find_station("XX", "SEED3")
            .expect("SEED3")
            .end
            .as_deref()
            .is_some_and(|s| s.starts_with("2038-01-19T03:14:06"))
    );
    assert!(
        reader
            .find_station("XX", "SEED4")
            .expect("SEED4")
            .end
            .as_deref()
            .is_some_and(|s| s.starts_with("2499-12-31T23:59:59"))
    );
}

#[test]
fn t2_f08_04_sc3ml_restricted_boolean_and_omitted_attribute() {
    let (_tmp, root) = init_temp_root();
    write_inv_file(&root, "sc3ml.xml", fix_sc3ml_01().as_bytes());
    sync_response_inventory(&root).expect("sync");

    let reader = MmapResponseInventory::open_root(&root).expect("open");
    assert_eq!(
        reader
            .find_station("SC", "APE")
            .expect("APE")
            .restricted_status,
        RestrictedStatus::Closed
    );
    assert_eq!(
        reader
            .find_station("SC", "OPEN")
            .expect("OPEN")
            .restricted_status,
        RestrictedStatus::Open
    );
    assert_eq!(
        reader
            .find_station("SC", "DFLT")
            .expect("DFLT")
            .restricted_status,
        RestrictedStatus::Open
    );
}

#[test]
fn t2_f08_05_channel_coordinate_inheritance_from_parent_station() {
    let (_tmp, root) = init_temp_root();
    write_inv_file(&root, "stxml.xml", fix_stxml_01().as_bytes());
    sync_response_inventory(&root).expect("sync");

    let reader = MmapResponseInventory::open_root(&root).expect("open");
    let chs = reader.channels_for_station("IU", "ANMO");
    let bhe = chs.iter().find(|c| c.code == "BHE").expect("BHE");
    assert_approx(bhe.latitude, 34.94591, "inherited lat");
    assert_approx(bhe.longitude, -106.4572, "inherited lon");
    assert_approx(bhe.elevation, 1820.0, "inherited elev");
}

#[test]
fn t2_f09_01_polynomial_stage_without_stage_gain() {
    let (_tmp, root) = init_temp_root();
    write_inv_file(&root, "stxml.xml", fix_stxml_01().as_bytes());
    sync_response_inventory(&root).expect("sync");

    let reader = MmapResponseInventory::open_root(&root).expect("open");
    let chs = reader.channels_for_station("IU", "ANMO");
    let ldo = chs.iter().find(|c| c.code == "LDO").expect("LDO");
    let resp = reader
        .channel_response(ldo.response_id.expect("id"))
        .expect("resp");
    assert_eq!(resp.stages[0].stage_gain, None);
    assert!(matches!(
        resp.stages[0].filter,
        Some(ResponseFilter::Polynomial(_))
    ));
}

#[test]
fn t2_f09_02_corrupt_inventory_responses_rkyv_variants() {
    let (_tmp, root) = init_temp_root();
    let rep = sync_response_inventory(&root).expect("sync empty response cache");
    sync_inventory(&root).expect("sync light inventory");
    let valid_bytes = fs::read(&rep.cache_path).expect("read empty response cache");

    fs::write(&rep.cache_path, b"").expect("write empty");
    assert!(matches!(
        MmapResponseInventory::open_root(&root),
        Err(InventoryError::CacheValidation { .. })
    ));
    assert!(MmapInventory::open_root(&root).is_ok());

    fs::write(&rep.cache_path, &valid_bytes[..valid_bytes.len() / 2]).expect("write truncated");
    assert!(matches!(
        MmapResponseInventory::open_root(&root),
        Err(InventoryError::CacheValidation { .. })
    ));
    assert!(MmapInventory::open_root(&root).is_ok());

    let mut flipped = valid_bytes.clone();
    let mid = flipped.len() / 2;
    flipped[mid] ^= 0xFF;
    fs::write(&rep.cache_path, &flipped).expect("write flipped");
    assert!(matches!(
        MmapResponseInventory::open_root(&root),
        Err(InventoryError::CacheValidation { .. })
    ));
    assert!(MmapInventory::open_root(&root).is_ok());

    let mut wrong_ver = valid_bytes;
    patch_empty_archive_schema_version_to_99(&mut wrong_ver);
    fs::write(&rep.cache_path, &wrong_ver).expect("write wrong version");
    assert!(matches!(
        MmapResponseInventory::open_root(&root),
        Err(InventoryError::CacheValidation { .. })
    ));
    assert!(MmapInventory::open_root(&root).is_ok());
}

#[test]
fn t2_f09_03_duplicate_channel_epoch_open_closed_merge() {
    let (_tmp, root) = init_temp_root();
    let open_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<FDSNStationXML xmlns="http://www.fdsn.org/xml/station/1" schemaVersion="1.2">
  <Source>T1</Source><Created>2026-01-01T00:00:00Z</Created>
  <Network code="IU" startDate="2000-01-01T00:00:00Z" restrictedStatus="open">
    <Station code="ANMO" startDate="2008-06-30T20:00:00Z" restrictedStatus="open">
      <Latitude>34.9</Latitude><Longitude>-106.4</Longitude><Elevation>1820.0</Elevation>
      <Site><Name>ANMO</Name></Site>
      <Channel code="BHZ" locationCode="00" startDate="2008-06-30T20:00:00Z" restrictedStatus="open">
        <SampleRate>20.0</SampleRate>
      </Channel>
    </Station>
  </Network>
</FDSNStationXML>"#;
    let closed_xml = open_xml.replace("restrictedStatus=\"open\"", "restrictedStatus=\"closed\"");
    write_inv_file(&root, "01_open.xml", open_xml.as_bytes());
    write_inv_file(&root, "02_closed.xml", closed_xml.as_bytes());

    sync_response_inventory(&root).expect("sync");
    let reader = MmapResponseInventory::open_root(&root).expect("open");
    let chs = reader.channels_for_station("IU", "ANMO");
    let bhz = chs.iter().find(|c| c.code == "BHZ").expect("BHZ");
    assert_eq!(bhz.restricted_status, RestrictedStatus::Partial);
}

#[test]
fn t2_f09_04_1000_channels_deduplicated_to_5_responses() {
    let (_tmp, root) = init_temp_root();
    write_inv_file(&root, "dedup.xml", fix_stxml_dedup(1000, 5).as_bytes());
    let rep = sync_response_inventory(&root).expect("sync 1000ch");
    assert_eq!(rep.channels, 1000);
    assert_eq!(rep.unique_responses, 5);

    let reader = MmapResponseInventory::open_root(&root).expect("open");
    assert_eq!(reader.channel_count(), 1000);
    assert_eq!(reader.response_count(), 5);
}

#[test]
fn t2_f09_05_seed_dangling_dict_and_malformed_stage() {
    let (_tmp, root) = init_temp_root();
    write_inv_file(&root, "00_valid.xml", fix_stxml_01().as_bytes());
    sync_response_inventory(&root).expect("initial valid sync");
    let valid_before =
        fs::read(root.var_cache_dir().join(RESPONSE_CACHE_FILE_NAME)).expect("read valid");

    write_inv_file(&root, "01_dangling.dataless", &fix_seed_dangling_dict());
    let err_dangling = sync_response_inventory(&root).expect_err("dangling key must fail");
    assert!(
        matches!(err_dangling, InventoryError::Parse { .. })
            && err_dangling.to_string().contains("9999"),
        "expected Parse mentioning 9999, got {err_dangling:?}"
    );
    assert_eq!(
        fs::read(root.var_cache_dir().join(RESPONSE_CACHE_FILE_NAME)).expect("read after"),
        valid_before
    );

    fs::remove_file(root.inventory_dir().join("01_dangling.dataless")).expect("rm");
    write_inv_file(&root, "02_badstage.dataless", &fix_seed_malformed_stage());
    let err_stage = sync_response_inventory(&root).expect_err("malformed stage must fail");
    assert!(
        matches!(err_stage, InventoryError::Parse { .. }),
        "{err_stage:?}"
    );
}

#[test]
fn t2_f10_01_open_response_inventory_when_cache_absent() {
    let (_tmp, root) = init_temp_root();
    write_inv_file(&root, "stxml.xml", fix_stxml_01().as_bytes());
    sync_inventory(&root).expect("sync light only");

    let ctx = PluginContext::load_with_root(root.clone(), "plug").expect("load");
    assert!(ctx.open_response_inventory().expect("ok").is_none());
}

#[test]
fn t2_f10_02_open_response_inventory_when_cache_corrupt() {
    let (_tmp, root) = init_temp_root();
    write_inv_file(&root, "stxml.xml", fix_stxml_01().as_bytes());
    sync_inventory(&root).expect("sync light");
    let rep = sync_response_inventory(&root).expect("sync resp");

    let mut bytes = fs::read(&rep.cache_path).expect("read");
    let mid = bytes.len() / 2;
    bytes[mid] ^= 0xFF;
    fs::write(&rep.cache_path, bytes).expect("write corrupt");

    let ctx = PluginContext::load_with_root(root.clone(), "plug").expect("load succeeds");
    assert!(matches!(
        ctx.open_response_inventory(),
        Err(PluginSdkError::Inventory(
            InventoryError::CacheValidation { .. }
        ))
    ));
}

#[test]
fn t2_f10_03_default_sync_after_with_responses() {
    let (_tmp, root) = init_temp_root();
    write_inv_file(&root, "stxml.xml", fix_stxml_01().as_bytes());
    sync_inventory(&root).expect("sync");
    let rep = sync_response_inventory(&root).expect("sync resp");
    let resp_before = fs::read(&rep.cache_path).expect("read resp");

    let extra = fix_stxml_01_minimal().replacen("code=\"ANMO\"", "code=\"COLA\"", 1);
    write_inv_file(&root, "extra.xml", extra.as_bytes());
    assert!(
        run_cli(Some(root.path()), &["inventory", "sync"])
            .status
            .success()
    );

    let light = MmapInventory::open_root(&root).expect("open light");
    assert!(light.find_station("IU", "COLA").is_some());
    assert_eq!(fs::read(&rep.cache_path).expect("read resp"), resp_before);
}

#[test]
fn t2_f10_04_inventory_list_with_responses_rkyv_vs_direct_without_cache() {
    let (_tmp, root) = init_temp_root();
    write_inv_file(&root, "stxml.xml", fix_stxml_01().as_bytes());
    sync_inventory(&root).expect("light sync only");

    let rkyv_err = run_cli(
        Some(root.path()),
        &[
            "inventory",
            "list",
            "--with-responses",
            "--read-mode",
            "rkyv",
        ],
    );
    assert!(!rkyv_err.status.success());
    let stderr = String::from_utf8_lossy(&rkyv_err.stderr);
    assert!(stderr.contains("--with-responses"), "got stderr: {stderr}");

    let direct_ok = run_cli(
        Some(root.path()),
        &[
            "inventory",
            "list",
            "--with-responses",
            "--read-mode",
            "direct",
        ],
    );
    assert!(
        direct_ok.status.success(),
        "direct mode failed: {}",
        String::from_utf8_lossy(&direct_ok.stderr)
    );
    assert!(String::from_utf8_lossy(&direct_ok.stdout).contains("IU.ANMO"));
}

#[test]
fn t2_f10_05_plugin_context_reload_refreshes_response_cache() {
    let (_tmp, root) = init_temp_root();
    write_inv_file(&root, "stxml.xml", fix_stxml_01().as_bytes());
    sync_inventory(&root).expect("sync");
    sync_response_inventory(&root).expect("sync resp");

    let mut ctx = PluginContext::load_with_root(root.clone(), "fdsn").expect("load");
    assert!(
        ctx.open_response_inventory()
            .expect("open")
            .expect("some")
            .find_station("IU", "COLA")
            .is_none()
    );

    let cola = fix_stxml_01().replacen("code=\"ANMO\"", "code=\"COLA\"", 1);
    write_inv_file(&root, "cola.xml", cola.as_bytes());
    sync_inventory(&root).expect("resync");
    sync_response_inventory(&root).expect("resync resp");

    ctx.reload().expect("reload");
    let reloaded = ctx.open_response_inventory().expect("open").expect("some");
    assert!(reloaded.find_station("IU", "COLA").is_some());
}

#[test]
fn t3_04_multi_format_merge_both_caches() {
    let (_tmp, root) = init_temp_root();
    write_inv_file(&root, "01.xml", fix_stxml_01().as_bytes());
    write_inv_file(&root, "02.xml", fix_sc3ml_01().as_bytes());
    write_inv_file(&root, "03.dataless", &fix_seed_01());

    assert!(
        run_cli(
            Some(root.path()),
            &["inventory", "sync", "--with-responses"]
        )
        .status
        .success()
    );
    let light = MmapInventory::open_root(&root).expect("light");
    let rich = MmapResponseInventory::open_root(&root).expect("rich");
    assert_eq!(light.schema_version(), 1);
    assert_eq!(rich.schema_version(), 1);
    assert_eq!(light.network_count(), rich.network_count());
    assert_eq!(light.station_count(), rich.station_count());
    assert!(rich.find_station("IU", "ANMO").is_some());
    assert!(rich.find_station("SC", "APE").is_some());
    assert!(rich.find_station("XX", "SEED1").is_some());
}

#[test]
fn t3_05_direct_vs_mmap_response_inventory_parity_via_sdk() {
    let (_tmp, root) = init_temp_root();
    write_inv_file(&root, "01.xml", fix_stxml_01().as_bytes());
    write_inv_file(&root, "02.xml", fix_sc3ml_01().as_bytes());
    assert!(
        run_cli(
            Some(root.path()),
            &["inventory", "sync", "--with-responses"]
        )
        .status
        .success()
    );

    let ctx = PluginContext::load_with_root(root.clone(), "fdsn").expect("load");
    let mmap = ctx.open_response_inventory().expect("open").expect("some");
    let direct = DirectResponseInventory::load_root(&root).expect("direct");
    assert_eq!(mmap.networks(), direct.networks());
    for id in 0..u32::try_from(mmap.response_count()).expect("u32") {
        assert_eq!(mmap.channel_response(id), direct.channel_response(id));
    }
}

#[test]
fn t3_06_config_sync_responses_true_with_reload() {
    let (_tmp, root) = init_temp_root();
    fs::write(root.global_config_path(), GLOBAL_SYNC_RESPONSES_TRUE_TOML).expect("write global");
    write_inv_file(&root, "01.xml", fix_stxml_01().as_bytes());
    assert!(
        run_cli(Some(root.path()), &["inventory", "sync"])
            .status
            .success()
    );

    let mut ctx = PluginContext::load_with_root(root.clone(), "fdsn").expect("load");
    let v1 = ctx.open_response_inventory().expect("open").expect("some");
    assert!(v1.find_station("IU", "COLA").is_none());

    let cola = fix_stxml_01().replacen("code=\"ANMO\"", "code=\"COLA\"", 1);
    write_inv_file(&root, "02.xml", cola.as_bytes());
    assert!(
        run_cli(Some(root.path()), &["inventory", "sync"])
            .status
            .success()
    );

    ctx.reload().expect("reload");
    let v2 = ctx.open_response_inventory().expect("open").expect("some");
    assert!(v2.find_station("IU", "COLA").is_some());
}

#[test]
fn t3_12_atomic_rollback_across_both_caches_on_parse_failure() {
    let (_tmp, root) = init_temp_root();
    write_inv_file(&root, "01.xml", fix_stxml_01().as_bytes());
    assert!(
        run_cli(
            Some(root.path()),
            &["inventory", "sync", "--with-responses"]
        )
        .status
        .success()
    );
    let light_before = fs::read(root.var_cache_dir().join("inventory.rkyv")).expect("read");
    let resp_before = fs::read(root.var_cache_dir().join(RESPONSE_CACHE_FILE_NAME)).expect("read");

    write_inv_file(&root, "02_bad.xml", b"<FDSNStationXML><bad");
    let out = run_cli(
        Some(root.path()),
        &["inventory", "sync", "--with-responses"],
    );
    assert!(!out.status.success());

    assert_eq!(
        fs::read(root.var_cache_dir().join("inventory.rkyv")).expect("read"),
        light_before
    );
    assert_eq!(
        fs::read(root.var_cache_dir().join(RESPONSE_CACHE_FILE_NAME)).expect("read"),
        resp_before
    );
    assert!(MmapInventory::open_root(&root).is_ok());
    assert!(MmapResponseInventory::open_root(&root).is_ok());
}

#[test]
fn t3_14_scope_filter_and_station_binding_on_response_inventory() {
    let (_tmp, root) = init_temp_root();
    fs::create_dir_all(root.profiles_dir()).expect("mkdir profiles");
    fs::create_dir_all(root.stations_dir()).expect("mkdir stations");
    fs::write(root.profile_path("regional"), "tags = [\"regional\"]\n").expect("write profile");
    fs::write(
        root.station_binding_path(&StationId::parse("IU.ANMO").expect("station id")),
        "profiles = [\"regional\"]\n",
    )
    .expect("write station binding");

    write_inv_file(&root, "01.xml", fix_stxml_01().as_bytes());
    sync_inventory(&root).expect("sync");
    sync_response_inventory(&root).expect("sync resp");

    let cfg = resolve_config(
        &root,
        &ResolveRequest {
            plugin: "fdsnws".to_string(),
            station: None,
            overrides: Vec::new(),
        },
    )
    .expect("resolve base");
    let ctx = PluginContext::load_with_root(root.clone(), "fdsnws").expect("load");
    let resp_inv = ctx.open_response_inventory().expect("open").expect("some");

    let station_ids: Vec<StationId> = resp_inv
        .station_codes()
        .map(|(n, s)| StationId::parse(&format!("{n}.{s}")).expect("station id"))
        .collect();
    let tags_map = resolve_station_tags_batch(&root, "fdsnws", &cfg, &station_ids).expect("tags");
    let rules = ScopeFilter::parse_rules(&["tag:regional".to_string()]).expect("parse rule");
    assert_eq!(rules, vec![ScopeRule::Tag("regional".to_string())]);

    let visible: Vec<(String, String)> = station_ids
        .iter()
        .filter(|sid| {
            let key = sid.to_string();
            let tags = tags_map.get(&key).map(Vec::as_slice).unwrap_or(&[]);
            ScopeFilter::matches_parsed(
                &rules,
                &ScopedStation {
                    network: sid.network(),
                    station: sid.station(),
                    tags,
                },
            )
        })
        .map(|sid| (sid.network().to_string(), sid.station().to_string()))
        .collect();

    assert_eq!(visible, vec![("IU".to_string(), "ANMO".to_string())]);
    let sta = resp_inv.find_station("IU", "ANMO").expect("ANMO");
    assert!(sta.channels.iter().any(|c| c.response_id.is_some()));
}

#[test]
fn t4_02_multi_stage_cascade_validation_all_formats() {
    let (_tmp, root) = init_temp_root();
    write_inv_file(&root, "01.xml", fix_stxml_01().as_bytes());
    write_inv_file(&root, "02.xml", fix_sc3ml_01().as_bytes());
    write_inv_file(&root, "03.dataless", &fix_seed_01());
    assert!(
        run_cli(
            Some(root.path()),
            &["inventory", "sync", "--with-responses"]
        )
        .status
        .success()
    );

    let mmap = MmapResponseInventory::open_root(&root).expect("mmap");
    let direct = DirectResponseInventory::load_root(&root).expect("direct");
    assert_eq!(mmap.networks(), direct.networks());

    let anmo = mmap.find_station("IU", "ANMO").expect("ANMO");
    let bhz = anmo.channels.iter().find(|c| c.code == "BHZ").expect("BHZ");
    let bhn = anmo.channels.iter().find(|c| c.code == "BHN").expect("BHN");
    assert_eq!(bhz.response_id, bhn.response_id);

    let cascade = mmap
        .channel_response(bhz.response_id.expect("id"))
        .expect("cascade");
    for (idx, stage) in cascade.stages.iter().enumerate() {
        assert_eq!(stage.number, u32::try_from(idx + 1).expect("stage num"));
    }

    let ldo = anmo.channels.iter().find(|c| c.code == "LDO").expect("LDO");
    let ldo_resp = mmap
        .channel_response(ldo.response_id.expect("id"))
        .expect("ldo");
    assert_eq!(ldo_resp.stages[0].stage_gain, None);

    assert_eq!(mmap.find_station("XX", "SEED1").expect("SEED1").end, None);
    assert_eq!(mmap.find_station("XX", "SEED2").expect("SEED2").end, None);
}

#[test]
fn t4_04_zero_overhead_realtime_acquisition_plugin_without_responses() {
    let (_tmp, root) = init_temp_root();
    write_inv_file(&root, "200ch.xml", fix_stxml_dedup(200, 4).as_bytes());
    let rep = sync_inventory(&root).expect("sync default");
    assert_eq!(rep.channels, 200);
    assert_eq!(cache_filenames(&root), vec!["inventory.rkyv"]);

    let ctx = PluginContext::load_with_root(root.clone(), "seedlink").expect("load");
    assert!(ctx.inventory_stats().mapped);
    assert_eq!(ctx.inventory_stats().channels, 200);
    assert!(ctx.open_response_inventory().expect("ok").is_none());
}

#[test]
fn t5_rkyv_archive_mutation_fuzz_clean_rejection() {
    let (_tmp, root) = init_temp_root();
    write_inv_file(&root, "01.xml", fix_stxml_01().as_bytes());
    sync_inventory(&root).expect("sync light");
    sync_response_inventory(&root).expect("sync resp");

    let light_orig = fs::read(root.var_cache_dir().join("inventory.rkyv")).expect("read");
    let resp_orig = fs::read(root.var_cache_dir().join(RESPONSE_CACHE_FILE_NAME)).expect("read");
    let fuzz_light = root.var_cache_dir().join("fuzz-light.rkyv");
    let fuzz_resp = root.var_cache_dir().join("fuzz-resp.rkyv");

    let mut seed: u32 = 0x5EED_C0DE;
    let mut next_u32 = || {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        seed
    };

    for step in 0..96usize {
        for (orig, target_path, open_fn) in [
            (
                &light_orig,
                &fuzz_light,
                Box::new(|p: &std::path::Path| MmapInventory::open(p).map(|_| ()))
                    as Box<dyn Fn(&std::path::Path) -> Result<(), InventoryError>>,
            ),
            (
                &resp_orig,
                &fuzz_resp,
                Box::new(|p: &std::path::Path| MmapResponseInventory::open(p).map(|_| ())),
            ),
        ] {
            let mut mutated = orig.clone();
            match step % 3 {
                0 => {
                    let trunc = (next_u32() as usize) % mutated.len().max(1);
                    mutated.truncate(trunc);
                }
                1 => {
                    for _ in 0..4 {
                        let idx = (next_u32() as usize) % mutated.len();
                        mutated[idx] ^= (next_u32() as u8) | 1;
                    }
                }
                _ => {
                    let start = mutated.len().saturating_sub(16);
                    for b in &mut mutated[start..] {
                        *b = 0xFF;
                    }
                }
            }
            fs::write(target_path, &mutated).expect("write mutated");
            assert!(
                matches!(
                    open_fn(target_path),
                    Ok(()) | Err(InventoryError::CacheValidation { .. })
                ),
                "unexpected open error on mutated archive"
            );
        }
    }
    fs::write(&fuzz_resp, [0u8; 4]).expect("write tiny");
    assert!(matches!(
        MmapResponseInventory::open(&fuzz_resp),
        Err(InventoryError::CacheValidation { .. })
    ));
}

#[test]
fn t5_concurrent_atomic_swap_stress() {
    let (_tmp, root) = init_temp_root();
    let variant_a = fix_stxml_01();
    let variant_b = fix_stxml_01().replacen("code=\"ANMO\"", "code=\"COLA\"", 1);
    write_inv_file(&root, "active.xml", variant_a.as_bytes());
    sync_inventory(&root).expect("sync init");
    sync_response_inventory(&root).expect("sync resp init");

    let stop = Arc::new(AtomicBool::new(false));
    let mut readers = Vec::new();
    for tid in 0..4usize {
        let r_path = root.path().to_path_buf();
        let stop_flag = Arc::clone(&stop);
        readers.push(thread::spawn(move || {
            let r = CrustRoot::from_path(&r_path).expect("crust root");
            let mut ctx =
                PluginContext::load_with_root(r.clone(), format!("r-{tid}")).expect("load ctx");
            while !stop_flag.load(Ordering::Relaxed) {
                let mmap = MmapResponseInventory::open_root(&r).expect("atomic open never fails");
                assert!(mmap.station_count() >= 3);
                ctx.reload().expect("reload never fails");
                let from_ctx = ctx
                    .open_response_inventory()
                    .expect("ctx open")
                    .expect("cache exists");
                assert!(from_ctx.response_count() >= 1);
            }
        }));
    }

    for i in 0..16usize {
        let payload = if i % 2 == 0 {
            variant_b.as_bytes()
        } else {
            variant_a.as_bytes()
        };
        write_inv_file(&root, "active.xml", payload);
        sync_response_inventory(&root).expect("atomic sync_response_inventory");
        thread::sleep(Duration::from_millis(5));
    }
    stop.store(true, Ordering::Relaxed);
    for h in readers {
        h.join().expect("reader thread clean exit");
    }
}

#[test]
fn t5_parser_adversarial_payloads() {
    let (_tmp1, root1) = init_temp_root();
    let billion_laughs = r#"<?xml version="1.0"?>
<!DOCTYPE lolz [
 <!ENTITY lol "lol">
 <!ENTITY lol2 "&lol;&lol;&lol;&lol;&lol;&lol;&lol;&lol;&lol;&lol;">
]>
<FDSNStationXML xmlns="http://www.fdsn.org/xml/station/1" schemaVersion="1.2">
  <Source>&lol2;</Source>
</FDSNStationXML>"#;
    write_inv_file(&root1, "bomb.xml", billion_laughs.as_bytes());
    assert!(sync_response_inventory(&root1).is_err());

    let (_tmp2, root2) = init_temp_root();
    let nan_xml = fix_stxml_01_minimal().replacen(
        "<Latitude>34.94591</Latitude>",
        "<Latitude>NaN</Latitude>",
        1,
    );
    write_inv_file(&root2, "nan.xml", nan_xml.as_bytes());
    assert!(sync_response_inventory(&root2).is_err());

    let (_tmp3, root3) = init_temp_root();
    write_inv_file(&root3, "short.dataless", &fix_seed_01()[..512]);
    assert!(sync_response_inventory(&root3).is_err());

    let (_tmp4, root4) = init_temp_root();
    write_inv_file(&root4, "binary.xml", &[0x3C, 0xFF, 0xFE, 0x00, 0x3E]);
    assert!(sync_response_inventory(&root4).is_err());

    let (_tmp5, root5) = init_temp_root();
    let mut deep = String::from(
        "<FDSNStationXML xmlns=\"http://www.fdsn.org/xml/station/1\" schemaVersion=\"1.2\">",
    );
    for _ in 0..256 {
        deep.push_str("<Stage>");
    }
    write_inv_file(&root5, "deep.xml", deep.as_bytes());
    let start = SystemTime::now();
    assert!(sync_response_inventory(&root5).is_err());
    assert!(start.elapsed().unwrap_or_default() < Duration::from_secs(5));
}

#[test]
fn t5_2000_channel_dedup_response_sync_scale() {
    let (_tmp, root) = init_temp_root();
    write_inv_file(&root, "2000ch.xml", fix_stxml_dedup(2000, 10).as_bytes());
    let rep = sync_response_inventory(&root).expect("sync 2000 channels");
    assert_eq!(rep.channels, 2000);
    assert_eq!(rep.unique_responses, 10);

    let reader = MmapResponseInventory::open_root(&root).expect("open");
    assert_eq!(reader.channel_count(), 2000);
    assert_eq!(reader.response_count(), 10);

    if let Ok(status_text) = fs::read_to_string("/proc/self/status")
        && let Some(line) = status_text.lines().find(|l| l.starts_with("VmRSS:"))
        && let Some(kb_str) = line.split_whitespace().nth(1)
        && let Ok(kb) = kb_str.parse::<u64>()
    {
        assert!(kb < 512 * 1024, "unexpectedly high VmRSS: {kb} KiB");
    }
}
