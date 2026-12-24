// SPDX-License-Identifier: MPL-2.0
use std::pin::Pin;

use cxx_qt::CxxQtType;
use cxx_qt_lib::{QByteArray, QString, QStringList, QUrl};
use e3core::engine::Account;
use e3core::mail::ical::{Method, Status};
use e3core::mail::search::{self, Filter};
use e3core::mail::{self, Detail, Direction, Tag, TrashReason, calendar, contacts, export, organize, structured};
use e3core::mime::{html, source};
use e3core::store::config;
use e3core::util::now_ms;
use e3core::util::time::DAY_MS;

use super::calendar::attendee_list;
use crate::message_list::subject;
use crate::qobjects::MailApp;
use crate::shim::ffi;
use crate::value::{List, Map, ToVariant, list, strings};
use crate::{locale, session, words};

fn tag(name: &QString) -> Option<Tag> {
    name.to_string().parse().ok()
}

/// Whole days until then, begun ones included.
fn days_until(ms: i64) -> i64 {
    ((ms - now_ms()).max(0) + DAY_MS - 1) / DAY_MS
}

/// Never a path: a sender does not choose where a file goes.
fn plain_file_name(name: &str) -> String {
    name.replace(['/', '\\'], "_")
}

impl MailApp {
    pub(super) fn reload_messages(mut self: Pin<&mut Self>) {
        let text = self.search_text.to_string();
        let label = (self.current_label_id != 0).then_some(self.current_label_id);
        let tag = match tag(&self.current_tag) {
            _ if label.is_some() => Tag::All,
            // Searching from the inbox searches everything.
            None | Some(Tag::Inbox) if !text.is_empty() => Tag::All,
            Some(tag) => tag,
            None => Tag::Inbox,
        };
        let found = session::read(|a| search::list(&a.mailbox.db, &Filter { tag, label, text, ..Filter::default() }));
        if let Some(list) = self.as_mut().rust_mut().messages.as_mut() {
            list.set_messages(found);
        }
    }

    pub(super) fn reload_labels(mut self: Pin<&mut Self>) {
        let labels = session::read(|a| organize::labels(&a.mailbox.db));
        self.as_mut().rust_mut().labels = list(labels.iter().map(|l| {
            map! { "id": l.id, "name": &l.name, "color": &l.color, "count": l.count }
        }));
        self.labels_changed();
    }

    pub(super) fn reload_counts(mut self: Pin<&mut Self>) {
        let counts = session::read(|a| {
            let count = |tag, unread| search::count(&a.mailbox.db, tag, unread);
            let outbox: i64 = a.mailbox.db.query_row("SELECT count(*) FROM outbox", (), |r| r.get(0))?;
            Ok(map! {
                "inbox": count(Tag::Inbox, true)?,
                "unverified": count(Tag::Unverified, false)?,
                "drafts": count(Tag::Drafts, false)?,
                "trash": count(Tag::Trash, false)?,
                "outbox": outbox,
            })
        });
        self.as_mut().rust_mut().counts = counts;
        self.counts_changed();
    }

    pub(crate) fn message_list(&self) -> *mut crate::qobjects::MessageListModel {
        self.messages.as_mut_ptr()
    }

    pub fn select_tag(self: Pin<&mut Self>, tag: &QString) {
        self.show_view(tag.clone(), 0);
    }

    pub fn select_label(self: Pin<&mut Self>, label_id: i64) {
        self.show_view(QString::default(), label_id);
    }

    fn show_view(mut self: Pin<&mut Self>, tag: QString, label: i64) {
        let mut this = self.as_mut().rust_mut();
        this.current_tag = tag;
        this.current_label_id = label;
        this.selected_message_id = 0;
        self.as_mut().view_changed();
        self.as_mut().reload_messages();
        self.reload_thread();
    }

    pub fn set_search(mut self: Pin<&mut Self>, text: &QString) {
        if *text != self.search_text {
            self.as_mut().rust_mut().search_text = text.clone();
            self.as_mut().view_changed();
            self.reload_messages();
        }
    }

    pub fn select_message(mut self: Pin<&mut Self>, id: i64) {
        self.as_mut().rust_mut().selected_message_id = id;
        if id != 0 && session::read(|a| Ok(search::detail(&a.mailbox.db, id)?.is_some_and(|m| m.unread))) {
            self.as_mut().mark_read(id, true);
        }
        self.reload_thread();
    }

