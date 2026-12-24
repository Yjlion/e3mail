// SPDX-License-Identifier: MPL-2.0
//! TLS through rustls: the system's judgement of a certificate, or one pinned
//! certificate and no other (ADR 0017).

use std::fmt;
use std::sync::{Arc, Mutex};

use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{CertificateError, ClientConfig, DigitallySignedStruct, SignatureScheme};
use x509_parser::prelude::{FromDer, X509Certificate, X509Name};

use super::Trust;
use crate::crypto::seal::sha256_hex;

/// Why a certificate was not trusted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Problem {
    /// Self-signed, or signed by an authority the system does not know.
    UnknownIssuer,
    WrongName,
    Expired,
    NotYetValid,
    Revoked,
    /// In the TLS library's words.
    Other(String),
}

/// A server's certificate, as shown before someone decides to trust it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CertInfo {
    pub host: String,
    pub port: u16,
    /// Lower-case hex of the DER encoding's SHA-256: what a pin holds.
    pub sha256: String,
    pub subject: String,
    pub issuer: String,
    /// Milliseconds since the epoch.
    pub expires: Option<i64>,
    /// None when it is only that another certificate is pinned.
    pub problem: Option<Problem>,
}

impl CertInfo {
    pub fn pin_changed(&self) -> bool {
        self.problem.is_none()
    }

    fn new(host: &str, port: u16, der: &[u8], problem: Option<Problem>) -> Self {
        let name = |n: &X509Name| {
            let part = n.iter_common_name().chain(n.iter_organization()).find_map(|a| a.as_str().ok());
            part.map_or_else(|| n.to_string(), str::to_owned)
        };
        let cert = X509Certificate::from_der(der).ok().map(|(_, cert)| cert);
        let cert = cert.as_ref();
        CertInfo {
            host: host.to_owned(),
            port,
            sha256: sha256_hex(der),
            subject: cert.map(|c| name(c.subject())).unwrap_or_default(),
            issuer: cert.map(|c| name(c.issuer())).unwrap_or_default(),
            expires: cert.map(|c| c.validity().not_after.timestamp() * 1000),
            problem,
        }
    }
}

impl fmt::Display for CertInfo {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        let sha = format_fingerprint(&self.sha256);
        match &self.problem {
            None => write!(f, "{}: the server's certificate changed (now SHA-256 {sha})", self.host),
            Some(p) => write!(f, "{}: the server's certificate is not trusted: {p:?} (SHA-256 {sha})", self.host),
        }
    }
}

/// "AB:CD:…" for people.
pub fn format_fingerprint(sha256_hex: &str) -> String {
    let upper = sha256_hex.to_ascii_uppercase();
    let pairs: Vec<String> = upper.as_bytes().chunks(2).map(|p| String::from_utf8_lossy(p).into_owned()).collect();
    pairs.join(":")
}

/// Any spacing or colons back to the stored form. None: not a SHA-256.
pub fn normalize_fingerprint(text: &str) -> Option<String> {
    let hex: String = text.chars().filter(char::is_ascii_hexdigit).map(|c| c.to_ascii_lowercase()).collect();
    (hex.len() == 64).then_some(hex)
}

/// The certificate that was refused, and why. rustls reports only the
/// failure, so the verifier leaves the rest here.
type Refusal = Arc<Mutex<Option<(Vec<u8>, Option<Problem>)>>>;

#[derive(Debug)]
struct Verifier {
    trust: Trust,
    system: Arc<dyn ServerCertVerifier>,
    refusal: Refusal,
}

impl ServerCertVerifier for Verifier {
    fn verify_server_cert(
        &self,
        cert: &CertificateDer<'_>,
        chain: &[CertificateDer<'_>],
        name: &ServerName<'_>,
        ocsp: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        let (error, problem) = match &self.trust {
            Trust::Anything => return Ok(ServerCertVerified::assertion()),
            Trust::Pinned(pin) if *pin == sha256_hex(cert) => return Ok(ServerCertVerified::assertion()),
            Trust::Pinned(_) => {
                (rustls::Error::InvalidCertificate(CertificateError::ApplicationVerificationFailure), None)
            }
            Trust::System => match self.system.verify_server_cert(cert, chain, name, ocsp, now) {
                Ok(ok) => return Ok(ok),
                Err(e) => {
                    let problem = problem_of(&e);
                    (e, Some(problem))
                }
            },
        };
        *self.refusal.lock().unwrap_or_else(|p| p.into_inner()) = Some((cert.to_vec(), problem));
        Err(error)
    }

    // That the server holds the certificate's key is checked whatever the
    // trust: without it a pin would only prove having seen the certificate.
    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.system.verify_tls12_signature(message, cert, dss)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.system.verify_tls13_signature(message, cert, dss)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.system.supported_verify_schemes()
    }
}

