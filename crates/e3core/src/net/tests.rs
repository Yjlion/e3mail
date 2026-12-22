// SPDX-License-Identifier: MPL-2.0
//! The clients against the fake servers, and TLS against a real one.

use std::sync::Arc;
use std::time::{Duration, Instant};

use e3_testsupport::FakeMailServer;
use rcgen::{BasicConstraints, CertificateParams, CertifiedIssuer, IsCa, KeyPair};
use rustls::RootCertStore;
use rustls::client::WebPkiServerVerifier;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

use super::imap::{Idled, ImapClient};
use super::pop3::Pop3Client;
use super::smtp::SmtpClient;
use super::tls::Problem;
use super::*;
use crate::crypto::seal::sha256_hex;

fn server(port: u16, user: &str, credentials: Credentials) -> Server {
    let host = "127.0.0.1".into();
    Server { host, port, security: Security::Plain, user: user.into(), credentials, trust: Trust::System }
}

fn password(p: &str) -> Credentials {
    Credentials::Password(p.into())
}

fn token(t: &str) -> Credentials {
    Credentials::Token(t.into())
}

#[tokio::test]
async fn smtp_sends_and_dot_stuffs() {
    let srv = FakeMailServer::start().await;
    srv.add_user("alice@x.test", "pw");
    srv.add_user("bob@x.test", "pw");
    let mut smtp = SmtpClient::connect(&server(srv.smtp_port, "alice@x.test", password("pw"))).await.unwrap();
    let message = b"Subject: hi\r\n\r\n.leading dot\r\nline\r\n";
    let rcpts = ["bob@x.test", "reject@x.test", "x@x.test>\r\nRCPT TO:<eve@x.test"].map(String::from);
    let refused = smtp.send("alice@x.test", &rcpts, message).await.unwrap();
    assert_eq!(refused, rcpts[1..]);
    assert!(matches!(smtp.send("alice@x.test", &rcpts[1..], message).await, Err(Error::AllRecipientsRefused)));
    // The connection is still good.
    smtp.send("alice@x.test", &rcpts[..1], message).await.unwrap();
    smtp.quit().await;
    assert_eq!(srv.mailbox("bob@x.test"), [message, message]);
    assert_eq!(srv.envelopes()[0].rcpts, ["bob@x.test"]);
}

#[tokio::test]
async fn a_wrong_password_is_an_auth_error() {
    let srv = FakeMailServer::start().await;
    srv.add_user("bob@x.test", "pw");
    let wrong = |port| server(port, "bob@x.test", password("nope"));
    assert!(matches!(SmtpClient::connect(&wrong(srv.smtp_port)).await, Err(Error::Auth(_))));
    for sasl in [true, false] {
        srv.switch(|s| (s.imap_auth_plain, s.pop3_sasl_plain) = (sasl, sasl));
        assert!(matches!(ImapClient::connect(&wrong(srv.imap_port)).await, Err(Error::Auth(_))));
        assert!(matches!(Pop3Client::connect(&wrong(srv.pop3_port)).await, Err(Error::Auth(_))));
    }
    let mut injected = wrong(srv.pop3_port);
    injected.credentials = password("pw\r\nDELE 1");
    assert!(matches!(Pop3Client::connect(&injected).await, Err(Error::Unsendable(_))));
}

#[tokio::test]
async fn imap_fetches_and_deletes() {
    for (auth_plain, uid_plus) in [(true, true), (false, false)] {
        let srv = FakeMailServer::start().await;
        srv.switch(|s| (s.imap_auth_plain, s.imap_uid_plus) = (auth_plain, uid_plus));
        srv.add_user("bob@x.test", "p\"w");
        srv.deliver("bob@x.test", b"Subject: one\r\n\r\nbody one\r\n");
        srv.deliver("bob@x.test", b"Subject: two\r\n\r\nbody {5}\r\n");

        let mut imap = ImapClient::connect(&server(srv.imap_port, "bob@x.test", password("p\"w"))).await.unwrap();
        let mailbox = imap.select("INBOX").await.unwrap();
        assert_eq!((mailbox.uid_validity, mailbox.uid_next, mailbox.exists), (777, 3, 2));
        assert_eq!(imap.uids(1, None).await.unwrap(), [1, 2]);
        assert_eq!(imap.uids(1, Some(1)).await.unwrap(), [1]);
        assert!(imap.uids(3, None).await.unwrap().is_empty()); // the server says 2
        assert_eq!(imap.fetch(2).await.unwrap().unwrap(), b"Subject: two\r\n\r\nbody {5}\r\n");
        assert_eq!(imap.fetch(99).await.unwrap(), None); // gone
        imap.remove(&[1]).await.unwrap();
        assert_eq!(imap.uids(1, None).await.unwrap(), [2]);
        imap.logout().await;
        assert_eq!(srv.mailbox("bob@x.test").len(), 1);
    }
}

