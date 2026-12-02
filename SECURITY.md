# Security policy

## Project status

HATOS is a proof of concept tested only on QEMU. It has no privilege
isolation between apps. Do not use it where you need a hardened system.
Even so, we want to hear about security problems.

## Supported versions

| Version | Supported |
| --- | --- |
| `main` branch | Yes |
| Older commits | No |

## Report a vulnerability

Do not open a public issue. Use GitHub's private reporting instead:
[Report a vulnerability](https://github.com/kerryhatcher/hatos/security/advisories/new).

Please include:

- What you found and where (crate, file, or command)
- Steps to reproduce, with the commit you tested
- The impact you expect

## What to expect

| Step | Target |
| --- | --- |
| Acknowledge your report | 7 days |
| First assessment | 14 days |
| Fix or mitigation plan | 30 days for confirmed issues |

This is a volunteer project, so these are goals, not guarantees.

## Disclosure

We fix the issue on `main`, then publish a GitHub security advisory that
credits you, unless you prefer to stay anonymous. Please keep the report
private until the fix is public.

The kernel is an unchanged upstream submodule. Report Linux kernel
vulnerabilities to the [kernel security team](https://docs.kernel.org/process/security-bugs.html).