fn problem_of(e: &rustls::Error) -> Problem {
    use CertificateError as C;
    match e {
        rustls::Error::InvalidCertificate(e) => match e {
            C::UnknownIssuer => Problem::UnknownIssuer,
            C::NotValidForName | C::NotValidForNameContext { .. } => Problem::WrongName,
            C::Expired | C::ExpiredContext { .. } => Problem::Expired,
            C::NotValidYet | C::NotValidYetContext { .. } => Problem::NotYetValid,
            C::Revoked => Problem::Revoked,
            // What webpki says of most self-signed certificates.
            C::Other(e) if e.to_string().contains("CaUsedAsEndEntity") => Problem::UnknownIssuer,
            C::Other(e) => apple_problem(&e.to_string()),
            e => Problem::Other(e.to_string()),
        },
        e => Problem::Other(e.to_string()),
    }
}

/// macOS and iOS give most reasons only as a number at the end of a sentence.
fn apple_problem(text: &str) -> Problem {
    match text.rsplit(|c: char| !c.is_ascii_digit()).find(|n| !n.is_empty()) {
        Some("67843") => Problem::UnknownIssuer, // errSecNotTrusted
        Some("67818") => Problem::Expired,       // errSecCertificateExpired
        Some("67819") => Problem::NotYetValid,   // errSecCertificateNotValidYet
        _ => Problem::Other(text.to_owned()),
    }
}

/// The settings for one connection, and what tells why it was refused.
pub struct Tls {
    pub config: Arc<ClientConfig>,
    refusal: Refusal,
}

impl Tls {
    pub fn new(trust: &Trust) -> Result<Self, rustls::Error> {
        let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
        #[cfg(not(target_os = "android"))]
        let system = Arc::new(rustls_platform_verifier::Verifier::new(provider)?);
        // Its Android half is in Kotlin, which nothing else here needs.
        #[cfg(target_os = "android")]
        let system = Arc::new(e3android::Verifier::new(provider));
        Self::with_verifier(trust, system)
    }

    pub(super) fn with_verifier(trust: &Trust, system: Arc<dyn ServerCertVerifier>) -> Result<Self, rustls::Error> {
        let refusal = Refusal::default();
        let verifier = Verifier { trust: trust.clone(), system, refusal: refusal.clone() };
        let config = ClientConfig::builder_with_provider(Arc::new(rustls::crypto::aws_lc_rs::default_provider()))
            .with_safe_default_protocol_versions()?
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(verifier))
            .with_no_client_auth();
        Ok(Tls { config: Arc::new(config), refusal })
    }

    /// The certificate this configuration refused, if one was.
    pub fn refused(&self, host: &str, port: u16) -> Option<CertInfo> {
        let refusal = self.refusal.lock().unwrap_or_else(|p| p.into_inner()).take();
        refusal.map(|(der, problem)| CertInfo::new(host, port, &der, problem))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fingerprints() {
        let sha = "a3347807083c4ebb972586cee104822f5d67eff72086cf456204b537b286d2b6";
        assert!(format_fingerprint(sha).starts_with("A3:34:78:07:"));
        assert_eq!(normalize_fingerprint(&format_fingerprint(sha)).as_deref(), Some(sha));
        let spaced = "A334 7807 083C 4EBB 9725 86CE E104 822F 5D67 EFF7 2086 CF45 6204 B537 B286 D2B6";
        assert_eq!(normalize_fingerprint(spaced).as_deref(), Some(sha));
        assert_eq!(normalize_fingerprint("A3:34"), None);
    }

    #[test]
    fn reasons_as_apple_gives_them() {
        // As CI's macOS said it.
        let text = "OtherError(\"“mail.e3.test” certificate is not trusted: -67843\")";
        assert_eq!(apple_problem(text), Problem::UnknownIssuer);
        assert_eq!(apple_problem("“x” certificate is expired: -67818"), Problem::Expired);
        assert_eq!(apple_problem("something else: -1"), Problem::Other("something else: -1".into()));
    }
}
