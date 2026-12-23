# e3mail

An end-to-end encrypted email client with classic email functionality, built
with Rust and Qt for Linux, Windows, macOS and Android.

e3mail is an email client built around end-to-end encryption (E2EE). Message
content is never sent back to the server, not even drafts: the mail server
only transports new mail, and standard protocols (IMAP, POP3 and SMTP) are used
only to fetch and send messages. The engine is written in Rust, with
OpenPGP from [Sequoia](https://sequoia-pgp.org), and because it owns its own
transport it receives mail over **POP3 as well as IMAP**.

> **How this was built.** Most of the code and documentation here was written by
> a large language model working under human direction. It is reviewed and
> tested, and the tests pass. It has **not** been audited by a security
> professional, and an encrypted mail client is exactly the kind of software
> where that matters. Read it before you trust it, and do not rely on it for
> anything consequential yet.

## What it looks like

| | |
|---|---|
| ![Inbox](screenshots/inbox.png) | ![A threaded conversation](screenshots/thread.png) |
| **Inbox.** System tags and your tags on the left, encryption state on every row. | **Reading.** The thread, who it went to, and what the encryption actually was. |
| ![Unverified](screenshots/unverified.png) | ![Settings](screenshots/settings.png) |
| **Unverified.** Mail from senders you have not accepted, with a deadline you can see. | **Settings.** Every deadline is a setting, and each says what it destroys. |

These are rendered offscreen from a fixture mailbox by
[`scripts/screenshots.sh`](scripts/screenshots.sh), never from a real one. The
fixture is built by real accounts exchanging real, encrypted mail through an
in-process mail server.

## How it works

**IMAP and POP3 are transport only.** Mail is downloaded, decrypted, stored
locally and, by default, removed from the server. The local database is the
mailbox. Mail that was already on the server when e3mail first connected is
never deleted, and "keep N days" and "never delete" are both settings.

**Encryption is opportunistic and honest about it.** e3mail sends an
[Autocrypt](https://autocrypt.org) header, learns keys from the ones it
receives, and encrypts when *every* recipient has a key. Otherwise the message
goes in cleartext to everyone, and the composer says so before you send. Strict
mode refuses instead, and lenient mode encrypts only when every recipient asks
for it. A key learned from a header proves continuity, not identity, so
"encrypted" and "verified" are separate badges.

**There are no folders.** Inbox, Sent and Drafts are derived from what a
message is. Archive, Trash and Unverified are tags with meaning, and your own
tags sit on top. A message can carry several.

**Mail from strangers does not reach the inbox.** It waits in Unverified until
you accept or block the sender, and moves to Trash after 30 days (a setting).

**Exactly one thing deletes mail on a timer, and it is Trash.** Unaccepted mail,
blocked senders' mail and anything you throw away all arrive in Trash first,
and leave on one deadline you can set.

**Message content never reaches the network.** HTML is re-emitted through a tag
whitelist that drops every remote reference and counts what it removed. The
QML engine that renders it also has a network manager that refuses every
request. There is no web engine, scripts cannot run, and a link opens only
after you have seen where it goes.

## Status

**Prerelease.** The engine and the app work end to end, against
an in-process mail server in the tests and against real Postfix and Dovecot
over TLS in [`scripts/e2e.py`](scripts/e2e.py).

| Area | State |
|---|---|
| IMAP (IDLE) and POP3 receive, SMTP send, TLS and STARTTLS | ✅ |
| Server retention: delete after download / keep N days / never, not retroactive | ✅ |
| Local store, raw-message retention, full-text search | ✅ |
| Autocrypt, PGP/MIME, RFC 9788 protected headers, gossip | ✅ |
| Strict / opportunistic / lenient, per-contact overrides, per-message padlock | ✅ |
| Threads, system tags, user tags, Unverified, Trash, blocklist, importance | ✅ |
| Desktop app: list, threaded reading, composer, setup, contacts, settings | ✅ |
| Several accounts in one window, all fetching | ✅ |
| CI builds and tests on Linux, Windows and macOS | ✅ |
| `.deb`, AppImage, Windows installer + portable zip, macOS `.dmg` | ⏳ built by CI, not yet installed and tried on each system |
| Interop with GnuPG (our PGP/MIME decrypts and verifies) | ✅ |
| Multi-device sync over Iroh, with a mailbox fallback | ✅ |
| SecureJoin QR verification (Delta Chat compatible) | ✅ tried against Delta Chat 2.64 |
| Encrypted backups to a folder, WebDAV, S3, SFTP, Google Drive or OneDrive | ✅ |
| Sign-in with OAuth 2 for Gmail and Outlook | ⏳ built, not yet tried against Google or Microsoft |
| Read receipts (to trusted senders) and disappearing mail | ✅ |
| Encryption at rest: database and attachments, keyring or passphrase | ✅ |
| Structured email (bookings, parcels, orders), inert unless trusted and signed | ✅ |
| Calendar on your devices, by month, week or day: meetings by mail (invite, answer, update, cancel), recurrence, reminders; no CalDAV | ✅ |
| Interop with Delta Chat ([`scripts/interop-pass.py`](scripts/interop-pass.py)) | ✅ verification and encrypted mail, both ways |
| Interop with Thunderbird or a mainstream provider | ❌ |
| Code signing | ❌ |

See [`docs/handoff.md`](docs/handoff.md) for what is true right now, including
what is not.

## Build

You need Qt 6.10 or newer (with Qt Linguist's tools and Qt Multimedia), CMake
3.21+, Ninja, a C++20 compiler, Rust from [rustup](https://rustup.rs), and
Perl. On Arch, `pacman -S qt6-base qt6-declarative qt6-svg qt6-tools
qt6-multimedia cmake ninja rustup`. Cargo fetches and builds the rest, about
ten minutes the first time.

The interface is in English, German, French, Spanish, Simplified Chinese,
Japanese, Russian, Polish, Arabic, Hebrew and Yiddish. Everything but English
was translated by machine and awaits native review; see
[`src/app/translations/`](src/app/translations/README.md).

```sh
cmake --preset dev
cmake --build --preset dev
ctest --preset dev
cargo test --workspace --exclude e3qt   # the engine's own tests
./build/dev/src/app/e3mail
```

`e3mail-cli` drives the same engine from a terminal (`e3mail-cli --help`), and
`cargo build -p e3-cli` builds it without Qt.
`--data-dir` points either program at another data directory. A `portable.txt`
beside the executable keeps data in `data/` next to it.

## Documentation

- [`docs/DESIGN.md`](docs/DESIGN.md) — architecture, phases, the multi-client design
- [`docs/adr/`](docs/adr/) — decisions, one per file
- [`docs/handoff.md`](docs/handoff.md) — current state, gaps, traps, next steps
- [`server/compose/`](server/compose/) — the test mail server

## License

[MPL-2.0](LICENSE). See [`NOTICE`](NOTICE) for the components binaries include.
