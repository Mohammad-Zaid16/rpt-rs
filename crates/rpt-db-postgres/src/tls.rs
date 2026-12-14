//! TLS for the PostgreSQL connection, selected by `sslmode` in the connection string.
//!
//! The `postgres` driver understands only `sslmode=disable|prefer|require` and rejects every option it
//! does not know, so this module reads the TLS options out of the connection string first, hands the
//! rest to the driver unchanged, and supplies the TLS connector itself.
//!
//! | `sslmode`     | Encrypted | Server certificate checked                         |
//! |---------------|-----------|----------------------------------------------------|
//! | *(absent)*    | no        | —   (the behaviour before TLS existed; unchanged)  |
//! | `disable`     | no        | —                                                  |
//! | `require`     | **yes**   | no — protects against eavesdropping, not impostors |
//! | `verify-ca`   | **yes**   | chain to a trusted root; host name not compared    |
//! | `verify-full` | **yes**   | chain to a trusted root **and** host name matches  |
//!
//! `prefer` and `allow` are **refused**: both fall back to plaintext when TLS fails, so a connection
//! the user believes is encrypted could silently not be. Ask for `require` (or stronger) or for
//! `disable` explicitly.
//!
//! Trusted roots are the operating system's (macOS Keychain, Windows certificate store, /etc/ssl),
//! or, with `sslrootcert=<file.pem>`, exactly the certificates in that file (a private CA, as
//! managed cloud databases use).
//! The handshake uses rustls; no OpenSSL is needed at build or run time.

use std::path::PathBuf;
use std::sync::Arc;

use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::client::WebPkiServerVerifier;
use rustls::crypto::{verify_tls12_signature, verify_tls13_signature, CryptoProvider};
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{CertificateError, DigitallySignedStruct, RootCertStore, SignatureScheme};

use crate::DbError;

/// The TLS requirement for a connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SslMode {
    /// Plaintext. The default when the connection string names no `sslmode`.
    #[default]
    Disable,
    /// Encrypted; the server's certificate is not checked.
    Require,
    /// Encrypted; the certificate must chain to a trusted root, whatever host name it is for.
    VerifyCa,
    /// Encrypted; the certificate must chain to a trusted root and be for the host connected to.
    VerifyFull,
}

impl SslMode {
    /// The `sslmode` spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            SslMode::Disable => "disable",
            SslMode::Require => "require",
            SslMode::VerifyCa => "verify-ca",
            SslMode::VerifyFull => "verify-full",
        }
    }

    /// Whether this mode encrypts the connection.
    pub fn encrypts(self) -> bool {
        self != SslMode::Disable
    }
}

/// The TLS options read out of a connection string.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TlsSettings {
    /// The requested mode.
    pub mode: SslMode,
    /// `sslrootcert`: a PEM file of trusted roots, replacing the built-in set.
    pub root_cert: Option<PathBuf>,
}

/// Split `conn_str` into the string the driver should see (TLS options removed) and the TLS settings.
/// Accepts both the URL form (`postgres://…?sslmode=require`) and the key/value form
/// (`host=… sslmode=require`).
///
/// # Errors
/// [`DbError::Settings`] for an `sslmode` this build will not honour (`prefer`/`allow`, which can
/// silently fall back to plaintext) or does not know.
pub fn split_tls(conn_str: &str) -> Result<(String, TlsSettings), DbError> {
    let mut settings = TlsSettings::default();
    let mut apply = |key: &str, value: &str| -> Result<bool, DbError> {
        match key {
            "sslmode" => {
                settings.mode = parse_mode(value)?;
                Ok(true)
            }
            "sslrootcert" => {
                settings.root_cert = (!value.is_empty()).then(|| PathBuf::from(value));
                Ok(true)
            }
            _ => Ok(false),
        }
    };

    let trimmed = conn_str.trim();
    if trimmed.starts_with("postgres://") || trimmed.starts_with("postgresql://") {
        let Some((base, query)) = trimmed.split_once('?') else {
            return Ok((trimmed.to_string(), settings));
        };
        let mut kept = Vec::new();
        for pair in query.split('&').filter(|p| !p.is_empty()) {
            let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
            if !apply(&percent_decode(k), &percent_decode(v))? {
                kept.push(pair);
            }
        }
        let clean = if kept.is_empty() {
            base.to_string()
        } else {
            format!("{base}?{}", kept.join("&"))
        };
        Ok((clean, settings))
    } else {
        let mut kept = Vec::new();
        for token in trimmed.split_whitespace() {
            let consumed = match token.split_once('=') {
                Some((k, v)) => apply(k.trim(), v.trim_matches('\''))?,
                None => false,
            };
            if !consumed {
                kept.push(token);
            }
        }
        Ok((kept.join(" "), settings))
    }
}

