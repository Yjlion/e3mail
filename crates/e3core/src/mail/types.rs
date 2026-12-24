// SPDX-License-Identifier: MPL-2.0
use rusqlite::types::{Assign, FromSql, FromSqlError, FromSqlResult, ToSql, ValueRef};
use strum::FromRepr;

use crate::mime::Address;

/// Enums stored as their number.
macro_rules! stored {
    ($($t:ty),*) => {$(
        impl ToSql for $t {
            fn to_sql(&self, a: Assign<'_>) -> rusqlite::Result<()> {
                (*self as i64).to_sql(a)
            }
        }
        impl FromSql for $t {
            fn column_result(v: ValueRef<'_>) -> FromSqlResult<Self> {
                let n = v.as_i64()?;
                Self::from_repr(n).ok_or(FromSqlError::OutOfRange(n))
            }
        }
    )*};
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, FromRepr)]
#[repr(i64)]
pub enum Direction {
    #[default]
    Incoming = 0,
    Outgoing = 1,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, FromRepr)]
#[repr(i64)]
pub enum MessageState {
    #[default]
    Received = 0,
    Draft = 10,
    /// Queued in the outbox.
    Pending = 11,
    Sent = 12,
    Failed = 13,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, FromRepr)]
#[repr(i64)]
pub enum TrashReason {
    /// Thrown away by hand.
    #[default]
    User = 0,
    /// A disappearing message's time came.
    Expired = 1,
    /// Waited in Unverified past its window.
    Unaccepted = 2,
    /// The sender is on the blocklist.
    Blocked = 3,
    /// Unencrypted mail arriving under strict mode.
    Cleartext = 4,
}

impl TrashReason {
    /// Placed by a rule, from state every device has: each device gets there
    /// alone, so it is not recorded (ADR 0013).
    pub fn is_derived(self) -> bool {
        matches!(self, Self::Blocked | Self::Cleartext | Self::Unaccepted)
    }
}

/// The strictest wins when several apply to one message.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default, FromRepr)]
#[repr(i64)]
pub enum EncryptionMode {
    Lenient = 0,
    #[default]
    Opportunistic = 1,
    Strict = 2,
}

/// The composer's padlock, per message.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, FromRepr)]
#[repr(i64)]
pub enum SendEncryption {
    #[default]
    Auto = 0,
    Required = 1,
    Plaintext = 2,
}

/// How a contact came to be known. Higher is more deliberate; a contact only
/// ever moves up.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default, FromRepr)]
#[repr(i64)]
pub enum ContactOrigin {
    #[default]
    Unknown = 0,
    /// Seen alongside us in To or Cc.
    IncomingCopy = 5,
    /// Wrote to us.
    IncomingFrom = 10,
    /// We wrote to them.
    Outgoing = 20,
    /// Added or accepted by hand.
    Manual = 30,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, FromRepr)]
#[repr(i64)]
pub enum RecipientKind {
    To = 0,
    Cc = 1,
    Bcc = 2,
}

stored!(Direction, MessageState, TrashReason, EncryptionMode, SendEncryption, ContactOrigin, RecipientKind);

