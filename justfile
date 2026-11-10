# Development entry points. `just` with no arguments lists them.

default:
    @just --list

# Run the flambe binary; `just run --help` lists its subcommands
run *args:
    cargo run -p flambe -- {{args}}

# Run every test in the workspace, with all features enabled
test:
    cargo test --workspace --all-features

# Stream Flambé's own logs from the macOS unified log
log:
    log stream --level debug --predicate 'subsystem == "dev.flambe"'

# Start the demo target, a process to attach to; it prints its pid
run-example:
    cargo run -p flambe --example demo-target
