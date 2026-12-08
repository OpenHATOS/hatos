---
name: hatos-backlog
description: Work the HATOS GitHub backlog one issue at a time, from selection through verified closure. Use when asked to pick the next HATOS issue, run a backlog campaign, or resume a HATOS backlog checkpoint.
---

# HATOS backlog workflow

Use the current [project instructions](../../../AGENTS.md) and [verification
guide](../../../docs/testing.md). The backlog is in
[`kerryhatcher/hatos`](https://github.com/kerryhatcher/hatos/issues) and the
HATOS Roadmap project. Work on one issue at a time. Use the user's current
completion target and scope, including any pause on physical Pi testing.

## Select or resume

1. Reconcile any active issue with GitHub, its branch, and its PR. Check the
   issue and PR for a hold before resuming, even when the Roadmap says
   **In Progress**. Follow [Handle a hold](#handle-a-hold) if the hold still
   applies. Before continuing, apply the cybersecurity research restriction in
   `AGENTS.md` to the remaining work. If it falls outside that scope, follow
   the hold procedure. Verify reports of a merge or a blocker against current
   GitHub state.
2. When ready to select, read open issues, Roadmap status, dependencies, and
   open PRs. Read a candidate's acceptance criteria and blockers before
   claiming it. Prefer useful, clearly scoped work that can be verified with
   the available host or QEMU tests. Skip cybersecurity research per
   `AGENTS.md`, issues on hold, and work already owned by another PR.
3. Set the selected item to **In Progress**. Use the assigned checkout.
   When the maintainer directs separate worktrees, base the issue's topic
   worktree on current `origin/main`. Follow the [repository's branch and
   worktree convention](../../../docs/README.md#documentation-conventions).
   Record the issue, branch, worktree, and next verification step so a
   later turn can resume.

Use native GitHub dependency links when an issue must land before another can
proceed. Use ordinary cross-references for related work. Check for duplicates
before filing a follow-up, describe the actual gap and its acceptance criteria,
and add it to the Roadmap when appropriate.

## Implement and verify

- When the user requests Sheepdog, use it to coordinate the issue. Apply the
  user's current role preferences. For HATOS, default to Antigravity Argon
  for implementation and pi with DeepSeek Flash for independent review.
  Reuse Sheepdog's cached quota check for one hour per
  harness. Treat routine agent permission prompts as requests to inspect the
  exact command and approve only the authorized scope.
- Keep the patch tied to the acceptance criteria. Update affected docs and run
  `just check` and the relevant focused checks. Record exact commands, results,
  and any remaining verification gaps. Run physical tests only within the
  user's authorization.
- Freeze the candidate for independent review when using the Sheepdog
  implementation and review workflow. Address concrete findings and rerun
  checks on the revised candidate. Revisit the plan if the issue requires a
  scope decision that the acceptance criteria do not settle.

## Land and reassess

- Fetch `origin/main` before committing and again before pushing. Incorporate
  new main changes and rerun relevant checks if the integration changes the
  candidate. Push the topic branch. Open a PR that identifies the issue and
  records the verification and material limits. Use a closing reference such
  as `Fixes #123` for a complete issue.
- Check the live branch rules and required checks for the exact PR head.
  Review actionable CI and review findings, then address and reverify them.
  Respect the distinction between required and advisory jobs. Merge only with
  the user's authorization, and match the verified head when merging.
- Verify the PR merged, the issue closed, and the Roadmap shows **Done**. For
  work that needs no PR, verify the requested outcome before recording closure.
  Count each finished issue once. Drafts, held issues, and new follow-ups do
  not count. After every PR merge, immediately give the user a quick 1–2
  sentence summary of what the PR was about alongside the count and links, then
  reread the backlog and reassess which issue is best to take next. Stop
  selecting when the requested target is reached.

## Handle a hold

When the user requests a pause or an approval hold, stop work on that issue.
If authorized, preserve eligible in-progress work on a linked branch and in a
draft PR. Record the exact hold reason, what was verified, and what remains
on the issue and in the draft. Keep the issue open and clearly marked blocked.
Leave ChatGPT Daybreak holds in place until the maintainer confirms approval
and asks to resume. Reassess and pick a different eligible issue only when
the user has authorized continuing past the hold.
