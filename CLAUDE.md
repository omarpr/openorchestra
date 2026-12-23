# openOrchestra

A native Rust desktop app (GPUI, with zed's real editor and terminal embedded)
that runs coding agents side by side in git worktrees. macOS first, Windows in
beta. Read [CONTRIBUTING.md](CONTRIBUTING.md) for the project invariants, coding
conventions and commit rules: they apply here and aren't repeated.

## Two Cargo workspaces

`crates/harness-app` (the app) is **not** in the root workspace. Cargo at the
root skips it and still reports success; cargo in the app's folder doesn't test
the other crates.

| Changed | Run |
| --- | --- |
| A headless crate only the root uses | root: `cargo test -p <crate>` |
| `crates/harness-app` | in `crates/harness-app`: `cargo test <filter>` |
| A crate the app depends on (most of them) | both |

Before saying a change is done, run what CI runs, in **each** of the two folders:

```sh
cargo clippy --all-targets -- -D warnings
cargo test
```

- The two folders have separate `target` directories, so run them in parallel.
- Check the exit code or the `test result:` lines. Many test names contain
  "failed", so grepping for that word drowns the real result.
- `cargo test` doesn't rebuild the app binary. Run `cargo build` before
  launching it.
- **Never run `cargo fmt` in `crates/harness-app`.** It is formatted by hand and
  fmt rewrites dozens of unrelated files. Match the lines around yours.
- Phone client: `pnpm -C web/remote test` and `pnpm -C web/remote build` (which
  also lints and type-checks). Pi extension: `npm test` in `pi-ext`.
- zed is pinned to one rev, and some packages are held back in `Cargo.lock`.
  Read the top of `crates/harness-app/Cargo.toml` before `cargo update`.

## Where things are

Most files start with a `//!` comment saying what they own. Read that first.
Several are thousands of lines long (`workspace/factory.rs` is over 16,000), so
search, then read a range.

In `crates/harness-app/src`:

- `workspace.rs`, `workspace/`: `HarnessWorkspace`, the root view, split by
  feature into `impl` blocks. `construct.rs` starts it, `render.rs` lays it out,
  `state.rs` and `prefs.rs` hold state, `actions/` handles commands.
- `workspace/ui/`: rendering, one file per screen region.
- `workspace/factory*.rs`: the software factory. Its state machine and workflow
  format are in `crates/factory`, its stage prompts in `crates/factory/blueprints`.
- `workspace/linear.rs`, `linear_auth.rs`: Linear, through its MCP server.
  Arguments and parsing are in `crates/linear`.
- `workspace/environments*.rs`: task environments (rules in `crates/task-env`).
- `workspace/oo_hub.rs`: the app side of agents' `oo` command (`crates/oo-hub`,
  `crates/oo-cli`).
- `tmux.rs`: agent tabs live in tmux sessions that outlast the app.
- `platform.rs`: every OS difference. A test fails on inline OS checks
  elsewhere.

Headless crates to know: `worktrees` (git, tasks, project scripts), `forge` (PRs
and CI through `gh`), `agent-runtime` (one adapter per agent CLI), `remote` (the
phone remote's server; its client is `web/remote`).

`docs/architecture.md`, `docs/plans`, `docs/specs` and `docs/superpowers` are
dated records. They explain why something was built, not how it works now.

## Don't touch the user's running app

The dev app, the installed app and any build you launch share
`~/.openorchestra` and the default tmux server.

- Don't launch a build against the real `HOME`. Use a scratch `.app` bundle whose
  executable is a wrapper that sets `HOME`, sets a short `TMUX_TMPDIR` under
  `/tmp` (long paths break the socket) and unsets `TMUX`.
- Never run a bare `tmux kill-server`. Name the scratch socket with `-S`.
- A scratch `HOME` can't see the Keychain, so Claude, `gh` and Linear look signed
  out there.
- `make run` logs to `crates/harness-app/target/debug/openOrchestra-dev.log`.
- `make release` publishes to GitHub and Homebrew. Only the user runs it.

## Outside services

When an integration breaks, look at what the service answers today before
changing code. Linear has replaced its MCP tools without notice: compare the
live tool list and a real answer with `crates/linear/src/lib.rs`, and use real
shapes, with made-up data, as test fixtures.

## Text and changelog

- Text users see has no em-dashes and no Oxford commas. A dialog that only shows
  a list has a **Close** button, not Cancel.
- A change users notice adds a line under **Unreleased** in `CHANGELOG.md`, in
  the same commit. Write what the user sees, not how it was done.
- Tasks are the main model and factories run on them. The Projects view is
  legacy: keep it working, don't lead with it.
