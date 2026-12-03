# hatos-git (`hgit`)

`hgit` is a small Git client for HATOS, written for this project on top of
[gitoxide](https://github.com/GitoxideLabs/gitoxide) (`gix`, MIT OR Apache-2.0).
gitoxide is pure Rust, so the guest build stays free of C. This is original HATOS
code that uses the unmodified `gix` crates; it is not a copy of `git`.
The network transport uses ureq and rustls with the pure Rust
`rustls-rustcrypto` provider.

It exists so code can be checked in and reviewed on a HATOS device. It is not a
replacement for `git`: it covers the commands below.

| Command | What it does |
| --- | --- |
| `hgit clone URL [DIR]` | Clone branches and tags and check out the default branch |
| `hgit fetch [REMOTE]` | Fetch branches and auto-followed tags |
| `hgit remote [-v]` | List remote names or URLs |
| `hgit remote add NAME URL` | Configure an anonymous HTTP(S) remote |
| `hgit init [DIR]` | Create a repository with a `main` branch |
| `hgit status` | Branch line, then `XY path` in `git status --short` format |
| `hgit add PATH...` | Stage new, modified and deleted files; honors `.gitignore`; `.` means everything below the current directory |
| `hgit commit -m MSG [--allow-empty]` | Commit the index |
| `hgit log [-n N] [--oneline]` | History from HEAD, newest first |
| `hgit diff [--cached] [PATH...]` | Unified diff of the working tree (or staged changes) |
| `hgit branch [NAME [START]]` | List branches, or create one |
| `hgit checkout [-b] TARGET` | Switch to a branch or commit, or create and switch to a branch |

Commit identity comes from `user.name` and `user.email` in the repository or
global Git configuration, or from `GIT_AUTHOR_NAME`, `GIT_AUTHOR_EMAIL`,
`GIT_COMMITTER_NAME` and `GIT_COMMITTER_EMAIL`.

## Network

Clone and fetch use anonymous smart HTTP(S); redirects, credentials and custom
CA files are not supported. The compiled-in Mozilla roots are the sole trust
store. Proxies come from the environment and `protocol.version` is honored.
Fetch accepts a configured remote name. After fetch, use
`hgit checkout -b X origin/X` to create a local branch. Later checkout does not
yet run clone's unsafe-tree preflight. Clone ignores repository path overrides
from Git environment variables and verifies its worktree, Git directory and
index before fetching and checkout. TLS uses
ureq and rustls (MIT OR Apache-2.0; rustls also ISC), the pre-release and
unaudited rustls-rustcrypto 0.1.0-pre.0 provider (MIT OR Apache-2.0), and
webpki-roots (CDLA-Permissive-2.0). Guest HTTPS needs a correct clock and DNS
from `hatos-net`; `hatos.clock_unix=` sets the clock for QEMU. TLS errors use
fixed diagnostics that do not expose endpoint or certificate names.

## Tested

Loopback tests exercise clone, tags outside branch history and fetch of an already-known object against
host `git http-backend`, including concurrent staging and destination replacement;
configuration tests check TLS refusals. The
transport tests check redirects, connection failures, certificate trust, hostname and expiration verification;
a 401 test verifies that a configured credential helper is not invoked.
Network fixtures clear inherited environment variables, use loopback listeners,
disable inherited proxies, and bound child processes and socket waits. Host
tests require GNU `timeout`, Git, and OpenSSL.
The broader planned network test matrix is incomplete: protocol v0, forced and
rejected updates, hostile tree variants, proxy errors, and reader-drop handling
have not been covered by automated tests.

`tests/cli.rs` runs the real `hgit` binary on temporary repositories and checks
the result with the host `git` command: `git fsck --strict`, `git log`,
`git ls-files -s` (file modes and symlinks), `git status --short` and `git diff`
output all match. `just smoke-ssh` also runs a commit, diff, branch and checkout
session inside the QEMU guest.

## Limits

- **Limited network.** There is no pull or push. Moving work
  off a device needs another route, for example SSH file copy.
- Fetch uses anonymous HTTP(S), refuses redirects and trusts only built-in Mozilla
  roots. Custom CA files and disabling certificate verification are refused.
  The selected configured fetch URL and its rewritten URL are both rejected if
  they contain userinfo (including empty userinfo), queries or fragments. The
  effective URL is used for `remote -v`; unsupported or invalid URLs are hidden
  without preventing other remotes from being listed. Percent-encoded
  path characters are accepted as path data.
- **Missing commands:** merge, rebase, reset, restore, stash, tag, rm, mv,
  amend, cherry-pick, blame, and `diff` between two commits.
- **No rename detection** in `status` or `diff`. Ignored files and submodules are
  not reported.
- **Files are written byte for byte.** There is no line-ending conversion, no
  attribute filters (LFS) and no submodule checkout.
- **`checkout` is conservative.** It refuses when any tracked file has staged or
  unstaged changes, or when an untracked file would be overwritten.
- **Diffs differ from `git diff`** in the function name after the `@@` line,
  which `hgit` does not print, and in the exact choice among equally good diffs
  for some inputs.
- Conflicts from a merge made elsewhere are reported but cannot be resolved here.

- HTTP(S) only; no SSH, file URLs, dumb HTTP, credentials, redirects, custom
  CAs, shallow clones, pruning, progress display, or total body timeout.
- Clone refuses unsafe trees and submodules. Fetch warns on unsafe commit tips, including annotated tags;
  later checkout does not yet perform this preflight. SHA-1 only; pack indexing
  is single-threaded and memory grows with object count.
- Clone refuses a parent directory writable by group or others unless it has
  the sticky bit. This reduces exposure but does not prevent replacement by the
  directory owner, the same user, or privileged processes.
- Clone checks staging and existing destination directory identities before
  publication or recursive cleanup. Operations are not fully handle-relative;
  concurrent replacement between a check and a path operation remains possible.
- Clone omits its synthetic remote HEAD alias when a remote branch occupies
  that name or its namespace.
- Protocol version 0 and 1 discovery headers follow the current gitoxide
  transport behavior. Linked-worktree and included remote configuration and
  distinct push URLs are not fully supported. A stalled response body has no
  inactivity timeout or cancellation guarantee.
