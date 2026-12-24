// SPDX-License-Identifier: MPL-2.0
//! This device as an Iroh endpoint (ADR 0010): others reach it by its public
//! key, directly or over a relay that sees only ciphertext.
//!
//! There are two protocols. `SYNC` is for the account's own devices. Its
//! first stream carries frames both ways, a `Hello` and then the `Session`'s
//! messages; each further stream asks for one blob. `PAIR` is for a device
//! that is not one yet (`engine::pairing`).

use std::fmt;
use std::time::Duration;

use iroh::endpoint::{BindOpts, Connection, ConnectionError, ReadExactError, RecvStream, SendStream, presets};
use iroh::{Endpoint, EndpointAddr, EndpointId, RelayMap, RelayMode, RelayUrl, SecretKey};
use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::mail::{Result as MailResult, Write};
use crate::store::config;

pub const SYNC: &[u8] = b"e3mail/sync/2";
pub const PAIR: &[u8] = b"e3mail/pair/2";

/// The largest frame: a batch of ops, or the list of what a copy holds.
const MAX_FRAME: usize = 64 << 20;

/// Why a connection was closed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
pub enum Close {
    Bye = 0,
    /// Not one of the account's devices.
    NotPaired = 1,
    /// Pairing: the person said no.
    Denied = 2,
    /// Pairing: no such code, or not any more.
    Refused = 3,
    /// Pairing: something here cannot be read.
    Damaged = 4,
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("the endpoint does not start: {0}")]
    Start(String),
    #[error("the other device closed the connection: {0:?}")]
    Closed(Close),
    #[error("the connection to the other device failed: {0}")]
    Lost(String),
    #[error("the other device sent something unexpected")]
    Unexpected,
}

pub type Result<T, E = Error> = std::result::Result<T, E>;

