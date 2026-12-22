-- SPDX-License-Identifier: MPL-2.0
-- Migration 1. Never edit a migration that has shipped; add a new one.
--
-- Email-native: a message has its own recipient set and belongs to a thread,
-- never to a "chat".

CREATE TABLE config (
    key   TEXT PRIMARY KEY,
    value TEXT
);

CREATE TABLE messages (
    id              INTEGER PRIMARY KEY,
    message_id      TEXT NOT NULL UNIQUE,      -- RFC 5322 Message-ID, without <>
    direction       INTEGER NOT NULL,          -- 0 incoming, 1 outgoing
    state           INTEGER NOT NULL,          -- see MessageState
    subject         TEXT NOT NULL DEFAULT '',
    from_addr       TEXT NOT NULL DEFAULT '',
    from_name       TEXT NOT NULL DEFAULT '',
    reply_to        TEXT,
    date            INTEGER NOT NULL,          -- ms since epoch, from Date:
    received_at     INTEGER NOT NULL,
    in_reply_to     TEXT,
    body_text       TEXT NOT NULL DEFAULT '',
    body_html       TEXT,                      -- as received; sanitized when rendered
    preview         TEXT NOT NULL DEFAULT '',
    importance      INTEGER NOT NULL DEFAULT 0,-- -1 low, 0 normal, 1 high
    encrypted       INTEGER NOT NULL DEFAULT 0,
    decrypt_error   TEXT,                      -- set when it could not be decrypted here
    signed_fpr      TEXT,                      -- fingerprint of a valid signature
    verified        INTEGER NOT NULL DEFAULT 0,-- signer was a verified contact at receive
    has_attachments INTEGER NOT NULL DEFAULT 0,
    raw_blob        TEXT,                      -- retained original, see RawMime
    raw_expires_at  INTEGER,                   -- NULL keeps it forever
    thread_id       INTEGER,
    hidden          INTEGER NOT NULL DEFAULT 0,-- device-sync and other machine mail
    send_encryption INTEGER,                   -- composer padlock; NULL is auto
    unread          INTEGER NOT NULL DEFAULT 0,
    -- Where the sender asked a read receipt to go. Our own mail: our address,
    -- when we asked for one.
    mdn_to            TEXT,
    -- Disappearing mail: how long it lives once read (sent: once sent), and
    -- when it goes to Trash, once that is known.
    ephemeral_seconds INTEGER,
    expires_at        INTEGER,
    -- The JSON-LD and the text/calendar part a message carried, as received,
    -- read again when the message is shown (ADRs 0024, 0025).
    structured        TEXT,
    calendar          TEXT,
    cal_uid           TEXT,
    cal_method        TEXT
);
CREATE INDEX messages_date ON messages(date);
CREATE INDEX messages_thread ON messages(thread_id);
CREATE INDEX messages_expires ON messages(expires_at) WHERE expires_at IS NOT NULL;
CREATE INDEX messages_cal_uid ON messages(cal_uid) WHERE cal_uid IS NOT NULL;

CREATE TABLE recipients (
    msg_id INTEGER NOT NULL REFERENCES messages(id) ON DELETE CASCADE,
    kind   INTEGER NOT NULL,                   -- 0 to, 1 cc, 2 bcc
    idx    INTEGER NOT NULL,
    addr   TEXT NOT NULL,
    name   TEXT NOT NULL DEFAULT '',
    PRIMARY KEY (msg_id, kind, idx)
);
CREATE INDEX recipients_addr ON recipients(addr);

CREATE TABLE msg_refs (
    msg_id INTEGER NOT NULL REFERENCES messages(id) ON DELETE CASCADE,
    idx    INTEGER NOT NULL,
    ref    TEXT NOT NULL,
    PRIMARY KEY (msg_id, idx)
);

CREATE TABLE attachments (
    id         INTEGER PRIMARY KEY,
    msg_id     INTEGER NOT NULL REFERENCES messages(id) ON DELETE CASCADE,
    idx        INTEGER NOT NULL,
    filename   TEXT NOT NULL,
    mime_type  TEXT NOT NULL,
    size       INTEGER NOT NULL,
    blob       TEXT NOT NULL,
    content_id TEXT
);
CREATE INDEX attachments_msg ON attachments(msg_id);

-- Threads group by reference chain only, never by subject.
CREATE TABLE threads (
    id            INTEGER PRIMARY KEY,
    last_activity INTEGER NOT NULL
);
CREATE TABLE thread_refs (
    message_id TEXT PRIMARY KEY,
    thread_id  INTEGER NOT NULL REFERENCES threads(id) ON DELETE CASCADE
);

