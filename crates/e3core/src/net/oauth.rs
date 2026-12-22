// SPDX-License-Identifier: MPL-2.0
//! OAuth 2 for Google and Microsoft mail (ADR 0019): the providers, renewing
//! access tokens, and signing in through the system's browser.

use std::collections::HashMap;
use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde_json::Value;
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Mutex;
use tokio::time::timeout;
use url::Url;

use super::tls::Tls;
use super::{Error, Result, Trust};
use crate::crypto::seal;
use crate::util::now_ms;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Provider {
    /// "google" or "microsoft": the account's `auth` is "oauth:" + this.
    pub id: &'static str,
    /// For "Sign in with …".
    pub name: &'static str,
    pub auth_url: String,
    pub token_url: String,
    pub scopes: Vec<&'static str>,
    pub client_id: String,
    /// Google's for desktop apps, which it says is not secret.
    pub client_secret: String,
    /// Extra parameters for the authorization request.
    pub auth_params: Vec<(&'static str, &'static str)>,
}

/// A client ID from the environment, for people building their own, or the
/// one this build carries.
fn client_value(name: &str) -> String {
    let built = match name {
        "E3MAIL_OAUTH_GOOGLE_ID" => option_env!("E3MAIL_OAUTH_GOOGLE_ID"),
        "E3MAIL_OAUTH_GOOGLE_SECRET" => option_env!("E3MAIL_OAUTH_GOOGLE_SECRET"),
        "E3MAIL_OAUTH_MICROSOFT_ID" => option_env!("E3MAIL_OAUTH_MICROSOFT_ID"),
        _ => None,
    };
    std::env::var(name).ok().filter(|v| !v.is_empty()).or(built.map(str::to_owned)).unwrap_or_default()
}

fn describe(id: &str, value: impl Fn(&str) -> String) -> Option<Provider> {
    match id {
        "google" => Some(Provider {
            id: "google",
            name: "Google",
            auth_url: "https://accounts.google.com/o/oauth2/v2/auth".into(),
            token_url: "https://oauth2.googleapis.com/token".into(),
            scopes: vec!["https://mail.google.com/", "openid", "email"],
            client_id: value("E3MAIL_OAUTH_GOOGLE_ID"),
            client_secret: value("E3MAIL_OAUTH_GOOGLE_SECRET"),
            // A refresh token, every time: without prompt=consent Google
            // gives one only at this app's first sign-in on that account.
            auth_params: vec![("access_type", "offline"), ("prompt", "consent")],
        }),
        "microsoft" => Some(Provider {
            id: "microsoft",
            name: "Microsoft",
            auth_url: "https://login.microsoftonline.com/common/oauth2/v2.0/authorize".into(),
            token_url: "https://login.microsoftonline.com/common/oauth2/v2.0/token".into(),
            scopes: vec![
                "https://outlook.office.com/IMAP.AccessAsUser.All",
                "https://outlook.office.com/POP.AccessAsUser.All",
                "https://outlook.office.com/SMTP.Send",
                "offline_access",
                "openid",
                "email",
            ],
            client_id: value("E3MAIL_OAUTH_MICROSOFT_ID"),
            client_secret: String::new(),
            auth_params: vec![("prompt", "select_account")],
        }),
        _ => None,
    }
}

/// The provider, with or without a client ID (an account's own is stored with
/// it).
pub fn known(id: &str) -> Option<Provider> {
    describe(id, client_value)
}

/// The provider, if there is a client ID for it. Without one it is offered
/// nowhere.
pub fn provider(id: &str) -> Option<Provider> {
    known(id).filter(|p| !p.client_id.is_empty())
}

/// The same provider, asking for storage for backups instead of mail (ADR
/// 0020): Drive's files e3mail creates, or OneDrive's folder for e3mail.
pub fn for_backups(id: &str) -> Option<Provider> {
    let mut p = provider(id)?;
    p.scopes = match p.id {
        "google" => vec!["https://www.googleapis.com/auth/drive.file"],
        _ => vec!["Files.ReadWrite.AppFolder", "offline_access"],
    };
    Some(p)
}

/// As ISPDB's <oAuth2><issuer> names it.
pub fn for_issuer(issuer: &str) -> Option<Provider> {
    id_for_issuer(issuer).and_then(provider)
}

/// The provider for a mail domain, by name, before any lookup.
pub fn for_domain(domain: &str) -> Option<Provider> {
    id_for_domain(domain).and_then(provider)
}

