// SPDX-License-Identifier: MPL-2.0
//! What needs only the mailbox, and no network.

use std::io::BufReader;
use std::path::Path;
use std::process::ExitCode;

use anyhow::{Context, Result, bail};
use e3core::mail::calendar::{self, Event, Occurrence, Sent};
use e3core::mail::ical::{self, Attendee, PartStat};
use e3core::mail::securejoin::{self, JoinState};
use e3core::mail::{
    Contact, Detail, Draft, Mailbox, Summary, TrashReason, compose, contacts, contacts_csv, export, import, keyring,
    organize, preferences, search, vcard, zones,
};
use e3core::mime::headers::{normalize_addr, parse_address_list};
use e3core::mime::{Address, Attachment};
use e3core::store::config;
use e3core::util::now_ms;
use e3core::util::time::{DAY_MS, midnight_utc, ms_in};
use jiff::{Timestamp, civil};
use serde_json::{Map, Value, json};

use crate::args::{CalendarAdd, Command, Send};
use crate::english::{self, English, iso};
use crate::{print, write};

fn summary(m: &Summary) -> Map<String, Value> {
    let fields = [
        ("id", json!(m.id)),
        ("thread", json!(m.thread_id)),
        ("from", json!(m.from.to_string())),
        ("subject", json!(m.subject)),
        ("date", json!(iso(m.date))),
        ("unread", json!(m.unread)),
        ("encrypted", json!(m.encrypted)),
        ("signed", json!(m.signed_by_sender)),
        ("verified", json!(m.verified)),
        ("importance", json!(m.importance)),
        ("attachments", json!(m.has_attachments)),
    ];
    fields.into_iter().map(|(k, v)| (k.to_owned(), v)).collect()
}

fn detail(d: &Detail) -> Value {
    let addrs = |list: &[Address]| -> Value { list.iter().map(|a| json!({"name": a.name, "addr": a.addr})).collect() };
    let mut out = summary(d);
    let more = [
        ("message_id", json!(d.message_id)),
        ("to", addrs(&d.to)),
        ("cc", addrs(&d.cc)),
        ("bcc", addrs(&d.bcc)),
        ("body", json!(d.body_text)),
        ("held", json!(d.held_at.is_some())),
        ("trashed", json!(d.trashed.is_some())),
        ("receipt_to", json!(d.receipt_to)),
        ("read_by", d.read_by.iter().map(|r| json!({"addr": r.addr, "at": iso(r.at)})).collect()),
        ("undelivered", json!(d.undelivered)),
        (
            "attachments",
            d.attachments.iter().map(|a| json!({"name": a.filename, "size": a.size, "type": a.mime_type})).collect(),
        ),
    ];
    let sometimes = [
        ("trash_reason", d.trashed.as_ref().map(|t| json!(t.reason as i64))),
        ("disappear_seconds", Some(d.ephemeral_seconds).filter(|s| *s > 0).map(Value::from)),
        ("expires", d.expires_at.map(|at| json!(iso(at)))),
        ("decrypt_error", d.decrypt_error.as_ref().map(|e| json!(e))),
    ];
    let sometimes = sometimes.into_iter().filter_map(|(k, v)| Some((k, v?)));
    out.extend(more.into_iter().chain(sometimes).map(|(k, v)| (k.to_owned(), v)));
    out.into()
}

fn contact(c: &Contact) -> Value {
    let phones: Vec<_> = c.details.phones.iter().map(|p| json!({"label": p.label, "number": p.number})).collect();
    json!({
        "addr": c.addr, "name": c.name, "known": c.is_known(), "key": c.fingerprint, "verified": c.verified,
        "blocked": c.blocked, "organization": c.details.organization, "title": c.details.title,
        "birthday": c.details.birthday, "notes": c.details.notes, "phones": phones,
    })
}

fn status_name(s: PartStat) -> String {
    <&str>::from(s).to_lowercase()
}

