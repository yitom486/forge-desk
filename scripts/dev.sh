#!/usr/bin/env bash
# Launch a local Linux developer hot-reload build of ForgeDesk.
# Watches forge-desk, ../turnforge and ../acp-client, rebuilds in the background,
# and swaps the window cleanly once idle.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
WORKSPACE="$ROOT"
BUILD_ONLY=0
LOCKED=0

for arg in "$@"; do
    case "$arg" in
        --build-only) BUILD_ONLY=1 ;;
        --locked) LOCKED=1 ;;
        -*)
            echo "Unknown option: $arg" >&2
            exit 2
            ;;
        *) WORKSPACE="$arg" ;;
    esac
done

if [ ! -d "$WORKSPACE" ]; then
    echo "Workspace must be a directory: $WORKSPACE" >&2
    exit 1
fi

if pgrep -f "$ROOT/target/debug/forge-desk-dev-[ab]" >/dev/null 2>&1; then
    echo "A developer window is already watching this checkout." >&2
    exit 1
fi

if [ -d "$ROOT/target/ui-test/lib" ]; then
    export LIBRARY_PATH="$ROOT/target/ui-test/lib${LIBRARY_PATH:+:$LIBRARY_PATH}"
fi

EXE="$ROOT/target/debug/forge-desk-dev-a"
mkdir -p "$ROOT/target/debug"

CARGO_ARGS=(rustc)
if [ "$LOCKED" -eq 0 ] && [ -f "$ROOT/../acp-client/Cargo.toml" ]; then
    export FORGEDESK_DEV_PATCH_ACP=1
    CARGO_ARGS+=(--config 'patch.crates-io.acp-client.path="../acp-client"')
else
    unset FORGEDESK_DEV_PATCH_ACP || true
    CARGO_ARGS+=(--locked)
fi

(
    cd "$ROOT"
    cargo "${CARGO_ARGS[@]}" --profile dev-fast --features dev-reload --bin forge-desk -- "--emit=link=$EXE"
)

if [ ! -x "$EXE" ]; then
    echo "Build finished without producing $EXE" >&2
    exit 1
fi

if [ "$BUILD_ONLY" -eq 1 ]; then
    echo "$EXE"
    exit 0
fi

if pgrep -x forge-desk >/dev/null 2>&1; then
    echo "Notice: an installed /usr/bin/forge-desk instance is still running." >&2
    echo "Close the existing ForgeDesk window first (single-instance lock), then re-run:" >&2
    echo "  $0 \"$WORKSPACE\"" >&2
    exit 1
fi

nohup "$EXE" --dev-watch "$WORKSPACE" \
    >"$ROOT/target/debug/forge-desk-dev-stdout.log" 2>&1 &
disown || true
echo "Launched ForgeDesk dev hot-reload (PID $!) watching $ROOT -> $EXE"
echo "Hot-reload build log: $ROOT/target/debug/forge-desk-dev.log"