    pub(super) fn reload_thread(mut self: Pin<&mut Self>) {
        let selected = self.selected_message_id;
        let thread = session::read(|a| {
            if selected == 0 || search::detail(&a.mailbox.db, selected)?.is_none() {
                return Ok(None);
            }
            let ids = search::thread(&a.mailbox.db, selected)?;
            ids.into_iter().map(|id| message(a, id)).collect::<mail::Result<Vec<_>>>().map(Some)
        });
        let mut this = self.as_mut().rust_mut();
        if thread.is_none() {
            this.selected_message_id = 0;
        }
        this.thread = list(thread.unwrap_or_default());
        self.selection_changed();
    }

    fn deselect(mut self: Pin<&mut Self>, id: i64) {
        if self.selected_message_id == id {
            self.as_mut().rust_mut().selected_message_id = 0;
        }
    }

    pub fn mark_read(self: Pin<&mut Self>, id: i64, read: bool) {
        self.write(|w| organize::mark_read(w, id, read));
    }

    pub fn trash(mut self: Pin<&mut Self>, id: i64) {
        if self.as_mut().write(|w| organize::trash(w, id, TrashReason::User)).is_some() {
            self.as_mut().deselect(id);
            self.say(&tr!("MailApp", "Moved to Trash."));
        }
    }

    pub fn restore(mut self: Pin<&mut Self>, id: i64) {
        if self.as_mut().write(|w| organize::restore(w, id)).is_some() {
            self.say(&tr!("MailApp", "Restored."));
        }
    }

    pub fn purge(mut self: Pin<&mut Self>, id: i64) {
        if self.as_mut().write(|w| organize::purge(w, id)).is_some() {
            self.deselect(id);
        }
    }

    pub fn archive(mut self: Pin<&mut Self>, id: i64, archived: bool) {
        if self.as_mut().write(|w| organize::archive(w, id, archived)).is_none() {
            return;
        }
        if archived && tag(&self.current_tag) == Some(Tag::Inbox) {
            self.as_mut().deselect(id);
        }
        self.say(&if archived { tr!("MailApp", "Archived.") } else { tr!("MailApp", "Moved to Inbox.") });
    }

    pub fn empty_trash(mut self: Pin<&mut Self>) {
        if self.as_mut().write(|w| organize::empty_trash(w)).is_some() {
            self.as_mut().rust_mut().selected_message_id = 0;
        }
    }

    pub fn accept(mut self: Pin<&mut Self>, addr: &QString) {
        let addr = addr.to_string();
        if let Some(released) = self.as_mut().write(|w| organize::accept(w, &addr)) {
            self.say(&trn!("MailApp", "Accepted %1. %n message(s) moved to the Inbox.", released, addr));
        }
    }

    pub fn block(mut self: Pin<&mut Self>, pattern: &QString) {
        let pattern = pattern.to_string();
        if self.as_mut().write(|w| contacts::block(w, &pattern)).is_some() {
            self.say(&tr!("MailApp", "Blocked %1. Their mail will go to Trash.", pattern));
        }
    }

    pub fn unblock(self: Pin<&mut Self>, pattern: &QString) {
        self.write(|w| contacts::unblock(w, &pattern.to_string()));
    }

    pub fn blocklist(&self) -> QStringList {
        strings(session::read(|a| contacts::blocklist(&a.mailbox.db)))
    }

    pub fn set_label(self: Pin<&mut Self>, message_id: i64, label_id: i64, on: bool) {
        self.write(|w| organize::set_label(w, message_id, label_id, on));
    }

    pub fn create_label(self: Pin<&mut Self>, name: &QString, color: &QString) -> i64 {
        let id = self.write(|w| organize::create_label(w, &name.to_string(), &color.to_string()));
        id.flatten().unwrap_or(0)
    }

    pub fn rename_label(self: Pin<&mut Self>, label_id: i64, name: &QString, color: &QString) {
        self.write(|w| organize::rename_label(w, label_id, &name.to_string(), &color.to_string()));
    }

    pub fn delete_label(mut self: Pin<&mut Self>, label_id: i64) {
        let deleted = self.as_mut().write(|w| organize::delete_label(w, label_id));
        if deleted.is_some() && self.current_label_id == label_id {
            self.show_view(QString::from(<&str>::from(Tag::Inbox)), 0);
        }
    }

    pub fn suggested_file_name(&self, message_id: i64, index: i32) -> QString {
        let name = session::read(|a| {
            let m = search::detail(&a.mailbox.db, message_id)?;
            Ok(m.and_then(|m| Some(plain_file_name(&m.attachments.get(usize::try_from(index).ok()?)?.filename))))
        });
        QString::from(&name.unwrap_or_default())
    }