#[tokio::test]
async fn imap_idle_wakes_on_delivery() {
    let srv = FakeMailServer::start().await;
    srv.add_user("bob@x.test", "pw");
    let bob = server(srv.imap_port, "bob@x.test", password("pw"));
    let mut imap = ImapClient::connect(&bob).await.unwrap();
    imap.select("INBOX").await.unwrap();
    let long = Duration::from_secs(20);
    let never = std::future::pending::<()>;
    let start = Instant::now();
    let deliver = async {
        tokio::time::sleep(Duration::from_millis(100)).await;
        srv.deliver("bob@x.test", b"Subject: new\r\n\r\nx\r\n");
    };
    let (idled, ()) = tokio::join!(imap.idle(long, never()), deliver);
    assert_eq!(idled.unwrap(), Idled::Changed);
    // The connection goes on, and its limit is kept.
    assert_eq!(imap.uids(1, None).await.unwrap(), [1]);
    imap.select("INBOX").await.unwrap();
    assert_eq!(imap.idle(Duration::from_millis(50), never()).await.unwrap(), Idled::TimedOut);
    assert_eq!(imap.uids(1, None).await.unwrap(), [1]);
    // The caller can end one with nothing happening, IDLE or not.
    let stop = || tokio::time::sleep(Duration::from_millis(50));
    assert_eq!(imap.idle(long, stop()).await.unwrap(), Idled::Stopped);
    srv.switch(|s| s.imap_idle = false);
    let mut imap = ImapClient::connect(&bob).await.unwrap();
    imap.select("INBOX").await.unwrap();
    assert_eq!(imap.idle(long, stop()).await.unwrap(), Idled::Stopped);
    let mut imap = ImapClient::connect(&bob).await.unwrap();
    imap.select("INBOX").await.unwrap();
    srv.deliver("bob@x.test", b"x");
    assert_eq!(imap.idle(long, never()).await.unwrap(), Idled::Changed);
    assert!(start.elapsed() < Duration::from_secs(5));
}

/// OAuth 2 sign-in (ADR 0019): XOAUTH2, or OAUTHBEARER where it is all the
/// server offers; with the initial response inline and after a continuation;
/// and a refused token as an auth error naming the reason.
#[tokio::test]
async fn oauth() {
    for (bearer_only, sasl_ir) in [(false, true), (false, false), (true, true), (true, false)] {
        let srv = FakeMailServer::start().await;
        srv.switch(|s| {
            s.oauth = true;
            s.oauth_bearer_only = bearer_only;
            s.imap_auth_plain = sasl_ir; // the fake offers SASL-IR with PLAIN
        });
        srv.set_token("bob@x.test", "ya29.good");
        srv.deliver("bob@x.test", b"Subject: one\r\n\r\nbody\r\n");
        let good = |port| server(port, "bob@x.test", token("ya29.good"));
        let mut imap = ImapClient::connect(&good(srv.imap_port)).await.unwrap();
        assert_eq!(imap.select("INBOX").await.unwrap().exists, 1);
        let mut pop = Pop3Client::connect(&good(srv.pop3_port)).await.unwrap();
        assert_eq!(pop.list().await.unwrap().len(), 1);
        let mut smtp = SmtpClient::connect(&good(srv.smtp_port)).await.unwrap();
        smtp.send("bob@x.test", &["bob@x.test".into()], b"Subject: x\r\n\r\nx\r\n").await.unwrap();
        assert_eq!(srv.counts().oauth_refused, 0);

        // An expired token: each says why, and the exchange is ended cleanly.
        let expired = |port| server(port, "bob@x.test", token("ya29.expired"));
        for error in [
            ImapClient::connect(&expired(srv.imap_port)).await.err(),
            Pop3Client::connect(&expired(srv.pop3_port)).await.err(),
            SmtpClient::connect(&expired(srv.smtp_port)).await.err(),
        ] {
            assert!(matches!(&error, Some(Error::Auth(why)) if why.contains("\"status\":\"401\"")), "{error:?}");
        }
        assert_eq!(srv.counts().oauth_refused, 3);
    }
}

