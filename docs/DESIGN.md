# e3mail — Design

## What and why

eeemail showed that Delta Chat's ideas — Autocrypt, QR verification, a local
mailbox fed by a server used only as a spool — make a good *classic* email
client. It got there by forking Delta Chat's Rust engine, and spent much of its
effort working around the engine being a chat engine: messages belonged to
chats, not recipient sets, there was no Cc, and no way to receive anything but
IMAP.

e3mail keeps the ideas and writes the engine for email from the start: first
in C++ on Qt, and since v0.5 in Rust under the same Qt app
([ADR 0026](adr/0026-rust-engine-qml-through-cxx-qt.md)). Owning the transport also means POP3 support, which a download-and-delete
mailbox suits naturally.

## Architecture

```
crates/e3core/        the whole engine, without Qt
  util/               data directory and portable mode, hybrid logical clock
  store/              SQLCipher, migrations, config, sealed blobs, op-log
  mime/               parsing and building, HTML sanitizer
  net/                SMTP, IMAP, POP3, TLS with pinning, OAuth
  crypto/             OpenPGP on Sequoia, Autocrypt headers, sealing
  mail/               ingest, compose, policy, threading, tags, search, contacts, calendar, housekeeping
  sync/               replaying ops, the session between devices, Iroh
  backup/             the format, and the places it can go
  engine/             accounts, mail worker, devices, pairing, secrets, finding server settings
crates/e3-cli/        e3mail-cli, a headless driver for the same engine
crates/e3qt/          what the QML sees: cxx-qt objects, and words for what the engine reports
crates/e3android/     what the engine asks of Android
crates/e3-testsupport/ the fake mail, OAuth and cloud servers
src/app/              the QML app, and the C++ that only Qt needs
tests/                Qt Test suites for that C++ and QML
server/compose        Postfix + Dovecot test server (IMAP and POP3, TLS)
packaging/            desktop file, icons, AppImage script, Android's Java
```

The engine is a library with no GUI dependency. The app, the CLI and the tests
call the same code in-process, so nothing the app does goes untested for want
of a separate IPC path. eeemail's desktop app ran its engine over IPC that no
test reached, and twice shipped with that path broken.

### Threads

Each account has a **task on tokio's runtime** ([ADR 0029](adr/0029-async-protocol-code-on-tokio.md))
with its own database connection and keyring. It sends the outbox, fetches
(IMAP IDLE, or POP3 polling), applies server retention and runs housekeeping.
The engine itself lives on the UI thread, with a second connection for reading
and composing. They meet in SQLite (WAL mode) and in the engine's events, which
`crates/e3qt` turns into signals through Qt's event queue. Keys live in the
database and are loaded into each keyring on demand.

### The data model

Messages are email-native: each has its own recipient set (To, Cc and Bcc,
with Bcc never written to a header), its own subject, and a thread derived from
`References` and `In-Reply-To`, never from the subject. See
`crates/e3core/src/store/schema_001.sql`; every table is commented.

System tags are not all stored. Inbox, Sent and Drafts are *derived* from
direction, state and the absence of other tags. Archive is a reserved label,
and Trash and Unverified have tables of their own because each carries a
deadline. Every list view is one `SearchQuery`.

### Receive

`mail::ingest::process` takes one raw message to one stored message in one
transaction:

1. Parse. If the message is PGP/MIME, decrypt it and let RFC 9788 protected
   headers win over the outer ones.
2. Deduplicate by Message-ID.
3. Record contacts, learn the sender's Autocrypt key (unverified) and gossiped
   keys (never overriding a key the person sent themselves), and check the
   signature, re-verifying if this message is what taught us the key.
4. Store bodies, recipients, attachments and the retained original. Thread and
   index it.
5. Decide where it lands. A blocked sender goes to Trash, cleartext under
   strict mode goes to Trash, and a stranger goes to Unverified.

### Send

`mail::compose::queue` evaluates the policy, renders the message (encrypting to
every recipient and to ourselves, with an Autocrypt header outside and gossip
inside), stores it as Pending and puts it in the outbox. Writing to someone
makes them known, which releases any of their mail held in Unverified.

**Opportunistic encryption means all or nothing.** eeemail inherited from
Delta Chat a behaviour where an encrypted message silently dropped recipients
without keys, and could only report it afterwards. e3mail encrypts only when
every recipient has a key, sends cleartext to all otherwise, and says which
before the user presses Send. This is what Autocrypt recommends.
See [ADR 0004](adr/0004-all-or-nothing-encryption.md).

### Untrusted content

There are two independent barriers between a message and the network:

1. `mime::html::sanitize_html` re-emits a fixed set of tags and attributes. It drops
   scripts, styles and every remote reference, and counts what it dropped so
   the reading pane can say so.
2. The QML engine has a network manager (`src/app/NetworkBarrier.cpp`) that
   refuses every request that is not for the app's own resources.