fn parse_mode(value: &str) -> Result<SslMode, DbError> {
    match value.to_ascii_lowercase().as_str() {
        "disable" => Ok(SslMode::Disable),
        "require" => Ok(SslMode::Require),
        "verify-ca" => Ok(SslMode::VerifyCa),
        "verify-full" => Ok(SslMode::VerifyFull),
        "prefer" | "allow" => Err(DbError::Settings(format!(
            "sslmode={value} is not supported: it falls back to an unencrypted connection when TLS \
             fails, without saying so. Use sslmode=require (encrypted), verify-full (encrypted, \
             certificate checked) or disable (unencrypted) explicitly."
        ))),
        other => Err(DbError::Settings(format!(
            "unknown sslmode {other:?}; expected disable, require, verify-ca or verify-full"
        ))),
    }
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).ok();
            if let Some(b) = hex.and_then(|h| u8::from_str_radix(h, 16).ok()) {
                out.push(b);
                i += 3;
                continue;
            }
        }
        // `+` stays `+`: libpq does not read it as a space, and a file name may contain one.
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Open a client for `conn_str`, encrypted as its `sslmode` asks.
///
/// # Errors
/// [`DbError::Settings`] for unusable TLS options (see [`split_tls`]) or an unreadable
/// `sslrootcert`; [`DbError::Connect`] when the server cannot be reached, refuses the login, does not
/// support TLS while TLS is required, or presents a certificate the mode rejects.
pub fn connect_client(conn_str: &str) -> Result<postgres::Client, DbError> {
    let (clean, settings) = split_tls(conn_str)?;
    if !settings.mode.encrypts() {
        return postgres::Client::connect(&clean, postgres::NoTls).map_err(DbError::connect);
    }
    let mut config: postgres::Config = clean.parse().map_err(DbError::connect)?;
    // Require TLS from the server: no fallback to plaintext if it does not offer it.
    config.ssl_mode(postgres::config::SslMode::Require);
    let tls = tokio_postgres_rustls::MakeRustlsConnect::new(client_config(&settings)?);
    config.connect(tls).map_err(DbError::connect)
}

/// The rustls crypto provider. rustls 0.23.48 deprecates the `ring` provider only because it lacks
/// post-quantum key exchange; its classical ECDHE suites remain sound and are what PostgreSQL servers
/// negotiate. The PQ-capable alternative (`aws-lc-rs`) needs CMake (and NASM on Windows) for every
/// build, including the musl release cross-builds, so `ring` stays the deliberate choice here.
#[allow(deprecated)]
fn provider() -> Arc<CryptoProvider> {
    Arc::new(rustls::crypto::ring::default_provider())
}

fn roots(settings: &TlsSettings) -> Result<RootCertStore, DbError> {
    let mut store = RootCertStore::empty();
    match &settings.root_cert {
        Some(path) => {
            let certs = CertificateDer::pem_file_iter(path)
                .map_err(|e| {
                    DbError::Settings(format!("cannot read sslrootcert {}: {e}", path.display()))
                })?
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| {
                    DbError::Settings(format!(
                        "sslrootcert {} is not a PEM certificate file: {e}",
                        path.display()
                    ))
                })?;
            let (added, _ignored) = store.add_parsable_certificates(certs);
            if added == 0 {
                return Err(DbError::Settings(format!(
                    "sslrootcert {} contains no usable certificate",
                    path.display()
                )));
            }
        }
        None => {
            // Unreadable individual entries in the OS store are skipped; only an empty result is
            // an error, since nothing could then be verified.
            let native = rustls_native_certs::load_native_certs();
            let (added, _ignored) = store.add_parsable_certificates(native.certs);
            if added == 0 {
                return Err(DbError::Settings(
                    "no trusted certificate authorities could be loaded from this computer; set \
                     sslrootcert to the server's CA file"
                        .to_string(),
                ));
            }
        }
    }
    Ok(store)
}

