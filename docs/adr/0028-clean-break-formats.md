# 0028 — The Rust version is a clean break in formats

**Status:** Accepted — 2026-12-22

## Context
e3mail is unaudited prerelease software. Keeping every byte of the C++
version's formats would have tied the rewrite to SQLite3 Multiple Ciphers'
key handling, `qCompress`, Qt's JSON number handling and RNP's key export.

## Decision
- The Rust version does not open v0.4.x data, and does not sync with C++
  devices. People move by setting the account up again; mail comes across
  through the existing `.eml` export and a new `.eml`/mbox import.
- The schema starts over: migration 1 is the union of the C++ version's eight
  migrations. From there migrations are append-only again.
- The database is encrypted with SQLCipher (ADR 0023's guard and key wrapping
  stay; the cipher changes). Backups compress with zstd. The device sync
  protocol takes ALPN `e3mail/sync/2`, so a C++ device and a Rust device
  refuse each other cleanly rather than misread each other.
- Every new format is written down in the ADR that covers it before the first
  Rust release, and frozen from then on.

## Consequences
- The release that ships the Rust engine is 0.5.0, and its notes say plainly
  that accounts must be set up again.

## Amendment — 2026-12-22: the storage formats, as built
- Accounts live in `accounts-2/` in the data directory, not `accounts/`, so
  the Rust version never touches a v0.4 mailbox beside it.
- `mail.db` is SQLCipher 4 with its default page format, under a raw 256-bit
  key (`PRAGMA key = "x'<hex>'"`), so no key stretching. Migration 1 has the
  same tables, columns and indexes as the C++ version's eight together.
- A blob is `"E3B1" || nonce (24) || ciphertext || tag (16)`,
  XChaCha20-Poly1305 bound to the blob's name (the SHA-256 of its content, in
  hex), under HMAC-SHA-256(database key, `"e3mail blobs v1"`). Its file is
  named by the HMAC of the name under that same key.

## Amendment — 2026-12-22: backups are deflated
Backups compress with deflate, not zstd as said above: it is one library less,
and what is large in a mailbox is compressed already. ADR 0020's amendment
has the format.
