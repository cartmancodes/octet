# Security policy

## Reporting a vulnerability

Please report a security problem privately, not in a public issue, pull
request or discussion.

Use GitHub's private vulnerability reporting for this repository: open the
**Security** tab, choose **Report a vulnerability**, and fill in the form. Only
the maintainers can read the report.

A useful report says:

- what you found and which part it affects (see "In scope");
- the version or commit (`octet --version`, or `git rev-parse --short HEAD`);
- the steps to reproduce it, or a short proof of concept;
- what an attacker gains: for example, reading a session, answering an
  approval, running a command, or taking over a pairing.

Please do not include real credentials, a vendor's tokens or your own session
journals. Replace them with placeholders. Please also give the maintainers
reasonable time to fix the problem before you publish it.

## In scope

- **The terminal program** (`octet`, the interface and `--rpc`/`--print`):
  anything that lets a vendor, a file or another process run a tool, answer
  an approval, or read or write a credential without the user's say-so.
- **The hub** (`octet hub`): the phone's connection, pairing, and the commands
  a phone may send.
- **The link** between the hub and the phone: the Noise handshake and the
  keys pinned at pairing. A way to read, alter or replay the content is in
  scope.
- **The relay** (`octet-relay`): its registration, rate limits and
  forwarding. A way to read content, impersonate a hub or a phone, or take
  the relay down with little effort is in scope.
- **The phone app** (`apps/mobile`): how it stores keys and pairings, and what
  it shows or sends.
- **The release scripts, workflows and dependencies**, where a flaw would
  reach users.

## Out of scope

- The vendors' own tools (Claude Code, Codex, Antigravity, opencode) and
  their services: report those to the vendor.
- A problem that needs the attacker to already control the user's account
  or device, or to have read the files under the user's home folder.
- Findings from an automated scanner with no demonstrated effect on Octet.
- Denial of service by sheer volume against a relay that someone else
  hosts.

## What to expect

You will get an acknowledgement through the report. The maintainers will
confirm whether it is a vulnerability, say how they plan to fix it, and
credit you in the changelog if you want that. Fixes land on `master`; the
project has no release branches, and until a binary release exists there is
no older version to patch. The project is maintained in spare time, so replies
are not on a fixed schedule.

## Supported versions

Only the latest commit on `master` is supported.