-- Tags. System rows (Archive, Trash, Unverified) are stored because each is a
-- user decision or carries a deadline; Inbox, Sent and Drafts are derived.
CREATE TABLE labels (
    id        INTEGER PRIMARY KEY,
    name      TEXT NOT NULL,
    name_norm TEXT NOT NULL UNIQUE,
    color     TEXT NOT NULL DEFAULT '',
    system    INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE msg_labels (
    msg_id   INTEGER NOT NULL REFERENCES messages(id) ON DELETE CASCADE,
    label_id INTEGER NOT NULL REFERENCES labels(id) ON DELETE CASCADE,
    PRIMARY KEY (msg_id, label_id)
);

-- Trash is the only place that destroys mail on a timer.
CREATE TABLE trashed (
    msg_id     INTEGER PRIMARY KEY REFERENCES messages(id) ON DELETE CASCADE,
    trashed_at INTEGER NOT NULL,
    purge_at   INTEGER NOT NULL,
    reason     INTEGER NOT NULL                -- see TrashReason
);
-- Mail from strangers waits here. The deadline is held_at plus the setting
-- read at sweep time, deliberately not stored.
CREATE TABLE held (
    msg_id  INTEGER PRIMARY KEY REFERENCES messages(id) ON DELETE CASCADE,
    held_at INTEGER NOT NULL
);

CREATE TABLE contacts (
    id             INTEGER PRIMARY KEY,
    addr           TEXT NOT NULL UNIQUE,       -- normalised: lower case
    name           TEXT NOT NULL DEFAULT '',
    origin         INTEGER NOT NULL DEFAULT 0, -- see ContactOrigin
    fingerprint    TEXT,                       -- current key, if any
    verified       INTEGER NOT NULL DEFAULT 0, -- SecureJoin completed
    prefer_encrypt INTEGER NOT NULL DEFAULT 0, -- Autocrypt prefer-encrypt=mutual
    key_seen_at    INTEGER,                    -- Date of the message the key came from
    last_seen      INTEGER,
    organization   TEXT NOT NULL DEFAULT '',
    title          TEXT NOT NULL DEFAULT '',
    notes          TEXT NOT NULL DEFAULT '',
    birthday       TEXT NOT NULL DEFAULT '',   -- YYYY-MM-DD or --MM-DD
    -- A person's say on whether mail from someone is trusted: NULL leaves it
    -- to the rule (in the address book, or verified), 1 trusts, 0 does not.
    trust          INTEGER
);

CREATE TABLE keys (
    fingerprint TEXT PRIMARY KEY,
    data        BLOB NOT NULL,                 -- binary transferable key
    secret      INTEGER NOT NULL DEFAULT 0,
    created_at  INTEGER NOT NULL
);

CREATE TABLE contact_policy (
    contact_id      INTEGER PRIMARY KEY REFERENCES contacts(id) ON DELETE CASCADE,
    encryption_mode INTEGER                    -- NULL inherits the account mode
);

CREATE TABLE blocklist (
    pattern_norm TEXT PRIMARY KEY,
    pattern      TEXT NOT NULL,
    created_at   INTEGER NOT NULL
);

-- Recipients who were addressed but did not get the message, for want of a key.
CREATE TABLE undelivered (
    msg_id INTEGER NOT NULL REFERENCES messages(id) ON DELETE CASCADE,
    addr   TEXT NOT NULL,
    PRIMARY KEY (msg_id, addr)
);

-- What the server holds. remote_key is "imap:<uidvalidity>:<uid>" or
-- "pop3:<uidl>". Mail that was already on the server the first time this
-- account looked is preexisting and is never deleted: retention is not
-- retroactive.
CREATE TABLE server_msgs (
    remote_key  TEXT PRIMARY KEY,
    first_seen  INTEGER NOT NULL,
    msg_id      INTEGER,
    preexisting INTEGER NOT NULL DEFAULT 0,
    deleted     INTEGER NOT NULL DEFAULT 0
);

CREATE TABLE outbox (
    id           INTEGER PRIMARY KEY,
    msg_id       INTEGER NOT NULL REFERENCES messages(id) ON DELETE CASCADE,
    raw          BLOB NOT NULL,
    mail_from    TEXT NOT NULL,
    rcpts        TEXT NOT NULL,                -- newline separated
    attempts     INTEGER NOT NULL DEFAULT 0,
    next_attempt INTEGER NOT NULL DEFAULT 0,
    last_error   TEXT
);

-- Replicated operation log: every user-visible change, stamped with a hybrid
-- logical clock, so another device can replay it (multi-client sync).
CREATE TABLE ops (
    id      INTEGER PRIMARY KEY,
    device  TEXT NOT NULL,
    seq     INTEGER NOT NULL,
    hlc     INTEGER NOT NULL,
    kind    TEXT NOT NULL,
    payload TEXT NOT NULL,
    -- What an op competes with: ops with the same key are last-writer-wins by
    -- (hlc, device). NULL for ops that only ever add. See oplog::merge_key.
    mkey    TEXT,
    UNIQUE (device, seq)
);
CREATE INDEX ops_mkey ON ops(mkey, hlc);
CREATE INDEX ops_hlc ON ops(hlc);

-- Archive is a reserved label; Trash and Unverified have tables of their own
-- because they carry deadlines.
INSERT INTO labels(name, name_norm, system) VALUES ('Archive', 'archive', 1);

CREATE VIRTUAL TABLE msg_fts USING fts5(
    subject, body, people,
    tokenize = 'unicode61 remove_diacritics 2'
);

-- Message-IDs purged here or on another device. A tombstone outranks every
-- later op and every re-download.
CREATE TABLE tombstones (
    message_id TEXT PRIMARY KEY,
    purged_at  INTEGER NOT NULL
);

-- The other devices paired with this one. Empty is the single-device case.
CREATE TABLE devices (
    id        TEXT PRIMARY KEY,
    name      TEXT NOT NULL DEFAULT '',
    paired_at INTEGER NOT NULL,
    last_seen INTEGER,
    -- Its Iroh endpoint id (its public key), where it was last reached, and
    -- the op versions it last said it holds (for the mailbox fallback).
    node_id   TEXT,
    addr      TEXT,
    have_json TEXT
);
CREATE UNIQUE INDEX devices_node ON devices(node_id) WHERE node_id IS NOT NULL;

-- Which device has stored which server message. The server copy is deleted
-- only once every paired device is here (ADR 0013).
CREATE TABLE server_acks (
    remote_key TEXT NOT NULL,
    device     TEXT NOT NULL,
    PRIMARY KEY (remote_key, device)
);

CREATE TABLE contact_phones (
    contact_id INTEGER NOT NULL REFERENCES contacts(id) ON DELETE CASCADE,
    idx        INTEGER NOT NULL,
    label      TEXT NOT NULL DEFAULT '',   -- mobile | work | home | other
    number     TEXT NOT NULL,
    PRIMARY KEY (contact_id, idx)
);

-- Our invites: the tokens a QR code carries. Kept until revoked.
CREATE TABLE sj_invites (
    invitenumber TEXT PRIMARY KEY,
    authcode     TEXT NOT NULL,
    created_at   INTEGER NOT NULL,
    revoked      INTEGER NOT NULL DEFAULT 0
);
-- Invites we scanned, one per inviter address.
CREATE TABLE sj_joins (
    addr         TEXT PRIMARY KEY,
    name         TEXT NOT NULL DEFAULT '',
    fpr          TEXT NOT NULL,
    invitenumber TEXT NOT NULL,
    authcode     TEXT NOT NULL,
    state        INTEGER NOT NULL,         -- 1 requested, 2 token sent, 3 confirmed, -1 timed out
    started_at   INTEGER NOT NULL
);

-- Read receipts that came back for our own mail.
CREATE TABLE receipts (
    msg_id INTEGER NOT NULL REFERENCES messages(id) ON DELETE CASCADE,
    addr   TEXT NOT NULL,
    at     INTEGER NOT NULL,
    PRIMARY KEY (msg_id, addr)
);

-- The calendar (ADR 0025): events named by their iCalendar UID on every device.
CREATE TABLE events (
    id           INTEGER PRIMARY KEY,
    uid          TEXT NOT NULL UNIQUE,
    summary      TEXT NOT NULL DEFAULT '',
    description  TEXT NOT NULL DEFAULT '',
    location     TEXT NOT NULL DEFAULT '',
    url          TEXT NOT NULL DEFAULT '',
    start_ms     INTEGER NOT NULL,            -- UTC
    end_ms       INTEGER NOT NULL,            -- exclusive; all-day: the midnight after the last day
    all_day      INTEGER NOT NULL DEFAULT 0,
    tzid         TEXT NOT NULL DEFAULT '',    -- the IANA zone recurrence follows; '' for UTC
    rrule        TEXT NOT NULL DEFAULT '',    -- the RRULE value, or ''
    exdates      TEXT NOT NULL DEFAULT '[]',  -- JSON array of occurrence starts, UTC ms
    organizer    TEXT NOT NULL DEFAULT '',    -- normalised address; '' for an event without attendees
    organizer_name TEXT NOT NULL DEFAULT '',
    sequence     INTEGER NOT NULL DEFAULT 0,
    status       INTEGER NOT NULL DEFAULT 0,  -- 0 confirmed, 1 tentative, 2 cancelled
    reminder_min INTEGER,                     -- NULL: none
    source_mid   TEXT,                        -- Message-ID of the invitation it came from
    stamp_ms     INTEGER NOT NULL DEFAULT 0,  -- DTSTAMP
    updated_ms   INTEGER NOT NULL
);
CREATE INDEX events_start ON events(start_ms);
CREATE TABLE event_attendees (
    event_id   INTEGER NOT NULL REFERENCES events(id) ON DELETE CASCADE,
    addr       TEXT NOT NULL,
    name       TEXT NOT NULL DEFAULT '',
    partstat   INTEGER NOT NULL DEFAULT 0,    -- 0 needs action, 1 accepted, 2 tentative, 3 declined
    replied_ms INTEGER,                       -- DTSTAMP of the newest answer seen, or when we answered
    PRIMARY KEY (event_id, addr)
);
-- Reminders this device has shown, so a restart does not show them again.
CREATE TABLE reminders_shown (
    uid           TEXT NOT NULL,
    occurrence_ms INTEGER NOT NULL,
    PRIMARY KEY (uid, occurrence_ms)
);
