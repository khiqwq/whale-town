#!/usr/bin/env bash
# Idempotent Tailscale keepalive + `tailscale serve` reconciler.
# Replaces the old "pkill -9 tailscaled every 30s" loop: it only acts when the
# backend is actually down/offline or the serve mapping is missing.
set -euo pipefail
ROOT="${WHALE_ROOT:-/workspace/whale-town}"
RUNTIME="$ROOT/.runtime"
LOG="$RUNTIME/logs/tailscale-keepalive.log"
HOST="${TS_HOSTNAME:-whale-mingyue}"
SLEEP_SEC="${TS_KEEPALIVE_SEC:-30}"
mkdir -p "$(dirname "$LOG")" "$RUNTIME/workers"
exec 6>"$RUNTIME/workers/tailscale-keepalive.lock"
if ! flock -n 6; then
  echo "$(date -Is) another tailscale keepalive holds the lock; exiting" >>"$LOG"
  exit 0
fi

rotate_log() {
  local size
  size=$(stat -c%s "$LOG" 2>/dev/null || echo 0)
  if [[ "$size" -gt 2097152 ]]; then
    mv -f "$LOG" "$LOG.1" 2>/dev/null || true
  fi
}

ts_sudo() { timeout 30 sudo -n tailscale "$@" 2>>"$LOG"; }

ensure_serve() {
  if ! timeout 10 tailscale serve status 2>/dev/null | grep -q '127.0.0.1:8787'; then
    echo "$(date -Is) serve mapping missing; restoring 127.0.0.1:8787" >>"$LOG"
    ts_sudo serve --bg http://127.0.0.1:8787 || true
  fi
}

fail=0
while true; do
  if [[ "$(TZ=Asia/Tokyo date +%Y%m%d)" -ge 20261214 ]]; then
    echo "$(date -Is) deadline; tailscale keepalive exit" >>"$LOG"
    exit 0
  fi
  rotate_log

  json=$(timeout 15 tailscale status --json 2>/dev/null || true)
  if [[ -z "$json" ]]; then
    fail=$((fail + 1))
    echo "$(date -Is) status failed ($fail/3)" >>"$LOG"
    if (( fail >= 3 )); then
      if ! pgrep -x tailscaled >/dev/null 2>&1; then
        echo "$(date -Is) tailscaled absent; starting" >>"$LOG"
        nohup sudo -n env TS_DEBUG_FIREWALL_MODE=off tailscaled \
          --state=/var/lib/tailscale/tailscaled.state \
          --socket=/var/run/tailscale/tailscaled.sock >>"$RUNTIME/logs/tailscaled.log" 2>&1 &
        sleep 3
      fi
      ts_sudo up --hostname="$HOST" --accept-dns=false --accept-routes=false --netfilter-mode=off || true
      fail=0
    fi
  else
    fail=0
    state=$(python3 -c 'import json,sys;print(json.load(sys.stdin).get("BackendState",""))' <<<"$json" 2>/dev/null || true)
    online=$(python3 -c 'import json,sys;print(json.load(sys.stdin).get("Self",{}).get("Online"))' <<<"$json" 2>/dev/null || true)
    if [[ "$state" != "Running" || "$online" != "True" ]]; then
      echo "$(date -Is) backend=$state online=$online; up again" >>"$LOG"
      ts_sudo up --hostname="$HOST" --accept-dns=false --accept-routes=false --netfilter-mode=off || true
    fi
    ensure_serve
  fi
  sleep "$SLEEP_SEC"
done