    pub fn save_attachment(self: Pin<&mut Self>, message_id: i64, index: i32, dest: &QUrl) -> bool {
        let found = session::read(|a| {
            let m = search::detail(&a.mailbox.db, message_id)?;
            let file = m.and_then(|mut m| {
                let i = usize::try_from(index).ok()?;
                (i < m.attachments.len()).then(|| m.attachments.swap_remove(i))
            });
            Ok(file.map(|f| (a.mailbox.blobs.get(&f.blob), f.filename)))
        });
        let Some((data, name)) = found else { return false };
        // One whose data is gone is not saved as an empty file.
        let ok = data.is_some_and(|d| ffi::write_file(dest, &QByteArray::from(d.as_slice())));
        self.say(&if ok {
            tr!("MailApp", "Saved %1.", name)
        } else {
            tr!("MailApp", "Could not save the attachment.")
        });
        ok
    }

    pub fn message_source(&self, message_id: i64) -> Map {
        session::read(|a| {
            let mut out = map! {
                "subject": search::detail(&a.mailbox.db, message_id)?.map(|m| m.summary.subject).unwrap_or_default(),
                "fileName": export::file_name(&a.mailbox, message_id, "eml")?,
            };
            let source = export::source(&a.mailbox, message_id)?;
            let mut put = |key: &str, value| out.insert(QString::from(key), value);
            put("retained", source.is_some().variant());
            put("encrypted", source.as_ref().is_some_and(|s| s.encrypted).variant());
            let Some(source) = source else { return Ok(out) };
            put("original", String::from_utf8_lossy(&source.raw).into_owned().variant());
            put("outline", outline(&source.raw).variant());
            match &source.inner {
                Some(Ok(inner)) => {
                    put("decrypted", String::from_utf8_lossy(inner).into_owned().variant());
                    put("innerOutline", outline(inner).variant());
                }
                Some(Err(why)) => put("decryptError", why.variant()),
                None => {}
            }
            Ok(out)
        })
    }

    pub fn shorten_source(&self, text: &QString) -> QString {
        let marker = |bytes| {
            let size = locale::data_size(i64::try_from(bytes).unwrap_or(i64::MAX));
            tr!("Source", "[… %1 of encoded data …]", size)
        };
        QString::from(&source::shorten(&text.to_string(), marker))
    }

    pub fn export_info(&self, message_id: i64) -> Map {
        session::read(|a| {
            Ok(search::detail(&a.mailbox.db, message_id)?
                .map(|m| map! { "retained": m.raw_available, "encrypted": m.encrypted })
                .unwrap_or_default())
        })
    }

    pub fn save_message(self: Pin<&mut Self>, message_id: i64, dest: &QUrl, decrypted: bool) -> bool {
        let source = session::read(|a| export::source(&a.mailbox, message_id));
        let data = source.and_then(|s| if decrypted { s.decrypted_eml() } else { Some(s.raw) });
        let Some(data) = data.filter(|d| !d.is_empty()) else {
            self.say(&if decrypted {
                tr!("MailApp", "This message cannot be decrypted, or its original is no longer kept.")
            } else {
                tr!("MailApp", "The original of this message is no longer kept.")
            });
            return false;
        };
        self.save_file(dest, &data)
    }

    /// Writes a file the person chose, and says how it went.
    pub(super) fn save_file(self: Pin<&mut Self>, dest: &QUrl, data: &[u8]) -> bool {
        let ok = ffi::write_file(dest, &QByteArray::from(data));
        let name = ffi::file_name(dest);
        self.say(&if ok { tr!("MailApp", "Saved %1.", name) } else { tr!("MailApp", "Could not write %1.", name) });
        ok
    }

    pub fn suggested_eml_name(&self, message_id: i64) -> QString {
        QString::from(&session::read(|a| export::file_name(&a.mailbox, message_id, "eml")))
    }

    pub fn open_link(&self, url: &QString) {
        if let Some(url) = html::safe_href(&url.to_string()) {
            super::accounts::open_in_browser(&url);
        }
    }

    pub fn lifetime(&self, seconds: i32) -> QString {
        QString::from(&words::lifetime(i64::from(seconds)))
    }
}

fn outline(raw: &[u8]) -> List {
    list(source::outline(raw).into_iter().map(|n| {
        map! {
            "depth": n.depth,
            "type": n.mime_type,
            "encoding": n.encoding,
            "filename": n.filename,
            "size": locale::data_size(i64::try_from(n.size).unwrap_or(i64::MAX)),
        }
    }))
}

