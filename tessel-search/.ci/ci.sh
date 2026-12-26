#!/usr/bin/env bash
# What the CI runs for tessel-search: the format check, clippy with warnings as errors on the
# library alone (as Tessel's addon builds it) and with the CLI, then the tests.
set -euo pipefail
cd "$(dirname "$0")/.."
cargo fmt --check
cargo clippy --no-default-features --all-targets -- -D warnings
cargo clippy --all-targets -- -D warnings
cargo test
