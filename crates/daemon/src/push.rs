//! Wakes a phone through our own ntfy server: the sending half of UnifiedPush.
//!
//! The payload is encrypted for one subscription (RFC 8291), so the server never sees it. It goes only
//! to the origin the owner configured. The endpoint comes from a phone, and all that is taken from it
//! is the name of a topic; the address to connect to is always the configured one.
//!
//! [`Push`] sends each new event of `events.rs` to every device that gave an address. A session never waits for
//! it: each device has a task of its own, which looks for the next event when it is done with the last one.
//!
//! Three things here are secret: the access token, the subscription's auth secret, and the endpoint,
//! because whoever knows a topic's name can read or write it. None of them gets into an error, and
//! [`Server`] and [`Subscription`] have no `Debug`.
//!
//! ```no_run
//! use jack_pilot::push::{Server, Subscription};
//! # async fn example(token: &str, endpoint: &str, key: &str, auth: &str) -> anyhow::Result<()> {
//! let server = Server::new("https://ntfy.example.internal", token, None)?;
//! let phone = Subscription::new(endpoint, key, auth)?;
//! server.send(&phone, b"Jack has a question").await?;
//! # Ok(())
//! # }
//! ```

use std::collections::HashSet;
use std::convert::Infallible;
use std::fmt;
use std::future::pending;
use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::Duration;

use anyhow::{anyhow, ensure, Context, Result};
use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64;
use base64::Engine;
use http_body_util::Full;
use hyper::body::Bytes;
use hyper::client::conn::http1;
use hyper::header::{HeaderValue, AUTHORIZATION, CONTENT_ENCODING, CONTENT_TYPE, HOST};
use hyper::{Request, StatusCode};
use hyper_util::rt::TokioIo;
use jack_pilot_proto::wire::{Attention, ControlEvent, ControlMessage, PushInfo, PushSubscription};
use jack_pilot_proto::Fingerprint;
use ring::aead::{Aad, LessSafeKey, Nonce, UnboundKey, AES_128_GCM, NONCE_LEN};
use ring::agreement::{agree_ephemeral, EphemeralPrivateKey, UnparsedPublicKey, ECDH_P256};
use ring::hkdf::{KeyType, Prk, Salt, HKDF_SHA256};
use ring::rand::{SecureRandom, SystemRandom};
use rustls::crypto::CryptoProvider;
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, ServerName};
use rustls::{CertificateError, ClientConfig, RootCertStore};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::TcpStream;
use tokio::task::spawn_blocking;
use tokio::time::sleep;
use tokio_rustls::TlsConnector;

use crate::admin::printable;
use crate::control::encode;
use crate::devices::Devices;
use crate::events::{Events, Follower};
use crate::session::note;
use crate::state::{PushConfig, State};

/// For everything together: name lookup, connection, TLS and the answer.
pub(crate) const TIMEOUT: Duration = Duration::from_secs(10);
/// How long the server keeps a message for a phone it cannot reach: 12 hours, in seconds.
const TTL: &str = "43200";
/// The most that is ever buffered of an answer. hyper accepts no smaller limit.
const MAX_ANSWER: usize = 8 << 10;

/// ntfy's limit for a message, and also the least that RFC 8291 lets every push server accept.
const MAX_MESSAGE: usize = 4096;
/// An uncompressed P-256 point.
const PUBLIC_KEY_LEN: usize = 65;
const SECRET_LEN: usize = 16;
/// Salt, record size, key length and key, as RFC 8188 orders them.
const HEADER_LEN: usize = SECRET_LEN + 4 + 1 + PUBLIC_KEY_LEN;
/// Largest payload: what is left after the header, the byte that ends the record and the tag.
pub const MAX_PAYLOAD: usize = MAX_MESSAGE - HEADER_LEN - 1 - 16;

/// Every event gets this long, so that the length doesn't tell the server which kind it is. More than any event
/// has: a session name is at most 32 characters.
const EVENT_LEN: usize = 1024;
/// How long to wait before each further try of the same event.
const WAITS: &[Duration] = &[
    Duration::from_secs(1),
    Duration::from_secs(5),
    Duration::from_secs(25),
];

/// Why a push was not delivered to the server. None of these says which phone it was for.
#[derive(Debug)]
pub enum PushError {
    /// The endpoint is not a topic on the configured server. Nothing was sent.
    Endpoint(&'static str),
    /// The phone's public key or auth secret is not valid. Nothing was sent.
    Keys,
    /// The payload is larger than [`MAX_PAYLOAD`]. Nothing was sent.
    TooLarge,
    /// This machine could not encrypt. Nothing was sent.
    Encryption,
    TimedOut,
    /// No connection, no trusted certificate, or no proper answer.
    Connection(io::Error),
    /// 401 or 403: the server does not take our token.
    Unauthorized,
    /// 404 or 410: the phone is no longer subscribed.
    Gone,
    /// 429: too many messages.
    RateLimited,
    /// The server wants the message sent elsewhere. It never is.
    Redirect(u16),
    /// Any other answer. ntfy says 507 when no phone has subscribed to the topic lately; it may again.
    Status(u16),
}

impl fmt::Display for PushError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Endpoint(why) => write!(f, "the push endpoint {why}"),
            Self::Keys => f.write_str("the subscription's keys are not valid"),
            Self::TooLarge => write!(f, "the payload is over {MAX_PAYLOAD} bytes"),
            Self::Encryption => f.write_str("could not encrypt the push message"),
            Self::TimedOut => f.write_str("the ntfy server took too long"),
            Self::Connection(_) => f.write_str("could not talk to the ntfy server"),
            Self::Unauthorized => f.write_str("the ntfy server refused the access token"),
            Self::Gone => f.write_str("the push subscription no longer exists"),
            Self::RateLimited => f.write_str("the ntfy server got too many messages"),
            Self::Redirect(status) => {
                write!(f, "the ntfy server answered with a redirect ({status})")
            }
            Self::Status(status) => write!(f, "the ntfy server answered with status {status}"),
        }
    }
}

impl std::error::Error for PushError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Connection(e) => Some(e),
            _ => None,
        }
    }
}

/// What a phone hands over so that it can be woken.
pub struct Subscription {
    endpoint: String,
    public_key: [u8; PUBLIC_KEY_LEN],
    auth: [u8; SECRET_LEN],
}

impl Subscription {
    /// The key and the auth secret are base64url without padding, as UnifiedPush gives them to an app.
    /// The endpoint is checked by [`Server::send`], which knows what to compare it with.
    pub fn new(
        endpoint: impl Into<String>,
        public_key: &str,
        auth: &str,
    ) -> Result<Self, PushError> {
        Ok(Self {
            endpoint: endpoint.into(),
            public_key: decode(public_key)?,
            auth: decode(auth)?,
        })
    }

    /// On a random topic and with keys that nobody keeps, so nobody can read what is sent there.
    fn of_nobody(server: &Origin) -> Result<Self, PushError> {
        let failed = |_| PushError::Encryption;
        let random = SystemRandom::new();
        let (mut topic, mut auth) = ([0_u8; 6], [0; SECRET_LEN]);
        random.fill(&mut topic).map_err(failed)?;
        random.fill(&mut auth).map_err(failed)?;
        let key = EphemeralPrivateKey::generate(&ECDH_P256, &random).map_err(failed)?;
        let public = key.compute_public_key().map_err(failed)?;
        let topic: String = topic.iter().map(|b| format!("{b:02x}")).collect();
        Ok(Self {
            endpoint: format!("{}/up{topic}?up=1", server.url()),
            public_key: public
                .as_ref()
                .try_into()
                .map_err(|_| PushError::Encryption)?,
            auth,
        })
    }
}

fn decode<const N: usize>(text: &str) -> Result<[u8; N], PushError> {
    let bytes = B64.decode(text).map_err(|_| PushError::Keys)?;
    bytes.try_into().map_err(|_| PushError::Keys)
}

/// Our ntfy server, the only place a push goes to.
pub struct Server {
    origin: Origin,
    authorization: HeaderValue,
    /// `None` if the configured origin is `http`.
    tls: Option<(TlsConnector, ServerName<'static>)>,
    timeout: Duration,
}

impl Server {
    /// `origin` is scheme, host and port, such as `https://ntfy.example.internal`. With `http` the
    /// token and the topics cross the network in the clear, so that is only for a network which
    /// encrypts by itself.
    ///
    /// The server's certificate has to come from an authority in the PEM file `ca_file`, or from one
    /// this machine trusts if there is no such file (as usual, `SSL_CERT_FILE` and `SSL_CERT_DIR` can
    /// replace those). This reads files, so call it once and keep the result.
    pub fn new(origin: &str, token: &str, ca_file: Option<&Path>) -> Result<Self> {
        let origin = Origin::of_server(origin)?;
        ensure!(
            is_token(token),
            "the ntfy access token is empty or has characters that no token has"
        );
        let mut authorization = HeaderValue::from_str(&format!("Bearer {token}"))?;
        authorization.set_sensitive(true);

        let tls = if origin.https {
            let name = origin.host.server_name()?;
            Some((TlsConnector::from(Arc::new(tls_config(ca_file)?)), name))
        } else {
            ensure!(
                ca_file.is_none(),
                "a CA file was given, but the ntfy server's address is http"
            );
            None
        };
        Ok(Self {
            origin,
            authorization,
            tls,
            timeout: TIMEOUT,
        })
    }

