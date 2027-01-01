# Checks for utter. GitHub runs all that needs no speech model on every pull request
# (.github/workflows/check.yml); `just check-mac` is for this Mac. Build jobs are capped in
# .cargo/config.toml (8 GB machine).

# List the recipes.
default:
    @just --list

# What GitHub runs on every pull request.
check-ci: fmt-check lint test deny notices-check

# Before a release, or a change to the engine, the worker, the audio or a dependency is merged.
# What only a Mac with the speech model can run.
check-mac: test-model golden

# Everything.
check: check-ci check-mac

# Formatting, without changing files.
fmt-check:
    cargo fmt --all --check

# Format the code.
fmt:
    cargo fmt --all

# Lints, with warnings treated as errors; scripts are syntax-checked.
lint:
    cargo clippy --workspace --all-targets -- -D warnings
    for f in get.sh install.sh scripts/*.sh; do /bin/bash -n "$f" || exit 1; done

# Unit and integration tests (no real model needed).
test:
    cargo test --workspace

# Real-model tests, one at a time (each loads the 731 MB model). See docs/development.md.
test-model: model-memory-free
    cargo test -p utter-engine --features real-engine --test real -- --ignored --nocapture --test-threads=1
    cargo test -p utter --test real_daemon -- --ignored --nocapture --test-threads=1

# Golden accuracy run: every public clip and your recordings, scored against the
# baselines. `--compare` adds the smaller model and hints on. See docs/development.md.
golden *args: model-memory-free
    cargo build -q -p utter --bin utter
    cargo run -q -p utter --example golden -- {{args}}

# Golden run that saves its results as the new baselines (look at them first).
golden-accept: (golden "--accept")

# Add one of your recordings to the private golden folder.
[positional-arguments]
golden-add name recording *rest:
    cargo run -q -p utter --example golden -- add "$@"

# Refuses while the running utter has its model loaded: two at once may not fit in 8 GB.
model-memory-free:
    #!/bin/sh
    health=$(curl -s --max-time 2 --unix-socket "${UTTER_HOME:-$HOME/.utter}/utter.sock" http://utter/v1/health 2>/dev/null)
    code=$?
    if [ "$code" = 28 ]; then
        echo "utter did not answer within 2 s, so it may be loading its model; try again shortly" >&2
        exit 1
    fi
    if printf '%s' "$health" | grep -q '"loaded":true'; then
        echo "utter has its model loaded; run \`utter cancel\` (it unloads it), then try again" >&2
        exit 1
    fi

# Build, sign and install utter.app (in /Applications, or ~/Applications when you cannot
# write there), link the `utter` command to it, and restart a running utter. Needs
# `just signing-setup` once; macOS asks for the signing keychain's password. New users run
# ./install.sh instead, which does all of it.
install:
    scripts/bundle.sh

# Remove utter: login service, permissions, app, command link and ~/.utter (models,
# settings, history, client tokens). Asks first, and again about the signing keychain. The
# same as `utter uninstall`; works when the app is already gone. `--yes` asks nothing.
uninstall *args:
    scripts/uninstall.sh {{args}}

# One-time: create utter's code-signing identity in its own keychain (asks for a new
# password). See docs/development.md.
signing-setup:
    scripts/signing-setup.sh

# Dependency licences, security advisories and sources.
deny:
    cargo deny check

# Write THIRD-PARTY-LICENSES.md (the Rust libraries' licences) from the dependency tree.
notices:
    cargo about generate --frozen --workspace about.hbs -o THIRD-PARTY-LICENSES.md

# Fails when THIRD-PARTY-LICENSES.md is out of date (run `just notices`).
notices-check:
    #!/bin/sh
    tmp=$(mktemp)
    trap 'rm -f "$tmp"' EXIT
    if ! cargo about generate --frozen --workspace about.hbs -o "$tmp"; then
        echo "could not generate the licence list (is cargo-about installed? brew bundle)" >&2
        exit 1
    fi
    if ! cmp -s "$tmp" THIRD-PARTY-LICENSES.md; then
        echo "THIRD-PARTY-LICENSES.md is out of date; run \`just notices\`" >&2
        exit 1
    fi

# Use the repo's git hooks (run once after cloning).
hooks:
    git config core.hooksPath .githooks
