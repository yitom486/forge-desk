#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."

# Pin the protocol fixtures independently of ForgeDesk's production dependencies.
# Bump only when both peers pass the desktop integration suite.
cargo install --locked --version '=0.1.0' --debug --force \
    --root target/test-peer --target-dir target/test-peer/build \
    --features test-agent,codex --bin codex-test-server --bin acp-test-agent acp-client
