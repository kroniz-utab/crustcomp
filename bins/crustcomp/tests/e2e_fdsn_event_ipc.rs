mod e2e_common;

use std::fs;
use std::io::{ErrorKind, Write};
use std::net::TcpListener;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use crustcomp_sdk::config::CrustRoot;
use crustcomp_sdk::ipc::{
    FLAG_ERROR, FLAG_JSON, FLAG_NONE, Frame, FrameConn, Handshake, IPC_MAGIC, IpcError,
    MAX_FRAME_PAYLOAD_LEN, TOPIC_EVENT, accept_tls, accept_uds, bind_uds_listener, connect_tls,
    connect_uds, tls_client_config_mtls, tls_server_config_mtls,
};
use crustcomp_sdk::marketplace::{PluginManifest, load_installed_registry};
use crustcomp_sdk::plugin::{
    ArrivalRecord, CAPABILITY_EVENT_STORE, EventBusNotification, EventErrorCode, EventGeoFilter,
    EventIpcError, EventOrderBy, EventQuery, EventQueryPage, EventRecord, EventStoreHandler,
    EventStoreRequest, EventStoreResponse, EventSubscriptionFilter, MagnitudeRecord, OriginRecord,
    PluginSdkError, discover_event_store_providers, dispatch_event_request,
    recv_event_notification, send_event_notification, send_event_request, send_event_request_uds,
    send_event_response, serve_event_connection,
};
use e2e_common::{
    EventStoreMockServer, build_plugin_tarball, build_plugin_tarball_with_manifest,
    consumer_manifest, fix_event_01, mock_event_store_bin, provider_manifest, run_cli,
    short_temp_root, test_mtls_bundle,
};

fn init_short_root() -> (tempfile::TempDir, CrustRoot) {
    let (tmp, root_path) = short_temp_root();
    assert!(run_cli(Some(&root_path), &["init"]).status.success());
    (tmp, CrustRoot::from_path(&root_path).expect("crust root"))
}

fn sock_path(root: &CrustRoot, plugin: &str) -> PathBuf {
    root.var_run_dir().join(format!("{plugin}.sock"))
}

#[derive(Default)]
struct RecordingHandler {
    calls: Vec<&'static str>,
    force_bad_request: bool,
}

impl EventStoreHandler for RecordingHandler {
    fn query_events(&mut self, query: EventQuery) -> Result<EventQueryPage, EventIpcError> {
        self.calls.push("query");
        if self.force_bad_request {
            return Err(EventIpcError::bad_request("forced query error"));
        }
        let mut events = fix_event_01();
        if !query.event_ids.is_empty() {
            events.retain(|e| query.event_ids.contains(&e.public_id));
        }
        Ok(EventQueryPage {
            total_count: Some(events.len() as u64),
            truncated: false,
            events,
        })
    }

    fn list_catalogs(&mut self) -> Result<Vec<String>, EventIpcError> {
        self.calls.push("list_catalogs");
        Ok(vec!["ISC".to_string(), "NEIC".to_string()])
    }

    fn list_contributors(&mut self) -> Result<Vec<String>, EventIpcError> {
        self.calls.push("list_contributors");
        Ok(vec!["ISC".to_string(), "US".to_string()])
    }

    fn upsert_events(&mut self, events: Vec<EventRecord>) -> Result<usize, EventIpcError> {
        self.calls.push("upsert");
        Ok(events.len())
    }

    fn subscribe(&mut self, _filter: EventSubscriptionFilter) -> Result<String, EventIpcError> {
        self.calls.push("subscribe");
        Ok("sub-rec-1".to_string())
    }

    fn unsubscribe(&mut self, _subscription_id: &str) -> Result<(), EventIpcError> {
        self.calls.push("unsubscribe");
        Ok(())
    }
}

fn spawn_mtls_pair() -> (
    FrameConn<impl std::io::Read + std::io::Write>,
    thread::JoinHandle<FrameConn<impl std::io::Read + std::io::Write>>,
) {
    let bundle = test_mtls_bundle();
    let srv_cfg = tls_server_config_mtls(
        bundle.server_cert_pem.as_bytes(),
        bundle.server_key_pem.as_bytes(),
        bundle.ca_cert_pem.as_bytes(),
    )
    .expect("server mTLS config");
    let cli_cfg = tls_client_config_mtls(
        bundle.ca_cert_pem.as_bytes(),
        bundle.client_cert_pem.as_bytes(),
        bundle.client_key_pem.as_bytes(),
    )
    .expect("client mTLS config");
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind tcp");
    let addr = listener.local_addr().expect("addr");

    let srv_handle = thread::spawn(move || {
        let (stream, _) = listener.accept().expect("accept");
        let (conn, _peer) =
            accept_tls(stream, srv_cfg, &Handshake::new("srv")).expect("accept tls");
        conn
    });
    let (cli_conn, _peer) = connect_tls(
        &addr.to_string(),
        "localhost",
        cli_cfg,
        &Handshake::new("cli"),
    )
    .expect("connect tls");
    (cli_conn, srv_handle)
}

#[test]
fn t1_f02_01_capability_constant_matches_canonical_token() {
    assert_eq!(CAPABILITY_EVENT_STORE, "event-store");
}

#[test]
fn t1_f02_02_manifest_roundtrip_preserves_event_store_capabilities() {
    let prov = provider_manifest("bus");
    let cons = consumer_manifest("fdsnws");
    assert_eq!(prov.provides, vec!["event-store"]);
    assert_eq!(cons.consumes, vec!["event-store"]);

    let prov_round: PluginManifest =
        serde_json::from_str(&serde_json::to_string(&prov).expect("json")).expect("parse");
    assert_eq!(prov_round, prov);
    let cons_round: PluginManifest =
        serde_json::from_str(&serde_json::to_string(&cons).expect("json")).expect("parse");
    assert_eq!(cons_round, cons);
}

#[test]
fn t1_f02_03_install_records_event_store_capability_in_registry() {
    let (_tmp, root) = init_short_root();
    let archive = build_plugin_tarball(
        _tmp.path(),
        "bus",
        mock_event_store_bin(),
        vec![CAPABILITY_EVENT_STORE],
        vec![],
        None,
    );
    let out = run_cli(
        Some(root.path()),
        &["plugin", "install", archive.to_str().expect("utf8")],
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );

    let reg = load_installed_registry(&root).expect("load registry");
    let rec = reg.plugins.iter().find(|p| p.name == "bus").expect("bus");
    assert_eq!(rec.provides, vec![CAPABILITY_EVENT_STORE]);
}

#[test]
fn t1_f02_04_discover_event_store_providers_finds_installed_provider() {
    let (_tmp, root) = init_short_root();
    let prov_arc = build_plugin_tarball(
        _tmp.path(),
        "ev-bus",
        mock_event_store_bin(),
        vec![CAPABILITY_EVENT_STORE],
        vec![],
        None,
    );
    let other_arc = build_plugin_tarball(
        _tmp.path(),
        "archiver",
        mock_event_store_bin(),
        vec!["archive-writer"],
        vec![],
        None,
    );
    for arc in [prov_arc, other_arc] {
        assert!(
            run_cli(
                Some(root.path()),
                &["plugin", "install", arc.to_str().expect("utf8")]
            )
            .status
            .success()
        );
    }

    let providers = discover_event_store_providers(&root).expect("discover");
    assert_eq!(providers.len(), 1);
    assert_eq!(providers[0].plugin_name, "ev-bus");
    assert_eq!(providers[0].socket_path, sock_path(&root, "ev-bus"));
}

