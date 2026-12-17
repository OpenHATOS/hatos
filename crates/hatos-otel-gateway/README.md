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

It also receives kernel panic datagrams (`HATOS1` records) on UDP port 6600 of the
`HATOS_OTEL_BIND` IP address and stores each in the OpenObserve stream `hatos_events`
(`POST /api/{org}/hatos_events/_json`). Records are decoded with
`hatos-obs-record` (the permissively licensed codec the kernel re-exports as
`kernel_core::obs::record`; the gateway does not link `kernel-core`). Datagrams
over 1500 bytes, without the `HATOS` magic, of another schema, malformed, or over 20
per second from one sender are dropped and counted (the limit is keyed on the
spoofable source address and tracks at most 4096 senders a second, so it bounds load,
not abuse); control characters and Unicode
bidirectional controls in `comm` and `body` are stored as `\xNN` (the body keeps newlines, so its lines are untrusted;
`host_name` is the unauthenticated source IP). If UDP 6600 cannot be bound the gateway
logs it and serves OTLP without the receiver. See `docs/telemetry.md` (Kernel panic records).
