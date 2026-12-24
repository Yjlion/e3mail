// SPDX-License-Identifier: MPL-2.0
//! The words for what the engine reports (ADR 0030).

use std::error::Error;

use e3core::engine::at_rest;
use e3core::engine::pairing;
use e3core::engine::{OpenError, Side, Status};
use e3core::mail::calendar::{self, Event};
use e3core::mail::ical::{self, Attendee, Freq, PartStat, Rule};
use e3core::mail::structured::{self, Item, Kind, Label, Title};
use e3core::mail::{self, Detail, Invite, InviteText, TrashReason, Words, policy, securejoin};
use e3core::mime::Address;
use e3core::net::oauth::SignInError;
use e3core::net::tls::{CertInfo, Problem};
use e3core::sync::node;
use e3core::util::time::{add_days, date_utc};
use e3core::{backup, net};

use crate::locale;

fn first_nonempty<'a>(a: &'a str, b: &'a str) -> &'a str {
    if a.is_empty() { b } else { a }
}

/// The name, or the address of someone without one.
pub fn name_of(a: &Address) -> &str {
    first_nonempty(&a.name, &a.addr)
}

pub fn attendee_name(a: &Attendee) -> &str {
    first_nonempty(&a.name, &a.addr)
}

pub fn address_line(list: &[Address]) -> String {
    list.iter().map(ToString::to_string).collect::<Vec<_>>().join(", ")
}

/// What the library below said, without what we say ourselves.
fn cause(e: &dyn Error) -> String {
    let mut e = e;
    while let Some(source) = e.source() {
        e = source;
    }
    e.to_string()
}

pub fn refusal(r: &policy::Refusal) -> String {
    use policy::Refusal::*;
    match r {
        NoRecipient => tr!("Policy", "Add a recipient."),
        NoKey(who) => tr!("Policy", "No key for %1.", who.join(", ")),
        RequiredNoKey(who) => tr!("Policy", "Encryption is required, and there is no key for %1.", who.join(", ")),
        Required => tr!("Policy", "Encryption is required for these recipients."),
    }
}

pub fn mail_error(e: &mail::Error) -> String {
    match e {
        mail::Error::Refused(r) => refusal(r),
        mail::Error::Calendar(calendar::Refusal::NotAnswerable) => {
            tr!("Calendar", "This invitation cannot be answered.")
        }
        mail::Error::Calendar(calendar::Refusal::NotAddable) => tr!("Calendar", "This invitation cannot be added."),
        mail::Error::Calendar(calendar::Refusal::Outdated) => {
            tr!("Calendar", "A newer version of this invitation is in your calendar.")
        }
        mail::Error::Join(securejoin::Refusal::OwnCode) => {
            tr!("SecureJoin", "This is your own code. Scan the other person's code instead.")
        }
        mail::Error::Join(securejoin::Refusal::Blocked(addr)) => {
            tr!("SecureJoin", "%1 is blocked. Unblock them first.", addr)
        }
        mail::Error::Store(_) => tr!("Engine", "The mailbox could not be read or written: %1", e),
        mail::Error::Pgp(_) => tr!("Engine", "Encryption failed: %1", e),
    }
}

pub fn certificate(c: &CertInfo) -> String {
    match &c.problem {
        None => tr!("Net", "The certificate of %1 is not the one you trusted.", c.host),
        Some(_) => tr!("Net", "The certificate of %1 is not trusted.", c.host),
    }
}

/// Why TLS does not trust it. Nothing when another one is pinned.
pub fn certificate_problem(c: &CertInfo) -> String {
    match &c.problem {
        None => String::new(),
        Some(Problem::UnknownIssuer) => tr!("Net", "It is not signed by an authority this device knows."),
        Some(Problem::WrongName) => tr!("Net", "It is for another server."),
        Some(Problem::Expired) => tr!("Net", "It has expired."),
        Some(Problem::NotYetValid) => tr!("Net", "It is not valid yet."),
        Some(Problem::Revoked) => tr!("Net", "It was revoked."),
        Some(Problem::Other(why)) => why.clone(),
    }
}

