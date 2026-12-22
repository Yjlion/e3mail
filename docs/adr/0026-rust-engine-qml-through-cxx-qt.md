# 0026 — The engine moves to Rust; the QML views stay, bound through cxx-qt

**Status:** Accepted — 2026-12-22 · supersedes [0001](0001-own-engine-in-cpp-on-qt.md); keeps [0003](0003-qml-and-no-web-engine.md)

## Context
The person asked to rewrite e3mail in Rust. Iroh already brought Rust into the
build (ADR 0010), the engine depends on four C libraries that are painful on
Android and Windows (RNP, Botan, ICU, libssh), and the protocol and crypto code
is the part of the program that most benefits from memory safety.

The first plan also replaced Qt Quick with Slint. A spike on 2026-12-22 showed
that Slint 1.19 shapes Arabic and Hebrew correctly and that its `StyledText`
can show sanitized mail. It also showed that Slint gives IME composition only to
its plain-text `TextInput`: a rich-text composer would lose Chinese and
Japanese input. The shipping Rust mail clients (Delta Chat, Proton's mobile
apps) keep a Rust core under a mature UI rather than writing the UI in Rust.

## Decision
- The engine is rewritten as the Rust crate `e3core`, without Qt. The CLI
  (`e3-cli`) and the test fakes (`e3-testsupport`) are Rust as well.
- The app's controllers and models are rewritten as cxx-qt `QObject`s in
  `e3-qt`, with the same property, signal and invokable names, so the QML
  views stay as they are. A thin C++ layer remains only for Qt GUI subclasses
  that cxx-qt cannot express (image providers, the syntax highlighter, the
  `QTextDocument` work of the composer, the camera frame sink, the network
  barrier).
- The rewrite runs next to the C++ tree and replaces it in one cutover once it
  reaches parity. It is a clean break in formats (ADR 0028).

## Consequences
- Qt stays a dependency, for the app only. The CLI and the engine build with
  Cargo alone.
- The app is still built by CMake, which links Rust through Corrosion, as it
  already did for Iroh.
- The spike confirmed with Qt 6.8 and cxx-qt 0.10: Rust properties,
  invokables (camelCase in QML), signals queued from a worker thread, and a
  `QAbstractListModel` with named roles all work from QML.
