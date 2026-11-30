# Contributing to Flambé

Flambé is in **early proof-of-concept development**. The acquisition layer and the TUI
work against live processes, but the designs and APIs change a lot. Expect things to
move under you, and open an issue before starting anything large.

Where to start:

- [docs/design.md](docs/design.md) is the design: what Flambé is and is not, the
  architecture, and the design questions already settled.
- The rest of `docs/` records what each finished milestone measured and found.
- [GitHub issues](https://github.com/BenLeadbetter/flambe/issues) and the
  [Flambé Roadmap](https://github.com/users/BenLeadbetter/projects/1) project are the
  source of truth for what is planned and what is open. Nothing in the repo tracks it.

## Issues and the roadmap

Every bug, feature, investigation and open design question is a GitHub issue, and every
issue is on the roadmap project.

| Label         | What it is for                                                      |
| ------------- | ------------------------------------------------------------------- |
| `bug`         | Something that is broken, confirmed by a reproduction               |
| `enhancement` | A feature, or a change to one                                       |
| `spike`       | A timeboxed investigation that ends in a write-up under `docs/`     |
| `question`    | An open design question; its answer is recorded in `docs/design.md` |
| `chore`       | Housekeeping with no change in behaviour                            |

The GitHub milestones (`M3 — App and TUI`, `M4 — Close the loop`, `Launch mode`,
`M5 — Sharpening`) say which stage of the design an issue belongs to;
[docs/design.md](docs/design.md) §6 says what each stage is. An issue with no milestone
is a deferred idea or a chore.

- Search open and closed issues before filing, and comment on an existing one rather
  than opening a second.
- Check which milestone a change belongs to before working on it, and open an issue
  before starting anything large.
- Flambé instruments a small chosen subset of functions. A request that amounts to
  "instrument everything and aggregate" is off-thesis; see the design before filing it.
- Reference the issue from the commit or pull request (`Fixes #12`) so that merging
  closes it.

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

## Coding guidelines

These are the rules for Flambé's own code, on top of `cargo fmt` and clippy.

### Alias `flambe_*` crates

Import a `flambe_*` crate under a module-level alias, its name without the `flambe_`
prefix, and name its items through the alias. The prefix says nothing inside this
workspace, so it is noise on every path.

```rust
use flambe_acquisition as acquisition;
use flambe_flat as flat;

fn threads(capture: &acquisition::Capture) -> flat::FlatSet<acquisition::ThreadId> {
    // ...
}
```

not

```rust
fn threads(capture: &flambe_acquisition::Capture) -> flambe_flat::FlatSet<flambe_acquisition::ThreadId> {
    // ...
}
```

### Prefer flat maps and sets

Use `flambe_flat::FlatMap` and `flambe_flat::FlatSet` instead of `std`'s `HashMap`,
`HashSet`, `BTreeMap` and `BTreeSet`. They keep their items in one sorted `Vec`, which
beats a hash table or a B-tree until a map holds many tens of thousands of items. The
[crate docs](crates/flambe-flat/src/lib.rs) say when a `std` map has earned its place: a
large map inserted into one item at a time, in no particular order. Say so in a `NOTE:`
where you use one. Two exceptions:

- When the keys are dense small indices, such as ids from a counter, index a plain `Vec`.
- Keep the persistent `rpds` maps where a value must clone cheaply, as a capture must.

## Development commands

The day-to-day commands are in the [justfile](justfile). `just` alone lists them:

| Command            | What it does                                                                                                                                                                                                                                                                                    |
| ------------------ | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `just run`         | Runs the `flambe` binary. Arguments after `run` go to `flambe`; `just run --help` lists its subcommands.                                                                                                                                                                                        |
| `just test`        | Runs every test in the workspace with all features enabled. Arguments go to `cargo test`: `just test --lib` runs only the unit tests, `--doc` only the doctests, and `--tests` everything but the doctests. The acquisition tests compile a small C target and attach to it, so they need `cc`. |
| `just log`         | Streams Flambé's own logs (subsystem `dev.flambe`) from the macOS unified log. The TUI owns the terminal, so this is where its logging goes. A copy is also written to `~/Library/Logs/flambe/`.                                                                                                |
| `just run-example` | Starts the demo target: two threads calling `flambe_probe_a → b → c` in a loop. It prints its pid.                                                                                                                                                                                              |

Before sending a change, `just test` and `cargo clippy --workspace --all-targets
--all-features` should both pass. Clippy warnings count as failures.
