# hatos-imager-cli

The host command-line frontend for creating and verifying HATOS media. The binary is named `hatos-imager`; image handling, destination checks, and verified writes live in [hatos-imager-core](../hatos-imager-core/README.md).

## Explore without writing

From the repository root:

```sh
cargo run -p hatos-imager-cli -- targets --all
cargo run -p hatos-imager-cli -- catalog
cargo run -p hatos-imager-cli -- --help
```

`targets`, `catalog`, and `devices` can report JSON. `plan` inspects a proposed operation without writing; `inspect-card`, `write`, and `verify` support the media workflow. Use each command's `--help` for its current arguments. Physical SD writes require an attachment-bound token from `inspect-card` and explicit confirmation. Device writes destroy the destination's existing contents.

## Development

Run `cargo test -p hatos-imager-cli` from the repository root, or `just check-imager` for the combined imager checks. See [imager design](../../docs/imager-design.md) for implemented and planned targets and [storage](../../docs/storage.md) for Pi media context.

Licensed under MIT OR Apache-2.0, as specified in the workspace manifest.
