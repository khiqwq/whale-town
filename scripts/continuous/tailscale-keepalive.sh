#!/usr/bin/env bash
# Durable Tailscale keepalive: status probe, offline re-up with backoff, serve
# ensure, and bounded daemon restart.  Soft-fails; never hot-loops.
set -uo pipefail

ROOT="${WHALE_ROOT:-/workspace/whale-town}"
RUNTIME="$ROOT/.runtime"
LOG="$RUNTIME/logs/tailscale-keepalive.log"
PIDFILE="$RUNTIME/workers/tailscale-keepalive.pid"
TS_LOG="$RUNTIME/logs/tailscaled.log"
mkdir -p "$RUNTIME/logs" "$RUNTIME/workers"

ONCE=0
[[ "${1:-}" == "--once" ]] && ONCE=1

log() { printf '%s %s\n' "$(date -Is)" "$*" >>"$LOG"; }

rotate_log() {
  local size
  size=$(stat -c %s "$LOG" 2>/dev/null || true)
  [[ "$size" =~ ^[0-9]+$ ]] || size=0
  if (( size > 2 * 1024 * 1024 )); then
    # Only swap in a non-empty tail; otherwise keep the original log.
    if tail -c 1048576 "$LOG" >"$LOG.tmp.$$" 2>/dev/null && [[ -s "$LOG.tmp.$$" ]] \
      && mv -f "$LOG.tmp.$$" "$LOG"; then
      :
    else
      rm -f "$LOG.tmp.$$" 2>/dev/null || true
    fi
  fi
}

cleanup() {
  if [[ -f "$PIDFILE" ]] && [[ "$(cat "$PIDFILE" 2>/dev/null || true)" == "$$" ]]; then
    rm -f "$PIDFILE" 2>/dev/null || true
  fi
  log "exiting on signal"
  exit 0
}
trap cleanup TERM INT

if ! command -v tailscale >/dev/null 2>&1; then
  log "tailscale not found; exiting"
  exit 0
fi
if ! command -v python3 >/dev/null 2>&1; then
  log "python3 not found; exiting"
  exit 0
fi

daemon_bin() {
  if command -v tailscaled >/dev/null 2>&1; then
    command -v tailscaled
  elif [[ -x /usr/sbin/tailscaled ]]; then
    echo /usr/sbin/tailscaled
  elif [[ -x /usr/local/sbin/tailscaled ]]; then
    echo /usr/local/sbin/tailscaled
  else
    return 1
  fi
}

# Run privileged commands without an interactive sudo prompt.
run_priv() {
  if [[ "$(id -u)" -eq 0 ]]; then
    "$@"
  elif sudo -n true >/dev/null 2>&1; then
    sudo -n "$@"
  else
    return 1
  fi
}

TS_JSON=""
status_json() {
  local out rc timed_out=0
  out=$(timeout 10 tailscale status --json --peers=false 2>/dev/null); rc=$?
  (( rc == 124 )) && timed_out=1
  if (( rc != 0 )) || [[ -z "$out" ]]; then
    out=$(timeout 10 tailscale status --json 2>/dev/null); rc=$?
    (( rc == 124 )) && timed_out=1
  fi
  if (( rc != 0 )) || [[ -z "$out" ]]; then
    if (( timed_out )); then
      log "tailscale status timed out"
    fi
    TS_JSON=""
    return 1
  fi
  TS_JSON="$out"
  return 0
}

parse_status() {
  # Take a local handle and drop the global immediately so the (potentially
  # large) status JSON is not retained across loop iterations.
  local j="${TS_JSON:-}"
  TS_JSON=""
  printf '%s' "$j" | python3 -c '
import json, sys
try:
    d = json.load(sys.stdin)
except Exception:
    sys.exit(2)
state = str(d.get("BackendState") or "")
self_ = d.get("Self") or {}
online = state == "Running" or bool(self_.get("Online"))
print("online" if online else "offline")
print(state)
' 2>/dev/null
  unset j
}

serve_present() {
  local out
  out=$(timeout 10 tailscale serve status 2>/dev/null) || return 1
  [[ "$out" == *"8787"* ]]
}

ensure_serve() {
  if serve_present; then return 0; fi
  log "serve for 127.0.0.1:8787 missing; enabling"
  if run_priv timeout 20 tailscale serve --bg http://127.0.0.1:8787 >>"$LOG" 2>&1; then
    log "serve enabled"
    return 0
  fi
  log "serve enable failed"
  return 1
}

