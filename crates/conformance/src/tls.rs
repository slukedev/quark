//! rustls client configuration for the suite.

use std::sync::Arc;

use anyhow::Context;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{CryptoProvider, verify_tls12_signature, verify_tls13_signature};
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{ClientConfig, DigitallySignedStruct, RootCertStore, SignatureScheme, SupportedProtocolVersion};

use crate::config::Config;

/// Exporter label from RFC 9266.
pub const EXPORTER_LABEL: &[u8] = b"EXPORTER-Channel-Binding";

fn provider() -> Arc<CryptoProvider> {
    Arc::new(rustls::crypto::ring::default_provider())
}

/// Accepts any certificate while still checking handshake signatures. Only
/// used when `XMPP_TLS_INSECURE=1`, for servers with throwaway certificates.
#[derive(Debug)]
struct AcceptAnyCert(Arc<CryptoProvider>);

impl ServerCertVerifier for AcceptAnyCert {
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
        verify_tls12_signature(message, cert, dss, &self.0.signature_verification_algorithms)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls13_signature(message, cert, dss, &self.0.signature_verification_algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.0.signature_verification_algorithms.supported_schemes()
    }
}

fn roots(cfg: &Config) -> anyhow::Result<RootCertStore> {
    let mut store = RootCertStore::empty();
    if let Some(path) = &cfg.ca_file {
        for cert in CertificateDer::pem_file_iter(path).with_context(|| format!("opening XMPP_CA_FILE {}", path.display()))? {
            store.add(cert.with_context(|| format!("reading {}", path.display()))?).context("adding CA certificate")?;
        }
    }
    if let Some(pem) = &cfg.ca_pem {
        for cert in CertificateDer::pem_slice_iter(pem.as_bytes()) {
            store.add(cert.context("reading the CA PEM")?).context("adding CA certificate")?;
        }
    }
    if cfg.ca_file.is_none() && cfg.ca_pem.is_none() {
        store.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    }
    anyhow::ensure!(!store.is_empty(), "the configured CA roots hold no certificates");
    Ok(store)
}

/// Options for one TLS handshake.
#[derive(Clone, Debug, Default)]
pub struct TlsOptions {
    pub alpn: Vec<Vec<u8>>,
    /// Restrict protocol versions, for example to TLS 1.2 only.
    pub versions: Option<Vec<&'static SupportedProtocolVersion>>,
    /// Verify the certificate even if `XMPP_TLS_INSECURE` is set.
    pub force_verify: bool,
}

pub fn client_config(cfg: &Config, opts: &TlsOptions) -> anyhow::Result<Arc<ClientConfig>> {
    let provider = provider();
    let versions: Vec<&'static SupportedProtocolVersion> = opts.versions.clone().unwrap_or_else(|| rustls::DEFAULT_VERSIONS.to_vec());
    let builder =
        ClientConfig::builder_with_provider(provider.clone()).with_protocol_versions(&versions).context("TLS protocol versions")?;
    let mut config = if cfg.tls_insecure && !opts.force_verify {
        builder.dangerous().with_custom_certificate_verifier(Arc::new(AcceptAnyCert(provider))).with_no_client_auth()
    } else {
        builder.with_root_certificates(roots(cfg)?).with_no_client_auth()
    };
    config.alpn_protocols = opts.alpn.clone();
    Ok(Arc::new(config))
}

pub fn server_name(domain: &str) -> anyhow::Result<ServerName<'static>> {
    ServerName::try_from(domain.to_owned()).with_context(|| format!("{domain} is not a valid TLS server name"))
}