/// Everything a card in the reading pane shows.
fn message(a: &mut Account, id: i64) -> mail::Result<Map> {
    let Some(m) = search::detail(&a.mailbox.db, id)? else { return Ok(Map::default()) };
    let db = &a.mailbox.db;
    let (html, inline) = with_images(a, &m);
    let attachments = m.attachments.iter().enumerate().filter(|(i, _)| !inline.contains(i));
    let window = a.mailbox.config().get_int(config::UNVERIFIED_TRASH_DAYS)?;
    let held_days = m.held_at.filter(|_| window > 0).map_or(-1, |at| days_until(at + window * DAY_MS));
    let text = match &m.decrypt_error {
        Some(why) if m.undecryptable => words::undecryptable(why),
        _ => m.body_text.clone(),
    };
    let at = locale::local(m.date);
    let mut read_by = Vec::new();
    for r in &m.read_by {
        let known = contacts::get(db, &r.addr)?.map(|c| c.name).filter(|n| !n.is_empty());
        read_by.push(known.unwrap_or_else(|| r.addr.clone()));
    }
    let outgoing = m.direction == Direction::Outgoing;
    Ok(map! {
        "id": m.id,
        "from": words::name_of(&m.from),
        "fromAddr": &m.from.addr,
        "to": words::address_line(&m.to),
        "cc": words::address_line(&m.cc),
        "bcc": words::address_line(&m.bcc),
        "subject": if m.subject.is_empty() { tr!("MailApp", "(no subject)") } else { subject(&m) },
        "date": format!("{} {}", locale::long_date(at.date()), locale::short_time(at.time())),
        "shortDate": locale::list_date(m.date),
        "html": html,
        "text": text,
        "remoteBlocked": m.remote_blocked,
        "encrypted": m.encrypted,
        "signed": m.signed_by_sender,
        "verified": m.verified,
        "importance": m.importance,
        "attachments": list(attachments.map(|(i, f)| map! {
            "index": i,
            "name": &f.filename,
            "type": &f.mime_type,
            "size": locale::data_size(f.size),
        })),
        "undelivered": m.undelivered.join(", "),
        "held": m.held_at.is_some(),
        "heldDaysLeft": held_days,
        "trashed": m.trashed.is_some(),
        "trashReason": m.trashed.as_ref().map(|t| words::trash_reason(t.reason)).unwrap_or_default(),
        "purgeDays": m.trashed.as_ref().map_or(-1, |t| days_until(t.purge_at)),
        "archived": m.archived,
        "outgoing": outgoing,
        "state": m.state as i32,
        "rawAvailable": m.raw_available,
        "labels": list(m.labels.iter().map(|l| map! { "id": l.id, "name": &l.name, "color": &l.color })),
        "unread": m.unread,
        "receiptAsked": outgoing && !m.receipt_to.is_empty(),
        "readBy": read_by.join(", "),
        "invitation": invitation(db, &m)?,
        "structuredActive": structured::actionable(db, &m)?,
        "structured": cards(&m.structured),
        "disappear": disappears(&m),
    })
}

/// Its HTML with the images it carries (cid:), from the stored parts, and
/// which those are: they are not listed again as attachments.
fn with_images(a: &Account, m: &Detail) -> (String, Vec<usize>) {
    let mut html = m.body_html.clone();
    let mut shown = Vec::new();
    if html.is_empty() {
        return (html, shown);
    }
    let key = QString::from(&format!("{}-{}", a.id(), m.id));
    for (i, f) in m.attachments.iter().enumerate().filter(|(_, f)| !f.content_id.is_empty()) {
        let reference = format!("src=\"cid:{}\"", html::escape_html(&f.content_id));
        if !html.contains(&reference) {
            continue;
        }
        let Some(data) = a.mailbox.blobs.get(&f.blob) else { continue };
        let n = i32::try_from(i).unwrap_or(i32::MAX);
        let url = ffi::put_inline_image(&key, n, &QByteArray::from(data.as_slice()), &QString::from(&f.mime_type));
        if !url.is_empty() {
            html = html.replace(&reference, &format!("src=\"{url}\""));
            shown.push(i);
        }
    }
    (without_missing_images(&html), shown)
}