restart_daemon() {
  local bin
  bin=$(daemon_bin) || { log "tailscaled binary not found; cannot restart"; return 1; }
  if [[ "$(id -u)" -ne 0 ]] && ! sudo -n true >/dev/null 2>&1; then
    log "no passwordless sudo; cannot restart tailscaled"
    return 1
  fi
  log "restarting tailscaled via $bin"
  # Only signal the instance we saw; if it is already gone there is nothing to
  # kill, and a blind pkill could hit a fresh instance started by a supervisor.
  local pids
  pids=$(pgrep -x tailscaled 2>/dev/null || true)
  if [[ -z "$pids" ]]; then
    log "tailscaled not running; starting fresh"
  else
    run_priv pkill -TERM -x tailscaled 2>/dev/null || true
    local i
    for i in $(seq 1 20); do
      pgrep -x tailscaled >/dev/null 2>&1 || break
      sleep 0.5
    done
    if pgrep -x tailscaled >/dev/null 2>&1; then
      log "tailscaled still alive after TERM; sending KILL"
      run_priv pkill -KILL -x tailscaled 2>/dev/null || true
      sleep 1
    fi
  fi
  run_priv mkdir -p /var/run/tailscale /var/lib/tailscale 2>/dev/null || true
  if [[ "$(id -u)" -eq 0 ]]; then
    nohup env TS_DEBUG_FIREWALL_MODE=off "$bin" \
      --state=/var/lib/tailscale/tailscaled.state \
      --socket=/var/run/tailscale/tailscaled.sock >>"$TS_LOG" 2>&1 &
  else
    sudo -n env TS_DEBUG_FIREWALL_MODE=off "$bin" \
      --state=/var/lib/tailscale/tailscaled.state \
      --socket=/var/run/tailscale/tailscaled.sock >>"$TS_LOG" 2>&1 &
  fi
  sleep 3
  return 0
}

if (( ONCE )); then
  rotate_log
  if ! status_json; then
    log "once: status failed"
    echo "tailscale-keepalive: status failed" >&2
    exit 1
  fi
  parsed=$(parse_status) || parsed=""
  online=$(printf '%s\n' "$parsed" | sed -n '1p')
  state=$(printf '%s\n' "$parsed" | sed -n '2p')
  if [[ -z "$online" ]]; then
    log "once: status parse failed"
    echo "tailscale-keepalive: status parse failed" >&2
    exit 1
  fi
  log "once: online=$online backend=$state (read-only)"
  if [[ "$online" == "online" ]]; then
    if serve_present; then
      log "once: serve present"
    else
      log "once: serve missing (not modifying)"
    fi
  fi
  echo "tailscale-keepalive: online=$online backend=$state"
  exit 0
fi

printf '%s\n' "$$" >"$PIDFILE"

fail_count=0
fail_since=0
restart_next=0
up_next=0
up_backoff=30
last_serve_check=0

while true; do
  rotate_log
  now=$(date +%s)
  parsed=""
  if status_json && parsed=$(parse_status) && [[ -n "$parsed" ]]; then
    online=$(printf '%s\n' "$parsed" | sed -n '1p')
    state=$(printf '%s\n' "$parsed" | sed -n '2p')
  else
    online=""
    state=""
  fi

  if [[ "$online" == "online" ]]; then
    if (( fail_count > 0 )); then
      log "status recovered after $fail_count consecutive failures"
    fi
    fail_count=0
    fail_since=0
    restart_next=0
    up_backoff=30
    up_next=0
    if (( now - last_serve_check >= 300 )); then
      ensure_serve
      last_serve_check=$now
    fi
  elif [[ "$online" == "offline" ]]; then
    fail_count=0
    fail_since=0
    if (( now >= up_next )); then
      log "offline (backend=$state); tailscale up (backoff ${up_backoff}s)"
      if run_priv timeout 60 tailscale up --hostname=whale-mingyue \
        --accept-dns=false --accept-routes=false --netfilter-mode=off >>"$LOG" 2>&1; then
        log "tailscale up ok"
        up_backoff=30
        up_next=0
        ensure_serve
        last_serve_check=$now
      else
        up_next=$(( now + up_backoff ))
        log "tailscale up failed; next attempt in ${up_backoff}s"
        up_backoff=$(( up_backoff * 2 ))
        if (( up_backoff > 300 )); then up_backoff=300; fi
      fi
    fi
  else
    if (( fail_count == 0 )); then fail_since=$now; fi
    fail_count=$(( fail_count + 1 ))
    log "status failed (${fail_count}/5, ${now}-${fail_since}s)"
    if (( fail_count >= 5 && now - fail_since >= 300 && now >= restart_next )); then
      restart_daemon || true
      restart_next=$(( now + 300 ))
      fail_count=0
      fail_since=0
      up_next=0
      up_backoff=30
    fi
  fi

  sleep 30
done
