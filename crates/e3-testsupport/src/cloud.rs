// SPDX-License-Identifier: MPL-2.0
//! Places to back up to, over plain HTTP and in memory: Google Drive (files,
//! resumable uploads), Microsoft Graph (the app's folder, upload sessions,
//! downloads served elsewhere), WebDAV and S3. Each does just enough for
//! e3mail, and pages its listings two at a time.

use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, Mutex, MutexGuard};

use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinSet;
use url::Url;

const PAGE: usize = 2;
const APPROOT: &str = "/v1.0/me/drive/special/approot";
/// Always the same, as HTTP and as JSON have it.
const HTTP_DATE: &str = "Fri, 16 Oct 2026 09:00:00 GMT";
const ISO_DATE: &str = "2026-10-16T09:00:00.000Z";

#[derive(Clone, Default)]
struct File {
    name: String,
    parent: String,
    mime: String,
    data: Vec<u8>,
}

#[derive(Default)]
struct State {
    base: String,
    next: u32,
    tokens: HashSet<String>,
    drive: BTreeMap<u32, File>,
    drive_uploads: HashMap<String, (Option<u32>, File)>,
    /// By path. None is a folder.
    graph: BTreeMap<String, Option<Vec<u8>>>,
    graph_uploads: HashMap<String, (String, Vec<u8>)>,
    graph_sessions: u32,
    /// WebDAV's and S3's, by path. None is a folder.
    files: BTreeMap<String, Option<Vec<u8>>>,
    busy: u32,
    requests: u32,
}

/// All of them on one port. Drive is at `base()`, Graph at `base()`/v1.0,
/// WebDAV at `base()`/dav/e3 (me:pw), and S3 at `base()`/s3.
pub struct FakeCloud {
    state: Arc<Mutex<State>>,
    _tasks: JoinSet<()>,
}

impl FakeCloud {
    pub async fn start() -> Self {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.expect("listen on localhost");
        let port = listener.local_addr().expect("a bound address").port();
        let files = BTreeMap::from([("/dav".to_owned(), None)]);
        let state = State { base: format!("http://127.0.0.1:{port}"), next: 1, files, ..State::default() };
        let state = Arc::new(Mutex::new(state));
        let mut tasks = JoinSet::new();
        let shared = state.clone();
        tasks.spawn(async move {
            let mut connections = JoinSet::new();
            while let Ok((socket, _)) = listener.accept().await {
                let state = shared.clone();
                connections.spawn(async move { drop(converse(socket, &state).await) });
            }
        });
        FakeCloud { state, _tasks: tasks }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().expect("not poisoned")
    }

    pub fn base(&self) -> String {
        self.state().base.clone()
    }

    /// An access token to let in.
    pub fn allow(&self, token: &str) {
        self.state().tokens.insert(token.to_owned());
    }

    /// Every access token has run out.
    pub fn expire_tokens(&self) {
        self.state().tokens.clear();
    }

    /// Answers that many requests with 503.
    pub fn set_busy(&self, requests: u32) {
        self.state().busy = requests;
    }

    pub fn requests(&self) -> u32 {
        self.state().requests
    }

    /// Large files that went to OneDrive in pieces.
    pub fn upload_sessions(&self) -> u32 {
        self.state().graph_sessions
    }

    pub fn drive_files(&self) -> usize {
        self.state().drive.len()
    }

    /// The paths of what is kept by WebDAV and S3.
    pub fn files(&self) -> Vec<String> {
        self.state().files.iter().filter(|(_, data)| data.is_some()).map(|(path, _)| path.clone()).collect()
    }
}

struct Request {
    method: String,
    /// Decoded.
    path: String,
    query: HashMap<String, String>,
    headers: HashMap<String, String>,
    body: Vec<u8>,
}

