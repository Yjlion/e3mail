// SPDX-License-Identifier: MPL-2.0
//! Finds server settings for an address (ADR 0015). In order of trust: the
//! provider's own autoconfig file, Thunderbird's ISPDB, Microsoft
//! Autodiscover, DNS SRV records (RFC 6186, RFC 8314), ISPDB for the domain's
//! MX host, and last the usual host names. All are asked at once; the first
//! in that order with both an incoming and an outgoing server wins.
//!
//! What is found is a suggestion, which the setup form shows and the person
//! can change. Nothing here connects to a mail server, sends a password, or
//! suggests a connection in the clear.

use std::future::poll_fn;
use std::pin::Pin;
use std::task::Poll;
use std::time::Duration;

use roxmltree::{Document, Node};
use url::Url;

use super::Incoming;
use crate::net::Security;

const DEADLINE: Duration = Duration::from_secs(10);
const ISPDB: &str = "autoconfig.thunderbird.net";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    Provider,
    Ispdb,
    Autodiscover,
    Srv,
    Mx,
    Guess,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Place {
    pub host: String,
    pub port: u16,
    pub security: Security,
    pub user: String,
    /// It takes OAuth 2.
    pub oauth: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Found {
    /// IMAP before POP3.
    pub incoming: Vec<(Incoming, Place)>,
    pub smtp: Option<Place>,
    pub source: Option<Source>,
    /// Hosts outside the address's domain, known only from unauthenticated
    /// DNS: to be shown before connecting to them (RFC 6186 §6).
    pub needs_review: bool,
    /// Who signs in for these servers, if they take OAuth 2 (ADR 0019).
    pub oauth_issuer: Option<String>,
}

impl Found {
    fn is_complete(&self) -> bool {
        !self.incoming.is_empty() && self.smtp.is_some()
    }

    /// Adds a server, unless it is in the clear or there is one for SMTP.
    fn take(&mut self, protocol: &str, place: Place) {
        if place.host.is_empty() || place.port == 0 || place.security == Security::Plain {
            return;
        }
        match protocol {
            "smtp" => drop(self.smtp.get_or_insert(place)),
            "imap" => self.incoming.push((Incoming::Imap, place)),
            "pop3" => self.incoming.push((Incoming::Pop3, place)),
            _ => {}
        }
    }

    fn sorted(mut self) -> Self {
        self.incoming.sort_by_key(|(p, _)| *p == Incoming::Pop3);
        self
    }

    /// For what DNS alone vouches for.
    fn reviewed(mut self, domain: &str) -> Self {
        let mut hosts = self.incoming.iter().map(|(_, p)| p).chain(&self.smtp).map(|p| p.host.to_lowercase());
        self.needs_review = hosts.any(|h| !in_domain(&h, domain));
        self
    }
}

/// An SRV record, or an MX record with its preference as the priority.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Record {
    target: String,
    port: u16,
    priority: u16,
    weight: u16,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Srv,
    Mx,
}

/// The network, for tests to stand in for.
trait Ask: Sync {
    /// The body of a successful answer. With `post`, a POST of that XML.
    fn fetch(&self, url: Url, post: Option<String>) -> impl Future<Output = Option<String>> + Send;
    /// Empty if there are none, or on any error.
    fn resolve(&self, kind: Kind, name: String) -> impl Future<Output = Vec<Record>> + Send;
}

/// Settings for `addr`. At worst a guess, after ten seconds. Nothing if it is
/// no address.
pub async fn lookup(addr: &str) -> Found {
    lookup_with(&Internet, addr.trim(), DEADLINE).await
}

async fn lookup_with(net: &impl Ask, addr: &str, deadline: Duration) -> Found {
    let domain = domain_of(addr);
    if https(&domain, "").is_none() {
        return Found::default();
    }
    let sources: Vec<Asking<'_>> = vec![
        Box::pin(provider(net, addr, &domain)),
        Box::pin(async { ispdb(net, &domain, addr).await.from(Source::Ispdb) }),
        Box::pin(autodiscover(net, addr, &domain)),
        Box::pin(srv(net, addr, &domain)),
        Box::pin(mx(net, addr, &domain)),
    ];
    first_complete(sources, deadline).await.unwrap_or_else(|| guess(addr, &domain))
}

