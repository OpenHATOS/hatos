# hatos-ff (`hff`)

`hff QUERY [DIRECTORY]` finds file paths by fuzzy matching. It is a small HATOS
CLI built on [`hatos-ff-search`](../hatos-ff-search/README.md), the HATOS build
of the [FFF](https://github.com/dmtrKovalenko/fff) search engine by Dmitriy
Kovalenko (MIT), which is based on upstream but modified to remove C
dependencies.

It was previously `hatos-fff` / `fff`, built on upstream `fff-search`. It was
renamed when the engine was vendored and changed.

```sh
hff hatos /bin
cd /etc && hff resolv
```

Matches are ranked and printed relative to the search directory, up to 100 per
run. The scan runs on each invocation; there is no background index and no
history. Inside a Git repository, changed files and recently committed files rank
higher; Git is read with pure Rust gitoxide.

## Development

From the repository root, run `cargo nextest run --locked -p hatos-ff` for the CLI and library tests. See the [project README](../../README.md) for guest builds and current kernel limitations.

Licensed under MIT OR Apache-2.0, as specified in the workspace manifest.
