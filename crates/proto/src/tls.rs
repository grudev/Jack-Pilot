//! TLS 1.3 where each side trusts exactly the public keys it has paired with.
//! There is no certificate authority, and host names are not used for trust.

use std::sync::Arc;

use anyhow::Result;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{ring, verify_tls13_signature, CryptoProvider};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::server::danger::{ClientCertVerified, ClientCertVerifier};
use rustls::server::NoServerSessionStorage;
use rustls::{
    CertificateError, ClientConfig, DigitallySignedStruct, DistinguishedName, Error, ServerConfig,
    SignatureScheme,
};

use crate::{Fingerprint, Identity};

/// What a look-up says about a key. Who only knows yes or no can answer with a `bool`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Trust {
    Paired,
    NotPaired,
    /// The look-up itself failed. The key does not get in, but its owner must not take that for a
    /// removal, and forget the pairing.
    Unknown,
}

impl From<bool> for Trust {
    fn from(paired: bool) -> Self {
        if paired {
            Self::Paired
        } else {
            Self::NotPaired
        }
    }
}

type Allow = Arc<dyn Fn(&Fingerprint) -> Trust + Send + Sync>;

const CANNOT_TELL: &str = "cannot tell whether this key is paired";

/// Whether a handshake failed because the look-up did not let the key in, for either reason. Whoever
/// wrote the look-up knows about it already.
pub fn is_refused_key(e: &Error) -> bool {
    match e {
        Error::InvalidCertificate(e) => *e == CertificateError::ApplicationVerificationFailure,
        Error::General(why) => why == CANNOT_TELL,
        _ => false,
    }
}

/// Accepts a peer when `allow` says so. The handshake signature is always checked too, so a peer
/// must hold the private key and not just know the certificate.
struct Pinned {
    allow: Allow,
    provider: Arc<CryptoProvider>,
}

impl std::fmt::Debug for Pinned {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Pinned")
    }
}

impl Pinned {
    fn check(&self, cert: &CertificateDer<'_>) -> Result<(), Error> {
        match (self.allow)(&Fingerprint::of_cert(cert)?) {
            Trust::Paired => Ok(()),
            // The peer gets the alert `access_denied`, and only for this.
            Trust::NotPaired => Err(Error::InvalidCertificate(
                CertificateError::ApplicationVerificationFailure,
            )),
            // `handshake_failure`, as for every error that is not about the certificate.
            Trust::Unknown => Err(Error::General(CANNOT_TELL.into())),
        }
    }

    fn signature(
        &self,
        msg: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        verify_tls13_signature(
            msg,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn schemes(&self) -> Vec<SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

fn no_tls12() -> Error {
    Error::General("TLS 1.2 is not supported".into())
}

impl ServerCertVerifier for Pinned {
    fn verify_server_cert(
        &self,
        cert: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: &ServerName<'_>,
        _: &[u8],
        _: UnixTime,
    ) -> Result<ServerCertVerified, Error> {
        self.check(cert).map(|()| ServerCertVerified::assertion())
    }
    fn verify_tls12_signature(
        &self,
        _: &[u8],
        _: &CertificateDer<'_>,
        _: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        Err(no_tls12())
    }
    fn verify_tls13_signature(
        &self,
        msg: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        self.signature(msg, cert, dss)
    }
    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.schemes()
    }
}

impl ClientCertVerifier for Pinned {
    fn root_hint_subjects(&self) -> &[DistinguishedName] {
        &[]
    }
    fn verify_client_cert(
        &self,
        cert: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: UnixTime,
    ) -> Result<ClientCertVerified, Error> {
        self.check(cert).map(|()| ClientCertVerified::assertion())
    }
    fn verify_tls12_signature(
        &self,
        _: &[u8],
        _: &CertificateDer<'_>,
        _: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        Err(no_tls12())
    }
    fn verify_tls13_signature(
        &self,
        msg: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        self.signature(msg, cert, dss)
    }
    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.schemes()
    }
}

// rustls deprecates its ring provider only because it lacks post-quantum key exchange. The
// replacement would add a second cryptography library, aws-lc-rs.
#[allow(deprecated)]
fn provider() -> Arc<CryptoProvider> {
    Arc::new(ring::default_provider())
}

/// Server side: only clients whose key passes `allow` complete the handshake.
pub fn server_config<T: Into<Trust>>(
    id: &Identity,
    allow: impl Fn(&Fingerprint) -> T + Send + Sync + 'static,
) -> Result<Arc<ServerConfig>> {
    let provider = provider();
    let verifier = Arc::new(Pinned {
        allow: Arc::new(move |key| allow(key).into()),
        provider: provider.clone(),
    });
    let mut cfg = ServerConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])?
        .with_client_cert_verifier(verifier)
        .with_single_cert(vec![id.cert.clone()], id.key())?;
    // A resumed session skips the client certificate check, so a revoked phone could come back.
    cfg.session_storage = Arc::new(NoServerSessionStorage {});
    cfg.send_tls13_tickets = 0;
    Ok(Arc::new(cfg))
}

