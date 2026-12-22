# 0027 — OpenPGP through Sequoia, in the RFC 4880 profile

**Status:** Accepted — 2026-12-22 · supersedes [0005](0005-rnp-and-an-own-keyring.md) (the keyring of our own stays)

## Context
RNP is not packaged on most platforms (`scripts/build-rnp.sh`) and brings Botan
with it. Sequoia-PGP is a Rust OpenPGP implementation with a pure-Rust crypto
backend that builds wherever Rust does, Android included.

A spike on 2026-12-22 found that Sequoia 2.6, by default, makes RFC 9580 (v6)
keys and encrypts with SEIPDv2 (PKESK v6). GnuPG 2.4 cannot read either:
`packet(1) with unknown version 6`.

## Decision
- OpenPGP goes through `sequoia-openpgp` with the `crypto-rust` backend.
- Keys are generated with `Profile::RFC4880`, Ed25519 for signing and a
  Cv25519 encryption subkey, no expiry, and advertise only SEIPDv1 in their
  features, so peers encrypt to us in a form every OpenPGP implementation
  reads.
- Keys still live in our own `keys` table (ADR 0005), not in a GnuPG or
  Sequoia keystore.

## Consequences
- With those two settings the spike round-tripped with GnuPG 2.4 both ways:
  gpg decrypted and verified Sequoia's message, and Sequoia decrypted and
  verified gpg's.
- GnuPG interop stays a test obligation (`tst_crypto` is ported with it), and
  Delta Chat interop stays a live pass (`scripts/interop-pass.py`).
- Moving to v6 keys later is its own decision, once the peers we care about
  read them.
