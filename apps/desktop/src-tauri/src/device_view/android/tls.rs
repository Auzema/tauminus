// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The emulator advertises its own leaf certificate, including self-signed
//! certificates. Its exact DER bytes identify the already verified endpoint.

use super::{AD_LIMIT, CommandError, unavailable};
use std::path::Path;
use std::sync::Arc;
use tokio::io::AsyncReadExt as _;
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;
use tokio_rustls::client::TlsStream;
use tokio_rustls::rustls::client::danger::{
    HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier,
};
use tokio_rustls::rustls::crypto::{self, WebPkiSupportedAlgorithms};
use tokio_rustls::rustls::pki_types::{CertificateDer, ServerName, UnixTime, pem::PemObject as _};
use tokio_rustls::rustls::{
    CertificateError, ClientConfig, DigitallySignedStruct, Error, SignatureScheme,
};

async fn certificate(pid: u32, advertised: &Path) -> Result<CertificateDer<'static>, CommandError> {
    #[cfg(windows)]
    {
        use std::path::{Component, Prefix};
        if !matches!(advertised.components().next(), Some(Component::Prefix(p)) if matches!(p.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_)))
        {
            return Err(unavailable());
        }
    }
    let path = if advertised.is_absolute() {
        advertised.to_owned()
    } else {
        // The emulator resolves relative command-line paths from its own cwd.
        #[cfg(target_os = "linux")]
        {
            std::path::PathBuf::from(format!("/proc/{pid}/cwd")).join(advertised)
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = pid;
            return Err(unavailable());
        }
    };
    if !tokio::fs::metadata(&path)
        .await
        .is_ok_and(|m| m.is_file() && m.len() <= AD_LIMIT)
    {
        return Err(unavailable());
    }
    let mut options = tokio::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    options.custom_flags(nix::libc::O_NONBLOCK);
    let file = options.open(path).await.map_err(|_| unavailable())?;
    if !file
        .metadata()
        .await
        .is_ok_and(|m| m.is_file() && m.len() <= AD_LIMIT)
    {
        return Err(unavailable());
    }
    let mut pem = Vec::new();
    file.take(AD_LIMIT + 1)
        .read_to_end(&mut pem)
        .await
        .map_err(|_| unavailable())?;
    if pem.len() as u64 > AD_LIMIT {
        return Err(unavailable());
    }
    CertificateDer::from_pem_slice(&pem).map_err(|_| unavailable())
}

pub(super) async fn connect(
    socket: TcpStream,
    pid: u32,
    advertised: &Path,
) -> Result<TlsStream<TcpStream>, CommandError> {
    let certificate = certificate(pid, advertised).await?;
    #[expect(
        deprecated,
        reason = "rustls deprecates ring for lacking post-quantum key exchange; we stay on ring until #1155"
    )]
    let provider = Arc::new(crypto::ring::default_provider());
    let verifier = PinnedLeaf {
        certificate,
        signatures: provider.signature_verification_algorithms,
    };
    let mut config = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|_| unavailable())?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(verifier))
        .with_no_client_auth();
    config.alpn_protocols = vec![b"h2".to_vec()];
    let name = ServerName::try_from("localhost").map_err(|_| unavailable())?;
    let tls = TlsConnector::from(Arc::new(config))
        .connect(name, socket)
        .await
        .map_err(|_| unavailable())?;
    if tls.get_ref().1.alpn_protocol() != Some(b"h2") {
        return Err(unavailable());
    }
    Ok(tls)
}

#[derive(Debug)]
struct PinnedLeaf {
    certificate: CertificateDer<'static>,
    signatures: WebPkiSupportedAlgorithms,
}

impl ServerCertVerifier for PinnedLeaf {
    fn verify_server_cert(
        &self,
        leaf: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: &ServerName<'_>,
        _: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, Error> {
        let invalid = || Error::InvalidCertificate(CertificateError::BadEncoding);
        let refuse = || Error::InvalidCertificate(CertificateError::ApplicationVerificationFailure);
        if leaf != &self.certificate {
            return Err(refuse());
        }
        let (rest, cert) =
            x509_parser::parse_x509_certificate(leaf.as_ref()).map_err(|_| invalid())?;
        if !rest.is_empty() {
            return Err(invalid());
        }
        let now = i64::try_from(now.as_secs()).map_err(|_| invalid())?;
        if now < cert.validity().not_before.timestamp() {
            return Err(Error::InvalidCertificate(CertificateError::NotValidYet));
        }
        if now > cert.validity().not_after.timestamp() {
            return Err(Error::InvalidCertificate(CertificateError::Expired));
        }
        if cert
            .key_usage()
            .map_err(|_| invalid())?
            .is_some_and(|e| !e.value.digital_signature())
            || cert
                .extended_key_usage()
                .map_err(|_| invalid())?
                .is_some_and(|e| !e.value.any && !e.value.server_auth)
        {
            return Err(refuse());
        }
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        signed: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        crypto::verify_tls12_signature(message, cert, signed, &self.signatures)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        signed: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        crypto::verify_tls13_signature(message, cert, signed, &self.signatures)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.signatures.supported_schemes()
    }
}
