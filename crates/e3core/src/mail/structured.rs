// SPDX-License-Identifier: MPL-2.0
//! Structured email (ADR 0024, after draft-ietf-sml-structured-email-06 and
//! draft-ietf-sml-trust-01): JSON-LD a message carries about itself, read for
//! a short list of schema.org types and shown as a card. Every value is plain
//! text, nothing is fetched, and only a trusted, signed sender's card offers
//! actions (`actionable`).

use jiff::civil::{Date, DateTime};
use serde_json::{Map, Value};

use super::{Detail, contacts, ical, zones};
use crate::util::text::one_line;
use crate::util::time::{DAY_MS, civil_in, midnight_utc, ms_in};

// Anything larger, deeper or longer is not read at all.
pub const MAX_BYTES: usize = 64 * 1024;
pub const MAX_DEPTH: usize = 12;
pub const MAX_ITEMS: usize = 8;
pub const MAX_TEXT: usize = 200;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Event,
    Flight,
    Train,
    Lodging,
    Parcel,
    Order,
    Invoice,
}

/// What a card is headed with. The app adds the words.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Title {
    /// As the sender named it.
    Named(String),
    Flight {
        number: String,
        route: Option<(String, String)>,
    },
    Route(String, String),
    /// An order or an invoice from someone.
    From(String),
    /// Nothing better than the kind.
    Kind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Label {
    Airline,
    From,
    To,
    Booking,
    Seat,
    Passenger,
    Train,
    Guest,
    Name,
    Carrier,
    TrackingNumber,
    OrderNumber,
    Status,
    Total,
    AmountDue,
    Reference,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Item {
    pub kind: Kind,
    pub title: Title,
    /// In ms. For whole days, midnight in UTC; `end` is then the last day.
    pub start: Option<i64>,
    pub end: Option<i64>,
    pub all_day: bool,
    pub place: String,
    pub fields: Vec<(Label, String)>,
    /// http or https, or empty.
    pub link: String,
}

/// The JSON-LD to keep with a message: well formed and within the limits, or
/// empty.
pub fn accept(json: &[u8]) -> String {
    if json.len() > MAX_BYTES {
        return String::new();
    }
    match serde_json::from_slice::<Value>(json) {
        Ok(v) if (v.is_object() || v.is_array()) && depth(&v) <= MAX_DEPTH => v.to_string(),
        _ => String::new(),
    }
}

/// The parser itself refuses to go deeper than 128.
fn depth(v: &Value) -> usize {
    match v {
        Value::Array(a) => 1 + a.iter().map(depth).max().unwrap_or(0),
        Value::Object(o) => 1 + o.values().map(depth).max().unwrap_or(0),
        _ => 0,
    }
}

/// JSON-LD in `<script type="application/ld+json">` of HTML mail, as senders
/// wrote it before SML.
pub fn from_html(html: &str) -> Option<&str> {
    let html = &html[..html.floor_char_boundary(4 * MAX_BYTES)];
    let lower = html.to_ascii_lowercase();
    let mut at = 0;
    while let Some(open) = lower[at..].find("<script").map(|i| at + i) {
        let body = open + lower[open..].find('>')? + 1;
        let end = body + lower[body..].find("</script")?;
        let tag: String = lower[open..body].chars().filter(|c| !c.is_whitespace()).collect();
        if ["", "\"", "'"].iter().any(|q| tag.contains(&format!("type={q}application/ld+json"))) {
            return Some(html[body..end].trim());
        }
        at = end;
    }
    None
}

/// The items recognised, in order. Other types are left out.
pub fn parse(json: &str) -> Vec<Item> {
    if json.len() > MAX_BYTES {
        return Vec::new();
    }
    let nodes = match serde_json::from_str(json) {
        Ok(Value::Array(nodes)) => nodes,
        // A @graph holds the nodes of one document.
        Ok(Value::Object(mut o)) => match o.remove("@graph") {
            Some(Value::Array(nodes)) => nodes,
            _ => vec![Value::Object(o)],
        },
        _ => return Vec::new(),
    };
    nodes.iter().filter_map(|n| item(n.into())).take(MAX_ITEMS).collect()
}

/// May the person act on these: open their link, take them into the calendar?
/// Only when the message is signed by its sender, and they are trusted.
pub fn actionable(conn: &rusqlite::Connection, m: &Detail) -> super::Result<bool> {
    Ok(m.is_settled() && m.signed_by_sender && contacts::is_trusted(conn, &m.from.addr)?)
}

impl Item {
    /// An iCalendar event for an item that has a start.
    pub fn to_event(&self, uid: &str, summary: String, description: String) -> Option<ical::Event> {
        let start = self.start?;
        // schema.org's end is the last moment or day; iCalendar's is
        // exclusive, so an all-day end gains the day after it.
        let end = match (self.end, self.all_day) {
            (Some(end), true) => end + DAY_MS,
            (Some(end), false) => end,
            (None, true) => start + DAY_MS,
            (None, false) => start + 3_600_000,
        };
        Some(ical::Event {
            uid: uid.to_owned(),
            summary,
            description,
            location: self.place.clone(),
            url: self.link.clone(),
            start,
            end,
            all_day: self.all_day,
            ..Default::default()
        })
    }
}

fn clean(s: &str) -> String {
    one_line(s, MAX_TEXT)
}

/// "http://schema.org/Event" and "schema:Event" name the same thing.
fn local_name(s: &str) -> &str {
    s.rsplit(['/', ':']).next().unwrap_or(s)
}

/// A text value: a string or number, or the name of an object.
fn text_of(v: &Value) -> String {
    match v {
        Value::String(s) => clean(s),
        Value::Number(n) => n.to_string(),
        Value::Array(a) => a.first().map(text_of).unwrap_or_default(),
        Value::Object(o) => {
            let named = ["name", "@value", "iataCode", "value"].iter().find_map(|k| o.get(*k)?.as_str());
            named.map(clean).unwrap_or_default()
        }
        _ => String::new(),
    }
}

/// "" unless it is a web address.
fn http_link(s: &str) -> String {
    match url::Url::parse(s.trim()) {
        Ok(u) if matches!(u.scheme(), "https" | "http") && u.has_host() => u.into(),
        _ => String::new(),
    }
}

fn first_of(options: impl IntoIterator<Item = String>) -> String {
    options.into_iter().find(|s| !s.is_empty()).unwrap_or_default()
}

fn place_of(v: &Value) -> String {
    if let Value::String(s) = v {
        return clean(s);
    }
    let o = Node::from(v);
    let address = match o.get("address") {
        a @ Value::Object(_) => {
            let keys = ["streetAddress", "postalCode", "addressLocality", "addressCountry"];
            keys.iter().map(|k| Node::from(a).text(k)).filter(|t| !t.is_empty()).collect::<Vec<_>>().join(", ")
        }
        Value::String(s) => clean(s),
        _ => String::new(),
    };
    clean(&[o.text("name"), address].into_iter().filter(|p| !p.is_empty()).collect::<Vec<_>>().join(", "))
}

/// A date is a date and not a midnight: read as one, it would be the day
/// before for anyone east of Greenwich.
#[derive(Clone, Copy)]
enum When {
    Day(Date),
    At(i64),
}

fn when(s: &str) -> Option<When> {
    let s = s.trim();
    if s.len() == 10 {
        return s.parse().ok().map(When::Day);
    }
    // With an offset, or else in the reader's own time.
    if let Ok(t) = s.parse::<jiff::Timestamp>() {
        return Some(When::At(t.as_millisecond()));
    }
    ms_in(s.parse::<DateTime>().ok()?, &zones::here()).map(When::At)
}

fn ms_of(when: When, all_day: bool) -> Option<i64> {
    match (when, all_day) {
        (When::Day(d), true) => Some(midnight_utc(d)),
        (When::Day(d), false) => ms_in(d.at(0, 0, 0, 0), &zones::here()),
        (When::At(t), true) => Some(midnight_utc(civil_in(t, &zones::here()).date())),
        (When::At(t), false) => Some(t),
    }
}

/// An object, or none: everything it is asked for is then empty.
#[derive(Clone, Copy)]
struct Node<'a>(Option<&'a Map<String, Value>>);

