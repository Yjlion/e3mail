// SPDX-License-Identifier: MPL-2.0
use base64::Engine as _;
use base64::prelude::BASE64_STANDARD;
use bytes::Bytes;
use jiff::fmt::rfc2822;
use percent_encoding::percent_decode_str;
use reqwest::Method;
use serde::{Deserialize, Serialize};
use url::Url;

use super::http::{Http, Reply, base};
use super::{Entry, Error, Result};

/// A folder on a WebDAV server, such as Nextcloud's.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DavFolder {
    pub url: String,
    pub user: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub pin: String,
}

pub struct WebDav {
    base: Url,
    auth: Option<String>,
    http: Http,
}

impl WebDav {
    pub fn new(p: &DavFolder, password: &str) -> Result<Self> {
        let auth =
            (!p.user.is_empty()).then(|| format!("Basic {}", BASE64_STANDARD.encode(format!("{}:{password}", p.user))));
        Ok(Self { base: base(&p.url)?, auth, http: Http::new(&p.pin)? })
    }

    async fn call(&self, method: &str, name: &str, headers: &[(&'static str, &str)], body: Bytes) -> Result<Reply> {
        let method = Method::from_bytes(method.as_bytes()).expect("a method we wrote");
        let mut headers = headers.to_vec();
        if let Some(auth) = &self.auth {
            headers.push(("Authorization", auth));
        }
        let url = self.base.join(name).map_err(|_| Error::Address)?;
        let r = self.http.send(method, &url, &headers, body).await?;
        if matches!(r.status, 401 | 403) {
            return Err(Error::SignIn(r.status.to_string()));
        }
        Ok(r)
    }

    pub async fn prepare(&self) -> Result<()> {
        for dir in ["", "objects/", "snapshots/"] {
            let r = self.call("MKCOL", dir, &[], Bytes::new()).await?;
            // 405: it is there already.
            if !r.ok() && r.status != 405 {
                return Err(r.refused("make the folder"));
            }
        }
        Ok(())
    }

    pub async fn put(&self, name: &str, data: Bytes) -> Result<()> {
        let r = self.call("PUT", name, &[("Content-Type", "application/octet-stream")], data).await?;
        if r.ok() { Ok(()) } else { Err(r.refused("store that")) }
    }

    pub async fn get(&self, name: &str) -> Result<Option<Bytes>> {
        let r = self.call("GET", name, &[], Bytes::new()).await?;
        match r.status {
            200 => Ok(Some(r.body)),
            404 => Ok(None),
            _ => Err(r.refused("read that")),
        }
    }

    pub async fn list(&self, dir: &str) -> Result<Vec<Entry>> {
        const WANTED: &str = r#"<?xml version="1.0"?><d:propfind xmlns:d="DAV:"><d:prop><d:getcontentlength/><d:getlastmodified/><d:resourcetype/></d:prop></d:propfind>"#;
        let headers = [("Depth", "1"), ("Content-Type", "application/xml; charset=utf-8")];
        let r = self.call("PROPFIND", &format!("{dir}/"), &headers, WANTED.into()).await?;
        if r.status != 207 {
            return Err(r.refused("list what is there"));
        }
        parse_multistatus(&r.text()).ok_or(Error::Refused { doing: "list what is there", answer: "not XML".into() })
    }

    pub async fn remove(&self, name: &str) -> Result<()> {
        let r = self.call("DELETE", name, &[], Bytes::new()).await?;
        if r.ok() || r.status == 404 { Ok(()) } else { Err(r.refused("remove that")) }
    }
}

/// The files in an answer to PROPFIND.
pub(super) fn parse_multistatus(xml: &str) -> Option<Vec<Entry>> {
    let doc = roxmltree::Document::parse(xml).ok()?;
    let mut out = Vec::new();
    for r in doc.descendants().filter(|n| n.tag_name().name() == "response") {
        let text = |name: &str| r.descendants().find(|n| n.tag_name().name() == name).and_then(|n| n.text());
        let Some(href) = text("href") else { continue };
        let name = percent_decode_str(href.trim().rsplit('/').next().unwrap_or_default()).decode_utf8_lossy();
        // A folder's ends with a slash, or it says so.
        if name.is_empty() || r.descendants().any(|n| n.tag_name().name() == "collection") {
            continue;
        }
        let modified = text("getlastmodified").and_then(|t| rfc2822::parse(t.trim()).ok());
        out.push(Entry {
            name: name.into_owned(),
            size: text("getcontentlength").and_then(|t| t.trim().parse().ok()).unwrap_or(0),
            modified: modified.map(|t| t.timestamp().as_millisecond()),
        });
    }
    Some(out)
}
