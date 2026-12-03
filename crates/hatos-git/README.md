# hatos-git (`hgit`)

`hgit` is a small local Git client for HATOS, written for this project on top of
[gitoxide](https://github.com/GitoxideLabs/gitoxide) (`gix`, MIT OR Apache-2.0).
gitoxide is pure Rust, so the guest build stays free of C. This is original HATOS
code that uses the unmodified `gix` crates; it is not a copy of `git`.

It exists so code can be checked in and reviewed on a HATOS device. It is not a
replacement for `git`: it covers the local workflow below and nothing else.

| Command | What it does |
| --- | --- |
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

## Tested

`tests/cli.rs` runs the real `hgit` binary on temporary repositories and checks
the result with the host `git` command: `git fsck --strict`, `git log`,
`git ls-files -s` (file modes and symlinks), `git status --short` and `git diff`
output all match. `just smoke-ssh` also runs a commit, diff, branch and checkout
session inside the QEMU guest. `tests/everyday.rs` exercises tags, amend,
revision diffs, show, restore, rm, mv, index locking and dangling symbolic links
on the host. The new commands have not yet been tested in a guest.

## Limits

- **No network.** There is no clone, fetch, push or remote handling. Moving work
  on or off a device needs another route, for example SSH file copy.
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
- **Diff worktree paths** reject symbolic-link parent directories; leaf links are
  read as link targets without following them.
- **Diffs differ from `git diff`** in the function name after the `@@` line,
  which `hgit` does not print, missing no-final-newline markers, and in the exact choice among equally good diffs
  for some inputs; symlinks are labelled `100644` and blob operands are unsupported.
- Combined merge diffs, patch mode and editor-based messages are unavailable.