type Asking<'a> = Pin<Box<dyn Future<Output = Found> + Send + 'a>>;

/// Asks all at once. The first in their order that is complete, waiting for
/// those before it until the deadline.
async fn first_complete(asked: Vec<Asking<'_>>, deadline: Duration) -> Option<Found> {
    enum Slot<'a> {
        Asking(Asking<'a>),
        Said(Found),
    }
    let mut slots: Vec<_> = asked.into_iter().map(Slot::Asking).collect();
    let mut late = std::pin::pin!(tokio::time::sleep(deadline));
    poll_fn(|cx| {
        let late = late.as_mut().poll(cx).is_ready();
        for slot in &mut slots {
            if let Slot::Asking(f) = slot
                && let Poll::Ready(found) = f.as_mut().poll(cx)
            {
                *slot = Slot::Said(found);
            }
        }
        for slot in &mut slots {
            match slot {
                Slot::Said(found) if found.is_complete() => return Poll::Ready(Some(std::mem::take(found))),
                Slot::Asking(_) if !late => return Poll::Pending,
                _ => {}
            }
        }
        Poll::Ready(None)
    })
    .await
}

impl Found {
    fn from(mut self, source: Source) -> Self {
        self.source = Some(source);
        self
    }
}

fn domain_of(addr: &str) -> String {
    addr.rsplit_once('@').map(|(_, d)| d.to_lowercase()).unwrap_or_default()
}

fn in_domain(host: &str, domain: &str) -> bool {
    host == domain || host.strip_suffix(domain).is_some_and(|h| h.ends_with('.'))
}

/// None if `host` is not just a host name.
fn https(host: &str, path: &str) -> Option<Url> {
    let bad = host.is_empty() || host.contains(|c: char| "/\\?#@:%".contains(c) || c.is_whitespace() || c.is_control());
    if bad { None } else { Url::parse(&format!("https://{host}{path}")).ok() }
}

async fn ask_all(
    net: &impl Ask,
    urls: impl IntoIterator<Item = Option<Url>>,
    parse: impl Fn(&str) -> Found + Copy + Send + Sync,
) -> Found {
    let asked = urls.into_iter().flatten().map(|url| -> Asking<'_> {
        Box::pin(async move { net.fetch(url, None).await.map(|xml| parse(&xml)).unwrap_or_default() })
    });
    first_complete(asked.collect(), DEADLINE).await.unwrap_or_default()
}

async fn provider(net: &impl Ask, addr: &str, domain: &str) -> Found {
    let mut own = https(&format!("autoconfig.{domain}"), "/mail/config-v1.1.xml");
    if let Some(url) = &mut own {
        url.query_pairs_mut().append_pair("emailaddress", addr);
    }
    let well_known = https(domain, "/.well-known/autoconfig/mail/config-v1.1.xml");
    ask_all(net, [own, well_known], |xml| parse_autoconfig(xml, addr)).await.from(Source::Provider)
}

/// Only the domain is told, not the address.
async fn ispdb(net: &impl Ask, domain: &str, addr: &str) -> Found {
    // An MX host's domain is whatever DNS said.
    let url = https(domain, "").and_then(|_| https(ISPDB, &format!("/v1.1/{domain}")));
    ask_all(net, [url], |xml| parse_autoconfig(xml, addr)).await
}

async fn srv(net: &impl Ask, addr: &str, domain: &str) -> Found {
    let ask = |service: &'static str| net.resolve(Kind::Srv, format!("{service}._tcp.{domain}"));
    let (imaps, imap, pop3s, pop3, submissions, submission) = tokio::join!(
        ask("_imaps"),
        ask("_imap"),
        ask("_pop3s"),
        ask("_pop3"),
        ask("_submissions"),
        ask("_submission"),
    );
    from_srv([("imap", imaps, imap), ("pop3", pop3s, pop3), ("smtp", submissions, submission)], addr)
        .reviewed(domain)
        .from(Source::Srv)
}

