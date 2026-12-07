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
| `hgit commit -m MSG [--allow-empty]` or `hgit commit --amend [-m MSG] [--allow-empty]` | Commit the index |
| `hgit log [-n N] [--oneline]` | History from HEAD, newest first |
| `hgit mv [-f] SOURCE... DESTINATION` | Move tracked files or directories |
| `hgit show [REV]` | Show a commit, tag, tree or blob |
| `hgit tag [-l]`, `hgit tag -d NAME...`, or `hgit tag [-f] [-a] [-m MSG] NAME [REV]` | List, create or delete tags |
| `hgit rm [--cached] [-r] [-f] [-q] PATH...` | Remove tracked files |
| `hgit restore [-W] [-S] [-s REV] PATH...` | Restore tracked files from the index or a revision |
| `hgit diff [--cached|--staged] [REV [REV]] [--] [PATH...]` | Without a revision, compare worktree or index to their usual baseline; one revision compares its tree to the worktree (or index with `--cached`); two revisions or `A..B` compare trees |
| `hgit branch [NAME [START]]` | List branches, or create one |
| `hgit checkout [-b] TARGET` | Switch to a branch or commit, or create and switch to a branch |

Commit identity comes from `user.name` and `user.email` in the repository or
global Git configuration, or from `GIT_AUTHOR_NAME`, `GIT_AUTHOR_EMAIL`,
`GIT_COMMITTER_NAME` and `GIT_COMMITTER_EMAIL`.

## Network

Clone and fetch use anonymous smart HTTP(S). Reference-log entries use the resolved
committer identity, falling back to `hgit <hgit@localhost>` when no complete
identity resolves. A failed fetch names a fixed cause category; redirects, credentials and custom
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
session inside the QEMU guest. `tests/everyday.rs` exercises tags, amend,
revision diffs, show, restore, rm, mv, index locking and dangling symbolic links
on the host. `just smoke-hgit` boots the QEMU guest and runs restore, rm, mv, tag
(lightweight, annotated, delete), `commit --amend`, `diff HEAD~1`, `show`, and
`clone`, `remote add` and `fetch` against the host's `git http-backend` at
`http://10.0.2.2:PORT` (plain HTTP; guest HTTPS is not covered by that smoke).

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
- **Missing commands:** merge, rebase, reset, stash,
  cherry-pick, blame, and revert.
- **Path handling:** literal paths only; glob pathspecs, submodules, non-UTF-8
  paths and symbolic-link parent directories are unsupported. `rm` and `mv` refuse
  selected submodules even when a gitlink appears only in a conflict stage. hgit assumes no
  concurrent hostile process modifies the working tree: parent checks and filesystem
  operations are separate, so a concurrent replacement can redirect an operation.
- **Sparse checkout** is unsupported; `rm` and `restore` refuse selected
  skip-worktree entries, including with force or staged-only options.
- **No rename detection** in `status` or `diff`. Status does not report ignored files or submodules.
- **Files are written byte for byte.** There is no line-ending conversion, no
  attribute filters (LFS) and no submodule checkout.
- **`checkout` is conservative.** It refuses when any tracked file has staged or
  unstaged changes, or when an untracked file would be overwritten.
- **Worktree changes:** An I/O
  failure partway through can leave the worktree partly changed; the index is
  published only after the worktree operations succeed. `mv` records no rename.
- **Tag and commit messages** gain a final newline without Git whitespace cleanup.
  Annotated tags require `-m`; signing and tag listing options are unavailable.
  A concurrent creation of the same tag at the same target may go unreported.
- **Revision diffs** resolve revision expressions before validating implicit path
  arguments; they refuse unmerged index paths. Symbolic tags are unsupported.
- **Show merge commits** prints the header and message without a diff.
- **Amend** retains the author and parents but drops signatures and other extra headers.
- **Restore file/directory transitions** between the original index and source
  are not supported and are refused before changing the index or files.
- **Diff output** escapes control characters in repository paths and content as `\u{....}`; line breaks in hunks remain line breaks.
- **Diff worktree paths** reject symbolic-link parent directories; leaf links are
  read as link targets without following them.
- **Diffs differ from `git diff`** in the function name after the `@@` line,
  which `hgit` does not print, missing no-final-newline markers, and in the exact choice among equally good diffs
  for some inputs; symlinks are labelled `100644` and blob operands are unsupported.
- Combined merge diffs, patch mode and editor-based messages are unavailable.
- Conflicts from a merge made elsewhere are reported but cannot be resolved here.

- HTTP(S) only; no SSH, file URLs, dumb HTTP, credentials, redirects, custom
  CAs, shallow clones, pruning, progress display, or total body timeout.
- Clone refuses unsafe trees and submodules. Fetch warns on unsafe commit tips, including annotated tags;
  checkout also validates tree paths before writing. SHA-1 only; pack indexing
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

## Development

From the repository root, run `cargo nextest run --locked -p hatos-git` for host tests. The [testing guide](../../docs/testing.md) describes the guest smoke test and its kernel-specific limits.

Licensed under MIT OR Apache-2.0, as specified in the workspace manifest.
