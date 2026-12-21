//! TLS towards services that speak HTTPS (dev servers started with `--https`).
//!
//! The by-name proxy ([`super::proxy`]) serves every service as plain HTTP on
//! `http://<service>.<machine>.localhost` (a secure context in browsers), and
//! speaks TLS to an HTTPS service itself, through the tunnel. Such services
//! listen on a machine of the user's own circle with a development
//! certificate (self-signed, or of a local CA the other machine does not
//! trust), so the certificate is not checked: the tunnel between the
//! machines is what is authenticated and encrypted.

use std::{net::SocketAddr, sync::Arc, time::Duration};

use anyhow::{Context, Result};
use rustls::{
    DigitallySignedStruct, SignatureScheme,
    client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
    crypto::{CryptoProvider, verify_tls12_signature, verify_tls13_signature},
    pki_types::{CertificateDer, ServerName, UnixTime},
};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio_rustls::{TlsConnector, client::TlsStream};

/// Accepts the service's certificate, still checking the handshake signatures.
#[derive(Debug)]
struct AnyCertificate(Arc<CryptoProvider>);

impl ServerCertVerifier for AnyCertificate {
    fn verify_server_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls12_signature(
            message,
            cert,
            dss,
            &self.0.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls13_signature(
            message,
            cert,
            dss,
            &self.0.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.0.signature_verification_algorithms.supported_schemes()
    }
}

fn connector() -> Result<TlsConnector> {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let config = rustls::ClientConfig::builder_with_provider(provider.clone())
        .with_safe_default_protocol_versions()?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(AnyCertificate(provider)))
        .with_no_client_auth();
    // No ALPN: the proxy passes HTTP/1.1 through.
    Ok(TlsConnector::from(Arc::new(config)))
}

/// Speak TLS over `stream` to a service (as `localhost`, what dev certificates name).
pub async fn connect<S>(stream: S) -> Result<TlsStream<S>>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let name = ServerName::try_from("localhost").expect("valid name");
    connector()?
        .connect(name, stream)
        .await
        .context("TLS handshake with the service")
}

/// Whether `addr` answers a TLS handshake (an HTTPS dev server).
pub async fn speaks_tls(addr: SocketAddr) -> bool {
    let probe = async {
        let stream = tokio::net::TcpStream::connect(addr).await.ok()?;
        connect(stream).await.ok().map(|_| ())
    };
    tokio::time::timeout(Duration::from_millis(1500), probe)
        .await
        .ok()
        .flatten()
        .is_some()
}
