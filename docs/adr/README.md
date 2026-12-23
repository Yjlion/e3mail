# Architecture Decision Records

One decision per file. Accepted ADRs are immutable: to change one, add an ADR
that supersedes it, or a dated amendment block inside it, and add a row here.

| # | Decision | Status |
|---|---|---|
| [0001](0001-own-engine-in-cpp-on-qt.md) | Our own engine in C++ on Qt, without Delta Chat's core | Superseded by 0026 |
| [0002](0002-license-mpl-2.0.md) | MPL-2.0 | Accepted |
| [0003](0003-qml-and-no-web-engine.md) | Qt Quick UI; mail never renders in a web engine | Accepted |
| [0004](0004-all-or-nothing-encryption.md) | Opportunistic encryption is all or nothing per message | Accepted |
| [0005](0005-rnp-and-an-own-keyring.md) | OpenPGP through RNP, in a keyring of our own | Superseded by 0027 (the own keyring stays) |
| [0006](0006-transport-only-imap-and-pop3.md) | IMAP and POP3 are transport only; retention is not retroactive | Accepted |
| [0007](0007-tags-not-folders.md) | Tags, not folders | Accepted; amended 2026-10-08 (mail to oneself, All mail) |
| [0008](0008-strangers-wait-and-trash-is-the-only-destroyer.md) | Strangers wait in Unverified; Trash is the only destroyer | Accepted; amended 2026-10-13 (recipients join the address book) |
| [0009](0009-two-barriers-for-message-content.md) | Two barriers between message content and the network | Accepted; amended 2026-10-07 (inline images), 2026-10-17 (encrypted backups) |
| [0010](0010-multi-client-over-iroh.md) | Devices sync with each other over Iroh | Accepted, Phase 8; amended 2026-10-11 (the transport, pairing, the mailbox fallback), 2026-10-16 (scanning the code; removed while away, relay-only), 2026-12-22 (the Rust version's wire format) |
| [0011](0011-linear-protocol-code-over-an-event-loop.md) | Linear protocol code over a local event loop | Mechanism superseded by 0029 |
| [0012](0012-passwords-in-the-os-keyring.md) | Passwords in the OS keyring, with an honest fallback | Accepted; amended 2026-10-21 (the database is encrypted) |
| [0013](0013-op-merge-rules.md) | How devices merge the op-log | Accepted, Phase 8; amended 2026-10-07 (address book), 2026-10-10 (signatures), 2026-10-11 (devices), 2026-10-21 (SecureJoin; trust, receipts, disappearing mail), 2026-11-04 (the calendar) |
| [0014](0014-languages-icu-and-qt-linguist.md) | Languages: ICU for charsets and dates, Qt Linguist for the interface | Accepted; amended by 0030 |
| [0015](0015-finding-server-settings.md) | Finding server settings: provider, ISPDB, Autodiscover, DNS, guess | Accepted |
| [0016](0016-android.md) | Android: the same app, one pane at a time, only while it runs | Accepted; amended 2026-10-08 (release signing), 2026-10-12 (Google Play, with a correction), 2026-10-14 (the tag is the version), 2026-10-16 (the camera), 2026-10-17 (backups), 2026-12-23 (the Rust engine); sync while not in front superseded by 0018 |
| [0017](0017-certificate-pinning.md) | Self-signed servers: pin one certificate, after showing it | Accepted |
| [0018](0018-background-sync-on-android.md) | Android: background sync through a foreground service, if asked | Accepted |
| [0019](0019-oauth-for-google-and-microsoft.md) | OAuth 2 for Google and Microsoft | Accepted |
| [0020](0020-encrypted-backups.md) | Encrypted backups, to a place the person chooses | Accepted; amended 2026-12-22 (the Rust version: format 2, healing, SFTP everywhere) |
| [0021](0021-securejoin.md) | SecureJoin: verifying a contact by scanning their code, as Delta Chat does | Accepted |
| [0022](0022-read-receipts-disappearing-mail-and-trust.md) | Read receipts to trusted senders, disappearing mail into Trash, trust set by hand | Accepted |
| [0023](0023-encryption-at-rest.md) | Encryption at rest: the database and blobs, under a per-account key | Accepted |
| [0024](0024-structured-email.md) | Structured email: shown as text, with buttons only for the trusted and signed | Accepted; amended 2026-11-04 (sent with invitations; add to calendar) |
| [0025](0025-local-calendar-and-invitations-by-mail.md) | A local calendar, with meetings arranged by mail | Accepted; amended 2026-11-10 (the week and the day as hours; dragging) |
| [0026](0026-rust-engine-qml-through-cxx-qt.md) | The engine moves to Rust; the QML views stay, bound through cxx-qt | Accepted; amended 2026-12-23 (what stayed C++) |
| [0027](0027-openpgp-through-sequoia.md) | OpenPGP through Sequoia, in the RFC 4880 profile | Accepted |
| [0028](0028-clean-break-formats.md) | The Rust version is a clean break in formats | Accepted |
| [0029](0029-async-protocol-code-on-tokio.md) | Protocol code reads linearly as async functions on tokio | Accepted |
| [0030](0030-core-strings-translated-in-the-app.md) | The engine returns typed results; the app translates them | Accepted |