fn id_for_issuer(issuer: &str) -> Option<&'static str> {
    match issuer.trim().to_lowercase().as_str() {
        "accounts.google.com" => Some("google"),
        "login.microsoftonline.com" | "login.live.com" => Some("microsoft"),
        _ => None,
    }
}

fn id_for_domain(domain: &str) -> Option<&'static str> {
    match domain.trim().to_lowercase().as_str() {
        "gmail.com" | "googlemail.com" => Some("google"),
        "live.com" | "msn.com" => Some("microsoft"),
        d if d.starts_with("outlook.") || d.starts_with("hotmail.") => Some("microsoft"),
        _ => None,
    }
}

/// The email address in an OpenID Connect ID token, read without checking its
/// signature: it came straight from the provider's token endpoint over TLS.
pub fn email_from_id_token(jwt: &str) -> Option<String> {
    let payload = jwt.split('.').nth(1)?.trim_end_matches('=');
    let claims: Value = serde_json::from_slice(&URL_SAFE_NO_PAD.decode(payload).ok()?).ok()?;
    // Microsoft personal accounts may carry it as preferred_username only.
    let claim = |name: &str| claims[name].as_str().filter(|s| !s.is_empty());
    claim("email").or_else(|| claim("preferred_username")).filter(|e| e.contains('@')).map(str::to_owned)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tokens {
    pub access: String,
    /// Milliseconds since the epoch.
    pub expires: i64,
    pub refresh: Option<String>,
    /// From the ID token.
    pub email: Option<String>,
}

fn http() -> Result<reqwest::Client> {
    let tls =
        Tls::new(&Trust::System).map_err(|e| Error::Io { host: String::new(), source: std::io::Error::other(e) })?;
    Ok(reqwest::Client::builder()
        .tls_backend_preconfigured((*tls.config).clone())
        // The form carries secrets: it goes to the provider and nowhere else.
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(30))
        .build()?)
}

/// Asks the provider's token endpoint. A refusal of the grant is an `Auth`
/// error holding the provider's reason, such as "invalid_grant".
async fn request_tokens(provider: &Provider, grant: &[(&str, &str)]) -> Result<Tokens> {
    let secret = Some(("client_secret", provider.client_secret.as_str())).filter(|(_, s)| !s.is_empty());
    let form = url::form_urlencoded::Serializer::new(String::new())
        .extend_pairs(grant)
        .append_pair("client_id", &provider.client_id)
        .extend_pairs(secret)
        .finish();
    let response = http()?
        .post(&provider.token_url)
        .header("Content-Type", "application/x-www-form-urlencoded")
        .body(form)
        .send()
        .await?;
    let status = response.status();
    let body = response.bytes().await?;
    let answer: Value = serde_json::from_slice(&body).unwrap_or_default();
    let text = |name: &str| answer[name].as_str().filter(|s| !s.is_empty()).map(str::to_owned);
    if matches!(status.as_u16(), 400 | 401) {
        return Err(Error::Auth(text("error").unwrap_or_else(|| status.to_string())));
    }
    let Some(access) = text("access_token").filter(|_| status.is_success()) else {
        let source = std::io::Error::other(format!("no access token (HTTP {status})"));
        return Err(Error::Io { host: provider.name.to_owned(), source });
    };
    Ok(Tokens {
        access,
        expires: now_ms() + answer["expires_in"].as_i64().unwrap_or(3600) * 1000,
        refresh: text("refresh_token"),
        email: text("id_token").and_then(|t| email_from_id_token(&t)),
    })
}

type Rotated = Box<dyn Fn(&str) + Send + Sync>;

/// An account's tokens.
pub struct TokenSource {
    provider: Provider,
    state: Mutex<TokenState>,
    rotated: Rotated,
}

struct TokenState {
    refresh: String,
    access: Option<(String, i64)>,
}

impl TokenSource {
    /// `rotated` is called when the provider issues a new refresh token
    /// (Microsoft does, often); it must be stored.
    pub fn new(provider: Provider, refresh_token: &str, rotated: impl Fn(&str) + Send + Sync + 'static) -> Self {
        let state = Mutex::new(TokenState { refresh: refresh_token.to_owned(), access: None });
        TokenSource { provider, state, rotated: Box::new(rotated) }
    }

    /// Starts with an access token too, from a sign-in just made.
    pub fn with_tokens(provider: Provider, tokens: &Tokens, rotated: impl Fn(&str) + Send + Sync + 'static) -> Self {
        let mut source = Self::new(provider, tokens.refresh.as_deref().unwrap_or_default(), rotated);
        source.state.get_mut().access = Some((tokens.access.clone(), tokens.expires));
        source
    }

