//! Which certificates the client trusts (decision 62, revised).
//!
//! On Android the app hands over the phone's trust store once at start
//! (`AndroidCAStore`: the system's CAs and the ones the person added, a
//! household CA included) and rustls verifies against those roots itself.
//! The platform verifier did this through Java during every handshake,
//! and Android's revocation checker there could fetch a revocation list
//! over the network and outlast the connect timeout: a server that the
//! browser reached timed out in the app. Android's own HTTP stack checks
//! no revocation online either.
//!
//! Without roots set (the tests, a desktop build) reqwest's default
//! verifier applies.

use std::sync::RwLock;

use rustls::pki_types::CertificateDer;

static ROOTS: RwLock<Vec<Vec<u8>>> = RwLock::new(Vec::new());

/// Trust exactly these roots (DER) from now on, for clients built after
/// this call. Certificates that do not parse are skipped; returns how many
/// were kept.
pub fn set_roots(certs: Vec<Vec<u8>>) -> usize {
    let kept: Vec<Vec<u8>> = certs
        .into_iter()
        .filter(|der| {
            let mut one = rustls::RootCertStore::empty();
            one.add(CertificateDer::from(der.as_slice())).is_ok()
        })
        .collect();
    let n = kept.len();
    *ROOTS.write().unwrap_or_else(|p| p.into_inner()) = kept;
    n
}

/// The builder with the roots set by [`set_roots`], if any.
pub(crate) fn apply(builder: reqwest::ClientBuilder) -> reqwest::ClientBuilder {
    let roots = ROOTS.read().unwrap_or_else(|p| p.into_inner());
    if roots.is_empty() {
        return builder;
    }
    let certs: Vec<reqwest::Certificate> =
        roots.iter().filter_map(|der| reqwest::Certificate::from_der(der).ok()).collect();
    builder.tls_certs_only(certs)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unparsable_roots_are_skipped() {
        let _ = rustls::crypto::ring::default_provider().install_default();
        assert_eq!(set_roots(vec![b"not a certificate".to_vec(), Vec::new()]), 0);
        // No roots kept: the default verifier stays.
        assert!(apply(reqwest::Client::builder()).build().is_ok());

        // A real root (Let's Encrypt's, public) is kept and builds.
        let root = include_bytes!("../tests/fixtures/isrg-root-x1.der").to_vec();
        assert_eq!(set_roots(vec![root, b"junk".to_vec()]), 1);
        assert!(apply(reqwest::Client::builder()).build().is_ok());
        set_roots(Vec::new());
    }
}
