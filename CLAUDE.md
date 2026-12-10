# Muxflow agent instructions

## Compatibility

Desktop and host update together. Update both sides of each wire change in one
commit and delete the old path. Omit compatibility branches, legacy fields, and
version fallbacks.

Never change the host in a way the phone does not handle. When a host or wire
change affects the phone, update the phone in the same PR and release both
together. Do not keep the old phone behaviour or add compatibility paths for
it. Require matching `PROTOCOL_MAJOR` and reject mismatches without fallbacks.
Bump the major only when a phone that is not updated yet cannot work with the
new host. Harmless additive changes keep the major.

## Desktop and mobile parity

Keep the UI and features the same on desktop and mobile.
- Fix a bug on both desktop and mobile in the same PR.
- Before you build a new feature, confirm with the user whether it is
  desktop-only. If it is relevant to the phone, build it on both in the same PR.
- When the two must differ, confirm the difference with the user.

## Agent parity

When you fix one agent's integration (hooks, notifications, chat, status),
check every other supported agent (Claude Code, Codex, pi, OpenCode) for the
same problem and fix them in the same PR.

## Development cycle

After a successful `gdev_cycle`, default to opening a PR and merging it into
`main`. Before starting, confirm the PR and merge plan with the user in the
same request as the QA activity. Once approved, continue until the PR is merged,
then stop.

## Builds and cleanup

- Build and test only changed crates (`-p <crate>`, plus `--test it` for desktop
  integration tests). CI runs the full workspace suite.
- Run one Cargo or Docker build at a time across the machine, including
  background builds (T070).
- After a timeout, confirm build processes have exited (`pgrep -a rustc`,
  `pgrep -a ld.lld`) before retrying. Never rerun a timed-out suite unchanged.
- Review subagents read code without building.
- Stop builds before deleting their worktree. Kill stale dev daemons when done.

## Licenses and dependencies

Keep the desktop app MIT-licensed and exclude GPL and AGPL code. CI enforces
the permissive allowlist in `deny.toml` with `cargo deny check licenses`.

Pin `gpui-kit` to an exact version and bump it in its own PR.
