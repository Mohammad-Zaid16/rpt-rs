//! `sslmode` end to end, against an in-process fake PostgreSQL server: it answers the protocol's
//! `SSLRequest`, completes a real TLS handshake with a certificate minted for the test, reads the
//! startup message and replies with a marker error. Seeing the marker proves the encrypted session
//! was established; a certificate rejection proves verification ran. No database is needed.
#![allow(missing_docs)]

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::sync::Arc;
use std::thread::JoinHandle;

use rcgen::{BasicConstraints, CertificateParams, DnType, IsCa, Issuer, KeyPair};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};

const MARK: &str = "fake server reached over TLS";

struct Pki {
    ca_file: PathBuf,
    server: Arc<rustls::ServerConfig>,
}

/// A throwaway CA, and a server certificate it signed for `names`.
fn pki(tag: &str, names: &[&str]) -> Pki {
    let mut ca_params = CertificateParams::new(Vec::<String>::new()).unwrap();
    ca_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    ca_params
        .distinguished_name
        .push(DnType::CommonName, "rpt-rs test CA");
    let ca_key = KeyPair::generate().unwrap();
    let ca_cert = ca_params.self_signed(&ca_key).unwrap();
    let issuer = Issuer::new(ca_params, ca_key);

    let leaf_key = KeyPair::generate().unwrap();
    let leaf_params =
        CertificateParams::new(names.iter().map(|n| n.to_string()).collect::<Vec<_>>()).unwrap();
    let leaf = leaf_params.signed_by(&leaf_key, &issuer).unwrap();

    let ca_file = std::env::temp_dir().join(format!("rpt-tls-{tag}-{}-ca.pem", std::process::id()));
    std::fs::write(&ca_file, ca_cert.pem()).unwrap();

    #[allow(deprecated)] // see rpt_db_postgres::tls::provider
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let server = rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(
            vec![
                leaf.der().clone(),
                CertificateDer::from(ca_cert.der().to_vec()),
            ],
            PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(leaf_key.serialize_der())),
        )
        .unwrap();
    Pki {
        ca_file,
        server: Arc::new(server),
    }
}

/// Serve one connection: SSLRequest → 'S' → TLS → startup → ErrorResponse(MARK).
fn serve_once(config: Arc<rustls::ServerConfig>) -> (u16, JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let handle = std::thread::spawn(move || {
        let Ok((mut sock, _)) = listener.accept() else {
            return;
        };
        let mut ssl_request = [0u8; 8];
        if sock.read_exact(&mut ssl_request).is_err() {
            return;
        }
        assert_eq!(
            &ssl_request[4..],
            &80_877_103u32.to_be_bytes(),
            "the client must ask for TLS before anything else"
        );
        sock.write_all(b"S").unwrap();
        let conn = rustls::ServerConnection::new(config).unwrap();
        let mut tls = rustls::StreamOwned::new(conn, sock);
        let mut len = [0u8; 4];
        // A client that rejected the certificate aborts here; that is the expected outcome then.
        if tls.read_exact(&mut len).is_err() {
            return;
        }
        let mut startup = vec![0u8; (u32::from_be_bytes(len) as usize).saturating_sub(4)];
        if tls.read_exact(&mut startup).is_err() {
            return;
        }
        let mut body = Vec::new();
        for (field, value) in [
            (b'S', "FATAL"),
            (b'V', "FATAL"),
            (b'C', "28000"),
            (b'M', MARK),
        ] {
            body.push(field);
            body.extend_from_slice(value.as_bytes());
            body.push(0);
        }
        body.push(0);
        let mut msg = vec![b'E'];
        msg.extend_from_slice(&u32::try_from(body.len() + 4).unwrap().to_be_bytes());
        msg.extend_from_slice(&body);
        let _ = tls.write_all(&msg);
        let _ = tls.flush();
        tls.conn.send_close_notify();
        let _ = tls.flush();
    });
    (port, handle)
}