/// Of each protocol, the records for TLS from the start, which are preferred
/// (RFC 8314 §5.1), and those for STARTTLS.
fn from_srv(services: [(&str, Vec<Record>, Vec<Record>); 3], addr: &str) -> Found {
    let mut found = Found::default();
    for (protocol, tls, starttls) in services {
        let best = best(tls).map(|r| (r, Security::Tls)).or_else(|| best(starttls).map(|r| (r, Security::StartTls)));
        if let Some((r, security)) = best {
            found.take(protocol, Place { host: r.target, port: r.port, security, user: addr.into(), oauth: false });
        }
    }
    found
}

/// Lowest priority, then highest weight. A target of "." means that the
/// service is not offered (RFC 2782).
fn best(records: Vec<Record>) -> Option<Record> {
    let clean = records.into_iter().map(|r| Record { target: host_name(&r.target), ..r });
    clean.filter(|r| !r.target.is_empty()).min_by_key(|r| (r.priority, u16::MAX - r.weight))
}

fn host_name(target: &str) -> String {
    target.trim_end_matches('.').to_lowercase()
}

async fn mx(net: &impl Ask, addr: &str, domain: &str) -> Found {
    let Some(best) = best(net.resolve(Kind::Mx, domain.to_owned()).await) else { return Found::default() };
    // ISPDB was asked about the domain itself already.
    let parents = parent_domains(&best.target).into_iter().filter(|d| !in_domain(domain, d));
    let asked = parents.map(|d| -> Asking<'_> { Box::pin(async move { ispdb(net, &d, addr).await }) }).collect();
    first_complete(asked, DEADLINE).await.unwrap_or_default().reviewed(domain).from(Source::Mx)
}

/// aspmx.l.google.com gives l.google.com, then google.com.
fn parent_domains(host: &str) -> Vec<String> {
    let mut rest = host;
    let mut out = Vec::new();
    while let Some((_, parent)) = rest.split_once('.')
        && parent.contains('.')
    {
        out.push(parent.to_owned());
        rest = parent;
    }
    out
}

fn guess(addr: &str, domain: &str) -> Found {
    let place = |name: &str, port| Place {
        host: format!("{name}.{domain}"),
        port,
        security: Security::Tls,
        user: addr.to_owned(),
        oauth: false,
    };
    Found {
        incoming: vec![(Incoming::Imap, place("imap", 993)), (Incoming::Pop3, place("pop", 995))],
        smtp: Some(place("smtp", 465)),
        source: Some(Source::Guess),
        ..Default::default()
    }
}

fn parse(xml: &str) -> Option<Document<'_>> {
    Document::parse(xml.trim_start_matches('\u{feff}').trim_start())
        .inspect_err(|e| tracing::debug!("not the XML asked for: {e}"))
        .ok()
}

/// The text of a child, by local name. Empty if there is none.
fn child<'a>(n: Node<'a, '_>, name: &str) -> &'a str {
    children(n, name).next().and_then(|c| c.text()).unwrap_or_default().trim()
}

fn children<'a, 'i: 'a>(n: Node<'a, 'i>, name: &str) -> impl Iterator<Item = Node<'a, 'i>> {
    n.children().filter(move |c| c.tag_name().name() == name)
}

