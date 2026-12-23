# AGENTS.md

Required workflow and conventions for coding agents in this repo. A direct,
explicit user instruction may change or waive them.

## Toolchain (REQUIRED)

`flake.lock` owns the Rust version. Run commands inside `nix develop` (or the
direnv shell). Flakes only see git-tracked files: `git add` new files before
building.

## Generic product (REQUIRED)

Nothing deployment-specific belongs in this repository, its history, or its
issues and pull requests: no company or workspace names, no real app,
function or environment names, no ids or log text from a real workspace.
Those come from the user's configuration. Tests, docs and examples use
neutral names (`example.com`, `orders`, `ap-abcdefghABCDEFGH123456`).

## Architecture Boundaries (REQUIRED)

| Crate | Owns | Must not |
|---|---|---|
| `bmodal_config` | config types, layered loading, project-file restrictions, reading `~/.modal.toml` | talk to Modal, write `~/.modal.toml` |
| `bmodal_proto` | code generated from Modal's `api.proto` | contain anything handwritten beyond its version |
| `bmodal_client` | requests, retries, rate limits, log assembly, shared formatting | render anything |
| `bmodal_theme` | palettes and styles | depend on app state |
| `bmodal_app` | TUI state, update, views, runtime loop | await network work in `update` (use runtime commands) |
| `bmodal_cli` | clap, dispatch, scriptable output | contain logic the TUI also needs |
| `bmodal` | `main()` only | anything else |

- Behavior a user may want to change is a setting in `bmodal_config::models`,
  documented in `starter.toml` and the README, not a constant.
- NEVER hardcode a key binding or a key hint. Every key is an `Action` in
  `bmodal_app::keymap`; hints and help read the resolved keymap.
- Everything on screen is a pane (`bmodal_app::panes`): panels of one BMUX
  `PanelLayout`, with chrome drawn and driven by `PanelLayoutComponent`. A
  view paints only the body it is given. Never draw a fixed panel; only
  dialogs float over the panes.
- What changes on the server reaches the app as a feed
  (`bmodal_client::feeds`): subscribe, hold its `Attention`, react to what it
  says. Whether a feed is pushed or asks again now and then is decided there
  and nowhere else; the app never has a refresh timer. When Modal offers a
  push for something, change the feed's one method.
- Every write goes through `App::ask` (TUI) or `Context::confirm` (CLI):
  read-only refuses it, protected environments need their name typed.
- NEVER test a write against a real workspace. Tests use a closed local port.
- Views are pure functions of `App`; layout facts written back (visible rows,
  click regions) are the only exception.
- Text from Modal passes through `logs::clean` before it reaches a terminal.
- `packages/proto/proto/` is a copy; refresh it with
  `scripts/refresh-proto.sh`, never by hand.

## Upstream Crates (REQUIRED)

`bmux_*` follows its git `master` branch (`Cargo.lock` pins the revision;
`cargo update -p <crate>` moves it). Generic TUI improvements belong there.
NEVER commit, stash, or reset in upstream repositories.

## Code Conventions (REQUIRED)

Every crate root starts with:

```rust
#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]
```

- No other crate-level allows; an item-level `#[allow]` needs a comment.
- `BTreeMap`/`BTreeSet` only. `thiserror` in libraries, `anyhow` in the CLI.
- All dependencies in root `[workspace.dependencies]` with
  `default-features = false`; packages use `workspace = true`.

## Required Checks

1. `cargo clippy --workspace --all-targets -- -D warnings`
2. `cargo nextest run --workspace --no-fail-fast`
3. `cargo fmt --all -- --check` and `taplo fmt --check`
4. `bash scripts/check-workspace-dependencies.sh`

Report as `command - PASS/FAIL`.
