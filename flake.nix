{
  description = "Flambé — an interactive profiling workbench for macOS";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixpkgs-unstable";
    rust-overlay = {
      url = "github:oxalica/rust-overlay";
      inputs.nixpkgs.follows = "nixpkgs";
    };
  };

  outputs =
    { nixpkgs, rust-overlay, ... }:
    let
      # NOTE: macOS on Apple Silicon is the only supported target (see CLAUDE.md).
      systems = [ "aarch64-darwin" ];
      forAllSystems =
        f:
        nixpkgs.lib.genAttrs systems (
          system:
          f (
            import nixpkgs {
              inherit system;
              overlays = [ rust-overlay.overlays.default ];
            }
          )
        );
    in
    {
      devShells = forAllSystems (pkgs: {
        default = pkgs.mkShell {
          packages = [
            # Latest stable toolchain; `nix flake update` moves it forward.
            (pkgs.rust-bin.stable.latest.default.override {
              extensions = [
                "rust-src"
                "rust-analyzer"
              ];
            })
            # Runs the development commands in the justfile.
            pkgs.just
            # Runs the git hooks in .pre-commit-config.yaml. NOTE: built without its
            # tests, which need a toolchain for every hook language. The binary cache
            # often lacks pre-commit on aarch64-darwin, and building it as packaged
            # builds .NET from source.
            (pkgs.pre-commit.overridePythonAttrs {
              doCheck = false;
              # NOTE: pytest runs in a phase of its own, which doCheck doesn't skip.
              dontUsePytestCheck = true;
              # NOTE: only points the tests at .NET.
              env = { };
            })
          ];

          env = {
            # NOTE: the cc crate (flambe-walk's build script) passes
            # --target=arm64-apple-macosx, which is this shell's own target spelt
            # Rust's way, and Nix's clang wrapper warns on every build that it
            # differs from arm64-apple-darwin.
            NIX_CC_WRAPPER_SUPPRESS_TARGET_WARNING = "1";
          };

          shellHook = ''
            # Use the repo's commit message template. NOTE: only when none is set
            # for this clone, so a personal template set with `git config --local` wins.
            git config --local --get commit.template >/dev/null \
              || git config --local commit.template COMMIT_MESSAGE_TEMPLATE

            # Install the git hooks if they are missing, so a clone is checked from its
            # first commit. NOTE: the hook environments are built on first use, not here,
            # to keep entering the shell fast. Set FLAMBE_SKIP_HOOKS=1 (in .envrc.local,
            # say) to manage the hooks yourself with `just install-hooks`.
            if [ -z "''${FLAMBE_SKIP_HOOKS:-}" ]; then
              for hook in pre-commit commit-msg; do
                [ -f "$(git rev-parse --git-path hooks/$hook)" ] \
                  || pre-commit install --hook-type "$hook" >/dev/null
              done
            fi

            # Greet a person entering the shell with the logo. NOTE: only for a person:
            # `nix develop` gives them an interactive shell, and direnv (.envrc) loads
            # the shell from a non-interactive one with its stderr on their terminal.
            # A script (`nix develop -c`, direnv with stderr off a terminal, as in an
            # editor's direnv extension or CI) gets neither, and no logo. It goes to
            # stderr because direnv keeps stdout.
            if [[ $- == *i* ]] || { [ -n "''${DIRENV_IN_ENVRC:-}" ] && [ -t 2 ]; }; then
              { echo; cat ${./crates/flambe-tui/logo}; echo; } >&2
            fi
          '';
        };
      });

      formatter = forAllSystems (pkgs: pkgs.nixfmt-rfc-style);
    };
}
