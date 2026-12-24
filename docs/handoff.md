# Handoff — what is true right now

Updated with what each piece of work taught, not with what was planned. It is
blunt about gaps on purpose; keep it that way.

## Start here (2026-12-23)

**e3mail is the Rust engine under the QML app.** The C++ engine, its CLI and
its tests are deleted; the tag `v0.4.2` or any commit before the cutover has
them. The sections up to "Known gaps" are about the C++ version unless they
speak of the app's QML, Android or the packages. What each part of the rewrite
taught is in the sections called "The Rust rewrite: …" near the end; the last
one covers the app, Android, the packages and the cutover.

**Decided, not to be asked again:** the QML views stay and are bound through
cxx-qt (0026), Sequoia (0027), no v0.4 data and no syncing with C++ devices
(0028), tokio (0029), and the engine returns typed results that the app puts
into words (0030).

**Work on it:** the commands are in [CLAUDE.md](../CLAUDE.md). For the live
passes:

```sh
cargo build -p e3-cli
(cd server/compose && docker compose --profile backup up -d --build)
scripts/e2e.py; scripts/p2p-e2e.py; scripts/backup-e2e.py
```

**For the person to do:**
- Release 0.5.0, when it should be. [RELEASE-0.5.0.md](RELEASE-0.5.0.md) is a
  draft of the notes. Accounts of v0.4 must be set up again.