    /// [`Server::new`] for the settings of the owner, with an address that [`own_address`] accepts.
    pub(crate) fn configured(config: &PushConfig, token: &str) -> Result<Self> {
        own_address(config)?;
        Self::new(&config.server, token, config.ca_file.as_deref())
    }

    /// Encrypts `payload` for one phone and posts it, once. `Ok` means that the server took it, not
    /// that the phone got it.
    pub async fn send(&self, to: &Subscription, payload: &[u8]) -> Result<(), PushError> {
        let topic = self.topic(&to.endpoint).map_err(PushError::Endpoint)?;
        let message = encrypt(to, payload)?;
        let status = tokio::time::timeout(self.timeout, self.post(topic, message))
            .await
            .map_err(|_| PushError::TimedOut)?
            .map_err(PushError::Connection)?;
        match status.as_u16() {
            200..=299 => Ok(()),
            401 | 403 => Err(PushError::Unauthorized),
            404 | 410 => Err(PushError::Gone),
            429 => Err(PushError::RateLimited),
            status @ 300..=399 => Err(PushError::Redirect(status)),
            status => Err(PushError::Status(status)),
        }
    }

    /// What a device sent, in the one form that is stored, if it can be used with this server.
    fn check(&self, to: &PushSubscription) -> Result<PushSubscription, PushError> {
        let topic = self.topic(&to.endpoint).map_err(PushError::Endpoint)?;
        // This also finds a key that is not on the curve.
        encrypt(
            &Subscription::new("", &to.public_key, &to.auth_secret)?,
            b"",
        )?;
        Ok(PushSubscription {
            endpoint: format!("{}/{topic}?up=1", self.origin.url()),
            ..to.clone()
        })
    }

    /// The topic in an endpoint, if the endpoint is exactly what ntfy's app makes for our server:
    /// `<origin>/up<12 letters or digits>?up=1`. Without `up=1` the server could pass the message on to
    /// Google.
    fn topic<'a>(&self, endpoint: &'a str) -> Result<&'a str, &'static str> {
        let (origin, path) = Origin::parse(endpoint)?;
        if origin != self.origin {
            return Err("is not on the configured ntfy server");
        }
        path.strip_prefix('/')
            .and_then(|path| path.strip_suffix("?up=1"))
            .filter(|topic| {
                topic.strip_prefix("up").is_some_and(|random| {
                    random.len() == 12 && random.bytes().all(|b| b.is_ascii_alphanumeric())
                })
            })
            .ok_or("is not a UnifiedPush topic of ntfy")
    }

    async fn post(&self, topic: &str, message: Vec<u8>) -> io::Result<StatusCode> {
        let port = self.origin.port;
        let tcp = match &self.origin.host {
            Host::Name(name) => TcpStream::connect((name.as_str(), port)).await?,
            Host::V6(addr) => TcpStream::connect((*addr, port)).await?,
        };
        match &self.tls {
            Some((tls, name)) => {
                let stream = tls.connect(name.clone(), tcp).await?;
                self.exchange(stream, topic, message).await
            }
            None => self.exchange(tcp, topic, message).await,
        }
    }

    /// One request on one connection. The status says all we need, so the answer's body is not read.
    async fn exchange(
        &self,
        stream: impl AsyncRead + AsyncWrite + Unpin,
        topic: &str,
        message: Vec<u8>,
    ) -> io::Result<StatusCode> {
        let request = Request::post(format!("/{topic}?up=1"))
            .header(HOST, self.origin.authority())
            .header(AUTHORIZATION, &self.authorization)
            .header("TTL", TTL)
            .header(CONTENT_ENCODING, "aes128gcm")
            .header(CONTENT_TYPE, "application/octet-stream")
            .body(Full::new(Bytes::from(message)))
            .map_err(io::Error::other)?;
        let (mut sender, connection) = http1::Builder::new()
            .max_buf_size(MAX_ANSWER)
            .handshake(TokioIo::new(stream))
            .await
            .map_err(io::Error::other)?;
        // The connection does the work while we wait for the answer. It is not a task of its own, so
        // that it ends with this function, also at the timeout. Its errors arrive as the answer.
        let connection = async {
            let _ = connection.await;
            std::future::pending::<Infallible>().await
        };
        tokio::select! {
            answer = sender.send_request(request) => {
                answer.map(|answer| answer.status()).map_err(io::Error::other)
            }
            never = connection => match never {},
        }
    }
}

/// The address of the server in the settings, in the one form that can be compared. Refuses `http` where others
/// could read along, and the public server. No error quotes the address.
pub(crate) fn own_address(config: &PushConfig) -> Result<String> {
    let origin = Origin::of_server(&config.server)?;
    ensure!(
        !origin.host.is_public_ntfy(),
        "the address is the one of the public ntfy server. Jack Pilot uses only your own server"
    );
    ensure!(
        origin.https || origin.host.is_loopback() || config.plain_http,
        "the address of the ntfy server is http, and not a loopback address like 127.0.0.1. The access \
         token and the topics would cross the network in the clear. Use https. Only for a network that \
         encrypts by itself, write \"plain_http\": true into the part `push` of config.json by hand"
    );
    Ok(origin.url())
}

/// Whether a server could have given this as an access token.
pub(crate) fn is_token(text: &str) -> bool {
    !text.is_empty() && text.bytes().all(|b| b.is_ascii_graphic())
}

/// What [`try_out`] found.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Tried {
    /// Server and token are right.
    Good,
    /// The server doesn't take the token.
    Refused,
    /// Why nobody can tell. It has neither the token nor the topic nor the server's address.
    Trouble(String),
}

/// Posts one message to a random topic, to find out whether server and token are right. Nothing about a device or
/// a session is in it, and it says nothing about whether a phone gets a push. Waits for the answer. An error is
/// about the settings, and then nothing was sent.
pub(crate) fn try_out(config: &PushConfig, token: &str, limit: Duration) -> Result<Tried> {
    let mut server = Server::configured(config, token)?;
    server.timeout = limit;
    let try_it = || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .context("cannot start the runtime")?;
        let sent = runtime.block_on(async {
            let nobody = Subscription::of_nobody(&server.origin)?;
            server.send(&nobody, b"test").await
        });
        // Not by dropping it, which would wait for a name lookup that hangs.
        runtime.shutdown_background();
        anyhow::Ok(sent)
    };
    // In a thread of its own, because the caller can be in a runtime already.
    let sent = thread::scope(|scope| scope.spawn(try_it).join());
    let sent = sent.map_err(|_| anyhow!("the try of the ntfy server broke off"))??;
    Ok(match sent {
        // ntfy looks at the token first, and says 507 because nobody has subscribed to the topic.
        Ok(()) | Err(PushError::Status(507)) => Tried::Good,
        Err(PushError::Unauthorized) => Tried::Refused,
        Err(PushError::Gone) => Tried::Trouble(
            "the server does not know what to do with a message, so it may not be an ntfy server"
                .into(),
        ),
        Err(e) => Tried::Trouble(reason(&e)),
    })
}

/// Scheme, host and port, in the one form that can be compared.
#[derive(PartialEq, Eq)]
struct Origin {
    https: bool,
    host: Host,
    port: u16,
}

#[derive(PartialEq, Eq)]
enum Host {
    /// In lower case. Also an IPv4 address, which has only one usual form.
    Name(String),
    V6(Ipv6Addr),
}

impl Origin {
    /// Returns the origin and all that follows it. Refuses what URL parsers are known to disagree on.
    /// An error completes a sentence and never quotes the URL.
    fn parse(url: &str) -> Result<(Self, &str), &'static str> {
        let (scheme, rest) = url.split_once("://").ok_or("is not a full URL")?;
        let https = scheme.eq_ignore_ascii_case("https");
        if !https && !scheme.eq_ignore_ascii_case("http") {
            return Err("is neither http nor https");
        }
        let (authority, path) =
            rest.split_at(rest.find(['/', '?', '#', '\\']).unwrap_or(rest.len()));
        if authority.contains('@') {
            return Err("has a user name in it");
        }
        let (host, port) = if let Some(rest) = authority.strip_prefix('[') {
            let (addr, port) = rest.split_once(']').ok_or("has a bad host")?;
            (Host::V6(addr.parse().map_err(|_| "has a bad host")?), port)
        } else {
            let (name, port) = authority.split_at(authority.find(':').unwrap_or(authority.len()));
            let allowed = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.');
            if name.is_empty() || !name.bytes().all(allowed) {
                return Err("has a bad host");
            }
            (Host::Name(name.to_ascii_lowercase()), port)
        };
        let port = match port.strip_prefix(':') {
            None if port.is_empty() => default_port(https),
            // `parse` alone would take "+443" as well.
            Some(digits) if digits.bytes().all(|b| b.is_ascii_digit()) => digits
                .parse()
                .ok()
                .filter(|port| *port != 0)
                .ok_or("has a bad port")?,
            _ => return Err("has a bad port"),
        };
        Ok((Self { https, host, port }, path))
    }

    /// For the address of a server, which has nothing after the port.
    fn of_server(url: &str) -> Result<Self> {
        let (origin, path) =
            Self::parse(url).map_err(|why| anyhow!("the address of the ntfy server {why}"))?;
        ensure!(
            matches!(path, "" | "/"),
            "the address of the ntfy server has more than scheme, host and port"
        );
        Ok(origin)
    }

    /// The usual port is left out.
    fn url(&self) -> String {
        let scheme = if self.https { "https" } else { "http" };
        format!("{scheme}://{}", self.authority())
    }

    /// For the `Host` header.
    fn authority(&self) -> String {
        let host = match &self.host {
            Host::Name(name) => name.clone(),
            Host::V6(addr) => format!("[{addr}]"),
        };
        if self.port == default_port(self.https) {
            return host;
        }
        format!("{host}:{}", self.port)
    }
}

