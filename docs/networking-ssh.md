# Networking and SSH

[Wiki home](README.md) · [Getting started](getting-started.md) · [Architecture](architecture.md)

## Start and connect

On the Fedora host, run `just gui` (graphical) or `just run` (headless).
In another host terminal:

```sh
just ssh
```

This connects to `hatos@127.0.0.1:2222` using the generated development key
and a pinned Ed25519 host identity. Exit the SSH shell with `exit`.
For a remote command:

```sh
ssh -F /dev/null -p 2222 -i build/ssh/id_ed25519 \
  -o IdentitiesOnly=yes -o HostKeyAlias=hatos \
  -o UserKnownHostsFile=build/ssh/known_hosts \
  -o StrictHostKeyChecking=yes hatos@127.0.0.1 uname
```

Use `HATOS_SSH_PORT=2223 just gui` and `HATOS_SSH_PORT=2223 just ssh` to change
ports. Only one VM can own a given host port. Automated smoke tests use their
own network backend and do not require the interactive VM to stop.

SSH runs [Brush](https://github.com/reubeno/brush), a Rust shell with Bash-style
syntax. Arrow keys edit the current line and recall this session's history.
Tab completes commands and paths. History is held in memory, and startup
profiles are disabled. Zsh syntax, plugins, and `.zshrc` are outside this setup.

Use `ls -la`, `uname -a`, or `printf '%s\n' "two words" alpha | sort`.
Quoting, redirects, pipelines, and variable expansion work in interactive and
remote commands. Quote a remote command as a single argument in the host
shell so its operators reach the guest. OpenSSH returns the remote shell's exit
status. Run `coreutils --list` to list the packaged uutils applets, or invoke a specific
applet directly with `coreutils APPLET`.

`just build` builds Brush 0.5.0, uutils coreutils 0.13.0, and uutils
diffutils 0.6.0 (`diff`, `cmp`) for ARM64 musl using their published Cargo
lockfiles. It installs them into the initramfs under `/bin`, with links for
individual applets and licences under `/etc/hatos/licenses`. The build selects
applets that compile with the guest toolchain without C code or target C
headers; digest applets that invoke C (such as `cksum` via `blake3` NEON C
sources and `sha256sum`) are omitted. See
[uutils coreutils](https://github.com/uutils/coreutils),
[uutils diffutils](https://github.com/uutils/diffutils), and the
[POSIX utilities inventory](posix-utilities.md).

## Network implementation

The Rust kernel negotiates IPv4 through DHCP on Ethernet, installs the leased
default route in its IPv4 stack, and exposes the active interface state in
`/proc/net/ip` and the Linux-compatible routing table in `/proc/net/route` (so
`busybox route -n` displays the default and connected subnet routes, #554). `hatos-net` waits
for the lease reported in `/proc/net/ip`, publishes the gateway and address in
`/run/network.ready`, and uses the leased resolver for `/etc/resolv.conf`. The Rust kernel returns
the IPv4 sender from `recvmsg` so the musl resolver can match DNS replies to
its configured server.
The values below apply to the upstream Linux QEMU fallback.


Linux provides the IPv4/TCP/UDP stack. The Rust `hatos-net` service configures
loopback and the first non-loopback interface with Linux ioctls. QEMU exposes
USB Ethernet (`usb-net`); the guest enumerates it as `usb0` using `cdc_ether`.
The user-mode backend supplies NAT without host bridge setup or root access.

| Setting | Value |
| --- | --- |
| Guest address | `10.0.2.15/24` |
| Gateway / host fixture address | `10.0.2.2` |
| QEMU DNS proxy | `10.0.2.3` |
| SSH listen address | `0.0.0.0:22` inside the guest |
| Host forwarding | `127.0.0.1:2222` to guest port 22 |

`/run/network.ready` records successful configuration; `/etc/resolv.conf` and
`/etc/hosts` supply resolver settings. Address assignment is static, without a
DHCP client. The current configuration is specific to QEMU and must change for
a physical Pi or other network. IPv6, Wi-Fi management, and DNS-specific smoke
coverage are not implemented. The automated test proves bidirectional TCP/UDP
payload exchange through controlled host services, without relying on Internet availability.

## Rust SSH server and keys

`hatos-sshd` uses [`hatos-russh`](../crates/hatos-russh/README.md) and Tokio from
Cargo. `hatos-russh` is based on [russh](https://github.com/warp-tech/russh) 0.65.4
but modified: renamed, and built on pure Rust RustCrypto ciphers instead of `ring`
or `aws-lc-rs`, so the server compiles no C code. It implements public-key
login, remote exec, interactive PTYs, window resizing, and concurrent sessions.
The guest contains no OpenSSH, Dropbear, BusyBox, or external network utilities.
The host OpenSSH program is only a client and test driver. `just smoke-ssh` forces
`chacha20-poly1305@openssh.com`, `aes256-gcm@openssh.com` and `aes256-ctr` to
prove interoperability with OpenSSH. The server's default cipher list (upstream's)
does not offer `aes128-gcm`.

The build runs the Rust key generator and reuses files in ignored `build/ssh/`:

| File | Purpose |
| --- | --- |
| `host_key` | Server private Ed25519 identity, embedded at `/etc/ssh/host_key` |
| `id_ed25519` | Client private key, stays on the host |
| `id_ed25519.pub` | Authorized public key, embedded at `/etc/ssh/authorized_keys` |
| `known_hosts` | Pinned server identity under alias `hatos` |

Private key files use mode 0600 and the directory uses 0700. Keep the build
folder private: the kernel image also contains the server private key. Keys are
development credentials, generated per checkout; they are not committed.
To rotate them, stop VMs using those credentials, remove `build/ssh`, rebuild,
and start a new VM. Old running images retain their old identity.

On an SD-root system, provision `/etc/local/ssh` to keep the device's SSH
identity and login policy across root rebuilds. The directory takes precedence
as a pair. It must contain both `host_key` and `authorized_keys`. A missing,
invalid, or empty credentials file in that directory prevents SSH startup.
If the directory is absent, including when the data partition is unavailable,
development images use their embedded credentials.

To retain an installed device's current identity and login keys, run these
commands in its HATOS shell while persistent storage is mounted. For first
provisioning, use a fresh staging directory and an unused destination.

```sh
set -e
umask 077
test ! -e /etc/local/ssh
mkdir /etc/local/.ssh-stage
cat /etc/ssh/host_key > /etc/local/.ssh-stage/host_key
cat /etc/ssh/authorized_keys > /etc/local/.ssh-stage/authorized_keys
mv -T /etc/local/.ssh-stage /etc/local/ssh
sync
```

SSH reads the pair on its next start. Reboot to activate it and use
`hatosctl logs` to check for `SSH credentials: /etc/local/ssh`. A root rebuild
that preserves the data partition preserves the pair.

Startup loads the authorized keys and rejects an empty list before reading the host key or opening the listener. Only username `hatos` and authorized keys are accepted. Password login, SFTP,
port forwarding, and account management are not implemented. `hatos` is a login
label: sessions currently run with root privileges, as do other HATOS processes.
There is no multiuser isolation. The default host binding exposes SSH only on
localhost. This is a development server, not a hardened remote administration product.

## Service lifecycle and verification

PID 1 mounts devpts and manages declarative units. `sshd.service` requires
successful `network.service` completion and notifies readiness after binding port 22.
Restart policies are bounded by a start limit; PID 1 reaps adopted orphans.
See [services and targets](services.md) for stop/restart and headless operation. SSH disconnects cancel their session jobs.

Run `just smoke-ssh` for end-to-end authentication, remote commands, PTYs,
concurrent sessions, rejected credentials, and TCP/UDP tests. See [testing](testing.md)
for logs and [troubleshooting](troubleshooting.md) for connection failures.
Implementation: [network service](../crates/hatos-net/src/main.rs),
[SSH server](../crates/hatos-sshd/src/server.rs), and
[PID 1 services](../crates/hatos-init/src/services.rs).

Unsupported subsystem requests receive an SSH channel failure response.
