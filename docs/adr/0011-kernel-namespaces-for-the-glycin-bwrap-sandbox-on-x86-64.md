---
number: 11
title: Kernel namespaces for the glycin bwrap sandbox on x86-64
status: proposed
date: 2026-12-20
---

# Kernel namespaces for the glycin bwrap sandbox on x86-64

## Context and Problem Statement

Firefox's GTK shell loads images through gdk-pixbuf 2.44, which delegates to glycin. Glycin runs each image loader in a `bwrap` (bubblewrap) sandbox, `bwrap --unshare-all …`. On the mini PC, Firefox aborts in GTK because that sandbox cannot start ([#600](https://github.com/OpenHATOS/hatos/issues/600), [#605](https://github.com/OpenHATOS/hatos/issues/605), T065). `capget` is already implemented (PR 604). With the package's `bin` on `PATH`, `bwrap` starts and exits with status 1, because the x86-64 kernel has no `clone3`, `unshare`, `setns`, `pivot_root`, `umount2`, `sethostname` or `seccomp`, no user-namespace id maps, and one global mount tree. The maintainer chose kernel support on 2026-12-20, over a package without glycin or an unsandboxed loader.

How much of Linux's namespace model does the kernel implement so that `bwrap` starts and the loader runs, without claiming isolation that the kernel does not give?

## Decision Drivers

* Firefox GUI on the mini PC (#442) needs images to load (T065).
* No false isolation. A namespace that is not enforced must not be reported as one.
* The x86 filesystem code is one global `Namespace` (`x86_64/fs.rs`): the mount tree, open files, descriptors and cwd. Per-process state is swapped in at a context switch (`suspended`). A change that fits this shape is small; a rewrite of the VFS is not.
* Single CPU bring-up, no cgroups, no real network namespaces.

## Considered Options

* Mount namespace as a second `MountTree` swapped per task like the cwd, a user namespace that records id maps, and the rest recorded but not enforced.
* All seven namespaces enforced (user, mount, pid, ipc, uts, net, cgroup).
* Do not implement namespaces; build gdk-pixbuf without glycin, or run the loader unsandboxed.

## Decision Outcome

Proposed, not accepted: the first option, in stages, each checked with `bwrap` on the guest before the next.

1. **User namespace.** `clone`/`unshare(CLONE_NEWUSER)`, and the `uid_map`, `gid_map` and `setgroups` files. Credentials inside the namespace map to the outer ones. Capabilities in it apply to the namespace only.
2. **Mount namespace.** A task holds a mount tree handle. `unshare(CLONE_NEWNS)` copies the tree. `mount` with bind, `MS_RDONLY`, `MS_REC`, `MS_SLAVE` and `MS_PRIVATE` (today `mount` accepts flags 0 only), `umount2`, `pivot_root`, `chroot` and `tmpfs`, `proc` and `devtmpfs` mounts work on the task's own tree. The tree is swapped in at a context switch, as the cwd is.
3. **Recorded only: pid, ipc, uts, net, cgroup.** The calls succeed, the kernel keeps the flags, and the documentation says that the pid, ipc, uts, net and cgroup views are not separated. `getpid` inside a pid namespace does not return 1 until pid namespaces are built.
4. **`seccomp`.** `prctl(PR_SET_NO_NEW_PRIVS)` exists. A filter is accepted and not enforced, and the loader is not told it is enforced. `bwrap` probes this (`bwrap syscalls not available`).

### Consequences

* Good: Firefox images load, with `bwrap` as written by upstream. The loader gets an isolated mount view, which is a real restriction.
* Bad: a large kernel change in `fs.rs`, `user.rs`, the process table and the `proc` files. Four staged pull requests, each with a QEMU fixture (static musl `/init`, as for K20) and a host unit test in `kernel-core`.
* Bad: the pid, ipc, uts, net and cgroup namespaces give no isolation. A sandbox claim must name that. The sandbox is a mount-view restriction.
* Open: whether `devtmpfs` inside a mount namespace is the global device set or a copy (`bwrap --dev`); how `/proc` shows a task whose namespace has another mount tree; the memory cost of a second tree.

### Confirmation

`bwrap --unshare-all --ro-bind … -- <command>` runs a test program on QEMU and on the mini PC; a fixture asserts the mount view differs inside; Firefox loads a page with images (T065).

## More Information

[#600](https://github.com/OpenHATOS/hatos/issues/600), [#605](https://github.com/OpenHATOS/hatos/issues/605), `docs/firefox.md` (first run on the mini PC), `docs/kernel-build.md` (capabilities).
