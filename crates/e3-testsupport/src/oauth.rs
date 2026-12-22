// SPDX-License-Identifier: MPL-2.0
use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde_json::json;
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinSet;

type Issued = Box<dyn Fn(&str, &str) + Send>;

struct State {
    next: u32,
    /// Authorization codes: the PKCE challenge and the address.
    codes: HashMap<String, (String, String)>,
    refresh_tokens: HashMap<String, String>,
    exchanges: u32,
    refreshes: u32,
    expires_in: u32,
    rotate: bool,
    issued: Option<Issued>,
}

/// An OAuth 2 provider's token endpoint. The client is "test-client".
pub struct FakeOAuthServer {
    state: Arc<Mutex<State>>,
    port: u16,
    _tasks: JoinSet<()>,
}

impl FakeOAuthServer {
    pub async fn start() -> Self {
        let state = Arc::new(Mutex::new(State {
            next: 1,
            codes: HashMap::new(),
            refresh_tokens: HashMap::new(),
            exchanges: 0,
            refreshes: 0,
            expires_in: 3600,
            rotate: false,
            issued: None,
        }));
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.expect("listen on localhost");
        let port = listener.local_addr().expect("a bound address").port();
        let mut tasks = JoinSet::new();
        let shared = state.clone();
        tasks.spawn(async move {
            while let Ok((socket, _)) = listener.accept().await {
                let _ = answer(socket, &shared).await;
            }
        });
        FakeOAuthServer { state, port, _tasks: tasks }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().expect("not poisoned")
    }

    pub fn auth_url(&self) -> String {
        format!("http://127.0.0.1:{}/authorize", self.port)
    }

    pub fn token_url(&self) -> String {
        format!("http://127.0.0.1:{}/token", self.port)
    }

    /// The person agrees, in the browser. Returns the authorization code.
    pub fn approve(&self, code_challenge: &str, email: &str) -> String {
        let mut state = self.state();
        state.next += 1;
        let code = format!("code-{}", state.next);
        state.codes.insert(code.clone(), (code_challenge.to_owned(), email.to_owned()));
        code
    }

    pub fn add_refresh_token(&self, token: &str, email: &str) {
        self.state().refresh_tokens.insert(token.to_owned(), email.to_owned());
    }

    pub fn revoke(&self, token: &str) {
        self.state().refresh_tokens.remove(token);
    }

    /// Codes exchanged so far.
    pub fn exchanges(&self) -> u32 {
        self.state().exchanges
    }

    pub fn refreshes(&self) -> u32 {
        self.state().refreshes
    }

    pub fn set_expires_in(&self, seconds: u32) {
        self.state().expires_in = seconds;
    }

    /// A new refresh token with every renewal, as Microsoft does.
    pub fn set_rotate(&self, rotate: bool) {
        self.state().rotate = rotate;
    }

    /// Called with the address and each access token given out.
    pub fn on_issued(&self, f: impl Fn(&str, &str) + Send + 'static) {
        self.state().issued = Some(Box::new(f));
    }
}

async fn answer(mut socket: TcpStream, state: &Mutex<State>) -> std::io::Result<()> {
    let mut request = Vec::new();
    let body = loop {
        if socket.read_buf(&mut request).await? == 0 {
            return Ok(());
        }
        let Some(end) = request.windows(4).position(|w| w == b"\r\n\r\n") else { continue };
        let head = String::from_utf8_lossy(&request[..end]).to_lowercase();
        let length = head.lines().find_map(|l| l.strip_prefix("content-length:")?.trim().parse().ok()).unwrap_or(0);
        if request.len() >= end + 4 + length {
            break request.split_off(end + 4);
        }
    };
    let (status, json) = match token(&mut state.lock().expect("not poisoned"), &body) {
        Ok(json) => ("200 OK", json),
        Err(error) => ("400 Bad Request", json!({ "error": error })),
    };
    let json = json.to_string();
    let head = format!(
        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        json.len()
    );
    socket.write_all((head + &json).as_bytes()).await?;
    socket.shutdown().await
}

fn token(state: &mut State, body: &[u8]) -> Result<serde_json::Value, &'static str> {
    let form: HashMap<String, String> = url::form_urlencoded::parse(body).into_owned().collect();
    let field = |name: &str| form.get(name).map(String::as_str).unwrap_or_default();
    if field("client_id") != "test-client" {
        return Err("invalid_client");
    }
    let new_token = |state: &mut State, email: &str| {
        state.next += 1;
        let token = format!("refresh-{}", state.next);
        state.refresh_tokens.insert(token.clone(), email.to_owned());
        token
    };
    let (email, refresh) = match field("grant_type") {
        "authorization_code" => {
            state.exchanges += 1;
            let (challenge, email) = state.codes.remove(field("code")).ok_or("invalid_grant")?;
            if URL_SAFE_NO_PAD.encode(Sha256::digest(field("code_verifier"))) != challenge {
                return Err("invalid_grant");
            }
            let refresh = new_token(state, &email);
            (email, Some(refresh))
        }
        "refresh_token" => {
            state.refreshes += 1;
            let old = field("refresh_token");
            let email = state.refresh_tokens.get(old).cloned().ok_or("invalid_grant")?;
            let refresh = state.rotate.then(|| {
                state.refresh_tokens.remove(old);
                new_token(state, &email)
            });
            (email, refresh)
        }
        _ => return Err("unsupported_grant_type"),
    };
    state.next += 1;
    let access = format!("access-{}", state.next);
    if let Some(issued) = &state.issued {
        issued(&email, &access);
    }
    // An unsigned ID token: header.payload.signature.
    let id_token = format!("e30.{}.sig", URL_SAFE_NO_PAD.encode(json!({ "email": email }).to_string()));
    let mut out = json!({
        "access_token": access,
        "token_type": "Bearer",
        "expires_in": state.expires_in,
        "id_token": id_token,
    });
    if let Some(refresh) = refresh {
        out["refresh_token"] = refresh.into();
    }
    Ok(out)
}