pub fn net_error(e: &net::Error) -> String {
    use net::Error::*;
    match e {
        Auth(reply) => tr!("Net", "The server refused the sign-in: %1", reply),
        Certificate(info) => certificate(info),
        TimedOut { host } => tr!("Net", "%1 does not answer.", host),
        Closed { host } => tr!("Net", "%1 closed the connection.", host),
        Io { host, source } => tr!("Net", "%1 cannot be reached: %2", host, source),
        Refused { protocol, command, reply } => {
            tr!("Net", "The server refused %1: %2", format!("{protocol} {command}"), reply)
        }
        AllRecipientsRefused => tr!("Net", "The server refused every recipient."),
        NotOffered { protocol, what } => tr!("Net", "The server does not offer %1.", format!("{protocol} {what}")),
        Unexpected { protocol, reply } => {
            tr!("Net", "The server does not speak %1. It answered: %2", protocol, reply)
        }
        Unsendable(_) => tr!("Net", "The name or the password has characters that cannot be sent."),
        TooLarge => tr!("Net", "The message is too large."),
        Http(e) => tr!("Net", "The web service cannot be reached: %1", cause(e)),
    }
}

/// `provider`: its name.
pub fn sign_in_error(e: &SignInError, provider: &str) -> String {
    tracing::warn!("signing in with {provider}: {e}");
    match e {
        SignInError::Listen(_) => tr!("SignIn", "Cannot listen for the browser's answer on this device."),
        SignInError::TimedOut => tr!("SignIn", "The sign-in took too long. Try again."),
        SignInError::Refused(_) => tr!("SignIn", "%1 refused the sign-in.", provider),
        SignInError::NoRefreshToken => tr!("SignIn", "%1 did not allow e3mail to stay signed in.", provider),
        SignInError::Net(e) => net_error(e),
    }
}

/// What the page in the browser says when it is done.
pub fn signed_in_page() -> String {
    tr!("SignIn", "Signed in. You can close this page and go back to e3mail.")
}

pub fn backup_error(e: &backup::Error) -> String {
    use backup::Error::*;
    match e {
        Passphrase => tr!("BackupController", "The passphrase does not open the backups there."),
        Nothing => tr!("BackupController", "There are no backups there."),
        Version => tr!("BackupController", "The backups there are from another version of e3mail."),
        Damaged(what) => tr!("BackupController", "A backup is damaged: %1", what),
        NotSetUp => tr!("BackupController", "Backups are not set up."),
        Busy => tr!("BackupController", "A backup is running already."),
        Address => tr!("BackupController", "The address of the place is not valid."),
        SignIn(why) => tr!("BackupController", "The place refused the sign-in: %1", why),
        Certificate(info) => certificate(info),
        HostKey { fingerprint, .. } => {
            tr!("BackupController", "The server's key is not the one trusted: %1", fingerprint)
        }
        Refused { answer, .. } => tr!("BackupController", "The place refused what the backup needs: %1", answer),
        Lost(why) => tr!("BackupController", "The place cannot be reached: %1", why),
        Io { path, source } => format!("{}: {source}", path.display()),
        Mail(e) => mail_error(e),
    }
}

pub fn at_rest_error(e: &at_rest::Error) -> String {
    use at_rest::Error::*;
    match e {
        Passphrase => tr!("Engine", "This account is guarded by a passphrase that is not the one given."),
        Keyring => tr!("Engine", "The system's keyring did not give this account's key."),
        Damaged => tr!("Engine", "This account's key is missing or damaged. It can be restored from a backup."),
        Io { path, source } => format!("{}: {source}", path.display()),
    }
}

pub fn open_error(e: &OpenError) -> String {
    match e {
        OpenError::AtRest(e) => at_rest_error(e),
        OpenError::Mail(e) => mail_error(e),
    }
}

pub fn engine_error(e: &e3core::engine::Error) -> String {
    match e {
        e3core::engine::Error::Open(e) => open_error(e),
        e => e.to_string(),
    }
}

