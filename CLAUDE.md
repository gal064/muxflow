# Muxflow agent instructions

## Compatibility

Desktop and host update together. Update both sides of each wire change in one
commit and delete the old path. Omit compatibility branches, legacy fields, and
version fallbacks.

Mobile updates independently. Require matching `PROTOCOL_MAJOR` and reject
mismatches without fallbacks. For every wire change, review new host with last
released mobile and new mobile with last released host. Bump the major only if
either pairing breaks or misbehaves. Harmless additive changes keep the major.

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

Do not read, port or paraphrase Zed's `editor`, `terminal`, `terminal_view` or
`workspace` crates, or any other GPL or AGPL source. Work from the public APIs of
`gpui`, `gpui-kit` and `alacritty_terminal`.

Pin `gpui-kit` to an exact version and bump it in its own PR.
