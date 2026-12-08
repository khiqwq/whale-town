#!/usr/bin/env bash
# Tailscale keepalive with debounced restarts and idempotent `serve` setup.
#
# Old behaviour restarted tailscaled on the first transient status failure and
# re-ran `tailscale serve` on every offline probe.  This version tolerates
# transient failures, only restarts after N consecutive failures, and only
# re-applies serve when 8787 is actually missing.
set -uo pipefail
ROOT="${WHALE_ROOT:-/workspace/whale-town}"
RUNTIME="$ROOT/.runtime"
LOG="$RUNTIME/logs/tailscale-keepalive.log"
STATUS="$RUNTIME/tailscale-status.json"
INTERVAL="${TS_KEEPALIVE_SEC:-30}"
FAILS_BEFORE_RESTART="${TS_FAILS_BEFORE_RESTART:-3}"
UP_COOLDOWN="${TS_UP_COOLDOWN_SEC:-120}"
mkdir -p "$(dirname "$LOG")" "$RUNTIME"

rotate_log() {
  local f="$1" max="${2:-2097152}" size
  [[ -f "$f" ]] || return 0
  size=$(stat -c %s "$f" 2>/dev/null || echo 0)
  if [[ "$size" -gt "$max" ]]; then
    tail -n 1500 "$f" >"$f.tmp" 2>/dev/null && mv -f "$f.tmp" "$f" || rm -f "$f.tmp"
  fi
}

write_status() {
  local online="$1" backend="$2" note="$3"
  printf '{"ts":%s,"online":%s,"backend_state":"%s","note":"%s"}\n' \
    "$(date +%s)" "$online" "$backend" "$note" >"$STATUS.tmp" 2>/dev/null && \
    mv -f "$STATUS.tmp" "$STATUS" 2>/dev/null || true
}

if ! command -v tailscale >/dev/null 2>&1; then
  echo "$(date -Is) tailscale not installed; keepalive idle" >>"$LOG"
  write_status false "absent" "tailscale-not-installed"
  exit 0
fi

SUDO=""
if [[ "$(id -u)" -ne 0 ]] && command -v sudo >/dev/null 2>&1 && sudo -n true 2>/dev/null; then
  SUDO="sudo"
fi

SERVE_CONFIGURED=0
CONSECUTIVE_FAIL=0
LAST_UP=0
trap 'echo "$(date -Is) keepalive stopped" >>"$LOG"; exit 0' TERM INT

restart_daemon() {
  echo "$(date -Is) restarting tailscaled after $CONSECUTIVE_FAIL failures" >>"$LOG"
  $SUDO pkill -9 tailscaled 2>/dev/null || true
  sleep 1
  $SUDO nohup env TS_DEBUG_FIREWALL_MODE=off tailscaled \
    --state=/var/lib/tailscale/tailscaled.state \
    --socket=/var/run/tailscale/tailscaled.sock >>"$LOG" 2>&1 &
  sleep 3
  $SUDO tailscale up --hostname=whale-mingyue --accept-dns=false --accept-routes=false \
    --netfilter-mode=off >>"$LOG" 2>&1 || true
  LAST_UP=$(date +%s)
  SERVE_CONFIGURED=0
  CONSECUTIVE_FAIL=0
}

ensure_serve() {
  if [[ "$SERVE_CONFIGURED" -eq 1 ]]; then
    return 0
  fi
  if ! $SUDO tailscale serve status 2>/dev/null | grep -q '8787'; then
    $SUDO tailscale serve --bg http://127.0.0.1:8787 >>"$LOG" 2>&1 || true
  fi
  SERVE_CONFIGURED=1
}

while true; do
  rotate_log "$LOG"
  if OUT="$(timeout 10 tailscale status --json 2>/dev/null)"; then
    CONSECUTIVE_FAIL=0
    read -r ONLINE BACKEND < <(printf '%s' "$OUT" | python3 -c '
import json, sys
try:
    d = json.load(sys.stdin)
except Exception:
    print("unknown unknown"); raise SystemExit
s = d.get("Self") or {}
print(str(bool(s.get("Online"))).lower(), s.get("BackendState") or "unknown")
' 2>/dev/null) || { ONLINE=unknown; BACKEND=unknown; }
    if [[ "$ONLINE" != "true" ]]; then
      NOW=$(date +%s)
      if (( NOW - LAST_UP >= UP_COOLDOWN )); then
        echo "$(date -Is) offline ($BACKEND); tailscale up" >>"$LOG"
        $SUDO tailscale up --hostname=whale-mingyue --accept-dns=false \
          --accept-routes=false --netfilter-mode=off >>"$LOG" 2>&1 || true
        LAST_UP=$NOW
        SERVE_CONFIGURED=0
      fi
    fi
    ensure_serve
    write_status "$ONLINE" "$BACKEND" "ok"
  else
    CONSECUTIVE_FAIL=$((CONSECUTIVE_FAIL + 1))
    echo "$(date -Is) status failed ($CONSECUTIVE_FAIL/$FAILS_BEFORE_RESTART)" >>"$LOG"
    write_status false "unknown" "status-failed"
    if (( CONSECUTIVE_FAIL >= FAILS_BEFORE_RESTART )); then
      restart_daemon
    fi
  fi
  sleep "$INTERVAL"
done
