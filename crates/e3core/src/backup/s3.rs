// SPDX-License-Identifier: MPL-2.0
use bytes::Bytes;
use jiff::Timestamp;
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
use reqwest::Method;
use serde::{Deserialize, Serialize};
use url::Url;

use super::http::{Http, Reply, base, iso_time};
use super::{Entry, Error, Result, blocking};
use crate::crypto::seal::{hmac_bytes, sha256_hex};

/// An S3 bucket, or one of its compatibles (Backblaze B2, MinIO, Wasabi,
/// Cloudflare R2).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Bucket {
    /// https://s3.eu-central-1.amazonaws.com
    pub endpoint: String,
    /// us-east-1 where the service does not care.
    pub region: String,
    pub bucket: String,
    /// A folder inside the bucket. May be empty.
    pub prefix: String,
    pub access_key: String,
    /// The bucket in the path, not in the host name.
    pub path_style: bool,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub pin: String,
}

impl Default for Bucket {
    fn default() -> Self {
        let s = String::new;
        Self { endpoint: s(), region: s(), bucket: s(), prefix: s(), access_key: s(), path_style: true, pin: s() }
    }
}

pub struct S3 {
    /// The bucket, with a slash at the end.
    root: Url,
    bucket: String,
    prefix: String,
    signer: Signer,
    http: Http,
}

/// RFC 3986's unreserved characters stay, as the signature asks.
const VALUE: &AsciiSet = &NON_ALPHANUMERIC.remove(b'-').remove(b'.').remove(b'_').remove(b'~');
const PATH: &AsciiSet = &VALUE.remove(b'/');

/// AWS Signature Version 4.
pub(super) struct Signer {
    pub region: String,
    pub service: &'static str,
    pub access_key: String,
    pub secret_key: String,
}

impl Signer {
    /// The Authorization header for a request to `url`, whose path and query
    /// are encoded already. `headers` are in lower case and in order.
    pub fn authorization(
        &self,
        method: &str,
        url: &Url,
        headers: &[(&str, &str)],
        payload_sha256: &str,
        amz_date: &str,
    ) -> String {
        let mut query: Vec<&str> = url.query().unwrap_or_default().split('&').filter(|q| !q.is_empty()).collect();
        query.sort_unstable();
        let lines: String = headers.iter().map(|(k, v)| format!("{k}:{v}\n")).collect();
        let names = headers.iter().map(|(k, _)| *k).collect::<Vec<_>>().join(";");
        let canonical = format!("{method}\n{}\n{}\n{lines}\n{names}\n{payload_sha256}", url.path(), query.join("&"));
        let day = &amz_date[..8];
        let scope = format!("{day}/{}/{}/aws4_request", self.region, self.service);
        let to_sign = format!("AWS4-HMAC-SHA256\n{amz_date}\n{scope}\n{}", sha256_hex(canonical.as_bytes()));
        let mut key = hmac_bytes(format!("AWS4{}", self.secret_key).as_bytes(), day.as_bytes());
        for part in [&self.region, self.service, "aws4_request"] {
            key = hmac_bytes(&key, part.as_bytes());
        }
        let signature = hex::encode(hmac_bytes(&key, to_sign.as_bytes()));
        format!("AWS4-HMAC-SHA256 Credential={}/{scope}, SignedHeaders={names}, Signature={signature}", self.access_key)
    }
}

impl S3 {
    pub fn new(p: &Bucket, secret_key: &str) -> Result<Self> {
        let mut root = base(&p.endpoint)?;
        if p.bucket.is_empty() {
            return Err(Error::Address);
        }
        if p.path_style {
            root = root.join(&format!("{}/", utf8_percent_encode(&p.bucket, VALUE))).map_err(|_| Error::Address)?;
        } else {
            let host = format!("{}.{}", p.bucket, root.host_str().unwrap_or_default());
            root.set_host(Some(&host)).map_err(|_| Error::Address)?;
        }
        let prefix = p.prefix.trim_matches('/');
        Ok(Self {
            root,
            bucket: p.bucket.clone(),
            prefix: if prefix.is_empty() { String::new() } else { format!("{prefix}/") },
            signer: Signer {
                region: if p.region.is_empty() { "us-east-1".into() } else { p.region.clone() },
                service: "s3",
                access_key: p.access_key.clone(),
                secret_key: secret_key.to_owned(),
            },
            http: Http::new(&p.pin)?,
        })
    }

    fn object(&self, name: &str) -> Url {
        let mut url = self.root.clone();
        url.set_path(&format!("{}{}{}", url.path(), utf8_percent_encode(&self.prefix, PATH), name));
        url
    }

    /// The bucket itself.
    fn bucket(&self, query: &[(&str, &str)]) -> Url {
        let mut url = self.root.clone();
        url.set_path(url.path().trim_end_matches('/').to_owned().as_str());
        if !query.is_empty() {
            let encoded: Vec<String> = query
                .iter()
                .map(|(k, v)| format!("{}={}", utf8_percent_encode(k, VALUE), utf8_percent_encode(v, VALUE)))
                .collect();
            url.set_query(Some(&encoded.join("&")));
        }
        url
    }