/// Client side: talks only to the daemon with this exact key.
pub fn client_config(id: &Identity, daemon: Fingerprint) -> Result<Arc<ClientConfig>> {
    let provider = provider();
    let verifier = Arc::new(Pinned {
        allow: Arc::new(move |f| (*f == daemon).into()),
        provider: provider.clone(),
    });
    let mut cfg = ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])?
        .dangerous()
        .with_custom_certificate_verifier(verifier)
        .with_client_auth_cert(vec![id.cert.clone()], id.key())?;
    cfg.resumption = rustls::client::Resumption::disabled();
    cfg.enable_sni = false;
    Ok(Arc::new(cfg))
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};
    use std::sync::atomic::{AtomicBool, Ordering};

    use rustls::client::Resumption;
    use rustls::sign::{CertifiedKey, SingleCertAndKey};
    use rustls::{
        AlertDescription, ClientConnection, ConnectionCommon, HandshakeKind, PeerIncompatible,
        ServerConnection,
    };

    use super::*;

    const REQUEST: &[u8] = b"hello from the phone";
    const REPLY: &[u8] = b"hello from the daemon";

    /// What each side saw during one connection.
    #[derive(Debug)]
    struct Outcome {
        server: Result<(), Error>,
        server_got: Vec<u8>,
        /// The client finished its side of the handshake before it heard the server's verdict.
        client_felt_connected: bool,
        client_first_read: Result<Vec<u8>, Error>,
        kinds: [Option<HandshakeKind>; 2],
        tickets: u32,
    }

    impl Outcome {
        fn assert_connected(&self) {
            assert_eq!(self.server, Ok(()));
            assert_eq!(self.server_got, REQUEST);
            assert_eq!(self.client_first_read.as_deref(), Ok(REPLY));
        }

        fn assert_refused(&self, by_server: Error, seen_by_client: Error) {
            assert_eq!(self.server, Err(by_server));
            assert_eq!(self.server_got, b"");
            assert_eq!(self.client_first_read, Err(seen_by_client));
        }
    }

    /// Moves everything `from` wants to send, and returns the first error `to` reports. It keeps
    /// going after an error, so data sent behind a refused handshake still reaches the other side.
    fn deliver<A, B>(
        from: &mut ConnectionCommon<A>,
        to: &mut ConnectionCommon<B>,
    ) -> Result<(), Error> {
        let mut wire = Vec::new();
        while from.wants_write() {
            from.write_tls(&mut wire).unwrap();
        }
        let mut wire = wire.as_slice();
        let mut result = Ok(());
        while !wire.is_empty() {
            to.read_tls(&mut wire).unwrap();
            result = result.and(to.process_new_packets().map(drop));
        }
        result
    }

    fn received<T>(conn: &mut ConnectionCommon<T>) -> Vec<u8> {
        let mut buf = [0; 64];
        // An error here only means that there is nothing to read.
        let n = conn.reader().read(&mut buf).unwrap_or(0);
        buf[..n].to_vec()
    }

    /// A real handshake over an in-memory pipe. The client has its request ready from the start, so
    /// it goes out as soon as the client believes it is connected.
    fn connect(server: &Arc<ServerConfig>, client: &Arc<ClientConfig>) -> Outcome {
        let name = ServerName::try_from("jack-pilot").unwrap();
        let mut client = ClientConnection::new(client.clone(), name).unwrap();
        let mut server = ServerConnection::new(server.clone()).unwrap();
        client.writer().write_all(REQUEST).unwrap();

        let hello = deliver(&mut client, &mut server);
        let server_flight = deliver(&mut server, &mut client);
        let client_felt_connected = !client.is_handshaking();
        let client_flight = deliver(&mut client, &mut server);
        let server_result = hello.and(client_flight);
        let server_got = received(&mut server);

        if server_result.is_ok() {
            server.writer().write_all(REPLY).unwrap();
        }
        let client_result = server_flight.and(deliver(&mut server, &mut client));
        Outcome {
            server: server_result,
            server_got,
            client_felt_connected,
            client_first_read: client_result.map(|()| received(&mut client)),
            kinds: [client.handshake_kind(), server.handshake_kind()],
            tickets: client.tls13_tickets_received(),
        }
    }

    fn identity() -> Identity {
        Identity::generate().unwrap()
    }

    fn server_for(daemon: &Identity, phone: &Identity) -> Arc<ServerConfig> {
        let paired = phone.fingerprint;
        server_config(daemon, move |f| *f == paired).unwrap()
    }

    /// `victim`'s certificate with a key that does not belong to it. The usual builders refuse such
    /// a pair, but an attacker's software would not.
    fn stolen_cert(victim: &Identity, thief: &Identity) -> Arc<SingleCertAndKey> {
        let key = provider().key_provider.load_private_key(thief.key());
        let pair = CertifiedKey::new(vec![victim.cert.clone()], key.unwrap());
        Arc::new(SingleCertAndKey::from(pair))
    }

    fn unknown_key() -> Error {
        Error::InvalidCertificate(CertificateError::ApplicationVerificationFailure)
    }

    fn bad_signature() -> Error {
        Error::InvalidCertificate(CertificateError::BadSignature)
    }

    #[test]
    fn paired_keys_connect_and_exchange_data() {
        let (daemon, phone) = (identity(), identity());
        let client = client_config(&phone, daemon.fingerprint).unwrap();
        connect(&server_for(&daemon, &phone), &client).assert_connected();
    }

    #[test]
    fn unknown_phone_key_is_refused() {
        let (daemon, phone, stranger) = (identity(), identity(), identity());
        let client = client_config(&stranger, daemon.fingerprint).unwrap();
        let outcome = connect(&server_for(&daemon, &phone), &client);
        // TLS 1.3 lets the client finish first, so only its first read shows the refusal.
        assert!(outcome.client_felt_connected);
        outcome.assert_refused(
            unknown_key(),
            Error::AlertReceived(AlertDescription::AccessDenied),
        );
    }

    #[test]
    fn a_failed_look_up_is_not_told_as_a_removal() {
        let (daemon, phone) = (identity(), identity());
        let client = client_config(&phone, daemon.fingerprint).unwrap();
        let refuse_with = |trust| {
            let server = server_config(&daemon, move |_| trust).unwrap();
            let outcome = connect(&server, &client);
            assert_eq!(outcome.server_got, b"");
            assert!(is_refused_key(&outcome.server.unwrap_err()));
            outcome.client_first_read.unwrap_err()
        };
        let alert = refuse_with(Trust::NotPaired);
        assert_eq!(alert, Error::AlertReceived(AlertDescription::AccessDenied));
        let alert = refuse_with(Trust::Unknown);
        assert_eq!(
            alert,
            Error::AlertReceived(AlertDescription::HandshakeFailure)
        );
        assert!(!is_refused_key(&bad_signature()));
        assert!(!is_refused_key(&no_tls12()));
    }

    #[test]
    fn client_without_a_certificate_is_refused() {
        let (daemon, phone) = (identity(), identity());
        let pinned = daemon.fingerprint;
        let verifier = Arc::new(Pinned {
            allow: Arc::new(move |f| (*f == pinned).into()),
            provider: provider(),
        });
        let client = ClientConfig::builder_with_provider(provider())
            .with_protocol_versions(&[&rustls::version::TLS13])
            .unwrap()
            .dangerous()
            .with_custom_certificate_verifier(verifier)
            .with_no_client_auth();
        let outcome = connect(&server_for(&daemon, &phone), &Arc::new(client));
        assert!(outcome.client_felt_connected);
        outcome.assert_refused(
            Error::NoCertificatesPresented,
            Error::AlertReceived(AlertDescription::CertificateRequired),
        );
    }

    #[test]
    fn unknown_daemon_key_is_refused_by_the_phone() {
        let (daemon, phone, impostor) = (identity(), identity(), identity());
        let client = client_config(&phone, daemon.fingerprint).unwrap();
        let outcome = connect(&server_for(&impostor, &phone), &client);
        assert!(!outcome.client_felt_connected);
        outcome.assert_refused(
            Error::AlertReceived(AlertDescription::AccessDenied),
            unknown_key(),
        );
    }

    #[test]
    fn tls12_only_client_is_refused() {
        let (daemon, phone) = (identity(), identity());
        // The right keys on both sides, so the version is the only thing left to refuse.
        let pinned = daemon.fingerprint;
        let verifier = Arc::new(Pinned {
            allow: Arc::new(move |f| (*f == pinned).into()),
            provider: provider(),
        });
        let client = ClientConfig::builder_with_provider(provider())
            .with_protocol_versions(&[&rustls::version::TLS12])
            .unwrap()
            .dangerous()
            .with_custom_certificate_verifier(verifier)
            .with_client_auth_cert(vec![phone.cert.clone()], phone.key())
            .unwrap();
        connect(&server_for(&daemon, &phone), &Arc::new(client)).assert_refused(
            Error::PeerIncompatible(PeerIncompatible::Tls12NotOfferedOrEnabled),
            Error::AlertReceived(AlertDescription::ProtocolVersion),
        );
    }

    #[test]
    fn paired_phone_certificate_without_its_key_is_refused() {
        let (daemon, phone, thief) = (identity(), identity(), identity());
        let mut client = (*client_config(&thief, daemon.fingerprint).unwrap()).clone();
        client.client_auth_cert_resolver = stolen_cert(&phone, &thief);
        let outcome = connect(&server_for(&daemon, &phone), &Arc::new(client));
        assert!(outcome.client_felt_connected);
        outcome.assert_refused(
            bad_signature(),
            Error::AlertReceived(AlertDescription::DecryptError),
        );
    }

    #[test]
    fn daemon_certificate_without_its_key_is_refused_by_the_phone() {
        let (daemon, phone, thief) = (identity(), identity(), identity());
        let mut server = (*server_for(&thief, &phone)).clone();
        server.cert_resolver = stolen_cert(&daemon, &thief);
        let client = client_config(&phone, daemon.fingerprint).unwrap();
        let outcome = connect(&Arc::new(server), &client);
        assert!(!outcome.client_felt_connected);
        outcome.assert_refused(
            Error::AlertReceived(AlertDescription::DecryptError),
            bad_signature(),
        );
    }

    #[test]
    fn reconnecting_always_does_a_full_handshake() {
        let (daemon, phone) = (identity(), identity());
        let server = server_for(&daemon, &phone);
        let ours = client_config(&phone, daemon.fingerprint).unwrap();
        // The server must not depend on the client's good manners.
        let mut eager = (*ours).clone();
        eager.resumption = Resumption::in_memory_sessions(8);
        for client in [ours, Arc::new(eager)] {
            for _ in 0..2 {
                let outcome = connect(&server, &client);
                outcome.assert_connected();
                assert_eq!(outcome.kinds, [Some(HandshakeKind::Full); 2]);
                assert_eq!(outcome.tickets, 0);
            }
        }
    }

    #[test]
    fn revoked_phone_is_refused_when_it_reconnects() {
        let (daemon, phone) = (identity(), identity());
        let paired = Arc::new(AtomicBool::new(true));
        let allow = paired.clone();
        let server = server_config(&daemon, move |_| allow.load(Ordering::SeqCst)).unwrap();
        let mut client = (*client_config(&phone, daemon.fingerprint).unwrap()).clone();
        client.resumption = Resumption::in_memory_sessions(8);
        let client = Arc::new(client);

        connect(&server, &client).assert_connected();
        paired.store(false, Ordering::SeqCst);
        connect(&server, &client).assert_refused(
            unknown_key(),
            Error::AlertReceived(AlertDescription::AccessDenied),
        );
    }
}
