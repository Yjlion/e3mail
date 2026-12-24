// SPDX-License-Identifier: MPL-2.0
use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};

use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;
use tokio::sync::mpsc::{UnboundedSender, unbounded_channel};
use tokio::task::JoinSet;

use crate::{b64, unb64};

/// What was handed over by SMTP.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Envelope {
    pub from: String,
    pub rcpts: Vec<String>,
    pub data: Vec<u8>,
}

/// How the server behaves, so client fallbacks get exercised.
#[derive(Debug, Clone)]
pub struct Switches {
    pub imap_idle: bool,
    pub imap_uid_plus: bool,
    pub imap_auth_plain: bool,
    pub pop3_sasl_plain: bool,
    /// OAuth sign-in, accepting the token set for a user with `set_token`.
    pub oauth: bool,
    /// Offers OAUTHBEARER, and not XOAUTH2.
    pub oauth_bearer_only: bool,
    pub uid_validity: u32,
    /// Reads every command and answers none: a server that has hung.
    pub stalled: bool,
}

impl Default for Switches {
    fn default() -> Self {
        Switches {
            imap_idle: true,
            imap_uid_plus: true,
            imap_auth_plain: true,
            pop3_sasl_plain: false,
            oauth: false,
            oauth_bearer_only: false,
            uid_validity: 777,
            stalled: false,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct Counts {
    pub oauth_refused: u32,
    pub expunge: u32,
    pub fetch: u32,
    pub search: u32,
}

struct Stored {
    uid: u32,
    data: Vec<u8>,
    deleted: bool,
}

#[derive(Default)]
struct User {
    password: String,
    token: Option<String>,
    messages: Vec<Stored>,
    last_uid: u32,
    /// Connections in IDLE, told of new mail.
    idlers: Vec<UnboundedSender<Vec<u8>>>,
}

impl User {
    fn present(&self) -> impl Iterator<Item = &Stored> {
        self.messages.iter().filter(|m| !m.deleted)
    }
}

#[derive(Default)]
struct State {
    switches: Switches,
    counts: Counts,
    users: HashMap<String, User>,
    envelopes: Vec<Envelope>,
}

impl State {
    fn deliver(&mut self, addr: &str, raw: &[u8]) {
        let Some(user) = self.users.get_mut(&addr.to_lowercase()) else { return };
        user.last_uid += 1;
        user.messages.push(Stored { uid: user.last_uid, data: raw.to_vec(), deleted: false });
        let exists = format!("* {} EXISTS\r\n", user.present().count());
        user.idlers.retain(|i| i.send(exists.clone().into_bytes()).is_ok());
    }

    fn check_password(&self, user: &str, password: &str) -> Option<String> {
        let user = user.to_lowercase();
        (self.users.get(&user)?.password == password).then_some(user)
    }

    /// The user signed in by a SASL PLAIN response.
    fn check_plain(&self, response: &[u8]) -> Option<String> {
        let raw = String::from_utf8(unb64(response)).ok()?;
        let parts: Vec<&str> = raw.split('\0').collect();
        let &[_, user, password] = parts.as_slice() else { return None };
        self.check_password(user, password)
    }

    /// XOAUTH2 ("user=…^Aauth=Bearer …^A^A") or OAUTHBEARER
    /// ("n,a=…,^A…^Aauth=Bearer …^A^A").
    fn check_oauth(&mut self, response: &[u8]) -> Option<String> {
        let raw = String::from_utf8(unb64(response)).ok()?;
        let (mut user, mut token) = (String::new(), None);
        for part in raw.split('\x01') {
            if let Some(u) = part.strip_prefix("user=") {
                user = u.to_lowercase();
            } else if let Some(u) = part.strip_prefix("n,a=") {
                user = u.trim_end_matches(',').to_lowercase();
            } else if let Some(t) = part.strip_prefix("auth=Bearer ") {
                token = Some(t.to_owned());
            }
        }
        let offered = raw.starts_with("n,") || !self.switches.oauth_bearer_only;
        let ok = offered && token.is_some() && self.users.get(&user).is_some_and(|u| u.token == token);
        self.counts.oauth_refused += u32::from(!ok);
        ok.then_some(user)
    }
}

fn oauth_challenge() -> String {
    b64(r#"{"status":"401","schemes":"bearer","scope":"https://mail.google.com/"}"#)
}

/// A mail system: SMTP delivers into per-user mailboxes, which IMAP and POP3
/// then serve. Plain TCP.
pub struct FakeMailServer {
    state: Arc<Mutex<State>>,
    pub smtp_port: u16,
    pub imap_port: u16,
    pub pop3_port: u16,
    _tasks: JoinSet<()>,
}

/// What to send back for a line, and whether to hang up after it.
enum Answer {
    Send(Vec<u8>),
    Bye(Vec<u8>),
}

fn send(s: impl Into<Vec<u8>>) -> Answer {
    Answer::Send(s.into())
}

trait Session: Send + 'static {
    const GREETING: &str;
    fn new(push: UnboundedSender<Vec<u8>>) -> Self;
    fn line(&mut self, state: &mut State, line: &[u8]) -> Answer;
}

async fn serve<S: Session>(tasks: &mut JoinSet<()>, state: &Arc<Mutex<State>>) -> u16 {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.expect("listen on localhost");
    let port = listener.local_addr().expect("a bound address").port();
    let state = state.clone();
    tasks.spawn(async move {
        let mut connections = JoinSet::new();
        while let Ok((socket, _)) = listener.accept().await {
            let state = state.clone();
            connections.spawn(async move {
                let (reader, mut writer) = socket.into_split();
                let (push, mut pushed) = unbounded_channel();
                let mut session = S::new(push);
                let mut lines = BufReader::new(reader).split(b'\n');
                let _ = writer.write_all(S::GREETING.as_bytes()).await;
                loop {
                    let (out, bye) = tokio::select! {
                        line = lines.next_segment() => {
                            let Ok(Some(line)) = line else { return };
                            let mut state = state.lock().expect("not poisoned");
                            if state.switches.stalled {
                                continue;
                            }
                            match session.line(&mut state, line.strip_suffix(b"\r").unwrap_or(&line)) {
                                Answer::Send(out) => (out, false),
                                Answer::Bye(out) => (out, true),
                            }
                        }
                        Some(out) = pushed.recv() => (out, false),
                    };
                    if writer.write_all(&out).await.is_err() || bye {
                        return;
                    }
                }
            });
        }
    });
    port
}

impl FakeMailServer {
    pub async fn start() -> Self {
        let state = Arc::default();
        let mut tasks = JoinSet::new();
        let smtp_port = serve::<Smtp>(&mut tasks, &state).await;
        let imap_port = serve::<Imap>(&mut tasks, &state).await;
        let pop3_port = serve::<Pop3>(&mut tasks, &state).await;
        FakeMailServer { state, smtp_port, imap_port, pop3_port, _tasks: tasks }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().expect("not poisoned")
    }

    pub fn switch(&self, change: impl FnOnce(&mut Switches)) {
        change(&mut self.state().switches);
    }

    pub fn counts(&self) -> Counts {
        self.state().counts.clone()
    }

    pub fn add_user(&self, addr: &str, password: &str) {
        self.state().users.entry(addr.to_lowercase()).or_default().password = password.to_owned();
    }

    pub fn set_token(&self, addr: &str, token: &str) {
        self.state().users.entry(addr.to_lowercase()).or_default().token = Some(token.to_owned());
    }

    pub fn deliver(&self, addr: &str, raw: &[u8]) {
        self.state().deliver(addr, raw);
    }

    pub fn mailbox(&self, addr: &str) -> Vec<Vec<u8>> {
        let state = self.state();
        let user = state.users.get(&addr.to_lowercase());
        user.map(|u| u.present().map(|m| m.data.clone()).collect()).unwrap_or_default()
    }

    pub fn envelopes(&self) -> Vec<Envelope> {
        self.state().envelopes.clone()
    }
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

/// Splits at spaces outside quotes, and takes the quotes off.
fn arguments(line: &str) -> Vec<String> {
    let mut out = vec![String::new()];
    let mut quoted = false;
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        let last = out.last_mut().expect("never empty");
        match c {
            '\\' if quoted => last.extend(chars.next()),
            '"' => quoted = !quoted,
            ' ' if !quoted => out.push(String::new()),
            c => last.push(c),
        }
    }
    out
}

struct Imap {
    push: UnboundedSender<Vec<u8>>,
    user: String,
    /// The tag of an AUTHENTICATE waiting for its response, and whether it
    /// is an OAuth one.
    authenticating: Option<(String, bool)>,
    /// A challenge was sent; the client's answer ends the exchange.
    failing: Option<String>,
    idling: Option<String>,
    /// The last UID the client can know of.
    seen: u32,
}

impl Imap {
    fn sign_in(&mut self, state: &mut State, tag: &str, response: &[u8], oauth: bool) -> Answer {
        let user = if oauth { state.check_oauth(response) } else { state.check_plain(response) };
        match user {
            Some(user) => {
                self.user = user;
                send(format!("{tag} OK logged in\r\n"))
            }
            None if oauth => {
                self.failing = Some(tag.to_owned());
                send(format!("+ {}\r\n", oauth_challenge()))
            }
            None => send(format!("{tag} NO bad credentials\r\n")),
        }
    }
}

impl Session for Imap {
    // Without capabilities, so the client must ask.
    const GREETING: &str = "* OK fake IMAP ready\r\n";

    fn new(push: UnboundedSender<Vec<u8>>) -> Self {
        Imap { push, user: String::new(), authenticating: None, failing: None, idling: None, seen: 0 }
    }

    fn line(&mut self, state: &mut State, line: &[u8]) -> Answer {
        if let Some(tag) = &self.idling {
            if !line.eq_ignore_ascii_case(b"DONE") {
                return send("");
            }
            let answer = send(format!("{tag} OK IDLE done\r\n"));
            self.idling = None;
            if let Some(user) = state.users.get_mut(&self.user) {
                user.idlers.retain(|i| !i.same_channel(&self.push));
            }
            return answer;
        }
        if let Some(tag) = self.failing.take() {
            return send(format!("{tag} NO [AUTHENTICATIONFAILED] invalid credentials\r\n"));
        }
        if let Some((tag, oauth)) = self.authenticating.take() {
            return self.sign_in(state, &tag, line, oauth);
        }
        let mut args = arguments(&text(line)).into_iter();
        let (Some(tag), Some(command)) = (args.next(), args.next()) else { return send("") };
        let mut command = command.to_uppercase();
        if command == "UID" {
            command = format!("UID {}", args.next().unwrap_or_default().to_uppercase());
        }
        let args: Vec<String> = args.collect();
        let arg = |i: usize| args.get(i).map(String::as_str).unwrap_or_default();
        let done = |before: String| send(format!("{before}{tag} OK done\r\n"));
        let s = state.switches.clone();
        match command.as_str() {
            "CAPABILITY" => {
                let mut caps = "* CAPABILITY IMAP4rev1".to_owned();
                for (on, cap) in [
                    (s.imap_auth_plain, " AUTH=PLAIN SASL-IR"),
                    (s.oauth && !s.oauth_bearer_only, " AUTH=XOAUTH2"),
                    (s.oauth, " AUTH=OAUTHBEARER"),
                    (s.imap_idle, " IDLE"),
                    (s.imap_uid_plus, " UIDPLUS"),
                ] {
                    if on {
                        caps.push_str(cap);
                    }
                }
                return done(caps + "\r\n");
            }
            "LOGIN" => {
                return match state.check_password(arg(0), arg(1)) {
                    Some(user) => {
                        self.user = user;
                        send(format!("{tag} OK logged in\r\n"))
                    }
                    None => send(format!("{tag} NO [AUTHENTICATIONFAILED] bad credentials\r\n")),
                };
            }
            "AUTHENTICATE" => {
                let oauth = s.oauth && ["XOAUTH2", "OAUTHBEARER"].contains(&arg(0));
                if args.len() > 1 {
                    return self.sign_in(state, &tag, arg(1).as_bytes(), oauth);
                }
                self.authenticating = Some((tag, oauth));
                return send("+ \r\n");
            }
            "LOGOUT" => return Answer::Bye(format!("* BYE\r\n{tag} OK bye\r\n").into_bytes()),
            _ => {}
        }
        let Some(user) = state.users.get_mut(&self.user) else {
            return send(format!("{tag} BAD not logged in\r\n"));
        };
        match command.as_str() {
            "SELECT" => {
                self.seen = user.last_uid;
                let (exists, next) = (user.present().count(), user.last_uid + 1);
                send(format!(
                    "* {exists} EXISTS\r\n* OK [UIDVALIDITY {}] ok\r\n* OK [UIDNEXT {next}] ok\r\n\
                     {tag} OK [READ-WRITE] selected\r\n",
                    s.uid_validity
                ))
            }
            "UID SEARCH" => {
                state.counts.search += 1;
                // ALL, or UID a:b where b may be "*". As RFC 3501 says, "a:*"
                // also matches the last message when a is above every UID.
                let last = user.present().map(|m| m.uid).max().unwrap_or(0);
                let (mut lo, mut hi) = (1, u32::MAX);
                if arg(0).eq_ignore_ascii_case("UID") {
                    let (a, b) = arg(1).split_once(':').unwrap_or((arg(1), arg(1)));
                    lo = a.parse().unwrap_or(1);
                    match b {
                        "*" => lo = lo.min(last),
                        b => hi = b.parse().unwrap_or(0),
                    }
                }
                let found: String =
                    user.present().filter(|m| (lo..=hi).contains(&m.uid)).map(|m| format!(" {}", m.uid)).collect();
                done(format!("* SEARCH{found}\r\n"))
            }
            "UID FETCH" => {
                state.counts.fetch += 1;
                let mut out = Vec::new();
                for (i, m) in user.present().enumerate() {
                    if arg(0).parse() == Ok(m.uid) {
                        let head = format!("* {} FETCH (UID {} BODY[] {{{}}}\r\n", i + 1, m.uid, m.data.len());
                        out.extend_from_slice(head.as_bytes());
                        out.extend_from_slice(&m.data);
                        out.extend_from_slice(b")\r\n");
                    }
                }
                out.extend_from_slice(format!("{tag} OK done\r\n").as_bytes());
                send(out)
            }
            "UID STORE" => {
                let uids: Vec<u32> = arg(0).split(',').filter_map(|u| u.parse().ok()).collect();
                user.messages.iter_mut().filter(|m| uids.contains(&m.uid)).for_each(|m| m.deleted = true);
                done(String::new())
            }
            "UID EXPUNGE" | "EXPUNGE" => {
                state.counts.expunge += 1;
                done(String::new())
            }
            "IDLE" => {
                let mut out = "+ idling\r\n".to_owned();
                // Mail that arrived since the client last heard of the
                // mailbox is announced, as a real server would.
                if user.last_uid > self.seen {
                    out.push_str(&format!("* {} EXISTS\r\n", user.present().count()));
                    self.seen = user.last_uid;
                }
                user.idlers.push(self.push.clone());
                self.idling = Some(tag);
                send(out)
            }
            "NOOP" => {
                let new = user.last_uid > self.seen;
                self.seen = user.last_uid;
                done(if new { format!("* {} EXISTS\r\n", user.present().count()) } else { String::new() })
            }
            _ => send(format!("{tag} BAD unknown\r\n")),
        }
    }
}

#[derive(Default)]
struct Pop3 {
    failing: bool,
    user: String,
    pending_user: String,
    marked: Vec<usize>,
}

impl Session for Pop3 {
    const GREETING: &str = "+OK fake POP3\r\n";

    fn new(_: UnboundedSender<Vec<u8>>) -> Self {
        Self::default()
    }

    fn line(&mut self, state: &mut State, line: &[u8]) -> Answer {
        if std::mem::take(&mut self.failing) {
            return send("-ERR [AUTH] invalid credentials\r\n");
        }
        let line = text(line);
        let (command, rest) = line.split_once(' ').unwrap_or((&line, ""));
        let s = state.switches.clone();
        let signed_in = match command.to_uppercase().as_str() {
            "CAPA" => {
                let mut sasl = String::new();
                for (on, mechanism) in [
                    (s.pop3_sasl_plain, " PLAIN"),
                    (s.oauth && !s.oauth_bearer_only, " XOAUTH2"),
                    (s.oauth, " OAUTHBEARER"),
                ] {
                    if on {
                        sasl.push_str(mechanism);
                    }
                }
                let sasl = if sasl.is_empty() { sasl } else { format!("SASL{sasl}\r\n") };
                return send(format!("+OK\r\nUIDL\r\nUSER\r\n{sasl}.\r\n"));
            }
            "USER" => {
                self.pending_user = rest.to_owned();
                return send("+OK\r\n");
            }
            "PASS" => Some(state.check_password(&self.pending_user, rest)),
            "AUTH" => {
                let (mechanism, response) = rest.split_once(' ').unwrap_or((rest, ""));
                if s.oauth && ["XOAUTH2", "OAUTHBEARER"].contains(&mechanism) {
                    let user = state.check_oauth(response.as_bytes());
                    if user.is_none() {
                        self.failing = true;
                        return send(format!("+ {}\r\n", oauth_challenge()));
                    }
                    Some(user)
                } else {
                    Some(state.check_plain(response.as_bytes()))
                }
            }
            _ => None,
        };
        if let Some(result) = signed_in {
            let Some(user) = result else { return send("-ERR bad credentials\r\n") };
            self.user = user;
            return send("+OK logged in\r\n");
        }
        let Some(user) = state.users.get_mut(&self.user) else { return send("-ERR not logged in\r\n") };
        let number: usize = rest.parse().unwrap_or(0);
        match command.to_uppercase().as_str() {
            "UIDL" => {
                let list: String =
                    user.present().enumerate().map(|(i, m)| format!("{} uid-{}\r\n", i + 1, m.uid)).collect();
                send(format!("+OK\r\n{list}.\r\n"))
            }
            "RETR" => {
                let Some(message) = number.checked_sub(1).and_then(|n| user.present().nth(n)) else {
                    return send("-ERR no such message\r\n");
                };
                let mut out = b"+OK\r\n".to_vec();
                let data = message.data.strip_suffix(b"\n").unwrap_or(&message.data);
                for l in data.split(|&c| c == b'\n') {
                    let l = l.strip_suffix(b"\r").unwrap_or(l);
                    if l.starts_with(b".") {
                        out.push(b'.');
                    }
                    out.extend_from_slice(l);
                    out.extend_from_slice(b"\r\n");
                }
                out.extend_from_slice(b".\r\n");
                send(out)
            }
            "DELE" => {
                self.marked.push(number);
                send("+OK\r\n")
            }
            "QUIT" => {
                let mut present = user.messages.iter_mut().filter(|m| !m.deleted).collect::<Vec<_>>();
                for n in &self.marked {
                    if let Some(m) = n.checked_sub(1).and_then(|n| present.get_mut(n)) {
                        m.deleted = true;
                    }
                }
                Answer::Bye(b"+OK bye\r\n".to_vec())
            }
            _ => send("-ERR unknown\r\n"),
        }
    }
}

#[derive(Default)]
struct Smtp {
    failing: bool,
    authed: bool,
    /// The message so far, while in DATA.
    data: Option<Vec<u8>>,
    from: String,
    rcpts: Vec<String>,
}

impl Session for Smtp {
    const GREETING: &str = "220 fake ESMTP\r\n";

    fn new(_: UnboundedSender<Vec<u8>>) -> Self {
        Self::default()
    }

    fn line(&mut self, state: &mut State, line: &[u8]) -> Answer {
        if let Some(data) = &mut self.data {
            if line != b"." {
                data.extend_from_slice(line.strip_prefix(b".").unwrap_or(line));
                data.extend_from_slice(b"\r\n");
                return send("");
            }
            let data = self.data.take().unwrap_or_default();
            let rcpts = std::mem::take(&mut self.rcpts);
            for r in &rcpts {
                state.deliver(r, &data);
            }
            state.envelopes.push(Envelope { from: self.from.clone(), rcpts, data });
            return send("250 queued\r\n");
        }
        if std::mem::take(&mut self.failing) {
            return send("535 5.7.8 invalid credentials\r\n");
        }
        let line = text(line);
        let upper = line.to_uppercase();
        let path = |rest: &str| rest.split(' ').next().unwrap_or_default().trim_matches(['<', '>']).to_owned();
        let s = &state.switches;
        if upper.starts_with("EHLO") || upper.starts_with("HELO") {
            let oauth = match (s.oauth, s.oauth_bearer_only) {
                (false, _) => "",
                (true, true) => " OAUTHBEARER",
                (true, false) => " XOAUTH2 OAUTHBEARER",
            };
            send(format!("250-fake\r\n250-AUTH PLAIN LOGIN{oauth}\r\n250 8BITMIME\r\n"))
        } else if s.oauth && (upper.starts_with("AUTH XOAUTH2 ") || upper.starts_with("AUTH OAUTHBEARER ")) {
            let response = line.rsplit(' ').next().unwrap_or_default();
            self.authed = state.check_oauth(response.as_bytes()).is_some();
            self.failing = !self.authed;
            send(if self.authed { "235 ok\r\n".into() } else { format!("334 {}\r\n", oauth_challenge()) })
        } else if upper.starts_with("AUTH PLAIN ") {
            self.authed = state.check_plain(&line.as_bytes()[11..]).is_some();
            send(if self.authed { "235 ok\r\n" } else { "535 bad credentials\r\n" })
        } else if upper.starts_with("MAIL FROM:") {
            if !self.authed {
                return send("530 authenticate first\r\n");
            }
            self.from = path(&line[10..]);
            send("250 ok\r\n")
        } else if upper.starts_with("RCPT TO:") {
            let rcpt = path(&line[8..]);
            if rcpt.starts_with("reject") {
                return send("550 no such user\r\n");
            }
            self.rcpts.push(rcpt);
            send("250 ok\r\n")
        } else if upper == "DATA" {
            self.data = Some(Vec::new());
            send("354 go ahead\r\n")
        } else if upper == "RSET" {
            self.rcpts.clear();
            send("250 ok\r\n")
        } else if upper == "QUIT" {
            Answer::Bye(b"221 bye\r\n".to_vec())
        } else {
            send("502 unknown\r\n")
        }
    }
}