fn parse_autoconfig(xml: &str, addr: &str) -> Found {
    let Some(doc) = parse(xml) else { return Found::default() };
    let (local, domain) = addr.rsplit_once('@').unwrap_or((addr, ""));
    let expand =
        |s: &str| s.replace("%EMAILADDRESS%", addr).replace("%EMAILLOCALPART%", local).replace("%EMAILDOMAIN%", domain);
    let mut found = Found::default();
    for n in doc.descendants() {
        match n.tag_name().name() {
            "incomingServer" | "outgoingServer" => {
                let place = Place {
                    host: expand(child(n, "hostname")),
                    port: child(n, "port").parse().unwrap_or(0),
                    security: match child(n, "socketType") {
                        "SSL" => Security::Tls,
                        "STARTTLS" => Security::StartTls,
                        _ => Security::Plain,
                    },
                    user: expand(child(n, "username")),
                    oauth: children(n, "authentication").any(|a| a.text().is_some_and(|t| t.trim() == "OAuth2")),
                };
                found.take(n.attribute("type").unwrap_or_default(), place);
            }
            "issuer" if found.oauth_issuer.is_none() => found.oauth_issuer = n.text().map(|t| t.trim().to_owned()),
            _ => {}
        }
    }
    found.sorted()
}

const AUTODISCOVER: &str = "/autodiscover/autodiscover.xml";

/// The domain's own hosts, then wherever its SRV record points (hosted
/// Exchange). HTTPS only: the step of the protocol that follows a redirect
/// from plain HTTP is left out.
async fn autodiscover(net: &impl Ask, addr: &str, domain: &str) -> Found {
    let hosted = async {
        let records = net.resolve(Kind::Srv, format!("_autodiscover._tcp.{domain}")).await;
        match best(records).filter(|r| r.port == 443) {
            Some(r) => Some(autodiscover_at(net, r.target, addr).await?.reviewed(domain)),
            None => None,
        }
    };
    let asked: Vec<Asking<'_>> = vec![
        Box::pin(async { autodiscover_at(net, format!("autodiscover.{domain}"), addr).await.unwrap_or_default() }),
        Box::pin(async { autodiscover_at(net, domain.to_owned(), addr).await.unwrap_or_default() }),
        // Unauthenticated DNS named this one.
        Box::pin(async { hosted.await.unwrap_or_default() }),
    ];
    first_complete(asked, DEADLINE).await.unwrap_or_default().from(Source::Autodiscover)
}

/// Follows one redirect to another address, no more.
async fn autodiscover_at(net: &impl Ask, host: String, addr: &str) -> Option<Found> {
    let ask = async |host: &str, addr: &str| {
        let xml = net.fetch(https(host, AUTODISCOVER)?, Some(autodiscover_request(addr))).await?;
        Some(parse_autodiscover(&xml, addr))
    };
    match ask(&host, addr).await? {
        (found, Some(to)) if !found.is_complete() && to.contains('@') && !to.eq_ignore_ascii_case(addr) => {
            Some(ask(&format!("autodiscover.{}", domain_of(&to)), &to).await?.0)
        }
        (found, _) => Some(found),
    }
}

fn autodiscover_request(addr: &str) -> String {
    let addr = addr.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;");
    format!(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?>\r\n\
         <Autodiscover xmlns=\"http://schemas.microsoft.com/exchange/autodiscover/outlook/requestschema/2006\">\
         <Request><EMailAddress>{addr}</EMailAddress><AcceptableResponseSchema>\
         http://schemas.microsoft.com/exchange/autodiscover/outlook/responseschema/2006a\
         </AcceptableResponseSchema></Request></Autodiscover>\r\n"
    )
}