impl<'a> From<&'a Value> for Node<'a> {
    fn from(v: &'a Value) -> Self {
        Self(v.as_object())
    }
}

impl<'a> Node<'a> {
    fn get(self, key: &str) -> &'a Value {
        self.0.and_then(|o| o.get(key)).unwrap_or(&Value::Null)
    }

    fn text(self, key: &str) -> String {
        text_of(self.get(key))
    }

    /// The object there, or the first of an array.
    fn node(self, key: &str) -> Node<'a> {
        let v = self.get(key);
        v.as_array().and_then(|a| a.first()).unwrap_or(v).into()
    }

    /// The object there as text: its name.
    fn name(self) -> String {
        first_of(["name", "@value", "iataCode", "value"].map(|k| self.text(k)))
    }

    fn when(self, keys: &[&str]) -> Option<When> {
        keys.iter().find_map(|k| when(self.get(k).as_str()?))
    }

    fn types(self) -> Vec<&'a str> {
        let t = self.get("@type");
        let all = t.as_array().map_or(std::slice::from_ref(t), Vec::as_slice);
        all.iter().filter_map(Value::as_str).map(local_name).collect()
    }

    /// Where a ViewAction or TrackAction leads, or a plain url field.
    fn link(self, url_key: &str) -> String {
        let a = self.get("potentialAction");
        let actions = a.as_array().map_or(std::slice::from_ref(a), Vec::as_slice);
        let targets = actions.iter().map(Node::from).filter_map(|action| {
            if !action.types().iter().any(|t| matches!(*t, "ViewAction" | "TrackAction")) {
                return None;
            }
            let target = action.get("target").as_str().or_else(|| action.get("url").as_str());
            target.or_else(|| action.node("target").get("urlTemplate").as_str())
        });
        first_of(targets.chain(self.get(url_key).as_str()).map(http_link))
    }

    fn money(self, key: &str) -> String {
        if self.get(key).is_object() {
            return self.node(key).money("price"); // a PriceSpecification
        }
        let (amount, currency) = (self.text(key), self.text("priceCurrency"));
        if amount.is_empty() || currency.is_empty() { amount } else { format!("{amount} {currency}") }
    }

    fn seat(self) -> String {
        self.node("reservedTicket").node("ticketedSeat").text("seatNumber")
    }
}

