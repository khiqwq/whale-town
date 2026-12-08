#!/usr/bin/env bash
# Durable dsh browser UI (remote command entry over Tailscale).
#
# Keeps `dsh --profile web` (CodeFlow overlay from the whale profile) listening
# on 127.0.0.1:8788.  Tailscale exposes it on the tailnet via a TCP forward
# (tailscale serve --tcp=8788 -> 127.0.0.1:8788), maintained by
# tailscale-keepalive.sh, so both
#   http://whale-mingyue.tail421311.ts.net:8788/?token=...
#   http://100.110.31.56:8788/?token=...
# reach it.  The supervisor restarts this loop if it exits.
#
# The launch token printed by dsh web changes on every process start, so the
# current token URLs are written (mode 600) to $RUNTIME/dsh-web.url.
set -uo pipefail

ROOT="${WHALE_ROOT:-/workspace/whale-town}"
RUNTIME="$ROOT/.runtime"
LOG="$RUNTIME/logs/dsh-web.log"
PIDFILE="$RUNTIME/workers/dsh-web.pid"
CHILDFILE="$RUNTIME/workers/dsh-web-child.pid"
URLFILE="$RUNTIME/dsh-web.url"
PATCH="${DSH_WEB_PATCH:-$HOME/.dsh/profiles/whale/cordis.patch.yml}"
PORT="${DSH_WEB_PORT:-8788}"
TS_HOST="${DSH_WEB_TS_HOST:-whale-mingyue.tail421311.ts.net}"
mkdir -p "$RUNTIME/logs" "$RUNTIME/workers"

# shellcheck disable=SC1091
if [[ -f "$ROOT/scripts/continuous/env-lib.sh" ]]; then
  source "$ROOT/scripts/continuous/env-lib.sh"
elif [[ -f "$RUNTIME/env-lib.sh" ]]; then
  source "$RUNTIME/env-lib.sh"
fi
if declare -F whale_load_env >/dev/null 2>&1; then whale_load_env "$ROOT"; fi

log() { printf '%s [dsh-web] %s\n' "$(date -Is)" "$*" >>"$LOG"; }

# Single loop instance.
exec 7>"$RUNTIME/workers/dsh-web.lock"
if ! flock -n 7; then
  log "another dsh-web loop holds the lock; exiting"
  exit 0
fi
echo $$ >"$PIDFILE"

child=""
cleanup() {
  log "loop exiting on signal"
  if [[ -n "$child" ]] && kill -0 "$child" 2>/dev/null; then
    kill -TERM "$child" 2>/dev/null || true
  fi
  [[ "$(cat "$PIDFILE" 2>/dev/null || true)" == "$$" ]] && rm -f "$PIDFILE"
  exit 0
}
trap cleanup TERM INT

ts_ipv4() {
  ip -4 -o addr show tailscale0 2>/dev/null | awk '{print $4}' | cut -d/ -f1 | head -n 1
}

port_busy_by_other() {
  ss -ltnH 2>/dev/null | awk '{print $4}' | grep -Eq "(^|:)127\\.0\\.0\\.1:$PORT$"
}

# Adopt an already-running dsh web on our port (e.g. started by hand before
# this loop existed) so we never fight it for the bind.
adopt_existing() {
  local pid cmd
  for pid in $(pgrep -f 'dsh --profile web' 2>/dev/null || true); do
    cmd=$(tr '\0' ' ' <"/proc/$pid/cmdline" 2>/dev/null) || continue
    [[ "$cmd" == *"dsh --profile web"* ]] || continue
    [[ "$cmd" == *"--port $PORT"* ]] || continue
    printf '%s' "$pid"
    return 0
  done
  return 1
}

write_urls() {
  local token="$1" ip tmp
  ip=$(ts_ipv4)
  tmp="$URLFILE.tmp.$$"
  (
    umask 077
    {
      printf 'updated=%s\n' "$(date -Is)"
      printf 'local=http://127.0.0.1:%s/?token=%s\n' "$PORT" "$token"
      printf 'magicdns=http://%s:%s/?token=%s\n' "$TS_HOST" "$PORT" "$token"
      [[ -n "$ip" ]] && printf 'tailscale_ip=http://%s:%s/?token=%s\n' "$ip" "$PORT" "$token"
    } >"$tmp"
  )
  chmod 600 "$tmp" 2>/dev/null || true
  mv -f "$tmp" "$URLFILE"
}

backoff=5
while true; do
  if [[ "$(TZ=Asia/Tokyo date +%Y%m%d)" -ge 20261214 ]]; then
    log "past deadline 2026-12-13 Asia/Tokyo; exiting"
    exit 0
  fi
  if ! command -v dsh >/dev/null 2>&1; then
    log "dsh not found on PATH; retry in 60s"
    sleep 60
    continue
  fi
  # Adopt: if something already serves 127.0.0.1:$PORT and answers, don't
  # start a duplicate that would fail to bind.
  if adopted=$(adopt_existing); then
    if [[ "$adopted" != "${last_adopted:-}" ]]; then
      log "adopted existing dsh web pid=$adopted on port $PORT"
      last_adopted=$adopted
    fi
    echo "$adopted" >"$CHILDFILE"
    while kill -0 "$adopted" 2>/dev/null; do sleep 10; done
    log "adopted dsh web pid=$adopted exited; restarting"
    rm -f "$CHILDFILE"
    continue
  fi
  if port_busy_by_other; then
    log "127.0.0.1:$PORT is busy with a non-dsh listener; retry in 30s"
    sleep 30
    continue
  fi

  ip=$(ts_ipv4)
  args=(--profile web)
  [[ -f "$PATCH" ]] && args+=(--patch "$PATCH")
  args+=(--host 127.0.0.1 --port "$PORT" --no-open
         --public-url "http://$TS_HOST:$PORT"
         --trusted-host "$TS_HOST" --trusted-host "$TS_HOST:$PORT"
         --trusted-host whale-mingyue --trusted-host "whale-mingyue:$PORT")
  if [[ -n "$ip" ]]; then
    args+=(--trusted-host "$ip" --trusted-host "$ip:$PORT")
  fi

  start=$(date +%s)
  offset=$(stat -c %s "$LOG" 2>/dev/null || echo 0)
  log "starting: dsh ${args[*]}"
  dsh "${args[@]}" >>"$LOG" 2>&1 7>&- &
  child=$!
  echo "$child" >"$CHILDFILE"

  # Capture the printed launch-token URL (appears within a few seconds).
  for _ in 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15; do
    token=$(tail -c +"$((offset + 1))" "$LOG" 2>/dev/null | sed -nE 's/.*dsh web: http[^ ]*\?token=([A-Za-z0-9_-]+).*/\1/p' | tail -n 1)
    if [[ -n "$token" ]]; then
      write_urls "$token"
      log "launch URL recorded in $URLFILE"
      break
    fi
    kill -0 "$child" 2>/dev/null || break
    sleep 1
  done

  wait "$child"
  rc=$?
  child=""
  rm -f "$CHILDFILE"
  ran=$(( $(date +%s) - start ))
  if (( ran > 120 )); then backoff=5; else backoff=$(( backoff * 2 )); fi
  (( backoff > 120 )) && backoff=120
  log "dsh web exited rc=$rc after ${ran}s; restart in ${backoff}s"
  sleep "$backoff"
done