struct Response(u16, Vec<u8>, Vec<(&'static str, String)>);

fn status(code: u16) -> Response {
    Response(code, Vec::new(), Vec::new())
}

fn ok(body: impl Into<Vec<u8>>) -> Response {
    Response(200, body.into(), Vec::new())
}

async fn read_request(socket: &mut TcpStream, buffer: &mut Vec<u8>) -> std::io::Result<Option<Request>> {
    let end = loop {
        if let Some(end) = buffer.windows(4).position(|w| w == b"\r\n\r\n") {
            break end;
        }
        if socket.read_buf(buffer).await? == 0 {
            return Ok(None);
        }
    };
    let head = String::from_utf8_lossy(&buffer[..end]).into_owned();
    let mut lines = head.lines();
    let mut first = lines.next().unwrap_or_default().split(' ');
    let (method, target) = (first.next().unwrap_or_default(), first.next().unwrap_or_default());
    let headers: HashMap<_, _> =
        lines.filter_map(|l| l.split_once(':')).map(|(k, v)| (k.trim().to_lowercase(), v.trim().to_owned())).collect();
    let length = headers.get("content-length").and_then(|l| l.parse().ok()).unwrap_or(0);
    while buffer.len() < end + 4 + length {
        if socket.read_buf(buffer).await? == 0 {
            return Ok(None);
        }
    }
    let body = buffer[end + 4..end + 4 + length].to_vec();
    buffer.drain(..end + 4 + length);
    let url = Url::parse(&format!("http://x{target}")).map_err(std::io::Error::other)?;
    // A path decodes like a form value, but for the plus.
    let path = url::form_urlencoded::parse(url.path().replace('+', "%2B").replace('=', "%3D").as_bytes())
        .map(|(k, _)| k.into_owned())
        .collect();
    let query = url.query_pairs().into_owned().collect();
    Ok(Some(Request { method: method.to_owned(), path, query, headers, body }))
}

async fn converse(mut socket: TcpStream, state: &Mutex<State>) -> std::io::Result<()> {
    let mut buffer = Vec::new();
    while let Some(request) = read_request(&mut socket, &mut buffer).await? {
        let Response(code, body, headers) = state.lock().expect("not poisoned").answer(&request);
        let mut head = format!("HTTP/1.1 {code} X\r\nContent-Length: {}\r\n", body.len());
        for (k, v) in headers {
            head += &format!("{k}: {v}\r\n");
        }
        socket.write_all(&[head.as_bytes(), b"\r\n", &body].concat()).await?;
    }
    Ok(())
}

/// What is between two marks.
fn between<'a>(s: &'a str, start: &str, end: &str) -> Option<&'a str> {
    let (_, rest) = s.split_once(start)?;
    Some(rest.split_once(end)?.0)
}

impl State {
    /// Another origin, though the same server.
    fn elsewhere(&self) -> String {
        self.base.replace("127.0.0.1", "localhost")
    }

    fn fresh(&mut self) -> u32 {
        self.next += 1;
        self.next
    }

    fn answer(&mut self, r: &Request) -> Response {
        self.requests += 1;
        if self.busy > 0 {
            self.busy -= 1;
            return status(503);
        }
        if r.path.starts_with("/dav") {
            return self.dav(r);
        }
        if r.path.starts_with("/s3") {
            return self.s3(r);
        }
        let auth = r.headers.get("authorization");
        // These addresses are permission enough. A token has no place there.
        if r.path.starts_with("/download/") || r.path.starts_with("/graphupload/") {
            return if auth.is_some() { status(400) } else { self.graph(r) };
        }
        if !auth.and_then(|a| a.strip_prefix("Bearer ")).is_some_and(|t| self.tokens.contains(t)) {
            return status(401);
        }
        if r.path.starts_with(APPROOT) { self.graph(r) } else { self.drive(r) }
    }