- Decide whether to release the C++ version once more. `main` has the fix for
  the loss of our own secret key
  ([#30](https://github.com/Yjlion/e3mail/pull/30), merged 2026-12-24), but no
  release does. Such a release has to be made from `e0fbe69`, before the Rust
  version is merged.

**Never tried:** a real phone, a real keyring (macOS, Windows, Secret
Service, Android's Keystore beyond the emulator's boot), real Google, Microsoft
or AWS accounts, two real machines, a large mailbox, typing with an input
method on a real display, and installing the packages.

**Known weaknesses:**
- Sequoia's Rust backend is marked experimental upstream. Two timing
  advisories concern what it is built on (`rsa`, `crypto-bigint`), not what our
  own keys use; `deny.toml` says why they are passed over. Look again
  before letting people import keys of their own.
- **The macOS jobs are optional** in `ci.yml`, as GitHub is at times short of
  runners: a failure there does not fail the run, so look at the job itself.

## State (v0.1.0, 2026-10-05)

Phases 0–7 of [DESIGN.md](DESIGN.md) are done: the engine, the desktop app, the
CLI and packaging.

**Verified here (Arch Linux, Qt 6.11, RNP 0.18.1, GCC 16):**
- `ctest --preset dev`: 9 tests, all passing. They cover MIME and charsets,
  the sanitizer, the protocols against the fake mail system, crypto (including
  GnuPG decrypting and verifying our output), an engine end-to-end
  conversation over IMAP and POP3, two devices of one account syncing, the
  composer's whitelist, the translations, and a boot of the real QML app,
  left to right and right to left.
- `scripts/e2e.py` against `server/compose`, all green:
  - real TLS on every port, implicit and STARTTLS;
  - alice on IMAP, bob on POP3, carol on IMAP with STARTTLS, dana on POP3 with
    STARTTLS;
  - delete-after-download observed emptying the server, and pre-existing mail
    left alone.
- The AppImage builds and boots offscreen. The `.deb` builds (on Arch, without
  `dpkg-shlibdeps`).
- Every view rendered and inspected (`scripts/screenshots.sh`).

**Verified by CI (GitHub Actions, PR #1):** Linux (Ubuntu 24.04, distribution
RNP on Botan 2), macOS 14 (Homebrew RNP, clang) and Windows (MSVC 2022, vcpkg,
RNP built from source) all build with warnings as errors and pass all six
suites, including the GnuPG interop test against Git for Windows' gpg.

**Not verified:**
- The release packages have been built (see "Release packages" below), but
  none has been installed and run on its own platform.
- The app has not been used interactively on a real display. Offscreen
  rendering and the smoke test are all there is.
- No interop with Thunderbird, Gmail or any mainstream provider. Delta Chat
  interop is tried since 2026-10-21 (see "SecureJoin" below).
  OAuth 2 is built (2026-10-16) but has not met Google or Microsoft yet.

## P8 in progress: the sync core (2026-10-06)

The transport-independent half of multi-client is in, without Iroh: this
machine has no Rust toolchain, and the merge rules had to be right before
bytes move. [ADR 0013](adr/0013-op-merge-rules.md) has the rules.

- Migration 2: merge keys on `ops`, `tombstones`, `devices`, `server_acks`.
- `src/core/sync/`: `OpApply` (merge, tombstones, deferred ops),
  `SyncSession` (anti-entropy over a `DeviceTransport`), `DeviceTransport`
  (the interface Iroh will sit behind).
- `mail::Preferences::set` is now the way to change a setting; synced ones
  are recorded. The app and the CLI use it.
- Server deletion waits for a `server.ack` from every paired device.
- `tst_sync` runs two devices of one account against the fake server over
  `tests/LoopbackTransport`. Each mechanism (replay, LWW, the device wait,
  gap refill) was broken on purpose once to see the suite fail.

`scripts/e2e.py` against `server/compose` passes with this change, so
single-device delete-after-download is unchanged on real servers.

**Not built yet** (at the time): the Rust crate, pairing, the mailbox
fallback, any UI, and the wiring into `Account`. All of these are built as of
2026-10-11; see the sections below.

## Languages and ICU (2026-10-06)

ICU is linked by the core, and the interface is in eleven languages
([ADR 0014](adr/0014-languages-icu-and-qt-linguist.md),
[`src/app/translations/`](../src/app/translations/README.md)).

**Verified here:**
- `tst_mime` decodes seventeen charsets (ISO-2022-JP, Shift_JIS, EUC-JP,
  GB2312/GBK/GB18030, Big5, EUC-KR, KOI8-R, windows-1250/1251/1255/1256,
  ISO-8859-2/6/8/15) through ICU, mislabelled ones included, and builds the
  day-and-month date pattern from CLDR.
- The `translations` test: all ten files complete, placeholders intact.
  `app_smoke_rtl` boots the app in Arabic.
- Screenshots in every language were looked at, at least the inbox, reading
  pane or settings; Arabic and Hebrew also contacts, first run and the
  Unverified card; Russian the composer. A live switch from English to Hebrew
  and German was watched by a temporary hook, not by a test.

**Verified by CI** (run 37497307631): Linux, macOS and Windows build with ICU
and pass every test, translations and the right-to-left boot included.
Windows took 40 minutes, almost all of it vcpkg building ICU; the dependency
cache holds it from then on.

**Not verified:** any of it on a real display, or by a native speaker.

## Release packages

The release workflow failed for both v0.1.0 and v0.1.1 and had never
succeeded. Three fixes (traps 17–19) made it green on all three platforms
through `workflow_dispatch` on `fix/release` (run 37527412735). That run
builds the packages but does not publish them, because publishing only
happens for tags.

**Verified:**
- The AppImage passes its checksum.
- It carries the xcb, Wayland and offscreen plugins, the Wayland shell
  integrations, and ICU.
- It boots offscreen in Arabic.
- The Windows portable zip carries RNP, Botan, ICU, SQLite, json-c,
  `qt.conf`, `portable.txt` and `qwindows.dll`.

**Not verified:**
- Nothing has been installed or started on Windows or macOS.
- The narrowed Windows installer glob was checked locally, not in a run.
- Nothing has been published yet. The project version is now 0.1.1, but the
  v0.1.0 and v0.1.1 tags point at commits without these fixes (and with
  version 0.1.0).

## Mail to self, and finding server settings (2026-10-07)

**Mail to self is encrypted.** `Policy` used to look up the own address as a
contact, find no key, and send cleartext (or refuse under strict mode). Worse,
a Bcc to self on mail to keyed peers made the whole message cleartext. The own
address now counts as keyed. `tst_engine::selfIsEncrypted` covers both cases
and fails without the fix.

**Setup asks six sources** ([ADR 0015](adr/0015-finding-server-settings.md)):
the provider's autoconfig file, ISPDB, Autodiscover, DNS SRV, ISPDB for the MX
host, and a guess. `e3mail-cli discover --addr` prints what it finds.

**Verified here:**
- `tst_autoconfig`: the parsers, and the order, the deadline, the redirect
  and abandoning a stale lookup against a fake network. Breaking the
  ordering failed 8 of its tests; dropping the stale-lookup check failed 1.
- Against the real network: gmail.com (ISPDB); fastmail.com, posteo.de and
  mailbox.org (provider); anthropic.com and microsoft.com (MX → ISPDB,
  needing review); kernel.org (guess). `QDnsLookup` returned gmail's and
  fastmail's real SRV records, but no real domain answered through SRV in
  the full lookup, because each was answered by a higher-ranked source.
- Setup screenshots, English and Arabic, with the source line and with
  server settings opened for review. They were grabbed through a temporary
  hook that typed an address; no script reproduces them.

**Not verified:** a real Autodiscover answer (fakes only), the Connect-during-
lookup wait in the running app, and any of it on Windows or macOS.

## Windows build time (2026-10-07)

Before: the Windows job took 25–40 minutes. vcpkg spent 23 min building Botan
and 8 min building ICU, on every release run (no cache) and on every CI run
after a version bump (the key hashed `vcpkg.json`, which carried the version).

Now `.github/actions/windows-deps` serves CI and the release from one cache,
built release-only (`x64-windows-release`), with a per-package vcpkg binary
cache behind it. CI runs on push only.

**Measured** (Windows job, wall clock):

| Case | Before | Now | Run |
|---|---|---|---|
| Nothing cached | 39–41 min | 26 min (Botan 15, ICU 4.7) | 37577790974 |
| Key changed, packages cached | 39–41 min | 5.7 min (dependencies 1.9) | 37583208476 |
| Full cache hit | 4 min, if the key survived | 4.1 min (dependencies 7 s) | 37583208476, re-run |
| Release, cache hit | 39–41 min | 4.7 min | 37584188287 |

The portable install still carries RNP, Botan, ICU, SQLite and json-c from the
release-only path. Getting here took three more rounds (traps 22–23, and
vcpkg.exe missing on a hit). A release on a tag restoring main's cache is
documented GitHub behaviour but has not been seen yet.

## Four gaps closed (2026-10-07)

**Large mailboxes.** IMAP's first sync fetches new mail first, then pages of
100 older messages, newest first, resumable through cursors in the config
(`imap_baseline`, `imap_high`, `imap_low`). Mail that was there before is never
announced, and a copy re-read under a new UIDVALIDITY keeps its first copy's
`preexisting` flag. A message deleted between listing and fetch is skipped.
The sidebar shows how many older messages are left.

**Desktop notifications.** Gathered per account for 2 s, quiet while the
window is in front, opening the message on click. A per-device setting in
`app.ini` (off / sender / sender and subject; default sender). Linux uses the
freedesktop service over D-Bus; Windows and macOS use the tray, so the app is
a `QApplication` there.

**Address book (P10).** Add, edit and remove contacts; organization, title,
phones, birthday and notes; vCard 2.1/3.0/4.0 import, 4.0 export. Ops
`contact.details` and `contact.remove` ([ADR 0013 amendment](adr/0013-op-merge-rules.md)).

**HTML replies.** Replies and forwards to HTML mail quote it as HTML;
`RichText::load` puts it in the editor, and the composer still re-emits
through its whitelist. Formatted drafts now reopen formatted.

**Verified here:**
- Tests: 12 suites. New: `tst_notifier`, `tst_vcard`, and in `tst_engine`
  `firstSyncPagesNewestFirst`, `firstSyncIsNotNewMail`, `addressBook`,
  `repliesQuoteHtmlAsHtml`; `tst_sync::addressBookTravels`. Each of the new
  rules (newest first, no notifying the first sync, the duplicate keeps its
  flag, the cross-key removal rule) was broken on purpose once and its test
  failed.
- `scripts/e2e.py` against `server/compose`: all passed with the new sync.
- 500 messages delivered to alice on the real Dovecot: five `sync` rounds of
  100, newest first (n499–n400, then down to n000), under a second each.
- A real D-Bus notification: the app under Xvfb on a private session bus,
  with a stand-in `org.freedesktop.Notifications` printing what it got. One
  message gave "Mira Dorn" / subject; a burst of three gave "3 new
  messages". Clicking (`ActionInvoked`) was tested only through the fake
  backend.
- CI (run 37631060889): Linux, macOS and Windows build and pass with Qt
  Widgets and the tray backend.
- Screenshots: an HTML reply (English, Arabic), the contact editor (English,
  Arabic, zoomed), Settings in German.

**Not verified:** a notification on Windows or macOS, or on a real desktop
session; clicking a real notification; any vCard from a real address book
(Google, Apple, Thunderbird exports) beyond the hand-written test cards.

## Newsletters render (2026-10-07)

A forwarded Proton newsletter showed its text in a column a few words wide,
with its logos and banner listed as attachments. Two causes, both fixed:

- **Nested layout tables.** Qt's rich text sizes a nested table by its
  narrowest content. The sanitizer now turns layout tables (`role=
  "presentation"`, or any table holding another table) into blocks; tables of
  data stay tables. Stored mail is sanitized when shown, so old mail benefits.
- **Inline images** (`cid:`) were replaced by alt text. They now show, through
  an `image://cid/` provider fed from the stored parts ([ADR 0009
  amendment](adr/0009-two-barriers-for-message-content.md)), and are no longer
  listed as attachments.

**Verified:** the message rendered through the real app, from Dovecot on the
test server, before and after (top and bottom of the message looked at);
`tst_mime` covers the table rule and the `cid:` rule.
**Not verified:** other senders' newsletters; a row of icons in layout cells
now stacks vertically, which is readable but not the sender's layout.

## Android (2026-10-07)

e3mail builds for Android as the same app ([ADR 0016](adr/0016-android.md)).
Below 720 px the window shows one pane at a time: a drawer for the sidebar, an
opened message covering the list, a title bar with the menu or Back. Contacts
does the same for its list and detail. Desktop windows may now shrink to
360 px and get the same layout. Notifications go through Android's own while
the app runs, and it syncs on returning to the front; there is no background
service. Passwords go to the Android Keystore through QtKeychain.

**Verified here:**
- The desktop: all 14 suites, including the new `app_smoke_narrow` and
  `app_smoke_narrow_rtl`. Phone-size screenshots (inbox, drawer, message,
  composer, contacts, settings, first run; Arabic for inbox, message and
  drawer; German settings at full length) were looked at. They found real
  overflow in Settings, the dialogs and the message header, now fixed.
- `scripts/android-deps.sh x86_64` built every dependency (about 40 minutes
  here, ICU and Botan most of it), and `cmake --preset android-x64` built a
  signed 43 MB APK with warnings as errors.
- On an API 34 x86_64 emulator: it installs and starts, asks for the
  notification permission, and shows setup with the first-run dialog. The
  accessibility tree (`uiautomator dump`) lists the expected controls, and
  logcat has no QML errors. "I understand" dismissed the dialog.

**Not verified:**
- **Rendering.** The emulator here (3 cores, under 6 GB, no GPU) draws Qt
  with torn and missing areas under both `swiftshader_indirect` and `guest`.
  With `QT_QUICK_BACKEND=software` (passed as the `extraenvvars` intent extra)
  most of setup drew correctly, but the radio buttons, the Connect button and
  the field borders were still damaged. CI's emulator (run 37721374406, a
  different host, also SwiftShader) shows the same diagonal tears and the
  first-run dialog bleeding through, so it is less likely to be this machine
  alone. Whether it is SwiftShader or ours is not known. Look at it on a real
  phone first.
- **Typing.** `adb shell input text` arrived scrambled ("@ensomeanthropic.como"),
  probably the IME's composition against Qt over a slow emulator; not tried by
  hand. The keyboard covered the Connect button: `adjustResize` did not shrink
  the window.
- **Any mail.** The setup form has no way to accept the test server's
  self-signed certificate (only `e3mail-cli --insecure` has), so no account
  was added, and nothing was received, sent, notified, or stored in the
  Keystore. Server discovery on Android, and whether `QDnsLookup` works there,
  are untested for the same reason (typing failed).
- arm64-v8a was not built here. CI (run 37721374406) built both APKs, booted
  the x86_64 one in an API 34 emulator with no QML errors in logcat, and
  passed on Linux, macOS and Windows. Nothing has run on an arm64 device.

## Exports, mail to self, All mail, APKs in releases (2026-10-08)

- **Mail to self is in the Inbox too** ([ADR 0007 amendment](adr/0007-tags-not-folders.md)).
  The server's copy of mail we send to ourselves was, and still is, dropped
  as a duplicate of the Sent row (one Message-ID, one row). The Inbox clause
  now also takes sent mail with our address in To, Cc or Bcc. It is derived:
  no migration, no op. It shows read.
- **All mail** has its own place in the sidebar. `E` archives the selected
  message (and moves it back to the Inbox when viewing Archive). The row
  menu says "Move to Inbox" in Archive.
- **Source view.** `mime::Source` gives the MIME outline, shortens runs of
  base64 (attachments, armour, Autocrypt keydata) to one marker, and builds
  a decrypted `.eml`. The dialog highlights header names, boundaries and
  armour (`SourceHighlighter`, a `QSyntaxHighlighter`). It has Original and
  Decrypted views, Copy, Save, and the structure.
- **Message export.** "Save as .eml" writes the original as received or
  sent, so encrypted mail stays encrypted. "Save decrypted as .eml" warns
  first, then writes the outer headers with the inner part's protected
  headers winning. The CLI has `show <id> --raw [--decrypted]`.
- **Contacts.** Export one contact as a vCard, and the address book as vCard
  or CSV: RFC 4180, UTF-8 with a BOM, and an apostrophe before a cell that
  would run as a formula, except phone numbers. The CLI has
  `contacts-export [--csv]`. `mail::Export::addressBook` replaces the filter
  that was duplicated between the app and the CLI.
- **Files go through `FileIo`**: `QSaveFile` for local paths, `QFile` on the
  URL for Android's `content://`. This covers attachments, contact
  import/export and messages.
- **Releases carry both APKs** with checksums, signed with a key from the
  repository's secrets, or a throwaway one with a warning
  ([ADR 0016 amendment](adr/0016-android.md) has the one-time setup).
- `todo.md` lists the next large pieces, none started: Iroh sync, encrypted
  cloud backups, local AI through llama.cpp, and Mox/Maddy administration.

**Verified here:**
- `ctest --preset dev`: 14 suites pass. New tests:
  - `tst_engine::sentToSelfInInbox`: To, Cc and Bcc to self, mail to someone
    else, archive and trash, All mail. Removing the new clause failed it, and
    `selfIsEncrypted`, whose Inbox count changed from 0 to 1.
  - `tst_engine::selfIsEncrypted`: a real encrypted note exported as is
    (still `multipart/encrypted`) and decrypted (subject and body readable).
  - `tst_mime::sourceOutline`, `sourceShorten`, `decryptedEml`.
  - `tst_vcard::csv` (quoting, BOM, the formula rule, phones left alone) and
    `singleCard`.
- Screenshots looked at:
  - the source dialog in English, German, Hebrew and Arabic (`source`,
    `source-ar`), and on a phone (`phone-source`);
  - the Decrypted view with its structure, and the contact detail with
    Export vCard on a phone in English and Arabic, through temporary edits
    that are not in the tree;
  - the sidebar with All mail.
- The translations are complete in all ten languages (machine-made, like
  the rest).
- The release workflow through `workflow_dispatch` (run 37828323535), with
  the signing secrets set. All five packages built, after one re-run: the
  first Windows attempt got HTTP 500 downloading `vcpkg.exe`. Both APKs are
  signed by `CN=e3mail`, the repository's key, with certificate SHA-256
  `18:DD:0C:5D:…:72:02:A4`, and their checksums match. The Android jobs took
  4 minutes, on the dependency cache CI had built. Nothing was published:
  there was no tag.

**Not verified:**
- `scripts/e2e.py`: Docker was not reachable from this session (permission
  denied on the socket), so mail to self was not tried against
  `server/compose`. The fake server covers it.
- Saving to a `content://` URI on Android, for any of the exports.
- Saving any file from a real file dialog; offscreen there is none.
- Opening a decrypted `.eml` in Thunderbird or another client.
- A CSV opened in Excel, LibreOffice or Google Contacts.

## Typing formats, several signatures, signed-only mail (2026-10-10)

- **Formatting applies to what is typed next.** Bold, italic and the rest
  did nothing without a selection: the composer only changed selected text.
  QML does not expose the editor's own cursor, so `TextFormatter` keeps a
  format chosen with nothing selected as *pending* and lays it on the next
  text typed at that spot; what follows inherits it from the character
  before. Enter alone carries it to the new line; moving the cursor away
  drops it. The toolbar buttons show the format at the cursor. The toolbar
  and editor are one component, `RichEditor.qml`, used by the composer and
  the signature editor. `toggleFormat`, `setBlock` and `setLink` moved out
  of `Composer`.
- **Several signatures, formatted, one (or none) the default**
  ([ADR 0013 amendment](adr/0013-op-merge-rules.md)). Each is a synced
  setting `signature:<id>`; `mail::Signatures` reads and writes them. The old
  plain signature reads as the one with id `legacy` until edited. Settings
  lists them with a default radio, Edit, Delete and "No signature in new
  mail"; `SignatureDialog.qml` edits one through `RichEditor`, and what is
  saved is `RichText::emit`'s output, the same whitelist as sent mail.
- **The composer's signature button** opens a menu of signatures and "No
  signature". It swaps the signature the composer put in for the chosen one
  while that signature's text is unchanged (`SignatureRange`); once edited,
  it is left alone and the new one goes in at the cursor.
- **Signed-only mail is verified** (it was Next #5). `multipart/signed` with
  `application/pgp-signature`: the detached signature is checked over the
  first part as sent, in CRLF, and checked again after the same message's
  Autocrypt header taught the key (trap 4). `Pgp::verifyDetached` and
  `signDetached` (the latter for tests).

**Verified here:**
- `ctest --preset dev`: 15 tests pass. New:
  - `tst_formatting`: a real `TextArea` offscreen, typed into with key
    events. Bold on, type, bold off, type: only the middle is bold; two
    formats at once; pressing twice cancels; moving away drops it; Enter
    keeps it; a selection still toggles; the state follows the cursor.
    Turning off the merge of the pending format failed four of its six.
  - `tst_richtext`: `RichText::insert` (formatting kept, the script
    dropped) and `swapsAnUntouchedSignature` (text typed above and right
    after is not part of it, an edited one is never taken). Dropping
    `setKeepPositionOnInsert` failed it.
  - `tst_engine::signatures` (legacy, default, removal, nine `config.set`
    ops) and `signedOnlyIsVerified` (a good signature, a tampered body, the
    key arriving in the same message, bare LF from the server). Removing the
    CRLF rule, or the second verification, failed it.
  - `tst_sync::signaturesMergeOneByOne`: two devices edit different
    signatures at once and both edits survive; a removal travels with the
    default. Dropping the prefix from `Preferences::isSynced` failed it.
  - `tst_crypto::gnupgDetachedSignatures`: GnuPG's detached signature
    verifies here and a changed text does not; ours verifies in GnuPG.
- Screenshots looked at: the composer with the toolbar and a formatted
  signature, a reply to HTML mail with it, Settings with the list (English,
  Arabic, phone), the signature editor (English, Arabic, phone). New shots:
  `composer-formatting`, `signature`, `signature-ar`, `settings-ar`,
  `phone-signature` (pages `formatting` and `signature`).
- Translations complete in all ten languages (machine-made).

**Not verified:**
- Typing on a real display, and above all through an input method: Android's
  keyboard and CJK composition commit text differently from key events, and
  whether the pending format catches that commit is untested.
- The signature menu in the composer: it is a popup, so no screenshot shows
  it, and the swap was tested on `SignatureRange`, not through the view.
- Signed-only mail from a real client (Thunderbird, Delta Chat, K-9). The
  fixtures are made here and by GnuPG. `scripts/e2e.py` against
  `server/compose` passes with this work (after adding the user to the
  `docker` group), but it sends no signed-only mail.
- Signatures syncing over anything but the loopback transport.

## Trap 38 fixed, inline PGP, GnuPG through Dovecot (2026-10-11)

- **Stopping no longer waits for the server.** Trap 38 was real: stopping an
  account blocked the main thread in `wait()` while the worker sat in a
  socket wait that only the 120 s timeout ended (the retention pass, or the
  IDLE handshake). In the tests the fake server lives on that blocked
  thread. `SyncSocket` waits now poll `ServerSettings::abort`, which the
  worker sets to its stop flag. The fake server forgets dead idlers and
  announces mail that came between SELECT and IDLE.
- **Inline PGP** is decrypted and verified: the first armoured block in the
  text part (a PGP message or a cleartext-signed text) is replaced by what
  it holds, decoded in the part's charset, with the text around it kept.
  An HTML alternative showing the same armour is dropped. Verification is
  tried again after the message's own Autocrypt header taught the key.
  "Save decrypted" writes the text.
- `e3mail-cli key` prints the account's public key, armoured.

**Verified here:**
- `tst_engine::stopDoesNotWaitForTheServer`: a stalled fake server, then
  `stop()` returns in about 1 s. Without the fix it took 119.5 s, trap 38
  exactly. The engine suite ran five times in 4.0 to 4.5 s.
- `tst_engine::inlinePgp`: encrypted and signed in Latin-1 with text around
  it, cleartext-signed, the same tampered, a stranger's key, and an HTML
  alternative; the decrypted export. Turning off the inline step, or its
  second try, failed it.
- `tst_crypto::gnupgClearsigned`: GnuPG's `--clearsign`, read with and
  without the signer's key, dash-escaping undone, a tampered text unsigned.
- `scripts/e2e.py` against `server/compose`, all passed, with a new step 5:
  a GnuPG sender's PGP/MIME signed, cleartext-signed and inline encrypted
  mail, delivered by Dovecot's LDA, each arrives signed (and encrypted),
  not verified, and without armour.

**Not verified:** inline PGP from a real client (Enigmail-era Thunderbird,
Mailvelope); a message holding more than one armoured block (only the first
is read); PGP/MIME inside an inline message.

## Self-signed servers: certificate pinning (2026-10-11)

[ADR 0017](adr/0017-certificate-pinning.md). When TLS refuses a server's
certificate, setup shows why, its SHA-256 fingerprint, subject, issuer and
expiry, and "Trust this certificate". Trusting pins that one certificate for
that server (`in_cert_sha256`, `smtp_cert_sha256`, never synced); any other
certificate from it is refused, even one TLS would trust. SMTP on the same
host with the same certificate is pinned along. A running account whose
certificate is refused goes to status `cert`; Settings shows the new
fingerprint with "Trust this certificate", and the pinned ones with "Forget".
`e3mail-cli cert` prints a server's certificate; `add --in-cert/--smtp-cert`
pin from the command line. `--insecure` stays for tests.

**Verified here:**
- `tst_net::certificatePinning` (implicit TLS and STARTTLS against a
  `QSslServer` with the committed `tests/data/tls-cert.pem`): refused with the
  right fingerprint, subject and reasons; accepted when pinned; refused when
  another is pinned. `pinRefusesATrustedCertificate`: with the certificate
  added as a CA, a different pin still refuses it. Not ignoring the pinned
  certificate's errors failed the first; dropping the check after the
  handshake failed the second.
- `scripts/e2e.py`: `e3mail-cli cert` reads the test server's self-signed
  certificate on all five ports; carol now logs in over STARTTLS with the
  pin instead of `--insecure`; a wrong pin is refused. All passed.
- The real setup form against `server/compose` (a temporary hook filled in
  carol and pressed Connect, then Trust; not in the tree): the card showed
  the server's fingerprint and Qt's reason, in English and Arabic, and
  trusting created the account with both pins stored.

**Not verified:** the Settings card for a changed certificate (no test
server rotated its certificate); Android reaching `server/compose` through
setup, which this was for (Next #7); a certificate chain where the first
certificate is not the server's own.

## P8 slice 2: devices over Iroh (2026-10-11)

The transport is in ([ADR 0010 amendment](adr/0010-multi-client-over-iroh.md)).
`src/p2p/` is a Rust crate (`e3p2p`, iroh 1.3, no iroh-blobs) with a
non-blocking C ABI (`e3p2p.h`), built by cargo through Corrosion
(`cmake/E3mailP2p.cmake`, `E3MAIL_P2P`, on by default).
`sync::IrohTransport` implements `DeviceTransport` over it: one QUIC
connection per pair of devices, framed messages, a hello naming the device,
strangers refused by the crate before a byte is read. `Account` starts it
with the worker when a device with an endpoint is paired, pushes after every
change (200 ms debounce), and dials paired devices every minute. Migration 4
gives `devices` an endpoint id, an address and the peer's last version map.
Each device's Iroh key (`p2p_secret`) and relay setting (`p2p_relay`) stay
on that device.

**Verified here:**
- `cargo test` (the ctest `p2p_cargo`): framing; two endpoints on this
  machine with the relay off exchange frames both ways, one of 3 MiB; a
  stranger is closed without its frame being delivered.
- `tst_p2p`, two devices of one account over real endpoints, relay off: a
  message B never fetched arrives from A as a raw blob, decrypts, and A's
  read state follows; B archives and A follows live; an unpaired endpoint
  gets nowhere; after B's endpoint stops and starts again it is dialed back
  and changes flow. Five runs, 2.7 s each. Letting every endpoint in (in
  the crate) failed the stranger test.
- `tst_sync` unchanged, now using the shared `tests/DeviceClone`.
- `cmake --preset android-x64` builds a signed APK with the crate inside
  (50 MB, was 43), once cargo links through the NDK's
  `x86_64-linux-android28-clang` (trap 43).

**Not verified:**
- Any relay, or n0's address lookup: every test runs with the relay off on
  one machine. Two machines on different networks have never connected.
- Installing any of it on its own platform. CI (run 38189964407, branch
  `compose-formats-signatures`) builds and tests everything with the crate
  on Linux, macOS and Windows, builds both APKs and boots the x86_64 one in
  an emulator (trap 48). The release workflow builds every package with it
  (run 38264335541, from the branch, after trap 49), but nothing is published
  from that.
- A large first transfer: blobs travel one frame each (up to 64 MiB), with
  no flow control beyond QUIC's; a mailbox of several gigabytes has not been
  tried.

## P8 slice 3, first half: pairing (2026-10-11)

A new device joins an account with a code ([ADR 0010 amendment](adr/0010-multi-client-over-iroh.md)).
Settings, Devices, "Pair a new device…" shows a QR code and the same code as
text; on the new device, setup offers "Copy an account from another
device…", where the code is pasted. The existing device asks whether to let
"Laptop" in; then the new device pulls the database and every blob, checked
by SHA-256, plus the passwords, and becomes a device of its own (id, Iroh
key, name). A `device.pair` op tells the other devices, and Remove sends
`device.unpair` and drops the device at once (ADR 0013 amendment). Settings
lists the devices, online or last seen, the device's own name, and the
relay: n0's public relays, one the person runs, or none.

`engine/Pairing` holds both sides. `e3mail-cli` gains `devices`,
`pair-offer [--yes]`, `pair-join <code>` and `run [seconds]`, and
`scripts/p2p-e2e.py` uses them.

**Verified here:**
- `tst_p2p` (9 tests, relay off, loopback only): a full pairing (the new
  device has the mail, decrypts it, has its own id, key and name, the
  password, and server acks for what the copy holds; A records it and B
  learns of it through `device.pair`; then A's read state reaches it); the
  code refused a second time; Deny refused; a wrong token never asked
  about; a blob changed on disk refused by its hash; a removed device
  dropped and refused. Thirty runs in a row without a failure, after
  trap 45.
- `scripts/p2p-e2e.py` against `server/compose`, three runs, all passed:
  two `e3mail-cli` processes pair with a code; the server keeps alice's new
  message until the second device has it; it reaches B; A's accept and
  archive reach B; then the server copy is deleted.
- `scripts/e2e.py` still passes.
- Screenshots: Devices (English, Arabic, phone), the pairing dialog with its
  QR code (English, Arabic, phone), the join dialog.

**Not verified:**
- Scanning the QR code: there is no camera scanning; the code is pasted. No
  phone has read the QR code shown on screen.
- Pairing over n0's relay, or between two machines.
- A large mailbox: the copy is pulled in 1 MiB pieces, eight at a time,
  measured only on small fixtures.
- Removing a device while it is offline: it is refused when it comes back,
  and the other devices learn of the removal, but what the removed device
  shows then has not been looked at.

## P8 slice 3, second half: the mailbox fallback (2026-10-11)

Devices that are never online together sync through the mailbox
([ADR 0010 amendment](adr/0010-multi-client-over-iroh.md)). Five minutes
after a change, if a paired device is away and lacks this device's newest
ops, `sync::MailboxFallback` queues a mail to the account's own address:
`X-E3-Sync`, encrypted to the account's key and signed with it, holding the
sender's own ops (up to 500) and its whole version map. Ingest hides it and
applies its ops only if the account's own key signed it and the sender is a
paired device. Phase 8 is done.

Two fixes came out of this work:
- **A replaced connection lost what was sent on it.** When both devices
  dialed at once and the newer connection won, `SyncSession` was not told,
  so ops sent on the closing connection counted as delivered and were never
  sent again. `scripts/p2p-e2e.py` failed about one run in five because of
  it. The switch now looks like a reconnect.
- **Hidden sync mail is no longer recorded as `msg.add`**: every device
  gets it from the server.

**Verified here:**
- `tst_sync::mailboxFallback`: two devices that never connect; A's read
  state reaches B by mail, the mail is hidden, a second call sends nothing,
  B's answer tells A what it holds, nobody mails again, and the server lets
  go of everything but the last sync mail.
  `mailboxFallbackInBatches`: 600 ops go as 500, an answer, then the rest
  (fails without the answer to a full mail). `forgedSyncMailIsIgnored`: a
  sync mail Bob signed, claiming to be A, trashes nothing.
- `tst_p2p::simultaneousDials`: five rounds of both dialing at once; each
  change arrives. Without the reconnect fix it failed every time.
- `scripts/p2p-e2e.py`: ten runs in a row passed after the fix.
  `scripts/e2e.py` passes.

**Not verified:**
- The fallback against `server/compose`: the live script runs both devices
  at once, so it never needs the mailbox. It was tested against the fake
  server only.
- The five-minute timer in the running app: tests call `mailFallbackNow()`.
- The last sync mail stays on the server until the devices next exchange
  anything; how many pile up over weeks of one device being away has not
  been measured.

## Qt 6.10 and Google Play (2026-10-12)

The project builds with Qt 6.10.3 everywhere, and Android targets API 36, so
that the app can go on Google Play ([ADR 0016](adr/0016-android.md),
amendment 2026-10-12). Play takes new apps and updates only when they target
API 36 and their native libraries support 16 KB pages, and the free Qt 6.8
(6.8.3, aligned to 4 KB) cannot do either. The release workflow now checks
that the tag equals the project version (now 0.2.2: v0.2.0 and v0.2.1 were
tagged at 0.1.5, and v0.2.2 first at 0.2.1, which the check stopped, run
38313229963), builds a signed arm64 bundle with an upload key, and sends each
tagged release to Play's internal testing track as a draft. Google keeps
the app signing key, so Play and GitHub packages cannot update each other.

**Verified:**
- CI on Qt 6.10.3 (run 38297600372): Linux, macOS and Windows build with
  warnings as errors and pass all 17 suites; both APKs build. Qt 6.10 warned
  that `StandardKey.New` and `Find` have several bindings on Linux and macOS,
  which failed `app_smoke`; the shortcuts now take `sequences`.
- The local x86_64 build: all 81 native libraries in the bundle are aligned
  to 16 KB (`readelf`, `0x4000`), e3mail's own included; the APK reports
  `targetSdkVersion 36`, `compileSdkVersion 36`, versionCode 201. The bundle
  signs and verifies with `jarsigner` and a throwaway upload key.
- The x86_64 APK boots on Android 16 in CI's emulator and draws setup with
  the first-run dialog (trap 50), and on Android 14 here.
- Edge to edge: on Android 16 the window is drawn under the status and
  navigation bars, but Qt 6.10 keeps its content clear of them. `SafeArea`
  margins on the main layout and setup came out as zero there (the screenshot
  did not move). The drawer, which lives in the overlay, keeps them.

**Not verified:**
- **The Back key on Android 16.** The manifest opts out of predictive back
  (`enableOnBackInvokedCallback="false"`), as Qt 6.10's own template does,
  so Android should keep sending Back; nobody has pressed it. The emulator
  here cannot run API 36 (its system server restarts in a loop in 1.5 GB of
  a 6 GB machine).
- **The drawer's margins**: it needs an account to open, and none was added.
- **The Play upload** was verified later: v0.2.2 (run 38314064978) signed
  its bundle with the upload key and uploaded it to the internal testing
  track as a draft, with no bundle uploaded by hand first. The ADR's step 3
  said that was impossible; it was wrong, and is corrected there.
- Anything on a phone, as before.

## Pairing on Android, the block buttons, recipients in the book (2026-10-13)

Three reports from the Android build.

- **"Pair a new device…" killed the app on Android.** Reproduced on the
  API 34 emulator with a Release APK: `SIGABRT` in a `tokio-rt-worker`, abort
  message `android context was not initialized`, from `ndk_context`, reached
  through `netdev::route` (netwatch's default route) when the Iroh endpoint
  started. iroh-dns reads the nameservers the same way. Both need
  `ndk_context` to hold the Java VM and the application context; without
  them they panic, and the crate builds with `panic = "abort"` (trap 52).
  The endpoint starts lazily, at the first pairing, unless a device is
  already paired, so the click was the first time it ran. A phone with a
  paired device would have died at launch, and the join side the same way.
  `e3p2p_android_init` installs the context once (through
  `iroh::dns::install_android_jni_context`); `IrohTransport` calls it under
  `Q_OS_ANDROID` with `QJniEnvironment::javaVM()` and a global reference to
  the application context. `QrImageProvider` now catches
  `qrcodegen::data_too_long` instead of letting it end the app; the code is
  still shown as text.
- **The block buttons** (heading, quote, lists) were broken in five ways,
  each now a test in `tst_formatting` that failed before (7 of 11 new tests):
  a list could not be turned off (the paragraph went back into it, and every
  other item left it); bullet to numbered split the list instead of
  switching it; a heading or quote on a list item stayed in the list, so
  `emit` dropped the heading and wrapped the list in a quote; leaving a
  heading left the text bold; and a heading on text already typed was never
  bold at all (`mergeBlockCharFormat` only reaches new text), so the button
  looked dead. The choice is now made by the first paragraph selected, the
  kinds exclude each other, a whole list switches style, and a heading is
  bold and sized as Qt's own `<h2>` import does.
- **Everyone written to is in the address book** ([ADR 0008
  amendment](adr/0008-strangers-wait-and-trash-is-the-only-destroyer.md)):
  origin Manual and a `contact.accept` op per new recipient, so other
  devices let their replies into the Inbox too; before, writing made them
  known on the sending device only. Never ourselves, never "verified".

**Verified here:**
- `ctest --preset dev`: all 17 suites pass. New: `tst_formatting` (11 block
  tests), `tst_engine::recipientsJoinTheBook`,
  `tst_sync::recipientsJoinTheBookEverywhere`; the last two failed without
  the change.
- The block buttons drawn offscreen (a heading, a quote, a numbered list that
  was bulleted) and the HTML they emit, looked at.
- Android: the crash above, on the pre-fix Release APK, opening the pairing
  page through `--page pair` (Qt's `applicationArguments` extra) on the
  fixture account pushed into the app's files with `adb root`. With the fix,
  the same steps start the endpoint (`devices: endpoint …` in logcat) and
  show the dialog: the accessibility tree has the QR code, the
  `E3PAIR1:` code carrying n0's relay and the emulator's addresses, Copy and
  Cancel. About two minutes later the app ended with `System.exit(0)` after
  Android sent an application-info change (the `uiautomator` dump loading
  into it) and destroyed its surface, and Android restarted it; no abort.
  Whether a real phone does that has not been looked at.
- Again after a reboot of this machine, with memory free: the emulator
  booted with `swiftshader_indirect` and drew (with the diagonal tears noted
  under "Android"). Through the real path, tapped: drawer, Settings, Devices,
  "Pair a new device…" with n0's relays chosen. The dialog drew its QR code,
  code, Copy and Cancel; logcat had `devices: endpoint …` and no abort; the
  same process was alive three minutes later. With no `uiautomator` dumps
  this time there was no exit, so the earlier `System.exit(0)` was the dump.
- The block buttons by touch. Typed with `adb shell input text`: bullet
  on, Enter continuing the list, bullet off on that line only (the line
  above kept its bullet), numbered on a bulleted line. Typed on Gboard key
  by key: bullet on and off, then heading making the existing text large
  and bold and the next words typed staying in it, all while the keyboard
  held a word in progress; tapping into another line and typing on was
  clean too.
- `scripts/e2e.py` against `server/compose`: all passed, once its mailboxes
  were emptied (a message left in dana's from an earlier run made "it stays
  on the server" count two). `scripts/p2p-e2e.py`: five runs, all passed.

**Not verified:**
- A real phone; pairing two devices on Android; the Join side on Android.
- Text typed with `adb shell input text` goes behind the keyboard's back:
  Gboard kept "one" as its word in progress while other words arrived, and
  after a block button changed the document it committed "one" again at the
  cursor, then again elsewhere. Typed key by key, the same steps were
  clean, so this is taken as the tool's, not the editor's; a real keyboard
  in other languages, or swipe typing, has not been tried.

## The tag is the version (2026-10-14)

v0.2.3 was published while `CMakeLists.txt` still said 0.2.2. The release
workflow's check stopped it (run 38435223872): the v0.2.3 release has no
packages, and nothing went to Google Play. Now nothing in the source names
the version ([ADR 0016 amendment](adr/0016-android.md)):

- The release workflow runs when a release is **published** (Draft a new
  release, a new tag `vX.Y.Z`, Publish), takes X.Y.Z from the tag and passes
  it to every build as `-DE3MAIL_VERSION`. Pushing a tag alone builds
  nothing. A tag that is not `vX.Y.Z`, or has a minor or patch of 100 or
  more, fails before anything builds.
- Run by hand, it takes a `version` input and builds without publishing.
- Without `E3MAIL_VERSION`, CMake takes the newest `vX.Y.Z` tag
  (`git describe`); without git, 0.0.0 (Android version code 1).
- The workflow no longer forces "pre-release"; it keeps what the release was
  published as (`action-gh-release` keeps an existing release's flag and
  notes when not given them).

**Verified:**
- Locally: the version from git (0.2.3), given (0.2.4), refused ("0.2"),
  and 0.0.0 without git, with a warning. Android: 0.2.4 gives version code
  204, 0.0.0 gives 1, 0.100.0 is refused. The workflow's version step, run
  with bash against sample refs, takes `v0.2.4` and `v1.10.0` and refuses
  `v0.2`, `v0.2.100` and `release-1`.
- Run 38607415924, by hand on the branch as 0.2.4: every job passed. The
  Linux packages are named 0.2.4; the arm64 APK says versionCode 204,
  versionName 0.2.4; the Play bundle carries 204 and verifies with the
  upload key.

**Verified by v0.2.4 (run 38618309691):** publishing the release ran the
workflow, every package was built as 0.2.4 and attached (16 files), and the
release kept what it was published as. The Play upload failed at first (trap
53); after automatic translations were turned off in Play Console, a
re-run of that job alone uploaded the bundle (code 204) to the internal
track as a draft. v0.2.3's tag and its empty release are still on GitHub.

## Scanning the pairing code (2026-10-16)

The join dialog has "Scan QR code" next to the code field ([ADR 0010
amendment](adr/0010-multi-client-over-iroh.md)). The camera view replaces
the form; the first QR code holding an `E3PAIR1:` code fills the field, and
"Type the code instead" goes back. Other QR codes are ignored.
`QrScanner` (QML element, Qt Multimedia's `QVideoSink`) passes frames,
scaled to at most 1280 px, to `qrdecode::pairingCode` (zxing-cpp 2.3.0,
fetched pinned, readers only; 3.1.1 failed to build with Xcode 15 in CI) on a worker, one frame at a time.
The camera is asked for through `QCameraPermission` when the button is
pressed. `E3MAIL_CAMERA` turns it off; without Qt Multimedia, CMake warns and
builds without it. The workflows and `scripts/android-toolchain.sh` now
install Qt's `qtmultimedia` module.

Android: the manifest now lists its permissions itself ([ADR 0016
amendment](adr/0016-android.md)). Letting androiddeployqt insert them would
have added RECORD_AUDIO, BLUETOOTH and MODIFY_AUDIO_SETTINGS from Qt
Multimedia. The camera is optional (`uses-feature … required="false"`).

**Verified here:**
- `tst_qrscan`: a long pairing code (n0's relay and six addresses, 662
  characters: QR version 18, 89 modules, 2 px each at the dialog's 260 px)
  drawn by `QrImageProvider` exactly as the dialog draws it reads back
  exactly. The same code turned 0°, 15°, 90° and 180°, shrunk, blurred,
  dimmed and noisy on a grey background (one of them looked at as an image)
  reads back too, and so does an inverted one. A web-address QR code is read
  but not taken as a pairing code (failed when the filter was removed); an
  empty image gives nothing.
- `ctest --preset dev`: all 18 pass, on Qt 6.12 here.
- Screenshots: the join dialog with the button (desktop; phone in Arabic) and
  the scan view without a camera (desktop, Arabic, phone). Offscreen there is
  no camera, so `E3MAIL_SCREENSHOT_CAMERA` shows the button for these.
- `cmake --preset android-x64` builds with the camera. The APK asks for
  exactly INTERNET, ACCESS_NETWORK_STATE, WRITE_EXTERNAL_STORAGE (max 29),
  POST_NOTIFICATIONS and CAMERA, with the camera not required. Qt Multimedia
  and its FFmpeg add 20.8 MiB of libraries to the x86_64 APK (uncompressed,
  as the APK stores them), plus zxing inside `libe3mail`.
- On the API 34 emulator, by taps: setup, "Copy an account from another
  device…", "Scan QR code" (shown, since the emulator has a camera). Android
  asked "Allow e3mail to take pictures and record video?"; after "While
  using the app", the camera service opened camera 10 for e3mail at
  1280×960 and the scan view showed the emulator's virtual room live.

**Not verified:**
- **A code read through a camera.** The emulator's virtual scene would not
  take a picture of a code (`virtualscene-image` failed with "Failed to find
  ColorBuffer", no GPU here), so no frame with a QR code reached the reader
  except in the test. Whether a phone reads a 260 px code with 2 px modules
  from a laptop screen is the open question; if it struggles, draw the
  dialog's code larger or shorten the code.
- The scan view on the emulator drew with the same diagonal tears as the
  rest of the app there (see "Android").
- "Don't allow", and the denied state after it.
- Desktop webcams: the button shows wherever Qt sees a camera, but none was
  tried. macOS will ask for the camera through its own prompt.
- The AppImage: `build-appimage.sh` now names `multimedia` for linuxdeploy's
  Qt plugin, but no AppImage was built here; CI's release run will show
  whether the FFmpeg plugin travels with it. The Windows and macOS packages
  rely on Qt's deploy script picking up Qt Multimedia, also untried.
- A release launched with arguments: Qt refuses `applicationArguments` in a
  release APK ("not allowed to use extra arguments in non-debug mode") and
  the app ended with exit code 1, so `--page` works only in debug APKs.

## P8 finished: relay, mailbox fallback live, removed devices, Android in the background (2026-10-16)

What `todo.md` still listed for P8, short of hardware this machine lacks.

- **A relay beside `server/compose`.** `docker compose --profile relay up -d
  --build` adds iroh-relay 1.3.0 (the version `Cargo.lock` has) in its
  development mode, plain HTTP on 127.0.0.1:3340. The crate gained a
  relay-only mode (`p2p_relay_only`, no IP transports at all, for tests) and
  `e3p2p_conn_path`, so each connection logs whether it is direct or
  relayed and `e3mail-cli run` prints it. `scripts/p2p-e2e.py --relay
  http://127.0.0.1:3340` pairs and syncs through it.
- **The mailbox fallback against Dovecot.** `e3mail-cli fallback-now` mails
  this device's changes to itself and sends them; `E3MAIL_FALLBACK_SECONDS`
  shortens the five-minute timer. `scripts/p2p-e2e.py --fallback` never runs
  both devices at once.
- **A device removed while away** used to dial forever, keep every server
  message waiting for an acknowledgement from the device that removed it,
  and show nothing. Now the refusal says "not paired" (the crate used to
  report every close as "connection lost"); a device refused by one it was
  paired with more than ten minutes ago drops it, without an op, and
  Settings, Devices says who removed it ([ADR 0010
  amendment](adr/0010-multi-client-over-iroh.md)).
- **Android in the background** ([ADR 0018](adr/0018-background-sync-on-android.md)):
  "Keep syncing in the background", off by default, runs `E3SyncService`, a
  `specialUse` foreground service with a notification and Stop. The manifest
  now sets `android.app.background_running`, without which Qt freezes its
  own event loop as soon as the app leaves the front.
- DESIGN.md no longer says pairing uses iroh-blobs.

**Verified here:**
- `scripts/p2p-e2e.py --relay`: five runs, all passed. The code holds only
  the relay; both sides report the path as "relay"; the relay's log (now at
  info) shows both endpoints as its clients.
- `scripts/p2p-e2e.py --fallback`: three runs, all passed. A's accept and
  archive reach B by mail alone; the sync mail is hidden; B's answer lets A
  delete the server copy; ten rounds of trash and restore, one device at a
  time, each followed by B. **One** sync mail was left on the server after
  the ten rounds each time.
- `scripts/p2p-e2e.py` (direct) and `scripts/e2e.py`: passed.
- `tst_p2p::removedWhileAwayLearnsIt`: B is removed while stopped, starts,
  is refused on its first dial and drops A, with `p2p_removed_by` "A" and no
  op. Before the crate fix it took 34 s (the 60 s dial backoff), learning
  only by chance. `removedDeviceIsRefused` now also checks that a refusal
  right after pairing removes nothing; it failed with the ten-minute check
  taken out.
- `ctest --preset dev`: all 18 pass.
- Screenshots: the removal notice (desktop, Arabic, phone).
- **The emulator (API 34), against this machine**: a phone device paired by
  `e3mail-cli` and pushed into the app's files, a desktop device running
  `e3mail-cli run`, direct paths, relay off.
  - With background sync on, the service ran in the foreground (type
    specialUse) with its notification. After Home, the activity stopped and
    the process stayed at state 4 (foreground service). A block made on the
    desktop and a new message both reached the phone's database.
  - **Off, as the control**: the cached process (state 15) still got one
    change in the seconds before Android froze it, and then, frozen,
    nothing for 100 s while the desktop device ran.
  - **On again, a minute in the background, then forced deep Doze**
    (`dumpsys deviceidle force-idle`, battery unplugged): not frozen, and
    both the change it had missed and a new one arrived.

**Not verified:**
- Two machines on different networks, or n0's relays: still all on one
  machine.
- A real phone, for hours: battery, and makers' power managers, which are
  known to end foreground services Android itself keeps.
- The notification's Stop button: not pressed, only the setting.
- IMAP IDLE in the background on its own: the new message may have come
  from the desktop device rather than from the server.
- Google Play's acceptance of `specialUse`: its declaration has to be made
  in Play Console before a release with this reaches testers.
- `background_running` is now on whether or not the service is. Without the
  service the emulator froze the process within a minute, as Android 14
  does; older Android versions and some makers do not freeze cached apps,
  and there e3mail now keeps syncing in the background until the process is
  ended, where before Qt paused.

## OAuth 2 for Gmail and Outlook (2026-10-16)

Accounts can sign in with Google or Microsoft instead of a password
([ADR 0019](adr/0019-oauth-for-google-and-microsoft.md)).

- **Servers:** XOAUTH2, or OAUTHBEARER, in IMAP, POP3 and SMTP (`net/Sasl`).
  `ServerSettings::accessToken` replaces the password when set.
- **Renewal:** `net::oauth::TokenSource` in the core renews on the worker's
  thread, with plain QtNetwork. The worker renews once and retries when a
  server refuses a token early. `invalid_grant` gives status `auth`, and the
  sidebar reads "Signed out by Google — sign in again" (click to do so).
- **Sign-in:** `src/oauthflow` (`e3oauthflow`, QtNetworkAuth): PKCE, a
  listener on 127.0.0.1, the system browser. Setup offers it where ISPDB
  names the issuer or the domain is Google's or Microsoft's, and only with a
  client ID. `e3mail-cli add --oauth google|microsoft` prints the URL.
- The refresh token is kept as the passwords are (keyring, or
  `oauth_refresh`) and travels with pairing. Microsoft's rotated ones replace
  it. The account keeps its client ID and token URL.
- Client IDs: CMake options read from the environment. The release workflow
  passes the repository secrets `E3MAIL_OAUTH_GOOGLE_ID`,
  `E3MAIL_OAUTH_GOOGLE_SECRET` and `E3MAIL_OAUTH_MICROSOFT_ID`, none set yet.
  Qt's `qtnetworkauth` module is now installed by CI, the release workflow
  and `scripts/android-toolchain.sh`.

**Verified here:**
- `tst_net::oauth`: XOAUTH2 and OAUTHBEARER (the fake refuses the wrong
  one), inline and after a continuation, on IMAP, POP3 and SMTP. An expired
  token is an AuthError carrying the server's JSON, with the exchange
  ended properly.
- `tst_oauth` (new): the whole browser sign-in against `FakeOAuthServer`. The
  authorization URL carries PKCE S256, the scopes, `access_type` and
  `login_hint`; the browser's return is exchanged with the verifier, which
  the fake checks against the challenge. A forged `state` ends the sign-in
  with nothing exchanged. Also: renewal, caching, early renewal, rotation,
  revocation as AuthError, providers by domain and issuer, ID tokens, and
  the SASL strings against Google's and RFC 7628's examples.
- `tst_engine::oauthTokens` (IMAP and POP3): fetch and send by token, a
  token refused early renewed once and the account online, a rotated refresh
  token stored, a revoked one giving `auth` and "Sign in again". It fails
  with the renew-once retry taken out.
- `tst_autoconfig::parsesOAuth` on Thunderbird's real ISPDB file for
  gmail.com (`tests/data/ispdb-gmail.xml`).
- `tst_p2p::pairing`: the refresh token reaches the new device.
- `ctest --preset dev`: all 19 pass. `scripts/e2e.py` passes, so passwords
  are unchanged on the real servers.
- `e3mail-cli add --oauth google` without an ID says which variable to set.
- Screenshots: setup with "Sign in with Google" (desktop, Arabic, phone).
- The x86_64 APK builds with `libQt6NetworkAuth`.

**Not verified:**
- **Any real provider.** There are no client IDs yet, so no Gmail or Outlook
  account has signed in, renewed, or fetched by token. That is the first
  thing to do once the apps are registered (ADR 0019 says how).
- The browser opening and coming back in the running app, on any platform,
  Android included (the loopback there is the open question in ADR 0019).
- "Sign in again" from the sidebar: built, not clicked.

## Encrypted backups (2026-10-17)

An account can be backed up, encrypted, to a folder, WebDAV, S3, SFTP,
Google Drive or OneDrive, and restored as a new device
([ADR 0020](adr/0020-encrypted-backups.md)).

- `src/core/backup/`:
  - `Crypto`: Botan, now linked directly; Argon2id, XChaCha20-Poly1305 and
    HMAC, using only APIs that Botan 2.19 and 3 share.
  - `Repository`: the format, incremental upload, read-back check, retention
    and restore.
  - `Destination` and its implementations: `FolderDestination`, `WebDav`,
    `S3` (SigV4, makes the bucket), `Sftp` (libssh, host key pinned),
    `Cloud` (Drive, OneDrive).
- `engine/Backups`: setting up per device (secrets in the keyring), running
  on a thread with a database connection of its own, staging a restore and
  adopting it. Pairing's database copy is now `snapshotDatabase()`, and the
  device-only settings are one list, `cfg::DeviceOnly`.
- **The app:**
  - Settings, Backups: the form, a recovery code, "Back up now", the last
    result.
  - Setup: "Restore from a backup…".
  - Daily backups while e3mail runs (`MailApp`).
- **The CLI:** `backup-setup`, `backup-now`, `backup-list`, `backup-forget`,
  `restore`.
- **Test servers:** `server/compose --profile backup` runs Versity's S3
  gateway (MinIO no longer publishes images), rclone's WebDAV (with no
  directory cache, or it serves files deleted under it) and an SFTP server.
  `scripts/backup-e2e.py` drives them.

**Verified here:**
- `tst_backup` (new, 13 tests):
  - a round trip to a new device that reads its encrypted mail, has the
    passwords, no peers and its own id, then fetches and sends;
  - the second backup sends only what changed;
  - no blob hash, address or text appears in any file of the repository;
  - a wrong passphrase, a flipped byte and an object put in another's place
    are all refused, and a failed restore leaves nothing behind;
  - retention over 41 daily snapshots, with grace for new objects;
  - two devices in one repository, with a wrong passphrase refused on the
    second;
  - Drive and OneDrive against `FakeCloud`, with paged listings, an expired
    token renewed, and a 5 MiB message (OneDrive's upload session);
  - AWS's SigV4 test vectors (get-vanilla, query order), a Nextcloud
    PROPFIND, Botan against RFC 4231.
- Breaking the name binding (sealing without the object's name) did **not**
  fail the swap test, because the content hash catches the swap first. The
  binding is checked directly in `cryptoBasics`.
- `scripts/backup-e2e.py` against WebDAV, S3 and SFTP, three runs after the
  last fix:
  - `tst_backup`'s live checks (put, get, list, remove, backup and restore);
  - the CLI as a person would use it: the SFTP host key shown then pinned, a
    backup, a second one sending only the changed database, the listing, a
    wrong passphrase refused, and the restore on a new data directory whose
    note decrypts.
- Three real bugs found by this: two backups in one second overwrote each
  other (names now carry milliseconds); WebDAV's "GMT" dates did not parse;
  S3 listing pointed at the prefix, not the bucket.
- `ctest --preset dev`: all 20 pass. The x86_64 APK builds with backups
  (without SFTP).
- Screenshots: Backups, set up and not, desktop, Arabic and phone; the
  restore dialog, desktop and Arabic phone.

**Not verified:**
- Google Drive and OneDrive themselves: fakes only, until the OAuth clients
  exist.
- Real S3 (AWS, Backblaze, R2), Nextcloud, or an SFTP server with a key
  file: only the containers here, with passwords.
- The release packages carrying libssh (AppImage, `.deb`, Windows, macOS):
  not built yet. CI (run 39088491082) builds and tests everything on Linux
  (Botan 2 and the distribution's libssh), macOS and Windows (vcpkg's
  libssh), and builds both APKs.
- A large mailbox: objects go one request each, with no parallelism.
- The daily schedule in the running app, and the app's forms against real
  servers. They were driven only through the CLI and the tests.

## SecureJoin, and reading Delta Chat's mail (2026-10-21)

Contacts can be verified by scanning a code ([ADR 0021](adr/0021-securejoin.md)):
Contacts, the shield button, shows this account's `OPENPGP4FPR:` code and
takes someone else's, by camera or pasted. `e3mail-cli verify-invite`,
`verify-join` and `verify-status` do the same. Handshake mail is hidden; the
result is `contact.verify`, and verifying releases the person's held mail.

**What it taught:**
- **Delta Chat's newest handshake (`v=3`) needs SEIPDv2** (AES-128-OCB to a
  password from the token), which RNP 0.18 does only behind its experimental
  crypto-refresh build. Delta Chat 2.64 still answers the older four-step
  handshake, so e3mail speaks that, both as inviter and as joiner.
- **e3mail could not read any encrypted mail from Delta Chat.** Delta Chat
  hides recipients (every session key packet names key id 0). RNP ignores
  those unless `RNP_VERIFY_ALLOW_HIDDEN_RECIPIENT` is set, and even then, in
  0.18.1, tries only the first such packet: Delta Chat puts its own key
  first, so ours was never tried. `Pgp::decrypt` now sets the flag and, when
  decryption fails, retries with each later hidden packet moved to the
  front. GnuPG (`--try-all-secrets`) read the same message. Worth reporting
  to RNP upstream; not done yet.
- **Delta Chat checks that each step gossips the recipient's own key**
  (against surreptitious forwarding); e3mail now sends and checks that too.
- A worker pass sends before it fetches, so an answer leaves on the pass
  after the one that wrote it: a full handshake is seven passes between two
  e3mail accounts that only poll.
- An exception while answering a step rolled back storing the message, which
  would have been fetched forever. Ingest now logs it and stores the message.

**Verified here:**
- `tst_securejoin` (new): both verified, the shortcut when the key is known,
  a code naming the wrong key, a wrong token, a renewed code, a token signed
  by another key, cleartext and without gossip, a second device of the
  inviter answering, expiry, and the code's two text forms. Breaking the
  signer check, the gossip check, the revocation check and the code's
  fingerprint check each failed it.
- `tst_crypto::gnupgHiddenRecipient`: GnuPG `--throw-keyids`, one recipient
  and two with ours second; it fails without the reordering.
- `tst_qrscan`: a contact code photographed at 15° reads back; a pairing
  scanner ignores it.
- `scripts/interop-pass.py` against `server/compose` with
  `deltachat-rpc-server` 2.64.0 from PyPI: e3mail scans Delta Chat's code and
  Delta Chat confirms; Delta Chat scans e3mail's and finishes joining; then
  mail both ways arrives encrypted, and Delta Chat's is shown verified.
- `scripts/e2e.py`: all passed (after emptying mailboxes an earlier run left;
  it is not idempotent: section 4 leaves one message for dana).
- Screenshots: the dialog in English, Arabic and on a phone.

**Not verified:** a real camera reading a Delta Chat app's screen; the newer
handshake; Delta Chat's own view of the contact as verified (2.64's JSON-RPC
contact has no such field; the joiner's success event and the inviter's
confirmation are what was seen); two devices of the inviter answering the
same step live (a duplicate answer is expected to be harmless, ADR 0021).

## Read receipts, disappearing mail, trust by hand (2026-10-21)

P12 ([ADR 0022](adr/0022-read-receipts-disappearing-mail-and-trust.md)).
- **Read receipts:**
  - The composer can ask for a receipt.
  - Opening a message that asks sends one, once across all devices, and only
    to a trusted sender asking for it at their own address, and only while
    Settings, Read receipts allows (the default: to trusted senders).
  - Receipts that come back show as "read by …".
- **Disappearing mail:**
  - The composer offers 1 hour to 4 weeks after reading.
  - The message goes to Trash with reason Expired, checked on every worker
    pass and by a timer in the app.
- **Trust by hand:** each contact has a Trusted switch, which overrides the
  rule everywhere trust is asked, the Unverified hold included.
- **CLI:** `send --receipt --disappear`, `read`, and `contact-trust`.

**What it taught:**
- **Delta Chat honours only `Chat-Disposition-Notification-To`**, not the
  standard header, so e3mail sends both and reads both.
- **Two rules looked tested but were not.** With gating on, an untrusted
  sender's mail is always held, so the "no receipt to the untrusted" rule
  never ran: the held check stopped it first. Breaking that rule failed
  nothing until a case with gating off was added.
- **A wait loop that greps `pgrep -f "cmake --build"` matches itself**
  (its own command line contains the text) and never ends. Wait on a marker
  file instead. Several such loops were left running for an hour here.
- `make_fixtures` records the outcomes (a receipt from Mira, a countdown on
  Tomas's reply) instead of running them.

**Verified here:**
- `tst_receipts` (new) covers:
  - a receipt round trip, and an encrypted receipt for encrypted mail;
  - none to a held, untrusted or ungated stranger, under "never", or to an
    address that is not the sender's;
  - a forged receipt from a non-recipient, ignored;
  - one receipt across two devices;
  - the clock starting on read, here and from another device's `msg.read`;
  - our own copy's clock starting at sending;
  - trust given, taken away and returned to the rule.

  Breaking each rule once (the sender check, the trust check, once-only, the
  recipient check, the remote clock, the trust override) failed it.
- `scripts/interop-pass.py` against Delta Chat 2.64: Delta Chat shows its
  mail as read once e3mail reads it, and e3mail shows its own mail read by
  Delta Chat after Delta Chat marks it seen.
- `scripts/e2e.py`: all passed.
- Screenshots: the contact's Trusted switch (English, Arabic, phone) and the
  countdown badge.

**Not verified:**
- The "read by" badge is not pictured: the fixture's receipt is on a message
  that the thread screenshot shows collapsed.
- Disappearing mail against Delta Chat, which sets its timer per chat rather
  than per message.
- Thunderbird's receipts.
- The app's expiry timer firing in a running app (`expireDue` and
  `nextExpiry` are tested directly, not the QTimer around them).

## The database and blobs encrypted at rest (2026-10-21)

P11 ([ADR 0023](adr/0023-encryption-at-rest.md)).
- **The database.** Every account's database is encrypted page by page
  (SQLite3 Multiple Ciphers 2.5.1, ChaCha20-Poly1305), under a random key of
  its own.
- **Blobs** are sealed with XChaCha20-Poly1305 and named by an HMAC.
- **Where the key lives:** in the OS keyring by default; under an app
  passphrase if one is set (Settings, On this device; e3mail then asks for it
  at start, and the CLI reads `E3MAIL_PASSPHRASE`); or beside the mail where
  there is neither, which Settings says.
- **Upgrading:** a data directory from an older version is encrypted in place
  on first open.
- **Copies:** snapshots for backups and new devices carry a one-time key in
  their manifest.
- **CLI:** `at-rest` and `set-passphrase` (`E3MAIL_NEW_PASSPHRASE`).

**What it taught:**
- **SQLite3 Multiple Ciphers will not rekey a plaintext database in WAL
  mode.** A probe that seemed to show it working had reopened the file
  differently. `Database::rekey` switches to a rollback journal around the
  rekey; it only ever runs on a connection that has the file to itself.
- **`VACUUM INTO` writes a copy encrypted with the source's key**, ignoring
  a key in the target URI, so snapshots are rekeyed after.
- **Blobs can no longer be listed from the directory**: their names are
  HMACs. Backups and pairing now take the list from the database, which is
  the set worth keeping anyway.
- **Tampering with a sealed blob made it read back empty.** The pairing offer
  would then have served empty pieces, and the join could finish without the
  file. Both sides now stop on it.
- The project enabled only C++; the amalgamation needed `enable_language(C)`.
- `QVERIFY_THROWS_EXCEPTION(E, Database(path))` is a declaration (the most
  vexing parse); use braces.

**Verified here:**
- `tst_atrest` (new):
  - a new account is encrypted: no text, attachment or content hash on disk;
  - a wrong key or no key fails;
  - an older plaintext directory is encrypted on first open, its blobs
    sealed and the clear ones removed;
  - a tampered blob, or another account's blob, does not open;
  - a snapshot opens with its own key and not the account's;
  - a passphrase guards, refuses a wrong one, and can be removed.

  Breaking the snapshot rekey, the legacy sealing and the HMAC names each
  failed it.
- The whole suite (23) passes, `tst_backup`, `tst_p2p` and `tst_sync`
  included, now over encrypted stores.
- Live passes, all ok:
  - `scripts/e2e.py`;
  - `scripts/backup-e2e.py` (WebDAV, S3 and SFTP: back up, restore on a new
    data directory, the note decrypts there);
  - `scripts/p2p-e2e.py` (two processes paired over Iroh).
- Screenshots: the unlock window (English, Arabic) and Settings, On this
  device, at full length.
- Android: `cmake --preset android-x64` builds the APK with the amalgamation
  compiled by the NDK (no vcpkg SQLite), and it installs and starts on the
  API 34 emulator with no QML errors (`scripts/android-smoke.sh`). The screen
  shows the SwiftShader tearing recorded under "Android" above.

**Not verified:**
- Encryption on Android: the emulator run added no account, so no key went
  into the Android Keystore and no database was opened.
- A real OS keyring: tests and screenshots run with `E3MAIL_NO_KEYCHAIN`, so
  the guard was "beside the mail" throughout.
- Windows and macOS builds of the amalgamation (CI will tell).
- The unlock window driven by hand.
- Upgrading a real, large mailbox: only the test's small directory was
  upgraded.
- Speed on a phone.

## Structured email, trusted or inert (2026-10-21)

P13 ([ADR 0024](adr/0024-structured-email.md)), after
draft-ietf-sml-structured-email-06 and draft-ietf-sml-trust-01.
- **What is read:**
  - an `application/ld+json` part (or, in older HTML mail, its
    `<script type="application/ld+json">`), within limits on size, depth
    and item count;
  - flights, trains and buses, stays, events, parcels, orders and invoices.
- **How it shows:** a card above the body, with every value as plain text.
- **Who gets buttons:** a trusted sender whose message is signed by their
  key gets "Add to calendar…" (an `.ics` file) and "Open…" (through the
  link dialog). Anyone else gets the same facts, inert, with a note saying
  why. Nothing is fetched.

**What it taught:**
- **moc gives up on files with raw string literals** that use a custom
  delimiter, `R"json(...)json"`. It reported no classes, which surfaced
  only as "undefined reference to vtable" at link time. The test's JSON
  samples now live in `tests/data/`.
- **A `)"` inside a `R"(...)"` literal ends it early**, and GCC rejects a
  bidi control character in source (`-Wbidi-chars`). The test escapes it.
- **Breaking the "not an attachment" rule failed nothing at first.** The
  test sent JSON-LD only inside `multipart/alternative`, which is handled
  elsewhere. `partNotListed` now covers the partial representation and an
  ordinary `.json` attachment.
- **A flight's link was never read** (only events, parcels, orders and
  invoices read theirs); the first test run caught it. The parcel's
  date-only arrival showed as midnight; a screenshot caught that.
- **The `e3mail-test-webdav` container** (`rclone serve webdav`) had been
  spinning at over 200% CPU since 2026-10-17, slowing every build here.
  Restarting it brought it down. If it comes back, it is the container,
  not the build.

**Verified here:**
- `tst_structured` (new) covers:
  - the flight read in full, with its iCalendar export (times, folding);
  - only web links;
  - markup kept as text, bidi and control characters dropped;
  - too large, too deep, too many and too long, all refused or cut;
  - legacy HTML;
  - a partial representation not listed, while a `.json` attachment stays
    listed;
  - trusted and signed giving actions; unsigned, or untrusted by hand,
    giving inert.

  Breaking the signature rule, the trust rule, the link scheme, the depth
  limit and both attachment rules each failed it.
- The whole suite (24) passes; `scripts/e2e.py` all passed.
- Screenshots: a trusted flight (English, Arabic, phone) and an inert parcel
  from a stranger.

**Not verified:**
- Real senders' JSON-LD: every sample here was written by hand after
  schema.org.
- Signed structured mail from any real sender (few sign with OpenPGP), so in
  practice cards will mostly be inert.
- The saved `.ics` opened in a real calendar.
- Microdata, which is not read.

## The calendar and invitations by mail (2026-11-04)

P15 ([ADR 0025](adr/0025-local-calendar-and-invitations-by-mail.md)),
with ADR 0024 and ADR 0013 amended. Events live on the person's devices
and sync through the op-log; meetings are arranged by iTIP over mail.

- **What was wrong before:** a `text/calendar` part was dropped inside
  `multipart/alternative` and dumped as raw VCALENDAR into the body
  elsewhere (`Ingest::walk`). No iCalendar reader existed.
- **Core:** `mail/ICal` (reader, writer, recurrence), `mail/Calendar`
  (store, invitations, derivation, reminders), migration 8, ops `cal.event`
  and `cal.remove`, `Builder` and `Draft` carrying a calendar part and the
  JSON-LD Event, `Ingest` keeping the part with the message.
- **App:** a Calendar page (month and agenda), `EventDialog`,
  `InvitationCard`, reminders through the notifier, a Settings section.
  The structured card's "Add to calendar" creates a local event.
- **CLI:** `calendar`, `calendar-add`, `calendar-cancel`, `calendar-remove`,
  `calendar-export`, `invite-reply`, `invite-add`.

**What it taught:**
- **This machine had no Qt.** The project needs Qt 6.10 and the apt here
  has 6.4; Qt's mirrors were refused by the network policy. Qt 6.12 came
  from conda-forge (`qt6-main`, through `py-rattler` from PyPI, since
  micromamba's own host was refused too), RNP, Botan 2, ICU, libssh and
  json-c from apt, Rust from rustup. zxing-cpp's GitHub archive was
  refused as well, so this build has `E3MAIL_CAMERA=OFF`; everything else
  is as the dev preset builds it. The whole suite passes that way.
- **`DTSTAMP` has whole seconds.** Two answers from one attendee within a
  second (a test does that) compared equal, and the second was dropped.
  Replies are read in message-date order and an equal stamp now wins, so
  the later message decides.
- **Nested `Transaction`s do not exist (trap 41), so `Calendar::save`
  commits the event first and then calls `Compose::queue`**, which opens
  its own. A policy refusal leaves the event saved and reported.
- **lupdate does not see through a `tr()` helper.** The core's calendar
  strings were first collected under `e3::mail::Calendar` while the code
  looked them up under `Calendar`; they are now literal
  `QCoreApplication::translate("Calendar", …)` calls.
- **A source string ending in a space cannot be translated into Chinese.**
  The checker refuses `、` for `, `; weekday lists now use
  `QLocale::createSeparatedList`.
- **`GridLayout` counts the divider.** Three children in two columns put
  the agenda under the month instead of beside it.
- **`Qt.formatTime` in QML under the C locale prints seconds**; the agenda
  takes its texts from C++ (`QLocale`), like the cards.
- **The reply-merge guard in `applyEvent` is covered twice.** Taking it
  out alone did not fail `tst_sync::calendarTravels`, because `rederive`
  reads the stored REPLY again after the op is applied; taking the
  sequence guard out did fail it.

**Verified here** (Qt 6.12 from conda-forge, RNP 0.17 on Botan 2, GCC 13;
camera off):
- `ctest --preset dev`: 25 suites pass, `p2p_cargo` included. New:
  - `tst_ical` (12): Gmail-, Thunderbird- and Outlook-shaped samples in
    `tests/data/ical/` (written from knowledge of those clients, not
    captured), Windows zone names, a VTIMEZONE fallback offset, floating
    times, DURATION, alarms, REPLY and CANCEL; the write-parse round trip
    with folding at 75 octets inside UTF-8; recurrence across the DST
    changes of 29 March (Berlin) and 8 March (New York) keeping the wall
    clock, COUNT before EXDATE, monthly on the 31st skipping short months,
    UNTIL inclusive, the 1000-instance and two-year caps; hostile input
    (a giant file, no calendar, unbalanced components, markup and bidi
    controls, 300 attendees, a `javascript:` URL).
  - `tst_calendar` (10) over the fake mail system: the MIME shape sent
    and read back, Gmail's `invite.ics` not listed; organizer and two
    attendees through invitation, answer, update (sequence 1, asked
    again), one attendee taken off (CANCEL to her, a new REQUEST without
    her), cancellation, a stale REQUEST not reviving it; who may act
    (stranger with gating off: inert, added by hand without an organizer;
    with gating on: held and nothing possible; a forwarded invitation;
    a third party's "update" ignored); a stranger answering in Bob's
    name and Bob's older answer ignored; encrypted invitations whose
    summary the server never saw, answered encrypted; the structured
    card's event; reminders shown once. The trust rule, the organizer
    rule and the sequence rule each failed it when taken out.
  - `tst_sync::calendarTravels`: the record travels, the later edit wins,
    a reply derived on B survives A's edit, a newer sequence from mail is
    kept against an older op (fails without the guard), the removal rule
    both ways, the synced setting.
  - `tst_structured` still passes with `toIcs` on `ICal`.
- Screenshots looked at: `calendar`, `calendar-event`, `calendar-new`,
  `invite` (the standup thread with Ada's answer), `invite-reply`,
  `invite-inert`, `calendar-ar`, `invite-ar`, `calendar-event-he`, and
  `phone-calendar`, `phone-calendar-event`, `phone-invite`,
  `phone-calendar-ar`. They found the agenda under the month (fixed), the
  phone month sitting at the bottom of its half (fixed), seconds in the
  agenda times (fixed), and undefined bindings on cards without an
  invitation (fixed).
- The translations test: 168 new strings in ten languages, machine-made
  like the rest.

**Not verified:**
- **Any other client.** No e3mail invitation has been opened in Gmail,
  Outlook, Apple Mail or Thunderbird, and no invitation from them has
  been fetched through a real server: the samples are hand-written to the
  shapes those clients emit. Outlook's handling of our VTIMEZONE (one
  observance per transition, no RRULE inside it) is the first thing to
  look at.
- The reminder notification on a real desktop (offscreen shows none, trap
  24), and clicking it.
- The date picker, the weekday toggles and the send/cancel questions by
  hand: no screenshot shows a popup.
- The CLI commands against `server/compose` (`scripts/e2e.py` was not run:
  Docker is not available in this session; the fake server covers the
  transport).
- Android: not built here (no toolchain); the new QML uses nothing the
  rest does not, except `MonthGrid` and `DayOfWeekRow` from
  QtQuick.Controls.
- The camera: this build had it off; CI will build it on.
- A recurring event edited on two devices at once (the whole record is
  last-writer-wins, as the ADR says).

## The week and the day as hours (2026-11-10)

[ADR 0025, amendment](adr/0025-local-calendar-and-invitations-by-mail.md).
The calendar has a Month | Week | Day switch, kept per device.

- **Core:** `mail/CalendarLayout` places events in a grid of hours (bars
  for all-day and day-long events, blocks split at midnight, columns for
  overlaps, wall-clock rows). `Calendar::reschedule` and `movable` are
  what a drag may do. `LocalePatterns::hour` and `dateRange` (CLDR through
  ICU) write the margin's hours and the title's span.
- **App:** `TimeGrid.qml` (seven days, three on a phone, or one),
  `components/Segmented.qml`, `MailApp::calendarGrid`, `rescheduleEvent`,
  `stretchEvent`, `calendarMode`. A click on an empty half hour starts an
  event there. With a mouse, an event of one's own that does not repeat is
  dragged to another time or day, or by its lower edge to another length;
  a meeting asks "Send the update?" first. A finger scrolls.
- The header's arrows are chevrons now; "next" used to draw the
  mail-forward arrow.

**What it found that was already wrong:**
- **An all-day event sat a day early in the month, west of UTC.** Its days
  were taken from where its UTC midnights fall on this clock: in Chicago a
  one-day event on the 20th showed on the 19th and the 20th. The old loop,
  run under `TZ=America/Chicago` in node, gives exactly that. Occurrences
  now carry `day` and `lastDay` as dates and the month uses them. The
  calendar had only ever been looked at on a machine in UTC.
- **An event given in UTC that repeats drifted with the reader's summer
  time.** `ICal::Event::zone()` fell back to the system's zone for any
  timed event without a TZID, so `DTSTART:…Z` with an RRULE kept the
  reader's clock time, not the instant (RFC 5545). `tst_ical::recurrence`
  failed on this machine (Chicago) as merged and passed only in UTC. Now
  no zone means UTC, and a floating time keeps the zone it was read in.
  `ical_west` runs the suite again under `TZ=America/Los_Angeles`, since
  CI's machines are all in UTC.
- **The camera view's translations were gone in all ten languages.** The
  calendar's `update_translations` ran in a build without the camera,
  where `ScanView.qml` is not in the module, and lupdate dropped its five
  strings. The `translations` test cannot see that. Restored from the
  commit before (trap 54).

**What it taught:**
- **Opening the calendar as a week hung the app**, forever, at 100% of a
  core, and nothing in the suite or the screenshots saw it: both switch to
  the week after the month has been laid out once. It was found by
  starting with `calendarMode=week` in `app.ini` to look at today's
  column. gdb showed the window's polish loop going round a positioner's
  implicit size and a control's implicit width. The month's
  `DayOfWeekRow` and `MonthGrid`, hidden in the layout from the start,
  are the controls built that way; they are now made only while the month
  is shown (a `Loader`), and the hang is gone. Which of the two it was,
  and whether it is Qt 6.12 alone, is not known. `app_smoke_week` and
  `app_smoke_day_narrow_rtl` start that way, with a 60 s limit; both
  timed out before the fix.
- **`RowLayout`'s `uniformCellSizes` gives each cell the average width,**
  so "Month" was cut to "Mo…" beside "Day". `Segmented` sizes itself by
  its widest label.
- **A flick is measured in time.** Touch moves sent by QtTest with no wait
  between them cancel the press but scroll nothing; 10 ms between them
  does.
- **A test can load the app's own QML without the app.** `tst_timegrid`
  copies `TimeGrid.qml` and `Theme.qml` into an import path of its own
  (`tests/CMakeLists.txt` writes the `qmldir`) and clicks and drags the
  real file. `TimeGrid` takes what to draw as a property and only emits
  signals, which is what makes that possible. Building the two files as a
  QML module of the test's (`qt_add_qml_module`) worked here and failed on
  Windows: files outside the directory put `..` into the generated path
  (`tests/.rcc/qmlcache/tst_timegrid_../src`), a name Windows will not
  create (run 42944672771).
- **A window is not laid out until its first frame.** On CI the same test
  failed four ways with every time 90 minutes early. A run with the scroll
  state printed (branch `ci-probe`, since deleted) showed the hours 599 px
  tall when the drags began and 525 after: the days' names and the all-day
  band took their 74 px in the middle of a drag, and the hours slid down
  under the pointer. Here the first frame always came first. The test now
  waits for the hours to sit below the header. Neither Qt 6.10.3 (fetched
  with aqt into `~/.cache/e3mail-qt`, the test built alone against it,
  with and without compiled QML) nor anything else here reproduced it;
  only printing on CI did.
- **gdb may not attach here** (`ptrace_scope` 1). Run the program under
  gdb and interrupt it: `timeout -s INT 25 gdb -batch -ex run -ex
  "thread 1" -ex bt --args …`.
- **Two checks looked covered and were not**, until the mutation run: a
  finger on an event's lower edge, and an edge on an event that may not
  move. Both tests pressed while the hours were still coasting from the
  drag before, so the press never reached the event.

**Verified here** (Arch Linux, Qt 6.12, GCC 16, camera on, zone
America/Chicago):
- `ctest --preset dev`: 31 tests pass. New:
  - `tst_callayout` (21): a day alone; the reader's zone deciding the day
    and the row; two and three at once, a chain of three in two columns,
    touching events, short events ten minutes apart, a zero-length and a
    backwards one; across midnight, until midnight, late and short;
    clipping at the week's edges; all-day bars, their lanes, their dates
    in Tokyo, Los Angeles and Kiritimati; a 24-hour event as a bar and a
    23 h 59 one as blocks; Berlin's 29 March and 25 October; the hour and
    range patterns in English, German and Japanese.
  - `tst_timegrid` (8): clicks on an event, an empty half hour, a day's
    name and a bar; a drag to another time (snapped, stopped at midnight)
    and to another day; taken up and put back; what may not move scrolls
    instead and has no edge; the lower edge; a finger scrolling and
    tapping; right to left. Ten runs in a row passed.
  - `tst_calendar::reschedule`: a note moved with the rest of it kept; a
    meeting moved with "save only" (no mail, sequence unchanged) and sent
    (one REQUEST, sequence 1, Bob asked again); dropped where it was;
    someone else's meeting, a series, an all-day and a cancelled event
    refused.
  - `tst_ical::recurrence`: the UTC and the floating case above.
- **Each rule broken once** (23 changes, by script): nine in the layout,
  four in `reschedule`, the two zone rules, eight in `TimeGrid.qml` (the
  finger, the edge, what may not move, mirroring, snapping, put back, a
  drag not being a click). Every one failed a test, after the two above
  were fixed.
- **The drop itself, through the app,** by a temporary hook that emitted
  the grid's signals on the fixture mailbox (not in the tree), read back
  with `e3mail-cli calendar`: a note moved to the next day at 14:00
  (20:00Z here); its end stretched to 13:00; a meeting with attendees
  unchanged while the question was open, moved with sequence 0 on "Save
  only", and moved with sequence 1, "Updated invitation: Design review" in
  Sent and the "Invitation sent." toast on "Send".
- Screenshots looked at: `calendar-week`, `calendar-day`,
  `calendar-week-ar`, `phone-calendar-week`, `phone-calendar-day`,
  `phone-calendar-week-ar`, the month again (`calendar`, `phone-calendar`),
  and, outside the script, this week opened from the saved setting (today's
  column, the line at now) and three days in Hebrew on a phone.
- The translations test: 7 new strings in ten languages, machine-made like
  the rest, and the 5 restored.

**Verified by CI** (run 42950285025, Qt 6.10.3):
- Linux and Windows build with warnings as errors and pass all 31 tests;
  both APKs build.
- macOS, once, on that run: built, and 30 of 31 passed, every calendar
  test among them.

**macOS is out of CI and out of the release workflow (2026-11-11), at the
owner's word.** What led to it:
- GitHub cancels a `macos-14` job before it starts ("The configuration
  'macos-14-arm64-us-default' is not supported"). The last one that ran
  was on 4 November.
- On `macos-15` the job ran and one test failed, not this work's:
  `tst_net::pinRefusesATrustedCertificate`. Its first step adds the test
  certificate as a CA and expects a connection without a pin; macOS 15
  answers "The root CA certificate is not trusted for this purpose", and
  the test ends on the uncaught `CertError`. The pinning it goes on to
  test is never reached.
- The release workflow's `publish` job needs every package job, so its
  macOS leg, still on `macos-14`, would have stopped every release.

That left nothing building or testing e3mail on macOS, and v0.4.1's
workflow without a `.dmg`. It was put back the next day: see "macOS back,
and what it trusts" below.

**Not verified:**
- **Any of it by hand, on a display.** The drag was driven by QtTest's
  events offscreen: the cursor shapes, how it feels, and whether a real
  trackpad's press-and-move reaches the event before the hours scroll
  have not been seen.
- **The "Send the update?" dialog after a drag** was answered through the
  hook, not clicked; a popup is not in a grabbed screenshot. Opening it
  logs "Binding loop detected for property implicitWidth" (Qt's
  `Dialog.qml`, with `EventDialog`'s `sendAsk`); it is the same dialog
  Save has always opened, so that warning predates this work. Not looked
  into.
- **A phone.** Three days fit 400 px in the screenshot; a tap on an empty
  half hour opening a new event may be too easy to do by accident while
  scrolling, and only use will tell. Android was not built.
- **More than four all-day lanes**: the band shows four and hides the rest
  without saying so.
- **Twelve-hour locales** in a seven-day week: "10:00 AM – 11:00 AM" does
  not fit a narrow column and is cut.
- The scan view's restored translations on screen (the strings are the
  ones that were there before).

## macOS back, and what it trusts (2026-11-12)

macOS is in CI and in the release workflow again, both on `macos-15`.

- **Why the test failed.** `tst_net::pinRefusesATrustedCertificate` first
  makes the test certificate trusted by adding it as a CA. A probe on CI
  (a small Qt program and eight certificates, on `macos-15` and
  `macos-26`; branch `macos-probe`, since deleted) showed the rule:
  macOS trusts a TLS server certificate only when it is valid for 825
  days or less, whether it came from a public CA or was added by hand.

  | Certificate | macOS 15 and 26 |
  |---|---|
  | the one in `tests/data`: 100 years, CA:TRUE, no EKU | refused |
  | 100 years, CA:TRUE, serverAuth | refused |
  | 800 days, CA:TRUE, serverAuth | trusted |
  | 800 days, CA:FALSE, serverAuth | trusted |
  | 800-day leaf under a 100-year root | trusted |
  | 100-year leaf under a 100-year root | refused |
  | 30 days, made on the runner by `/usr/bin/openssl` (LibreSSL 3.3.6) | trusted |

  Qt there has only the Secure Transport backend (`setActiveBackend
  ("openssl")` fails, though Homebrew's OpenSSL is installed), and it
  reports every refusal as "The root CA certificate is not trusted for
  this purpose". Why the same test passed on `macos-14` is not known;
  that image is gone.
- **The fix is in the test.** The committed certificate lasts a hundred
  years so that it never needs replacing, and nothing that short-lived
  can be committed. On macOS the test has the system's `openssl` make a
  certificate for 30 days and uses that; elsewhere it keeps the committed
  one. The other TLS tests want an untrusted certificate and are
  unchanged. The test also fails with a message now instead of ending the
  process on an uncaught `CertError`, and puts the default TLS
  configuration back whatever happens.
- **What this says about the app:** nothing new. A person who pins a
  self-signed server (ADR 0017) is not asking macOS to trust it. Someone
  who adds their own CA to the macOS keychain and issues a server
  certificate for more than 825 days will be shown the "not trusted" card
  and can pin; that is macOS's rule, not e3mail's.

**Verified:**
- CI run 43049296918 on `macos-back`: macOS 15 builds with warnings as
  errors and passes all 31 tests, `tst_net` among them; Linux and Windows
  pass, and both APKs build (the Ubuntu jobs on a re-run, after the
  mirror came back).
- The v0.4.1 tag's CI run (43039943941) passes on a re-run of its failed
  jobs: the tagged source was sound.
- Here (Linux), with the macOS branch of the test forced on: the
  certificate made by `openssl` is trusted and the pin refuses it; with
  the CA step taken out the test fails with its message and does not
  abort.

**Not verified:**
- **The release build on `macos-15`.** Running the release workflow by
  hand on the branch was not permitted in this session, so the `.dmg`
  step (cpack DragNDrop with Qt's deploy script) has not run on the new
  image. The first release, or a hand run of the workflow, will show it.
- macOS 26: only the probe ran there, not the suite.

**v0.4.1 (published 2026-11-11 14:35 UTC) has no packages.** Its release
run (43039946436) failed on every Ubuntu runner at `apt-get`: "Temporary
failure resolving 'azure.archive.ubuntu.com'". Windows built. The same
failure hit the tag's CI run and, three hours later, this branch's first
run; the name resolved again by 01:20 UTC on the 12th. It was the
runners' mirror, not the source. Re-running the release run's failed jobs
(`gh run rerun 43039946436 --failed`) would publish v0.4.1 as tagged,
which is from before this change: without a `.dmg`.

## Our secret key, overwritten from a mail header (2026-12-22)

This is about the C++ version, its last two notes included. The Rust engine has
the same guard, behind another: `store` in `mail/keyring.rs` first loads what is
stored, and so keeps the secret. That hid that no Rust test covered the guard
itself, until it was broken on purpose at this merge; `mail/tests/threats.rs`
covers both now.

Found by reading, while the engine was rewritten in Rust (branch
`rust-rewrite`), then reproduced by a test. Versions up to v0.4.1 have it.

`Keyring::store` keeps the key from every sender's `Autocrypt` header, and
from `Autocrypt-Gossip`. If that key was our own public key, its public half
was written over the row with our secret key. Our public key is in every mail
we send, so anyone who has had mail from us could send it back under their own
address. Keyrings in memory kept the secret, so nothing showed until the next
start; after that no encrypted mail could be read, and nothing said why.

Now a public key never replaces a secret one in the database, whatever the
keyring in memory holds. `tst_engine` receives such a mail, starts again and
reads an encrypted one.

**Not repaired: accounts this has already happened to.** The secret is gone
from the database; only a backup, or another device paired before it happened,
still has it. `ensureSelfKey` is content with the public half, so such an
account goes on advertising a key that it cannot read with, and says nothing.

**Not decided:** the Rust work found other ways in which this version can lose
mail or access to it (accounts that fail to open once, a missing `key.json`,
backups with a damaged object, and more), all by reading. They are listed in
the handoff on `rust-rewrite` and are not fixed here.

**Also seen:** `-DE3MAIL_P2P=OFF` does not compile with GCC 14 and Qt 6.10.3:
`Account.cpp` needs `sync/DeviceTransport.h`, which it only gets through
`IrohTransport.h`. Not fixed here; CI always builds with device sync.

## Known gaps

- **Signed-only mail** is checked only for PGP/MIME (`multipart/signed`);
  S/MIME signatures read as unsigned.
- **Disappearing mail** only moves to Trash, on our side; nothing makes the
  other side's clients honour the timer (ADR 0022).
- **SecureJoin** speaks Delta Chat's older handshake only, and only
  setup-contact: no group invites (ADR 0021).
- **Inline PGP**: only the first armoured block of the text part is read.
- **Bcc and encryption**: Bcc recipients' key IDs are in the encrypted message,
  so recipients who inspect it can tell that Bcc recipients exist
  (ADR 0004).
- **POP3 is not paged.** Its first download is still one pass, now newest
  first; POP3 has no way to ask for part of a mailbox by order.
- **Address book**: one contact per address, so a person with two addresses
  is two contacts. No categories, postal addresses or photos.
- **Notifications** are shown only while e3mail runs. On Android that
  includes the background when "Keep syncing in the background" is on.
- **Android** syncs in the background only if the person turns it on
  (ADR 0018); otherwise mail arrives only while e3mail is open.
  Its rendering, typing and mail flow are unverified (see "Android" above).
  CI packages are debug-signed; release packages use the key in the
  repository's secrets once it is set (ADR 0016 amendment).
- **Sync**: devices have only been tried on one machine (directly, through
  `server/compose`'s relay, and by mail alone, plus the emulator against this
  machine); no phone camera has read a real pairing code yet. A message another device sent while it was still pending in that
  device's outbox arrives as Sent. Mail whose raw copy expired under
  raw-message retention never reaches a new device unless the server still
  has it, and sent mail then never does. A label renamed on one device comes
  back if another tags with the old name first (ADR 0013).
- **Translations are machine-made** and unreviewed in all ten languages, and
  Settings says so. Yiddish is the least certain of them.
- **The calendar** reads only simple recurrence rules (ADR 0025); others
  are kept as received and give one occurrence. No per-occurrence edits,
  so a repeating event cannot be dragged; no counter-proposals, no
  free/busy. Dragging is the mouse's, and not for all-day events. The
  all-day band shows four lanes. Invitations from and to other clients
  have not been tried.
- **Without an OS keyring and without a passphrase**, the database key sits
  beside the mail, so encryption at rest protects nothing there; Settings says
  so (ADR 0012, ADR 0023). Passwords fall back into that database.

## Traps

**1. `Statement::bind(QString)` always binds text, never NULL.** A
default-constructed `QString` used to bind NULL and broke NOT NULL columns. Use
`nullIfEmpty(s)` or `std::optional` when NULL is meant; nullable columns such
as `raw_blob` are tested with `IS NULL`.

**2. Outgoing dates are whole seconds.** The `Date:` header has seconds
precision, and a stored date in milliseconds sorted a reply *before* its
parent. `Compose::queue` truncates.

**3. Deadlines are computed in UTC.** `QDateTime::addDays` in local time across
a DST change adds an hour, which showed "31 days" for a 30-day window.

**4. A first encrypted message carries the key that signed it.** Ingest
verifies again after learning keys. Without that, the first encrypted reply
from anyone reads as unsigned.

**5. Docker Compose project names.** Left to default, the test server's project
was named after its directory, `compose`, which eeemail's test server shares.
Bringing it up replaced the `eeemail-mail` container on this machine (since
restored from its own compose file). The project is now named `e3mail-test`.
Never drop the `name:` line.

**6. AppImage.** linuxdeploy's bundled `strip` fails on newer ELF sections, so
the script sets `NO_STRIP=1`. Only `xcb` is deployed by default, so `wayland`
and `offscreen` are added explicitly. Without `offscreen` the AppImage aborts
silently under `QT_QPA_PLATFORM=offscreen`.

The Wayland plugin's file name depends on the Qt version (trap 17).

**7. `QLatin1String` with non-ASCII text** (like `•`) compares garbage, and
makes a passing test fail. Use `QStringLiteral`.

**8. Getting CI green on Windows took nine rounds**, each a trap of its own:
vcpkg's manifest mode refuses per-package installs; RNP always builds its CLI
tools, which need `getopt-win32` and `dirent`; setting `CMAKE_CXX_FLAGS`
replaces MSVC's defaults, `/EHsc` among them (RNP was briefly built without
exception unwinding); there is no pkg-config, so Botan is found by hand; Qt's
headers trip C4702 under `/WX`; and Git for Windows' MSYS gpg reads `C:\...` as
a relative path. `actions/cache` saves only after a successful job, so the
dependency cache did not exist until the first green run. When a Windows test
dies with no output, `scripts/ci-diagnose-tests.sh` (run by CI on failure)
uses QtTest's file logger, because its stdout arrived empty.

**9. RNP's CMake package** names `JSON-C::JSON-C` and `Botan::Botan` without
creating them. `cmake/E3mailRnp.cmake` provides them, and falls back to
pkg-config.

**10. Clocks do not fit in JSON numbers.** An HLC is 64 bits and JSON numbers
are doubles, exact only to 2^53. On the wire the clock is a string.

**11. Placement on arrival must not be recorded.** Auto-trash (blocked,
cleartext under strict) used to record `msg.trash`. Replayed on another
device, that machine decision got a fresh clock and overwrote a Restore the
person had made elsewhere. Only what a person or a timer does is an op.

**12. Two connections write ops.** The UI and the worker each have an
`OpLog`. Sequence numbers are taken inside the insert, and the clock observes
the log's highest value before every op. Otherwise the worker's frequent
`server.ack` ops race the UI's on `UNIQUE(device, seq)`.

**13. `e2e.py` leaves one message on dana's server on purpose** (the
pre-existing one, which retention must never delete). A second run against
the same container then counts two and fails "it stays on the server".
Empty `/var/mail/e3.test/dana/Maildir/{new,cur}` in `e3mail-test-mail`
between runs.

**14. Retranslating rebuilds translated ComboBox models**, and a plain
ComboBox then shows its first entry: changing the language showed the
encryption mode as Lenient. Use `ChoiceBox` and bind `selected`.

**15. Read RTL screenshots zoomed in.** At full size, an English subject in a
Hebrew window looked like "!You have been selected", and three rounds of bidi
fixes (isolates, marks, embeddings) went at a bug that did not exist. Cropped
and enlarged it read correctly. The real problem was only that mail text
aligned by its own script sat at the far edge; it now hugs its text so the
mirrored row places it.

**16. Short labels grow in translation.** The Russian "PREVIEW" badge pushed
the sidebar wider than the window allowed. Badges elide now; keep such
translations short.

**17. The Wayland platform plugin was renamed.** Since Qt 6.10 it is
`libqwayland.so`; Qt 6.8 (the release pin) has `libqwayland-generic.so` and
`libqwayland-egl.so`. Naming the new file built the AppImage here (Qt 6.11)
and failed on CI. The script now asks qmake which of them exist.

**18. Native Windows paths are not CMake paths.** `D:\a\...` passed in
`E3MAIL_BUNDLE_DLLS_FROM` was copied into `cmake_install.cmake`, where `\a`
is an invalid escape. Turn backslashes into slashes before using them in
install rules.

**19. Qt's deploy step needs an absolute install prefix**, because it writes
`qt.conf` there. In Git Bash use `$(pwd -W)`, which gives `D:/...`.

**20. The project version was in the cache key.** `vcpkg.json` carried
`version-semver`, and the Windows cache was keyed on its hash, so "Set the
version" cost a 40-minute rebuild. The version lives only in `CMakeLists.txt`.

**21. The vcpkg triplet is in every path.** `x64-windows-release` puts DLLs in
`vcpkg_installed/x64-windows-release/bin`. The host triplet is set to match.

**22. The vcpkg toolchain installs again at configure time.** On the first
cache hit (run 37580256256), the dependency step took 1 s, but `cmake` with
the vcpkg toolchain ran its manifest install, judged `vcpkg-make`'s ABI
changed, and rebuilt it and ICU: Configure took 6 min, and the result was
never saved. Why the hash differed between the two steps is not known.
`VCPKG_MANIFEST_INSTALL=OFF` makes configure only use what the dependency
step installed.

**23. Runner images carry different vcpkg checkouts.** Two runs started in the
same minute got `vcpkg-make@2026-07-09` and `vcpkg-make@2026-07-09#1`, so ICU's
ABI hash, and with it the per-package cache, depended on which image a job
landed on. Botan came back from that cache in 53 ms; ICU was rebuilt (5 min).
The action now checks out vcpkg at a pinned commit (`vcpkg-commit`) instead of
using `C:\vcpkg`. Bump it deliberately; that rebuilds everything once. It is
bootstrapped on every run, hit or not: the toolchain calls `vcpkg.exe` after
each link to copy DLLs, and without it a cache hit failed to link.

**24. Offscreen windows are active.** Under `QT_QPA_PLATFORM=offscreen` the
window counts as in front, so no notification is ever shown. A live check
needs Xvfb with `QT_QPA_PLATFORM=xcb QT_QUICK_BACKEND=software` (Xvfb has no
GLX here), inside `dbus-run-session` with a notification service: this
machine's session bus has none.

**25. Qt logs to the journal** when stderr is not a terminal. Set
`QT_FORCE_STDERR_LOGGING=1` to see the app's log in a file.

**26. The fake mail server runs on the test's main thread.** Anything that
blocks that thread while a worker waits on the server deadlocks until the
socket's 120 s timeout. `Account::stop()` did, because IDLE waited for the
server to acknowledge DONE. Stopping now drops the connection; the engine
suite went from 123 s to 3 s.

**27. `QTextDocument::setHtml` is not the inverse of our emit.** `<p><br></p>`
comes back as a line holding a line break (two lines tall), headings come back
bold (so emit wrote `<h2><b>`), every paragraph gets 12 px margins, and a
`<pre>` ending in a newline gains an empty line. `RichText::load` undoes each.

**28. moc rejects a nested class with `Q_OBJECT`.** `Notifier::Backend` is
`NotifierBackend` with an alias.

**29. A new branch cannot read another unmerged branch's cache.** The first
Windows CI run on `known-gaps` rebuilt every dependency (29 min), because
`discovery-and-ci`'s cache is not on the default branch yet.

**30. `Q_OS_LINUX` is defined on Android.** Code that means the desktop
Linux (D-Bus, the freedesktop notifier) must test `Q_OS_ANDROID` first.
CMake's `CMAKE_SYSTEM_NAME` is `Android`, so CMake branches are not fooled.

**31. NDK r26b cannot build Botan 3**: its libc++ lacks an `operator<=>`
Botan needs (`IPv6Address`). r27c can, and Qt 6.8.3 for Android works with it.

**32. An interrupted aqt install looks complete.** The first toolchain run hit
the disk quota (aqt downloads into `/tmp`; set `TMPDIR`) after the desktop
Qt's base but before its ICU. The rerun saw the directory and skipped it, and
`qtpaths` then failed on `libicui18n.so.73`. The script now trusts a marker
written after a full install.

**33. `pgrep -f`/`pkill -f` match the shell running them** when the pattern
is in its own command line. Killing `qemu-system` that way killed the command
itself.

**34. The emulator needs memory.** At `-memory 2048` with a Gradle daemon
left over from the build, the kernel's OOM killer ended the emulator. Kill
the daemon after building and use `-memory 1536`; Android then restarts the
app in the background now and then. `settings put global hide_error_dialogs 1`
stops the "System UI isn't responding" dialogs covering the app.

**35. A `ListView`'s `leftMargin` changed after layout is not re-applied**,
so a binding on `Theme.narrow` left the desktop's message cards at x = 0. The
margin lives inside the delegate now.

**36. A layout item that does not fill keeps its implicit width.** A
`CheckBox` or `Label` with long text in a `ColumnLayout` pushed the whole
column wider than a phone, clipping everything. They fill and wrap on narrow
windows now.

**37. A short right-to-left label lost its CheckBox padding.** In the
source dialog's `Flow`, in Hebrew and Arabic, the Basic `CheckBox`
"Structure" (מבנה, البنية) reported an implicit width without its
indicator's padding. The next button covered the label, which looked as if
it had not been translated. Its neighbour with a longer label was fine, and
the same word in a minimal QML file was fine. The cause is not known. The
dialog's checkboxes measure themselves (`TextMetrics`). Do not use
`contentWidth` instead: it follows the elided width, and both checkboxes
shrank.

**38. `firstSyncIsNotNewMail` sometimes takes 122 s.** It hit what looks
like trap 26's 120 s socket timeout twice in one session, once on a tree
without this work's changes. It took 2 to 3 s in eight runs after that. It
passes either way. Not investigated.

**39. The editor reports text before it moves the cursor.** Typing into a
`TextArea` emits the document's `contentsChange` while `cursorPosition` still
holds the old position. `TextFormatter` does not rely on the order: it drops
a pending format on a cursor move only in a queued call, after any insertion
has had its turn.

**40. `QTest::keyClicks` takes only a `QWidget`.** For a `QQuickView`, send
`QTest::keyClick` per character.

**41. Transactions do not nest.** `Transaction` is a bare `BEGIN IMMEDIATE`.
Code holding one calls `Preferences::write`, not `set`, to change a setting.

**42. Trap 38 again.** One full `ctest` run here took 135 s instead of 16;
the next took 16 s. Fixed on 2026-10-11 (see "Trap 38 fixed").

**43. Cargo links Android dependencies with a bare clang.** Corrosion sets
the NDK's `clang` as cargo's linker and passes `--target` and the sysroot
only for the final crate. iroh-relay also builds a shared library, which
then failed with `unable to find library -llog`. `cmake/E3mailP2p.cmake`
sets the NDK's per-target wrapper (`<triple><api>-clang`) instead.

**44. A Rust target directory under `src/p2p/`** appears when cargo is run
there by hand (2.6 GB after one `cargo test`). It is in `.gitignore`; CMake
builds in `build/`.

**45. Rust may call the waker after `e3p2p_stop` returned.** Shutting the
runtime down in the background lets a connection task finish later and call
the waker on an `IrohTransport` already freed; it crashed one run in nine.
The waker now sits behind a lock that `e3p2p_stop` clears first. Separately,
a pairing failure must not delete the transport from inside its own poll
(heap corruption): it is `deleteLater`.

**46. Screenshots must not picture this machine.** The join dialog's
default device name is the host name, and a pairing code holds the
endpoint's addresses. `scripts/screenshots.sh` sets `E3MAIL_DEVICE_NAME`,
and the fixtures' endpoint is loopback-only (`p2p_loopback`), as in the
tests.

**47. A Qt Test that hangs survives `timeout`.** On SIGTERM QtTest tries to
print a stack trace with gdb and waits. Use `QTEST_DISABLE_STACK_DUMP=1` and
`timeout -s KILL` when running a suite that might hang.

**48. The first CI run with Rust failed twice.** macOS left CoreFoundation,
Security and SystemConfiguration symbols unresolved: iroh's dependencies use
them, and Corrosion adds only the standard library's. On Windows the build
and every C++ test passed, but `cargo test` ran in Git Bash, where Git's
`link` comes before MSVC's. `cmake/E3mailP2p.cmake` links the frameworks and
names MSVC's linker for that test.

**49. The first release run with Rust failed on Windows the same way**
(run 38259540456, tag v0.2.0, so v0.2.0 was never published). The release
workflow builds in Git Bash, where CI builds in PowerShell, and cargo linked
the build scripts of `proc-macro2` and `quote` with Git's `link`. Corrosion
leaves the linker to rustc with MSVC and ignores `corrosion_set_linker`, so
`cmake/E3mailP2p.cmake` now sets `CARGO_TARGET_<triple>_LINKER` to
`CMAKE_LINKER` for the crate build and the test alike (from
`Rust_CARGO_TARGET_CACHED`: plain `Rust_CARGO_TARGET` is empty unless a preset
sets it, as Android's do, and the first try named `CARGO_TARGET__LINKER`). The
target is the host, so the one variable covers build scripts too.

**50. A smoke test that passed on a blank screen.** The first Qt 6.10 run
on Android 16 (run 38289961093) passed `android-smoke.sh` with nothing drawn
but the system bars: the script waited 25 s and asked only whether the
process was alive. The first frame came later than that. The script now
waits up to two minutes for the middle of the screen to hold more than 16
colours (a raw `screencap`, read with Python), fails if it never does, and
grants the notification permission at install so Android's question cannot
pass for the window. File size is not enough: at 1080×2400 a black window
with the status bar's icons is 23 KB.

**51. Java ignores `TMPDIR`.** `apksigner` and `jarsigner` write their
temporary files to `/tmp`; on a machine where `/tmp` is a small tmpfs the
signing step fails with "Disk quota exceeded", or leaves a truncated file
that `adb install` calls "not an APK". Set
`JAVA_TOOL_OPTIONS=-Djava.io.tmpdir=<dir>`.

**52. Rust crates on Android need the JNI context, or they abort.**
iroh-dns and netwatch (through `netdev`) call into Java through
`ndk_context`, which panics when nobody installed the Java VM and the
application context; under `panic = "abort"` that ends the app with
"android context was not initialized". Glue crates such as `android-activity`
install it; Qt does not. `e3p2p_android_init` must run before the first
`e3p2p_start`.

**53. Play's automatic translation fails every upload.** With "App
strings → automatic translations" on in Play Console, the API upload of
v0.2.4 failed at commit with "One or more of the languages are not
supported for translation: zh-CN", and on a re-run with "ru": Play
reports one of its target languages that it cannot machine-translate. The
bundle carries no translations (e3mail's are Qt's, inside the app), so it
gains nothing from the feature anyway. Turned off on 2026-10-14; then the
same job passed. A failed Play job can be re-run alone (`gh run rerun
<id> --failed`): the release and the bundle artifact stay.

**54. `update_translations` in a build without the camera drops the scan
view's strings.** `ScanView.qml` leaves the QML module when
`E3MAIL_CAMERA` is off, lupdate then finds its five strings nowhere, and
they vanish from all ten files; the `translations` test only reads what is
there. Run it in a build with the camera, or check `git diff --stat` on
the `.ts` files for a context that disappeared.

**55. CI's clocks are all UTC.** Two calendar bugs lived only west or east
of it (see "The week and the day as hours"). Run the calendar's suites
under another `TZ` before believing them; `ical_west` does for one.

**56. A control hidden in a layout from the start can spin the window.**
`DayOfWeekRow` and `MonthGrid` did (same section). A hang at startup with
no output is a polish loop until shown otherwise; the smoke tests that
start in another view have a time limit for it.

**57. A Qt Quick test must wait for the first frame.** `qWaitForWindowExposed`
is not enough: layouts are polished with the first frame, and on a slow
machine the test's first events arrive before it. Wait for something the
layout sets (an item's `y`), then send events.

**58. macOS trusts no TLS server certificate valid for more than 825
days**, not even one added as a CA by hand, and Qt's Secure Transport
backend says only "not trusted for this purpose". A test that needs a
trusted certificate on macOS must make a short-lived one when it runs
(`tst_net`'s `freshCertificate`).

**59. When every Ubuntu job fails at `apt-get` at once, it is the
runners.** "Temporary failure resolving 'azure.archive.ubuntu.com'" took
out a release and two CI runs on 2026-11-11 while GitHub's status page
said all was well. Re-run the failed jobs later before changing anything.

## The Rust rewrite: phase 0 (2026-12-22)

The person asked for a rewrite in Rust. They chose a parallel clean rewrite,
Sequoia for OpenPGP, and a clean break in formats. The QML views stay, bound
through cxx-qt ([ADRs 0026–0030](adr/README.md)). Nothing of the rewrite is
in the tree yet besides these ADRs; the spikes were throwaway.

**What the spikes showed (Debian 13 container, Rust 1.100):**
- **Slint 1.19 was tried for the UI and dropped.**
  - What worked: it shapes Arabic and Hebrew and orders mixed bidi lines
    correctly. Its `StyledText` showed bold, italic, links, code, colour,
    lists, quotes and inline images in both directions.
  - What failed: IME composition reaches only its plain `TextInput`, so a
    rich composer would lose Chinese and Japanese input.
  - Also seen: `StyledText` dropped bold at the very start or end of a
    block.
- **Sequoia 2.6 needs settings to interoperate with GnuPG 2.4.** With its
  defaults, gpg fails with `packet(1) with unknown version 6`. Keys must be
  made with `Profile::RFC4880` and advertise only SEIPDv1. With both, mail
  round-tripped with gpg both ways, signatures included (ADR 0027).
- **The database layer builds.** rusqlite's bundled SQLCipher, with vendored
  OpenSSL, encrypts the file; FTS5 with `unicode61 remove_diacritics 2`
  matches.
- **cxx-qt works with QML (0.10, against Qt 6.8.2, offscreen).** A Rust
  `QObject` exposed a property, an invokable (called as `markAllRead` from
  QML), and a signal emitted from a worker thread through
  `CxxQtThread::queue`. A Rust `QAbstractListModel` with named roles fed a
  `ListView`. UTF-8 in German, Arabic and Japanese came through intact.
  Qt printed three `QThreadStorage` warnings at exit; their cause is not
  understood yet.

**Not verified:**
- cxx-qt under CMake + Corrosion (the spike built with Cargo alone);
- anything on Android, Windows or macOS;
- the slimmed app's dependencies on CI.

**Traps in this container:**
- No sudo, fonts, pkg-config, make, ranlib, g++ or Qt: all were unpacked
  from Debian packages into a local sysroot.
- `/tmp` is a 2.9 GB tmpfs, and a cxx-qt build fills it. Keep
  `CARGO_TARGET_DIR` and `TMPDIR` on disk.
- cxx-qt-build runs qmake, moc and qmlcachegen with an empty environment, so
  a relocated Qt needs wrapper scripts that set `LD_LIBRARY_PATH`.

## The Rust rewrite: storage and MIME (2026-12-22)

Phases 1 and 2 are in `crates/e3core`: `util`, `store`, sealing, and `mime`.
Nothing uses them yet; the app and CLI are still the C++ ones.

**Fixed on the way (the C++ version still has these):**
- A database with a newer schema than the program knows is refused, not
  written to.
- A line break in a name or file name becomes a space, so it cannot add a
  header to an outgoing message.
- Encoded words split in the middle of a character are joined before
  decoding.

**What reading HTML taught:**
- **A conforming HTML parser is a way to hang the app.** The plan said
  `ammonia`, but it cannot rename tags or turn layout tables into blocks.
  `scraper` (html5ever's tree) could, and took a minute in a debug build for
  50,000 nested `<div>`s: the tree builder walks its open elements for every
  tag. Only html5ever's *tokenizer* is used now. The nesting is our own
  (`mime/markup.rs`), at most 256 deep; deeper tags are ignored, not their
  text.
- **The tokenizer has one such trap too.** It compares each attribute with
  all before it: one tag with 100,000 took 9.5 s in a release build. Tags are
  measured before it sees them, and cut after 256 attributes. A test feeds
  about a megabyte of each hostile shape we thought of.
- The nesting differs from a browser's in odd cases (nothing is moved out of
  a table, for one). That can change how broken mail looks, not what is let
  through: only known tags and attributes are written, whatever the nesting.
  The tests check the output with a different parser (`scraper`).

**Lost against ICU:** `encoding_rs` knows the web's charsets. UTF-7, HZ,
ISO-2022-KR and the DOS code pages other than 866 are no longer decoded, and
come out as garbage. No such mail has been looked for.

**Not ported yet from `tst_mime`:** the month and day patterns (they belong
to the app) and the preview that skips quotes (with ingest).

**Not verified:** `rust.yml` has never run, as the branch is not pushed. So
nothing here has been built on Windows or macOS.

## The Rust rewrite: OpenPGP (2026-12-22)

Phase 3: `crypto/pgp.rs` on Sequoia, and `crypto/autocrypt.rs`. The suite runs
against GnuPG 2.4.7 here, both ways: encrypted and signed in every
compression gpg has, detached, cleartext, and with hidden recipients.

- **Hidden recipients need no workaround.** RNP gave up after the first
  session key packet, so the C++ version reorders them. Sequoia hands over
  all of them.
- **A key from a mail header cannot bring a secret.** `import` takes only
  the public part; `import_secret` is for the database and backups. Merging
  in Sequoia prefers the newcomer's secret, and fingerprints are public, so
  one function for both would let a stranger's header replace our own secret
  key in memory. A test tries it.
- **The primary key signs.** Sequoia's `general_purpose` key signs with a
  subkey, which the minimal key in an Autocrypt header has no room for:
  peers could not have checked our signatures.
- A message that was changed or cut short is an error, with no text.

**Worth knowing before a release:** Sequoia marks its pure-Rust backend
experimental and not constant time, and wants both acknowledged by feature
flags. What our own keys use (Ed25519, X25519, AES) is meant to be constant
time in those crates; RSA, which only an imported key would use, is not.
Nobody has audited this ([ADR 0027](adr/0027-openpgp-through-sequoia.md),
amended).

The gpg tests skip themselves where gpg is missing, unless
`E3MAIL_REQUIRE_GPG` is set, as on the Linux CI job.

## The Rust rewrite: transports (2026-12-22)

Phase 4: `net` (SMTP, IMAP, POP3, SASL, TLS with pinning, OAuth), and
`crates/e3-testsupport` with the fake mail and OAuth servers. FakeCloud is
left for the backups, its only user. `tst_net` and `tst_oauth` are ported.

- **Giving up is dropping the future.** The `abort` callbacks and quarter
  second ticks of trap 38 are gone; an IDLE takes a future to stop it.
- **The timeout is for silence, not for the whole wait.** The C++ version
  gave a large message two minutes in all, however steadily it came. A
  server gets ten minutes to accept a message after DATA: giving up sooner
  sends it twice.
- **rustls deprecates its `ring` provider** for having no post-quantum key
  exchange, so TLS uses `aws-lc-rs`, which is a C library to build. Not tried
  on Windows, macOS or Android yet.
- **OAuth's browser part is ours**, about a hundred lines, in place of
  QtNetworkAuth. A request with a wrong state no longer ends the sign-in: it
  is told no, and the browser's own answer still counts. Any page could have
  ended it before.

**Behaves differently from the C++ version, on purpose:**
- A server that says it is busy (`[UNAVAILABLE]`, `[IN-USE]` and the like) at
  sign-in is no longer taken for a wrong password.
- IMAP that greets with PREAUTH when STARTTLS was asked for is refused:
  someone on the path could say so to keep the connection in cleartext.
- POP3 asks for capabilities under TLS, not before it.
- EHLO never names this device; the C++ version sent the host name if it had
  a dot.
- Line breaks in addresses, names and passwords are refused, not sent.
- A short message that a server sends as a quoted string is read, where it
  counted as deleted.

**Not verified:** a real server. `scripts/e2e.py` needs the CLI (phase 7).

## The Rust rewrite: the mail domain (2026-12-22)

Phase 5: `crates/e3core/src/mail`. Two halves, committed apart: what only
reads and writes formats (iCal, vCard, cards, layout), then everything that
changes the mailbox. The tests run whole mailboxes that write to each other
through a post office in memory (`mail/tests`), without a network.

- **One change is one transaction.** Writers take a `Write`, which only
  `Mailbox::write` hands out; an error rolls all of it back. A step that may
  fail alone (a receipt, a SecureJoin answer) runs in a savepoint.
- **The core has no sentences** (ADR 0030). What goes into a mail, such as
  "Alice invites you", comes from the app through the `Words` trait.
- **The safeguards were broken on purpose**, one at a time, to see a test
  fail. That found one gap: nothing sent an encrypted but unsigned SecureJoin
  step. It does now.

**A bug in the released C++ version, found by reading it, not reproduced:**
`Keyring::store` writes the public half of a key from a mail header over the
stored row, also when that row is our own secret key. So anyone who sends us
our own public key in their `Autocrypt` header makes our secret key vanish
from the database: mail stays readable until the next start, and not after.
Our public key is in every mail we send. The Rust version keeps the secret,
and a test restarts to see it. (Since reproduced, and fixed in C++ by #30.)

**Behaves differently from the C++ version, on purpose:**
- Reminders set more than two days ahead fire. In C++ they never did.
- On encrypted mail, SecureJoin headers count only from inside the
  encryption, and gossiped keys only for people in To and Cc.
- A message that cannot be decrypted has an empty body and the reason beside
  it, not a sentence in the body.
- If the account's own key is recorded but unreadable, that is an error, not
  a reason to make a new key.
- Saving an event and queuing its invitations happen together. Our own alarm
  is not sent to the guests, and theirs does not replace ours.
- Search ignores words without a letter or digit; `%` and `_` typed into the
  address book mean themselves.
- `.eml` and mbox files can be imported, which is new. Old mail comes in read
  and out of the Inbox, and makes nobody known.

**Left for phase 6:** device sync through the mailbox (such mail is stored
hidden and not applied), replaying other devices' operations when a message
arrives late, server retention, and the cases of `tst_engine` that need a
server. **Left for the app:** signature names sorted by the language's rules
(the core sorts by lower case), and the wording of dates and repeat rules.

## The Rust rewrite: device sync (2026-12-22)

The first part of phase 6: `crates/e3core/src/sync`. Replaying ops, the
session between two connected devices, and sync through the mailbox. Iroh
and pairing are not there yet.

- **The session does no I/O.** Events go in, and what to send comes out, so
  the tests carry messages between two mailboxes by hand and can lose them.
- **Each mechanism was broken once on purpose** (18 of them), as the plan
  asks. Four went unnoticed at first: changes and removals of one contact or
  event arriving out of order, and a setting that is not shared. They have
  tests now.

**Behaves differently from the C++ version, on purpose:**
- What was asked of a device that then went away is asked for again. C++
  asked once, so such a message arrived only if the server still had it.
- An op counts as delivered when the other device says so, not when it was
  sent. C++ could leave out of its sync mail what had been lost on the way.
- A newly paired device mails its own changes from the first one. In C++ it
  inherits the other device's count of what was mailed, and keeps quiet until
  it has made as many changes itself (by reading; not reproduced).
- Pairing an endpoint again under a new device id replaces the old entry. The
  unique index would have failed the whole batch, for good.
- Mail read or thrown away on another device is not announced as new here.
- `X-E3-Sync` hides a message only if it is from our own address, and the
  changes in it are not kept as message text.
- A message that cannot be decrypted keeps its original, whatever the
  setting says: the server's copy is deleted, so it would be lost.

## The Rust rewrite: accounts and the mail worker (2026-12-22)

The second part of phase 6: `crates/e3core/src/engine`. Keys at rest,
secrets, settings and finding them, one tokio task per account, and the list
of accounts. Devices follow in the next section.

Reading the C++ for this turned up several ways to lose mail or access to
it. All were found by reading and none was reproduced; the C++ is unchanged.
In Rust each has a test:

- Keyring entries were named after the account's number, so two data
  directories on one machine shared them, and the second overwrote the first
  one's database key. Names are random now, or start with the device id.
- An account that did not open once (a locked keyring) was missing from
  `accounts.json` at the next save. It now stays on the list, as closed.
- A missing or damaged `key.json` beside a `mail.db` was replaced by a new
  key. It is an error now, and nothing is written.
- A first download by POP3 that broke off counted as done, so with "delete
  from server" the next one took old mail for new, and deleted it there.
- A night offline used up the ten attempts of a queued message. Now only
  what happens to that message once connected counts.
- Pointing an account at another server kept the old one's UIDs and UIDLs, so
  mail with the same number there was skipped. The bookkeeping starts anew.

**Also different, on purpose:**
- Mail comes in even if the outgoing server is out of reach or refuses the
  password. C++ gave up the whole round.
- What was deleted here for good is still deleted from the server when
  retention says so.
- Changing the passphrase halfway (a crash between two accounts) leaves
  accounts with different ones. Unlocking takes them one after the other, and
  the last one given then guards them all.
- Stopping drops the network code where it stands and waits only for the disk.
  Every disk job holds the mailbox, so "none holds it" is when it is over.
- Settings from an Exchange host that only the `_autodiscover` SRV record
  names are now to be reviewed, like others that DNS alone vouches for.

The lookup of settings was tried once against Gmail, Fastmail, Posteo and
python.org, over the real network and DNS. It finds no DNS records on Android
yet, where the resolver has to come from the app (phase 9).

Not tried: a real keyring. The tests use one in memory, and this machine has
no Secret Service.

## The Rust rewrite: devices over Iroh, and pairing (2026-12-22)

The third part of phase 6: `sync/node.rs` (the endpoint), `engine/devices.rs`
(the task that keeps an account in step) and `engine/pairing.rs`. The wire
format is in ADR 0010's amendment of today.

What it taught:

- **Closing a connection hides why the other side closed it.** The reason has
  to be read first, or "denied" shows as "connection lost".
- **A device just removed was sent the op that says so**, because changes
  went out before the list of devices was looked at. It is looked at first.
- **A fixed UDP port is taken for a moment after the endpoint closes**, so
  starting again tries for up to two seconds.
- **Taking back an old offer closed the new one**, as both shared the slot
  that lets strangers ask. Found by breaking that code and seeing every test
  pass: the slot needed no closing at all.
- **Two of the first tests proved nothing.** The "vanished" device's tasks
  were still running and did the work of the one that replaced it; it now has
  a runtime of its own that is shut down. And the redial after a
  disconnection was covered by the one still pending from the start.

Each mechanism was broken once on purpose (20 changes), and tests were added
for what went unnoticed. Two are left without one, as they change only
timing: dialing a newly paired device at once, and closing the endpoint
before its account starts.

Not tried: a relay of any kind, two real machines, a network that changes,
Android. All tests run over loopback with the relay off. The five minutes
before changes are mailed are not waited for in a test, only what happens
then. `scripts/p2p-e2e.py` comes with the CLI (phase 7).

## The Rust rewrite: backups (2026-12-22)

The last part of phase 6: `crates/e3core/src/backup` (the format and the
places) and `engine/backups.rs` (setting up, daily, restoring). ADR 0020's
amendment of today has the format and what is different.

As before, reading the C++ turned up faults. None was reproduced, and the C++
is unchanged:

- An object that was damaged at the place was "there already" for every later
  backup, so none of them could ever be read back again.
- One lost message made a whole backup impossible to restore.
- A new refresh token for OneDrive or Google Drive was dropped, so backups
  would stop once the old one ran out.
- Mail waiting to be sent was copied with the account, by pairing and by
  restoring, and both devices then sent it. The Rust pairing had the same
  fault until now.
- A device whose key file had been replaced or removed went on backing up what
  no passphrase would open.

What it taught:

- **Reading the key again after writing it does not settle a race** between two
  devices, it only makes it shorter. That was the first version here, with a
  test that said "notices" and did not look. Now every backup checks.
- **Some checks could not fail.** A hash over the whole database, when each
  piece is sealed and checked by itself, and a rule for the newest snapshot
  that the daily rule covers. Breaking them changed nothing, so they are gone.
  The check of a blob's name against its content is also covered by the seal;
  it stays, as it costs little and guards against our own mistakes.
- **`atmoz/sftp` hung** in this container: with no `/proc` in its chroot, sshd
  closes every descriptor there could be, a billion here. OpenSSH's own client
  hung as well. The compose file limits them now.

Verified: all places against fakes, SFTP against a local OpenSSH with keys,
and, by hand with `E3MAIL_TEST_DESTINATIONS`, WebDAV (rclone), S3 (versitygw)
and SFTP with a password (`atmoz/sftp`). Each mechanism was broken once on
purpose. One change still goes unnoticed: leaving a snapshot in place after it
failed its check.

Not tried: the real Google Drive, OneDrive or AWS; a large mailbox; the daily
timer over a real day. `scripts/backup-e2e.py` comes with the CLI (phase 7).

## The Rust rewrite: the CLI, and the first real servers (2026-12-22)

Phase 7: `crates/e3-cli`, with the commands and the JSON of the C++ one. The
scripts in `scripts/` drive it now (`target/debug/e3mail-cli`), and no longer
the C++ CLI.

**Verified live, against `server/compose`, all green:**
- `e2e.py`: IMAP and POP3, implicit TLS and STARTTLS, pinning, retention,
  mail signed and encrypted by GnuPG, on real Postfix and Dovecot;
- `p2p-e2e.py` directly, with `--relay` through a real iroh relay with no
  direct path, and with `--fallback`;
- `backup-e2e.py` on WebDAV, S3 and SFTP (WebDAV on port 18081 here, as
  something else has 18080);
- `interop-pass.py` with Delta Chat 2.64.0: SecureJoin both ways, encrypted
  mail both ways, read receipts both ways.

None of these found a fault in the engine. The CLI's own tests run the
program against the servers in memory.

What it taught:

- **The engine put accounts in `accounts/`**, where v0.4 keeps its own. ADR
  0028 says `accounts-2/`, and the function for it existed, but nothing used
  it. Started beside a v0.4 mailbox it would have read that one's list and
  written its own over it. Found by reading while writing the CLI.
- **`restore <id>` never worked in the C++ CLI** since backups took the name:
  the backup command came first and asked for `--dest`, so `p2p-e2e.py
  --fallback` could not have passed since then. Both work now.
- **A reply to encrypted mail lost its encryption in the C++ CLI**, as the
  default of `--encrypt` replaced what the reply had asked for. It is only
  replaced now when the option is given.

**Different from the C++ CLI:** options belong to their command, and a wrong
one is an error (exit code 2). Changing a message that does not exist is an
error. Servers known only from DNS, outside the address's domain, are named
and not used. An account that is here already is not restored or paired a
second time. `config` shows no secrets, the device key included. New:
`import` for `.eml` and mbox files. `devices` no longer says `sync_built_in`.

Not tried: `add --oauth` and signing in for backups with a real provider.

## The Rust rewrite: cxx-qt through CMake (2026-12-22)

The check of phase 0 that was still open, on Linux with Qt 6.8.2. A static
library with a cxx-qt 0.10 list model was built by CMake through
`cxx-qt-cmake` (which brings Corrosion), beside a `qt_add_qml_module` with a
C++ type of its own. QML used both, and rows and signals sent from another
thread arrived. For phase 8:

- Rust's types need a QML module of their own (`cxx_qt_import_qml_module`,
  such as `E3mail.Engine`), so each QML file that uses one needs that import.
- `cxx_qt_import_crate` takes qmake from CMake's Qt, not from `$QMAKE`; its
  `QMAKE` argument overrides that.
- The first build took five minutes, and 1.5 GB.

Not tried: Android, Windows and macOS.

## The Rust rewrite: the app, Android, and the cutover (2026-12-23)

Phases 8 to 11. `crates/e3qt` has the objects the QML binds to; what stayed
C++, and why, is in ADR 0026's amendment, and Android in ADR 0016's.

**Verified:** the screenshots of every view against those of the C++ version,
side by side, Arabic, Hebrew and the phone's included: they differ in dates and
in the pairing code's prefix. The objects against servers in memory (setting
up, writing, meetings, backups, the passphrase, pairing both ways). Live
against `server/compose`: `e2e.py`, `p2p-e2e.py`, `backup-e2e.py` and
`interop-pass.py` with Delta Chat 2.64.0.
On CI: every suite on Linux, Windows and macOS, both APKs, and
the app booting in the emulator. The release workflow, run by hand as 0.5.0,
built every package; none has been installed or opened.

What it taught:

- **Never emit a signal while the engine is borrowed.** QML answers a signal at
  once, by reading a property, which borrows the engine again. The rule is in
  `session.rs`, and its functions are shaped by it.
- **ICU4X 2.4 cannot format date ranges in most languages**: its patterns name
  months it did not load. That is a panic in a debug build and garbage in a
  release. `locale.rs` cuts them out of two formatted dates instead.
- **A fixed port for device sync needed IPv6.** On a machine without it the
  devices did not start. Found by `p2p-e2e.py` in a container that has none.
- **The network barrier had no test.** It has one now, which also shows that
  without the barrier the same page does reach the server. And a `file:` URL
  that names a host was let through, which Windows would fetch from that host.
- **The engine's log went nowhere in the app** until it was sent to Qt's.
- The C++ suites were compared with the Rust ones, case by case, before they
  were deleted. One was missing: a disappearing message that was read on
  another device goes by that device's clock.

**Building:**
- cxx-qt-lib compiles its C++ again whenever CMake configures anew, for
  minutes.
- CMake's plain clang does not know Android's API level, and `Qt6::qmake` is
  the desktop's when building for Android: `E3mailRust.cmake` replaces both.
- Cargo compiles `crates/e3qt/cpp`, without the `/utf-8` CMake adds for Qt.
  On Windows the bullet of a plain-text list came out garbled, and only the
  Windows job saw it.
- Under Git Bash, Git's own perl cannot configure OpenSSL (`release.yml`).

## Next

1. Release v0.2.2 to internal testers in Play Console (it is a draft
   there), install it on a phone, and press Back on Android 16.
2. Connect two machines on different networks through n0's relay, and
   through `server/compose`'s relay with its port opened to both.
3. Scan a pairing QR code on a real phone: from another device's screen,
   in daylight and in a dim room, and see how long it takes (see "Scanning
   the pairing code" above).
4. Install each published package on its own platform. Pre-releases
   v0.1.1 to v0.1.5 are on GitHub (v0.1.5 with both APKs); v0.1.0 is still
   marked Latest.
5. Add Delta Chat's newer handshake, which needs SEIPDv2.
6. Try notifications on a real Windows and macOS desktop, and import real
   vCard exports (Google, Apple, Thunderbird).
7. Install v0.1.5's arm64 APK on a phone and try each export there
   (Android's file picker returns `content://`).
8. Android on a real phone: rendering, typing (including a bold word typed
   through the keyboard, see "Typing formats" above), the keyboard covering setup's
   Connect button, then a real account (receive, send, a notification, the
   Keystore). Setup can now trust `server/compose`'s self-signed certificate
   (ADR 0017); from the emulator the host is `10.0.2.2`.
9. Run the release workflow once on `macos-15` (by hand with a version,
   or the next release) and see the `.dmg` built; decide what becomes of
   v0.4.1, which has no packages (see "macOS back, and what it trusts").
10. The calendar's week on a real display: drag an event with a mouse and
   with a trackpad, answer "Send the update?", and try three days on a
   phone (see "The week and the day as hours" above).
