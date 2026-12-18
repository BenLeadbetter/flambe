# Development entry points. `just` with no arguments lists them.

default:
    @just --list

# Build every crate in the workspace; narrow it with cargo's flags, e.g. `just build --release` or `-p flambe-acquisition`
build *args:
    cargo build {{args}}

# Run the flambe binary; `just run --help` lists its subcommands
run *args:
    cargo run -p flambe -- {{args}}

# Run flambe headless, driven over a Unix socket (docs/remote-control.md); e.g. `just serve --attach <pid> --socket /tmp/f.sock`
serve *args:
    cargo run -p flambe -- serve {{args}}

# Run every test in the workspace, with all features enabled; narrow it with cargo's flags, e.g. `just test --lib`, `--doc` or
# `--tests` (all but doctests)
test *args:
    cargo test --workspace --all-features {{args}}

# Run the host-side benchmarks; e.g. `just bench -- --save-baseline main`, then `-- --baseline main` to compare
bench *args:
    cargo bench -p flambe-acquisition --bench host {{args}}

# Run the UI components' benchmarks; e.g. `just bench-tui -- timeline`, or `-- --save-baseline main` then `-- --baseline main`
bench-tui *args:
    cargo bench -p flambe-tui --bench components {{args}}

# Stream Flambé's own logs from the macOS unified log
log:
    log stream --level debug --predicate 'subsystem == "dev.flambe"'

# Start the demo target, a process to attach to; it prints its pid. `--sleeper` adds a thread that blocks
run-example *args:
    cargo run -p flambe --example demo-target -- {{args}}

# Preview a release without publishing: the version bumps release-plz would write (left in the working tree), then a packaging check of every crate. Needs release-plz installed
release-dry-run:
    release-plz update
    cargo publish --workspace --dry-run --allow-dirty

# Preview the changelog of the changes not yet released (cliff.toml); set GITHUB_TOKEN to resolve GitHub usernames and new contributors
changelog:
    git cliff --unreleased

# Install the git hooks (see CONTRIBUTING.md)
install-hooks:
    pre-commit install --install-hooks
    pre-commit install --install-hooks -t commit-msg

# Remove the git hooks
uninstall-hooks:
    pre-commit uninstall
    pre-commit uninstall -t commit-msg

# Run every git hook against every file
check:
    pre-commit run --all-files
