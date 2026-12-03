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

The shell supports its normal built-ins and packaged executables; `help` lists
commands. Interactive SSH allocates a PTY and preserves directory state. Remote
exec propagates command failures. This is the HATOS shell, not a POSIX shell:
quoting, pipelines, and shell scripts are not implemented. See [commands](commands.md).

## Network implementation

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

`hatos-sshd` uses `russh`, Tokio, and ring from Cargo. It implements public-key
login, remote exec, interactive PTYs, window resizing, and concurrent sessions.
The guest contains no OpenSSH, Dropbear, BusyBox, or external network utilities.
The host OpenSSH program is only a client and test driver. ring's native crypto
is statically linked; cross compilation requires host Clang.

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

Only username `hatos` and authorized keys are accepted. Password login, SFTP,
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
