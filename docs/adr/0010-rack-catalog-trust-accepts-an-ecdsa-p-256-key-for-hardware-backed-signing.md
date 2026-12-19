---
number: 10
title: Rack catalog trust accepts an ECDSA P-256 key for hardware-backed signing
status: accepted
date: 2026-12-19
---

# Rack catalog trust accepts an ECDSA P-256 key for hardware-backed signing

## Context and Problem Statement

Rack verifies each Hat Rack catalog with one Ed25519 public key from `/etc/local/rack/trust.json`. The maintainer wants the release key to live on a hardware token so it cannot leak. The token in use is a YubiKey 5 NFC with firmware 5.2.6. Its PIV applet signs with ECDSA P-256 but not Ed25519, and its OpenPGP slots already hold personal identity keys ([#532](https://github.com/OpenHATOS/hatos/issues/532)). How can the release key stay on the token?

## Decision Drivers

* The private key must be non-exportable and need a PIN and a touch for each signature.
* Rack must stay pure Rust and statically linked.
* The existing Ed25519 development flow must keep working.

## Considered Options

* Add ECDSA P-256 verification to Rack and sign with a PIV slot.
* Use a dedicated Ed25519 key on a second token (OpenPGP applet).
* Keep a software Ed25519 key offline.

## Decision Outcome

Chosen option: "Add ECDSA P-256 verification to Rack and sign with a PIV slot", because it keeps the key on hardware that the maintainer already owns, with no extra token and no copyable key file.

`trust.json` names exactly one key: `ed25519_public_key` or `p256_public_key` (SEC1 uncompressed, checked on the curve at load). A P-256 `catalog.sig` is the raw 64-byte `r||s` over the same prefixed message, hashed with SHA-256. The Ed25519 path is unchanged.

### Consequences

* Good, because the release key never leaves the token and each signature needs the maintainer.
* Good, because Rack gains no C code: the RustCrypto `p256` crate is pure Rust (MIT OR Apache-2.0).
* Bad, because the trust format now has two algorithms. A guest that holds an old Rack cannot verify a P-256 catalog, so the first P-256 catalog needs a Rack that supports it.
* Bad, because ECDSA signatures are not deterministic, so a PIV-signed catalog differs byte for byte on each run, although the package is the same.

### Confirmation

`cargo test -p hatos-rack` covers the P-256 accept path and the rejection of a wrong message, a truncated signature, a wrong key and a malformed key. `tests/test_rack_piv.py` covers the signing helper without hardware. The first real signing run on the token is still to be done.
