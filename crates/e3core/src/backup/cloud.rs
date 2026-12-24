// SPDX-License-Identifier: MPL-2.0
//! Google Drive and OneDrive, with a sign-in of their own (ADR 0019).

use std::collections::{HashMap, HashSet};
use std::sync::{Mutex, MutexGuard, PoisonError};

use bytes::Bytes;
use reqwest::Method;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use url::Url;

use super::http::{Http, Reply, base, iso_time, lost};
use super::{Client, Entry, Error, Result};
use crate::net;
use crate::net::oauth::TokenSource;

const JSON: (&str, &str) = ("Content-Type", "application/json");
const BINARY: (&str, &str) = ("Content-Type", "application/octet-stream");

/// Requests that carry an access token.
struct Session {
    tokens: TokenSource,
    http: Http,
    api: Url,
}

impl Session {
    fn new(tokens: TokenSource, api: &str, usual: &str) -> Result<Self> {
        Ok(Self { tokens, http: Http::new("")?, api: base(if api.is_empty() { usual } else { api })? })
    }

    async fn call(&self, method: Method, url: &Url, headers: &[(&'static str, &str)], body: Bytes) -> Result<Reply> {
        for fresh in [false, true] {
            let token = self.tokens.access_token(fresh).await.map_err(|e| match e {
                net::Error::Auth(why) => Error::SignIn(why),
                e => lost(e),
            })?;
            let auth = format!("Bearer {token}");
            let mut headers = headers.to_vec();
            headers.push(("Authorization", &auth));
            let r = self.http.send(method.clone(), url, &headers, body.clone()).await?;
            if r.status != 401 {
                return Ok(r);
            }
        }
        Err(Error::SignIn("the access token was refused".into()))
    }
}

fn text(v: &Value) -> String {
    v.as_str().unwrap_or_default().to_owned()
}

// -------------------------------------------------------------- Google Drive

const FOLDER: &str = "application/vnd.google-apps.folder";
/// The folder's name in Drive, if none is given.
const USUAL_NAME: &str = "e3mail backup";

/// A folder that the person can see. e3mail may touch only the files it made
/// (drive.file).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DriveFolder {
    #[serde(skip_serializing_if = "String::is_empty")]
    pub folder: String,
    #[serde(flatten)]
    pub client: Client,
}

pub struct Drive {
    session: Session,
    folder: String,
    known: Mutex<Known>,
}

/// Drive knows files by id, not by name.
#[derive(Default)]
struct Known {
    /// "", "objects" and "snapshots".
    dirs: HashMap<String, String>,
    files: HashMap<String, String>,
    /// Those whose files are all in `files`.
    listed: HashSet<String>,
}

/// Drive's queries quote with ' and escape it with a backslash.
fn quoted(s: &str) -> String {
    format!("'{}'", s.replace('\\', "\\\\").replace('\'', "\\'"))
}

fn split(name: &str) -> (&str, &str) {
    name.rsplit_once('/').unwrap_or(("", name))
}

impl Drive {
    pub fn new(p: &DriveFolder, tokens: TokenSource) -> Result<Self> {
        let folder = if p.folder.is_empty() { USUAL_NAME } else { &p.folder }.to_owned();
        let session = Session::new(tokens, &p.client.api, "https://www.googleapis.com")?;
        Ok(Self { session, folder, known: Mutex::default() })
    }

    fn known(&self) -> MutexGuard<'_, Known> {
        self.known.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn url(&self, path: &str, query: &[(&str, &str)]) -> Url {
        let mut url = self.session.api.join(path).expect("a path we wrote");
        url.query_pairs_mut().extend_pairs(query);
        url
    }

    /// The id of what matches. Two devices may have made the same folder at
    /// once: both use the older.
    async fn find(&self, query: &str) -> Result<Option<String>> {
        let query = [("q", query), ("orderBy", "createdTime"), ("fields", "files(id)")];
        let r = self.session.call(Method::GET, &self.url("drive/v3/files", &query), &[], Bytes::new()).await?;
        if !r.ok() {
            return Err(r.refused("look for a file"));
        }
        Ok(r.json()["files"][0]["id"].as_str().map(str::to_owned))
    }

    async fn find_folder(&self, name: &str, parent: &str) -> Result<Option<String>> {
        let (name, kind, parent) = (quoted(name), quoted(FOLDER), quoted(parent));
        self.find(&format!("name = {name} and mimeType = {kind} and {parent} in parents and trashed = false")).await
    }

    async fn make_folder(&self, name: &str, parent: &str) -> Result<String> {
        if let Some(id) = self.find_folder(name, parent).await? {
            return Ok(id);
        }
        let folder = json!({"name": name, "mimeType": FOLDER, "parents": [parent]}).to_string();
        let r = self.session.call(Method::POST, &self.url("drive/v3/files", &[]), &[JSON], folder.into()).await?;
        if !r.ok() {
            return Err(r.refused("make the folder"));
        }
        // Not the answer's: another device's may be the older by now.
        self.find_folder(name, parent).await?.ok_or_else(|| r.refused("find the folder it made"))
    }