/// The servers, or the address to ask about instead.
fn parse_autodiscover(xml: &str, addr: &str) -> (Found, Option<String>) {
    let Some(doc) = parse(xml) else { return Default::default() };
    let mut found = Found::default();
    let mut redirect = None;
    for n in doc.descendants() {
        match n.tag_name().name() {
            "RedirectAddr" => redirect = n.text().map(|t| t.trim().to_owned()),
            // They nest, for Exchange's own use.
            "Protocol" if !n.ancestors().skip(1).any(|a| a.tag_name().name() == "Protocol") => {
                let protocol = Some(child(n, "Type")).filter(|t| !t.is_empty()).or(n.attribute("Type"));
                let protocol = protocol.unwrap_or_default().to_lowercase();
                let port: u16 = child(n, "Port").parse().unwrap_or(0);
                // <Encryption> overrides <SSL>, whose absence means on.
                let security = match child(n, "Encryption").to_lowercase().as_str() {
                    "none" => Security::Plain,
                    "ssl" => Security::Tls,
                    "tls" => Security::StartTls,
                    _ if child(n, "SSL").eq_ignore_ascii_case("off") => Security::Plain,
                    _ if matches!(port, 0 | 993 | 995 | 465) => Security::Tls,
                    _ => Security::StartTls,
                };
                let usual = match (protocol.as_str(), security) {
                    ("imap", Security::Tls) => 993,
                    ("imap", _) => 143,
                    ("pop3", Security::Tls) => 995,
                    ("pop3", _) => 110,
                    (_, Security::Tls) => 465,
                    _ => 587,
                };
                let login = child(n, "LoginName");
                let place = Place {
                    host: child(n, "Server").to_owned(),
                    port: if port == 0 { usual } else { port },
                    security,
                    user: if login.is_empty() { addr } else { login }.to_owned(),
                    oauth: false,
                };
                found.take(&protocol, place);
            }
            _ => {}
        }
    }
    (found.sorted(), redirect)
}

struct Internet;

impl Ask for Internet {
    async fn fetch(&self, url: Url, post: Option<String>) -> Option<String> {
        // Settings are short.
        const LONGEST: usize = 1 << 20;
        let client = crate::net::https(Duration::from_secs(8)).ok()?.https_only(true).build().ok()?;
        let request = match post {
            Some(xml) => client.post(url).header("Content-Type", "text/xml; charset=utf-8").body(xml),
            None => client.get(url),
        };
        // No credentials are ever offered: a server that asks for them has
        // nothing for us.
        let mut answer = request.send().await.ok().filter(|r| r.status() == 200)?;
        let mut body = Vec::new();
        while let Some(chunk) = answer.chunk().await.ok()? {
            body.extend_from_slice(&chunk);
            if body.len() > LONGEST {
                return None;
            }
        }
        String::from_utf8(body).ok()
    }

    #[cfg(not(target_os = "android"))]
    async fn resolve(&self, kind: Kind, name: String) -> Vec<Record> {
        use hickory_resolver::TokioResolver;
        use hickory_resolver::proto::rr::{RData, RecordType};
        let Ok(resolver) = TokioResolver::builder_tokio().and_then(|b| b.build()) else { return Vec::new() };
        let record = match kind {
            Kind::Srv => RecordType::SRV,
            Kind::Mx => RecordType::MX,
        };
        // The dot keeps the machine's search domains out of it.
        let Ok(found) = resolver.lookup(format!("{name}."), record).await else { return Vec::new() };
        let records = found.answers().iter().filter_map(|r| match &r.data {
            RData::SRV(r) => {
                Some(Record { target: r.target.to_utf8(), port: r.port, priority: r.priority, weight: r.weight })
            }
            RData::MX(r) => Some(Record { target: r.exchange.to_utf8(), port: 0, priority: r.preference, weight: 0 }),
            _ => None,
        });
        records.collect()
    }