#[test]
fn t1_f02_05_agent_pack_contract_advertises_event_store() {
    let (_tmp, root) = init_short_root();
    let show = run_cli(Some(root.path()), &["agent-pack", "show"]);
    assert!(show.status.success());
    let show_txt = String::from_utf8_lossy(&show.stdout);
    assert!(show_txt.contains("event-store"));
    assert!(show_txt.contains("TOPIC_EVENT"));

    let mut child = std::process::Command::new(e2e_common::crustcomp_bin())
        .args(["--root", root.path().to_str().expect("utf8"), "mcp"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .expect("spawn mcp");
    {
        let stdin = child.stdin.as_mut().expect("stdin");
        let reqs = concat!(
            "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\",\"params\":{\"protocolVersion\":\"2024-11-05\",\"capabilities\":{},\"clientInfo\":{\"name\":\"t\",\"version\":\"1\"}}}\n",
            "{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"tools/call\",\"params\":{\"name\":\"get_plugin_contract\",\"arguments\":{\"format\":\"json\"}}}\n"
        );
        stdin.write_all(reqs.as_bytes()).expect("write");
    }
    let out = child.wait_with_output().expect("wait mcp");
    assert!(out.status.success());
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("event-store"));
    assert!(stdout.contains("TOPIC_EVENT"));
}

#[test]
fn t1_f03_01_event_record_full_hierarchy_json_roundtrip() {
    let ev = fix_event_01()
        .into_iter()
        .find(|e| e.public_id == "ev-pref")
        .expect("ev-pref");
    assert_eq!(ev.origins.len(), 2);
    assert_eq!(ev.magnitudes.len(), 2);
    assert_eq!(ev.arrivals.len(), 4);
    let raw = serde_json::to_vec(&ev).expect("serialize");
    let back: EventRecord = serde_json::from_slice(&raw).expect("deserialize");
    assert_eq!(back, ev);
}

#[test]
fn t1_f03_02_event_record_optional_quakeml_xml_preserved() {
    let all = fix_event_01();
    let pref = all
        .iter()
        .find(|e| e.public_id == "ev-pref")
        .expect("ev-pref");
    let tie = all
        .iter()
        .find(|e| e.public_id == "ev-tie-a")
        .expect("ev-tie-a");
    assert!(pref.quakeml_event_xml.is_some());
    assert!(tie.quakeml_event_xml.is_none());

    let p_back: EventRecord =
        serde_json::from_slice(&serde_json::to_vec(pref).expect("ser")).expect("de");
    let t_back: EventRecord =
        serde_json::from_slice(&serde_json::to_vec(tie).expect("ser")).expect("de");
    assert_eq!(p_back.quakeml_event_xml, pref.quakeml_event_xml);
    assert_eq!(t_back.quakeml_event_xml, None);
}

#[test]
fn t1_f03_03_origin_record_nanosecond_and_uncertainty_fields() {
    let org = OriginRecord {
        public_id: "org-1960".to_string(),
        time_ns: -315_619_200_123_456_789,
        latitude: -38.14,
        longitude: -73.41,
        depth_km: Some(12.345),
        author: Some("ISC".to_string()),
        agency_id: Some("ISC".to_string()),
        evaluation_mode: Some("manual".to_string()),
        evaluation_status: Some("reviewed".to_string()),
        horizontal_uncertainty_km: Some(2.5),
        depth_uncertainty_km: Some(4.1),
        time_uncertainty_s: Some(0.35),
        used_phase_count: Some(42),
        used_station_count: Some(28),
        standard_error: Some(0.41),
        azimuthal_gap: Some(35.0),
        minimum_distance_deg: Some(0.25),
        is_preferred: true,
    };
    org.validate().expect("valid pre-1970 origin");
    let back: OriginRecord =
        serde_json::from_str(&serde_json::to_string(&org).expect("ser")).expect("de");
    assert_eq!(back, org);
}

#[test]
fn t1_f03_04_magnitude_record_secondary_link_to_origin() {
    let pref = fix_event_01()
        .into_iter()
        .find(|e| e.public_id == "ev-pref")
        .expect("ev-pref");
    let mw = pref
        .magnitudes
        .iter()
        .find(|m| m.mag_type == "Mw")
        .expect("Mw");
    assert_eq!(mw.origin_id.as_deref(), Some("ev-pref-org-1"));
    assert_eq!(mw.value, 5.6);
    assert!(!mw.is_preferred);
    let back: MagnitudeRecord =
        serde_json::from_str(&serde_json::to_string(mw).expect("ser")).expect("de");
    assert_eq!(back, *mw);
}

#[test]
fn t1_f03_05_arrival_record_nslc_phase_and_residuals() {
    let arr = ArrivalRecord {
        public_id: "arr-1".to_string(),
        origin_id: "ev-pref-org-1".to_string(),
        pick_id: Some("pick-1".to_string()),
        network: "IU".to_string(),
        station: "ANMO".to_string(),
        location: "00".to_string(),
        channel: "BHZ".to_string(),
        phase: "Pn".to_string(),
        time_ns: Some(1_700_000_510_000_000_000),
        azimuth: Some(48.0),
        distance_deg: Some(4.5),
        time_residual_s: Some(-0.12),
        time_weight: Some(1.0),
        takeoff_angle_deg: Some(54.0),
    };
    arr.validate().expect("valid");
    let back: ArrivalRecord =
        serde_json::from_str(&serde_json::to_string(&arr).expect("ser")).expect("de");
    assert_eq!(back, arr);
}

#[test]
fn t1_f04_01_event_query_by_event_ids_roundtrip() {
    let (_tmp, root) = init_short_root();
    let sock = sock_path(&root, "bus");
    let _srv = EventStoreMockServer::start_uds(&sock);

    let req = EventStoreRequest::Query(EventQuery {
        event_ids: vec!["ev-pref".to_string(), "ev-polar".to_string()],
        ..Default::default()
    });
    let json = serde_json::to_string(&req).expect("ser");
    assert!(json.contains("\"op\":\"query\""));
    if let EventStoreRequest::Query(ref q) = req {
        q.validate().expect("validate");
    }

    let resp = send_event_request_uds(&sock, "cli", &req).expect("rpc");
    match resp {
        EventStoreResponse::Events {
            events,
            total_count,
            ..
        } => {
            assert_eq!(total_count, Some(2));
            let ids: Vec<_> = events.iter().map(|e| e.public_id.as_str()).collect();
            assert!(ids.contains(&"ev-pref"));
            assert!(ids.contains(&"ev-polar"));
        }
        other => panic!("unexpected {other:?}"),
    }
}

#[test]
fn t1_f04_02_event_query_time_depth_magnitude_filters() {
    let (_tmp, root) = init_short_root();
    let sock = sock_path(&root, "bus");
    let _srv = EventStoreMockServer::start_uds(&sock);

    let query = EventQuery {
        start_time_ns: Some(1_700_000_000_000_000_000),
        end_time_ns: Some(1_700_000_600_000_000_000),
        min_depth_km: Some(5.0),
        max_depth_km: Some(40.0),
        min_magnitude: Some(5.0),
        max_magnitude: Some(7.0),
        magnitude_type: Some("Mw".to_string()),
        ..Default::default()
    };
    query.validate().expect("valid query");
    let resp = send_event_request_uds(&sock, "cli", &EventStoreRequest::Query(query)).expect("rpc");
    match resp {
        EventStoreResponse::Events {
            events,
            total_count,
            truncated,
        } => {
            assert!(!truncated);
            assert_eq!(total_count, Some(2));
            let ids: Vec<_> = events.iter().map(|e| e.public_id.as_str()).collect();
            assert_eq!(ids, vec!["ev-pref", "ev-antimeridian-e"]);
        }
        other => panic!("unexpected {other:?}"),
    }
}

#[test]
fn t1_f04_03_event_query_geo_bbox_and_radial_envelopes() {
    let (_tmp, root) = init_short_root();
    let sock = sock_path(&root, "bus");
    let _srv = EventStoreMockServer::start_uds(&sock);

    let bbox_q = EventQuery {
        geo: Some(EventGeoFilter::BBox {
            min_lat: Some(30.0),
            max_lat: Some(40.0),
            min_lon: Some(-110.0),
            max_lon: Some(-100.0),
        }),
        ..Default::default()
    };
    bbox_q.validate().expect("bbox valid");
    let back: EventQuery =
        serde_json::from_str(&serde_json::to_string(&bbox_q).expect("ser")).expect("de");
    assert_eq!(back, bbox_q);
    match send_event_request_uds(&sock, "cli", &EventStoreRequest::Query(bbox_q)).expect("rpc") {
        EventStoreResponse::Events { events, .. } => {
            assert_eq!(events.len(), 1);
            assert_eq!(events[0].public_id, "ev-pref");
        }
        other => panic!("{other:?}"),
    }

    let rad_q = EventQuery {
        geo: Some(EventGeoFilter::Radial {
            lat: 89.5,
            lon: -45.0,
            min_radius: Some(0.0),
            max_radius: Some(1.0),
        }),
        ..Default::default()
    };
    rad_q.validate().expect("radial valid");
    match send_event_request_uds(&sock, "cli", &EventStoreRequest::Query(rad_q)).expect("rpc") {
        EventStoreResponse::Events { events, .. } => {
            assert_eq!(events.len(), 1);
            assert_eq!(events[0].public_id, "ev-polar");
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn t1_f04_04_list_catalogs_contributors_and_upsert_ops() {
    let (_tmp, root) = init_short_root();
    let sock = sock_path(&root, "bus");
    let _srv = EventStoreMockServer::start_uds(&sock);

    match send_event_request_uds(&sock, "c", &EventStoreRequest::ListCatalogs).expect("cats") {
        EventStoreResponse::Catalogs { catalogs } => {
            assert!(catalogs.contains(&"NEIC".to_string()));
            assert!(catalogs.contains(&"ISC".to_string()));
        }
        other => panic!("{other:?}"),
    }

    match send_event_request_uds(&sock, "c", &EventStoreRequest::ListContributors)
        .expect("contribs")
    {
        EventStoreResponse::Contributors { contributors } => {
            assert!(contributors.contains(&"US".to_string()));
            assert!(contributors.contains(&"ISC".to_string()));
        }
        other => panic!("{other:?}"),
    }

    let mut new_ev = fix_event_01().into_iter().next().expect("first");
    new_ev.public_id = "ev-upserted-1".to_string();
    match send_event_request_uds(
        &sock,
        "c",
        &EventStoreRequest::UpsertEvents {
            events: vec![new_ev],
        },
    )
    .expect("upsert")
    {
        EventStoreResponse::Upserted { count } => assert_eq!(count, 1),
        other => panic!("{other:?}"),
    }
}

#[test]
fn t1_f04_05_event_ipc_error_codes_map_cleanly() {
    for (err, code) in [
        (
            EventIpcError::bad_request("bad"),
            EventErrorCode::BadRequest,
        ),
        (
            EventIpcError::limit_exceeded("limit"),
            EventErrorCode::LimitExceeded,
        ),
        (
            EventIpcError::unavailable("down"),
            EventErrorCode::Unavailable,
        ),
        (EventIpcError::internal("boom"), EventErrorCode::Internal),
    ] {
        let wrapped = EventStoreResponse::Error(err);
        let back: EventStoreResponse =
            serde_json::from_str(&serde_json::to_string(&wrapped).expect("ser")).expect("de");
        assert_eq!(back, wrapped);
        match back {
            EventStoreResponse::Error(inner) => assert_eq!(inner.code, code),
            _ => unreachable!(),
        }
    }
}

#[test]
fn t1_f05_01_subscribe_and_subscribed_ack_roundtrip() {
    let (_tmp, root) = init_short_root();
    let sock = sock_path(&root, "bus");
    let _srv = EventStoreMockServer::start_uds(&sock);

    let (mut conn, _) = connect_uds(&sock, &Handshake::new("sub")).expect("connect");
    let resp = send_event_request(
        &mut conn,
        &EventStoreRequest::Subscribe {
            filter: EventSubscriptionFilter {
                catalogs: vec!["ISC".to_string()],
                min_magnitude: Some(4.0),
                ..Default::default()
            },
        },
    )
    .expect("subscribe");
    assert!(matches!(resp, EventStoreResponse::Subscribed { .. }));
}

#[test]
fn t1_f05_02_unsubscribe_and_unsubscribed_ack_roundtrip() {
    let (_tmp, root) = init_short_root();
    let sock = sock_path(&root, "bus");
    let srv = EventStoreMockServer::start_uds(&sock);

    let (mut conn, _) = connect_uds(&sock, &Handshake::new("sub")).expect("connect");
    let sub_id = match send_event_request(
        &mut conn,
        &EventStoreRequest::Subscribe {
            filter: EventSubscriptionFilter::default(),
        },
    )
    .expect("sub")
    {
        EventStoreResponse::Subscribed { subscription_id } => subscription_id,
        other => panic!("{other:?}"),
    };

    assert_eq!(
        send_event_request(
            &mut conn,
            &EventStoreRequest::Unsubscribe {
                subscription_id: sub_id
            }
        )
        .expect("unsub"),
        EventStoreResponse::Unsubscribed
    );

    let mut ev = fix_event_01().into_iter().next().expect("ev");
    ev.public_id = "ev-after-unsub".to_string();
    srv.upsert_and_notify(vec![ev]);

    let _ = conn
        .get_ref()
        .set_read_timeout(Some(Duration::from_millis(120)));
    match recv_event_notification(&mut conn) {
        Err(PluginSdkError::Ipc(IpcError::Io(ref e)))
            if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {}
        other => panic!("expected no notifications after unsubscribe, got {other:?}"),
    }
}

#[test]
fn t1_f05_03_notification_event_upserted_on_topic_event() {
    let (s1, s2) = UnixStream::pair().expect("pair");
    let mut tx = FrameConn::new(s1);
    let mut rx = FrameConn::new(s2);
    let ev = fix_event_01().into_iter().next().expect("ev");
    let notif = EventBusNotification::EventUpserted {
        seq: 1,
        timestamp_ns: 1_700_000_600_000_000_000,
        event: ev.clone(),
    };
    send_event_notification(&mut tx, &notif).expect("send notif");

    let raw = rx.recv_frame().expect("recv raw frame");
    assert_eq!(raw.topic_id, TOPIC_EVENT);
    assert_eq!(raw.flags & FLAG_JSON, FLAG_JSON);
    let parsed: EventBusNotification = serde_json::from_slice(&raw.payload).expect("json");
    assert_eq!(parsed, notif);
}

#[test]
fn t1_f05_04_notification_event_deleted_and_heartbeat() {
    let (s1, s2) = UnixStream::pair().expect("pair");
    let mut tx = FrameConn::new(s1);
    let mut rx = FrameConn::new(s2);

    let del = EventBusNotification::EventDeleted {
        seq: 2,
        timestamp_ns: 1_700_000_700_000_000_000,
        public_id: "ev-pref".to_string(),
    };
    let hb = EventBusNotification::Heartbeat {
        timestamp_ns: 1_700_000_701_000_000_000,
    };
    send_event_notification(&mut tx, &del).expect("send del");
    send_event_notification(&mut tx, &hb).expect("send hb");

    assert_eq!(recv_event_notification(&mut rx).expect("recv 1"), Some(del));
    assert_eq!(recv_event_notification(&mut rx).expect("recv 2"), Some(hb));
}

#[test]
fn t1_f05_05_subscription_filter_predicates_selectively_route() {
    let (_tmp, root) = init_short_root();
    let sock = sock_path(&root, "bus");
    let srv = EventStoreMockServer::start_uds(&sock);

    let (mut conn, _) = connect_uds(&sock, &Handshake::new("sub")).expect("connect");
    let _ = conn
        .get_ref()
        .set_read_timeout(Some(Duration::from_secs(2)));
    let filter = EventSubscriptionFilter {
        event_types: vec!["earthquake".to_string()],
        geo: Some(EventGeoFilter::BBox {
            min_lat: Some(30.0),
            max_lat: Some(40.0),
            min_lon: Some(-110.0),
            max_lon: Some(-100.0),
        }),
        include_arrivals: false,
        ..Default::default()
    };
    assert!(matches!(
        send_event_request(&mut conn, &EventStoreRequest::Subscribe { filter }).expect("sub"),
        EventStoreResponse::Subscribed { .. }
    ));

    let all = fix_event_01();
    let mut pref = all
        .iter()
        .find(|e| e.public_id == "ev-pref")
        .expect("pref")
        .clone();
    pref.public_id = "ev-pref-pushed".to_string();
    assert!(!pref.arrivals.is_empty());
    let mut quarry = all
        .iter()
        .find(|e| e.public_id == "ev-quarry")
        .expect("quarry")
        .clone();
    quarry.public_id = "ev-quarry-pushed".to_string();

    srv.upsert_and_notify(vec![quarry, pref]);

    match recv_event_notification(&mut conn).expect("notif") {
        Some(EventBusNotification::EventUpserted { event, .. }) => {
            assert_eq!(event.public_id, "ev-pref-pushed");
            assert!(
                event.arrivals.is_empty(),
                "include_arrivals=false must strip arrivals"
            );
        }
        other => panic!("{other:?}"),
    }

    let _ = conn
        .get_ref()
        .set_read_timeout(Some(Duration::from_millis(120)));
    assert!(recv_event_notification(&mut conn).is_err());
}

#[test]
fn t1_f06_01_uds_roundtrip_via_send_event_request_uds() {
    let (_tmp, root) = init_short_root();
    let sock = sock_path(&root, "bus");
    let _srv = EventStoreMockServer::start_uds(&sock);

    let resp = send_event_request_uds(&sock, "cli", &EventStoreRequest::ListCatalogs).expect("ok");
    assert!(matches!(resp, EventStoreResponse::Catalogs { .. }));
}

#[test]
fn t1_f06_02_tls_mtls_roundtrip_via_frame_conn() {
    let _srv = EventStoreMockServer::start_mtls();
    let bundle = test_mtls_bundle();
    let cli_cfg = tls_client_config_mtls(
        bundle.ca_cert_pem.as_bytes(),
        bundle.client_cert_pem.as_bytes(),
        bundle.client_key_pem.as_bytes(),
    )
    .expect("client cfg");
    let (mut conn, peer) = connect_tls(
        &_srv.tls_addr().to_string(),
        "localhost",
        cli_cfg,
        &Handshake::new("tls-cli"),
    )
    .expect("connect tls");
    assert_eq!(peer.client_name, "mock-bus");
    match send_event_request(&mut conn, &EventStoreRequest::ListContributors).expect("rpc") {
        EventStoreResponse::Contributors { contributors } => {
            assert!(contributors.contains(&"US".to_string()));
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn t1_f06_03_send_and_recv_event_notification_streaming() {
    let (mut cli_conn, srv_handle) = spawn_mtls_pair();
    let mut srv_conn = srv_handle.join().expect("srv join");

    let n1 = EventBusNotification::Heartbeat { timestamp_ns: 100 };
    let n2 = EventBusNotification::EventDeleted {
        seq: 1,
        timestamp_ns: 200,
        public_id: "ev-1".to_string(),
    };
    send_event_notification(&mut srv_conn, &n1).expect("n1");
    send_event_notification(&mut srv_conn, &n2).expect("n2");

    assert_eq!(
        recv_event_notification(&mut cli_conn).expect("r1"),
        Some(n1)
    );
    assert_eq!(
        recv_event_notification(&mut cli_conn).expect("r2"),
        Some(n2)
    );
}

#[test]
fn t1_f06_04_handler_error_returned_as_flag_error_frame() {
    let (_tmp, root) = init_short_root();
    let sock = root.var_run_dir().join("err.sock");
    let listener = bind_uds_listener(&sock).expect("bind");
    listener.set_nonblocking(false).expect("blocking");

    let srv_h = thread::spawn(move || {
        let mut h = RecordingHandler {
            force_bad_request: true,
            ..Default::default()
        };
        for _ in 0..2 {
            let (stream, _) = listener.accept().expect("accept");
            let (mut conn, _) = accept_uds(stream, &Handshake::new("srv")).expect("hs");
            let frame = conn.recv_frame().expect("req frame");
            let req: EventStoreRequest = serde_json::from_slice(&frame.payload).expect("json");
            let resp = dispatch_event_request(&mut h, req);
            send_event_response(&mut conn, &resp).expect("send resp");
        }
    });

    let (mut raw_conn, _) = connect_uds(&sock, &Handshake::new("raw")).expect("conn1");
    raw_conn
        .send_json(
            TOPIC_EVENT,
            &EventStoreRequest::Query(EventQuery::default()),
        )
        .expect("send");
    let frame = raw_conn.recv_frame().expect("frame");
    assert_eq!(frame.topic_id, TOPIC_EVENT);
    assert_eq!(
        frame.flags & (FLAG_JSON | FLAG_ERROR),
        FLAG_JSON | FLAG_ERROR
    );

    let err = send_event_request_uds(
        &sock,
        "hi",
        &EventStoreRequest::Query(EventQuery::default()),
    )
    .expect_err("must fail");
    match err {
        PluginSdkError::Event(e) => assert_eq!(e.code, EventErrorCode::BadRequest),
        other => panic!("{other:?}"),
    }

    srv_h.join().expect("join");
}

#[test]
fn t1_f06_05_dispatch_event_request_handles_all_request_variants() {
    let mut h = RecordingHandler::default();
    let all_reqs = vec![
        EventStoreRequest::Query(EventQuery::default()),
        EventStoreRequest::ListCatalogs,
        EventStoreRequest::ListContributors,
        EventStoreRequest::UpsertEvents {
            events: fix_event_01(),
        },
        EventStoreRequest::Subscribe {
            filter: EventSubscriptionFilter::default(),
        },
        EventStoreRequest::Unsubscribe {
            subscription_id: "sub-rec-1".to_string(),
        },
    ];
    for req in all_reqs {
        let resp = dispatch_event_request(&mut h, req);
        assert!(!matches!(resp, EventStoreResponse::Error(_)));
    }
    assert_eq!(
        h.calls,
        vec![
            "query",
            "list_catalogs",
            "list_contributors",
            "upsert",
            "subscribe",
            "unsubscribe"
        ]
    );
}

#[test]
fn t2_f02_01_manifest_missing_capabilities_defaults_empty() {
    let (_tmp, root) = init_short_root();
    let archive = build_plugin_tarball(
        _tmp.path(),
        "plain",
        mock_event_store_bin(),
        vec![],
        vec![],
        None,
    );
    assert!(
        run_cli(
            Some(root.path()),
            &["plugin", "install", archive.to_str().expect("utf8")]
        )
        .status
        .success()
    );
    let reg = load_installed_registry(&root).expect("reg");
    let rec = reg
        .plugins
        .iter()
        .find(|p| p.name == "plain")
        .expect("plain");
    assert!(rec.provides.is_empty());
    assert!(
        discover_event_store_providers(&root)
            .expect("discover")
            .is_empty()
    );
}

#[test]
fn t2_f02_02_incompatible_crustcomp_api_rejected() {
    let (_tmp, root) = init_short_root();
    let mut bad = provider_manifest("bad-api");
    bad.crustcomp_api = "^0.2.0".to_string();
    let arc = build_plugin_tarball_with_manifest(
        _tmp.path(),
        &bad,
        &fs::read(mock_event_store_bin()).expect("bin"),
        None,
    );
    let out = run_cli(
        Some(root.path()),
        &["plugin", "install", arc.to_str().expect("utf8")],
    );
    assert!(!out.status.success());
    assert!(
        load_installed_registry(&root)
            .expect("reg")
            .plugins
            .is_empty()
    );
}

#[test]
fn t2_f02_03_incompatible_ipc_proto_os_arch_rejected() {
    let (_tmp, root) = init_short_root();
    let bin = fs::read(mock_event_store_bin()).expect("bin");
    for (suffix, mutator) in [
        (
            "badproto",
            Box::new(|m: &mut PluginManifest| m.ipc_proto = "2.0".to_string())
                as Box<dyn Fn(&mut PluginManifest)>,
        ),
        (
            "bados",
            Box::new(|m: &mut PluginManifest| m.os = "plan9".to_string()),
        ),
        (
            "badarch",
            Box::new(|m: &mut PluginManifest| m.arch = "riscv128".to_string()),
        ),
    ] {
        let mut man = provider_manifest(suffix);
        mutator(&mut man);
        let arc = build_plugin_tarball_with_manifest(_tmp.path(), &man, &bin, None);
        let out = run_cli(
            Some(root.path()),
            &["plugin", "install", arc.to_str().expect("utf8")],
        );
        assert!(!out.status.success(), "{suffix} must be rejected");
    }
    assert!(
        load_installed_registry(&root)
            .expect("reg")
            .plugins
            .is_empty()
    );
}

#[test]
fn t2_f02_04_unsatisfied_dependencies_rejected() {
    let (_tmp, root) = init_short_root();
    let mut man = consumer_manifest("needs-dep");
    man.dependencies = vec!["nonexistent-bus".to_string()];
    let arc = build_plugin_tarball_with_manifest(
        _tmp.path(),
        &man,
        &fs::read(mock_event_store_bin()).expect("bin"),
        None,
    );
    let out = run_cli(
        Some(root.path()),
        &["plugin", "install", arc.to_str().expect("utf8")],
    );
    assert!(!out.status.success());
}

#[test]
fn t2_f02_05_multiple_event_store_providers_sorted() {
    let (_tmp, root) = init_short_root();
    for name in ["bus-b", "bus-a"] {
        let arc = build_plugin_tarball(
            _tmp.path(),
            name,
            mock_event_store_bin(),
            vec![CAPABILITY_EVENT_STORE],
            vec![],
            None,
        );
        assert!(
            run_cli(
                Some(root.path()),
                &["plugin", "install", arc.to_str().expect("utf8")]
            )
            .status
            .success()
        );
    }
    let providers = discover_event_store_providers(&root).expect("discover");
    let names: Vec<_> = providers.iter().map(|p| p.plugin_name.as_str()).collect();
    assert_eq!(names, vec!["bus-a", "bus-b"]);
}

#[test]
fn t2_f03_01_globe_coordinate_bounds() {
    let mut base = fix_event_01().into_iter().next().expect("ev");
    base.origins[0].latitude = -90.0;
    base.origins[0].longitude = -180.0;
    base.validate().expect("-90/-180 valid");

    base.origins[0].latitude = 90.0;
    base.origins[0].longitude = 180.0;
    base.validate().expect("90/180 valid");

    for (lat, lon) in [(90.0001, 0.0), (0.0, -180.0001), (f64::NAN, 0.0)] {
        let mut bad = base.clone();
        bad.origins[0].latitude = lat;
        bad.origins[0].longitude = lon;
        assert_eq!(
            bad.validate().expect_err("oob").code,
            EventErrorCode::BadRequest
        );
    }
}

#[test]
fn t2_f03_02_minimal_null_depth_and_empty_vec_event_record() {
    let minimal = EventRecord {
        public_id: "ev-min".to_string(),
        preferred_origin_id: None,
        preferred_magnitude_id: None,
        preferred_focal_mechanism_id: None,
        catalog: String::new(),
        contributor: String::new(),
        event_type: None,
        author: String::new(),
        region_name: String::new(),
        updated_ns: 0,
        origins: Vec::new(),
        magnitudes: Vec::new(),
        arrivals: Vec::new(),
        quakeml_event_xml: None,
    };
    minimal.validate().expect("empty vecs valid");
    let back: EventRecord =
        serde_json::from_str(&serde_json::to_string(&minimal).expect("ser")).expect("de");
    assert_eq!(back, minimal);

    let null_depth_org = OriginRecord {
        public_id: "org-nd".to_string(),
        depth_km: None,
        ..fix_event_01()[0].origins[0].clone()
    };
    null_depth_org.validate().expect("null depth valid");
}

#[test]
fn t2_f03_03_empty_or_whitespace_public_id_rejected() {
    for bad_id in ["", "   \t "] {
        let mut ev = fix_event_01().into_iter().next().expect("ev");
        ev.public_id = bad_id.to_string();
        assert_eq!(
            ev.validate().expect_err("empty public_id").code,
            EventErrorCode::BadRequest
        );
    }
}

#[test]
fn t2_f03_04_ten_thousand_arrival_fanout_over_uds() {
    let (_tmp, root) = init_short_root();
    let sock = sock_path(&root, "bus");
    let _srv = EventStoreMockServer::start_uds(&sock);

    let mut ev = fix_event_01().into_iter().next().expect("ev");
    ev.public_id = "ev-10k".to_string();
    let template = ev.arrivals[0].clone();
    ev.arrivals = (0..10_000usize)
        .map(|i| {
            let mut a = template.clone();
            a.public_id = format!("arr-{i:05}");
            a
        })
        .collect();

    match send_event_request_uds(
        &sock,
        "cli",
        &EventStoreRequest::UpsertEvents { events: vec![ev] },
    )
    .expect("upsert 10k")
    {
        EventStoreResponse::Upserted { count } => assert_eq!(count, 1),
        other => panic!("{other:?}"),
    }

    match send_event_request_uds(
        &sock,
        "cli",
        &EventStoreRequest::Query(EventQuery {
            event_ids: vec!["ev-10k".to_string()],
            include_arrivals: true,
            ..Default::default()
        }),
    )
    .expect("query 10k")
    {
        EventStoreResponse::Events { events, .. } => {
            assert_eq!(events[0].arrivals.len(), 10_000);
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn t2_f03_05_event_type_boundary_validation() {
    for valid_t in ["earthquake", "unknown", "Quarry Blast"] {
        let q = EventQuery {
            event_types: vec![valid_t.to_string()],
            ..Default::default()
        };
        q.validate().expect("valid QuakeML event_type");
        let f = EventSubscriptionFilter {
            event_types: vec![valid_t.to_string()],
            ..Default::default()
        };
        f.validate().expect("valid sub filter");
    }

    let bad_q = EventQuery {
        event_types: vec!["bogus type".to_string()],
        ..Default::default()
    };
    assert_eq!(
        bad_q.validate().expect_err("bogus query").code,
        EventErrorCode::BadRequest
    );
    let bad_f = EventSubscriptionFilter {
        event_types: vec!["bogus type".to_string()],
        ..Default::default()
    };
    assert_eq!(
        bad_f.validate().expect_err("bogus sub").code,
        EventErrorCode::BadRequest
    );
}

#[test]
fn t2_f04_01_event_ids_mutual_exclusion_vs_all_other_filters() {
    let mut combinations = Vec::new();
    let base = EventQuery {
        event_ids: vec!["ev-pref".to_string()],
        ..Default::default()
    };
    for mutator in [
        Box::new(|q: &mut EventQuery| q.start_time_ns = Some(1)) as Box<dyn Fn(&mut EventQuery)>,
        Box::new(|q: &mut EventQuery| q.end_time_ns = Some(10)),
        Box::new(|q: &mut EventQuery| {
            q.geo = Some(EventGeoFilter::BBox {
                min_lat: Some(0.0),
                max_lat: None,
                min_lon: None,
                max_lon: None,
            })
        }),
        Box::new(|q: &mut EventQuery| q.min_depth_km = Some(1.0)),
        Box::new(|q: &mut EventQuery| q.max_depth_km = Some(10.0)),
        Box::new(|q: &mut EventQuery| q.min_magnitude = Some(2.0)),
        Box::new(|q: &mut EventQuery| q.max_magnitude = Some(8.0)),
        Box::new(|q: &mut EventQuery| q.magnitude_type = Some("Mw".to_string())),
        Box::new(|q: &mut EventQuery| q.event_types = vec!["earthquake".to_string()]),
        Box::new(|q: &mut EventQuery| q.catalogs = vec!["NEIC".to_string()]),
        Box::new(|q: &mut EventQuery| q.contributors = vec!["US".to_string()]),
        Box::new(|q: &mut EventQuery| q.updated_after_ns = Some(1)),
        Box::new(|q: &mut EventQuery| q.limit = Some(5)),
        Box::new(|q: &mut EventQuery| q.offset = 1),
        Box::new(|q: &mut EventQuery| q.order_by = EventOrderBy::MagnitudeDesc),
    ] {
        let mut q = base.clone();
        mutator(&mut q);
        combinations.push(q);
    }

    for q in combinations {
        assert_eq!(
            q.validate().expect_err("must reject").code,
            EventErrorCode::BadRequest,
            "query={q:?}"
        );
    }
}

#[test]
fn t2_f04_02_antimeridian_bbox_matching() {
    let (_tmp, root) = init_short_root();
    let sock = sock_path(&root, "bus");
    let _srv = EventStoreMockServer::start_uds(&sock);

    let q = EventQuery {
        geo: Some(EventGeoFilter::BBox {
            min_lat: Some(-40.0),
            max_lat: Some(40.0),
            min_lon: Some(170.0),
            max_lon: Some(-170.0),
        }),
        ..Default::default()
    };
    match send_event_request_uds(&sock, "cli", &EventStoreRequest::Query(q)).expect("rpc") {
        EventStoreResponse::Events { events, .. } => {
            let ids: Vec<_> = events.iter().map(|e| e.public_id.as_str()).collect();
            assert_eq!(ids.len(), 2);
            assert!(ids.contains(&"ev-antimeridian-e"));
            assert!(ids.contains(&"ev-antimeridian-w"));
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn t2_f04_03_polar_radial_and_antipode_bounds() {
    let (_tmp, root) = init_short_root();
    let sock = sock_path(&root, "bus");
    let _srv = EventStoreMockServer::start_uds(&sock);

    let polar = EventQuery {
        geo: Some(EventGeoFilter::Radial {
            lat: 85.0,
            lon: 10.0,
            min_radius: None,
            max_radius: Some(10.0),
        }),
        ..Default::default()
    };
    match send_event_request_uds(&sock, "c", &EventStoreRequest::Query(polar)).expect("polar") {
        EventStoreResponse::Events { events, .. } => {
            assert_eq!(events.len(), 1);
            assert_eq!(events[0].public_id, "ev-polar");
        }
        other => panic!("{other:?}"),
    }

    let antipode = EventQuery {
        geo: Some(EventGeoFilter::Radial {
            lat: 0.0,
            lon: 0.0,
            min_radius: Some(0.0),
            max_radius: Some(180.0),
        }),
        ..Default::default()
    };
    match send_event_request_uds(&sock, "c", &EventStoreRequest::Query(antipode)).expect("anti") {
        EventStoreResponse::Events { events, .. } => assert_eq!(events.len(), fix_event_01().len()),
        other => panic!("{other:?}"),
    }

    let exact_zero = EventQuery {
        geo: Some(EventGeoFilter::Radial {
            lat: 0.0,
            lon: 0.0,
            min_radius: Some(0.0),
            max_radius: Some(0.0),
        }),
        ..Default::default()
    };
    match send_event_request_uds(&sock, "c", &EventStoreRequest::Query(exact_zero)).expect("zero") {
        EventStoreResponse::Events { events, .. } => {
            assert_eq!(events.len(), 1);
            assert_eq!(events[0].public_id, "ev-null-mag");
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn t2_f04_04_null_magnitude_last_and_tie_breaking() {
    let (_tmp, root) = init_short_root();
    let sock = sock_path(&root, "bus");
    let _srv = EventStoreMockServer::start_uds(&sock);

    for order_by in [EventOrderBy::MagnitudeDesc, EventOrderBy::MagnitudeAsc] {
        match send_event_request_uds(
            &sock,
            "c",
            &EventStoreRequest::Query(EventQuery {
                order_by,
                ..Default::default()
            }),
        )
        .expect("rpc")
        {
            EventStoreResponse::Events { events, .. } => {
                assert_eq!(
                    events.last().expect("non-empty").public_id,
                    "ev-null-mag",
                    "{order_by:?}"
                );
                let pos_a = events
                    .iter()
                    .position(|e| e.public_id == "ev-tie-a")
                    .expect("a");
                let pos_b = events
                    .iter()
                    .position(|e| e.public_id == "ev-tie-b")
                    .expect("b");
                assert!(
                    pos_a < pos_b,
                    "tie breaker must place ev-tie-a before ev-tie-b"
                );
            }
            other => panic!("{other:?}"),
        }
    }
}

#[test]
fn t2_f04_05_offset_limit_max_results_validation_and_pagination() {
    let (_tmp, root) = init_short_root();
    let sock = sock_path(&root, "bus");
    let _srv = EventStoreMockServer::start_uds(&sock);

    assert_eq!(
        EventQuery {
            limit: Some(0),
            ..Default::default()
        }
        .validate()
        .expect_err("limit=0")
        .code,
        EventErrorCode::BadRequest
    );
    assert_eq!(
        EventQuery {
            max_results: Some(0),
            ..Default::default()
        }
        .validate()
        .expect_err("max=0")
        .code,
        EventErrorCode::BadRequest
    );
    assert_eq!(
        EventQuery {
            limit: Some(101),
            max_results: Some(100),
            ..Default::default()
        }
        .validate()
        .expect_err("exceeds")
        .code,
        EventErrorCode::LimitExceeded
    );

    match send_event_request_uds(
        &sock,
        "c",
        &EventStoreRequest::Query(EventQuery {
            offset: u64::MAX,
            ..Default::default()
        }),
    )
    .expect("large offset")
    {
        EventStoreResponse::Events { events, .. } => assert!(events.is_empty()),
        other => panic!("{other:?}"),
    }
}

#[test]
fn t2_f04_06_inverted_range_bounds_rejected() {
    let queries = [
        EventQuery {
            start_time_ns: Some(200),
            end_time_ns: Some(100),
            ..Default::default()
        },
        EventQuery {
            min_depth_km: Some(20.0),
            max_depth_km: Some(10.0),
            ..Default::default()
        },
        EventQuery {
            min_magnitude: Some(6.0),
            max_magnitude: Some(4.0),
            ..Default::default()
        },
        EventQuery {
            geo: Some(EventGeoFilter::Radial {
                lat: 0.0,
                lon: 0.0,
                min_radius: Some(10.0),
                max_radius: Some(5.0),
            }),
            ..Default::default()
        },
    ];
    for q in queries {
        assert_eq!(
            q.validate().expect_err("inverted").code,
            EventErrorCode::BadRequest
        );
    }
}

#[test]
fn t2_f04_07_secondary_magnitude_filter_match() {
    let (_tmp, root) = init_short_root();
    let sock = sock_path(&root, "bus");
    let _srv = EventStoreMockServer::start_uds(&sock);

    let q = EventQuery {
        magnitude_type: Some("Mw".to_string()),
        min_magnitude: Some(5.0),
        ..Default::default()
    };
    match send_event_request_uds(&sock, "c", &EventStoreRequest::Query(q)).expect("rpc") {
        EventStoreResponse::Events { events, .. } => {
            assert!(events.iter().any(|e| e.public_id == "ev-pref"));
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn t2_f05_01_proto_major_mismatch_fails_fast() {
    let (s1, s2) = UnixStream::pair().expect("pair");
    let h = thread::spawn(move || {
        let mut srv = FrameConn::new(s1);
        let _ = srv.exchange_handshake(&Handshake::new("srv"));
    });
    let mut cli = FrameConn::new(s2);
    let err = cli
        .exchange_handshake(&Handshake::with_version(2, 0, "c"))
        .expect_err("major mismatch");
    assert!(matches!(
        err,
        IpcError::IncompatibleProtocol {
            expected_major: 2,
            found_major: 1,
            ..
        }
    ));
    let _ = h.join();
}

#[test]
fn t2_f05_02_proto_minor_forward_backward_compat() {
    let (s1, s2) = UnixStream::pair().expect("pair");
    let h = thread::spawn(move || {
        let mut srv = FrameConn::new(s1);
        srv.exchange_handshake(&Handshake::with_version(1, 0, "srv"))
    });
    let mut cli = FrameConn::new(s2);
    let peer = cli
        .exchange_handshake(&Handshake::with_version(1, 9, "cli"))
        .expect("minor differs OK");
    assert_eq!(peer.proto_minor, 0);
    h.join().expect("join").expect("srv ok");
}

#[test]
fn t2_f05_03_max_frame_payload_len_boundary() {
    let (s1, s2) = UnixStream::pair().expect("pair");
    let payload_ok = vec![0xABu8; MAX_FRAME_PAYLOAD_LEN];
    let payload_bad = vec![0xABu8; MAX_FRAME_PAYLOAD_LEN + 1];

    let h = thread::spawn(move || {
        let mut rx = FrameConn::new(s1);
        let frame = rx.recv_frame().expect("recv 16MiB");
        assert_eq!(frame.payload.len(), MAX_FRAME_PAYLOAD_LEN);
    });
    let mut tx = FrameConn::new(s2);
    tx.send_frame(&Frame {
        topic_id: TOPIC_EVENT,
        flags: FLAG_NONE,
        payload: payload_ok,
    })
    .expect("exact 16 MiB succeeds");
    h.join().expect("join");

    assert!(matches!(
        tx.send_frame(&Frame {
            topic_id: TOPIC_EVENT,
            flags: FLAG_NONE,
            payload: payload_bad,
        }),
        Err(IpcError::FrameTooLarge { .. })
    ));
}

#[test]
fn t2_f05_04_unknown_or_duplicate_unsubscribe_does_not_drop_connection() {
    let (_tmp, root) = init_short_root();
    let sock = sock_path(&root, "bus");
    let _srv = EventStoreMockServer::start_uds(&sock);

    let (mut conn, _) = connect_uds(&sock, &Handshake::new("sub")).expect("connect");
    let r1 = send_event_request(
        &mut conn,
        &EventStoreRequest::Unsubscribe {
            subscription_id: "nonexistent".to_string(),
        },
    );
    assert!(matches!(
        r1,
        Ok(EventStoreResponse::Unsubscribed)
            | Err(PluginSdkError::Event(EventIpcError {
                code: EventErrorCode::BadRequest,
                ..
            }))
    ));
    assert!(matches!(
        send_event_request(&mut conn, &EventStoreRequest::ListCatalogs).expect("still alive"),
        EventStoreResponse::Catalogs { .. }
    ));
}

#[test]
fn t2_f05_05_empty_filter_and_strict_seq_monotonicity() {
    let (_tmp, root) = init_short_root();
    let sock = sock_path(&root, "bus");
    let srv = EventStoreMockServer::start_uds(&sock);

    let (mut conn, _) = connect_uds(&sock, &Handshake::new("sub")).expect("connect");
    let _ = conn
        .get_ref()
        .set_read_timeout(Some(Duration::from_secs(2)));
    assert!(matches!(
        send_event_request(
            &mut conn,
            &EventStoreRequest::Subscribe {
                filter: EventSubscriptionFilter::default(),
            }
        )
        .expect("sub"),
        EventStoreResponse::Subscribed { .. }
    ));

    let template = fix_event_01().into_iter().next().expect("ev");
    for i in 1..=3usize {
        let mut ev = template.clone();
        ev.public_id = format!("ev-seq-{i}");
        srv.upsert_and_notify(vec![ev]);
    }

    let mut seqs = Vec::new();
    for _ in 0..3 {
        match recv_event_notification(&mut conn).expect("notif") {
            Some(EventBusNotification::EventUpserted { seq, .. }) => seqs.push(seq),
            other => panic!("{other:?}"),
        }
    }
    assert!(
        seqs.windows(2).all(|w| w[0] < w[1]),
        "non-monotonic {seqs:?}"
    );
}

#[test]
fn t2_f06_01_invalid_wire_magic_rejected() {
    let (mut s1, s2) = UnixStream::pair().expect("pair");
    s1.write_all(&[b'N', b'O', b'P', b'E', 0, 1, 0, 0, 0, 1, b'x'])
        .expect("write");
    let mut cli = FrameConn::new(s2);
    assert!(matches!(
        cli.exchange_handshake(&Handshake::new("c")),
        Err(IpcError::InvalidMagic([b'N', b'O', b'P', b'E']))
    ));
    drop(s1);
}

#[test]
fn t2_f06_02_handshake_client_name_length_boundary() {
    let (s1, s2) = UnixStream::pair().expect("pair");
    let h = thread::spawn(move || {
        let mut srv = FrameConn::new(s1);
        srv.exchange_handshake(&Handshake::new("srv"))
            .expect("1024 ok");
    });
    let mut cli = FrameConn::new(s2);
    cli.exchange_handshake(&Handshake::new("a".repeat(1024)))
        .expect("1024 ok");
    h.join().expect("join");

    let (mut bad_rx, _bad_tx) = UnixStream::pair().expect("pair");
    let mut dummy = FrameConn::new(&mut bad_rx);
    assert!(matches!(
        dummy.exchange_handshake(&Handshake::new("a".repeat(1025))),
        Err(IpcError::InvalidHandshake(_))
    ));
}

#[test]
fn t2_f06_03_uds_handshake_timeout_on_silent_server() {
    let (_tmp, root) = init_short_root();
    let sock = root.var_run_dir().join("silent.sock");
    let listener = bind_uds_listener(&sock).expect("bind");
    listener.set_nonblocking(false).expect("blocking");

    let srv = thread::spawn(move || {
        let (stream, _) = listener.accept().expect("accept");
        thread::sleep(Duration::from_millis(2500));
        drop(stream);
    });

    let start = Instant::now();
    let err = connect_uds(&sock, &Handshake::new("cli")).expect_err("must timeout");
    assert!(matches!(
        err,
        IpcError::Io(ref e) if matches!(e.kind(), ErrorKind::TimedOut | ErrorKind::WouldBlock)
    ));
    assert!(start.elapsed() >= Duration::from_secs(1));
    srv.join().expect("join");
}

#[test]
fn t2_f06_04_malformed_json_on_topic_event_returns_json_error() {
    let (s1, s2) = UnixStream::pair().expect("pair");
    let mut tx = FrameConn::new(s1);
    let mut rx = FrameConn::new(s2);
    tx.send_frame(&Frame {
        topic_id: TOPIC_EVENT,
        flags: FLAG_JSON,
        payload: b"{not valid json".to_vec(),
    })
    .expect("send");
    assert!(matches!(
        rx.recv_json::<EventStoreResponse>(),
        Err(IpcError::Json(_))
    ));
}

#[test]
fn t2_f06_05_truncated_frame_header_and_eof() {
    let (mut s1, s2) = UnixStream::pair().expect("pair");
    s1.write_all(&[0, 0, 5]).expect("3 bytes partial u32");
    drop(s1);
    let mut rx = FrameConn::new(s2);
    assert!(matches!(
        rx.recv_frame(),
        Err(IpcError::Io(ref e)) if e.kind() == ErrorKind::UnexpectedEof
    ));
}

#[test]
fn t3_01_capability_discovery_uds_query_catalogs_contributors() {
    let (_tmp, root) = init_short_root();
    let arc = build_plugin_tarball(
        _tmp.path(),
        "bus",
        mock_event_store_bin(),
        vec![CAPABILITY_EVENT_STORE],
        vec![],
        None,
    );
    assert!(
        run_cli(
            Some(root.path()),
            &["plugin", "install", arc.to_str().expect("utf8")]
        )
        .status
        .success()
    );

    let providers = discover_event_store_providers(&root).expect("discover");
    let _srv = EventStoreMockServer::start_uds(&providers[0].socket_path);
    assert!(matches!(
        send_event_request_uds(
            &providers[0].socket_path,
            "fdsnws",
            &EventStoreRequest::ListCatalogs
        )
        .expect("catalogs"),
        EventStoreResponse::Catalogs { .. }
    ));
    assert!(matches!(
        send_event_request_uds(
            &providers[0].socket_path,
            "fdsnws",
            &EventStoreRequest::ListContributors
        )
        .expect("contributors"),
        EventStoreResponse::Contributors { .. }
    ));
}

#[test]
fn t3_02_upsert_triggers_filtered_notification_and_persists_query() {
    let (_tmp, root) = init_short_root();
    let sock = sock_path(&root, "bus");
    let srv = EventStoreMockServer::start_uds(&sock);

    let (mut sub_conn, _) = connect_uds(&sock, &Handshake::new("sub")).expect("sub");
    let _ = sub_conn
        .get_ref()
        .set_read_timeout(Some(Duration::from_secs(2)));
    assert!(matches!(
        send_event_request(
            &mut sub_conn,
            &EventStoreRequest::Subscribe {
                filter: EventSubscriptionFilter {
                    min_magnitude: Some(4.5),
                    ..Default::default()
                }
            }
        )
        .expect("sub"),
        EventStoreResponse::Subscribed { .. }
    ));

    let template = fix_event_01().into_iter().next().expect("ev");
    let mut small = template.clone();
    small.public_id = "ev-small-30".to_string();
    small.magnitudes[0].value = 3.0;
    small.magnitudes.truncate(1);
    let mut big = template;
    big.public_id = "ev-big-52".to_string();
    big.magnitudes[0].value = 5.2;
    big.magnitudes.truncate(1);

    srv.upsert_and_notify(vec![small, big]);

    match recv_event_notification(&mut sub_conn).expect("notif") {
        Some(EventBusNotification::EventUpserted { event, .. }) => {
            assert_eq!(event.public_id, "ev-big-52");
        }
        other => panic!("{other:?}"),
    }
    let _ = sub_conn
        .get_ref()
        .set_read_timeout(Some(Duration::from_millis(120)));
    assert!(recv_event_notification(&mut sub_conn).is_err());

    match send_event_request_uds(
        &sock,
        "q",
        &EventStoreRequest::Query(EventQuery {
            event_ids: vec!["ev-small-30".to_string(), "ev-big-52".to_string()],
            ..Default::default()
        }),
    )
    .expect("query")
    {
        EventStoreResponse::Events { events, .. } => assert_eq!(events.len(), 2),
        other => panic!("{other:?}"),
    }
}

#[test]
fn t3_11_uds_vs_mtls_frame_conn_parity() {
    let (_tmp, root) = init_short_root();
    let sock = sock_path(&root, "bus");
    let _uds_srv = EventStoreMockServer::start_uds(&sock);
    let tls_srv = EventStoreMockServer::start_mtls();

    let bundle = test_mtls_bundle();
    let cli_cfg = tls_client_config_mtls(
        bundle.ca_cert_pem.as_bytes(),
        bundle.client_cert_pem.as_bytes(),
        bundle.client_key_pem.as_bytes(),
    )
    .expect("client cfg");
    let (mut uds_conn, _) = connect_uds(&sock, &Handshake::new("p1")).expect("uds");
    let (mut tls_conn, _) = connect_tls(
        &tls_srv.tls_addr().to_string(),
        "localhost",
        cli_cfg,
        &Handshake::new("p2"),
    )
    .expect("tls");

    let q = EventStoreRequest::Query(EventQuery {
        order_by: EventOrderBy::MagnitudeDesc,
        limit: Some(5),
        ..Default::default()
    });
    let r_uds = send_event_request(&mut uds_conn, &q).expect("uds query");
    let r_tls = send_event_request(&mut tls_conn, &q).expect("tls query");
    assert_eq!(r_uds, r_tls);

    let err_q = EventStoreRequest::Query(EventQuery {
        limit: Some(0),
        ..Default::default()
    });
    assert_eq!(
        send_event_request(&mut uds_conn, &err_q)
            .expect_err("uds err")
            .to_string(),
        send_event_request(&mut tls_conn, &err_q)
            .expect_err("tls err")
            .to_string()
    );
}

#[test]
fn t4_03_seismic_bulletin_query_and_live_pubsub_topic_event() {
    let (_tmp, root) = init_short_root();
    let sock = sock_path(&root, "bus");
    let srv = EventStoreMockServer::start_uds(&sock);

    let (mut sub, _) = connect_uds(&sock, &Handshake::new("fdsnws")).expect("sub");
    let _ = sub.get_ref().set_read_timeout(Some(Duration::from_secs(2)));
    assert!(matches!(
        send_event_request(
            &mut sub,
            &EventStoreRequest::Subscribe {
                filter: EventSubscriptionFilter {
                    min_magnitude: Some(4.0),
                    geo: Some(EventGeoFilter::BBox {
                        min_lat: Some(-30.0),
                        max_lat: Some(0.0),
                        min_lon: Some(170.0),
                        max_lon: Some(-170.0),
                    }),
                    include_arrivals: false,
                    ..Default::default()
                }
            }
        )
        .expect("sub"),
        EventStoreResponse::Subscribed { .. }
    ));

    let template = fix_event_01().into_iter().next().expect("ev");
    let mut m55_anti = template.clone();
    m55_anti.public_id = "ev-live-anti-55".to_string();
    m55_anti.origins.truncate(1);
    m55_anti.origins[0].latitude = -18.0;
    m55_anti.origins[0].longitude = 179.9;
    m55_anti.origins[0].is_preferred = true;
    m55_anti.preferred_origin_id = Some(m55_anti.origins[0].public_id.clone());
    m55_anti.magnitudes.truncate(1);
    m55_anti.magnitudes[0].value = 5.5;
    m55_anti.magnitudes[0].is_preferred = true;
    m55_anti.preferred_magnitude_id = Some(m55_anti.magnitudes[0].public_id.clone());

    let mut m23_quarry = template;
    m23_quarry.public_id = "ev-live-quarry-23".to_string();
    m23_quarry.event_type = Some("quarry blast".to_string());
    m23_quarry.magnitudes[0].value = 2.3;
    m23_quarry.magnitudes.truncate(1);

    srv.upsert_and_notify(vec![m23_quarry, m55_anti]);
    srv.delete_and_notify("ev-live-anti-55");
    srv.send_heartbeat();

    match recv_event_notification(&mut sub).expect("n1") {
        Some(EventBusNotification::EventUpserted { event, .. }) => {
            assert_eq!(event.public_id, "ev-live-anti-55");
            assert!(event.arrivals.is_empty());
        }
        other => panic!("{other:?}"),
    }
    match recv_event_notification(&mut sub).expect("n2") {
        Some(EventBusNotification::EventDeleted { public_id, .. }) => {
            assert_eq!(public_id, "ev-live-anti-55");
        }
        other => panic!("{other:?}"),
    }
    assert!(matches!(
        recv_event_notification(&mut sub).expect("n3"),
        Some(EventBusNotification::Heartbeat { .. })
    ));

    match send_event_request_uds(
        &sock,
        "fdsnws",
        &EventStoreRequest::Query(EventQuery {
            order_by: EventOrderBy::MagnitudeDesc,
            include_arrivals: true,
            limit: Some(3),
            offset: 0,
            ..Default::default()
        }),
    )
    .expect("query")
    {
        EventStoreResponse::Events { events, .. } => {
            assert_eq!(events.len(), 3);
            assert_eq!(events[0].public_id, "ev-antimeridian-e");
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn t5_ipc_wire_fuzz_and_partial_reads() {
    let frame = Frame {
        topic_id: TOPIC_EVENT,
        flags: FLAG_JSON,
        payload: br#"{"op":"list_catalogs"}"#.to_vec(),
    };
    let mut wire = Vec::new();
    frame.write_to(&mut wire).expect("encode");

    struct OneByteReader<'a>(&'a [u8]);
    impl<'a> std::io::Read for OneByteReader<'a> {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            if self.0.is_empty() || buf.is_empty() {
                return Ok(0);
            }
            buf[0] = self.0[0];
            self.0 = &self.0[1..];
            Ok(1)
        }
    }
    assert_eq!(
        Frame::read_from(&mut OneByteReader(&wire)).expect("1-byte chunk read"),
        frame
    );

    let mut bad_utf8_hs = Vec::new();
    bad_utf8_hs.extend_from_slice(&IPC_MAGIC);
    bad_utf8_hs.extend_from_slice(&1u16.to_be_bytes());
    bad_utf8_hs.extend_from_slice(&0u16.to_be_bytes());
    bad_utf8_hs.extend_from_slice(&2u16.to_be_bytes());
    bad_utf8_hs.extend_from_slice(&[0xFF, 0xFE]);
    assert!(matches!(
        Handshake::read_from(&mut bad_utf8_hs.as_slice()),
        Err(IpcError::InvalidHandshake(_))
    ));

    assert!(matches!(
        Frame::read_from(&mut u32::MAX.to_be_bytes().as_slice()),
        Err(IpcError::FrameTooLarge { .. })
    ));

    for small in [0u32, 1u32, 2u32] {
        assert!(matches!(
            Frame::read_from(&mut small.to_be_bytes().as_slice()),
            Err(IpcError::MalformedFrame(_))
        ));
    }

    let (_tmp, root) = init_short_root();
    let sock = root.var_run_dir().join("topic-fuzz.sock");
    let listener = bind_uds_listener(&sock).expect("bind");
    listener.set_nonblocking(false).expect("blocking");
    let h = thread::spawn(move || {
        let mut handler = RecordingHandler::default();
        let (stream, _) = listener.accept().expect("accept");
        let (mut conn, _) = accept_uds(stream, &Handshake::new("srv")).expect("hs");
        let _ = serve_event_connection(&mut conn, &mut handler);
    });
    let (mut cli, _) = connect_uds(&sock, &Handshake::new("cli")).expect("conn");
    cli.send_frame(&Frame {
        topic_id: 999,
        flags: FLAG_NONE,
        payload: Vec::new(),
    })
    .expect("send unknown topic");
    let err_frame = cli.recv_frame().expect("error frame");
    assert_eq!(err_frame.flags & FLAG_ERROR, FLAG_ERROR);
    drop(cli);
    h.join().expect("srv clean exit");
}

fn open_fd_count() -> usize {
    fs::read_dir("/proc/self/fd")
        .expect("/proc/self/fd")
        .count()
}

#[test]
fn t5_500_uds_and_mtls_frame_conn_cycles_no_fd_leak() {
    let (_tmp, root) = init_short_root();
    let sock = sock_path(&root, "bus");
    let _uds_srv = EventStoreMockServer::start_uds(&sock);
    let tls_srv = EventStoreMockServer::start_mtls();
    let tls_addr = tls_srv.tls_addr().to_string();
    let bundle = test_mtls_bundle();
    let cli_cfg = tls_client_config_mtls(
        bundle.ca_cert_pem.as_bytes(),
        bundle.client_cert_pem.as_bytes(),
        bundle.client_key_pem.as_bytes(),
    )
    .expect("client cfg");

    let _ = send_event_request_uds(&sock, "w", &EventStoreRequest::ListCatalogs).expect("warm");
    let (mut w_tls, _) = connect_tls(
        &tls_addr,
        "localhost",
        Arc::clone(&cli_cfg),
        &Handshake::new("w"),
    )
    .expect("warm tls");
    let _ = send_event_request(&mut w_tls, &EventStoreRequest::ListCatalogs).expect("warm tls rpc");
    drop(w_tls);

    let baseline = open_fd_count();
    for i in 0..250usize {
        assert!(matches!(
            send_event_request_uds(&sock, "cycle", &EventStoreRequest::ListCatalogs).expect("uds"),
            EventStoreResponse::Catalogs { .. }
        ));
        let (mut c, _) = connect_tls(
            &tls_addr,
            "localhost",
            Arc::clone(&cli_cfg),
            &Handshake::new("cycle"),
        )
        .unwrap_or_else(|e| panic!("tls cycle {i} failed: {e}"));
        assert!(matches!(
            send_event_request(&mut c, &EventStoreRequest::ListContributors).expect("tls rpc"),
            EventStoreResponse::Contributors { .. }
        ));
    }

    let deadline = Instant::now() + Duration::from_secs(5);
    let mut after = open_fd_count();
    while after > baseline + 8 && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(20));
        after = open_fd_count();
    }
    assert!(
        after <= baseline + 8,
        "FD leak detected: baseline={baseline}, after={after}"
    );
}