    pub async fn prepare(&self) -> Result<()> {
        let top = self.make_folder(&self.folder, "root").await?;
        for dir in ["objects", "snapshots"] {
            let id = self.make_folder(dir, &top).await?;
            self.known().dirs.insert(dir.to_owned(), id);
        }
        self.known().dirs.insert(String::new(), top);
        Ok(())
    }

    /// Found, not made: backups that are not there are not there.
    async fn dir(&self, dir: &str) -> Result<Option<String>> {
        if let Some(id) = self.known().dirs.get(dir) {
            return Ok(Some(id.clone()));
        }
        let mut id = self.find_folder(&self.folder, "root").await?;
        if let (Some(top), false) = (&id, dir.is_empty()) {
            id = self.find_folder(dir, top).await?;
        }
        if let Some(id) = &id {
            self.known().dirs.insert(dir.to_owned(), id.clone());
        }
        Ok(id)
    }

    async fn id_of(&self, name: &str) -> Result<Option<String>> {
        if let Some(id) = self.known().files.get(name) {
            return Ok(Some(id.clone()));
        }
        let (dir, file) = split(name);
        let Some(parent) = self.dir(dir).await? else { return Ok(None) };
        let query = format!("name = {} and {} in parents and trashed = false", quoted(file), quoted(&parent));
        let id = self.find(&query).await?;
        if let Some(id) = &id {
            self.known().files.insert(name.to_owned(), id.clone());
        }
        Ok(id)
    }

    pub async fn put(&self, name: &str, data: Bytes) -> Result<()> {
        let (dir, file) = split(name);
        // Not asked for each of thousands, if all were listed just now.
        let new = {
            let known = self.known();
            known.listed.contains(dir) && !known.files.contains_key(name)
        };
        let old = if new { None } else { self.id_of(name).await? };
        let size = data.len().to_string();
        let headers = [JSON, ("X-Upload-Content-Length", size.as_str())];
        let query = [("uploadType", "resumable")];
        // One request to hear where, one for the content.
        let r = match old {
            Some(id) => {
                let url = self.url(&format!("upload/drive/v3/files/{id}"), &query);
                self.session.call(Method::PATCH, &url, &headers, "{}".into()).await?
            }
            None => {
                let parent = self.dir(dir).await?.ok_or(Error::Nothing)?;
                let about = json!({"name": file, "parents": [parent]}).to_string();
                let url = self.url("upload/drive/v3/files", &query);
                self.session.call(Method::POST, &url, &headers, about.into()).await?
            }
        };
        let Some(to) = r.location().filter(|_| r.ok()) else { return Err(r.refused("store that")) };
        let r = self.session.call(Method::PUT, &to, &[BINARY], data).await?;
        if !r.ok() {
            return Err(r.refused("store that"));
        }
        if let Some(id) = r.json()["id"].as_str() {
            self.known().files.insert(name.to_owned(), id.to_owned());
        }
        Ok(())
    }

    pub async fn get(&self, name: &str) -> Result<Option<Bytes>> {
        let Some(id) = self.id_of(name).await? else { return Ok(None) };
        let url = self.url(&format!("drive/v3/files/{id}"), &[("alt", "media")]);
        let r = self.session.call(Method::GET, &url, &[], Bytes::new()).await?;
        match r.status {
            200 => Ok(Some(r.body)),
            404 => {
                self.known().files.remove(name);
                Ok(None)
            }
            _ => Err(r.refused("read that")),
        }
    }

    pub async fn list(&self, dir: &str) -> Result<Vec<Entry>> {
        let Some(parent) = self.dir(dir).await? else { return Err(Error::Nothing) };
        let query = format!("{} in parents and trashed = false", quoted(&parent));
        let (mut out, mut page) = (Vec::new(), String::new());
        loop {
            let mut q = vec![
                ("q", query.as_str()),
                ("fields", "nextPageToken,files(id,name,size,modifiedTime)"),
                ("pageSize", "1000"),
            ];
            if !page.is_empty() {
                q.push(("pageToken", &page));
            }
            let r = self.session.call(Method::GET, &self.url("drive/v3/files", &q), &[], Bytes::new()).await?;
            if !r.ok() {
                return Err(r.refused("list what is there"));
            }
            let answer = r.json();
            for f in answer["files"].as_array().into_iter().flatten() {
                let name = text(&f["name"]);
                self.known().files.insert(format!("{dir}/{name}"), text(&f["id"]));
                let size = f["size"].as_str().and_then(|s| s.parse().ok()).unwrap_or(0);
                out.push(Entry { name, size, modified: f["modifiedTime"].as_str().and_then(iso_time) });
            }
            page = text(&answer["nextPageToken"]);
            if page.is_empty() {
                self.known().listed.insert(dir.to_owned());
                return Ok(out);
            }
        }
    }