    // Android does not say which resolver to use other than through the app
    // (phase 9).
    #[cfg(target_os = "android")]
    async fn resolve(&self, _: Kind, _: String) -> Vec<Record> {
        Vec::new()
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::sync::Mutex;
    use std::time::Instant;

    use super::*;

    /// Answers from maps, each after its own delay. Anything else fails at
    /// once. Notes what was asked.
    #[derive(Default)]
    struct Fake {
        http: HashMap<String, (String, u64)>,
        dns: HashMap<String, Vec<Record>>,
        asked: Mutex<Vec<(String, Option<String>)>>,
    }

    impl Ask for Fake {
        async fn fetch(&self, url: Url, post: Option<String>) -> Option<String> {
            self.asked.lock().unwrap().push((url.to_string(), post));
            let (body, delay) = self.http.get(url.as_str())?;
            tokio::time::sleep(Duration::from_millis(*delay)).await;
            Some(body.clone())
        }

        async fn resolve(&self, _: Kind, name: String) -> Vec<Record> {
            self.asked.lock().unwrap().push((name.clone(), None));
            self.dns.get(&name).cloned().unwrap_or_default()
        }
    }

    impl Fake {
        fn page(mut self, url: &str, body: &str, delay: u64) -> Self {
            self.http.insert(url.into(), (body.into(), delay));
            self
        }

        fn records(mut self, name: &str, records: &[(&str, u16, u16, u16)]) -> Self {
            self.dns.insert(name.into(), records.iter().map(record).collect());
            self
        }

        fn srv(self, domain: &str, host: &str) -> Self {
            self.records(&format!("_imaps._tcp.{domain}"), &[(host, 993, 0, 0)])
                .records(&format!("_submissions._tcp.{domain}"), &[(host, 465, 0, 0)])
        }

        async fn ask(&self, addr: &str) -> Found {
            lookup_with(self, addr, Duration::from_secs(5)).await
        }
    }

    fn record(&(target, port, priority, weight): &(&str, u16, u16, u16)) -> Record {
        Record { target: target.into(), port, priority, weight }
    }

    fn autoconfig(imap: &str) -> String {
        format!(
            r#"<?xml version="1.0"?>
<clientConfig version="1.1"><emailProvider id="x.test">
  <incomingServer type="pop3"><hostname>pop.x.test</hostname><port>995</port>
    <socketType>SSL</socketType><username>%EMAILLOCALPART%</username></incomingServer>
  <incomingServer type="imap"><hostname>{imap}</hostname><port>993</port>
    <socketType>SSL</socketType><username>%EMAILADDRESS%</username></incomingServer>
  <incomingServer type="imap"><hostname>plain.x.test</hostname><port>143</port>
    <socketType>plain</socketType><username>%EMAILADDRESS%</username></incomingServer>
  <outgoingServer type="smtp"><hostname>smtp.%EMAILDOMAIN%</hostname><port>587</port>
    <socketType>STARTTLS</socketType><username>%EMAILADDRESS%</username></outgoingServer>
</emailProvider></clientConfig>"#
        )
    }

    fn response(account: &str) -> String {
        format!(
            r#"<?xml version="1.0" encoding="utf-8"?>
<Autodiscover xmlns="http://schemas.microsoft.com/exchange/autodiscover/responseschema/2006">
 <Response xmlns="http://schemas.microsoft.com/exchange/autodiscover/outlook/responseschema/2006a">
  <Account>{account}</Account></Response></Autodiscover>"#
        )
    }

    fn exchange() -> String {
        response(
            "<Action>settings</Action>
   <Protocol><Type>IMAP</Type><Server>outlook.office365.com</Server><Port>993</Port>
     <SSL>on</SSL><LoginName>me@corp.test</LoginName></Protocol>
   <Protocol><Type>POP3</Type><Server>pop.corp.test</Server><Port>110</Port><SSL>off</SSL></Protocol>
   <Protocol><Type>SMTP</Type><Server>smtp.office365.com</Server><Port>587</Port>
     <Encryption>TLS</Encryption></Protocol>
   <Protocol><Type>EXCH</Type><Server>ex.corp.test</Server></Protocol>",
        )
    }

    fn redirect(to: &str) -> String {
        response(&format!("<Action>redirectAddr</Action><RedirectAddr>{to}</RedirectAddr>"))
    }

    fn place(host: &str, port: u16, security: Security, user: &str) -> Place {
        Place { host: host.into(), port, security, user: user.into(), oauth: false }
    }

    const ISPDB_X: &str = "https://autoconfig.thunderbird.net/v1.1/x.test";

    #[test]
    fn reads_autoconfig_files() {
        let found = parse_autoconfig(&autoconfig("imap.x.test"), "me@x.test");
        // IMAP first, and the one in the clear is not offered.
        let imap = place("imap.x.test", 993, Security::Tls, "me@x.test");
        let pop = place("pop.x.test", 995, Security::Tls, "me");
        assert_eq!(found.incoming, [(Incoming::Imap, imap), (Incoming::Pop3, pop)]);
        assert_eq!(found.smtp, Some(place("smtp.x.test", 587, Security::StartTls, "me@x.test")));
        assert_eq!(found.oauth_issuer, None);

        // ISPDB's file for gmail.com, as served.
        let path = format!("{}/../../tests/data/ispdb-gmail.xml", env!("CARGO_MANIFEST_DIR"));
        let found = parse_autoconfig(&std::fs::read_to_string(path).unwrap(), "dora@gmail.com");
        assert_eq!(found.oauth_issuer.as_deref(), Some("accounts.google.com"));
        assert_eq!(found.incoming[0].1.host, "imap.gmail.com");
        assert!(found.incoming[0].1.oauth && found.smtp.unwrap().oauth);

        for bad in ["", "<html>", "<!DOCTYPE a [<!ENTITY b \"c\">]><a>&b;</a>"] {
            assert_eq!(parse_autoconfig(bad, "me@x.test"), Found::default());
        }
    }

    #[test]
    fn reads_autodiscover() {
        let (found, to) = parse_autodiscover(&exchange(), "other@corp.test");
        let imap = place("outlook.office365.com", 993, Security::Tls, "me@corp.test");
        assert_eq!(found.incoming, [(Incoming::Imap, imap)]);
        assert_eq!(found.smtp, Some(place("smtp.office365.com", 587, Security::StartTls, "other@corp.test")));
        assert_eq!(to, None);
        assert_eq!(parse_autodiscover(&redirect("me@corp.test"), "a@b.test").1.unwrap(), "me@corp.test");
        assert!(autodiscover_request("a<b>@c.test").contains("a&lt;b&gt;@c.test"));
    }

    #[test]
    fn reads_srv_records() {
        let all = |r: &[(&str, u16, u16, u16)]| r.iter().map(record).collect::<Vec<_>>();
        let imaps =
            all(&[("backup.x.test.", 993, 20, 0), ("light.x.test.", 993, 10, 1), ("Heavy.x.test.", 993, 10, 9)]);
        let services = [
            ("imap", imaps, all(&[("starttls.x.test", 143, 0, 0)])),
            ("pop3", all(&[(".", 0, 0, 0)]), vec![]),
            ("smtp", vec![], all(&[("smtp.x.test.", 587, 0, 0)])),
        ];
        let found = from_srv(services, "me@x.test");
        assert_eq!(found.incoming, [(Incoming::Imap, place("heavy.x.test", 993, Security::Tls, "me@x.test"))]);
        assert_eq!(found.smtp, Some(place("smtp.x.test", 587, Security::StartTls, "me@x.test")));
        assert_eq!(parent_domains("aspmx.l.google.com"), ["l.google.com", "google.com"]);
        assert!(parent_domains("localhost").is_empty());
    }

    #[tokio::test]
    async fn the_provider_is_believed_first() {
        let own = "https://autoconfig.x.test/mail/config-v1.1.xml?emailaddress=me%40x.test";
        let net = Fake::default()
            .page(own, &autoconfig("own.x.test"), 50)
            .page(ISPDB_X, &autoconfig("ispdb.x.test"), 0)
            .srv("x.test", "srv.x.test");
        let found = net.ask("me@x.test").await;
        assert_eq!(found.source, Some(Source::Provider));
        assert_eq!(found.incoming[0].1.host, "own.x.test");
        assert!(!found.needs_review);
    }

    #[tokio::test]
    async fn what_is_more_trusted_is_waited_for_until_the_deadline() {
        let net = Fake::default()
            .page("https://x.test/.well-known/autoconfig/mail/config-v1.1.xml", "<clientConfig/>", 0)
            .page(ISPDB_X, &autoconfig("ispdb.x.test"), 200)
            .srv("x.test", "srv.x.test");
        assert_eq!(net.ask("me@x.test").await.source, Some(Source::Ispdb));
        let before = Instant::now();
        let found = lookup_with(&net, "me@x.test", Duration::from_millis(50)).await;
        assert_eq!(found.source, Some(Source::Srv));
        assert!(before.elapsed() < Duration::from_millis(190));
    }

    #[tokio::test]
    async fn hosts_elsewhere_named_by_dns_are_shown_first() {
        let found = Fake::default().srv("x.test", "mail.x.test").ask("me@x.test").await;
        assert_eq!((found.source, found.needs_review), (Some(Source::Srv), false));
        for host in ["mail.elsewhere.test", "evilx.test"] {
            let found = Fake::default().srv("x.test", host).ask("me@x.test").await;
            assert_eq!((found.source, found.needs_review), (Some(Source::Srv), true));
        }
    }

    #[tokio::test]
    async fn autodiscover_follows_one_redirect() {
        let at = |host: &str| format!("https://{host}{AUTODISCOVER}");
        let net = Fake::default().page(&at("autodiscover.x.test"), &redirect("me@corp.test"), 0).page(
            &at("autodiscover.corp.test"),
            &exchange(),
            0,
        );
        let found = net.ask("me@x.test").await;
        assert_eq!((found.source, found.needs_review), (Some(Source::Autodiscover), false));
        assert_eq!(found.incoming[0].1.user, "me@corp.test");
        let asked = net.asked.into_inner().unwrap();
        for (host, addr) in [("autodiscover.x.test", "me@x.test"), ("autodiscover.corp.test", "me@corp.test")] {
            let (_, body) = asked.iter().find(|(u, _)| *u == at(host)).unwrap();
            assert!(body.as_ref().unwrap().contains(addr));
        }
        // Not a second one, nor to what is no address.
        for to in ["me@y.test", "me@y.test/z?", "nobody"] {
            let net = Fake::default()
                .page(&at("autodiscover.x.test"), &redirect(to), 0)
                .page(&at("autodiscover.y.test"), &redirect("me@corp.test"), 0)
                .page(&at("autodiscover.corp.test"), &exchange(), 0);
            assert_eq!(net.ask("me@x.test").await.source, Some(Source::Guess));
        }
    }

    #[tokio::test]
    async fn autodiscover_asks_where_dns_says() {
        let net = Fake::default().records("_autodiscover._tcp.x.test", &[("ad.host.test.", 443, 0, 0)]).page(
            "https://ad.host.test/autodiscover/autodiscover.xml",
            &exchange(),
            0,
        );
        let found = net.ask("me@x.test").await;
        assert_eq!((found.source, found.needs_review), (Some(Source::Autodiscover), true));
    }

    #[tokio::test]
    async fn the_mail_exchanger_says_who_hosts_the_domain() {
        let net = Fake::default()
            .records("x.test", &[("mx2.other.test.", 0, 20, 0), ("mx1.mailhost.test.", 0, 10, 0)])
            .page("https://autoconfig.thunderbird.net/v1.1/mailhost.test", &autoconfig("imap.mailhost.test"), 0);
        let found = net.ask("me@x.test").await;
        assert_eq!((found.source, found.needs_review), (Some(Source::Mx), true));
    }

    #[tokio::test]
    async fn a_guess_comes_last() {
        let net = Fake::default();
        let found = net.ask("me@x.test").await;
        assert_eq!(found.source, Some(Source::Guess));
        assert_eq!(found.incoming[0].1.host, "imap.x.test");
        // The address went to its own domain, and ISPDB heard of the domain.
        for (asked, body) in net.asked.into_inner().unwrap() {
            let told = asked.contains("me") || body.is_some();
            let host = Url::parse(&asked).map_or(asked.clone(), |u| u.host_str().unwrap().to_owned());
            assert!(in_domain(&host, "x.test") || (host == ISPDB && !told), "{asked}");
        }
        // What is no address goes nowhere.
        for odd in ["", "me", "me@", "me@x.test/../y", "me@a b", "me@y:80"] {
            let net = Fake::default();
            assert_eq!(net.ask(odd).await, Found::default(), "{odd}");
            assert!(net.asked.into_inner().unwrap().is_empty(), "{odd}");
        }
    }
}