    /// A token valid for at least another minute, renewed when needed or when
    /// `fresh`. An `Auth` error means that the refresh token no longer works
    /// (revoked, expired, password changed): the person must sign in again.
    pub async fn access_token(&self, fresh: bool) -> Result<String> {
        let mut state = self.state.lock().await;
        if let Some((token, expires)) = &state.access
            && !fresh
            && *expires - now_ms() > 60_000
        {
            return Ok(token.clone());
        }
        if state.refresh.is_empty() {
            return Err(Error::Auth("not signed in".into()));
        }
        let grant = [("grant_type", "refresh_token"), ("refresh_token", state.refresh.as_str())];
        let tokens = request_tokens(&self.provider, &grant).await?;
        if let Some(new) = tokens.refresh.filter(|new| *new != state.refresh) {
            (self.rotated)(&new);
            state.refresh = new;
        }
        state.access = Some((tokens.access.clone(), tokens.expires));
        Ok(tokens.access)
    }
}

#[derive(Debug, thiserror::Error)]
pub enum SignInError {
    #[error("cannot listen for the browser's answer: {0}")]
    Listen(std::io::Error),
    #[error("the sign-in took too long")]
    TimedOut,
    /// The person, or the provider, said no; in the provider's words.
    #[error("the sign-in was refused: {0}")]
    Refused(String),
    #[error("the provider did not allow staying signed in")]
    NoRefreshToken,
    #[error(transparent)]
    Net(#[from] Error),
}

/// Signing in with the system's browser: the authorization code flow with
/// PKCE, the browser coming back to a one-time listener on 127.0.0.1.
pub struct SignIn {
    provider: Provider,
    listener: TcpListener,
    /// What to open in the browser.
    pub url: String,
    redirect_uri: String,
    state: String,
    verifier: String,
}

/// A sign-in left open in the browser does not wait forever.
const SIGN_IN_TIMEOUT: Duration = Duration::from_secs(10 * 60);

impl SignIn {
    /// `hint` is the address being added, so the provider offers it first.
    pub async fn start(provider: Provider, hint: &str) -> std::result::Result<Self, SignInError> {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.map_err(SignInError::Listen)?;
        let port = listener.local_addr().map_err(SignInError::Listen)?.port();
        let redirect_uri = format!("http://127.0.0.1:{port}/");
        let state = URL_SAFE_NO_PAD.encode(seal::random::<24>());
        let verifier = URL_SAFE_NO_PAD.encode(seal::random::<32>());
        let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(&verifier));
        let mut url = Url::parse(&provider.auth_url)
            .map_err(|e| Error::Io { host: provider.name.to_owned(), source: std::io::Error::other(e) })?;
        url.query_pairs_mut()
            .append_pair("response_type", "code")
            .append_pair("client_id", &provider.client_id)
            .append_pair("redirect_uri", &redirect_uri)
            .append_pair("scope", &provider.scopes.join(" "))
            .append_pair("state", &state)
            .append_pair("code_challenge", &challenge)
            .append_pair("code_challenge_method", "S256")
            .extend_pairs(&provider.auth_params);
        if !hint.is_empty() {
            url.query_pairs_mut().append_pair("login_hint", hint);
        }
        Ok(SignIn { provider, listener, url: url.into(), redirect_uri, state, verifier })
    }

    /// Waits for the browser to come back, and exchanges what it brings.
    /// `done` is what its page then says.
    pub async fn finish(self, done: &str) -> std::result::Result<Tokens, SignInError> {
        let answer = timeout(SIGN_IN_TIMEOUT, self.answer(done)).await.map_err(|_| SignInError::TimedOut)??;
        let Some(code) = answer.get("code") else {
            return Err(SignInError::Refused(answer.get("error").cloned().unwrap_or_default()));
        };
        let grant = [
            ("grant_type", "authorization_code"),
            ("code", code),
            ("redirect_uri", &self.redirect_uri),
            ("code_verifier", &self.verifier),
        ];
        let tokens = match request_tokens(&self.provider, &grant).await {
            Err(Error::Auth(why)) => return Err(SignInError::Refused(why)),
            other => other?,
        };
        if tokens.refresh.is_none() {
            return Err(SignInError::NoRefreshToken);
        }
        Ok(tokens)
    }

