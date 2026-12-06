#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
if ! command -v cargo >/dev/null && [[ -x "${HOME}/.cargo/bin/cargo" ]]; then
    export PATH="${HOME}/.cargo/bin:$PATH"
fi
if [[ $# -ne 2 ]]; then
    echo 'Usage: scripts/smoke-agent.sh {codex|claude|gemini|grok|opencode} {handshake|prompt|edit|cancel}' >&2
    exit 2
fi
export OXIDE_LIVE_AGENT="$1" OXIDE_LIVE_ACTION="$2"
if [[ "$2" != handshake && "${OXIDE_LIVE_ALLOW_CHARGES:-}" != yes ]]; then
    echo 'Set OXIDE_LIVE_ALLOW_CHARGES=yes to authorize a real provider prompt.' >&2
    exit 2
fi
cargo test --locked --test live_agents -- --ignored --nocapture
