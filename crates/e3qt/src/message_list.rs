// SPDX-License-Identifier: MPL-2.0
use std::pin::Pin;

use cxx_qt::CxxQtType;
use cxx_qt_lib::{QByteArray, QHash, QHashPair_i32_QByteArray, QModelIndex, QVariant};
use e3core::mail::{Direction, Summary};

use crate::qobjects::MessageListModel;
use crate::value::{ToVariant, list};
use crate::{locale, words};

#[derive(Default)]
pub struct MessageListModelRust {
    items: Vec<Summary>,
}

/// In the order of their numbers, from Qt::UserRole + 1.
const ROLES: [&str; 16] = [
    "messageId",
    "from",
    "fromAddr",
    "to",
    "subject",
    "preview",
    "date",
    "unread",
    "encrypted",
    "signed",
    "verified",
    "importance",
    "hasAttachments",
    "labels",
    "outgoing",
    "state",
];
const FIRST_ROLE: i32 = 0x0101;

/// "(no subject)" for a message without one.
pub fn subject(m: &Summary) -> String {
    if m.subject.is_empty() { tr!("MessageListModel", "(no subject)") } else { m.subject.clone() }
}

fn field(m: &Summary, role: &str) -> QVariant {
    match role {
        "messageId" => m.id.variant(),
        "from" => words::name_of(&m.from).variant(),
        "fromAddr" => (&m.from.addr).variant(),
        "to" => m.to.iter().map(words::name_of).collect::<Vec<_>>().join(", ").variant(),
        "subject" => subject(m).variant(),
        "preview" => (&m.preview).variant(),
        "date" => locale::list_date(m.date).variant(),
        "unread" => m.unread.variant(),
        "encrypted" => m.encrypted.variant(),
        "signed" => m.signed_by_sender.variant(),
        "verified" => m.verified.variant(),
        "importance" => m.importance.variant(),
        "hasAttachments" => m.has_attachments.variant(),
        "labels" => list(m.labels.iter().map(|l| map! { "name": &l.name, "color": &l.color })).variant(),
        "outgoing" => (m.direction == Direction::Outgoing).variant(),
        "state" => (m.state as i32).variant(),
        _ => QVariant::default(),
    }
}

impl MessageListModel {
    pub fn length(&self) -> i32 {
        i32::try_from(self.items.len()).unwrap_or(i32::MAX)
    }

    pub fn row_count(&self, parent: &QModelIndex) -> i32 {
        if parent.is_valid() { 0 } else { self.length() }
    }

    pub fn data(&self, index: &QModelIndex, role: i32) -> QVariant {
        let row = usize::try_from(index.row()).ok().and_then(|r| self.items.get(r));
        let role = usize::try_from(role - FIRST_ROLE).ok().and_then(|r| ROLES.get(r));
        match (row, role) {
            (Some(m), Some(role)) => field(m, role),
            _ => QVariant::default(),
        }
    }

    pub fn role_names(&self) -> QHash<QHashPair_i32_QByteArray> {
        let mut out = QHash::default();
        for (n, name) in (FIRST_ROLE..).zip(ROLES) {
            out.insert(n, QByteArray::from(name));
        }
        out
    }

    pub fn index_of(&self, id: i64) -> i32 {
        self.items.iter().position(|m| m.id == id).and_then(|i| i32::try_from(i).ok()).unwrap_or(-1)
    }

    pub fn id_at(&self, row: i32) -> i64 {
        usize::try_from(row).ok().and_then(|r| self.items.get(r)).map_or(0, |m| m.id)
    }

    pub fn set_messages(mut self: Pin<&mut Self>, messages: Vec<Summary>) {
        self.as_mut().begin_reset_model();
        self.as_mut().rust_mut().items = messages;
        self.as_mut().end_reset_model();
        self.count_changed();
    }
}