fn client_config(settings: &TlsSettings) -> Result<rustls::ClientConfig, DbError> {
    let provider = provider();
    let builder = rustls::ClientConfig::builder_with_provider(Arc::clone(&provider))
        .with_safe_default_protocol_versions()
        .map_err(|e| DbError::Settings(format!("TLS setup failed: {e}")))?;
    let verifier: Arc<dyn ServerCertVerifier> = match settings.mode {
        SslMode::Require => Arc::new(EncryptOnly {
            provider: Arc::clone(&provider),
        }),
        SslMode::VerifyCa | SslMode::VerifyFull => {
            let webpki =
                WebPkiServerVerifier::builder_with_provider(Arc::new(roots(settings)?), provider)
                    .build()
                    .map_err(|e| DbError::Settings(format!("TLS setup failed: {e}")))?;
            if settings.mode == SslMode::VerifyCa {
                Arc::new(ChainOnly { inner: webpki })
            } else {
                webpki
            }
        }
        SslMode::Disable => unreachable!("plaintext connections do not build a TLS config"),
    };
    Ok(builder
        .dangerous()
        .with_custom_certificate_verifier(verifier)
        .with_no_client_auth())
}

/// `sslmode=require`: the channel is encrypted and the handshake signatures are checked, but the
/// certificate is not validated — libpq's meaning of `require` without a root certificate.
#[derive(Debug)]
struct EncryptOnly {
    provider: Arc<CryptoProvider>,
}

impl ServerCertVerifier for EncryptOnly {
    fn verify_server_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp: &[u8],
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
            &self.provider.signature_verification_algorithms,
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
            &self.provider.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

/// `sslmode=verify-ca`: full chain validation, but a certificate for another host name is accepted.
#[derive(Debug)]
struct ChainOnly {
    inner: Arc<WebPkiServerVerifier>,
}

impl ServerCertVerifier for ChainOnly {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        server_name: &ServerName<'_>,
        ocsp: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        match self
            .inner
            .verify_server_cert(end_entity, intermediates, server_name, ocsp, now)
        {
            Err(rustls::Error::InvalidCertificate(
                CertificateError::NotValidForName | CertificateError::NotValidForNameContext { .. },
            )) => Ok(ServerCertVerified::assertion()),
            other => other,
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.inner.verify_tls12_signature(message, cert, dss)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.inner.verify_tls13_signature(message, cert, dss)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.inner.supported_verify_schemes()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tls_options_are_removed_from_the_url_and_the_rest_kept() {
        let (clean, s) = split_tls(
            "postgres://u:p@db.example.com:5432/sales?connect_timeout=10&sslmode=verify-full\
             &sslrootcert=%2Fetc%2Fca%20dir%2Froot.pem",
        )
        .unwrap();
        assert_eq!(
            clean,
            "postgres://u:p@db.example.com:5432/sales?connect_timeout=10"
        );
        assert_eq!(s.mode, SslMode::VerifyFull);
        assert_eq!(s.root_cert, Some(PathBuf::from("/etc/ca dir/root.pem")));
    }

    #[test]
    fn no_sslmode_keeps_the_existing_plaintext_behaviour() {
        let (clean, s) = split_tls("postgres://u@localhost/db").unwrap();
        assert_eq!(clean, "postgres://u@localhost/db");
        assert_eq!(s, TlsSettings::default());
        assert!(!s.mode.encrypts());
    }

    #[test]
    fn the_key_value_form_is_handled_too() {
        let (clean, s) = split_tls("host=h user=u sslmode=require dbname=d").unwrap();
        assert_eq!(clean, "host=h user=u dbname=d");
        assert_eq!(s.mode, SslMode::Require);
    }

    #[test]
    fn modes_that_can_silently_downgrade_are_refused() {
        for mode in ["prefer", "allow", "PREFER"] {
            let err = split_tls(&format!("postgres://u@h/d?sslmode={mode}")).unwrap_err();
            assert!(err.to_string().contains("unencrypted"), "{err}");
        }
        assert!(split_tls("postgres://u@h/d?sslmode=maybe").is_err());
    }

    #[test]
    fn every_encrypting_mode_builds_a_client_config() {
        for mode in [SslMode::Require, SslMode::VerifyCa, SslMode::VerifyFull] {
            let s = TlsSettings {
                mode,
                root_cert: None,
            };
            assert!(client_config(&s).is_ok(), "{mode:?}");
        }
    }

    #[test]
    fn a_missing_root_certificate_file_is_a_settings_error() {
        let s = TlsSettings {
            mode: SslMode::VerifyFull,
            root_cert: Some(PathBuf::from("/definitely/not/here/root.pem")),
        };
        let err = client_config(&s).unwrap_err();
        assert!(matches!(err, DbError::Settings(_)), "{err:?}");
        assert!(err.to_string().contains("sslrootcert"), "{err}");
    }

    #[test]
    fn percent_decoding_handles_escapes_and_bare_percent() {
        assert_eq!(percent_decode("a%20b%2Fc"), "a b/c");
        assert_eq!(percent_decode("100%"), "100%");
    }
}