/// Joining an account, on the new device.
pub fn join_error(e: &pairing::Error) -> String {
    use pairing::Error::*;
    match e {
        Code => tr!("e3::PairingJoin", "The code could not be read."),
        Refused | Expired => tr!("e3::PairingJoin", "The code is not valid any more. Ask for a new one."),
        Denied => tr!("e3::PairingJoin", "The other device did not allow it."),
        OtherAccount => tr!("e3::PairingJoin", "The other device offered a different account."),
        Damaged => tr!("e3::PairingJoin", "The copy of the mailbox arrived damaged."),
        Node(e) => match e {
            node::Error::Unexpected => tr!("e3::PairingJoin", "The other device sent something unexpected."),
            e => tr!("e3::PairingJoin", "The connection to the other device was lost: %1", cause(e)),
        },
        Io(e) => tr!("e3::PairingJoin", "Cannot write here.") + " " + &e.to_string(),
        AtRest(e) => at_rest_error(e),
        Mail(e) => mail_error(e),
    }
}

/// Offering it, on the device that has it.
pub fn offer_error(e: &pairing::Error) -> String {
    use pairing::Error::*;
    match e {
        Refused | Expired | Code => tr!("e3::PairingOffer", "The code expired."),
        Denied => tr!("e3::PairingOffer", "Pairing was refused on this device."),
        Damaged => tr!("e3::PairingOffer", "A file here is damaged; the copy was stopped."),
        Node(node::Error::Start(why)) => {
            tracing::error!("device sync does not start: {why}");
            tr!("PairDialog", "This device could not start its connection to other devices.")
        }
        Node(_) | OtherAccount => tr!("e3::PairingOffer", "The other device went away."),
        Io(_) => tr!("e3::PairingOffer", "The copy of the mailbox could not be read."),
        AtRest(e) => at_rest_error(e),
        Mail(e) => mail_error(e),
    }
}

/// online, offline, auth or cert, and why.
pub fn status(s: &Status) -> (&'static str, String) {
    let at = |side: &Side, why: String| match side {
        Side::Incoming => tr!("Net", "Incoming mail: %1", why),
        Side::Smtp => tr!("Net", "Outgoing mail: %1", why),
    };
    match s {
        Status::Online => ("online", String::new()),
        Status::Offline(why) => ("offline", why.as_ref().map(|e| worker_error(e)).unwrap_or_default()),
        Status::SignIn { side, reason } => ("auth", at(side, reason.clone())),
        Status::Certificate { side, info } => ("cert", at(side, certificate(info))),
    }
}

fn worker_error(e: &e3core::engine::WorkerError) -> String {
    use e3core::engine::WorkerError::*;
    match e {
        Net(_, e) => net_error(e),
        Mail(e) => mail_error(e),
    }
}

pub fn trash_reason(r: TrashReason) -> String {
    match r {
        TrashReason::Expired => tr!("QObject", "Its disappearing-message timer fired."),
        TrashReason::Unaccepted => tr!("QObject", "The sender was never accepted."),
        TrashReason::Blocked => tr!("QObject", "The sender is blocked."),
        TrashReason::Cleartext => tr!("QObject", "It arrived unencrypted while encryption is required."),
        TrashReason::User => tr!("QObject", "You deleted it."),
    }
}

/// The text shown for a message no key here opens.
pub fn undecryptable(why: &str) -> String {
    tr!("Ingest", "This message is encrypted and could not be decrypted on this device.\n\n%1", why)
}

/// "1 hour", "4 weeks": the largest unit that divides it.
pub fn lifetime(seconds: i64) -> String {
    const HOUR: i64 = 3600;
    const DAY: i64 = 24 * HOUR;
    const WEEK: i64 = 7 * DAY;
    let whole = |unit| seconds >= unit && seconds % unit == 0;
    match () {
        () if whole(WEEK) => trn!("MailApp", "%n week(s)", seconds / WEEK),
        () if whole(DAY) => trn!("MailApp", "%n day(s)", seconds / DAY),
        () if whole(HOUR) => trn!("MailApp", "%n hour(s)", seconds / HOUR),
        () => trn!("MailApp", "%n minute(s)", (seconds / 60).max(1)),
    }
}

