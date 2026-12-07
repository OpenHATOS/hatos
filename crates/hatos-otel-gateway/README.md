# hatos-otel-gateway

Host-only (Kudzu) mutual-TLS front end for OpenObserve. Guests (`hatos-otel`)
post OTLP/HTTP to it with a client certificate signed by the HATOS development
CA; the gateway adds OpenObserve's Basic credentials and forwards to
`HATOS_OTEL_UPSTREAM`. It is not shipped in guest images.

Environment: `HATOS_OTEL_BIND` (default `127.0.0.1:4318`; `0.0.0.0:4318` for a Pi),
`HATOS_OTEL_TLS_DIR` (default `~/.config/hatos-logd/tls`), `HATOS_OTEL_UPSTREAM`
(default `127.0.0.1:5080`), `HATOS_OTEL_CREDENTIALS` (default
`~/.config/hatos-openobserve/credentials.env`), `HATOS_OTEL_ORG` (default `default`).

Accepts only `POST /v1/{traces,metrics,logs}` over HTTP/1.1 with `Content-Length`
up to 4 MiB; no chunked bodies. Heads are limited to 16 KiB and 10 s; at most 32
concurrent connections. Only the upstream status code is relayed to the client
(the body is dropped).

## Development

From the repository root, run `cargo nextest run --locked -p hatos-otel-gateway` for host tests. The [telemetry guide](../../docs/telemetry.md) covers certificate provisioning, service setup, and the live end-to-end smoke test.

Licensed under MIT OR Apache-2.0, as specified in the workspace manifest.
