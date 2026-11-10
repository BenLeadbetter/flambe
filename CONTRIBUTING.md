# Contributing to Flambé

Flambé is in **early proof-of-concept development**. The acquisition layer works against
live processes, but the TUI is a bare shell, and the designs and APIs change a lot.
Expect things to move under you, and open an issue before starting anything large.

[PLAN.md](PLAN.md) is the place to start. It has the architecture, the milestones and the
open questions. Check which milestone a change belongs to before working on it. The
`docs/` folder records what each finished milestone measured and found.

## Platform

macOS on Apple Silicon is the only supported target for now.

## Setting up

The repo has a Nix flake whose dev shell has everything you need: the stable Rust
toolchain (with `rust-src` and `rust-analyzer`), [`just`](https://github.com/casey/just),
and [uv](https://docs.astral.sh/uv/) with Python for the git hooks. On entry, the shell runs
`uv sync` to build `.venv/` from `uv.lock` and puts its tools on `PATH`.

```sh
nix develop
```

If you use [direnv](https://direnv.net/), the `.envrc` enters that shell for you whenever
you `cd` into the repo. Approve it once:

```sh
direnv allow
```

[nix-direnv](https://github.com/nix-community/nix-direnv) is optional, but it caches the
shell so entering the directory stays fast. Put any personal settings in `.envrc.local`,
which git ignores.

You don't need Nix. A stable Rust toolchain, `just` (`brew install just`) and a C
compiler (`cc`, from the Xcode command line tools) are enough to build and test. For the
hooks, also install uv (`brew install uv`) and run `uv sync`, then
`source .venv/bin/activate`.

## Git hooks

The repo uses [pre-commit](https://pre-commit.com) to run checks on every commit. The
configuration is in [.pre-commit-config.yaml](.pre-commit-config.yaml). The Nix dev shell
installs the hooks when you enter it, if they are missing. The first commit afterwards
takes a minute while pre-commit builds the hook environments.

To manage the hooks yourself, set `FLAMBE_SKIP_HOOKS=1` (for example in `.envrc.local`)
and use `just install-hooks` and `just uninstall-hooks`. Without Nix, run
`just install-hooks` once.

There are two hooks:

- **On commit**, the hooks check the staged files:
  - the standard [pre-commit-hooks](https://github.com/pre-commit/pre-commit-hooks)
    checks: merge conflict markers, large files, private keys, valid TOML and YAML,
    trailing whitespace and final newlines;
  - `cargo fmt` for Rust;
  - [Prettier](https://prettier.io) for Markdown;
  - [taplo](https://taplo.tamasfe.dev) for TOML, configured in [.taplo.toml](.taplo.toml);
  - [codespell](https://github.com/codespell-project/codespell) for spelling. It fixes
    what it finds. Add any word it gets wrong for this repo to
    [codespell-ignore](codespell-ignore).
- **On the commit message**, a hook checks that it follows
  [Conventional Commits](https://www.conventionalcommits.org): `type(scope): description`,
  for example `feat(tui): adds the thread lanes`. codespell also fixes typos in the
  message. [COMMIT_MESSAGE_TEMPLATE](COMMIT_MESSAGE_TEMPLATE) lists the types. The Nix dev shell
  makes it this clone's commit template (`commit.template` in `.git/config`), so git opens
  your editor with it. It leaves a template you have already set for this clone alone.
  Without Nix, run `git config commit.template COMMIT_MESSAGE_TEMPLATE` once.

The formatters rewrite files in place. When a hook changes something, the commit stops:
look at the changes, stage them and commit again. `just check` runs every hook over the
whole repo, and `just uninstall-hooks` removes them.

## Development commands

The day-to-day commands are in the [justfile](justfile). `just` alone lists them:

| Command            | What it does                                                                                                                                                                                     |
| ------------------ | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `just run`         | Runs the `flambe` binary. Arguments after `run` go to `flambe`; `just run --help` lists its subcommands.                                                                                         |
| `just test`        | Runs every test in the workspace with all features enabled. The acquisition tests compile a small C target and attach to it, so they need `cc`.                                                  |
| `just log`         | Streams Flambé's own logs (subsystem `dev.flambe`) from the macOS unified log. The TUI owns the terminal, so this is where its logging goes. A copy is also written to `~/Library/Logs/flambe/`. |
| `just run-example` | Starts the demo target: two threads calling `flambe_probe_a → b → c` in a loop. It prints its pid.                                                                                               |

Before sending a change, `just test` and `cargo clippy --workspace --all-targets
--all-features` should both pass. Clippy warnings count as failures.
