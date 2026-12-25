#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."

# Match the ACP version pinned by TurnForge without a sibling checkout.
cargo install --locked acp-client --version '=0.1.4' --debug --force \
    --root target/test-peer --target-dir target/test-peer/build \
    --features test-agent,codex --bin codex-test-server --bin acp-test-agent