impl Host {
    /// Only an address: a name like `localhost` can lead anywhere.
    fn is_loopback(&self) -> bool {
        match self {
            Self::Name(name) => name.parse().is_ok_and(|addr: Ipv4Addr| addr.is_loopback()),
            Self::V6(addr) => addr.is_loopback(),
        }
    }

    /// Whether it belongs to the public service of the makers of ntfy. The last two labels are compared one by one,
    /// so that this code has the name of no public server: a search for those has to find nothing here.
    fn is_public_ntfy(&self) -> bool {
        let Self::Name(name) = self else {
            return false;
        };
        let mut labels = name.trim_end_matches('.').rsplit('.');
        (labels.next(), labels.next()) == (Some("sh"), Some("ntfy"))
    }

    fn server_name(&self) -> Result<ServerName<'static>> {
        match self {
            Self::Name(name) => ServerName::try_from(name.clone())
                .context("the address of the ntfy server has a bad host"),
            Self::V6(addr) => Ok(IpAddr::V6(*addr).into()),
        }
    }
}

fn default_port(https: bool) -> u16 {
    if https {
        443
    } else {
        80
    }
}

// The same provider as for the paired devices, for the reason given there.
#[allow(deprecated)]
fn provider() -> Arc<CryptoProvider> {
    Arc::new(rustls::crypto::ring::default_provider())
}

fn tls_config(ca_file: Option<&Path>) -> Result<ClientConfig> {
    let mut roots = RootCertStore::empty();
    if let Some(path) = ca_file {
        let shown = path.display();
        for cert in CertificateDer::pem_file_iter(path)
            .with_context(|| format!("could not read the CA file {shown}"))?
        {
            let cert = cert.with_context(|| format!("the CA file {shown} is damaged"))?;
            roots
                .add(cert)
                .with_context(|| format!("the CA file {shown} has an unusable certificate"))?;
        }
        ensure!(
            !roots.is_empty(),
            "the CA file {shown} has no certificate in it"
        );
    } else {
        // Some systems hold a few certificates that rustls cannot read. They are just not trusted.
        roots.add_parsable_certificates(rustls_native_certs::load_native_certs().certs);
        ensure!(
            !roots.is_empty(),
            "this machine has no trusted certificate authorities"
        );
    }
    let mut config = ClientConfig::builder_with_provider(provider())
        .with_protocol_versions(&[&rustls::version::TLS13])?
        .with_root_certificates(roots)
        .with_no_client_auth();
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(config)
}

/// RFC 8291: one record of `aes128gcm`, under a key that only the phone can work out.
fn encrypt(to: &Subscription, payload: &[u8]) -> Result<Vec<u8>, PushError> {
    if payload.len() > MAX_PAYLOAD {
        return Err(PushError::TooLarge);
    }
    let failed = |_| PushError::Encryption;
    let random = SystemRandom::new();
    let mut salt = [0; SECRET_LEN];
    random.fill(&mut salt).map_err(failed)?;
    let ours = EphemeralPrivateKey::generate(&ECDH_P256, &random).map_err(failed)?;
    let our_public = ours.compute_public_key().map_err(failed)?;
    let theirs = UnparsedPublicKey::new(&ECDH_P256, &to.public_key);
    // This fails when their key is not a point on the curve.
    agree_ephemeral(ours, &theirs, |shared| {
        seal(shared, our_public.as_ref(), to, &salt, payload)
    })
    .map_err(|_| PushError::Keys)?
    .map_err(failed)
}

/// Everything after the key agreement. Separate because `ring` takes no given private key, and the
/// RFC's example needs one.
fn seal(
    shared: &[u8],
    our_public: &[u8],
    to: &Subscription,
    salt: &[u8; SECRET_LEN],
    payload: &[u8],
) -> Result<Vec<u8>, ring::error::Unspecified> {
    let (key, nonce) = content_key(shared, &to.auth, &to.public_key, our_public, salt)?;

    // The 2 marks the last record, and here the only one.
    let mut record = [payload, &[2]].concat();
    key.seal_in_place_append_tag(nonce, Aad::empty(), &mut record)?;

    let mut message = Vec::with_capacity(HEADER_LEN + record.len());
    message.extend_from_slice(salt);
    message.extend_from_slice(&(MAX_MESSAGE as u32).to_be_bytes());
    message.push(PUBLIC_KEY_LEN as u8);
    message.extend_from_slice(our_public);
    message.extend_from_slice(&record);
    Ok(message)
}

fn content_key(
    shared: &[u8],
    auth: &[u8],
    phone_public: &[u8],
    our_public: &[u8],
    salt: &[u8],
) -> Result<(LessSafeKey, Nonce), ring::error::Unspecified> {
    let combined = Salt::new(HKDF_SHA256, auth).extract(shared);
    let input: [u8; 32] = expand(&combined, &[b"WebPush: info\0", phone_public, our_public])?;
    let prk = Salt::new(HKDF_SHA256, salt).extract(&input);
    let key: [u8; 16] = expand(&prk, &[b"Content-Encoding: aes128gcm\0"])?;
    let nonce: [u8; NONCE_LEN] = expand(&prk, &[b"Content-Encoding: nonce\0"])?;
    Ok((
        LessSafeKey::new(UnboundKey::new(&AES_128_GCM, &key)?),
        Nonce::assume_unique_for_key(nonce),
    ))
}

fn expand<const N: usize>(prk: &Prk, info: &[&[u8]]) -> Result<[u8; N], ring::error::Unspecified> {
    struct Len(usize);
    impl KeyType for Len {
        fn len(&self) -> usize {
            self.0
        }
    }
    let mut out = [0; N];
    prk.expand(info, Len(N))?.fill(&mut out)?;
    Ok(out)
}

/// Sends the events to the devices that gave an address. A cheap handle.
///
/// A push can be missing: the phone gets the facts from its connection.
#[derive(Clone)]
pub(crate) struct Push(Arc<Shared>);

struct Shared {
    server: Server,
    devices: Devices,
    events: Events,
    waits: &'static [Duration],
    /// The devices that have a task.
    followed: Mutex<HashSet<Fingerprint>>,
}

impl Push {
    /// `None` if there is no push server, or if its settings can't be used: then a line in the log says why. The
    /// daemon does all else without it. It sends what happens from now on, and nothing older.
    pub fn open(state: &State) -> Option<Self> {
        let server = state.config().push().and_then(|config| {
            let Some(config) = config else {
                return Ok(None);
            };
            Server::configured(&config, &state.push_token()?).map(Some)
        });
        match server {
            Ok(server) => Some(Self::start(server?, state.devices(), state.events(), WAITS)),
            Err(e) => {
                note(&printable(&format!("push is off: {e:#}")));
                None
            }
        }
    }

    fn start(server: Server, devices: Devices, events: Events, waits: &'static [Duration]) -> Self {
        let this = Self(Arc::new(Shared {
            server,
            devices,
            events,
            waits,
            followed: Mutex::default(),
        }));
        for device in this.0.devices.list() {
            if this.subscription(&device.fingerprint).is_some() {
                this.follow(device.fingerprint);
            }
        }
        this
    }

    /// What `ready` says to this device.
    pub fn info(&self, device: &Fingerprint) -> PushInfo {
        PushInfo {
            server: self.0.server.origin.url(),
            registered: self.subscription(device).is_some(),
        }
    }

    /// See [`Server::check`].
    pub fn check(&self, to: &PushSubscription) -> Result<PushSubscription, PushError> {
        self.0.server.check(to)
    }

    /// Each event after this goes to the device too. `to` comes from [`Push::check`]. False if the device is not
    /// paired any more. Waits for the disk.
    pub fn register(&self, device: &Fingerprint, to: PushSubscription) -> Result<bool> {
        let paired = self.0.devices.set_push(device, to)?;
        if paired {
            self.follow(*device);
        }
        Ok(paired)
    }

