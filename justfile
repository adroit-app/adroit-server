# Run `nix develop` (or use direnv) first so every tool is on PATH.

set shell := ["bash", "-euo", "pipefail", "-c"]

# List the recipes.
default:
    @just --list

# Format every source.
fmt:
    cargo fmt --all
    nix fmt flake.nix

# Check formatting without changing files.
fmt-check:
    cargo fmt --all --check

# Lint with every warning as an error.
lint:
    cargo clippy --workspace --all-targets --locked -- -D warnings

# Run the tests, apart from the Adroit session they may be run in: its
# variables are unset and its state folders replaced by empty ones.
test:
    #!/usr/bin/env bash
    set -euo pipefail
    for task_variable in "${!ADROIT_@}"; do
        # The Neovim the tests are asked to run in.
        [[ $task_variable == ADROIT_NVIM ]] && continue
        # Whether the tests may listen on the local network.
        [[ $task_variable == ADROIT_TEST_LAN ]] && continue
        unset "$task_variable"
    done
    unset CODEX_THREAD_ID
    task_root=$(mktemp -d "${TMPDIR:-/tmp}/adroit-tests.XXXXXX")
    trap 'rm -rf "$task_root"' EXIT
    XDG_STATE_HOME="$task_root/state" XDG_CONFIG_HOME="$task_root/config" XDG_DATA_HOME="$task_root/data" cargo test --workspace --locked

# Everything CI runs, on every OS.
ci: fmt-check lint test
