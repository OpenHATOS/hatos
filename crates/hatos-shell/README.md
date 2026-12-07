# hatos-shell

A small HATOS diagnostic shell for interactive serial or text-console sessions and simple command execution. The normal system manager is [hatos-init](../hatos-init/README.md); [hatos-console](../hatos-console/README.md) restores the text console before starting this shell.

Built-ins include `help`, `uname`, `cpuinfo`, `meminfo`, `pid`, `pwd`, `cd`, `ls`, `cat`, and `echo`. Other words are passed as an executable and arguments. Parsing splits on whitespace: quoting, pipes, and shell expansion are not implemented. `reboot` and `poweroff` in this shell are available only when it runs as PID 1.

## Usage and testing

Inside a guest, run `hatos-shell` for a prompt, or pass a single command string:

```sh
hatos-shell --command 'echo hello'
```

From the repository root, `cargo test -p hatos-shell` runs its host tests. See [services](../../docs/services.md) for session startup and the [testing guide](../../docs/testing.md) for guest checks.

Licensed under MIT OR Apache-2.0, as specified in the workspace manifest.
