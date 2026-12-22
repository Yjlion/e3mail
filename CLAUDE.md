# CLAUDE.md

Read [`docs/handoff.md`](docs/handoff.md) first. It says what is true right now,
including what is broken.

## What this is

e3mail is an end-to-end encrypted classic email client in C++20 and Qt 6 (QML).
Message content is never sent back to the server, not even drafts: IMAP, POP3
and SMTP are transport only, and the local database is the mailbox. Unaudited,
prerelease.

| Path | What it is |
|---|---|
| `crates/` | the Rust engine and CLI that replace `src/core` and `src/cli` (branch `rust-rewrite`; see the handoff) |
| `src/core/` | `libe3core`, the whole engine (QtCore + QtNetwork only) |
| `src/app/` | the QML app: `controllers/`, `models/`, `qml/` |
| `src/cli/` | `e3mail-cli`, the same engine headless |
| `tests/` | Qt Test suites, `FakeMailServer`, `make_fixtures.cpp` |
| `server/compose/` | Postfix + Dovecot test server (project `e3mail-test`) |
| `scripts/` | `e2e.py` (live pass), `screenshots.sh`, `build-rnp.sh` |
| `docs/adr/` | decisions, one per file |

## Build and test

```sh
cmake --preset dev && cmake --build --preset dev && ctest --preset dev
```

The `dev` preset builds with `-Werror`. Run everything the change touches,
which is usually the whole suite (about two seconds). Changes to QML: run
`scripts/screenshots.sh` and look at the images. The `app_smoke` test only
proves the QML loads. Changes to transports or TLS: run `scripts/e2e.py`
against `server/compose`.

Dependencies on Arch: `qt6-base qt6-declarative qt6-svg qt6-tools qt6-multimedia qt6-networkauth icu botan libssh
json-c`, plus RNP from `scripts/build-rnp.sh /usr/local` (it is not
packaged), and Rust from rustup for device sync (`src/p2p`, built by cargo
through Corrosion; keep `~/.cargo/bin` on `PATH`, or configure with
`-DE3MAIL_P2P=OFF`). The first build compiles iroh, about ten minutes.
Screenshots in Chinese and Japanese need a CJK font.

Android (ADR 0016): `scripts/android-toolchain.sh <dir>` installs the SDK,
NDK r27c and Qt 6.10.3 for Android and prints the environment;
`scripts/android-deps.sh <abi> $E3_ANDROID_DEPS/<abi>` builds the native
dependencies (an hour the first time, mostly ICU and Botan); then
`cmake --preset android-x64 && cmake --build --preset android-x64` makes a
debug-signed APK, and `scripts/android-smoke.sh <apk>` boots it on an
emulator. QML changes: look at the `phone-*` screenshots too.

User-visible strings go through `qsTr`/`tr` (in the core,
`QCoreApplication::translate`), with `%n` for anything counted. After changing
them, run `cmake --build --preset dev --target update_translations` and
translate the new entries; the `translations` test fails on anything
unfinished. Changes to layout: look at an Arabic screenshot too.

## Rules

- **ADRs are immutable.** Supersede them or add a dated amendment, and add a
  row to `docs/adr/README.md`.
- **`docs/handoff.md` records what each piece of work taught**, honestly.
- **Schema migrations are append-only** (`src/core/store/Schema.cpp`). Never
  edit one that has shipped.
- **Every user-visible change goes through `OpLog::record`** in the same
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
