// SPDX-License-Identifier: MPL-2.0
use super::mailbox::{Query, Result, Write};

/// Puts a message in the conversation its references name, never by subject,
/// and returns the thread's id.
pub(super) fn assign(
    w: &Write<'_>,
    msg: i64,
    message_id: &str,
    in_reply_to: &str,
    references: &[String],
    date: i64,
) -> Result<i64> {
    let ids = references.iter().map(String::as_str).chain([in_reply_to, message_id]).filter(|id| !id.is_empty());
    let mut threads = Vec::new();
    for id in ids.clone() {
        threads.extend(w.one::<i64>("SELECT thread_id FROM thread_refs WHERE message_id=?1", [id])?);
    }
    threads.sort_unstable();
    threads.dedup();
    let thread = match threads.split_first() {
        None => {
            w.run("INSERT INTO threads(last_activity) VALUES(?1)", [date])?;
            w.last_insert_rowid()
        }
        Some((&first, others)) => {
            // This message bridges threads that turn out to be one conversation.
            for other in others {
                w.run("UPDATE messages SET thread_id=?1 WHERE thread_id=?2", [first, *other])?;
                w.run("UPDATE thread_refs SET thread_id=?1 WHERE thread_id=?2", [first, *other])?;
                w.run("DELETE FROM threads WHERE id=?1", [other])?;
            }
            first
        }
    };
    for id in ids {
        w.run("INSERT OR REPLACE INTO thread_refs(message_id, thread_id) VALUES(?1, ?2)", (id, thread))?;
    }
    w.run("UPDATE messages SET thread_id=?1 WHERE id=?2", [thread, msg])?;
    w.run("UPDATE threads SET last_activity=max(last_activity, ?1) WHERE id=?2", [date, thread])?;
    Ok(thread)
}
