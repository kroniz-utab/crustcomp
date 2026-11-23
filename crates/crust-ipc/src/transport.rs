use std::io::{BufReader, Read, Write};
use std::net::TcpStream;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::sync::Arc;

use rustls::pki_types::ServerName;
use rustls::{
    ClientConfig, ClientConnection, RootCertStore, ServerConfig, ServerConnection, StreamOwned,
};
use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::error::IpcError;
use crate::protocol::{FLAG_JSON, Frame, Handshake};

/// Transport-agnostic framed IPC connection over any `std::io::{Read, Write}` stream
/// (such as `UnixStream` or `rustls::StreamOwned<..., TcpStream>`).
#[derive(Debug)]
pub struct FrameConn<S> {
    stream: S,
}

impl<S: Read + Write> FrameConn<S> {
    /// Wrap a connected stream in a [`FrameConn`].
    pub fn new(stream: S) -> Self {
        Self { stream }
    }

    /// Perform symmetric versioned handshake exchange, failing fast on `proto_major` mismatch.
    pub fn exchange_handshake(&mut self, local: &Handshake) -> Result<Handshake, IpcError> {
        local.write_to(&mut self.stream)?;
        let peer = Handshake::read_from(&mut self.stream)?;
        local.validate_peer(&peer)?;
        Ok(peer)
    }

    /// Write and flush a binary [`Frame`].
    pub fn send_frame(&mut self, frame: &Frame) -> Result<(), IpcError> {
        frame.write_to(&mut self.stream)
    }

    /// Read the next binary [`Frame`].
    pub fn recv_frame(&mut self) -> Result<Frame, IpcError> {
        Frame::read_from(&mut self.stream)
    }

    /// Serialize `value` as JSON and send it with `FLAG_JSON`.
    pub fn send_json<T: Serialize>(&mut self, topic_id: u16, value: &T) -> Result<(), IpcError> {
        let payload = serde_json::to_vec(value)?;
        self.send_frame(&Frame {
            topic_id,
            flags: FLAG_JSON,
            payload,
        })
    }

    /// Receive the next frame and deserialize its payload as JSON.
    pub fn recv_json<T: DeserializeOwned>(&mut self) -> Result<(u16, u8, T), IpcError> {
        let frame = self.recv_frame()?;
        let parsed = serde_json::from_slice(&frame.payload)?;
        Ok((frame.topic_id, frame.flags, parsed))
    }

    /// Borrow the underlying stream.
    pub fn get_ref(&self) -> &S {
        &self.stream
    }

    /// Mutably borrow the underlying stream.
    pub fn get_mut(&mut self) -> &mut S {
        &mut self.stream
    }

    /// Unwrap the underlying stream.
    pub fn into_inner(self) -> S {
        self.stream
    }
}

/// Connect to a Unix Domain Socket and complete the versioned IPC handshake.
pub fn connect_uds(
    path: &Path,
    local: &Handshake,
) -> Result<(FrameConn<UnixStream>, Handshake), IpcError> {
    let stream = UnixStream::connect(path)?;
    let mut conn = FrameConn::new(stream);
    let peer = conn.exchange_handshake(local)?;
    Ok((conn, peer))
}

/// Accept a Unix Domain Socket connection and complete the versioned IPC handshake.
pub fn accept_uds(
    stream: UnixStream,
    local: &Handshake,
) -> Result<(FrameConn<UnixStream>, Handshake), IpcError> {
    let mut conn = FrameConn::new(stream);
    let peer = conn.exchange_handshake(local)?;
    Ok((conn, peer))
}

/// Build a `rustls::ServerConfig` from PEM-encoded certificate chain and private key bytes.
pub fn tls_server_config_from_pem(
    cert_pem: &[u8],
    key_pem: &[u8],
) -> Result<Arc<ServerConfig>, IpcError> {
    let mut cert_reader = BufReader::new(cert_pem);
    let certs: Vec<_> = rustls_pemfile::certs(&mut cert_reader)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|err| {
            IpcError::TlsConfig(format!("failed to parse server certificate PEM: {err}"))
        })?;
    if certs.is_empty() {
        return Err(IpcError::TlsConfig(
            "server certificate PEM contained no certificates".to_string(),
        ));
    }

    let mut key_reader = BufReader::new(key_pem);
    let key = rustls_pemfile::private_key(&mut key_reader)
        .map_err(|err| {
            IpcError::TlsConfig(format!("failed to parse server private key PEM: {err}"))
        })?
        .ok_or_else(|| {
            IpcError::TlsConfig("server private key PEM contained no private key".to_string())
        })?;

    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let config = ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|err| IpcError::TlsConfig(err.to_string()))?
        .with_no_client_auth()
        .with_single_cert(certs, key)
        .map_err(|err| IpcError::TlsConfig(err.to_string()))?;

    Ok(Arc::new(config))
}

/// Build a `rustls::ClientConfig` trusting the given PEM-encoded CA/self-signed certificate(s).
pub fn tls_client_config_from_ca_pem(ca_pem: &[u8]) -> Result<Arc<ClientConfig>, IpcError> {
    let mut reader = BufReader::new(ca_pem);
    let certs: Vec<_> = rustls_pemfile::certs(&mut reader)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|err| IpcError::TlsConfig(format!("failed to parse CA certificate PEM: {err}")))?;
    if certs.is_empty() {
        return Err(IpcError::TlsConfig(
            "CA certificate PEM contained no certificates".to_string(),
        ));
    }

    let mut roots = RootCertStore::empty();
    let (added, _) = roots.add_parsable_certificates(certs);
    if added == 0 {
        return Err(IpcError::TlsConfig(
            "no valid CA certificates found in PEM".to_string(),
        ));
    }

    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let config = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|err| IpcError::TlsConfig(err.to_string()))?
        .with_root_certificates(roots)
        .with_no_client_auth();

    Ok(Arc::new(config))
}

/// Connect to a remote TLS IPC endpoint and complete the versioned handshake over [`FrameConn`].
pub fn connect_tls(
    addr: &str,
    server_name: &str,
    config: Arc<ClientConfig>,
    local: &Handshake,
) -> Result<
    (
        FrameConn<StreamOwned<ClientConnection, TcpStream>>,
        Handshake,
    ),
    IpcError,
> {
    let tcp = TcpStream::connect(addr)?;
    let sni = ServerName::try_from(server_name.to_string()).map_err(|err| {
        IpcError::TlsConfig(format!("invalid TLS server name '{server_name}': {err}"))
    })?;
    let client_conn = ClientConnection::new(config, sni)
        .map_err(|err| IpcError::TlsConfig(format!("TLS client handshake init failed: {err}")))?;
    let tls_stream = StreamOwned::new(client_conn, tcp);
    let mut conn = FrameConn::new(tls_stream);
    let peer = conn.exchange_handshake(local)?;
    Ok((conn, peer))
}

/// Accept a remote TLS TCP connection and complete the versioned handshake over [`FrameConn`].
pub fn accept_tls(
    tcp: TcpStream,
    config: Arc<ServerConfig>,
    local: &Handshake,
) -> Result<
    (
        FrameConn<StreamOwned<ServerConnection, TcpStream>>,
        Handshake,
    ),
    IpcError,
> {
    let server_conn = ServerConnection::new(config)
        .map_err(|err| IpcError::TlsConfig(format!("TLS server handshake init failed: {err}")))?;
    let tls_stream = StreamOwned::new(server_conn, tcp);
    let mut conn = FrameConn::new(tls_stream);
    let peer = conn.exchange_handshake(local)?;
    Ok((conn, peer))
}