fn occurrence(m: &Mailbox, o: &Occurrence) -> Result<Value> {
    let e = &o.event;
    let mut out = json!({
        "uid": e.uid, "summary": e.summary, "start": iso(o.start), "end": iso(o.end), "allDay": e.all_day,
        "location": e.location, "organizer": e.organizer.as_ref().map_or("", |o| &o.addr), "sequence": e.sequence,
    });
    if !e.rrule.is_empty() {
        out["rrule"] = json!(e.rrule);
    }
    if !e.attendees.is_empty() {
        out["attendees"] =
            e.attendees.iter().map(|a| json!({"addr": a.addr, "status": status_name(a.partstat)})).collect();
    }
    if let Some(mine) = calendar::our_status(&m.db, e)? {
        out["myStatus"] = json!(status_name(mine));
    }
    Ok(out)
}

/// The event is saved even if the mail about it could not go.
fn sent(s: &Sent) -> Value {
    let mut out = json!({"uid": s.uid, "queued": s.queued.len()});
    if let Some(r) = &s.refusal {
        out["error"] = json!(english::refusal(r));
    }
    out
}

/// ISO 8601. Without an offset, by this machine's clock; a date alone is its
/// first moment.
fn time(s: &str) -> Result<i64> {
    let s = s.trim();
    if let Ok(t) = s.parse::<Timestamp>() {
        return Ok(t.as_millisecond());
    }
    let t: Option<civil::DateTime> = s.parse().ok();
    t.and_then(|t| ms_in(t, &zones::here())).with_context(|| format!("{s} is not an ISO 8601 time"))
}

/// The midnight in UTC that stands for a whole day.
fn day(s: &str) -> Result<civil::Date> {
    s.trim().parse().with_context(|| format!("{s} is not an ISO 8601 date"))
}

fn event(m: &Mailbox, a: CalendarAdd) -> Result<Event> {
    let (start, end) = if a.all_day {
        let first = day(&a.start)?;
        let last = a.end.as_deref().map_or(Ok(first), day)?;
        (midnight_utc(first), midnight_utc(last) + DAY_MS)
    } else {
        let start = time(&a.start)?;
        (start, a.end.as_deref().map_or(Ok(start + 3600 * 1000), time)?)
    };
    if end < start {
        bail!("it ends before it starts");
    }
    if !a.rrule.is_empty() && ical::Rule::parse(&a.rrule).is_none() {
        bail!("--rrule is not a rule that e3mail understands");
    }
    // -1 is none.
    let usual = m.config().get(config::CALENDAR_REMINDER)?.parse().ok().filter(|minutes: &i64| *minutes >= 0);
    let attendees =
        a.attendee.iter().map(|who| Attendee { addr: normalize_addr(who), rsvp: true, ..Default::default() });
    Ok(Event::from(ical::Event {
        summary: a.title,
        start,
        end,
        all_day: a.all_day,
        tzid: if a.all_day { String::new() } else { zones::here().iana_name().unwrap_or_default().to_owned() },
        location: a.location,
        rrule: a.rrule,
        reminder_minutes: a.reminder.or(usual),
        attendees: attendees.collect(),
        ..Default::default()
    }))
}

fn draft(m: &Mailbox, s: Send) -> Result<Draft> {
    let list = |s: &str| parse_address_list(s.as_bytes());
    let mut d = match s.reply_to {
        Some(id) => compose::reply(&m.db, id, false, &English)?.with_context(|| format!("no message {id}"))?,
        None => Draft::default(),
    };
    if let Some(to) = &s.to {
        d.to = list(to);
    }
    d.cc = list(&s.cc);
    d.bcc = list(&s.bcc);
    if let Some(subject) = s.subject {
        d.subject = subject;
    }
    d.text = s.body + &d.text;
    // The new text is only in the plain part: an HTML one would be sent
    // without it.
    d.html.clear();
    d.importance = s.important.into();
    d.request_receipt = s.receipt;
    d.ephemeral_seconds = s.disappear;
    if let Some(encrypt) = s.encrypt {
        d.encryption = encrypt.into();
    }
    for path in &s.attach {
        let filename = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
        d.attachments.push(Attachment { filename, mime_type: String::new(), data: read(path)? });
    }
    Ok(d)
}

