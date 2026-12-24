// SPDX-License-Identifier: MPL-2.0
//! Records every user-visible change as an operation, so another device of
//! the same user can replay it (ADR 0013). Ops name messages by Message-ID,
//! never by local row id, which differs between devices.

use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use super::{Config, Result, Tx, config};
use crate::util::hlc::Hlc;

pub type Payload = Map<String, Value>;

/// One entry of the op-log, as stored and as sent to other devices.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Op {
    pub device: String,
    pub seq: i64,
    pub hlc: i64,
    pub kind: String,
    pub payload: Payload,
}

pub mod kind {
    pub const MESSAGE_ADDED: &str = "msg.add";
    pub const READ_STATE: &str = "msg.read";
    pub const LABEL_ADD: &str = "label.add";
    pub const LABEL_REMOVE: &str = "label.remove";
    pub const LABEL_DEFINE: &str = "label.define";
    pub const LABEL_RENAME: &str = "label.rename";
    pub const LABEL_DELETE: &str = "label.delete";
    pub const TRASH: &str = "msg.trash";
    pub const RESTORE: &str = "msg.restore";
    pub const PURGE: &str = "msg.purge";
    pub const ACCEPT: &str = "contact.accept";
    pub const BLOCK: &str = "block.add";
    pub const UNBLOCK: &str = "block.remove";
    pub const CONTACT_EDIT: &str = "contact.edit";
    pub const CONTACT_POLICY: &str = "contact.policy";
    pub const CONTACT_VERIFY: &str = "contact.verify";
    pub const CONTACT_DETAILS: &str = "contact.details";
    pub const CONTACT_REMOVE: &str = "contact.remove";
    pub const KEY_LEARNED: &str = "key.learned";
    pub const SERVER_ACK: &str = "server.ack";
    pub const SETTING: &str = "config.set";
    pub const DEVICE_PAIR: &str = "device.pair";
    pub const DEVICE_UNPAIR: &str = "device.unpair";
    pub const SECURE_JOIN_INVITE: &str = "sj.invite";
    pub const SECURE_JOIN_JOIN: &str = "sj.join";
    pub const CONTACT_TRUST: &str = "contact.trust";
    pub const RECEIPT_SENT: &str = "mdn.sent";
    pub const CALENDAR_EVENT: &str = "cal.event";
    pub const CALENDAR_REMOVE: &str = "cal.remove";
}

/// Builds an op's payload: `payload!{"mid": mid, "read": true}`.
#[macro_export]
macro_rules! payload {
    ($($key:literal : $value:expr),* $(,)?) => {{
        #[allow(unused_mut)]
        let mut map = serde_json::Map::new();
        $(map.insert($key.to_owned(), serde_json::json!($value));)*
        map
    }};
}

/// This device's end of the log.
#[derive(Debug, Clone)]
pub struct OpLog {
    device: String,
}

impl OpLog {
    /// Takes the device's id, or gives it one.
    pub fn open(conn: &Connection) -> Result<Self> {
        let config = Config::new(conn);
        let mut device = config.get(config::DEVICE_ID)?;
        if device.is_empty() {
            device = uuid::Uuid::new_v4().to_string();
            config.set(config::DEVICE_ID, &device)?;
        }
        Ok(Self { device })
    }

    pub fn device_id(&self) -> &str {
        &self.device
    }

    /// Records a change made in the same transaction, and returns the op's
    /// sequence number.
    pub fn record(&self, tx: &Tx<'_>, kind: &str, payload: &Payload) -> Result<i64> {
        // Past every op in the log, including those another connection wrote
        // or another device sent, so a local change always outranks what it
        // saw. The transaction holds the write lock, so nothing comes between.
        let last: i64 = tx.prepare_cached("SELECT coalesce(max(hlc), 0) FROM ops")?.query_row([], |r| r.get(0))?;
        let hlc = Hlc::new(last).now();
        let seq: i64 = tx
            .prepare_cached("SELECT coalesce(max(seq), 0) + 1 FROM ops WHERE device=?1")?
            .query_row([&self.device], |r| r.get(0))?;
        tx.prepare_cached("INSERT INTO ops(device, seq, hlc, kind, payload, mkey) VALUES(?1, ?2, ?3, ?4, ?5, ?6)")?
            .execute((&self.device, seq, hlc, kind, serde_json::to_string(payload)?, merge_key(kind, payload)))?;
        Ok(seq)
    }
}