    /// The parameters of the first request that carries our state. Anything
    /// else, such as another page trying its luck, is told no and changes
    /// nothing.
    async fn answer(&self, done: &str) -> std::result::Result<HashMap<String, String>, SignInError> {
        loop {
            let (mut socket, _) = self.listener.accept().await.map_err(SignInError::Listen)?;
            // One at a time, so a connection that says nothing must not hold
            // up the browser's.
            let Ok(Ok(target)) = timeout(Duration::from_secs(5), request_target(&mut socket)).await else { continue };
            let parameters: HashMap<String, String> = Url::parse(&self.redirect_uri)
                .and_then(|base| base.join(&target))
                .map(|url| url.query_pairs().into_owned().collect())
                .unwrap_or_default();
            let ours = parameters.get("state") == Some(&self.state);
            let (status, text) = if ours { ("200 OK", done) } else { ("404 Not Found", "") };
            let _ = timeout(Duration::from_secs(5), respond(&mut socket, status, text)).await;
            if ours {
                return Ok(parameters);
            }
        }
    }
}

/// "/?code=…" from "GET /?code=… HTTP/1.1".
async fn request_target(socket: &mut TcpStream) -> std::io::Result<String> {
    let mut request = Vec::new();
    while !request.windows(4).any(|w| w == b"\r\n\r\n") {
        if request.len() > 64 * 1024 || socket.read_buf(&mut request).await? == 0 {
            return Err(std::io::ErrorKind::InvalidData.into());
        }
    }
    let line = String::from_utf8_lossy(request.split(|&c| c == b'\r').next().unwrap_or_default()).into_owned();
    match line.split(' ').collect::<Vec<_>>().as_slice() {
        // One slash: "//host" would be another host's address.
        ["GET", target, _] if target.starts_with('/') && !target.starts_with("//") => Ok((*target).to_owned()),
        _ => Err(std::io::ErrorKind::InvalidData.into()),
    }
}

