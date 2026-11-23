#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used))]

//! Dual-plane versioned IPC primitives (`UDS`, `mmap shm://` ringbuffer, and `TLS` framing).

mod error;
mod protocol;
mod shm;
mod transport;

pub use error::IpcError;
pub use protocol::{
    FLAG_ERROR, FLAG_JSON, FLAG_NONE, Frame, Handshake, IPC_MAGIC, IPC_PROTO_MAJOR,
    IPC_PROTO_MINOR, MAX_FRAME_PAYLOAD_LEN, TOPIC_CONTROL_REQ, TOPIC_CONTROL_RESP, TOPIC_EVENT,
    TOPIC_HEARTBEAT, TOPIC_WAVEFORM,
};
pub use shm::{ReadOutcome, ShmRingReader, ShmRingWriter, parse_shm_uri};
pub use transport::{
    FrameConn, accept_tls, accept_uds, connect_tls, connect_uds, tls_client_config_from_ca_pem,
    tls_server_config_from_pem,
};

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;
    use std::os::unix::net::UnixListener;
    use std::thread;
    use tempfile::TempDir;

    #[test]
    fn uds_handshake_major_mismatch_fails_fast_and_minor_mismatch_succeeds() {
        let dir = TempDir::new().expect("tempdir");
        let sock_path = dir.path().join("ipc.sock");
        let listener = UnixListener::bind(&sock_path).expect("bind uds");

        let server = thread::spawn(move || {
            let (stream1, _) = listener.accept().expect("accept 1");
            let res1 = accept_uds(stream1, &Handshake::new("server"));
            assert!(
                matches!(
                    res1,
                    Err(IpcError::IncompatibleProtocol {
                        expected_major: 1,
                        found_major: 2,
                        ..
                    })
                ),
                "expected IncompatibleProtocol on major mismatch, got {res1:?}"
            );

            let (stream2, _) = listener.accept().expect("accept 2");
            let (mut conn2, peer2) =
                accept_uds(stream2, &Handshake::new("server")).expect("accept minor diff");
            assert_eq!(peer2.proto_major, 1);
            assert_eq!(peer2.proto_minor, 3);
            let frame = conn2.recv_frame().expect("recv frame");
            assert_eq!(frame.topic_id, TOPIC_WAVEFORM);
            assert_eq!(frame.payload, b"mseed-bytes");
        });

        let err = connect_uds(&sock_path, &Handshake::with_version(2, 0, "bad-client"));
        assert!(
            matches!(
                err,
                Err(IpcError::IncompatibleProtocol {
                    expected_major: 2,
                    found_major: 1,
                    ..
                })
            ),
            "client should fail fast on major mismatch, got {err:?}"
        );

        let (mut conn, peer) =
            connect_uds(&sock_path, &Handshake::with_version(1, 3, "good-client"))
                .expect("minor diff should succeed");
        assert_eq!(peer.client_name, "server");
        conn.send_frame(&Frame {
            topic_id: TOPIC_WAVEFORM,
            flags: FLAG_NONE,
            payload: b"mseed-bytes".to_vec(),
        })
        .expect("send frame");

        server.join().expect("server thread");
    }

    #[test]
    fn tls_loopback_uses_same_frame_conn_abstraction() {
        let cert = rcgen::generate_simple_self_signed(vec!["localhost".to_string()])
            .expect("generate self-signed cert");
        let cert_pem = cert.cert.pem();
        let key_pem = cert.key_pair.serialize_pem();

        let server_cfg = tls_server_config_from_pem(cert_pem.as_bytes(), key_pem.as_bytes())
            .expect("server tls config");
        let client_cfg =
            tls_client_config_from_ca_pem(cert_pem.as_bytes()).expect("client tls config");

        let listener = TcpListener::bind("127.0.0.1:0").expect("bind tcp");
        let addr = listener.local_addr().expect("local addr").to_string();

        let server = thread::spawn(move || {
            let (tcp, _) = listener.accept().expect("accept tcp");
            let (mut conn, peer) =
                accept_tls(tcp, server_cfg, &Handshake::new("tls-server")).expect("accept tls");
            assert_eq!(peer.client_name, "tls-client");
            let frame = conn.recv_frame().expect("recv tls frame");
            assert_eq!(frame.topic_id, TOPIC_EVENT);
            assert_eq!(frame.payload, b"pick-event");
            conn.send_frame(&Frame {
                topic_id: TOPIC_CONTROL_RESP,
                flags: FLAG_JSON,
                payload: br#"{"ok":true}"#.to_vec(),
            })
            .expect("send tls reply");
        });

        let (mut conn, peer) = connect_tls(
            &addr,
            "localhost",
            client_cfg,
            &Handshake::new("tls-client"),
        )
        .expect("connect tls");
        assert_eq!(peer.client_name, "tls-server");
        conn.send_frame(&Frame {
            topic_id: TOPIC_EVENT,
            flags: FLAG_NONE,
            payload: b"pick-event".to_vec(),
        })
        .expect("send tls frame");
        let reply = conn.recv_frame().expect("recv tls reply");
        assert_eq!(reply.topic_id, TOPIC_CONTROL_RESP);
        assert_eq!(reply.payload, br#"{"ok":true}"#);

        server.join().expect("server join");
    }

    #[test]
    fn shm_ring_lock_free_read_and_overrun_gap_detection() {
        let dir = TempDir::new().expect("tempdir");
        let shm_path = dir.path().join("waveforms.shm");
        let uri = format!("shm://{}", shm_path.display());
        assert_eq!(parse_shm_uri(&uri).expect("parse shm uri"), shm_path);

        let mut writer = ShmRingWriter::create(&shm_path, 4, 256).expect("create shm ring");
        let mut reader = ShmRingReader::open(&shm_path).expect("open shm reader");

        assert_eq!(reader.try_read().expect("empty read"), ReadOutcome::Empty);

        writer
            .write_frame(&Frame {
                topic_id: TOPIC_WAVEFORM,
                flags: FLAG_NONE,
                payload: b"pkt-0".to_vec(),
            })
            .expect("write 0");
        writer
            .write_frame(&Frame {
                topic_id: TOPIC_WAVEFORM,
                flags: FLAG_NONE,
                payload: b"pkt-1".to_vec(),
            })
            .expect("write 1");

        match reader.try_read().expect("read 0") {
            ReadOutcome::Frame(f) => assert_eq!(f.payload, b"pkt-0"),
            other => panic!("expected frame 0, got {other:?}"),
        }
        match reader.try_read().expect("read 1") {
            ReadOutcome::Frame(f) => assert_eq!(f.payload, b"pkt-1"),
            other => panic!("expected frame 1, got {other:?}"),
        }
        assert_eq!(reader.try_read().expect("empty"), ReadOutcome::Empty);

        // Overrun the 4-slot ring without reading (writes 2..10, keeping 6..10 in 4 slots)
        for i in 2..10u32 {
            writer
                .write_frame(&Frame {
                    topic_id: TOPIC_WAVEFORM,
                    flags: FLAG_NONE,
                    payload: format!("pkt-{i}").into_bytes(),
                })
                .expect("write overrun");
        }

        match reader.try_read().expect("overrun check") {
            ReadOutcome::OverrunGap { missed } => assert_eq!(missed, 4),
            other => panic!("expected OverrunGap, got {other:?}"),
        }

        // Next 4 reads recover frames 6..10 cleanly
        for i in 6..10u32 {
            match reader.try_read().expect("read recovered") {
                ReadOutcome::Frame(f) => assert_eq!(f.payload, format!("pkt-{i}").as_bytes()),
                other => panic!("expected pkt-{i}, got {other:?}"),
            }
        }
        assert_eq!(reader.try_read().expect("caught up"), ReadOutcome::Empty);
    }
}
