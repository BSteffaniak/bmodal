# bmodal

[![CI](https://github.com/BSteffaniak/bmodal/actions/workflows/ci.yml/badge.svg)](https://github.com/BSteffaniak/bmodal/actions/workflows/ci.yml)

A terminal client for [Modal](https://modal.com): a full-screen interface and
scriptable commands for apps, failures, containers and logs, with an assistant
that can look into them, built on the bmux TUI stack.

```
bmodal                        # the TUI
bmodal -e dev                 # another environment
bmodal failures               # which functions are failing
bmodal failures orders        # an app's failed calls, with their exceptions
bmodal logs orders -f         # follow an app's log
bmodal doctor                 # check credentials and the connection
```

It uses the token in `~/.modal.toml`, so if `modal` works, so does bmodal
(`modal` itself is not needed). It speaks the gRPC API of Modal's Python
client, which Modal does not document as stable; `scripts/refresh-proto.sh`
updates bmodal's copy. bmodal is not affiliated with Modal.

## Install

```
nix run github:BSteffaniak/bmodal                  # try it without installing
nix profile install github:BSteffaniak/bmodal      # install with Nix
cargo install --path packages/bmodal               # from a checkout (inside `nix develop`)
```

The assistant, with [Bcode](https://github.com/BSteffaniak/bcode) built in,
makes up most of the binary. Leave it out with `--no-default-features`
(`nix profile install github:BSteffaniak/bmodal#small`), or keep the assistant
but use an installed Bcode with `--no-default-features --features assistant`.

## The TUI

| Tab | What |
|---|---|
| 1 Apps | apps, busiest first; the selected app's functions (calls, failures, containers, crashes) and deployments |
| 2 Failures | every function that failed in the window, worst first, and its failed calls with the exception; `enter` opens the traceback, `l` that call's log |
| 3 Containers | running containers |

**Panes.** Everything is a pane, the log and the traceback included, and a log
stays open beside whatever you look at next. Drag a title to put a pane
anywhere: beside another, along an edge, or onto another's title to share its
place behind tabs. Drag the border between two to resize; the title row has
minimize, maximize (or double-click it) and close (`┤ ▾ ⤢ × ├`). From the
keyboard, `tab` goes to the next pane, and `ctrl+w` starts the rest and lists
them: `o` maximize, `z` minimize, `c` close, `H` `J` `K` `L` move, `h` `j` `k`
`l` go, `<` `>` `+` `-` resize, `t` next tab, `r` bring closed panes back, `=`
put everything back. The layout is kept in
`~/.local/state/bmodal/state.toml` (`[ui] remember_layout = false` turns that
off). A narrow terminal shows one pane at a time.

Logs open with `l` from anywhere and follow new lines until you scroll up:
`/` filters, `s` picks stdout, stderr or system, `n`/`N` jump between
tracebacks. `w` changes how far back calls are counted, `e` switches
environment, `o` opens the app in Modal's dashboard, `?` lists every key. The
mouse works too.

Stopping an app or container (`X`) and rolling back a deployment (`R`) always
ask first. In a protected environment you type its name; read-only refuses.

**The assistant** (`ctrl+k`) knows what is on your screen and can read the
rest: apps, functions, deployments, containers, failed calls with their
tracebacks, and logs. Ask why something fails, or what changed since it last
worked. It can put what it found on your screen, and stop an app or container
or roll back a deployment, but only by asking you: you type the environment's
name each time, protected or not, and read-only refuses. bmodal never gives it
your Modal token. What it reads goes to the model you choose (`ctrl+t`). `ctrl+n`
starts over, `ctrl+o` opens an earlier conversation, `esc` stops it or goes
back to the lists.

Two limits are Modal's:

- Its API cannot list calls. bmodal counts failures exactly, but finds the
  calls themselves by searching logs for tracebacks and asking Modal about
  each. Calls that failed without one (killed, out of time) are counted, not
  listed.
- Failure counts can be read for five apps a second, so Failures fills in as
  it goes.

## Configuration

Everything is optional. Layered TOML, lowest first:

1. `~/.config/bmodal/config.toml` (or `$BMODAL_CONFIG`); `bmodal config init`
   writes a commented starter
2. `~/.config/bmodal/config.d/*.toml`, in filename order
3. `./bmodal.toml` in the current directory, limited to `default_env` and
   `ui`, so a repository can't pick credentials or lift a protection
4. `--config FILE`, repeatable

Tables merge and scalars replace. `bmodal config show` prints the merged
result and the files it came from. The TUI applies changes as you save them;
one with a mistake is reported and changes nothing.

```toml
profile = "work"            # a ~/.modal.toml profile (default: the active one)
default_env = "dev"

[env.prod]
environment = "main"        # the Modal environment (default: the table's name)
protected = true            # writes need "prod" typed

[env.lab]
profile = "personal"        # another workspace
read_only = true

[ui]
theme = "aurora"            # vault, midnight, aurora, paper
window = "24h"
refresh_secs = 15

[assistant]
model = "provider/model"    # default: Bcode's
instructions = "orders-worker is safe to restart."
# disabled = true
# runtime = "installed"     # rather than the Bcode built in

[assistant.tools]           # Bcode's own tools it may use too
file_reads = true           # the source code in the current directory
shell = false               # it could run `modal` without bmodal asking

[keys.global]
"ctrl+r" = "refresh"        # replaces the default key
w = ""                      # unbinds one
"ctrl+w m" = "pane-maximize"   # keys pressed one after the other
```

Every Modal environment is available under its own name without a table. The
workspace's default environment is protected unless its table says
`protected = false`. `bmodal config keys` lists every scope and action.

The environment is the first of `--env` (`$BMODAL_ENV`), `$MODAL_ENVIRONMENT`,
`default_env`, the profile's `environment`, and the workspace's default.

## Commands

`doctor`, `envs`, `apps`, `app <app>`, `containers [app]`, `failures [app]`,
`logs <target>`, `stop <app>`, `stop-container <id>`, `rollback <app>
<version>`, `config path|init|show|keys`. `--json` prints JSON, `--read-only`
refuses writes, and writes ask unless given `--yes`.

`logs` takes an app's name or any app, function, call or container id, with
`--since 2h`, `--until`, `-n`, `--search`, `--source stderr` and `-t` for
times.

## Development

See `AGENTS.md`. `nix develop`, then `cargo nextest run --workspace`.
