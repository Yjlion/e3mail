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
