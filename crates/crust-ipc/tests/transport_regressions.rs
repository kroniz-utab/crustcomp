//! Regression tests for transport-level defects found in the crust-ipc audit.
//! Real sockets only (`UnixStream::pair`, UDS listeners, TLS over TCP loopback).

use std::io::{ErrorKind, Write};
use std::net::TcpListener;
use std::os::unix::net::UnixStream;
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use tempfile::TempDir;

use crust_ipc::{
    FLAG_JSON, FLAG_NONE, Frame, FrameConn, Handshake, IpcError, TOPIC_EVENT, accept_tls,
    bind_uds_listener, connect_tls_with_timeout, connect_uds_with_timeout,
    tls_client_config_from_ca_pem, tls_server_config_from_pem,
};

/// Upper bound for anything that should complete "immediately" even on a loaded host.
const GENEROUS: Duration = Duration::from_secs(30);

fn is_timeout(err: &IpcError) -> bool {
    matches!(err, IpcError::Io(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut))
}

fn sample_frame() -> Frame {
    Frame {
        topic_id: TOPIC_EVENT,
        flags: FLAG_JSON,
        payload: (0..64u8).collect(),
    }
}

fn wire_bytes(frame: &Frame) -> Vec<u8> {
    let mut wire = Vec::new();
    frame.write_to(&mut wire).unwrap();
    wire
}

/// Poll `recv` like a subscriber loop: retry on timeout, signalling `timed_out` on the first one.
fn poll_until_frame(
    mut recv: impl FnMut() -> Result<Option<Frame>, IpcError>,
    timed_out: &mpsc::Sender<()>,
) -> (Result<Option<Frame>, IpcError>, usize) {
    let mut timeouts = 0;
    loop {
        match recv() {
            Err(e) if is_timeout(&e) => {
                timeouts += 1;
                let _ = timed_out.send(());
            }
            other => return (other, timeouts),
        }
    }
}

// ---------------------------------------------------------------------------------------------
// I2: a read timeout in the middle of a frame must not discard already-consumed bytes.
// ---------------------------------------------------------------------------------------------

fn mid_frame_timeout_roundtrip(split: usize, use_try_recv: bool) {
    let (a, b) = UnixStream::pair().unwrap();
    b.set_read_timeout(Some(Duration::from_millis(100)))
        .unwrap();
    let mut rx = FrameConn::new(b);
    let frame = sample_frame();
    let wire = wire_bytes(&frame);
    let (first, second) = (wire[..split].to_vec(), wire[split..].to_vec());

    let (timed_out_tx, timed_out_rx) = mpsc::channel();
    let writer = thread::spawn(move || {
        let mut a = a;
        a.write_all(&first).unwrap();
        // Only finish the frame once the reader has actually timed out mid-frame.
        timed_out_rx
            .recv_timeout(GENEROUS)
            .expect("reader never timed out");
        a.write_all(&second).unwrap();
    });

    let (got, timeouts) = poll_until_frame(
        || {
            if use_try_recv {
                rx.try_recv_frame()
            } else {
                rx.recv_frame().map(Some)
            }
        },
        &timed_out_tx,
    );
    writer.join().unwrap();
    assert!(timeouts >= 1, "reader must observe a timeout mid-frame");
    assert_eq!(got.expect("frame must decode after resume"), Some(frame));
}

#[test]
fn try_recv_frame_resumes_after_timeout_inside_payload() {
    mid_frame_timeout_roundtrip(7 + 10, true);
}

#[test]
fn try_recv_frame_resumes_after_timeout_inside_header() {
    mid_frame_timeout_roundtrip(2, true);
}

#[test]
fn recv_frame_resumes_after_timeout_inside_payload() {
    mid_frame_timeout_roundtrip(7 + 10, false);
}

#[test]
fn recv_frame_resumes_after_timeout_inside_header() {
    mid_frame_timeout_roundtrip(5, false);
}

#[test]
fn recv_frame_resumes_after_timeout_between_header_and_payload() {
    mid_frame_timeout_roundtrip(7, false);
}

struct TlsPair {
    server_cfg: std::sync::Arc<rustls::ServerConfig>,
    client_cfg: std::sync::Arc<rustls::ClientConfig>,
    listener: TcpListener,
    addr: String,
}

fn tls_pair() -> TlsPair {
    let cert = rcgen::generate_simple_self_signed(vec!["localhost".to_string()]).unwrap();
    let cert_pem = cert.cert.pem();
    let key_pem = cert.key_pair.serialize_pem();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    TlsPair {
        server_cfg: tls_server_config_from_pem(cert_pem.as_bytes(), key_pem.as_bytes()).unwrap(),
        client_cfg: tls_client_config_from_ca_pem(cert_pem.as_bytes()).unwrap(),
        listener,
        addr,
    }
}