HTML renders in a read-only `TextEdit`, not a web engine, so nothing in a
message can run. Links open through a dialog that shows the real target.

## Multi-client: devices sync with each other, not with the server

The server is a spool and each device's database is the mailbox, so a second
device sees nothing the first has already downloaded and deleted. Tags, read
state, trash, contacts, keys and verifications don't travel either.

**Iroh for device-to-device transport**, plus rules that keep things correct
when devices are never online together:

1. **Iroh is linked into the engine** (`sync/node.rs`), which moves framed
   messages over it. `iroh-blobs` was planned and dropped (ADR 0010 amendment).
2. **A replicated op-log** (`ops` table, in the schema since migration 1):
   every user-visible change is recorded with a hybrid logical clock. Ops name
   messages by Message-ID, never by local row id. Merge is last-writer-wins
   per field, tag sets are add/remove sets, and a purge is a tombstone.
3. **Pairing by QR code**, scanned or pasted: the new device pulls the
   database and every blob over the authenticated Iroh connection, checked by
   SHA-256. Account secrets travel only inside it.
4. **Every device fetches, and server deletion waits for every paired device's
   acknowledgement.** "Delete after download" becomes "delete after every
   device has it". This works the same for IMAP UIDs and POP3 UIDLs, so devices
   that are never online together still converge through the server.
5. **A mailbox fallback**: when no peer is reachable, ops are also mailed to
   self, encrypted and hidden, and kept on the server by rule 4.

All five are built ([ADR 0010](adr/0010-multi-client-over-iroh.md) and its
amendments, [ADR 0013](adr/0013-op-merge-rules.md)), and tried live against
`server/compose`: directly, through its relay, and by mail alone.

## Phases

| Phase | | State |
|---|---|---|
| P0 | Foundation: CMake, presets, CI, data directory, portable mode | ✅ |
| P1 | Store: SQLite, migrations, blobs, raw-message retention, op-log | ✅ |
| P2 | MIME: parse, build, encodings, sanitizer | ✅ |
| P3 | Transport and accounts: SMTP, IMAP, POP3, autoconfig, worker, retention | ✅ |
| P4 | Crypto: OpenPGP, Autocrypt, PGP/MIME, protected headers, policy, padlock | ✅ |
| P5 | Organisation: threads, tags, search, Unverified, Trash, blocklist, importance | ✅ |
| P6 | Desktop app (QML) | ✅ |
| P7 | Packaging and CI: `.deb`, AppImage, NSIS, portable zip, `.dmg` | ✅ built by CI; not tried on each system |
| P8 | Multi-client over Iroh | ✅ transport, pairing (scanned), mailbox fallback, relay, Android in the background (2026-10-16) |
| P9 | SecureJoin and QR (Delta Chat compatible) | ✅ setup-contact, older variant ([ADR 0021](adr/0021-securejoin.md)); tried against Delta Chat 2.64 |
| P10 | Address book: details, phones, vCard import and export, CSV export | ✅ (categories not built) |
| P11 | At rest: encrypted database, blob encryption, encrypted backup | ✅ encrypted backup ([ADR 0020](adr/0020-encrypted-backups.md)); database and blobs under a per-account key, keyring or passphrase ([ADR 0023](adr/0023-encryption-at-rest.md)) |
| P12 | Read receipts (MDN) and disappearing messages into Trash | ✅ plus trust set by hand ([ADR 0022](adr/0022-read-receipts-disappearing-mail-and-trust.md)) |
| P13 | Structured email (SML), trusted vs inert | ✅ received and shown, actions for trusted signed senders; sent with invitations ([ADR 0024](adr/0024-structured-email.md) and amendment) |
| P14 | Android: the same app, adaptive layout, foreground sync ([ADR 0016](adr/0016-android.md)) | APK builds and boots in an emulator; background sync if asked ([ADR 0018](adr/0018-background-sync-on-android.md)) |
| P15 | Calendar: local events, invitations by mail (iTIP), reminders | ✅ ([ADR 0025](adr/0025-local-calendar-and-invitations-by-mail.md)); interop with other clients not yet tried |

## Verification

- `cargo test --workspace`:
  - unit tests for MIME, the sanitizer, the calendar and every format;
  - protocol tests against servers in memory;
  - crypto round trips, including GnuPG decrypting and verifying our output;
  - whole mailboxes and devices that write to and sync with each other;
  - the objects the QML binds to, driven without QML.
- `ctest --preset dev`: the app's C++ (the composer's whitelist, the network
  barrier, notifications, QR codes), the calendar's grid, the translations, and
  a boot of the real QML app offscreen, in four layouts.
- `scripts/interop-pass.py` against `server/compose`: SecureJoin and encrypted
  mail both ways with Delta Chat's released core (`deltachat-rpc-server`).
- `scripts/e2e.py` against `server/compose`: real TLS (implicit and STARTTLS)
  on every protocol, both receive paths, and retention observed from the
  server's side.
- `scripts/screenshots.sh`: renders every view from fixtures.
