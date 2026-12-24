// SPDX-License-Identifier: MPL-2.0
//! HTTP for the places on a network, with TLS as everywhere in e3mail: the
//! system's judgement, or the one pinned certificate (ADR 0017).

use std::error::Error as _;
use std::time::Duration;

use bytes::{Bytes, BytesMut};
use reqwest::header::HeaderMap;
use reqwest::{Method, redirect};
use tokio::time::{sleep, timeout};
use url::Url;

use super::{Error, Result};
use crate::net::tls::Tls;
use crate::net::{MAX_MESSAGE, Trust};

/// How long nothing may happen.
const QUIET: Duration = Duration::from_secs(120);
/// The slowest upload that is waited for, in bytes a second.
const SLOWEST: u64 = 8 * 1024;
const TRIES: u32 = 4;
const PAUSE: Duration = Duration::from_millis(if cfg!(test) { 10 } else { 1000 });
const LONGEST_PAUSE: Duration = Duration::from_secs(60);

pub(super) struct Http {
    client: reqwest::Client,
    tls: Tls,
}

pub(super) struct Reply {
    pub status: u16,
    pub headers: HeaderMap,
    pub body: Bytes,
}

impl Reply {
    pub fn ok(&self) -> bool {
        (200..300).contains(&self.status)
    }

    pub fn text(&self) -> std::borrow::Cow<'_, str> {
        String::from_utf8_lossy(&self.body)
    }

    pub fn json(&self) -> serde_json::Value {
        serde_json::from_slice(&self.body).unwrap_or_default()
    }

    pub fn location(&self) -> Option<Url> {
        self.headers.get("location")?.to_str().ok()?.parse().ok()
    }

    /// What it answered instead.
    pub fn refused(&self, doing: &'static str) -> Error {
        Error::Refused { doing, answer: self.status.to_string() }
    }
}

pub(super) fn lost(e: impl std::fmt::Display) -> Error {
    Error::Lost(e.to_string())
}

/// reqwest's own words name the URL; the cause is what tells something.
fn lost_request(e: &reqwest::Error) -> Error {
    let mut cause = e.source();
    while let Some(deeper) = cause.and_then(|c| c.source()) {
        cause = Some(deeper);
    }
    Error::Lost(cause.map_or_else(|| e.to_string(), ToString::to_string))
}

pub(super) type Headers<'a> = &'a [(&'static str, &'a str)];

impl Http {
    /// `pin` is empty or the SHA-256 of the one certificate to accept.
    pub fn new(pin: &str) -> Result<Self> {
        let trust = if pin.is_empty() { Trust::System } else { Trust::Pinned(pin.to_owned()) };
        let tls = Tls::new(&trust).map_err(lost)?;
        // What is signed in for one server is not carried to another. What is
        // meant to be fetched elsewhere is, without the sign-in (OneDrive).
        let same_origin = redirect::Policy::custom(|a| match a.previous().first() {
            Some(first) if first.origin() == a.url().origin() && a.previous().len() < 5 => a.follow(),
            _ => a.stop(),
        });
        let client = reqwest::Client::builder()
            .tls_backend_preconfigured((*tls.config).clone())
            .redirect(same_origin)
            .connect_timeout(Duration::from_secs(30))
            .build()
            .map_err(lost)?;
        Ok(Self { client, tls })
    }

    /// Asks again when the server says that it is busy, or the connection
    /// breaks. So only for what may be done twice.
    pub async fn send(&self, method: Method, url: &Url, headers: Headers<'_>, body: Bytes) -> Result<Reply> {
        let mut pause = PAUSE;
        let mut left = TRIES;
        loop {
            left -= 1;
            let r = self.once(method.clone(), url, headers, body.clone()).await;
            let asked = match &r {
                Ok(r) if left > 0 && matches!(r.status, 429 | 500 | 502 | 503 | 504) => {
                    let after = r.headers.get("retry-after").and_then(|h| h.to_str().ok()?.parse().ok());
                    after.map(Duration::from_secs)
                }
                Err((_, true)) if left > 0 => None,
                _ => return r.map_err(|(e, _)| e),
            };
            sleep(asked.unwrap_or(pause).min(LONGEST_PAUSE)).await;
            pause *= 2;
        }
    }

    /// An error comes with whether trying again could help.
    async fn once(&self, method: Method, url: &Url, headers: Headers<'_>, body: Bytes) -> Result<Reply, (Error, bool)> {
        let limit = QUIET + Duration::from_secs(body.len() as u64 / SLOWEST);
        let mut request = self.client.request(method, url.clone()).body(body);
        for (name, value) in headers {
            request = request.header(*name, *value);
        }
        let quiet = |_| (Error::Lost("timed out".into()), true);
        let mut response = match timeout(limit, request.send()).await.map_err(quiet)? {
            Ok(r) => r,
            Err(e) => {
                let (host, port) = (url.host_str().unwrap_or_default(), url.port_or_known_default().unwrap_or(0));
                return Err(match self.tls.refused(host, port) {
                    Some(cert) => (Error::Certificate(Box::new(cert)), false),
                    // Not there at all: the person is waiting to hear that.
                    None => (lost_request(&e), !e.is_connect() && !e.is_builder()),
                });
            }
        };
        let (status, headers) = (response.status().as_u16(), std::mem::take(response.headers_mut()));
        let mut body = BytesMut::new();
        while let Some(piece) =
            timeout(QUIET, response.chunk()).await.map_err(quiet)?.map_err(|e| (lost_request(&e), true))?
        {
            // Nothing we stored is much larger than a message.
            if body.len() + piece.len() > MAX_MESSAGE + (1 << 20) {
                return Err((Error::Refused { doing: "send that", answer: "too large".into() }, false));
            }
            body.extend_from_slice(&piece);
        }
        Ok(Reply { status, headers, body: body.freeze() })
    }
}

/// A base address for `join`: with a slash at the end, over HTTP. Without
/// TLS only because the person typed it so.
pub(super) fn base(address: &str) -> Result<Url> {
    let url: Url = format!("{}/", address.trim().trim_end_matches('/')).parse().map_err(|_| Error::Address)?;
    if !matches!(url.scheme(), "http" | "https") || !url.has_host() || url.query().is_some() {
        return Err(Error::Address);
    }
    Ok(url)
}

/// ISO 8601, as in JSON and S3's XML.
pub(super) fn iso_time(s: &str) -> Option<i64> {
    s.trim().parse::<jiff::Timestamp>().ok().map(|t| t.as_millisecond())
}
