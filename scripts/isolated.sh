#!/usr/bin/env bash
# Run development checks with no route to the user's running Muster instance.
# Usage: scripts/isolated.sh cargo test --workspace
# Every child, including a helper launched by a test, inherits these boundaries.
set -euo pipefail
cd "$(dirname "$0")/.."
if [[ $# -eq 0 ]]; then
  echo 'usage: scripts/isolated.sh <command> [args...]' >&2
  exit 2
fi
test_root="$(mktemp -d -t muster-isolated.XXXXXXXX)"
chmod 700 "$test_root"
export MUSTER_RUNTIME_DIR="$test_root/run"
export MUSTER_DATA_DIR="$test_root/data"
# Port 0 requests a fresh OS-assigned port for direct daemon invocations.
# Suites using a fixed test port must override it explicitly in their child env.
export MUSTER_PORT=0
# General tests never create units in the user's manager. Isolation-specific smoke tests opt in.
export MUSTER_ISOLATION="${MUSTER_ISOLATION:-off}"
export CARGO_TARGET_DIR="$PWD/target"
mkdir -m 700 "$MUSTER_RUNTIME_DIR" "$MUSTER_DATA_DIR"
# Never the owner's real credentials (an OpenRouter key, the same key in OpenRouter's Claude Code
# setup, any other Claude credential), nor settings inherited from an OpenRouter session.
unset OPENROUTER_API_KEY MUSTER_PROVIDER ANTHROPIC_AUTH_TOKEN ANTHROPIC_API_KEY ANTHROPIC_BASE_URL CLAUDE_CODE_OAUTH_TOKEN
unset MUSTER_PANEL_PORT
unset MUSTER_CODEX_GUARDS MUSTER_ANTIGRAVITY_GUARDS MUSTER_CODEX_GUARDS_REQUIRED
unset MUSTER_URL MUSTER_TOKEN MUSTER_BIN MUSTER_SESSION_ID MUSTER_PARENT_SESSION_ID MUSTER_CHANNEL_ID MUSTER_RUN MUSTER_HOOK_DB MUSTER_WEB_DIR
# A test daemon never reads the owner's guard log (src/blocked.rs), nor keeps their waiting time.
export MUSTER_CARD_GUARD_LOG=off
unset MUSTER_WATCHDOG_BOUNCE_SECS
# Nor does it ask GitHub about their repositories (src/unlisted.rs).
export MUSTER_PR_SWEEP_SECS=off
unset MUSTER_PR_UNLISTED_SECS
# Phone alerts never leave a test daemon for the owner's ntfy or extra push hosts.
unset MUSTER_NTFY_URL MUSTER_PUSH_HOSTS MUSTER_PUSH_SUBJECT
# Keep failed test artifacts for diagnosis. This wrapper deliberately never kills
# a PID read from a discovery file: integration fixtures own their child handles.
echo "Isolated test files: $test_root" >&2
"$@"