#[test]
fn tls_try_recv_frame_resumes_after_timeout_inside_payload() {
    let t = tls_pair();
    let frame = sample_frame();
    let wire = wire_bytes(&frame);
    let (first, second) = (wire[..7 + 10].to_vec(), wire[7 + 10..].to_vec());
    let (timed_out_tx, timed_out_rx) = mpsc::channel();

    let server = thread::spawn(move || {
        let (tcp, _) = t.listener.accept().unwrap();
        let (mut conn, _) = accept_tls(tcp, t.server_cfg, &Handshake::new("srv")).unwrap();
        conn.get_mut().write_all(&first).unwrap();
        conn.get_mut().flush().unwrap();
        timed_out_rx
            .recv_timeout(GENEROUS)
            .expect("client never timed out");
        conn.get_mut().write_all(&second).unwrap();
        conn.get_mut().flush().unwrap();
        // Keep the connection open until the client has read the frame.
        let _ = timed_out_rx.recv_timeout(GENEROUS);
        conn
    });
    let (mut conn, _) = connect_tls_with_timeout(
        &t.addr,
        "localhost",
        t.client_cfg,
        &Handshake::new("cli"),
        Duration::from_millis(100),
    )
    .unwrap();
    let (got, timeouts) = poll_until_frame(|| conn.try_recv_frame(), &timed_out_tx);
    drop(timed_out_tx);
    let _ = server.join();
    assert!(timeouts >= 1, "client must observe a timeout mid-frame");
    assert_eq!(got.expect("frame must decode after resume"), Some(frame));
}

// ---------------------------------------------------------------------------------------------
// I7: over TLS a peer that drops without close_notify at a frame boundary is a clean EOF.
// ---------------------------------------------------------------------------------------------

#[test]
fn tls_peer_dropping_at_frame_boundary_is_clean_eof() {
    let t = tls_pair();
    let server = thread::spawn(move || {
        let (tcp, _) = t.listener.accept().unwrap();
        let (mut conn, _) = accept_tls(tcp, t.server_cfg, &Handshake::new("srv")).unwrap();
        conn.send_frame(&Frame {
            topic_id: TOPIC_EVENT,
            flags: FLAG_NONE,
            payload: b"bye".to_vec(),
        })
        .unwrap();
        // Dropped without close_notify.
    });
    let (mut conn, _) = connect_tls_with_timeout(
        &t.addr,
        "localhost",
        t.client_cfg,
        &Handshake::new("cli"),
        GENEROUS,
    )
    .unwrap();
    assert!(conn.try_recv_frame().unwrap().is_some());
    server.join().unwrap();
    let res = conn.try_recv_frame();
    assert!(matches!(res, Ok(None)), "expected Ok(None), got {res:?}");
}

#[test]
fn tls_peer_dropping_mid_frame_is_still_an_error() {
    let t = tls_pair();
    let server = thread::spawn(move || {
        let (tcp, _) = t.listener.accept().unwrap();
        let (mut conn, _) = accept_tls(tcp, t.server_cfg, &Handshake::new("srv")).unwrap();
        // Two bytes of a length prefix, then drop.
        conn.get_mut().write_all(&[0, 0]).unwrap();
        conn.get_mut().flush().unwrap();
    });
    let (mut conn, _) = connect_tls_with_timeout(
        &t.addr,
        "localhost",
        t.client_cfg,
        &Handshake::new("cli"),
        GENEROUS,
    )
    .unwrap();
    server.join().unwrap();
    let res = conn.try_recv_frame();
    assert!(
        matches!(&res, Err(IpcError::Io(e)) if e.kind() == ErrorKind::UnexpectedEof),
        "truncated frame must stay an UnexpectedEof error, got {res:?}"
    );
}

// ---------------------------------------------------------------------------------------------
// I4: bind_uds_listener must not unlink a live socket or a non-socket file.
// ---------------------------------------------------------------------------------------------

#[test]
fn bind_refuses_to_steal_a_live_listener_socket() {
    let dir = TempDir::new().unwrap();
    let sock = dir.path().join("live.sock");
    let live = bind_uds_listener(&sock).unwrap();
    let err = bind_uds_listener(&sock).expect_err("second bind on a live socket must fail");
    assert!(
        matches!(&err, IpcError::Io(e) if e.kind() == ErrorKind::AddrInUse),
        "expected AddrInUse, got {err:?}"
    );
    // The original listener is still the one reachable at the path.
    let _client = UnixStream::connect(&sock).expect("live listener must stay reachable");
    assert!(live.accept().is_ok());
}

#[test]
fn bind_refuses_to_delete_a_regular_file() {
    let dir = TempDir::new().unwrap();
    let file = dir.path().join("precious.db");
    std::fs::write(&file, b"data").unwrap();
    let err = bind_uds_listener(&file).expect_err("regular file must not be replaced");
    assert!(
        matches!(&err, IpcError::Io(e) if matches!(e.kind(), ErrorKind::AlreadyExists | ErrorKind::InvalidInput)),
        "unexpected error {err:?}"
    );
    assert_eq!(std::fs::read(&file).unwrap(), b"data");
}

