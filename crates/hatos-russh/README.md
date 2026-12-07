# hatos-russh

The HATOS build of **russh**, a client and server SSH library for Rust.

**This is not upstream russh.** It is a vendored, modified copy of russh
**0.65.4**, renamed so it is never mistaken for the original. Report problems
with this build to HATOS, not to the russh project.

| | |
| --- | --- |
| Upstream | <https://github.com/warp-tech/russh> (0.65.4), crate `russh` |
| Upstream authors | Pierre-Étienne Meunier and contributors |
| Upstream license | Apache-2.0 (see `LICENSE-APACHE`) |
| HATOS package / library | `hatos-russh` / `hatos_russh` |
| Changes from upstream | [HATOS-CHANGES.md](HATOS-CHANGES.md) |

## Why it is vendored

HATOS guest userspace is Rust-only. Upstream russh needs either the `ring` or
the `aws-lc-rs` feature, and both compile C and assembly. They provide exactly
two things: the AES-GCM ciphers and the `chacha20-poly1305@openssh.com`
cipher. Everything else in russh already uses the pure Rust RustCrypto crates.
So those two ciphers are re-implemented on RustCrypto (`aes-gcm`, `chacha20`,
`poly1305`) and the C backends are removed.

## What is different

- `src/cipher/gcm.rs` and `src/cipher/chacha20poly1305.rs` are rewritten on
  RustCrypto. Tests compare both with `ring` byte for byte (`ring` is a
  dev-dependency only, never linked into a release build) and check that any
  tampering is rejected.
- The `ring` and `aws-lc-rs` features and dependencies, the examples, the
  benches and upstream's integration tests are removed. The inline unit tests
  (236) are kept and pass.
- The default features are `flate2` and `rsa`, as upstream minus the C backend.
  `hatos-sshd` turns both off.

The cipher list, key exchange, authentication and everything else are upstream
code. `just smoke-ssh` checks that OpenSSH negotiates and works with
`chacha20-poly1305@openssh.com`, `aes256-gcm@openssh.com` and `aes256-ctr`
against the guest. AES-128-GCM is not in russh's default cipher list, so only the
unit tests exercise it.

## Merging upstream

Copy the new release's `src/` over this one, re-apply the changes in
[HATOS-CHANGES.md](HATOS-CHANGES.md) (the replaced files carry a `HATOS:`
banner), and update the versions here, in `Cargo.toml` and in
`config/licenses/russh.txt`.

### HATOS connection limits

`server::Config` defaults to at most 64 concurrent unauthenticated connections
when using `Server::run_on_socket`, a 10-second client identification deadline,
and a 30-second total authentication deadline. These settings are configurable;
authenticated sessions no longer consume an admission slot. Direct `run_stream`
callers must provide their own admission limit; both deadlines still apply.

`client::Config::max_server_channels` defaults to 64 and counts pending and
established server-initiated channels. Agent channel opens are denied unless an
active client-opened session requested agent forwarding with a reply and that
request succeeded. Closing that session revokes its authorization.

## Development

From the repository root, run `cargo nextest run --locked -p hatos-russh` for library tests. See [services](../../docs/services.md) for the HATOS SSH service and preserve the upstream notices and HATOS change log when updating the vendored library.
