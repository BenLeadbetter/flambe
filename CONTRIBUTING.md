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
toolchain (with `rust-src` and `rust-analyzer`) and [`just`](https://github.com/casey/just).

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
compiler (`cc`, from the Xcode command line tools) are enough.

## Development commands

The day-to-day commands are in the [justfile](justfile). `just` alone lists them:

| Command | What it does |
| --- | --- |
| `just run` | Runs the `flambe` binary. Arguments after `run` go to `flambe`; `just run --help` lists its subcommands. |
| `just test` | Runs every test in the workspace with all features enabled. The acquisition tests compile a small C target and attach to it, so they need `cc`. |
| `just log` | Streams Flambé's own logs (subsystem `dev.flambe`) from the macOS unified log. The TUI owns the terminal, so this is where its logging goes. A copy is also written to `~/Library/Logs/flambe/`. |
| `just run-example` | Starts the demo target: two threads calling `flambe_probe_a → b → c` in a loop. It prints its pid. |

Before sending a change, `just test` and `cargo clippy --workspace --all-targets
--all-features` should both pass. Clippy warnings count as failures.
