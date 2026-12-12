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
    if tail -c 1048576 "$LOG" >"$LOG.tmp.$$" 2>/dev/null; then
      mv -f "$LOG.tmp.$$" "$LOG"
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
  local out rc
  out=$(timeout 10 tailscale status --json --peers=false 2>/dev/null); rc=$?
  if (( rc != 0 )) || [[ -z "$out" ]]; then
    out=$(timeout 10 tailscale status --json 2>/dev/null); rc=$?
  fi
  if (( rc != 0 )) || [[ -z "$out" ]]; then
    # Right after (re)start the daemon may not be ready yet: one short retry
    # avoids a false "status failed" that could trigger a needless restart.
    sleep 1
    out=$(timeout 10 tailscale status --json 2>/dev/null); rc=$?
  fi
  if (( rc != 0 )) || [[ -z "$out" ]]; then
    return 1
  fi
  TS_JSON="$out"
  return 0
}

parse_status() {
  printf '%s' "$TS_JSON" | python3 -c '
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
}

serve_status_json() {
  timeout 10 tailscale serve status --json 2>/dev/null
}

# `tailscale serve status --json` is a CLI call that the daemon answers from its
# own state; `ensure_serve` and the --once path each used to shell it out twice
# per poll (once for mingyue, once for dsh).  Cache one copy per invocation.
SERVE_JSON=
SERVE_JSON_LOADED=0
load_serve_json() {
  if (( SERVE_JSON_LOADED == 0 )); then
    SERVE_JSON=$(serve_status_json) || SERVE_JSON=
    SERVE_JSON_LOADED=1
  fi
  [[ -n "$SERVE_JSON" ]]
}

# mingyue: HTTPS 443 + HTTP 80 on the MagicDNS name -> 127.0.0.1:8787
mingyue_serve_present() {
  local out
  out=$(load_serve_json && printf '%s' "$SERVE_JSON") || return 1
  printf '%s' "$out" | python3 -c '
import json, sys
try:
    d = json.load(sys.stdin)
except Exception:
    sys.exit(1)
web = d.get("Web") or {}
for key, cfg in web.items():
    if key.endswith(":443") or key.endswith(":80"):
        for path, h in ((cfg or {}).get("Handlers") or {}).items():
            if path == "/" and "8787" in str((h or {}).get("Proxy", "")):
                sys.exit(0)
sys.exit(1)
' 2>/dev/null
}

# dsh web: raw TCP forward on 8788 -> 127.0.0.1:8788.  TCP (not HTTP) mode so
# both http://100.x:8788 and http://<magicdns>:8788 reach dsh unchanged; the
# HTTP-mode proxy answered 404 when the Host header was the bare IP.
dsh_serve_present() {
  local out
  out=$(load_serve_json && printf '%s' "$SERVE_JSON") || return 1
  printf '%s' "$out" | python3 -c '
import json, sys
try:
    d = json.load(sys.stdin)
except Exception:
    sys.exit(1)
tcp = (d.get("TCP") or {}).get("8788") or {}
sys.exit(0 if str(tcp.get("TCPForward", "")).endswith(":8788") else 1)
' 2>/dev/null
}

ensure_serve() {
  local mg=missing dsh=missing
  mingyue_serve_present && mg=present
  dsh_serve_present && dsh=present
  log "ensure_serve: mingyue 127.0.0.1:8787=$mg, dsh tcp 8788=$dsh"
  if [[ "$mg" == "missing" ]]; then
    log "serve for 127.0.0.1:8787 (mingyue) missing; enabling"
    if run_priv timeout 20 tailscale serve --bg --https=443 http://127.0.0.1:8787 >>"$LOG" 2>&1; then
      log "mingyue https serve enabled"
    else
      log "mingyue https serve enable failed"
    fi
    if run_priv timeout 20 tailscale serve --bg --http=80 http://127.0.0.1:8787 >>"$LOG" 2>&1; then
      log "mingyue http serve enabled"
    else
      log "mingyue http serve enable failed"
    fi
  fi
  if [[ "$dsh" == "missing" ]]; then
    log "tcp serve 8788 -> 127.0.0.1:8788 (dsh web) missing; enabling"
    if run_priv timeout 20 tailscale serve --bg --tcp=8788 tcp://127.0.0.1:8788 >>"$LOG" 2>&1; then
      log "dsh web tcp serve enabled"
    else
      log "dsh web tcp serve enable failed"
    fi
  fi
  return 0
}