#[tokio::test]
async fn pop3() {
    for sasl in [false, true] {
        let srv = FakeMailServer::start().await;
        srv.switch(|s| s.pop3_sasl_plain = sasl);
        srv.add_user("carol@x.test", "p w");
        srv.deliver("carol@x.test", b"Subject: a\r\n\r\n.dot\r\n");
        srv.deliver("carol@x.test", b"Subject: b\r\n\r\nb\r\n");
        let carol = server(srv.pop3_port, "carol@x.test", password("p w"));

        let mut pop = Pop3Client::connect(&carol).await.unwrap();
        let entries = pop.list().await.unwrap();
        assert_eq!(entries.len(), 2);
        assert_eq!((entries[0].number, entries[0].uidl.as_str()), (1, "uid-1"));
        assert_eq!(pop.retrieve(1).await.unwrap(), b"Subject: a\r\n\r\n.dot\r\n");
        assert!(matches!(pop.retrieve(9).await, Err(Error::Refused { .. })));
        pop.remove(1).await.unwrap();
        pop.quit().await.unwrap();
        assert_eq!(srv.mailbox("carol@x.test").len(), 1);

        // A dropped session must not delete anything.
        let mut again = Pop3Client::connect(&carol).await.unwrap();
        again.remove(1).await.unwrap();
        drop(again);
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(srv.mailbox("carol@x.test").len(), 1);
    }
}

/// A server that has hung ends in a timeout, and can be given up on at once.
#[tokio::test]
async fn a_stalled_server_does_not_hold_us() {
    let srv = FakeMailServer::start().await;
    srv.switch(|s| s.stalled = true);
    let mut socket =
        Connection::open(&server(srv.imap_port, "", Credentials::None), Duration::from_millis(100)).await.unwrap();
    socket.read_line().await.unwrap();
    socket.write_line("a NOOP").await.unwrap();
    assert!(matches!(socket.read_line().await, Err(Error::TimedOut { .. })));
    let bob = server(srv.imap_port, "bob@x.test", password("pw"));
    assert!(tokio::time::timeout(Duration::from_millis(100), ImapClient::connect(&bob)).await.is_err());
}

/// Says `cleartext`, waits for a line if there was any, then starts TLS and
/// says hello.
async fn tls_server(cert: CertificateDer<'static>, key: &KeyPair, cleartext: &'static [u8]) -> u16 {
    let key = PrivateKeyDer::try_from(key.serialize_der()).unwrap();
    let config = rustls::ServerConfig::builder_with_provider(Arc::new(rustls::crypto::aws_lc_rs::default_provider()))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(vec![cert], key)
        .unwrap();
    let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(config));
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        while let Ok((mut tcp, _)) = listener.accept().await {
            if !cleartext.is_empty() {
                tcp.write_all(cleartext).await.unwrap();
                while tcp.read_u8().await.is_ok_and(|c| c != b'\n') {}
            }
            if let Ok(mut tls) = acceptor.accept(tcp).await {
                let _ = tls.write_all(b"hello\r\n").await;
                let _ = tls.read_u8().await;
            }
        }
    });
    port
}

fn params(name: &str) -> CertificateParams {
    let mut params = CertificateParams::new(vec!["mail.e3.test".into(), "127.0.0.1".into()]).unwrap();
    params.distinguished_name.push(rcgen::DnType::CommonName, name);
    params
}

fn refusal(result: Result<Connection>) -> CertInfo {
    match result {
        Err(Error::Certificate(info)) => *info,
        Err(e) => panic!("another error: {e}"),
        Ok(_) => panic!("the certificate was accepted"),
    }
}

