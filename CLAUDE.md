# CLAUDE.md

Read [`docs/handoff.md`](docs/handoff.md) first. It says what is true right now,
including what is broken.

## What this is

e3mail is an end-to-end encrypted classic email client: a Rust engine under a Qt 6
(QML) app.
Message content is never sent back to the server, not even drafts: IMAP, POP3
and SMTP are transport only, and the local database is the mailbox. Unaudited,
prerelease.

| Path | What it is |
|---|---|
| `crates/e3core/` | the whole engine, without Qt and without sentences (ADR 0030) |
| `crates/e3-cli/` | `e3mail-cli`, the same engine headless; `examples/fixtures.rs` |
| `crates/e3qt/` | what the QML sees of the engine: cxx-qt objects, and the words |
| `crates/e3android/` | what the engine asks of Android |
| `crates/e3-testsupport/` | mail, OAuth and cloud servers in memory |
| `src/app/` | the QML app, and the C++ that only Qt needs |
| `tests/` | Qt Test suites for the app's C++ and QML; the engine's test data |
| `server/compose/` | Postfix + Dovecot test server (project `e3mail-test`) |
| `scripts/` | `e2e.py` (live pass), `screenshots.sh`, `rust-strings.py` |
| `docs/adr/` | decisions, one per file |

## Build and test

```sh
cargo fmt --all && cargo clippy --workspace --all-targets -- -D warnings
E3MAIL_REQUIRE_GPG=1 cargo test --workspace     # needs gpg, and qmake6 for e3qt
cmake --preset dev && cmake --build --preset dev && ctest --preset dev
```

Without Qt, add `--exclude e3qt`. The `dev` preset builds the C++ with
`-Werror`. Run everything the change touches, which is usually the whole suite
(under a minute). Changes to QML: run `scripts/screenshots.sh` and look at the
images. The `app_smoke` test only proves the QML loads. Changes to transports,
TLS or sync: run `scripts/e2e.py`, `p2p-e2e.py` and `backup-e2e.py` against
`server/compose`. New crates: `cargo deny check`.

Dependencies on Arch: `qt6-base qt6-declarative qt6-svg qt6-tools
qt6-multimedia`, `perl` and `make` for SQLCipher's OpenSSL, and Rust from
rustup. CMake builds the crates through Corrosion; keep `~/.cargo/bin` on
`PATH`. The first build takes about ten minutes. Screenshots in Chinese and
Japanese need a CJK font.

Android (ADR 0016): `scripts/android-toolchain.sh <dir>` installs the SDK,
NDK r27c and Qt 6.10.3 for Android and prints the environment; then
`cmake --preset android-x64 && cmake --build --preset android-x64` makes a
debug-signed APK, and `scripts/android-smoke.sh <apk>` boots it on an
emulator. QML changes: look at the `phone-*` screenshots too. Without an NDK,
`cargo clippy -p e3android --target aarch64-linux-android` still checks that
crate.

User-visible strings go through `qsTr`/`tr`, in Rust `tr!` (`crates/e3qt`
only), with `%n` for anything counted. After changing them, run
`scripts/rust-strings.py`, then `cmake --build --preset dev --target update_translations` and
translate the new entries; the `translations` test fails on anything
unfinished. Changes to layout: look at an Arabic screenshot too.

## Rules

- **ADRs are immutable.** Supersede them or add a dated amendment, and add a
  row to `docs/adr/README.md`.
- **`docs/handoff.md` records what each piece of work taught**, honestly.
- **Schema migrations are append-only** (`crates/e3core/src/store/schema.rs`). Never
  edit one that has shipped.
- **Every user-visible change goes through `Write::record`** in the same
  transaction. Multi-client sync (Phase 8) depends on it.
- **Message content never reaches the network** unencrypted, nor anywhere but
  the mail server, the person's devices and their backups: keep both
  barriers (ADR 0009 and its 2026-10-17 amendment).
- Commit subjects are imperative and sentence case, with no prefixes. The body
  explains why.

## Before running Docker

`docker compose` in `server/compose/` uses the project name `e3mail-test`. Keep
the `name:` line: without it, the project collides with any other
`server/compose/` checkout on the machine and replaces its containers.
