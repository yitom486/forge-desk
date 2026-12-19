#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."

# Use the same public revision for both the adapter and the protocol fixture.
package=$(cargo pkgid --locked acp-client)
repo=https://github.com/yitom486/acp-client-rs
rev=${package#git+"$repo"?rev=}
rev=${rev%%#*}
if [[ ! "$rev" =~ ^[a-f0-9]{40}$ ]]; then
    echo "Expected a pinned acp-client-rs Git revision in Cargo.lock" >&2
    exit 1
fi
cargo install --locked --git "$repo" --rev "$rev" --debug --force \
    --root target/test-peer --target-dir target/test-peer/build \
    --features test-agent,codex --bin codex-test-server acp-client