    fn drive(&mut self, r: &Request) -> Response {
        let about = || {
            let v: Value = serde_json::from_slice(&r.body).unwrap_or_default();
            let text = |v: &Value| v.as_str().unwrap_or_default().to_owned();
            File { name: text(&v["name"]), parent: text(&v["parents"][0]), mime: text(&v["mimeType"]), data: vec![] }
        };
        let id_in = |prefix: &str| r.path.strip_prefix(prefix)?.parse::<u32>().ok();
        match r.method.as_str() {
            "GET" if r.path == "/drive/v3/files" => {
                // name = 'x' and mimeType = '…' and 'p' in parents and trashed = false
                let q = r.query.get("q").map(String::as_str).unwrap_or_default();
                let name = between(q, "name = '", "' and");
                let mime = between(q, "mimeType = '", "'");
                let parent = q.split("' in parents").next().and_then(|q| q.rsplit('\'').next());
                let found: Vec<Value> = self
                    .drive
                    .iter()
                    .filter(|(_, f)| Some(f.parent.as_str()) == parent)
                    .filter(|(_, f)| name.is_none_or(|n| f.name == n.replace("\\'", "'").replace("\\\\", "\\")))
                    .filter(|(_, f)| mime.is_none_or(|m| f.mime == m))
                    .map(|(id, f)| {
                        let size = f.data.len().to_string();
                        json!({"id": id.to_string(), "name": f.name, "size": size, "modifiedTime": ISO_DATE})
                    })
                    .collect();
                let start = r.query.get("pageToken").and_then(|t| t.parse().ok()).unwrap_or(0);
                let mut out = json!({"files": found.iter().skip(start).take(PAGE).collect::<Vec<_>>()});
                if start + PAGE < found.len() {
                    out["nextPageToken"] = (start + PAGE).to_string().into();
                }
                ok(out.to_string())
            }
            "POST" if r.path == "/drive/v3/files" => {
                let id = self.fresh();
                self.drive.insert(id, about());
                ok(json!({"id": id.to_string()}).to_string())
            }
            "POST" | "PATCH" if r.path.starts_with("/upload/drive/v3/files") => {
                let session = self.fresh().to_string();
                let to = format!("{}/upload/drive/v3/session/{session}", self.base);
                self.drive_uploads.insert(session, (id_in("/upload/drive/v3/files/"), about()));
                Response(200, vec![], vec![("Location", to)])
            }
            "PUT" => {
                let session = r.path.strip_prefix("/upload/drive/v3/session/").unwrap_or_default();
                let Some((old, about)) = self.drive_uploads.remove(session) else { return status(404) };
                let id = old.unwrap_or_else(|| self.fresh());
                self.drive.entry(id).or_insert(about).data = r.body.clone();
                ok(json!({"id": id.to_string()}).to_string())
            }
            "GET" => match id_in("/drive/v3/files/").and_then(|id| self.drive.get(&id)) {
                Some(f) => ok(f.data.clone()),
                None => status(404),
            },
            "DELETE" => match id_in("/drive/v3/files/").and_then(|id| self.drive.remove(&id)) {
                Some(_) => status(204),
                None => status(404),
            },
            _ => status(400),
        }
    }

    fn graph(&mut self, r: &Request) -> Response {
        if let Some(path) = r.path.strip_prefix("/download/") {
            return self.graph.get(path).cloned().flatten().map_or(status(404), ok);
        }
        if let Some(id) = r.path.strip_prefix("/graphupload/") {
            let Some((path, data)) = self.graph_uploads.get_mut(id) else { return status(404) };
            // bytes a-b/total
            let range = r.headers.get("content-range").map(String::as_str).unwrap_or_default();
            let start = between(range, "bytes ", "-").and_then(|n| n.parse().ok());
            let total = range.rsplit('/').next().and_then(|n| n.parse().ok());
            if start != Some(data.len()) {
                return status(416);
            }
            data.extend_from_slice(&r.body);
            if total != Some(data.len()) {
                return status(202);
            }
            self.graph.insert(path.clone(), Some(data.clone()));
            return status(201);
        }
        let rest = &r.path[APPROOT.len()..];
        if rest == "/children" && r.method == "POST" {
            let v: Value = serde_json::from_slice(&r.body).unwrap_or_default();
            let name = v["name"].as_str().unwrap_or_default().to_owned();
            return match self.graph.entry(name) {
                Entry::Occupied(_) => status(409),
                Entry::Vacant(e) => {
                    e.insert(None);
                    status(201)
                }
            };
        }
        let Some((path, what)) = rest.strip_prefix(":/").and_then(|r| r.rsplit_once(':')) else { return status(400) };
        match (r.method.as_str(), what) {
            ("PUT", "/content") if r.body.len() <= 4 << 20 => {
                self.graph.insert(path.to_owned(), Some(r.body.clone()));
                status(201)
            }
            ("GET", "/content") if self.graph.get(path).is_none_or(Option::is_none) => status(404),
            ("GET", "/content") => {
                Response(302, vec![], vec![("Location", format!("{}/download/{path}", self.elsewhere()))])
            }
            ("POST", "/createUploadSession") => {
                let id = self.fresh().to_string();
                self.graph_sessions += 1;
                let to = format!("{}/graphupload/{id}", self.base);
                self.graph_uploads.insert(id, (path.to_owned(), Vec::new()));
                ok(json!({"uploadUrl": to}).to_string())
            }
            ("GET", "/children") if !self.graph.contains_key(path) => status(404),
            ("GET", "/children") => {
                let inside = |(p, data): (&String, &Option<Vec<u8>>)| {
                    let name = p.strip_prefix(path)?.strip_prefix('/')?;
                    let size = data.as_ref()?.len();
                    Some(json!({"name": name, "size": size, "lastModifiedDateTime": ISO_DATE, "file": {}}))
                };
                let all: Vec<Value> = self.graph.iter().filter_map(inside).collect();
                let start = r.query.get("skip").and_then(|s| s.parse().ok()).unwrap_or(0);
                let mut out = json!({"value": all.iter().skip(start).take(PAGE).collect::<Vec<_>>()});
                if start + PAGE < all.len() {
                    let next = format!("{}{APPROOT}:/{path}:/children?skip={}", self.base, start + PAGE);
                    out["@odata.nextLink"] = next.into();
                }
                ok(out.to_string())
            }
            ("DELETE", "") => status(if self.graph.remove(path).is_some() { 204 } else { 404 }),
            _ => status(400),
        }
    }

