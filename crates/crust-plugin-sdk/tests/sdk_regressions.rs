//! Regression tests for confirmed SDK bugs (control-loop starvation, socket cleanup identity,
//! oversized event responses, filter/sort edge cases). Real `UnixStream`s, no mocks.

use std::io::Write;
use std::os::unix::net::UnixStream;
use std::thread;
use std::time::{Duration, Instant};

use crust_config::{CrustRoot, init_root};
use crust_ipc::{Handshake, connect_uds};
use crust_plugin_sdk::*;
use tempfile::TempDir;

fn setup(name: &str) -> (TempDir, PluginRuntime) {
    let dir = TempDir::new().unwrap();
    let root = CrustRoot::from_path(dir.path()).unwrap();
    init_root(&root).unwrap();
    let ctx = PluginContext::load_with_root(root, name).unwrap();
    (dir, PluginRuntime::new(ctx).unwrap())
}

/// Idle (silent) clients used to stall the single-threaded control loop for 2 s per read, so a
/// supervisor `Health` probe (500 ms timeout) failed while three of them were connected.
#[test]
fn idle_connections_do_not_starve_health_probe() {
    let (_d, mut rt) = setup("stall");
    rt.bind().unwrap();
    let sock = rt.socket_path().to_path_buf();
    let handle = rt.shutdown_handle();
    let run = thread::spawn(move || {
        let _ = rt.run();
    });
    thread::sleep(Duration::from_millis(100));
    let _idle: Vec<UnixStream> = (0..3)
        .map(|_| UnixStream::connect(&sock).unwrap())
        .collect();
    thread::sleep(Duration::from_millis(100));
    let probe = send_control_request_with_timeout(
        &sock,
        "crustcompd",
        &ControlRequest::Health,
        Duration::from_millis(500),
    );
    handle.request_shutdown();
    let _ = run.join();
    assert!(
        probe.is_ok(),
        "Health probe starved by idle connections: {probe:?}"
    );
}

/// A client that finishes the handshake and then drips one byte/second of a frame used to keep
/// `run()` inside `handle_connection` (timeouts were per read), ignoring `request_shutdown`.
#[test]
fn shutdown_is_honoured_while_a_slow_client_drips_a_frame() {
    let (_d, mut rt) = setup("drip");
    rt.bind().unwrap();
    let sock = rt.socket_path().to_path_buf();
    let handle = rt.shutdown_handle();
    let run = thread::spawn(move || {
        let t = Instant::now();
        let _ = rt.run();
        t.elapsed()
    });
    thread::sleep(Duration::from_millis(200));
    let (conn, _) = connect_uds(&sock, &Handshake::new("slow")).unwrap();
    let mut s = conn.get_ref().try_clone().unwrap();
    // header: body_len = 3 + 100, topic 1 (control req), flags JSON; then 1 byte / 1 s.
    let mut hdr = Vec::new();
    hdr.extend_from_slice(&103u32.to_be_bytes());
    hdr.extend_from_slice(&1u16.to_be_bytes());
    hdr.push(1);
    s.write_all(&hdr).unwrap();
    thread::sleep(Duration::from_millis(500));
    handle.request_shutdown();
    let dripper = thread::spawn(move || {
        for _ in 0..12 {
            if s.write_all(b" ").is_err() {
                break;
            }
            thread::sleep(Duration::from_secs(1));
        }
        drop(conn);
    });
    let elapsed = run.join().unwrap();
    let _ = dripper.join();
    assert!(
        elapsed < Duration::from_secs(4),
        "shutdown delayed by slow client: {elapsed:?}"
    );
}

/// Dropping an old runtime used to unlink the socket path unconditionally, deleting the socket
/// that a newer runtime had bound at the same path.
#[test]
fn dropping_stale_runtime_keeps_newer_runtimes_socket() {
    let dir = TempDir::new().unwrap();
    let root = CrustRoot::from_path(dir.path()).unwrap();
    init_root(&root).unwrap();
    let new = |root: &CrustRoot| {
        PluginRuntime::new(PluginContext::load_with_root(root.clone(), "dup").unwrap()).unwrap()
    };
    let mut a = new(&root);
    a.bind().unwrap();
    let mut b = new(&root);
    b.bind().unwrap(); // takes over the path
    let sock = b.socket_path().to_path_buf();
    drop(a);
    assert!(
        sock.exists(),
        "dropping the old runtime removed the live runtime's socket"
    );
    drop(b);
    assert!(
        !sock.exists(),
        "the owning runtime must still clean up its own socket"
    );
}