fn item(o: Node) -> Option<Item> {
    let types = o.types();
    let is = |t: &str| types.contains(&t);
    let named = |name: String| if name.is_empty() { Title::Kind } else { Title::Named(name) };
    let from = |name: String| if name.is_empty() { Title::Kind } else { Title::From(name) };
    let what = o.node("reservationFor");
    let booking = (Label::Booking, o.text("reservationNumber"));
    let under_name = o.text("underName");

    let (kind, title, start, end, place, fields, link);
    if is("FlightReservation") {
        let (dep, arr) = (what.node("departureAirport"), what.node("arrivalAirport"));
        let code = |a: Node| first_of([a.text("iataCode"), a.name()]);
        let number = clean(&(what.node("airline").text("iataCode") + &what.text("flightNumber")));
        let route = Some((code(dep), code(arr))).filter(|(a, b)| !a.is_empty() || !b.is_empty());
        kind = Kind::Flight;
        title = Title::Flight { number, route };
        (start, end) = (what.when(&["departureTime"]), what.when(&["arrivalTime"]));
        place = String::new();
        fields = vec![
            (Label::Airline, what.text("airline")),
            (Label::From, place_of(what.get("departureAirport"))),
            (Label::To, place_of(what.get("arrivalAirport"))),
            booking,
            (Label::Seat, o.seat()),
            (Label::Passenger, under_name),
        ];
        link = o.link("url");
    } else if is("TrainReservation") || is("BusReservation") {
        let stop = if is("BusReservation") { "BusStop" } else { "Station" };
        let (a, b) = (what.text(&format!("departure{stop}")), what.text(&format!("arrival{stop}")));
        kind = Kind::Train;
        title = if a.is_empty() && b.is_empty() { Title::Kind } else { Title::Route(a, b) };
        (start, end) = (what.when(&["departureTime"]), what.when(&["arrivalTime"]));
        place = String::new();
        let number = format!("{} {}{}", what.text("trainName"), what.text("trainNumber"), what.text("busNumber"));
        fields = vec![(Label::Train, clean(&number)), booking, (Label::Seat, o.seat()), (Label::Passenger, under_name)];
        link = o.link("url");
    } else if is("LodgingReservation") {
        kind = Kind::Lodging;
        title = named(what.name());
        (start, end) = (o.when(&["checkinTime", "checkinDate"]), o.when(&["checkoutTime", "checkoutDate"]));
        place = place_of(o.get("reservationFor"));
        fields = vec![booking, (Label::Guest, under_name)];
        link = o.link("url");
    } else if is("EventReservation") || types.iter().any(|t| t.ends_with("Event")) {
        let e = if is("EventReservation") { what } else { o };
        kind = Kind::Event;
        title = named(e.text("name"));
        (start, end) = (e.when(&["startDate"]), e.when(&["endDate"]));
        place = place_of(e.get("location"));
        fields = vec![booking, (Label::Name, under_name)];
        link = first_of([o.link("url"), e.link("url")]);
    } else if is("ParcelDelivery") {
        kind = Kind::Parcel;
        title = named(o.text("itemShipped"));
        (start, end) = (o.when(&["expectedArrivalUntil"]), None);
        place = place_of(o.get("deliveryAddress"));
        fields = vec![
            (Label::Carrier, first_of([o.text("carrier"), o.text("provider")])),
            (Label::TrackingNumber, o.text("trackingNumber")),
        ];
        link = first_of([o.link("trackingUrl"), o.link("url")]);
    } else if is("Order") {
        kind = Kind::Order;
        title = from(first_of([o.text("seller"), o.text("merchant")]));
        (start, end) = (None, None);
        place = String::new();
        fields = vec![
            (Label::OrderNumber, o.text("orderNumber")),
            (Label::Status, local_name(&o.text("orderStatus")).to_owned()),
            (Label::Total, o.money("price")),
        ];
        link = o.link("url");
    } else if is("Invoice") {
        kind = Kind::Invoice;
        title = from(o.text("provider"));
        (start, end) = (o.when(&["paymentDueDate"]), None);
        place = String::new();
        fields = vec![(Label::AmountDue, o.money("totalPaymentDue")), (Label::Reference, o.text("confirmationNumber"))];
        link = o.link("url");
    } else {
        return None;
    }
    let all_day = matches!(start, Some(When::Day(_)));
    let start = start.and_then(|t| ms_of(t, all_day));
    // An end before the start is nonsense, and not shown.
    let end = end.and_then(|t| ms_of(t, all_day)).filter(|e| start.is_none_or(|s| *e >= s));
    let fields = fields.into_iter().filter(|(_, v)| !v.is_empty()).collect();
    Some(Item { kind, title, start, end, all_day, place, fields, link })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::time::ms_utc;
    use jiff::civil::date;

    pub fn sample(name: &str) -> Vec<u8> {
        std::fs::read(format!("{}/../../tests/data/structured-{name}.json", env!("CARGO_MANIFEST_DIR"))).unwrap()
    }

    fn read(json: impl AsRef<[u8]>) -> Vec<Item> {
        parse(&accept(json.as_ref()))
    }

    #[test]
    fn a_flight() {
        let items = read(sample("flight"));
        assert_eq!(items.len(), 1);
        let f = &items[0];
        assert_eq!(f.kind, Kind::Flight);
        assert_eq!(f.title, Title::Flight { number: "EX110".into(), route: Some(("LHR".into(), "LIS".into())) });
        assert_eq!(f.start, Some(ms_utc(date(2026, 11, 3).at(8, 40, 0, 0))));
        assert_eq!(f.end, Some(ms_utc(date(2026, 11, 3).at(11, 15, 0, 0))));
        assert_eq!(f.link, "https://air.example/trips/RXJ34P");
        for (label, value) in [(Label::Booking, "RXJ34P"), (Label::Seat, "14C"), (Label::Passenger, "Ada Lovelace")] {
            assert!(f.fields.contains(&(label, value.into())), "{value}");
        }
        let e = f.to_event("x@e3mail", "Flight EX110 · LHR → LIS".into(), String::new()).unwrap();
        let ics = ical::write(&ical::Document { method: None, events: vec![e] });
        assert!(ics.contains("DTSTART:20261103T084000Z\r\nDTEND:20261103T111500Z\r\n"));
        assert!(ics.contains("SUMMARY:Flight EX110 · LHR → LIS\r\n"));
    }

    #[test]
    fn only_web_links_and_plain_text() {
        let parcel = &read(sample("parcel"))[0];
        assert_eq!((parcel.kind, parcel.link.as_str()), (Kind::Parcel, "")); // javascript: is not a link
        // Markup stays text; bidi overrides and control characters go.
        let ev = &read(r#"{"@type":"Event","name":"<b>Party</b>\u202e\u0007 tonight","startDate":"2026-12-31"}"#)[0];
        assert_eq!(ev.title, Title::Named("<b>Party</b> tonight".into()));
    }

    /// CI runs the suite again in Los Angeles; Berlin is where reading a date
    /// as a local midnight would show the day before.
    #[test]
    fn a_date_is_the_same_day_everywhere() {
        let parcel = &read(sample("parcel"))[0];
        assert!(parcel.all_day);
        assert_eq!(parcel.start, Some(midnight_utc(date(2026, 11, 5))));
        let trip = &read(r#"{"@type":"Event","name":"Trip","startDate":"2026-12-30","endDate":"2026-12-31"}"#)[0];
        let e = trip.to_event("u", "Trip".into(), String::new()).unwrap();
        let ics = ical::write(&ical::Document { method: None, events: vec![e] });
        assert!(ics.contains("DTSTART;VALUE=DATE:20261230\r\nDTEND;VALUE=DATE:20270101\r\n"));
        let local = &read(r#"{"@type":"Event","startDate":"2026-12-30T10:00:00"}"#)[0];
        assert_eq!(civil_in(local.start.unwrap(), &zones::here()), date(2026, 12, 30).at(10, 0, 0, 0));
        // It ended before it began: no end.
        let odd = &read(r#"{"@type":"Event","startDate":"2026-12-30","endDate":"2026-12-01"}"#)[0];
        assert_eq!(odd.end, None);
    }

    #[test]
    fn hostile_input_is_refused() {
        let nested = |n: usize| format!("{}1{}", "{\"a\":".repeat(n), "}".repeat(n));
        assert_eq!(accept(b"not json"), "");
        assert_eq!(accept(b"\"text\""), "");
        assert_eq!(accept(format!("{}{{}}", " ".repeat(MAX_BYTES)).as_bytes()), "");
        assert_ne!(accept(nested(MAX_DEPTH).as_bytes()), "");
        assert_eq!(accept(nested(MAX_DEPTH + 1).as_bytes()), "");
        assert_eq!(accept(nested(10_000).as_bytes()), "");
        // Types outside the list are left out; a graph is read node by node,
        // up to a limit.
        let events = r#",{"@type":"Event","name":"e","startDate":"2026-01-01"}"#.repeat(20);
        let items = read(format!(r#"{{"@graph":[{{"@type":"Recipe","name":"soup"}}{events}]}}"#));
        assert_eq!(items.len(), MAX_ITEMS);
        // A long value is cut.
        let long = &read(format!(r#"{{"@type":"Event","name":"{}"}}"#, "x".repeat(5000)))[0];
        assert_eq!(long.title, Title::Named("x".repeat(MAX_TEXT)));
    }

    #[test]
    fn other_kinds() {
        let order = &read(
            r#"[{"@type":["http://schema.org/Order"],"merchant":{"name":"Shop"},"orderNumber":7,
            "orderStatus":"http://schema.org/OrderShipped","price":"12.50","priceCurrency":"EUR"}]"#,
        )[0];
        assert_eq!(order.title, Title::From("Shop".into()));
        let expected = [(Label::OrderNumber, "7"), (Label::Status, "OrderShipped"), (Label::Total, "12.50 EUR")];
        assert_eq!(order.fields, expected.map(|(l, v)| (l, v.to_owned())));
        let bill = &read(
            r#"{"@type":"Invoice","totalPaymentDue":{"price":9,"priceCurrency":"USD"},"paymentDueDate":"2026-01-02"}"#,
        )[0];
        assert_eq!((&bill.title, bill.all_day), (&Title::Kind, true));
        assert_eq!(bill.fields, [(Label::AmountDue, "9 USD".to_owned())]);
    }

    #[test]
    fn json_in_html() {
        let json = String::from_utf8(sample("parcel")).unwrap();
        let html = format!(
            "<html><head><script>x()</script><SCRIPT Type = 'application/ld+json'>{json}</SCRIPT></head><p>ok</p></html>"
        );
        assert_eq!(read(from_html(&html).unwrap()).len(), 1);
        for none in ["<p>nothing</p>", "<script type=application/ld+json>{", "<script", "<script></script>"] {
            assert_eq!(from_html(none), None);
        }
    }
}