/// An image that names no part we can show becomes its alt text, as a remote
/// one does. The sanitizer wrote the tags, so their form is known.
fn without_missing_images(html: &str) -> String {
    const TAG: &str = "<img src=\"cid:";
    let mut out = String::with_capacity(html.len());
    let mut rest = html;
    while let Some(at) = rest.find(TAG) {
        let Some(end) = rest[at..].find('>') else { break };
        out.push_str(&rest[..at]);
        let tag = &rest[at..at + end];
        let alt = tag.split_once(" alt=\"").and_then(|(_, t)| t.split('"').next()).unwrap_or_default();
        if !alt.is_empty() {
            out += &format!("[{alt}]");
        }
        rest = &rest[at + end + 1..];
    }
    out + rest
}

/// Rounded up, in the largest whole unit: "in 3 hours", not "in 2 h 59".
fn disappears(m: &Detail) -> String {
    if m.trashed.is_some() || m.ephemeral_seconds <= 0 {
        return String::new();
    }
    let Some(at) = m.expires_at else {
        return tr!("MailApp", "disappears %1 after reading", words::lifetime(m.ephemeral_seconds));
    };
    let left = ((at - now_ms()) / 1000).max(60);
    let unit = match left {
        _ if left > 2 * 86400 => 86400,
        _ if left > 2 * 3600 => 3600,
        _ => 60,
    };
    tr!("MailApp", "disappears in %1", words::lifetime((left + unit - 1) / unit * unit))
}

fn invitation(db: &e3core::store::Database, m: &Detail) -> mail::Result<Map> {
    let Some(inv) = calendar::invitation(db, m)? else { return Ok(Map::default()) };
    let e = &inv.event;
    let can_add = m.is_settled() && inv.method != Some(Method::Reply) && !inv.outdated;
    Ok(map! {
        "method": inv.method.map(Method::name).unwrap_or_default().to_lowercase(),
        "uid": &e.uid,
        "title": &e.summary,
        "when": words::event_time(e.start, e.end, e.all_day),
        "where": &e.location,
        "description": &e.description,
        "url": &e.url,
        "recurrence": words::rule(&e.rrule),
        "organizer": e.organizer.as_ref().map(words::attendee_name).unwrap_or_default(),
        "attendees": attendee_list(&inv.attendees),
        "myStatus": inv.our_status.map(words::part_stat).unwrap_or_default(),
        "inCalendar": inv.in_calendar,
        "outdated": inv.outdated,
        "cancelled": inv.cancelled || e.status == Status::Cancelled,
        "mine": inv.organizer_is_self,
        "organizerIsSender": inv.organizer_is_sender,
        "active": calendar::actionable(db, m)?,
        "canAdd": can_add,
        "replyFrom": inv.reply.as_ref().map(words::attendee_name).unwrap_or_default(),
        "replyStatus": inv.reply.as_ref().map(|r| words::part_stat(r.partstat)).unwrap_or_default(),
    })
}

/// What the message says about bookings, orders and the like (ADR 0024).
fn cards(json: &str) -> List {
    let field = |label: String, value: &str| map! { "label": label, "value": value };
    list(structured::parse(json).iter().map(|item| {
        let mut fields = Vec::new();
        if let Some(start) = item.start {
            let mut when = locale::when(start, item.all_day);
            if let Some(end) = item.end {
                when += " – ";
                when += &locale::when(end, item.all_day);
            }
            fields.push(field(tr!("MailApp", "When"), &when));
        }
        if !item.place.is_empty() {
            fields.push(field(tr!("MailApp", "Where"), &item.place));
        }
        fields.extend(item.fields.iter().map(|(label, value)| field(words::structured_label(*label), value)));
        map! {
            "title": words::structured_title(item),
            "fields": fields,
            "calendar": item.start.is_some(),
            "link": &item.link,
        }
    }))
}

#[cfg(test)]
mod tests {
    use super::{plain_file_name, without_missing_images};

    #[test]
    fn images_that_are_missing() {
        let html = r#"<p>a<img src="cid:x@y" width="3" alt="A cat">b<img src="cid:z">c<img src="image://cid/1-2/0" alt="ok"></p>"#;
        assert_eq!(without_missing_images(html), r#"<p>a[A cat]bc<img src="image://cid/1-2/0" alt="ok"></p>"#);
        assert_eq!(without_missing_images("<img src=\"cid:"), "<img src=\"cid:");
    }

    #[test]
    fn no_paths_from_senders() {
        assert_eq!(plain_file_name("../../etc/passwd"), ".._.._etc_passwd");
        assert_eq!(plain_file_name(r"C:\x.exe"), "C:_x.exe");
    }
}
