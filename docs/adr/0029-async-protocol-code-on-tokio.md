# 0029 — Protocol code reads linearly as async functions on tokio

**Status:** Accepted — 2026-12-22 · supersedes [0011](0011-linear-protocol-code-over-an-event-loop.md)'s mechanism, keeps its aim

## Context
ADR 0011 kept SMTP, IMAP and POP3 readable as straight-line conversations by
spinning a local `QEventLoop` inside socket reads. The Rust engine has no Qt,
and Iroh already runs on tokio.

## Decision
- Protocol code is written as `async fn` on tokio: still one line after
  another, with waits that can be cancelled. IMAP IDLE and POP3 polling wake
  for an outgoing message through a `Notify`, not by ticking.
- Each account's worker is one tokio task. SQLite work that may block runs
  through `spawn_blocking`.
- The app owns the runtime. Engine events go out on a `broadcast` channel, and
  the cxx-qt objects hand them to the GUI thread with `CxxQtThread::queue`.
- The test fakes run as tasks on the test's runtime.