pub fn rule(rrule: &str) -> String {
    let Some(r) = Rule::parse(rrule) else {
        return if rrule.is_empty() {
            String::new()
        } else {
            tr!("Calendar", "Repeats (rule not understood: %1)", rrule)
        };
    };
    let once = r.interval == 1;
    let mut out = match r.freq {
        Freq::Daily if once => tr!("Calendar", "Every day"),
        Freq::Daily => trn!("Calendar", "Every %n days", r.interval),
        Freq::Weekly if once => tr!("Calendar", "Every week"),
        Freq::Weekly => trn!("Calendar", "Every %n weeks", r.interval),
        Freq::Monthly if once => tr!("Calendar", "Every month"),
        Freq::Monthly => trn!("Calendar", "Every %n months", r.interval),
        Freq::Yearly if once => tr!("Calendar", "Every year"),
        Freq::Yearly => trn!("Calendar", "Every %n years", r.interval),
    };
    if r.freq == Freq::Weekly && !r.by_day.is_empty() {
        let days = r.by_day.iter().map(|d| locale::day_name(*d, false));
        out = tr!("Calendar", "%1 on %2", out, locale::separated_list(days));
    }
    if r.count > 0 {
        out = trn!("Calendar", "%1, %n time(s)", r.count, out);
    } else if let Some(until) = r.until {
        out = tr!("Calendar", "%1, until %2", out, locale::short_date(locale::local(until).date()));
    }
    out
}

pub fn event_time(start: i64, end: i64, all_day: bool) -> String {
    if all_day {
        let (first, last) = (date_utc(start), add_days(date_utc(end), -1));
        return if last <= first {
            locale::long_date(first)
        } else {
            tr!("Calendar", "%1 – %2", locale::long_date(first), locale::long_date(last))
        };
    }
    let (from, to) = (locale::local(start), locale::local(end));
    let (day, time) = (locale::long_date(from.date()), locale::short_time(from.time()));
    match () {
        () if to <= from => tr!("Calendar", "%1, %2", day, time),
        () if to.date() == from.date() => {
            tr!("Calendar", "%1, %2 – %3", day, time, locale::short_time(to.time()))
        }
        () => tr!("Calendar", "%1, %2 – %3", day, time, locale::short(to)),
    }
}

pub fn part_stat(p: PartStat) -> &'static str {
    match p {
        PartStat::NeedsAction => "needs-action",
        PartStat::Accepted => "accepted",
        PartStat::Tentative => "tentative",
        PartStat::Declined => "declined",
    }
}

pub fn structured_title(item: &Item) -> String {
    match &item.title {
        Title::Named(name) => name.clone(),
        Title::Flight { number, route } => {
            let mut out = tr!("Structured", "Flight %1", number);
            if let Some((from, to)) = route {
                out += &format!(" · {from} → {to}");
            }
            out
        }
        Title::Route(from, to) => format!("{from} → {to}"),
        Title::From(who) if item.kind == Kind::Invoice => tr!("Structured", "Invoice from %1", who),
        Title::From(who) => tr!("Structured", "Order from %1", who),
        Title::Kind => match item.kind {
            Kind::Event => tr!("Structured", "Event"),
            Kind::Flight => tr!("Structured", "Flight %1", "").trim().to_owned(),
            Kind::Train => tr!("Structured", "Train"),
            Kind::Lodging => tr!("Structured", "Stay"),
            Kind::Parcel => tr!("Structured", "Parcel"),
            Kind::Order => tr!("Structured", "Order"),
            Kind::Invoice => tr!("Structured", "Invoice"),
        },
    }
}

