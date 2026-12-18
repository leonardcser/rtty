use ::aws_lc_rs::hmac;
use anyhow::{Result, anyhow};
use quinn::{
    Connection,
    crypto::rustls::{QuicClientConfig, QuicServerConfig},
};
use rtty_protocol::NativeCodec;
use rustls::{
    crypto::{CryptoProvider, aws_lc_rs},
    pki_types::{CertificateDer, PrivatePkcs8KeyDer},
};
use std::sync::Arc;

pub const NAME: &str = "rtty.invalid";
const RECOVERY: &[u8] = b"rtty/1-zstd-recovery";
const ZSTD: &[u8] = b"rtty/1-zstd";
const LZ4: &[u8] = b"rtty/1-lz4";

fn protocols() -> Vec<Vec<u8>> {
    vec![
        RECOVERY.to_vec(),
        ZSTD.to_vec(),
        LZ4.to_vec(),
        b"rtty/1".to_vec(),
    ]
}

/// Older native clients may interpret any datagram as a screen frame.
/// Only send recovery copies if the peer explicitly negotiated them.
pub fn negotiated(conn: &Connection, native: bool) -> (NativeCodec, bool) {
    let handshake = conn
        .handshake_data()
        .and_then(|data| data.downcast::<quinn::crypto::rustls::HandshakeData>().ok());
    let protocol = handshake.as_ref().and_then(|data| data.protocol.as_deref());
    let codec = match protocol {
        Some(RECOVERY | ZSTD) if native => NativeCodec::Zstd,
        Some(LZ4) if native => NativeCodec::Lz4,
        _ => NativeCodec::Raw,
    };
    (codec, protocol == Some(RECOVERY))
}

pub fn provider(require_pq: bool) -> Arc<CryptoProvider> {
    let mut provider = aws_lc_rs::default_provider();
    provider.kx_groups = vec![aws_lc_rs::kx_group::X25519MLKEM768];
    if !require_pq {
        provider.kx_groups.push(aws_lc_rs::kx_group::X25519);
    }
    Arc::new(provider)
}

pub fn server_config(crypto: Arc<CryptoProvider>) -> Result<(quinn::ServerConfig, Vec<u8>)> {
    server_with_protocols(crypto, protocols())
}

pub fn server_with_protocols(
    crypto: Arc<CryptoProvider>,
    protocols: Vec<Vec<u8>>,
) -> Result<(quinn::ServerConfig, Vec<u8>)> {
    let identity = rcgen::generate_simple_self_signed(vec![NAME.to_owned()])?;
    let key = PrivatePkcs8KeyDer::from(identity.signing_key.serialize_der());
    let cert = CertificateDer::from(identity.cert);
    let mut tls = rustls::ServerConfig::builder_with_provider(crypto)
        .with_protocol_versions(&[&rustls::version::TLS13])?
        .with_no_client_auth()
        .with_single_cert(vec![cert.clone()], key.into())?;
    tls.alpn_protocols = protocols;
    let config = quinn::ServerConfig::with_crypto(Arc::new(QuicServerConfig::try_from(tls)?));
    Ok((config, cert.to_vec()))
}

pub fn client_config(cert: Vec<u8>, crypto: Arc<CryptoProvider>) -> Result<quinn::ClientConfig> {
    let mut roots = rustls::RootCertStore::empty();
    roots.add(CertificateDer::from(cert))?;
    let mut tls = rustls::ClientConfig::builder_with_provider(crypto)
        .with_protocol_versions(&[&rustls::version::TLS13])?
        .with_root_certificates(roots)
        .with_no_client_auth();
    tls.alpn_protocols = protocols();
    Ok(quinn::ClientConfig::new(Arc::new(
        QuicClientConfig::try_from(tls)?,
    )))
}

// Bind possession of the SSH-delivered secret to this TLS session in both
// directions. The secret itself never travels over the UDP socket.
pub fn proof(conn: &Connection, token: &[u8; 32], role: &[u8]) -> Result<[u8; 32]> {
    let mut binding = [0; 32];
    conn.export_keying_material(&mut binding, b"EXPORTER-rtty-v1", role)
        .map_err(|_| anyhow!("TLS exporter unavailable"))?;
    let key = hmac::Key::new(hmac::HMAC_SHA256, token);
    Ok(hmac::sign(&key, &binding).as_ref().try_into()?)
}