/// ADR 0017: an untrusted certificate is refused with what is needed to
/// decide about it; once pinned it is trusted, and only it.
#[tokio::test]
async fn certificate_pinning() {
    let key = KeyPair::generate().unwrap();
    let cert = params("mail.e3.test").self_signed(&key).unwrap();
    let sha = sha256_hex(cert.der());
    for security in [Security::Tls, Security::StartTls] {
        let starttls = security == Security::StartTls;
        // What came before TLS must not be read as if it had come under it.
        let cleartext: &[u8] = if starttls { b"220 ready\r\ninjected\r\n" } else { b"" };
        let port = tls_server(cert.der().clone(), &key, cleartext).await;
        let connect = async |trust: Trust| {
            let mut server = server(port, "", Credentials::None);
            (server.security, server.trust) = (security, trust);
            let mut socket = Connection::open(&server, Duration::from_secs(5)).await?;
            if starttls {
                assert!(!socket.is_encrypted());
                socket.read_line().await?;
                socket.write_line("STARTTLS").await?;
                socket.start_tls().await?;
            }
            Ok(socket)
        };
        let info = refusal(connect(Trust::System).await);
        assert_eq!((&info.sha256, info.subject.as_str()), (&sha, "mail.e3.test"));
        assert_eq!((&info.problem, info.port), (&Some(Problem::UnknownIssuer), port));
        assert!(info.expires.is_some() && !info.pin_changed());

        for trust in [Trust::Pinned(sha.clone()), Trust::Anything] {
            let mut socket = connect(trust).await.unwrap();
            assert!(socket.is_encrypted());
            assert_eq!(socket.read_line().await.unwrap(), b"hello");
        }
        let info = refusal(connect(Trust::Pinned("a".repeat(64))).await);
        assert_eq!(info.sha256, sha);
        assert!(info.pin_changed());
    }
}

/// A pin also refuses a certificate TLS would trust: it is the one certificate
/// accepted from that server. And TLS's reasons come through.
#[tokio::test]
async fn trusted_certificates() {
    let mut authority = CertificateParams::new(vec![]).unwrap();
    authority.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    let authority = CertifiedIssuer::self_signed(authority, KeyPair::generate().unwrap()).unwrap();
    let mut roots = RootCertStore::empty();
    roots.add(authority.der().clone()).unwrap();
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let verifier = WebPkiServerVerifier::builder_with_provider(roots.into(), provider).build().unwrap();

    let key = KeyPair::generate().unwrap();
    let limit = Duration::from_secs(5);
    let cert = params("mail.e3.test").signed_by(&key, &authority).unwrap();
    let mut server = server(tls_server(cert.der().clone(), &key, b"").await, "", Credentials::None);
    server.security = Security::Tls;
    let mut socket = Connection::open_with(&server, limit, verifier.clone()).await.unwrap();
    assert_eq!(socket.read_line().await.unwrap(), b"hello");
    drop(socket); // the server takes one at a time
    server.trust = Trust::Pinned("b".repeat(64));
    assert!(refusal(Connection::open_with(&server, limit, verifier.clone()).await).pin_changed());

    server.trust = Trust::System;
    let mut expired = params("mail.e3.test");
    expired.not_before = rcgen::date_time_ymd(2020, 1, 1);
    expired.not_after = rcgen::date_time_ymd(2021, 1, 1);
    let mut misnamed = params("other");
    misnamed.subject_alt_names.clear();
    for (params, problem) in [(expired, Problem::Expired), (misnamed, Problem::WrongName)] {
        let cert = params.signed_by(&key, &authority).unwrap();
        server.port = tls_server(cert.der().clone(), &key, b"").await;
        let info = refusal(Connection::open_with(&server, limit, verifier.clone()).await);
        assert_eq!(info.problem, Some(problem));
    }
}

/// The certificate alone is not enough: whoever shows it must hold its key.
#[tokio::test]
async fn a_pinned_certificate_needs_its_key() {
    let (key, other) = (KeyPair::generate().unwrap(), KeyPair::generate().unwrap());
    let cert = params("mail.e3.test").self_signed(&key).unwrap();
    // rustls itself will not serve a mismatched pair, so sign by hand.
    let signer =
        rustls::crypto::aws_lc_rs::sign::any_supported_type(&PrivateKeyDer::try_from(other.serialize_der()).unwrap());
    let certified = Arc::new(rustls::sign::CertifiedKey::new(vec![cert.der().clone()], signer.unwrap()));
    let config = rustls::ServerConfig::builder_with_provider(Arc::new(rustls::crypto::aws_lc_rs::default_provider()))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_cert_resolver(Arc::new(rustls::sign::SingleCertAndKey::from(certified)));
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let mut server = server(listener.local_addr().unwrap().port(), "", Credentials::None);
    tokio::spawn(async move {
        let (tcp, _) = listener.accept().await.unwrap();
        let _ = tokio_rustls::TlsAcceptor::from(Arc::new(config)).accept(tcp).await;
    });
    (server.security, server.trust) = (Security::Tls, Trust::Pinned(sha256_hex(cert.der())));
    let result = Connection::open(&server, Duration::from_secs(5)).await;
    assert!(matches!(result, Err(Error::Io { .. })), "an impostor was accepted");
}
