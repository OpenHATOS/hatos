# hatos-apps

The built-in application catalog shared by the HATOS launcher and compositor. Its IDs also form the compositor's launch allowlist.

## Catalog

`APPS` contains six single-instance applications: Console, System Monitor, Notes, Uptime Clock, Files, and About HATOS. Each `AppSpec` supplies an ID, a display name, and a description. The launcher itself is a separate shell process and is not an entry in the catalog.

Use `find(id)` to resolve an exact, case-sensitive ID to its metadata. Unknown IDs, command strings, and paths do not resolve. Adding an entry here alone does not implement an application.

```rust
assert_eq!(hatos_apps::find("notes").map(|app| app.name), Some("Notes"));
assert!(hatos_apps::find("../console").is_none());
```

## Development

From the repository root, run `cargo test -p hatos-apps` to check the catalog and lookup behavior. See the [project README](../../README.md) for the workspace and guest build instructions.

Licensed under MIT OR Apache-2.0, as specified in the workspace manifest.