/// The system tags.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, Default, strum::EnumString, strum::IntoStaticStr, strum::EnumIter,
)]
#[strum(serialize_all = "lowercase")]
pub enum Tag {
    #[default]
    Inbox,
    Unverified,
    Sent,
    Drafts,
    Archive,
    Trash,
    All,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Label {
    pub id: i64,
    pub name: String,
    pub color: String,
    pub count: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Summary {
    pub id: i64,
    pub thread_id: i64,
    pub direction: Direction,
    pub state: MessageState,
    pub from: Address,
    pub to: Vec<Address>,
    pub subject: String,
    pub preview: String,
    pub date: i64,
    pub unread: bool,
    pub encrypted: bool,
    pub signed_by_sender: bool,
    pub verified: bool,
    /// -1 low, 0 normal, 1 high.
    pub importance: i32,
    pub has_attachments: bool,
    /// Encrypted, and it could not be read on this device: there is no text.
    pub undecryptable: bool,
    /// Not the system ones.
    pub labels: Vec<Label>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AttachmentInfo {
    pub id: i64,
    pub filename: String,
    pub mime_type: String,
    pub size: i64,
    pub blob: String,
    /// Without `<>`; set for parts the HTML can show inline (`cid:`).
    pub content_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Trashed {
    pub reason: TrashReason,
    pub purge_at: i64,
}

/// Someone read a message of ours.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Receipt {
    pub addr: String,
    pub at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Detail {
    pub summary: Summary,
    pub message_id: String,
    pub in_reply_to: String,
    pub references: Vec<String>,
    pub cc: Vec<Address>,
    pub bcc: Vec<Address>,
    pub reply_to: String,
    /// Why it could not be decrypted, for a person who can read such things.
    pub decrypt_error: Option<String>,
    pub body_text: String,
    /// Sanitized, or empty for text/plain mail.
    pub body_html: String,
    pub remote_blocked: usize,
    pub attachments: Vec<AttachmentInfo>,
    /// Addressed, but refused by the server.
    pub undelivered: Vec<String>,
    pub raw_available: bool,
    /// None: kept forever, if available.
    pub raw_expires_at: Option<i64>,
    pub trashed: Option<Trashed>,
    pub held_at: Option<i64>,
    pub archived: bool,
    pub send_encryption: SendEncryption,
    /// Where the sender asked a read receipt to go; on our own mail, us.
    pub receipt_to: String,
    pub read_by: Vec<Receipt>,
    /// Disappearing mail: its lifetime once read, 0 when it is kept.
    pub ephemeral_seconds: i64,
    /// When it goes, once that is known.
    pub expires_at: Option<i64>,
    /// JSON-LD the message carried (ADR 0024), or empty.
    pub structured: String,
    /// The text/calendar part it carried (ADR 0025), as received.
    pub calendar: String,
    pub cal_uid: String,
    pub cal_method: String,
}

impl Detail {
    /// Arrived, and neither waiting in Unverified nor thrown away: only then
    /// may what it carries be acted on.
    pub fn is_settled(&self) -> bool {
        self.direction == Direction::Incoming && self.held_at.is_none() && self.trashed.is_none()
    }
}

impl std::ops::Deref for Detail {
    type Target = Summary;
    fn deref(&self) -> &Summary {
        &self.summary
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Phone {
    /// mobile, work, home or other.
    pub label: String,
    pub number: String,
}

impl Phone {
    pub fn new(label: impl Into<String>, number: impl Into<String>) -> Self {
        Self { label: label.into(), number: number.into() }
    }
}

/// What the address book holds about someone beyond their name.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ContactDetails {
    pub organization: String,
    pub title: String,
    pub notes: String,
    /// YYYY-MM-DD, or --MM-DD without a year.
    pub birthday: String,
    pub phones: Vec<Phone>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Contact {
    pub id: i64,
    pub addr: String,
    pub name: String,
    pub details: ContactDetails,
    pub origin: ContactOrigin,
    /// Of their current key, or empty.
    pub fingerprint: String,
    pub verified: bool,
    pub prefer_encrypt: bool,
    pub blocked: bool,
    pub encryption_override: Option<EncryptionMode>,
    /// Set by hand: overrides the rule either way.
    pub trust: Option<bool>,
    pub last_seen: Option<i64>,
}

impl Contact {
    pub fn is_known(&self) -> bool {
        self.verified || self.origin >= ContactOrigin::Outgoing
    }
}

/// What the composer hands the engine.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Draft {
    /// The stored draft this updates or sends.
    pub id: Option<i64>,
    pub to: Vec<Address>,
    pub cc: Vec<Address>,
    pub bcc: Vec<Address>,
    pub subject: String,
    pub text: String,
    /// Already through the composer's whitelist.
    pub html: String,
    pub attachments: Vec<crate::mime::Attachment>,
    pub in_reply_to: Option<i64>,
    pub importance: i32,
    pub encryption: SendEncryption,
    pub request_receipt: bool,
    /// 0: kept.
    pub ephemeral_seconds: i64,
    /// An invitation (ADR 0025), made by `calendar` and never by the
    /// composer: the iCalendar text, its method and the JSON-LD beside it.
    pub calendar: String,
    pub calendar_method: String,
    pub structured: String,
}
