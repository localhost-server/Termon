#!/usr/bin/env bash
# Launch an isolated DTermon debug/testing instance side-by-side with your active Termon.
# Uses completely separate IPC sockets, SQLite DB, config.toml, logs, and window title
# so testing new features never disrupts your running Termon sessions.
set -euo pipefail

SCRIPT_PATH="$(readlink -f "${BASH_SOURCE[0]}")"
ROOT_DIR="$(cd "$(dirname "$SCRIPT_PATH")/.." && pwd)"
RUNTIME_DIR="${XDG_RUNTIME_DIR:-/tmp/dtermon-${UID}}"
mkdir -p "$RUNTIME_DIR" "$HOME/.local/share/dtermon" "$HOME/.config/dtermon"

TERMON_BIN=""
if [[ -x "$ROOT_DIR/target/release/termon" && -x "$ROOT_DIR/target/release/termond" ]]; then
  TERMON_BIN="$ROOT_DIR/target/release/termon"
elif [[ -x "$ROOT_DIR/target/debug/termon" && -x "$ROOT_DIR/target/debug/termond" ]]; then
  TERMON_BIN="$ROOT_DIR/target/debug/termon"
else
  echo "DTermon binaries not found in target/release or target/debug." >&2
  echo "Build first: npm run build && cargo build --release --bin termond && cargo build --release --manifest-path src-tauri/Cargo.toml --bin termon --features custom-protocol" >&2
  exit 1
fi

export TERMON_APP_NAME="DTermon"
export TERMON_IPC_ENDPOINT="${RUNTIME_DIR}/dtermon.sock"
export TERMON_UI_IPC_ENDPOINT="${RUNTIME_DIR}/dtermon-ui.sock"
export TERMON_DB_PATH="$HOME/.local/share/dtermon/dtermon.db"
export TERMON_CONFIG_PATH="$HOME/.config/dtermon/config.toml"

exec "$TERMON_BIN" "$@"
