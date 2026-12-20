#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."

# Exercise the same checkout used by TurnForge.
cargo install --locked --path ../acp-client-rs --debug --force \
    --root target/test-peer --target-dir target/test-peer/build \
    --features test-agent,codex --bin codex-test-server --bin acp-test-agent