    fn dav(&mut self, r: &Request) -> Response {
        if r.headers.get("authorization").map(String::as_str) != Some("Basic bWU6cHc=") {
            return status(401);
        }
        let path = r.path.trim_end_matches('/').to_owned();
        let in_folder = path.rsplit_once('/').is_some_and(|(dir, _)| self.files.get(dir) == Some(&None));
        match r.method.as_str() {
            "MKCOL" if self.files.contains_key(&path) => status(405),
            "MKCOL" | "PUT" if !in_folder => status(409),
            "MKCOL" => {
                self.files.insert(path, None);
                status(201)
            }
            "PROPFIND" if self.files.get(&path) == Some(&None) => {
                let mut xml = format!(
                    "<?xml version=\"1.0\"?><d:multistatus xmlns:d=\"DAV:\"><d:response><d:href>{path}/</d:href>\
                     <d:propstat><d:prop><d:resourcetype><d:collection/></d:resourcetype></d:prop></d:propstat></d:response>"
                );
                for (p, data) in &self.files {
                    if let (Some(name), Some(data)) = (p.strip_prefix(&format!("{path}/")), data) {
                        xml += &format!(
                            "<d:response><d:href>{path}/{name}</d:href><d:propstat><d:prop><d:getcontentlength>{}\
                             </d:getcontentlength><d:getlastmodified>{HTTP_DATE}</d:getlastmodified><d:resourcetype/>\
                             </d:prop></d:propstat></d:response>",
                            data.len()
                        );
                    }
                }
                Response(207, (xml + "</d:multistatus>").into(), vec![])
            }
            _ => self.file(r, path),
        }
    }

    fn s3(&mut self, r: &Request) -> Response {
        // Whether it is signed right is for the published vectors to say.
        let signed = r.headers.get("authorization").is_some_and(|a| a.starts_with("AWS4-HMAC-SHA256 Credential=me/"));
        if !signed || !r.headers.contains_key("x-amz-date") {
            return Response(403, "<Error><Code>InvalidAccessKeyId</Code></Error>".into(), vec![]);
        }
        let path = r.path.clone();
        let bucket = path.split('/').take(3).collect::<Vec<_>>().join("/");
        if path == bucket && r.method == "PUT" {
            self.files.insert(path, None);
            return status(200);
        }
        if !self.files.contains_key(&bucket) {
            return Response(404, "<Error><Code>NoSuchBucket</Code></Error>".into(), vec![]);
        }
        if path != bucket {
            return self.file(r, path);
        }
        let prefix = r.query.get("prefix").cloned().unwrap_or_default();
        let keys: Vec<(&str, usize)> = self
            .files
            .iter()
            .filter_map(|(p, data)| Some((p.strip_prefix(&format!("{bucket}/"))?, data.as_ref()?.len())))
            .filter(|(key, _)| key.starts_with(&prefix))
            .collect();
        let start = r.query.get("continuation-token").and_then(|t| t.strip_prefix("a+b/=")?.parse().ok()).unwrap_or(0);
        let mut xml = "<ListBucketResult xmlns=\"http://s3.amazonaws.com/doc/2006-03-01/\">".to_owned();
        for (key, size) in keys.iter().skip(start).take(PAGE) {
            xml += &format!(
                "<Contents><Key>{key}</Key><LastModified>{ISO_DATE}</LastModified><Size>{size}</Size></Contents>"
            );
        }
        if start + PAGE < keys.len() {
            xml += &format!("<NextContinuationToken>a+b/={}</NextContinuationToken>", start + PAGE);
        }
        ok(xml + "</ListBucketResult>")
    }

    fn file(&mut self, r: &Request, path: String) -> Response {
        match r.method.as_str() {
            "PUT" => {
                self.files.insert(path, Some(r.body.clone()));
                status(200)
            }
            "GET" => self.files.get(&path).cloned().flatten().map_or(status(404), ok),
            "DELETE" => status(if self.files.remove(&path).is_some() { 204 } else { 404 }),
            _ => status(400),
        }
    }
}