fn pct(s: &str) -> String {
    s.bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
                (b as char).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect()
}

/// Connect with `query` and return the full error text (message + driver cause).
fn attempt(port: u16, query: &str) -> String {
    let url = format!("postgres://u:p@localhost:{port}/db?connect_timeout=10&{query}");
    match rpt_db_postgres::tls::connect_client(&url) {
        Ok(_) => panic!("the fake server never accepts a login"),
        Err(e) => {
            let cause = std::error::Error::source(&e)
                .map(|s| format!("{s:?}"))
                .unwrap_or_default();
            format!("{e} / {cause}")
        }
    }
}

#[test]
fn verify_full_with_the_issuing_ca_establishes_tls() {
    let pki = pki("full-ok", &["localhost"]);
    let (port, server) = serve_once(Arc::clone(&pki.server));
    let ca = pct(&pki.ca_file.to_string_lossy());
    let err = attempt(port, &format!("sslmode=verify-full&sslrootcert={ca}"));
    server.join().unwrap();
    assert!(err.contains(MARK), "handshake should succeed: {err}");
}

#[test]
fn verify_full_rejects_a_certificate_from_an_untrusted_ca() {
    // No sslrootcert: only the OS trust store is used, and the test CA is not in it.
    let pki = pki("full-untrusted", &["localhost"]);
    let (port, server) = serve_once(Arc::clone(&pki.server));
    let err = attempt(port, "sslmode=verify-full");
    server.join().unwrap();
    assert!(
        !err.contains(MARK),
        "an untrusted certificate must not connect: {err}"
    );
    assert!(err.to_lowercase().contains("certificate"), "{err}");
}

#[test]
fn verify_full_rejects_a_certificate_for_another_host() {
    let pki = pki("full-name", &["db.other.example"]);
    let (port, server) = serve_once(Arc::clone(&pki.server));
    let ca = pct(&pki.ca_file.to_string_lossy());
    let err = attempt(port, &format!("sslmode=verify-full&sslrootcert={ca}"));
    server.join().unwrap();
    assert!(
        !err.contains(MARK),
        "a wrong-host certificate must not connect: {err}"
    );
    assert!(err.to_lowercase().contains("certificate"), "{err}");
}

#[test]
fn verify_ca_accepts_a_trusted_certificate_for_another_host() {
    let pki = pki("ca-name", &["db.other.example"]);
    let (port, server) = serve_once(Arc::clone(&pki.server));
    let ca = pct(&pki.ca_file.to_string_lossy());
    let err = attempt(port, &format!("sslmode=verify-ca&sslrootcert={ca}"));
    server.join().unwrap();
    assert!(
        err.contains(MARK),
        "verify-ca checks the chain, not the name: {err}"
    );
}

#[test]
fn require_encrypts_without_checking_the_certificate() {
    let pki = pki("require", &["db.other.example"]);
    let (port, server) = serve_once(Arc::clone(&pki.server));
    let err = attempt(port, "sslmode=require");
    server.join().unwrap();
    assert!(
        err.contains(MARK),
        "require encrypts even an unverified server: {err}"
    );
}

#[test]
fn require_refuses_a_server_without_tls_instead_of_downgrading() {
    // A server that answers the SSLRequest with 'N' (no TLS), as an ssl=off PostgreSQL does.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = std::thread::spawn(move || {
        if let Ok((mut sock, _)) = listener.accept() {
            let mut req = [0u8; 8];
            let _ = sock.read_exact(&mut req);
            let _ = sock.write_all(b"N");
            // A downgrading client would now send a plaintext startup message.
            let mut probe = [0u8; 4];
            let downgraded = matches!(sock.read(&mut probe), Ok(n) if n > 0);
            assert!(
                !downgraded,
                "the client sent plaintext after TLS was refused"
            );
        }
    });
    let err = attempt(port, "sslmode=require");
    server.join().unwrap();
    assert!(err.contains("TLS"), "{err}");
}