fn read(path: &Path) -> Result<Vec<u8>> {
    std::fs::read(path).with_context(|| format!("cannot read {}", path.display()))
}

fn original(m: &Mailbox, id: i64, decrypted: bool) -> Result<Vec<u8>> {
    let source = export::source(m, id)?.with_context(|| format!("the original of message {id} is not kept"))?;
    if !decrypted {
        return Ok(source.raw);
    }
    source.decrypted_eml().with_context(|| format!("message {id} is not encrypted, or cannot be decrypted"))
}

/// A message to change. Changing one that is not there would say nothing.
fn existing(m: &Mailbox, id: i64) -> Result<Detail> {
    search::detail(&m.db, id)?.with_context(|| format!("no message {id}"))
}

pub fn run(m: &mut Mailbox, command: Command) -> Result<ExitCode> {
    let out = match command {
        Command::List { tag, search: text } => {
            let filter = search::Filter { text, ..tag.into() };
            search::list(&m.db, &filter)?.iter().map(|s| Value::from(summary(s))).collect()
        }
        Command::Show { id, raw: false, .. } => detail(&existing(m, id)?),
        Command::Show { id, decrypted, .. } => {
            write(&original(m, id, decrypted)?)?;
            return Ok(ExitCode::SUCCESS);
        }
        Command::Read { id } => {
            existing(m, id)?;
            m.write(|w| organize::mark_read(w, id, true))?;
            json!({"read": id})
        }
        Command::Send(send) => {
            let d = draft(m, *send)?;
            let id = m.write(|w| compose::queue(w, &d))?;
            json!({"id": id, "encrypted": existing(m, id)?.encrypted})
        }
        Command::Import { file } => {
            let from = std::fs::File::open(&file).with_context(|| format!("cannot read {}", file.display()))?;
            let r = import::file(m, BufReader::new(from))?;
            json!({"added": r.added, "duplicates": r.duplicates, "skipped": r.skipped})
        }
        Command::Accept { addr } => json!({"released": m.write(|w| organize::accept(w, &addr))?}),
        Command::Block { pattern } => {
            m.write(|w| contacts::block(w, &pattern))?;
            json!(contacts::blocklist(&m.db)?)
        }
        Command::Unblock { pattern } => {
            m.write(|w| contacts::unblock(w, &pattern))?;
            json!(contacts::blocklist(&m.db)?)
        }
        Command::Trash { id } => {
            existing(m, id)?;
            m.write(|w| organize::trash(w, id, TrashReason::User))?;
            json!({"trashed": id})
        }
        Command::Restore { id: Some(id), .. } => {
            existing(m, id)?;
            m.write(|w| organize::restore(w, id))?;
            json!({"restored": id})
        }
        Command::Archive { id } => {
            existing(m, id)?;
            m.write(|w| organize::archive(w, id, true))?;
            json!({"archived": id})
        }
        Command::Contacts => contacts::list(&m.db, "", usize::MAX)?.iter().map(contact).collect(),
        Command::ContactAdd { addr, name } => {
            let id = m.write(|w| contacts::create(w, &addr, &name))?;
            json!({"id": id.context("not an address, or a contact already")?})
        }
        Command::ContactRemove { addr } => {
            let c = contacts::get(&m.db, &addr)?.context("no such contact")?;
            m.write(|w| contacts::remove(w, c.id))?;
            json!({"removed": c.addr})
        }
        Command::ContactTrust { addr, trust } => {
            m.write(|w| contacts::set_trust(w, &addr, trust.into()))?;
            json!({"addr": addr, "trusted": contacts::is_trusted(&m.db, &addr)?})
        }
        Command::VcardImport { file } => {
            let cards = vcard::parse(&read(&file)?);
            let r = m.write(|w| contacts::import(w, &cards))?;
            json!({"added": r.added, "updated": r.updated, "skipped": r.skipped})
        }
        Command::ContactsExport { file, csv } => {
            let book = contacts::address_book(&m.db)?;
            let out = if csv { contacts_csv::emit(&book) } else { vcard::emit(&book) };
            match file {
                Some(file) => std::fs::write(&file, out).with_context(|| format!("cannot write {}", file.display()))?,
                None => write(out.as_bytes())?,
            }
            return Ok(ExitCode::SUCCESS);
        }
        Command::Calendar { from, until } => {
            let from = from.as_deref().map_or_else(|| Ok(now_ms()), time)?;
            let until = until.as_deref().map_or(Ok(from + 30 * DAY_MS), time)?;
            let events = calendar::list(&m.db, from, until)?;
            events.iter().map(|o| occurrence(m, o)).collect::<Result<Vec<_>>>()?.into()
        }
        Command::CalendarAdd(add) => {
            let send = add.send;
            let e = event(m, *add)?;
            sent(&m.write(|w| calendar::save(w, e, send, &English))?)
        }
        Command::CalendarCancel { uid, send } => {
            sent(&m.write(|w| calendar::cancel(w, &uid, send, &English))?.context("no such event")?)
        }
        Command::CalendarRemove { uid } => {
            calendar::get(&m.db, &uid)?.context("no such event")?;
            m.write(|w| calendar::remove_local(w, &uid))?;
            json!({"removed": uid})
        }
        Command::CalendarExport { uid } => {
            write(calendar::export_ics(&m.db, &uid)?.context("no such event")?.as_bytes())?;
            return Ok(ExitCode::SUCCESS);
        }
        Command::InviteReply { id, answer } => sent(&m.write(|w| calendar::answer(w, id, answer.into(), &English))?),
        Command::InviteAdd { id } => json!({"uid": m.write(|w| calendar::add_from_message(w, id))?}),
        Command::Config { key, value } => {
            if config::is_secret(&key) {
                bail!("secrets are not shown or set here");
            }
            if let Some(value) = value {
                m.write(|w| preferences::set(w, &key, &value))?;
            }
            json!({ key.clone(): m.config().get(&key)? })
        }
        Command::Housekeeping => {
            let r = organize::housekeeping(m)?;
            json!({"purged": r.purged, "swept": r.swept, "raw_expired": r.raw_expired, "expired": r.expired})
        }
        Command::Key => {
            let fpr = m.write(|w| {
                let fpr = keyring::ensure_self(w)?;
                w.ensure_key(&fpr)?;
                Ok(fpr)
            })?;
            write(&m.pgp.export_public_armored(&fpr)?)?;
            return Ok(ExitCode::SUCCESS);
        }
        Command::VerifyInvite { renew } => {
            let invite = m.write(|w| if renew { securejoin::renew_invite(w) } else { securejoin::invite(w) })?;
            write(format!("{}\n", invite.format()).as_bytes())?;
            return Ok(ExitCode::SUCCESS);
        }
        Command::VerifyJoin { code } => {
            let invite = securejoin::Invite::parse(&code).context("not a SecureJoin code")?;
            m.write(|w| securejoin::join(w, &invite))?;
            json!({"joining": invite.addr, "fingerprint": invite.fpr})
        }
        Command::VerifyStatus => {
            let state = |s| match s {
                JoinState::Requested => ("requested", ""),
                JoinState::AuthSent => ("token-sent", ""),
                JoinState::Done => ("done", ""),
                JoinState::Failed => ("failed", "nobody answered in time"),
            };
            let one = |j: &securejoin::Join| {
                let (state, error) = state(j.state);
                json!({"addr": j.invite.addr, "fingerprint": j.invite.fpr, "state": state, "error": error})
            };
            securejoin::joins(&m.db)?.iter().map(one).collect()
        }
        // `run` in main.rs has done all others.
        _ => unreachable!("not a command for a mailbox"),
    };
    print(&out)?;
    Ok(ExitCode::SUCCESS)
}
