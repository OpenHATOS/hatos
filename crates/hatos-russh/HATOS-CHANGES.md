# Changes from upstream russh 0.65.4

Base: `russh` 0.65.4 from crates.io, <https://github.com/warp-tech/russh>,
licensed Apache-2.0. Every modified file opens with, or contains, a `HATOS:`
comment. This list satisfies the Apache-2.0 requirement to state changes.

| Area | Change | Why |
| --- | --- | --- |
| Name | Package `hatos-russh`, library `hatos_russh` (upstream: `russh`) | A modified copy must not share the upstream name |
| `Cargo.toml` | Removed the `ring`, `aws-lc-rs` and `_bench` features and the `ring`, `aws-lc-rs`, `criterion` dependencies. Added `aes-gcm`, `chacha20` (`legacy`), `poly1305`. Removed examples, benches and upstream integration tests. `ring` is a dev-dependency used only by cross-check tests | `ring` and `aws-lc-rs` compile C and assembly |
| `src/cipher/gcm.rs` | Rewritten on `aes-gcm`. Same nonce handling, packet layout and padding as upstream | AES-GCM came from `ring`/`aws-lc-rs` |
| `src/cipher/chacha20poly1305.rs` | Rewritten on `chacha20` (64-bit nonce variant) and `poly1305`, following OpenSSH's PROTOCOL.chacha20poly1305. Tag comparison is constant time | `chacha20-poly1305@openssh.com` came from `ring`/`aws-lc-rs` |
| `src/cipher/mod.rs` | The two AES-GCM key sizes are local constants instead of `ring` statics | |
| `src/lib.rs` | Removed the `compile_error!` that demanded a `ring` or `aws-lc-rs` feature, and the matching `cfg` | There is one backend now |
| `src/lib.rs` | The `deny(clippy::unwrap_used, expect_used, indexing_slicing, panic)` attribute applies outside tests only (`cfg_attr(not(test), ...)`) | Upstream's own test code violates it, so `cargo clippy --all-targets` failed |
| `Cargo.toml` `[lib]` | `doctest = false`. Doc examples name `hatos_russh` but are not compiled | The examples need fixture files and dev-dependencies (`tokio-stream`, `russh-sftp`) that are not vendored. `cargo test --doc --workspace` ignores `doctest = false`, so `just check` passes `--exclude hatos-russh` |
| `src/helpers.rs` | `map_err` and one test are no longer behind a backend `cfg` | Same |
| `Cargo.toml` `[lints]` | Workspace lints do not apply | Keeps vendored code close to upstream |
| Formatting | `cargo fmt` applied to files that were edited | The workspace enforces `cargo fmt --check` |

Added tests: `cipher::gcm::tests` and `cipher::chacha20poly1305::tests`, which
compare the new ciphers with `ring` on the same keys and packets and check
tamper rejection.

Initially unchanged areas included key exchange, authentication, channels, key formats,
the remaining ciphers, MACs, compression, and the client and server. Subsequent
changes to those areas are listed below.

- Reject channel data exceeding the remaining receive window before dispatch, and avoid reserving global reply slots for no-reply requests.
- Reject server-side DATA and EXTENDED_DATA packets larger than the channel's advertised maximum before debiting its receive window.
- Expose the canonical ML-KEM/X25519 combined secret to KEX callbacks and reuse it for transport derivation.
- Limit agent connections to 32 and impose a 30-second deadline on each complete request frame.
- Reject undersized transport packets and invalid padding before updating sequence or byte counters.
- Close sessions when the application request queue is full instead of blocking packet processing on channel requests.
- Gate agent channel opens on a successful, reply-correlated forwarding request from an active client session; bound pending and established server-initiated channels with `client::Config::max_server_channels` (default 64).
- Bound concurrent pre-authentication TCP connections in `run_on_socket` with `server::Config::max_unauthenticated_connections` (default 64), a 10-second identification timeout and a 30-second total authentication timeout. Direct `run_stream` callers receive both deadlines but manage their own admission limit.
- Validate transport block alignment before reading or decrypting packet bodies, including classic, encrypt-then-MAC, and AEAD conventions.

- Release inbound client channel references on local close, retaining quota for deferred output until transport cleanup; bound agent response writes and flushes with a 30-second deadline.
- Mark each `combined_secret: None` initializer in the existing `hybrid_mlkem` KEX test fixtures with a `// HATOS:` comment. The field was added for the exposed combined secret; the fixtures are otherwise unchanged from upstream.

- Deliver EOF and CLOSE in order using bounded per-channel tasks without blocking the session; duplicate EOF is ignored and request-flood rejection remains fail-fast.

- Cancel deferred EOF and CLOSE delivery on session teardown, including sends detached by peer CLOSE; prune completed task handles.

- Deliver requests, EOF and CLOSE through an ordered deferred chain when the application queue is full. Limit each channel to 16 pending requests plus EOF and CLOSE, and each session to 256 tasks including closed-channel tasks; abort them at teardown. DATA and EXTENDED_DATA wait for the chain and then the application queue, applying backpressure to packet reading.
- Cancel and remove deferred delivery tasks, `ChannelRef`, and EOF bookkeeping on local `Session::close` and on late peer `CHANNEL_CLOSE` after protocol removal so locally closed channels cannot hold senders or consume session task quota.