    /// `None` also for one that is not on the configured server, because the setting has changed since.
    fn subscription(&self, device: &Fingerprint) -> Option<(PushSubscription, Subscription)> {
        let stored = self.0.devices.get(device)?.push?;
        self.0.server.topic(&stored.endpoint).ok()?;
        let keys = (&stored.public_key, &stored.auth_secret);
        let phone = Subscription::new(&stored.endpoint, keys.0, keys.1).ok()?;
        Some((stored, phone))
    }

    fn followed(&self) -> MutexGuard<'_, HashSet<Fingerprint>> {
        // No change here can panic halfway.
        let lock = self.0.followed.lock();
        lock.unwrap_or_else(PoisonError::into_inner)
    }

    fn follow(&self, device: Fingerprint) {
        if self.followed().insert(device) {
            // Not in the task, which can begin later than the next event comes.
            let events = self.0.events.follow(None);
            tokio::spawn(self.clone().run(device, events));
        }
    }

    /// Ends as soon as the device has no subscription, whatever is going on then.
    async fn run(self, device: Fingerprint, mut events: Follower) {
        let mut changed = self.0.devices.push_changed();
        loop {
            let gone = async {
                while self.subscription(&device).is_some() {
                    // The sender is in the list of devices, so it is never gone.
                    let _ = changed.changed().await;
                }
            };
            tokio::select! {
                biased;
                () = gone => {}
                never = self.send_all(&device, &mut events) => match never {},
            }
            // Under the lock, so that a new registration either is seen here or finds no task.
            let mut followed = self.followed();
            if self.subscription(&device).is_none() {
                followed.remove(&device);
                return;
            }
        }
    }

    /// One after the other, so there is never more than one request for a device.
    async fn send_all(&self, device: &Fingerprint, events: &mut Follower) -> Infallible {
        // Only what is new, or a server that is away for hours would fill the log.
        let mut said = None;
        loop {
            let event = events.next_open().await;
            let failed = self.deliver(device, &event, events).await.err();
            let trouble = failed.as_ref().map(reason);
            if trouble != said {
                let to = self.name(device);
                note(&match &trouble {
                    Some(why) => format!("an event was not pushed to {to}: {why}"),
                    None => format!("events are pushed to {to} again"),
                });
                said = trouble;
            }
        }
    }

    /// Sends one event, a few times if that can help. It ends early if somebody handles the event meanwhile.
    async fn deliver(
        &self,
        device: &Fingerprint,
        event: &Attention,
        events: &Follower,
    ) -> Result<(), PushError> {
        let message = event_message(event);
        let mut waits = self.0.waits.iter();
        loop {
            // Anew for each try: the device can have given another address.
            let Some((stored, phone)) = self.subscription(device) else {
                return pending().await; // `run` ends this.
            };
            let error = match self.0.server.send(&phone, &message).await {
                Ok(()) => return Ok(()),
                Err(PushError::Gone) => {
                    self.forget(device, stored).await;
                    continue;
                }
                Err(e) => e,
            };
            let Some(wait) = waits.next().filter(|_| can_pass(&error)) else {
                return Err(error);
            };
            sleep(*wait).await;
            if !events.is_open(event.id) {
                return Err(error);
            }
        }
    }

    /// The server doesn't know this subscription any more. The phone hears of it when it connects.
    async fn forget(&self, device: &Fingerprint, gone: PushSubscription) {
        note(&format!(
            "the ntfy server does not know the subscription of {} any more; it is forgotten until the device \
             registers again",
            self.name(device)
        ));
        let (devices, device) = (self.0.devices.clone(), *device);
        let forget = move || {
            if let Err(e) = devices.forget_push(&device, Some(&gone)) {
                note(&printable(&format!("{e:#}")));
            }
        };
        let _ = spawn_blocking(forget).await;
    }

    /// For the log.
    fn name(&self, device: &Fingerprint) -> String {
        let device = self.0.devices.get(device);
        device.map_or("a device".into(), |d| printable(&d.name))
    }
}

/// The event as a connection sends it, as long as every other one. JSON may have spaces at its end.
fn event_message(event: &Attention) -> Vec<u8> {
    let event = ControlMessage::Event(ControlEvent::Attention(event.clone()));
    let mut message = encode(&event).into_bytes();
    message.resize(message.len().max(EVENT_LEN), b' ');
    message
}

/// Whether the same message can get through a little later.
fn can_pass(error: &PushError) -> bool {
    matches!(
        error,
        PushError::TimedOut
            | PushError::Connection(_)
            | PushError::RateLimited
            | PushError::Status(500..)
    )
}

/// The error for the log, without the server's address, which rustls names when the certificate is for another
/// one.
fn reason(error: &PushError) -> String {
    let PushError::Connection(e) = error else {
        return error.to_string();
    };
    let tls = e.get_ref().and_then(|e| e.downcast_ref());
    let why = match tls {
        Some(rustls::Error::InvalidCertificate(bad)) => match bad {
            CertificateError::NotValidForName | CertificateError::NotValidForNameContext { .. } => {
                "its certificate is for another name".into()
            }
            CertificateError::UnknownIssuer => {
                "its certificate is from an authority that is not trusted here".into()
            }
            CertificateError::Expired | CertificateError::ExpiredContext { .. } => {
                "its certificate has expired".into()
            }
            _ => "its certificate is not valid".into(),
        },
        Some(_) => "there is no TLS connection".into(),
        None => e.to_string(),
    };
    format!("{error}: {why}")
}

#[cfg(test)]
#[allow(dead_code)] // No test uses all of it.
#[path = "../tests/common/ntfy.rs"]
mod ntfy;

#[cfg(test)]
mod tests {
    use std::io::{ErrorKind, Read, Write};
    use std::net::TcpListener;
    use std::thread::{self, JoinHandle};
    use std::time::Instant;

    use tokio_rustls::TlsAcceptor;

    use super::*;
    use crate::devices::Device;
    use crate::events::{Kind, Teller};
    use crate::state::tests::private_tempdir;
    use crate::state::Config;

    const TOKEN: &str = "tk_invented0token0for0tests";
    const TOPIC: &str = "upAbCdEf123456";
    const OK: &str = "HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n";

    // The example of RFC 8291, section 5 and appendix A.
    const RFC_PAYLOAD: &[u8] = b"When I grow up, I want to be a watermelon";
    const RFC_PHONE_KEY: &str =
        "BCVxsr7N_eNgVRqvHtD0zTZsEc6-VV-JvLexhqUzORcxaOzi6-AYWXvTBHm4bjyPjs7Vd8pZGH6SRpkNtoIAiw4";
    const RFC_AUTH: &str = "BTBZMqHH6r4Tts7J_aSIgg";
    const RFC_OUR_KEY: &str =
        "BP4z9KsN6nGRTbVYI_c7VJSPQTBtkgcy27mlmlMoZIIgDll6e3vCYLocInmYWAmS6TlzAC8wEqKK6PBru3jl7A8";
    const RFC_SHARED: &str = "kyrL1jIIOHEzg3sM2ZWRHDRB62YACZhhSlknJ672kSs";
    const RFC_SALT: &str = "DGv6ra1nlYgDCS1FRnbzlw";
    const RFC_MESSAGE: &str = "DGv6ra1nlYgDCS1FRnbzlwAAEABBBP4z9KsN6nGRTbVYI_c7VJSPQTBtkgcy27ml\
        mlMoZIIgDll6e3vCYLocInmYWAmS6TlzAC8wEqKK6PBru3jl7A_yl95bQpu6cVPT\
        pK4Mqgkf1CXztLVBSt2Ks3oZwbuwXPXLWyouBWLVWGNWQexSgSxsj_Qulcy4a-fN";

    /// A phone with its private key.
    struct Phone {
        private: EphemeralPrivateKey,
        public: String,
    }

    impl Phone {
        fn new() -> Self {
            let private = EphemeralPrivateKey::generate(&ECDH_P256, &SystemRandom::new()).unwrap();
            let public = B64.encode(private.compute_public_key().unwrap());
            Self { private, public }
        }

        fn subscription(&self, endpoint: &str) -> Subscription {
            Subscription::new(endpoint, &self.public, RFC_AUTH).unwrap()
        }

        fn decrypt(self, message: &[u8]) -> Vec<u8> {
            let (header, record) = message.split_at(HEADER_LEN);
            let (salt, rest) = header.split_at(SECRET_LEN);
            assert_eq!(rest[..5], [0, 0, 16, 0, 65], "record size and key length");
            let sender = &rest[5..];
            let (public, auth) = (
                B64.decode(self.public).unwrap(),
                B64.decode(RFC_AUTH).unwrap(),
            );
            let peer = UnparsedPublicKey::new(&ECDH_P256, sender);
            let (key, nonce) = agree_ephemeral(self.private, &peer, |shared| {
                content_key(shared, &auth, &public, sender, salt).unwrap()
            })
            .unwrap();
            let mut record = record.to_vec();
            let plain = key.open_in_place(nonce, Aad::empty(), &mut record).unwrap();
            let (end, payload) = plain.split_last().unwrap();
            assert_eq!(*end, 2);
            payload.to_vec()
        }
    }