#[test]
fn bind_refuses_to_replace_a_symlink() {
    let dir = TempDir::new().unwrap();
    let target = dir.path().join("target.txt");
    std::fs::write(&target, b"data").unwrap();
    let link = dir.path().join("link.sock");
    std::os::unix::fs::symlink(&target, &link).unwrap();
    bind_uds_listener(&link).expect_err("symlink must not be replaced");
    assert_eq!(std::fs::read(&target).unwrap(), b"data");
    assert!(
        std::fs::symlink_metadata(&link)
            .unwrap()
            .file_type()
            .is_symlink()
    );
}

/// A SIGKILLed process leaves its socket file behind with nobody listening; dropping a std
/// `UnixListener` (which never unlinks) leaves exactly the same filesystem state.
#[test]
fn bind_reclaims_a_stale_socket_left_by_a_killed_process() {
    let dir = TempDir::new().unwrap();
    let sock = dir.path().join("stale.sock");
    drop(std::os::unix::net::UnixListener::bind(&sock).unwrap());
    assert!(sock.exists(), "dead listener must leave its socket file");

    let listener = bind_uds_listener(&sock).expect("stale socket must be reclaimed");
    let _client = UnixStream::connect(&sock).unwrap();
    assert!(listener.accept().is_ok());
}

// ---------------------------------------------------------------------------------------------
// I6: connect timeouts must also bound connect(2) when the listener's accept queue is full.
// ---------------------------------------------------------------------------------------------

/// Pending connections that fill a never-accepting listener's backlog; fds closed on drop.
struct FullBacklog(Vec<libc::c_int>);

impl Drop for FullBacklog {
    fn drop(&mut self) {
        for fd in &self.0 {
            // SAFETY: each fd was returned by `socket(2)` below and is closed exactly once.
            unsafe { libc::close(*fd) };
        }
    }
}

fn fill_accept_queue(sock: &std::path::Path) -> FullBacklog {
    use std::os::unix::ffi::OsStrExt;
    let mut addr: libc::sockaddr_un = unsafe { std::mem::zeroed() };
    addr.sun_family = libc::AF_UNIX as _;
    for (i, b) in sock.as_os_str().as_bytes().iter().enumerate() {
        addr.sun_path[i] = *b as _;
    }
    let mut guard = FullBacklog(Vec::new());
    loop {
        // SAFETY: plain syscalls on a fresh fd and a zero-initialised, NUL-terminated sockaddr_un.
        let fd = unsafe { libc::socket(libc::AF_UNIX, libc::SOCK_STREAM | libc::SOCK_NONBLOCK, 0) };
        assert!(fd >= 0);
        let rc = unsafe {
            libc::connect(
                fd,
                (&raw const addr).cast(),
                std::mem::size_of::<libc::sockaddr_un>() as _,
            )
        };
        if rc != 0 {
            unsafe { libc::close(fd) };
            return guard; // EAGAIN: queue full
        }
        guard.0.push(fd);
        assert!(guard.0.len() < 100_000, "accept queue never filled");
    }
}

#[test]
fn connect_uds_with_timeout_is_bounded_when_accept_queue_is_full() {
    let dir = TempDir::new().unwrap();
    let sock = dir.path().join("hung.sock");
    let _listener = bind_uds_listener(&sock).unwrap(); // never accepts
    let _backlog = fill_accept_queue(&sock);

    let (tx, rx) = mpsc::channel();
    let path = sock.clone();
    thread::spawn(move || {
        let start = Instant::now();
        let res =
            connect_uds_with_timeout(&path, &Handshake::new("probe"), Duration::from_millis(300));
        let _ = tx.send((res.map(|_| ()), start.elapsed()));
    });
    let (res, took) = rx
        .recv_timeout(Duration::from_secs(20))
        .expect("connect_uds_with_timeout(300ms) blocked on a full accept queue");
    assert!(
        matches!(&res, Err(IpcError::Io(e)) if e.kind() == ErrorKind::TimedOut),
        "expected TimedOut, got {res:?}"
    );
    assert!(took < Duration::from_secs(10), "took {took:?}");
}

#[test]
fn bind_reports_addr_in_use_for_live_listener_with_full_accept_queue() {
    let dir = TempDir::new().unwrap();
    let sock = dir.path().join("hung.sock");
    let _listener = bind_uds_listener(&sock).unwrap();
    let _backlog = fill_accept_queue(&sock);

    let (tx, rx) = mpsc::channel();
    let path = sock.clone();
    thread::spawn(move || {
        let _ = tx.send(bind_uds_listener(&path).map(|_| ()));
    });
    let res = rx
        .recv_timeout(Duration::from_secs(20))
        .expect("bind_uds_listener blocked probing a listener with a full accept queue");
    assert!(
        matches!(&res, Err(IpcError::Io(e)) if e.kind() == ErrorKind::AddrInUse),
        "expected AddrInUse, got {res:?}"
    );
}