async fn respond(socket: &mut TcpStream, status: &str, text: &str) -> std::io::Result<()> {
    let page = format!(
        "<!DOCTYPE html><meta charset=\"utf-8\"><title>e3mail</title><p>{}</p>",
        crate::mime::html::escape_html(text)
    );
    let head = format!(
        "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\n\
         Referrer-Policy: no-referrer\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
        page.len()
    );
    socket.write_all((head + &page).as_bytes()).await?;
    socket.shutdown().await
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex as StdMutex};

    use e3_testsupport::FakeOAuthServer;

    use super::*;

    fn fake(server: &FakeOAuthServer) -> Provider {
        Provider {
            id: "google",
            name: "Fake",
            auth_url: server.auth_url(),
            token_url: server.token_url(),
            scopes: vec!["https://mail.google.com/", "openid", "email"],
            client_id: "test-client".into(),
            client_secret: "test-secret".into(),
            auth_params: vec![("access_type", "offline")],
        }
    }

    fn query(url: &str) -> HashMap<String, String> {
        Url::parse(url).unwrap().query_pairs().into_owned().collect()
    }

    /// What a browser does after the person agrees: load the redirect URI.
    /// Returns the page's status.
    async fn browser_returns(sign_in_url: &str, parameters: &[(&str, &str)]) -> u16 {
        let url = Url::parse_with_params(&query(sign_in_url)["redirect_uri"], parameters).unwrap();
        http().unwrap().get(url).send().await.unwrap().status().as_u16()
    }

    #[tokio::test]
    async fn sign_in() {
        let server = FakeOAuthServer::start().await;
        let sign_in = SignIn::start(fake(&server), "dora@x.test").await.unwrap();
        let url = sign_in.url.clone();
        let q = query(&url);
        assert!(url.starts_with(&server.auth_url()));
        for (name, value) in [
            ("client_id", "test-client"),
            ("response_type", "code"),
            ("code_challenge_method", "S256"),
            ("access_type", "offline"),
            ("login_hint", "dora@x.test"),
            ("scope", "https://mail.google.com/ openid email"),
        ] {
            assert_eq!(q[name], value);
        }
        assert!(q["redirect_uri"].starts_with("http://127.0.0.1:"));

        // An answer with another state is not this sign-in's. It neither gets
        // anywhere nor ends the sign-in, and neither does a silent connection.
        let code = server.approve(&q["code_challenge"], "dora@x.test");
        let finished = tokio::spawn(sign_in.finish("Done & closed"));
        assert_eq!(browser_returns(&url, &[("code", &code), ("state", "forged")]).await, 404);
        assert_eq!(browser_returns(&url, &[("code", &code)]).await, 404);
        assert_eq!(server.exchanges(), 0);

        // The person agrees: the code is exchanged, with the PKCE verifier.
        assert_eq!(browser_returns(&url, &[("code", &code), ("state", &q["state"])]).await, 200);
        let tokens = finished.await.unwrap().unwrap();
        assert_eq!(server.exchanges(), 1);
        assert!(tokens.refresh.unwrap().starts_with("refresh-") && tokens.access.starts_with("access-"));
        assert_eq!(tokens.email.as_deref(), Some("dora@x.test"));
        assert!(tokens.expires > now_ms() + 3_000_000);
    }

    #[tokio::test]
    async fn a_refused_sign_in_says_so() {
        let server = FakeOAuthServer::start().await;
        for parameter in [("error", "access_denied"), ("code", "stolen")] {
            let sign_in = SignIn::start(fake(&server), "").await.unwrap();
            let url = sign_in.url.clone();
            let finished = tokio::spawn(sign_in.finish(""));
            browser_returns(&url, &[parameter, ("state", &query(&url)["state"])]).await;
            assert!(matches!(finished.await.unwrap(), Err(SignInError::Refused(why)) if !why.is_empty()));
        }
    }

    #[tokio::test]
    async fn token_source() {
        let server = FakeOAuthServer::start().await;
        server.add_refresh_token("r1", "dora@x.test");
        let stored = Arc::new(StdMutex::new(String::new()));
        let store = stored.clone();
        let source = TokenSource::new(fake(&server), "r1", move |t| *store.lock().unwrap() = t.to_owned());
        let first = source.access_token(false).await.unwrap();
        assert_eq!(source.access_token(false).await.unwrap(), first); // kept while valid
        assert_eq!(server.refreshes(), 1);
        assert_ne!(source.access_token(true).await.unwrap(), first); // renewed when asked
        assert_eq!(server.refreshes(), 2);

        // Near expiry it renews by itself.
        server.set_expires_in(30);
        source.access_token(true).await.unwrap();
        source.access_token(false).await.unwrap();
        assert_eq!(server.refreshes(), 4);

        // Rotation is reported, and the new one used from then on.
        server.set_rotate(true);
        assert_eq!(*stored.lock().unwrap(), "");
        source.access_token(true).await.unwrap();
        let rotated = stored.lock().unwrap().clone();
        assert!(rotated.starts_with("refresh-"));
        source.access_token(true).await.unwrap();
        assert_eq!(server.refreshes(), 6);

        // Revoked: the person must sign in again.
        server.revoke(&stored.lock().unwrap());
        assert!(matches!(source.access_token(true).await, Err(Error::Auth(why)) if why == "invalid_grant"));

        // Unreachable is another matter: the sign-in may still be good.
        let mut gone = fake(&server);
        drop(server);
        gone.token_url = "http://127.0.0.1:1/token".into();
        let source = TokenSource::new(gone, "r1", |_| ());
        assert!(matches!(source.access_token(false).await, Err(Error::Http(_))));
    }

    #[test]
    fn providers() {
        assert_eq!(id_for_domain("gmail.com"), Some("google"));
        assert_eq!(id_for_domain("Outlook.com"), Some("microsoft"));
        assert_eq!(id_for_domain("hotmail.co.uk"), Some("microsoft"));
        assert_eq!(id_for_domain("posteo.de"), None);
        assert_eq!(id_for_issuer("accounts.google.com"), Some("google"));
        assert_eq!(id_for_issuer("login.microsoftonline.com"), Some("microsoft"));
        assert_eq!(describe("google", |n| n.to_owned()).unwrap().client_id, "E3MAIL_OAUTH_GOOGLE_ID");
        assert!(known("google").is_some() && known("other").is_none());
        // Without a client ID a provider is offered nowhere.
        assert_eq!(provider("google").is_some(), !client_value("E3MAIL_OAUTH_GOOGLE_ID").is_empty());
    }

    #[test]
    fn id_token() {
        let jwt = |json: &str| format!("e30.{}.sig", base64::engine::general_purpose::URL_SAFE.encode(json));
        assert_eq!(email_from_id_token(&jwt(r#"{"email":"a@b.test"}"#)).as_deref(), Some("a@b.test"));
        assert_eq!(email_from_id_token(&jwt(r#"{"preferred_username":"c@d.test"}"#)).as_deref(), Some("c@d.test"));
        assert_eq!(email_from_id_token(&jwt(r#"{"preferred_username":"not an address"}"#)), None);
        assert_eq!(email_from_id_token("garbage"), None);
    }
}