    fn listen() -> (TcpListener, u16) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        (listener, port)
    }

    /// The system finishes a connection before anybody accepts it, so one that was made is still here.
    fn connections(listener: &TcpListener) -> usize {
        listener.set_nonblocking(true).unwrap();
        let mut count = 0;
        loop {
            match listener.accept() {
                Ok(_) => count += 1,
                Err(e) if e.kind() == ErrorKind::WouldBlock => return count,
                Err(e) => panic!("{e}"),
            }
        }
    }

    fn server(origin: &str) -> Server {
        Server::new(origin, TOKEN, None).unwrap_or_else(|e| panic!("{origin}: {e:#}"))
    }

    /// Reads one request with its body.
    fn read_request(stream: &mut impl Read) -> (String, Vec<u8>) {
        let mut head = Vec::new();
        while !head.ends_with(b"\r\n\r\n") {
            let mut byte = [0];
            stream.read_exact(&mut byte).unwrap();
            head.push(byte[0]);
        }
        let head = String::from_utf8(head).unwrap();
        let length = head
            .lines()
            .find_map(|line| line.strip_prefix("content-length: "))
            .expect("no length");
        let mut body = vec![0; length.parse().unwrap()];
        stream.read_exact(&mut body).unwrap();
        (head, body)
    }

    /// Takes one request and gives `answer`. Returns the listener too, to look for more connections.
    fn answer_once(
        listener: TcpListener,
        answer: String,
    ) -> JoinHandle<(TcpListener, String, Vec<u8>)> {
        thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let (head, body) = read_request(&mut stream);
            stream.write_all(answer.as_bytes()).unwrap();
            (listener, head, body)
        })
    }

    /// Sends to a server that gives `answer`, and checks that there was one connection only.
    async fn send_and_get(answer: impl Into<String>) -> Result<(), PushError> {
        let (listener, port) = listen();
        let origin = format!("http://127.0.0.1:{port}");
        let ntfy = answer_once(listener, answer.into());
        let phone = Phone::new().subscription(&format!("{origin}/{TOPIC}?up=1"));
        let result = server(&origin).send(&phone, b"hello").await;
        let (listener, ..) = ntfy.join().unwrap();
        assert_eq!(connections(&listener), 0, "it connected a second time");
        result
    }

    #[test]
    fn push_encryption_matches_the_example_in_rfc_8291() {
        let phone = Subscription::new("", RFC_PHONE_KEY, RFC_AUTH).unwrap();
        let message = seal(
            &B64.decode(RFC_SHARED).unwrap(),
            &B64.decode(RFC_OUR_KEY).unwrap(),
            &phone,
            &decode(RFC_SALT).unwrap(),
            RFC_PAYLOAD,
        )
        .unwrap();
        assert_eq!(B64.encode(message), RFC_MESSAGE);
    }

    #[test]
    fn push_messages_can_be_read_by_the_phone_and_never_repeat() {
        let phone = Phone::new();
        let subscription = phone.subscription("");
        let first = encrypt(&subscription, RFC_PAYLOAD).unwrap();
        let second = encrypt(&subscription, RFC_PAYLOAD).unwrap();
        assert_ne!(first[..SECRET_LEN], second[..SECRET_LEN], "same salt");
        assert_ne!(first[21..HEADER_LEN], second[21..HEADER_LEN], "same key");
        assert_eq!(phone.decrypt(&first), RFC_PAYLOAD);
    }

    #[test]
    fn push_payloads_fit_into_one_message() {
        let phone = Phone::new();
        let subscription = phone.subscription("");
        let largest = vec![b'x'; MAX_PAYLOAD];
        let message = encrypt(&subscription, &largest).unwrap();
        assert_eq!(message.len(), 4096);
        assert_eq!(phone.decrypt(&message), largest);
        assert!(matches!(
            encrypt(&subscription, &[0; MAX_PAYLOAD + 1]),
            Err(PushError::TooLarge)
        ));
    }

    #[test]
    fn push_keys_that_are_not_valid_are_refused() {
        for (key, auth) in [
            ("", RFC_AUTH),
            (RFC_AUTH, RFC_AUTH),
            (RFC_PHONE_KEY, ""),
            (RFC_PHONE_KEY, "BTBZMqHH6r4Tts7J_aSI"),
            (RFC_PHONE_KEY, "BTBZMqHH6r4Tts7J_aSIgg=="),
            (RFC_PHONE_KEY, "BTBZMqHH6r4Tts7J/aSIgg"),
        ] {
            let made = Subscription::new("", key, auth);
            assert!(matches!(made, Err(PushError::Keys)), "{key} {auth}");
        }
        // The right length, but no point on the curve.
        let mut key = B64.decode(RFC_PHONE_KEY).unwrap();
        key[64] ^= 1;
        let phone = Subscription::new("", &B64.encode(key), RFC_AUTH).unwrap();
        assert!(matches!(encrypt(&phone, b"hello"), Err(PushError::Keys)));
    }

    #[tokio::test]
    async fn push_endpoints_elsewhere_are_refused_before_any_traffic() {
        let (ours, port) = listen();
        let (evil, other) = listen();
        let path = format!("{TOPIC}?up=1");
        let refused = |https: bool| {
            let (scheme, wrong) = if https {
                ("https", "http")
            } else {
                ("http", "https")
            };
            let mut urls = vec![
                // Another host. This name leads to the same listener, so a connection would show.
                format!("{scheme}://localhost:{port}/{path}"),
                format!("{scheme}://127.0.0.1.:{port}/{path}"),
                format!("{scheme}://127.1:{port}/{path}"),
                format!("{scheme}://2130706433:{port}/{path}"),
                format!("{scheme}://[::ffff:127.0.0.1]:{port}/{path}"),
                // Another port.
                format!("{scheme}://127.0.0.1:{other}/{path}"),
                format!("{scheme}://127.0.0.1/{path}"),
                format!("{scheme}://127.0.0.1:/{path}"),
                format!("{scheme}://127.0.0.1:+{port}/{path}"),
                format!("{scheme}://127.0.0.1:{}/{path}", u32::from(port) + 65536),
                // Another scheme.
                format!("{wrong}://127.0.0.1:{port}/{path}"),
                format!("ftp://127.0.0.1:{port}/{path}"),
                format!("//127.0.0.1:{port}/{path}"),
                format!("127.0.0.1:{port}/{path}"),
                // Something in front of the real host.
                format!("{scheme}://127.0.0.1:{port}@127.0.0.1:{other}/{path}"),
                format!("{scheme}://127.0.0.1@127.0.0.1:{port}/{path}"),
                format!("{scheme}://@127.0.0.1:{port}/{path}"),
                format!("{scheme}://127.0.0.1:{port}\\@127.0.0.1:{other}/{path}"),
                format!("{scheme}://127.0.0.1:{other}\\@127.0.0.1:{port}/{path}"),
                format!("{scheme}://127.0.0.1:{port}#@127.0.0.1:{other}/{path}"),
                format!("{scheme}://127.0.0.1:{port}?@127.0.0.1:{other}/{path}"),
                format!("{scheme}:///127.0.0.1:{port}/{path}"),
                format!("{scheme}://127.0.0.1%2f:{port}/{path}"),
                format!("{scheme}://127.0.0.1\t:{port}/{path}"),
                format!(" {scheme}://127.0.0.1:{port}/{path}"),
                String::new(),
            ];
            // The right server, but not one topic.
            for path in [
                "",
                "/",
                "/?up=1",
                "/up?up=1",
                "/upAbCdEf12345?up=1",
                "/upAbCdEf1234567?up=1",
                "/myAbCdEf123456?up=1",
                "/upAbCdEf12345-?up=1",
                "/upAbCdEf12345\u{e9}?up=1",
                "/upAbCdEf123456",
                "/upAbCdEf123456?",
                "/upAbCdEf123456?up=0",
                "/upAbCdEf123456?up=1&email=a@example.com",
                "/upAbCdEf123456?email=a&up=1",
                "/upAbCdEf123456?up=1#x",
                "/upAbCdEf123456/?up=1",
                "/upAbCdEf123456/json?up=1",
                "/upAbCdEf123456,upAbCdEf123457?up=1",
                "//upAbCdEf123456?up=1",
                "/x/../upAbCdEf123456?up=1",
                "/../upAbCdEf123456?up=1",
                "/%2e%2e/upAbCdEf123456?up=1",
                "/x%2fupAbCdEf123456?up=1",
                "/upAbCdEf12345%36?up=1",
                "/upAbCdEf123456?up=1\r\nX-Evil: 1",
                "/upAbCdEf123456 ?up=1",
                "\\upAbCdEf123456?up=1",
            ] {
                urls.push(format!("{scheme}://127.0.0.1:{port}{path}"));
            }
            urls
        };
        for https in [false, true] {
            let origin = format!("http{}://127.0.0.1:{port}", if https { "s" } else { "" });
            let mut server = server(&origin);
            server.timeout = Duration::from_millis(300);
            for url in refused(https) {
                let result = server.send(&Phone::new().subscription(&url), b"x").await;
                assert!(
                    matches!(result, Err(PushError::Endpoint(_))),
                    "{url:?} for {origin}: {result:?}"
                );
            }
            assert_eq!(connections(&ours), 0);
            assert_eq!(connections(&evil), 0);

            // The same way of counting does see an endpoint that is right.
            let phone = Phone::new().subscription(&format!("{origin}/{path}"));
            assert!(matches!(
                server.send(&phone, b"x").await,
                Err(PushError::TimedOut)
            ));
            assert_eq!(connections(&ours), 1);
        }
    }

    #[test]
    fn push_endpoints_are_compared_as_origins_and_not_as_text() {
        for (origin, endpoint) in [
            (
                "https://ntfy.example.internal",
                "https://ntfy.example.internal",
            ),
            (
                "https://ntfy.example.internal/",
                "https://ntfy.example.internal:443",
            ),
            (
                "https://ntfy.example.internal:443",
                "HTTPS://NTFY.Example.Internal",
            ),
            (
                "https://NTFY.example.internal",
                "https://ntfy.example.internal:0443",
            ),
            ("http://192.0.2.10", "http://192.0.2.10:80"),
            (
                "https://[2001:db8::a]",
                "https://[2001:DB8:0:0:0:0:0:A]:443",
            ),
            ("http://[2001:db8::a]:8080", "http://[2001:db8:0::a]:8080"),
        ] {
            let endpoint = format!("{endpoint}/{TOPIC}?up=1");
            assert_eq!(server(origin).topic(&endpoint), Ok(TOPIC), "{origin}");
        }
        for (origin, endpoint) in [
            (
                "https://ntfy.example.internal",
                "http://ntfy.example.internal",
            ),
            (
                "https://ntfy.example.internal",
                "http://ntfy.example.internal:443",
            ),
            (
                "http://ntfy.example.internal",
                "https://ntfy.example.internal",
            ),
            (
                "http://ntfy.example.internal",
                "https://ntfy.example.internal:80",
            ),
            (
                "https://ntfy.example.internal",
                "https://ntfy.example.internal:8443",
            ),
            (
                "https://ntfy.example.internal",
                "https://ntfy.example.internal.evil.example",
            ),
            (
                "https://ntfy.example.internal",
                "https://evil-ntfy.example.internal",
            ),
            (
                "https://ntfy.example.internal",
                "https://ntfy.example.internal.",
            ),
            (
                "https://ntfy.example.internal",
                "https://ntfy.ex\u{430}mple.internal",
            ),
            ("https://ntfy.example.internal", "https://good@evil"),
            (
                "https://ntfy.example.internal",
                "https://ntfy.example.internal@evil.example",
            ),
            ("https://[2001:db8::a]", "https://[2001:db8::b]"),
            ("https://[2001:db8::a]", "https://2001:db8::a"),
            ("https://[2001:db8::a]", "https://[2001:db8::a%25en0]"),
            ("https://[2001:db8::a]", "https://[2001:db8::a]x"),
            ("https://[2001:db8::a]", "https://[2001:db8::a"),
        ] {
            let endpoint = format!("{endpoint}/{TOPIC}?up=1");
            assert!(server(origin).topic(&endpoint).is_err(), "{endpoint}");
        }
        assert_eq!(
            server("https://good").topic(&format!("https://good@evil/{TOPIC}?up=1")),
            Err("has a user name in it")
        );
    }

    #[test]
    fn push_settings_that_make_no_sense_are_refused() {
        for origin in [
            "",
            "ntfy.example.internal",
            "ftp://ntfy.example.internal",
            "https://",
            "https://:443",
            "https://ntfy.example.internal:0",
            "https://ntfy.example.internal:65536",
            "https://user:hunter2@ntfy.example.internal",
            "https://ntfy.example.internal/base",
            "https://ntfy.example.internal/?a",
            "https://ntfy.example.internal#a",
            "https://ntfy..example.internal",
            "https://ntfy_1.example.internal",
        ] {
            let Err(error) = Server::new(origin, TOKEN, None) else {
                panic!("{origin} was accepted");
            };
            assert!(!format!("{error:?}").contains("hunter2"));
        }
        for token in ["", "tk_a b", "tk_a\r\nX-Evil: 1", "tk_a\n", "tk_\u{e9}"] {
            let Err(error) = Server::new("http://192.0.2.10", token, None) else {
                panic!("{token:?} was accepted");
            };
            assert!(!format!("{error:?}").contains("tk_"), "{error:?}");
        }
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("ca.pem");
        let refused = |origin: &str, file: &Path| Server::new(origin, TOKEN, Some(file)).is_err();
        assert!(refused("https://192.0.2.10", &file), "no such file");
        std::fs::write(&file, "nothing in here").unwrap();
        assert!(refused("https://192.0.2.10", &file), "no certificate");
        assert!(refused("http://192.0.2.10", &file), "no TLS to use it for");
    }

    #[tokio::test]
    async fn push_requests_are_what_ntfy_expects() {
        let (listener, port) = listen();
        let origin = format!("http://127.0.0.1:{port}");
        let ntfy = answer_once(listener, OK.into());
        let phone = Phone::new();
        let subscription = phone.subscription(&format!("{origin}/{TOPIC}?up=1"));
        let server = server(&origin);
        assert_eq!(server.timeout, Duration::from_secs(10));
        server.send(&subscription, b"a question").await.unwrap();

        let (_, head, body) = ntfy.join().unwrap();
        let mut lines: Vec<&str> = head.trim_end().lines().collect();
        assert_eq!(lines.remove(0), format!("POST /{TOPIC}?up=1 HTTP/1.1"));
        lines.sort_unstable();
        assert_eq!(
            lines,
            [
                format!("authorization: Bearer {TOKEN}").as_str(),
                "content-encoding: aes128gcm",
                &format!("content-length: {}", body.len()),
                "content-type: application/octet-stream",
                &format!("host: 127.0.0.1:{port}"),
                "ttl: 43200",
            ]
        );
        assert_eq!(phone.decrypt(&body), b"a question");
    }

    #[tokio::test]
    async fn push_answers_become_different_errors() {
        for status in [200, 201, 202, 204] {
            let answer = format!("HTTP/1.1 {status} x\r\nContent-Length: 0\r\n\r\n");
            send_and_get(answer).await.unwrap();
        }
        for (status, expected) in [
            (401, "Unauthorized"),
            (403, "Unauthorized"),
            (404, "Gone"),
            (410, "Gone"),
            (429, "RateLimited"),
            (400, "Status(400)"),
            (413, "Status(413)"),
            (500, "Status(500)"),
            (507, "Status(507)"),
        ] {
            let answer = format!("HTTP/1.1 {status} x\r\nContent-Length: 0\r\n\r\n");
            let error = send_and_get(answer).await.unwrap_err();
            assert_eq!(format!("{error:?}"), expected);
        }
    }

    #[tokio::test]
    async fn push_redirects_are_reported_and_not_followed() {
        let (elsewhere, port) = listen();
        for status in [300, 301, 302, 303, 307, 308] {
            let to = format!("http://127.0.0.1:{port}/{TOPIC}?up=1");
            // `send_and_get` checks that the first server is not asked again either.
            for to in [to.as_str(), "/upAbCdEf123457?up=1"] {
                let answer =
                    format!("HTTP/1.1 {status} x\r\nLocation: {to}\r\nContent-Length: 0\r\n\r\n");
                let result = send_and_get(answer).await;
                assert!(
                    matches!(result, Err(PushError::Redirect(s)) if s == status),
                    "{status}: {result:?}"
                );
            }
        }
        assert_eq!(connections(&elsewhere), 0);
    }

    #[tokio::test]
    async fn push_answers_that_are_broken_or_too_long_are_errors() {
        // Also proves that nothing is sent again after a lost connection.
        for answer in [
            String::new(),
            "HTTP/1.1 2".into(),
            "hello\r\n\r\n".into(),
            format!("HTTP/1.1 200 OK\r\nX: {}", "x".repeat(MAX_ANSWER)),
        ] {
            let result = send_and_get(answer).await;
            assert!(
                matches!(result, Err(PushError::Connection(_))),
                "{result:?}"
            );
        }
        // The body is not waited for, however long it claims to be.
        let started = Instant::now();
        let answer = "HTTP/1.1 200 OK\r\nContent-Length: 999999999\r\n\r\nxxx";
        send_and_get(answer).await.unwrap();
        assert!(started.elapsed() < TIMEOUT / 2);
    }

    #[tokio::test]
    async fn push_gives_up_on_a_server_that_is_silent_or_slow() {
        // Nobody accepts here: over http the answer never comes, over https the handshake never ends.
        let (_silent, port) = listen();
        // This one always sends a little more, so a limit on each single read would not end it.
        let (slow, slow_port) = listen();
        thread::spawn(move || {
            let (mut stream, _) = slow.accept().unwrap();
            // An answer that comes before the request is a different error, not a timeout.
            read_request(&mut stream);
            stream.write_all(b"HTTP/1.1 200 OK\r\nX: ").unwrap();
            while stream.write_all(b"x").is_ok() {
                thread::sleep(Duration::from_millis(20));
            }
        });
        for origin in [
            format!("http://127.0.0.1:{port}"),
            format!("https://127.0.0.1:{port}"),
            format!("http://127.0.0.1:{slow_port}"),
        ] {
            let mut server = server(&origin);
            server.timeout = Duration::from_millis(300);
            let phone = Phone::new().subscription(&format!("{origin}/{TOPIC}?up=1"));
            let started = Instant::now();
            let result = server.send(&phone, b"hello").await;
            assert!(matches!(result, Err(PushError::TimedOut)), "{result:?}");
            assert!(started.elapsed() < Duration::from_secs(5), "{origin}");
        }
    }

    #[tokio::test]
    async fn push_errors_hold_no_secrets() {
        let (closed, port) = listen();
        drop(closed);
        let origin = format!("http://127.0.0.1:{port}");
        let good = format!("{origin}/{TOPIC}?up=1");
        let server = server(&origin);
        let mut errors = vec![
            server
                .send(&Phone::new().subscription(&good), b"hello")
                .await
                .unwrap_err(),
            server
                .send(&Phone::new().subscription(&format!("{good}x")), b"hello")
                .await
                .unwrap_err(),
            Subscription::new(&good, RFC_AUTH, RFC_AUTH).err().unwrap(),
        ];
        assert!(matches!(errors[0], PushError::Connection(_)));
        // The server repeats what it got.
        for answer in [
            format!("HTTP/1.1 403 {TOKEN}\r\nX: {TOPIC}\r\nContent-Length: 0\r\n\r\n"),
            format!("HTTP/1.1 302 x\r\nLocation: /{TOPIC}\r\nContent-Length: 0\r\n\r\n"),
            format!("{TOKEN} {TOPIC}\r\n\r\n"),
        ] {
            errors.push(send_and_get(answer).await.unwrap_err());
        }
        for error in errors {
            let mut shown = format!("{error:?}");
            // This one is for people and has the causes.
            shown += &format!("{:?}", anyhow::Error::new(error));
            for secret in [TOKEN, TOPIC, RFC_AUTH] {
                assert!(!shown.contains(secret), "{shown}");
            }
        }
        assert!(server.authorization.is_sensitive());
    }

    #[test]
    fn push_the_stand_in_reads_the_example_of_rfc_8291() {
        let of = |text: &str| B64.decode(text).unwrap();
        let (key, auth) = (of(RFC_PHONE_KEY), of(RFC_AUTH));
        let text = ntfy::open_with(&of(RFC_SHARED), &key, &auth, &of(RFC_MESSAGE));
        assert_eq!(text, RFC_PAYLOAD);
    }

    #[test]
    fn push_plain_http_only_for_loopback_or_by_hand() {
        let open = |push: serde_json::Value| {
            let config = serde_json::json!({ "version": 1, "push": push });
            let config: Config = serde_json::from_value(config).unwrap();
            Server::configured(&config.push()?.unwrap(), TOKEN).map(drop)
        };
        for good in [
            "https://ntfy.example.internal",
            "https://192.0.2.10:8443",
            "http://127.0.0.1",
            "http://127.0.0.1:8080/",
            "http://127.1.2.3:8080",
            "http://[::1]:8080",
        ] {
            let opened = open(serde_json::json!({ "server": good }));
            opened.unwrap_or_else(|e| panic!("{good}: {e:#}"));
        }
        for bad in [
            "http://192.0.2.10",
            "http://10.77.0.1:8080",
            "http://ntfy.example.internal",
            // Names, or what other programs read as an address.
            "http://localhost:8080",
            "http://127.1:8080",
            "http://127.0.0.1.:8080",
            "http://127.0.0.1.example.internal",
            "http://0.0.0.0:8080",
            "http://[::ffff:127.0.0.1]:8080",
        ] {
            for push in [
                serde_json::json!({ "server": bad }),
                serde_json::json!({ "server": bad, "plain_http": false }),
            ] {
                let error = format!("{:#}", open(push).unwrap_err());
                assert!(error.contains("in the clear"), "{error}");
                assert!(error.contains("\"plain_http\": true"), "{error}");
                assert!(!error.contains(bad), "{error}");
            }
            open(serde_json::json!({ "server": bad, "plain_http": true })).unwrap();
        }
    }

    const PHONE: Fingerprint = Fingerprint([3; 32]);
    /// Three tries in all.
    const SHORT: &[Duration] = &[Duration::from_millis(5), Duration::from_millis(20)];

    /// One paired device that gave an address on a pretend ntfy, and who tells of a session.
    fn pushing(dir: &Path) -> (State, ntfy::Ntfy, ntfy::Keys, Push, Teller) {
        let state = crate::state::tests::open(dir).unwrap();
        let device = Device::new(PHONE, "My Android".into(), "alex".into());
        state.devices().add(device).unwrap();
        let (ntfy, keys) = (ntfy::Ntfy::open(), ntfy::Keys::new());
        let server = server(&ntfy.origin());
        let push = Push::start(server, state.devices(), state.events(), SHORT);
        let to = push.check(&subscription(&ntfy, &keys)).unwrap();
        assert!(push.register(&PHONE, to).unwrap());
        let teller = teller(&state);
        (state, ntfy, keys, push, teller)
    }

    fn subscription(ntfy: &ntfy::Ntfy, keys: &ntfy::Keys) -> PushSubscription {
        PushSubscription {
            endpoint: ntfy.endpoint(),
            public_key: keys.public.clone(),
            auth_secret: keys.auth.clone(),
        }
    }

    fn teller(state: &State) -> Teller {
        Teller {
            events: state.events(),
            session: uuid::Uuid::nil(),
            name: Arc::new(|| "login-fix".into()),
        }
    }

    /// The message to open that each push names.
    fn seqs(keys: &ntfy::Keys, pushes: &[ntfy::Request]) -> Vec<u64> {
        let seq = |push| keys.event(push).0["seq"].as_u64().unwrap();
        pushes.iter().map(seq).collect()
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn push_after_a_few_tries_only_this_event_is_given_up() {
        let dir = private_tempdir();
        let (_state, ntfy, keys, push, teller) = pushing(dir.path());
        let mut expected = Vec::new();
        let status = |status| vec![ntfy::Answer::Status(status); 3];
        let broken = vec![ntfy::Answer::Raw("hello\r\n\r\n".into()); 3];
        // These can pass.
        for (seq, answers) in (1..).zip([status(507), status(429), status(500), broken]) {
            ntfy.next(answers);
            teller.tell(Kind::Done, seq, None);
            expected.extend([seq; 3]);
            ntfy.until(expected.len());
        }
        // And these can't.
        let moved = "HTTP/1.1 307 x\r\nLocation: /\r\nContent-Length: 0\r\n\r\n";
        let moved = ntfy::Answer::Raw(moved.into());
        let once = [401, 403, 400, 413].map(ntfy::Answer::Status);
        for (seq, answer) in (5..).zip(once.into_iter().chain([moved])) {
            ntfy.next([answer]);
            teller.tell(Kind::Done, seq, None);
            expected.push(seq);
            ntfy.until(expected.len());
        }
        teller.tell(Kind::Done, 10, None);
        expected.push(10);
        assert_eq!(seqs(&keys, &ntfy.until(expected.len())), expected);
        assert!(push.info(&PHONE).registered);
        assert_eq!(ntfy.most_open(), 1);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn push_what_is_handled_or_too_old_before_its_turn_is_not_sent() {
        let dir = private_tempdir();
        let (_state, ntfy, keys, _push, teller) = pushing(dir.path());
        // Handled between two tries.
        ntfy.next([ntfy::Answer::Held(500), ntfy::Answer::Held(200)]);
        teller.tell(Kind::Question, 1, Some("first"));
        ntfy.until(1);
        teller.closed("first");
        teller.tell(Kind::Done, 2, None);
        ntfy.release();
        assert_eq!(seqs(&keys, &ntfy.until(2)), [1, 2]);

        // Handled while another one is on its way, and more than are kept.
        ntfy.hold_again();
        ntfy.next([ntfy::Answer::Held(200)]);
        teller.tell(Kind::Done, 3, None);
        ntfy.until(3);
        teller.tell(Kind::Question, 4, Some("second"));
        teller.closed("second");
        for seq in 5..=120 {
            teller.tell(Kind::Done, seq, None);
        }
        ntfy.release();
        let expected: Vec<_> = (1..=3).chain(21..=120).collect();
        assert_eq!(seqs(&keys, &ntfy.until(expected.len())), expected);
        assert_eq!(ntfy.most_open(), 1);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn push_what_is_on_its_way_ends_with_the_address() {
        for revoked in [false, true] {
            let dir = private_tempdir();
            let state = crate::state::tests::open(dir.path()).unwrap();
            let device = Device::new(PHONE, "My Android".into(), "alex".into());
            state.devices().add(device).unwrap();
            let (ntfy, keys) = (ntfy::Ntfy::open(), ntfy::Keys::new());
            ntfy.always(ntfy::Answer::Held(200));
            // It would wait for longer than the test does.
            let mut server = server(&ntfy.origin());
            server.timeout = Duration::from_secs(3600);
            let push = Push::start(server, state.devices(), state.events(), SHORT);
            assert!(push.register(&PHONE, subscription(&ntfy, &keys)).unwrap());
            teller(&state).tell(Kind::Done, 1, None);
            ntfy.until(1);
            if revoked {
                assert!(state.devices().remove(&PHONE).unwrap());
            } else {
                state.devices().forget_push(&PHONE, None).unwrap();
            }
            ntfy.until_cut(1);
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn push_gone_for_an_old_address_keeps_the_new_one() {
        let dir = private_tempdir();
        let (state, ntfy, keys, push, teller) = pushing(dir.path());
        ntfy.next([ntfy::Answer::Held(410)]);
        teller.tell(Kind::Done, 1, None);
        ntfy.until(1);
        // The device gives another address before the answer for the old one comes.
        let new_keys = ntfy::Keys::new();
        let to = push.check(&subscription(&ntfy, &new_keys)).unwrap();
        let endpoint = to.endpoint.clone();
        assert!(push.register(&PHONE, to).unwrap());
        ntfy.release();
        let got = ntfy.until(2);
        assert_eq!(seqs(&keys, &got[..1]), [1]);
        assert_eq!(seqs(&new_keys, &got[1..]), [1]);
        assert!(endpoint.contains(got[1].topic()));
        assert!(push.info(&PHONE).registered);
        state.devices().flush().unwrap();
        let file = std::fs::read_to_string(dir.path().join("devices.json")).unwrap();
        assert!(file.contains(&endpoint));
    }

    fn settings(server: &str) -> PushConfig {
        PushConfig {
            server: server.into(),
            ca_file: None,
            plain_http: false,
        }
    }

    #[test]
    fn push_the_public_server_is_nobodys_own() {
        // Not as one word, see `is_public_ntfy`.
        let public = ["ntfy", "sh"].join(".");
        let upper = public.to_uppercase();
        for host in [
            public.clone(),
            format!("{public}."),
            format!("{public}:8443"),
            format!("eu.{public}"),
            upper,
        ] {
            let mut config = settings(&format!("https://{host}"));
            for plain_http in [false, true] {
                config.plain_http = plain_http;
                let error = own_address(&config).unwrap_err().to_string();
                assert!(error.contains("your own server"), "{host}: {error}");
                assert!(try_out(&config, TOKEN, TIMEOUT).is_err(), "{host}");
            }
        }
        for own in [
            "https://ntfy.example.internal",
            "https://ntfy-sh.example.internal:8443",
            "https://sh",
            "https://ntfy",
            "https://my-ntfy.example.sh",
        ] {
            assert_eq!(own_address(&settings(own)).unwrap(), own);
        }
    }

    #[test]
    fn push_a_try_tells_server_and_token_and_nothing_else() {
        let ntfy = ntfy::Ntfy::open();
        let config = settings(&ntfy.origin());
        let status = ntfy::Answer::Status;
        for (answer, expected) in [
            (status(200), Tried::Good),
            (status(202), Tried::Good),
            (status(507), Tried::Good),
            (status(401), Tried::Refused),
            (status(403), Tried::Refused),
        ] {
            ntfy.next([answer]);
            assert_eq!(try_out(&config, TOKEN, TIMEOUT).unwrap(), expected);
        }
        let moved = "HTTP/1.1 301 x\r\nLocation: http://192.0.2.10/\r\n\r\n".to_string();
        for (answer, expected) in [
            (status(404), "may not be an ntfy server"),
            (status(429), "too many messages"),
            (status(500), "status 500"),
            (ntfy::Answer::Raw(moved), "redirect"),
            (ntfy::Answer::Raw("hello\r\n\r\n".into()), "could not talk"),
        ] {
            ntfy.next([answer]);
            let Tried::Trouble(why) = try_out(&config, TOKEN, TIMEOUT).unwrap() else {
                panic!("without \"{expected}\"");
            };
            assert!(why.contains(expected), "{why}");
            assert!(
                !why.contains("127.0.0.1") && !why.contains("192.0.2"),
                "{why}"
            );
        }
        ntfy.next([ntfy::Answer::Held(200)]);
        let short = Duration::from_millis(50);
        let tried = try_out(&config, TOKEN, short).unwrap();
        assert_eq!(tried, Tried::Trouble(PushError::TimedOut.to_string()));

        let requests = ntfy.requests();
        assert_eq!(requests.len(), 11);
        let topics: HashSet<_> = requests.iter().map(|r| r.topic().to_string()).collect();
        assert_eq!(topics.len(), requests.len(), "a topic was used twice");
        let server = server(&ntfy.origin());
        for topic in topics {
            let endpoint = format!("{}/{topic}?up=1", ntfy.origin());
            assert_eq!(server.topic(&endpoint), Ok(topic.as_str()));
        }
    }

    #[test]
    fn push_every_event_has_the_same_length() {
        let event = |name: &str, kind: &str| Attention {
            id: 1 << 53,
            session: uuid::Uuid::nil().to_string(),
            name: name.into(),
            kind: kind.into(),
            ts: 1 << 53,
            seq: 1 << 53,
            handled: false,
        };
        // The longest names: four bytes for each character, or two after escaping.
        for name in ["x", &"\u{1f600}".repeat(32), &"\"".repeat(32)] {
            for kind in ["done", "problem", "question"] {
                let (event, message) = (event(name, kind), event_message(&event(name, kind)));
                assert_eq!(message.len(), EVENT_LEN);
                let read: ControlMessage = serde_json::from_slice(&message).unwrap();
                assert_eq!(read, ControlMessage::Event(ControlEvent::Attention(event)));
            }
        }
    }

    /// A certificate authority of our own and a TLS server with a certificate from it.
    struct Tls {
        ca_pem: String,
        acceptor: TlsAcceptor,
    }

    impl Tls {
        fn new(name: &str) -> Self {
            let ca_key = rcgen::KeyPair::generate().unwrap();
            let mut ca = rcgen::CertificateParams::new(Vec::new()).unwrap();
            ca.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
            let ca_pem = ca.self_signed(&ca_key).unwrap().pem();
            let issuer = rcgen::Issuer::new(ca, ca_key);

            let key = rcgen::KeyPair::generate().unwrap();
            let cert = rcgen::CertificateParams::new(vec![name.to_string()])
                .unwrap()
                .signed_by(&key, &issuer)
                .unwrap();
            let key = rustls::pki_types::PrivatePkcs8KeyDer::from(key.serialize_der());
            let config = rustls::ServerConfig::builder_with_provider(provider())
                .with_protocol_versions(&[&rustls::version::TLS13])
                .unwrap()
                .with_no_client_auth()
                .with_single_cert(vec![cert.der().clone()], key.into())
                .unwrap();
            Self {
                ca_pem,
                acceptor: TlsAcceptor::from(Arc::new(config)),
            }
        }
    }

    #[tokio::test]
    async fn push_checks_the_certificate_of_the_server() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let dir = tempfile::tempdir().unwrap();
        let ca_file = dir.path().join("ca.pem");
        let (right, wrong_name) = (Tls::new("127.0.0.1"), Tls::new("127.0.0.2"));
        let other_ca = Tls::new("127.0.0.1").ca_pem;
        for (tls, ca, trusted) in [
            (&right, Some(&right.ca_pem), true),
            (&right, Some(&other_ca), false),
            // The authorities of this machine do not know ours.
            (&right, None, false),
            (&wrong_name, Some(&wrong_name.ca_pem), false),
        ] {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let origin = format!("https://{}", listener.local_addr().unwrap());
            let acceptor = tls.acceptor.clone();
            let ntfy = tokio::spawn(async move {
                let (tcp, _) = listener.accept().await.unwrap();
                let Ok(mut stream) = acceptor.accept(tcp).await else {
                    return Vec::new();
                };
                let mut got = vec![0; 8192];
                let n = stream.read(&mut got).await.unwrap_or(0);
                got.truncate(n);
                let _ = stream.write_all(OK.as_bytes()).await;
                got
            });
            if let Some(ca) = ca {
                std::fs::write(&ca_file, ca).unwrap();
            }
            let server = Server::new(&origin, TOKEN, ca.map(|_| ca_file.as_path())).unwrap();
            let phone = Phone::new().subscription(&format!("{origin}/{TOPIC}?up=1"));
            let result = server.send(&phone, b"hello").await;
            let got = ntfy.await.unwrap();
            if trusted {
                result.unwrap();
                assert!(got.starts_with(b"POST /up"));
            } else {
                let why = reason(result.as_ref().unwrap_err());
                assert!(why.contains("its certificate is"), "{why}");
                assert!(!why.contains("127.0.0."), "{why}");
                let Err(PushError::Connection(error)) = result else {
                    panic!("{result:?}");
                };
                assert!(error.to_string().contains("certificate"), "{error}");
                assert!(got.is_empty(), "the request was sent all the same");
            }
        }
    }
}