fn lost(e: impl fmt::Display) -> Error {
    Error::Lost(e.to_string())
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Relay {
    /// Those of n0, who make Iroh.
    #[default]
    Default,
    Custom(String),
    Off,
}

impl Relay {
    /// As stored in the account's settings, and in a pairing code.
    pub fn from_setting(s: &str) -> Self {
        match s {
            "off" => Self::Off,
            url if url.starts_with("https://") || url.starts_with("http://") => Self::Custom(url.to_owned()),
            _ => Self::Default,
        }
    }

    pub fn as_str(&self) -> &str {
        match self {
            Self::Default => "default",
            Self::Custom(url) => url,
            Self::Off => "off",
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Reach {
    #[default]
    Any,
    /// This machine only: tests and screenshots, which must neither reach out
    /// nor show real addresses.
    Loopback,
    /// No direct paths: tests of the relay.
    RelayOnly,
}

#[derive(Clone)]
pub struct Options {
    pub secret: SecretKey,
    pub relay: Relay,
    /// A fixed UDP port, or 0 for any.
    pub port: u16,
    pub reach: Reach,
}

impl Options {
    /// The account's, with a new key if this device has none.
    pub fn load(w: &Write<'_>) -> MailResult<Self> {
        let c = w.config();
        let stored = hex::decode(c.get(config::P2PSECRET)?).ok().and_then(|b| <[u8; 32]>::try_from(b).ok());
        let secret = match stored {
            Some(bytes) => SecretKey::from_bytes(&bytes),
            None => {
                let new = SecretKey::generate();
                c.set(config::P2PSECRET, &hex::encode(new.to_bytes()))?;
                new
            }
        };
        let reach = match () {
            () if c.get_bool(config::P2PRELAY_ONLY)? => Reach::RelayOnly,
            () if c.get_bool(config::P2PLOOPBACK)? => Reach::Loopback,
            () => Reach::Any,
        };
        let relay = Relay::from_setting(&c.get(config::P2PRELAY)?);
        Ok(Self { secret, relay, port: c.get_int(config::P2PPORT)?.try_into().unwrap_or(0), reach })
    }
}

/// How a connection's data travels now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Path {
    Direct,
    Relay,
}

pub fn path(conn: &Connection) -> Option<Path> {
    let paths = conn.paths();
    let relay = paths.iter().find(|p| p.is_selected())?.is_relay();
    Some(if relay { Path::Relay } else { Path::Direct })
}

#[derive(Debug, Clone)]
pub struct Node(Endpoint);

impl Node {
    pub async fn start(o: Options) -> Result<Self> {
        let start = |e: &dyn fmt::Display| Error::Start(e.to_string());
        let builder = match &o.relay {
            // Nothing is published or looked up either: without a relay there
            // is no address worth it.
            Relay::Off => Endpoint::builder(presets::Minimal).relay_mode(RelayMode::Disabled),
            Relay::Default => Endpoint::builder(presets::N0),
            Relay::Custom(url) => {
                let url: RelayUrl = url.parse().map_err(|e| start(&e))?;
                Endpoint::builder(presets::N0).relay_mode(RelayMode::Custom(RelayMap::from(url)))
            }
        };
        let mut builder = builder.secret_key(o.secret).alpns(vec![SYNC.to_vec(), PAIR.to_vec()]);
        let addrs = match o.reach {
            Reach::Loopback => vec![format!("127.0.0.1:{}", o.port)],
            Reach::Any if o.port != 0 => vec![format!("0.0.0.0:{}", o.port), format!("[::]:{}", o.port)],
            _ => vec![],
        };
        if !addrs.is_empty() || o.reach == Reach::RelayOnly {
            builder = builder.clear_ip_transports();
        }
        for addr in addrs {
            // Not every machine has IPv6.
            let opts = BindOpts::default().set_is_required(!addr.starts_with('['));
            builder = builder.bind_addr_with_opts(addr.as_str(), opts).map_err(|e| start(&e))?;
        }
        Ok(Self(builder.bind().await.map_err(|e| start(&e))?))
    }

    pub fn id(&self) -> String {
        self.0.id().to_string()
    }

    /// Where it can be reached now, for `connect`.
    pub fn addr(&self) -> String {
        serde_json::to_string(&self.0.addr()).unwrap_or_default()
    }

    /// Waits for a relay, but not for long.
    pub async fn online(&self, limit: Duration) {
        let _ = tokio::time::timeout(limit, self.0.online()).await;
    }

    /// `addr` as another device's `addr` gave it, or only its id, which is
    /// then looked up.
    pub async fn connect(&self, addr: &str, protocol: &[u8]) -> Result<Connection> {
        let addr = match serde_json::from_str::<EndpointAddr>(addr) {
            Ok(addr) => addr,
            Err(_) => EndpointAddr::new(addr.parse::<EndpointId>().map_err(|_| Error::Unexpected)?),
        };
        let connecting = tokio::time::timeout(Duration::from_secs(30), self.0.connect(addr, protocol));
        connecting.await.map_err(lost)?.map_err(lost)
    }

    /// The next that wants to connect. None when the node is closed.
    pub async fn accept(&self) -> Option<iroh::endpoint::Incoming> {
        self.0.accept().await
    }

    pub async fn close(self) {
        let _ = tokio::time::timeout(Duration::from_secs(2), self.0.close()).await;
    }
}

/// Whether an address offers only this machine's own.
pub(crate) fn only_loopback(addr: &str) -> bool {
    let Ok(addr) = serde_json::from_str::<EndpointAddr>(addr) else { return false };
    !addr.is_empty() && addr.relay_urls().next().is_none() && addr.ip_addrs().all(|a| a.ip().is_loopback())
}

pub fn close(conn: &Connection, why: Close) {
    conn.close((why as u32).into(), format!("{why:?}").as_bytes());
}

/// What the other side closed the connection with, if it did.
pub fn close_reason(conn: &Connection) -> Option<Close> {
    let Some(ConnectionError::ApplicationClosed(f)) = conn.close_reason() else { return None };
    let known = [Close::NotPaired, Close::Denied, Close::Refused, Close::Damaged];
    Some(known.into_iter().find(|c| f.error_code == (*c as u32).into()).unwrap_or(Close::Bye))
}

/// Why something failed on this connection: what the other side said, rather
/// than how it showed here.
pub fn explain(conn: &Connection, e: Error) -> Error {
    close_reason(conn).map_or(e, Error::Closed)
}

/// A frame is its length in four bytes, then that.
pub async fn write_frame(send: &mut SendStream, data: &[u8]) -> Result<()> {
    let len = u32::try_from(data.len()).ok().filter(|n| *n as usize <= MAX_FRAME).ok_or(Error::Unexpected)?;
    send.write_all(&len.to_be_bytes()).await.map_err(lost)?;
    send.write_all(data).await.map_err(lost)
}

/// None at the end of the stream.
pub async fn read_frame(recv: &mut RecvStream) -> Result<Option<Vec<u8>>> {
    let mut head = [0; 4];
    match recv.read_exact(&mut head).await {
        Ok(()) => {}
        Err(ReadExactError::FinishedEarly(0)) => return Ok(None),
        Err(e) => return Err(lost(e)),
    }
    let len = u32::from_be_bytes(head) as usize;
    if len > MAX_FRAME {
        return Err(Error::Unexpected);
    }
    // Grown as it arrives: the length is only what the other side says.
    let mut data = Vec::new();
    while data.len() < len {
        let chunk = recv.read_chunk(len - data.len()).await.map_err(lost)?.ok_or(Error::Unexpected)?;
        data.extend_from_slice(&chunk);
    }
    Ok(Some(data))
}

pub async fn write_json(send: &mut SendStream, value: &impl Serialize) -> Result<()> {
    write_frame(send, &serde_json::to_vec(value).map_err(lost)?).await
}

pub async fn read_json<T: DeserializeOwned>(recv: &mut RecvStream) -> Result<T> {
    let frame = read_frame(recv).await?.ok_or(Error::Unexpected)?;
    serde_json::from_slice(&frame).map_err(|_| Error::Unexpected)
}
