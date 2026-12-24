//! Encryption on the local network.
//!
//! The certificate is made here and signed by nobody. Phones learn its
//! fingerprint when they pair (it is in the QR code) and accept no other, so
//! nobody on the same Wi-Fi can read along or pretend to be this computer.

use std::path::Path;
use std::sync::Arc;

use anyhow::Context;
use rustls::pki_types::{CertificateDer, PrivatePkcs8KeyDer};
use sha2::{Digest, Sha256};
use tokio_rustls::TlsAcceptor;

#[derive(Clone)]
pub struct Identity {
    pub acceptor: TlsAcceptor,
    /// First half of the certificate's SHA-256, hex: short enough for a QR code
    /// and still impossible to match with another certificate.
    pub fingerprint: String,
}

/// Loads the certificate from this folder, or makes one.
pub fn load_or_create(dir: &Path) -> anyhow::Result<Identity> {
    let (cert_path, key_path) = (dir.join("tls-cert.der"), dir.join("tls-key.der"));
    if let (Ok(cert), Ok(key)) = (std::fs::read(&cert_path), std::fs::read(&key_path)) {
        match identity(cert, key) {
            Ok(id) => return Ok(id),
            Err(e) => tracing::warn!("making a new certificate, the old one is unusable: {e}"),
        }
    }
    let key = rcgen::KeyPair::generate()?;
    let cert = rcgen::CertificateParams::new(vec!["remote-work.local".to_string()])?.self_signed(&key)?;
    let (cert, key) = (cert.der().to_vec(), key.serialize_der());
    std::fs::create_dir_all(dir)?;
    crate::config::write_private(&key_path, &key).context("could not save the key")?;
    crate::config::write_private(&cert_path, &cert).context("could not save the certificate")?;
    identity(cert, key)
}

/// Without post-quantum key exchange, which would need a C toolchain with CMake
/// to build; what is protected here is worthless long before it matters.
#[allow(deprecated)]
pub fn provider() -> Arc<rustls::crypto::CryptoProvider> {
    Arc::new(rustls::crypto::ring::default_provider())
}

fn identity(cert: Vec<u8>, key: Vec<u8>) -> anyhow::Result<Identity> {
    let fingerprint = crate::config::to_hex(&Sha256::digest(&cert)[..16]);
    let config = rustls::ServerConfig::builder_with_provider(provider())
        .with_safe_default_protocol_versions()?
        .with_no_client_auth()
        .with_single_cert(vec![CertificateDer::from(cert)], PrivatePkcs8KeyDer::from(key).into())?;
    Ok(Identity { acceptor: TlsAcceptor::from(Arc::new(config)), fingerprint })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_certificate_stays_the_same() {
        let dir = std::env::temp_dir().join(format!("rw-tls-{}", std::process::id()));
        let first = load_or_create(&dir).unwrap().fingerprint;
        assert_eq!(first.len(), 32);
        assert_eq!(load_or_create(&dir).unwrap().fingerprint, first);
        std::fs::write(dir.join("tls-key.der"), "broken").unwrap();
        assert_ne!(load_or_create(&dir).unwrap().fingerprint, first);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