pub fn structured_label(l: structured::Label) -> String {
    match l {
        Label::Airline => tr!("Structured", "Airline"),
        Label::From => tr!("Structured", "From"),
        Label::To => tr!("Structured", "To"),
        Label::Booking => tr!("Structured", "Booking"),
        Label::Seat => tr!("Structured", "Seat"),
        Label::Passenger => tr!("Structured", "Passenger"),
        Label::Train => tr!("Structured", "Train"),
        Label::Guest => tr!("Structured", "Guest"),
        Label::Name => tr!("Structured", "Name"),
        Label::Carrier => tr!("Structured", "Carrier"),
        Label::TrackingNumber => tr!("Structured", "Tracking number"),
        Label::OrderNumber => tr!("Structured", "Order number"),
        Label::Status => tr!("Structured", "Status"),
        Label::Total => tr!("Structured", "Total"),
        Label::AmountDue => tr!("Structured", "Amount due"),
        Label::Reference => tr!("Structured", "Reference"),
    }
}

/// What the engine writes into mail, in the writer's language. "Re:" stays
/// as it is: a translated prefix breaks threading in the other client.
pub struct AppWords;

impl Words for AppWords {
    fn attribution(&self, m: &Detail) -> String {
        let at = locale::local(m.date);
        let (day, time) = (locale::long_date(at.date()), locale::short_time(at.time()));
        tr!("Compose", "On %1 at %2, %3 wrote:", day, time, name_of(&m.from))
    }

    fn forwarded(&self, m: &Detail) -> String {
        let text = tr!(
            "Compose",
            "\n\n---------- Forwarded message ----------\nFrom: %1\nDate: %2\nSubject: %3\nTo: %4\n\n",
            m.from,
            locale::long(locale::local(m.date)),
            m.subject,
            address_line(&m.to)
        );
        text.trim().to_owned()
    }

    fn invite(&self, kind: Invite<'_>, e: &Event) -> InviteText {
        let what = &e.summary;
        let organizer = e.organizer.as_ref().map_or("", attendee_name);
        let (subject, opening) = match kind {
            Invite::New => {
                (tr!("Calendar", "Invitation: %1", what), tr!("Calendar", "%1 invites you to “%2”.", organizer, what))
            }
            Invite::Changed => (
                tr!("Calendar", "Updated invitation: %1", what),
                tr!("Calendar", "%1 has changed “%2”. Here are the new details.", organizer, what),
            ),
            Invite::Cancelled => {
                (tr!("Calendar", "Cancelled: %1", what), tr!("Calendar", "%1 has cancelled “%2”.", organizer, what))
            }
            Invite::Answer { who, status } => match status {
                PartStat::Accepted => (
                    tr!("Calendar", "Accepted: %1", what),
                    tr!("Calendar", "%1 has accepted the invitation to “%2”.", who, what),
                ),
                PartStat::Tentative => (
                    tr!("Calendar", "Tentative: %1", what),
                    tr!("Calendar", "%1 has tentatively accepted the invitation to “%2”.", who, what),
                ),
                PartStat::Declined => (
                    tr!("Calendar", "Declined: %1", what),
                    tr!("Calendar", "%1 has declined the invitation to “%2”.", who, what),
                ),
                PartStat::NeedsAction => (
                    tr!("Calendar", "Declined: %1", what),
                    tr!("Calendar", "%1 has not answered the invitation to “%2”.", who, what),
                ),
            },
        };
        InviteText { subject, opening, facts: facts(e) }
    }
}

fn facts(e: &ical::Event) -> Vec<String> {
    let mut out = vec![tr!("Calendar", "When: %1", event_time(e.start, e.end, e.all_day))];
    if !e.rrule.is_empty() {
        out.push(tr!("Calendar", "Repeats: %1", rule(&e.rrule)));
    }
    if !e.location.is_empty() {
        out.push(tr!("Calendar", "Where: %1", e.location));
    }
    if !e.url.is_empty() {
        out.push(tr!("Calendar", "Link: %1", e.url));
    }
    let guests: Vec<_> =
        e.attendees.iter().map(|a| Address::new(a.name.as_str(), a.addr.as_str()).to_string()).collect();
    if !guests.is_empty() {
        out.push(tr!("Calendar", "Who: %1", guests.join(", ")));
    }
    out
}
