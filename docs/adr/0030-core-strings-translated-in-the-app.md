# 0030 — The engine returns typed results; the app translates them

**Status:** Accepted — 2026-12-22 · amends [0014](0014-languages-icu-and-qt-linguist.md)

## Context
The C++ engine translated its own messages with `QCoreApplication::translate`.
The Rust engine has no Qt, and a second translation system beside Qt Linguist
would split the eleven languages across two toolchains.

## Decision
- `e3core` returns errors and statuses as enums with their data, never as
  finished sentences.
- `e3-qt` turns them into text with `QCoreApplication::translate`, so every
  string the person sees is still in the `.ts` files, and the `translations`
  test still covers all of them.
- The CLI prints the enums in English; it was never translated.
- ICU leaves the engine: charsets go through `encoding_rs`, dates and
  collation through ICU4X. The app keeps Qt's own locale support.