/// What an op competes with: of all ops with the same key, the one with the
/// highest (hlc, device) wins. None for ops that only ever add. Computed from
/// kind and payload on every device, never taken from the wire.
pub fn merge_key(kind: &str, payload: &Payload) -> Option<String> {
    let s = |field: &str| payload.get(field).and_then(Value::as_str).unwrap_or_default();
    Some(match kind {
        kind::READ_STATE => format!("read:{}", s("mid")),
        kind::TRASH | kind::RESTORE => format!("trash:{}", s("mid")),
        kind::LABEL_ADD | kind::LABEL_REMOVE => format!("label:{}:{}", s("mid"), s("label").to_lowercase()),
        kind::LABEL_DEFINE | kind::LABEL_RENAME | kind::LABEL_DELETE => {
            format!("labeldef:{}", s("name").to_lowercase())
        }
        kind::BLOCK | kind::UNBLOCK => format!("block:{}", s("pattern")),
        kind::ACCEPT => format!("caccept:{}", s("addr")),
        kind::CONTACT_EDIT => format!("cname:{}", s("addr")),
        kind::CONTACT_POLICY => format!("cpolicy:{}", s("addr")),
        kind::CONTACT_VERIFY => format!("cverify:{}", s("addr")),
        kind::CONTACT_DETAILS => format!("cdetail:{}", s("addr")),
        kind::CONTACT_REMOVE => format!("cremove:{}", s("addr")),
        kind::SETTING => format!("cfg:{}", s("key")),
        kind::DEVICE_PAIR | kind::DEVICE_UNPAIR => format!("device:{}", s("device")),
        kind::CONTACT_TRUST => format!("ctrust:{}", s("addr")),
        kind::RECEIPT_SENT => format!("mdn:{}", s("mid")),
        kind::SECURE_JOIN_INVITE => format!("sjinvite:{}", s("i")),
        kind::SECURE_JOIN_JOIN => format!("sjjoin:{}", s("addr")),
        kind::CALENDAR_EVENT => format!("cal:{}", s("uid")),
        kind::CALENDAR_REMOVE => format!("calremove:{}", s("uid")),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::seal::Key;
    use crate::store::Database;

    #[test]
    fn ops_are_numbered_and_ordered_across_connections() {
        let dir = tempfile::tempdir().unwrap();
        let (path, key) = (dir.path().join("mail.db"), Key::random());
        let mut ui = Database::open(&path, &key).unwrap();
        let mut worker = Database::open(&path, &key).unwrap();
        let log = OpLog::open(&ui).unwrap();
        assert_eq!(OpLog::open(&worker).unwrap().device_id(), log.device_id());

        for i in 1..=6 {
            let db = if i % 2 == 0 { &mut ui } else { &mut worker };
            let tx = db.transaction().unwrap();
            assert_eq!(log.record(&tx, kind::READ_STATE, &payload! {"mid": "a@b", "read": true}).unwrap(), i);
            tx.commit().unwrap();
        }
        let hlcs: Vec<i64> = ui
            .prepare("SELECT hlc FROM ops ORDER BY seq")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        assert!(hlcs.is_sorted_by(|a, b| a < b), "{hlcs:?}");
    }

    #[test]
    fn a_local_op_outranks_one_from_a_device_whose_clock_is_ahead() {
        let dir = tempfile::tempdir().unwrap();
        let mut db = Database::open(&dir.path().join("mail.db"), &Key::random()).unwrap();
        let log = OpLog::open(&db).unwrap();
        let ahead = (crate::util::now_ms() + 86_400_000) << 16;
        db.execute("INSERT INTO ops(device, seq, hlc, kind, payload) VALUES('other', 1, ?1, 'x', '{}')", [ahead])
            .unwrap();
        let tx = db.transaction().unwrap();
        assert_eq!(log.record(&tx, kind::PURGE, &payload! {"mid": "a@b"}).unwrap(), 1);
        tx.commit().unwrap();
        let hlc: i64 = db.query_row("SELECT hlc FROM ops WHERE device=?1", [log.device_id()], |r| r.get(0)).unwrap();
        assert_eq!(hlc, ahead + 1);
    }

    #[test]
    fn an_op_rolls_back_with_its_change() {
        let dir = tempfile::tempdir().unwrap();
        let mut db = Database::open(&dir.path().join("mail.db"), &Key::random()).unwrap();
        let log = OpLog::open(&db).unwrap();
        let tx = db.transaction().unwrap();
        log.record(&tx, kind::PURGE, &payload! {}).unwrap();
        drop(tx);
        let n: i64 = db.query_row("SELECT count(*) FROM ops", [], |r| r.get(0)).unwrap();
        assert_eq!(n, 0);
    }

    #[test]
    fn merge_keys() {
        let key = |k, p: Payload| merge_key(k, &p);
        // Opposite changes to one thing compete.
        assert_eq!(key(kind::TRASH, payload! {"mid": "a"}), key(kind::RESTORE, payload! {"mid": "a"}));
        assert_eq!(
            key(kind::LABEL_ADD, payload! {"mid": "a", "label": "Work"}).unwrap(),
            key(kind::LABEL_REMOVE, payload! {"mid": "a", "label": "WORK"}).unwrap()
        );
        assert_eq!(key(kind::DEVICE_PAIR, payload! {"device": "d"}).as_deref(), Some("device:d"));
        assert_eq!(key(kind::CALENDAR_EVENT, payload! {"uid": "u"}).as_deref(), Some("cal:u"));
        // Ops that only add compete with nothing.
        assert_eq!(key(kind::MESSAGE_ADDED, payload! {"mid": "a"}), None);
        assert_eq!(key(kind::PURGE, payload! {"mid": "a"}), None);
    }
}