    async fn call(&self, method: Method, url: &Url, body: Bytes) -> Result<Reply> {
        let hashed = body.clone();
        let payload = blocking(move || sha256_hex(&hashed)).await;
        let date = Timestamp::now().strftime("%Y%m%dT%H%M%SZ").to_string();
        let host = url.host_str().unwrap_or_default();
        let host = url.port().map_or_else(|| host.to_owned(), |port| format!("{host}:{port}"));
        let signed = [("host", host.as_str()), ("x-amz-content-sha256", &payload), ("x-amz-date", &date)];
        let auth = self.signer.authorization(method.as_str(), url, &signed, &payload, &date);
        // The host is sent anyway.
        let headers = [signed[1], signed[2], ("Authorization", auth.as_str())];
        let r = self.http.send(method, url, &headers, body).await?;
        let why = ["SignatureDoesNotMatch", "InvalidAccessKeyId", "AccessDenied"];
        match why.into_iter().find(|why| r.status == 403 && r.text().contains(why)) {
            Some(why) => Err(Error::SignIn(why.into())),
            None => Ok(r),
        }
    }

    pub async fn prepare(&self) -> Result<()> {
        let there = self.bucket(&[("list-type", "2"), ("max-keys", "1")]);
        let r = self.call(Method::GET, &there, Bytes::new()).await?;
        if r.status != 404 {
            return if r.ok() { Ok(()) } else { Err(r.refused("use the bucket")) };
        }
        // Made here if the keys may: some services have no other way.
        let body = match self.signer.region.as_str() {
            "us-east-1" => String::new(),
            region => format!(
                "<CreateBucketConfiguration xmlns=\"http://s3.amazonaws.com/doc/2006-03-01/\">\
                 <LocationConstraint>{region}</LocationConstraint></CreateBucketConfiguration>"
            ),
        };
        tracing::info!(self.bucket, "making the bucket");
        let r = self.call(Method::PUT, &self.bucket(&[]), body.into()).await?;
        if r.ok() { Ok(()) } else { Err(r.refused("make the bucket")) }
    }

    pub async fn put(&self, name: &str, data: Bytes) -> Result<()> {
        let r = self.call(Method::PUT, &self.object(name), data).await?;
        if r.ok() { Ok(()) } else { Err(r.refused("store that")) }
    }

    pub async fn get(&self, name: &str) -> Result<Option<Bytes>> {
        let r = self.call(Method::GET, &self.object(name), Bytes::new()).await?;
        match r.status {
            200 => Ok(Some(r.body)),
            404 => Ok(None),
            _ => Err(r.refused("read that")),
        }
    }

    pub async fn list(&self, dir: &str) -> Result<Vec<Entry>> {
        let prefix = format!("{}{dir}/", self.prefix);
        let mut out = Vec::new();
        let mut token = String::new();
        loop {
            let mut query = vec![("list-type", "2"), ("prefix", prefix.as_str())];
            if !token.is_empty() {
                query.push(("continuation-token", &token));
            }
            let r = self.call(Method::GET, &self.bucket(&query), Bytes::new()).await?;
            if !r.ok() {
                return Err(r.refused("list what is there"));
            }
            let (page, next) = parse_list(&r.text(), &prefix)
                .ok_or(Error::Refused { doing: "list what is there", answer: "not XML".into() })?;
            out.extend(page);
            match next {
                Some(next) if next != token => token = next,
                _ => return Ok(out),
            }
        }
    }

    pub async fn remove(&self, name: &str) -> Result<()> {
        let r = self.call(Method::DELETE, &self.object(name), Bytes::new()).await?;
        if r.ok() || r.status == 404 { Ok(()) } else { Err(r.refused("remove that")) }
    }
}

/// The entries, and the token for the next page.
pub(super) fn parse_list(xml: &str, prefix: &str) -> Option<(Vec<Entry>, Option<String>)> {
    let doc = roxmltree::Document::parse(xml).ok()?;
    let child = |n: roxmltree::Node<'_, '_>, name: &str| {
        n.children().find(|c| c.tag_name().name() == name).and_then(|c| c.text()).map(str::to_owned)
    };
    let root = doc.root_element();
    let entries = root.children().filter(|n| n.tag_name().name() == "Contents").filter_map(|n| {
        let name = child(n, "Key")?.strip_prefix(prefix)?.to_owned();
        let size = child(n, "Size").and_then(|s| s.parse().ok()).unwrap_or(0);
        let modified = child(n, "LastModified").and_then(|t| iso_time(&t));
        (!name.is_empty() && !name.contains('/')).then_some(Entry { name, size, modified })
    });
    Some((entries.collect(), child(root, "NextContinuationToken")))
}