    pub async fn remove(&self, name: &str) -> Result<()> {
        let Some(id) = self.id_of(name).await? else { return Ok(()) };
        let url = self.url(&format!("drive/v3/files/{id}"), &[]);
        let r = self.session.call(Method::DELETE, &url, &[], Bytes::new()).await?;
        self.known().files.remove(name);
        if r.ok() || r.status == 404 { Ok(()) } else { Err(r.refused("remove that")) }
    }
}

// ------------------------------------------------------------------ OneDrive

/// What goes up in one request.
const SIMPLE: usize = 4 << 20;
/// A multiple of 320 KiB, as Graph asks.
const PIECE: usize = 10 << 20;

/// The folder that OneDrive keeps for e3mail, through Microsoft Graph.
pub struct OneDrive {
    session: Session,
}

impl OneDrive {
    pub fn new(p: &Client, tokens: TokenSource) -> Result<Self> {
        Ok(Self { session: Session::new(tokens, &p.api, "https://graph.microsoft.com/v1.0")? })
    }

    /// /me/drive/special/approot:/<path>:<what>
    fn item(&self, path: &str, what: &str) -> Url {
        let path = if path.is_empty() { String::new() } else { format!(":/{path}:") };
        self.session.api.join(&format!("me/drive/special/approot{path}{what}")).expect("a path we wrote")
    }

    pub async fn prepare(&self) -> Result<()> {
        for dir in ["objects", "snapshots"] {
            let folder = json!({"name": dir, "folder": {}, "@microsoft.graph.conflictBehavior": "fail"}).to_string();
            let r = self.session.call(Method::POST, &self.item("", "/children"), &[JSON], folder.into()).await?;
            // 409: it is there already.
            if !r.ok() && r.status != 409 {
                return Err(r.refused("make the folder"));
            }
        }
        Ok(())
    }

    pub async fn put(&self, name: &str, data: Bytes) -> Result<()> {
        if data.len() <= SIMPLE {
            let r = self.session.call(Method::PUT, &self.item(name, "/content"), &[BINARY], data).await?;
            return if r.ok() { Ok(()) } else { Err(r.refused("store that")) };
        }
        let how = json!({"item": {"@microsoft.graph.conflictBehavior": "replace"}}).to_string();
        let r = self.session.call(Method::POST, &self.item(name, "/createUploadSession"), &[JSON], how.into()).await?;
        let to = r.json()["uploadUrl"].as_str().and_then(|u| u.parse::<Url>().ok());
        let Some(to) = to.filter(|_| r.ok()) else { return Err(r.refused("store that")) };
        for start in (0..data.len()).step_by(PIECE) {
            let end = (start + PIECE).min(data.len());
            let range = format!("bytes {start}-{}/{}", end - 1, data.len());
            // The address is the permission: the token is not to be sent.
            let headers = [("Content-Range", range.as_str())];
            let r = self.session.http.send(Method::PUT, &to, &headers, data.slice(start..end)).await?;
            if !r.ok() {
                return Err(r.refused("store that"));
            }
        }
        Ok(())
    }

    pub async fn get(&self, name: &str) -> Result<Option<Bytes>> {
        let mut r = self.session.call(Method::GET, &self.item(name, "/content"), &[], Bytes::new()).await?;
        // The content is served from elsewhere, without the token.
        if let (301 | 302 | 307 | 308, Some(from)) = (r.status, r.location()) {
            r = self.session.http.send(Method::GET, &from, &[], Bytes::new()).await?;
        }
        match r.status {
            200 => Ok(Some(r.body)),
            404 => Ok(None),
            _ => Err(r.refused("read that")),
        }
    }

    pub async fn list(&self, dir: &str) -> Result<Vec<Entry>> {
        let mut out = Vec::new();
        let mut url = self.item(dir, "/children");
        url.set_query(Some("$select=name,size,lastModifiedDateTime,file&$top=1000"));
        loop {
            let r = self.session.call(Method::GET, &url, &[], Bytes::new()).await?;
            if r.status == 404 {
                return Err(Error::Nothing);
            }
            if !r.ok() {
                return Err(r.refused("list what is there"));
            }
            let answer = r.json();
            for f in answer["value"].as_array().into_iter().flatten().filter(|f| f["file"].is_object()) {
                let modified = f["lastModifiedDateTime"].as_str().and_then(iso_time);
                out.push(Entry { name: text(&f["name"]), size: f["size"].as_u64().unwrap_or(0), modified });
            }
            match answer["@odata.nextLink"].as_str().and_then(|u| u.parse().ok()) {
                Some(next) => url = next,
                None => return Ok(out),
            }
        }
    }

    pub async fn remove(&self, name: &str) -> Result<()> {
        let r = self.session.call(Method::DELETE, &self.item(name, ""), &[], Bytes::new()).await?;
        if r.ok() || r.status == 404 { Ok(()) } else { Err(r.refused("remove that")) }
    }
}