daemon_alive() {
  pgrep -x tailscaled >/dev/null 2>&1 && [[ -S /var/run/tailscale/tailscaled.sock ]]
}

restart_daemon() {
  local bin
  # The loop decides to restart from `tailscale status`, which can fail while
  # tailscaled is perfectly alive (hung CLI call, transient socket error).  Only
  # kill/relaunch when the daemon is actually gone; otherwise return the costless
  # no-op so callers still apply their backoff.
  if daemon_alive; then
    log "tailscaled still alive (pid + socket); skipping restart"
    return 0
  fi
  bin=$(daemon_bin) || { log "tailscaled binary not found; cannot restart"; return 1; }
  if [[ "$(id -u)" -ne 0 ]] && ! sudo -n true >/dev/null 2>&1; then
    log "no passwordless sudo; cannot restart tailscaled"
    return 1
  fi
  log "restarting tailscaled via $bin"
  run_priv pkill -TERM -x tailscaled 2>/dev/null || true
  sleep 2
  run_priv pkill -KILL -x tailscaled 2>/dev/null || true
  run_priv mkdir -p /var/run/tailscale /var/lib/tailscale 2>/dev/null || true
  # setsid: the daemon gets its own session, so a SIGTERM delivered to this
  # keepalive (e.g. supervisor/stop-all restart) cannot take tailscaled down
  # with it, and the launch happens right after the kill (no 3s window).
  if [[ "$(id -u)" -eq 0 ]]; then
    setsid env TS_DEBUG_FIREWALL_MODE=off "$bin" \
      --state=/var/lib/tailscale/tailscaled.state \
      --socket=/var/run/tailscale/tailscaled.sock </dev/null >>"$TS_LOG" 2>&1 &
  else
    sudo -n setsid env TS_DEBUG_FIREWALL_MODE=off "$bin" \
      --state=/var/lib/tailscale/tailscaled.state \
      --socket=/var/run/tailscale/tailscaled.sock </dev/null >>"$TS_LOG" 2>&1 &
  fi
  sleep 3
  if daemon_alive; then
    log "tailscaled is up"
  else
    log "tailscaled did not come up after restart"
  fi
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
    if mingyue_serve_present && dsh_serve_present; then
      log "once: serve present"
    else
      log "once: serve missing (not modifying)"
    fi
  fi
  echo "tailscale-keepalive: online=$online backend=$state"
  exit 0
fi

# Single instance.  The loop runs detached (supervisor `nohup ... 8>&- 9>&- &`,
# or start-all's nohup), so a second launch does NOT inherit a lock description
# and a plain `flock -n` would genuinely contend -- and hold the right answer.
# start-all also writes this pidfile *before* the loop reaches this line, so the
# check must come before that write.
exec 9>"$RUNTIME/workers/tailscale-keepalive.lock"
if ! flock -n 9; then
  log "another tailscale-keepalive loop holds the lock; exiting"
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
    log "status failed (${fail_count}/5, $(( now - fail_since ))s)"
    # Daemon gone (no process / no socket): restart right away instead of
    # waiting out the 5-failure / 300s window.
    if ! daemon_alive && (( now >= restart_next )); then
      log "tailscaled not running; restarting now"
      restart_daemon || true
      restart_next=$(( now + 60 ))
      fail_count=0
      fail_since=0
    elif (( fail_count >= 5 && now - fail_since >= 300 && now >= restart_next )); then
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
