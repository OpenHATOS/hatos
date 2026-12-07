# hatos-imager-gui

Iced wizard components for the host-side HATOS Imager. The library contains wizard state and views, a worker, and a privilege-separation bridge to the `hatos-imager internal-write-helper` process. Shared media logic lives in [hatos-imager-core](../hatos-imager-core/README.md).

## Current status

The wizard's eight views can be constructed in a headless self-check, but the current binary does **not** open a desktop window or provide an interactive GUI. A windowing shell and native file picker remain future work. Use [hatos-imager-cli](../hatos-imager-cli/README.md) for the implemented command-line workflow.

## Development

From the repository root:

```sh
cargo run -p hatos-imager-gui -- --self-check
cargo test -p hatos-imager-gui
```

`just check-imager` runs checks across all three imager crates. The [imager design](../../docs/imager-design.md) explains the helper boundary and separates implemented features from plans.

Licensed under MIT OR Apache-2.0, as specified in the workspace manifest.
