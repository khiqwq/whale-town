#!/usr/bin/env bash
# Durable Tailscale keepalive: status probe, degraded re-up with backoff, serve
# ensure, and bounded daemon restart.  Soft-fails; never hot-loops.
#
# Usage:
#   tailscale-keepalive.sh          # loop forever (30s probes)
#   tailscale-keepalive.sh --once   # READ-ONLY: print the health/online
#                                   # decision; never up/serve/restart.
#                                   # exit 0 = healthy online, 1 = not healthy.
#
# Env:
#   TS_STALE_SEC (90)   # if status keeps reporting degraded for longer than
#                       # this, force `tailscale up` even if online==true.
#   TS_NETMAP_PATTERN   # grep -E pattern for the "lost network map" health text
set -uo pipefail

ROOT="${WHALE_ROOT:-/workspace/whale-town}"
RUNTIME="$ROOT/.runtime"
LOG="$RUNTIME/logs/tailscale-keepalive.log"
PIDFILE="$RUNTIME/workers/tailscale-keepalive.pid"
TS_LOG="$RUNTIME/logs/tailscaled.log"
STALE_FILE="$RUNTIME/tailscale.stale-since"
mkdir -p "$RUNTIME/logs" "$RUNTIME/workers"

ONCE=0
[[ "${1:-}" == "--once" ]] && ONCE=1
TS_STALE_SEC="${TS_STALE_SEC:-90}"
[[ "$TS_STALE_SEC" =~ ^[0-9]+$ ]] || TS_STALE_SEC=90
TS_NETMAP_PATTERN="${TS_NETMAP_PATTERN:-network map|map update|no network map|netmap}"

# A root-owned log (e.g. written by a previous root-run loop) must never abort
# the script: try to reclaim it, else fall back to a side log.  Never fatal.
LOG_FALLBACK=""
log() {
  local target=$LOG
  if [[ ! -w "$target" ]]; then
    if run_priv true 2>/dev/null; then
      run_priv chown "$(id -u):$(id -g)" "$target" 2>/dev/null || true
    fi
    if [[ ! -w "$target" ]]; then
      target="${LOG}.$(id -u).log"
      if [[ "$LOG_FALLBACK" != "$target" ]]; then
        LOG_FALLBACK=$target
        printf '%s %s\n' "$(date -Is)" \
          "log not writable; falling back to $target" >>"$target" 2>/dev/null || true
      fi
    fi
  fi
  printf '%s %s\n' "$(date -Is)" "$*" >>"$target" 2>/dev/null || true
}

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
  echo "tailscale-keepalive: tailscale not found" >&2
  [[ "$ONCE" == 1 ]] && exit 1
  exit 0
fi
if ! command -v python3 >/dev/null 2>&1; then
  log "python3 not found; exiting"
  echo "tailscale-keepalive: python3 not found" >&2
  [[ "$ONCE" == 1 ]] && exit 1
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
    return 1
  fi
  TS_JSON="$out"
  return 0
}

# Emit the decision as KEY=VALUE lines (parsed with IFS='=' read):
#   ONLINE=1|0        BackendState==Running AND Self.Online AND has 100.x IPv4
#                     AND no Health entries
#   BACKEND=<state>   BackendState
#   SELF_ONLINE=0|1   Self.Online
#   IPS=<comma list>  Self.TailscaleIPs
#   IPV4=<100.x|->    first Tailscale IPv4 or "-"
#   HEALTH=<n>        number of Health entries
#   HEALTH_i=<text>   each Health entry (not secrets; logged verbatim)
#   NETMAP=0|1        Health mentions a missing/stale network map
#   REASON=<text>     why the node is considered degraded
# Exit 2 on unparseable JSON.
parse_status() {
  printf '%s' "$TS_JSON" | TS_NETMAP_PATTERN="$TS_NETMAP_PATTERN" python3 -c '
import json, os, re, sys
try:
    d = json.load(sys.stdin)
except Exception:
    sys.exit(2)
if not isinstance(d, dict):
    sys.exit(2)
state = str(d.get("BackendState") or "")
self_ = d.get("Self") or {}
self_online = bool(self_.get("Online"))
ips = [str(i) for i in (self_.get("TailscaleIPs") or [])]
health = d.get("Health") or []
health = [str(h) for h in health if h]
ipv4 = next((i for i in ips if re.match(r"^100\.\d+\.\d+\.\d+$", i)), "-")
pat = os.environ.get("TS_NETMAP_PATTERN") or "network map"
try:
    netmap_re = re.compile(pat, re.I)
except re.error:
    netmap_re = re.compile(r"network map", re.I)
netmap = any(netmap_re.search(h) for h in health)
reasons = []
if state != "Running":
    reasons.append("backend=" + (state or "?"))
if not self_online:
    reasons.append("Self.Online=false")
if ipv4 == "-":
    reasons.append("no-100.x-ipv4")
if health:
    reasons.append("health=%d" % len(health))
online = not reasons
print("ONLINE=%d" % (1 if online else 0))
print("BACKEND=%s" % (state or "?"))
print("SELF_ONLINE=%d" % (1 if self_online else 0))
print("IPS=%s" % (",".join(ips) or "-"))
print("IPV4=%s" % ipv4)
print("HEALTH=%d" % len(health))
for n, h in enumerate(health):
    print("HEALTH_%d=%s" % (n, h.replace("\n", " ")))
print("NETMAP=%d" % (1 if netmap else 0))
print("REASON=%s" % ("ok" if online else ";".join(reasons)))
' 2>/dev/null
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

tailscale_up() {
  local why=$1
  log "tailscale up ($why)"
  if run_priv timeout 60 tailscale up --hostname=whale-mingyue \
    --accept-dns=false --accept-routes=false --netfilter-mode=off >>"$LOG" 2>&1; then
    log "tailscale up ok"
    return 0
  fi
  log "tailscale up failed"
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
  run_priv pkill -TERM -x tailscaled 2>/dev/null || true
  sleep 2
  run_priv pkill -KILL -x tailscaled 2>/dev/null || true
  sleep 1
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

# Load parse_status output into the named associative-array-like variables
# (bash 3 friendly: plain variables + a delimiter-joined HEALTH list).
st_load() {
  local line key val
  ST_ONLINE="" ST_BACKEND="" ST_SELF_ONLINE="" ST_IPS="" ST_IPV4="" \
    ST_HEALTH="" ST_NETMAP="" ST_REASON="" ST_HEALTH_TEXT=""
  while IFS= read -r line; do
    key=${line%%=*}
    val=${line#*=}
    case "$key" in
      ONLINE) ST_ONLINE=$val ;;
      BACKEND) ST_BACKEND=$val ;;
      SELF_ONLINE) ST_SELF_ONLINE=$val ;;
      IPS) ST_IPS=$val ;;
      IPV4) ST_IPV4=$val ;;
      HEALTH) ST_HEALTH=$val ;;
      NETMAP) ST_NETMAP=$val ;;
      REASON) ST_REASON=$val ;;
      HEALTH_*) ST_HEALTH_TEXT+="${ST_HEALTH_TEXT:+ | }$val" ;;
    esac
  done <<<"$1"
}

health_suffix() {
  if [[ -n "$ST_HEALTH_TEXT" ]]; then
    printf ' health=[%s]' "$ST_HEALTH_TEXT"
  fi
}

if (( ONCE )); then
  rotate_log
  if ! status_json; then
    log "once: status failed"
    echo "tailscale-keepalive: status failed (read-only)" >&2
    exit 1
  fi
  parsed=$(parse_status) || parsed=""
  if [[ -z "$parsed" ]]; then
    log "once: status parse failed"
    echo "tailscale-keepalive: status parse failed (read-only)" >&2
    exit 1
  fi
  st_load "$parsed"
  if [[ -z "$ST_ONLINE" ]]; then
    log "once: status parse failed (no ONLINE key)"
    echo "tailscale-keepalive: status parse failed (read-only)" >&2
    exit 1
  fi
  # A stale record from a previous degraded stretch matters for the report.
  stale_note=""
  if [[ -f "$STALE_FILE" ]]; then
    since=$(cat "$STALE_FILE" 2>/dev/null || true)
    if [[ "$since" =~ ^[0-9]+$ ]]; then
      age=$(( $(date +%s) - since ))
      (( age >= TS_STALE_SEC )) && stale_note="; degraded-for=${age}s (>= TS_STALE_SEC=${TS_STALE_SEC})"
    fi
  fi
  verdict="healthy"
  [[ "$ST_ONLINE" == "1" ]] || verdict="degraded"
  [[ "$ST_NETMAP" == "1" ]] && verdict="$verdict,network-map-missing"
  line="online=$verdict backend=$ST_BACKEND self_online=$ST_SELF_ONLINE ipv4=$ST_IPV4 ips=$ST_IPS reason=$ST_REASON$stale_note"
  log "once: $line$(health_suffix) (read-only)"
  if serve_present; then
    serve_state="serve=present"
    log "once: serve present"
  else
    serve_state="serve=missing"
    log "once: serve missing (not modifying)"
  fi
  echo "tailscale-keepalive: $line $serve_state$(health_suffix)"
  [[ "$ST_ONLINE" == "1" ]] && exit 0
  exit 1
fi

printf '%s\n' "$$" >"$PIDFILE"

fail_count=0
fail_since=0
restart_next=0
up_next=0
up_backoff=30
last_serve_check=0
# Epoch (or "" / 0 = none) when the current degraded stretch began.  It is set
# while degraded and is NOT cleared by a momentary online probe: if the node
# keeps reporting degraded for > TS_STALE_SEC we force `tailscale up` even
# though the latest probe looked online.
degraded_since=""
last_reason=""      # last logged degraded reason, to avoid repeating every 30s

while true; do
  rotate_log
  now=$(date +%s)
  parsed=""
  if status_json && parsed=$(parse_status) && [[ -n "$parsed" ]]; then
    st_load "$parsed"
  else
    st_load ""
  fi

  if [[ -n "$ST_ONLINE" ]]; then
    # ---- status parsed -------------------------------------------------
    if (( fail_count > 0 )); then
      log "status recovered after $fail_count consecutive failures"
    fi
    fail_count=0
    fail_since=0
    restart_next=0

    if [[ "$ST_ONLINE" == "1" ]]; then
      if [[ -n "$degraded_since" && "$degraded_since" != "0" ]]; then
        degraded_for=$(( now - degraded_since ))
        if (( degraded_for >= TS_STALE_SEC )); then
          # Still inside a degraded stretch that outlived TS_STALE_SEC: force
          # `tailscale up` even though this probe says online.  Do not reset
          # the stretch here; a healthy probe after the re-up clears it.
          if (( now >= up_next )); then
            if tailscale_up "stale ${degraded_for}s >= ${TS_STALE_SEC}s, backend=$ST_BACKEND"; then
              up_backoff=30
              up_next=0
              ensure_serve
              last_serve_check=$now
            else
              up_next=$(( now + up_backoff ))
              log "next tailscale up attempt in ${up_backoff}s"
              up_backoff=$(( up_backoff * 2 ))
              if (( up_backoff > 300 )); then up_backoff=300; fi
            fi
          fi
        else
          log "online again (recovered from degraded; was ${degraded_for}s)$(health_suffix)"
          degraded_since=""
          last_reason=""
          rm -f "$STALE_FILE" 2>/dev/null || true
        fi
      fi
      if [[ -z "$degraded_since" || "$degraded_since" == "0" ]]; then
        up_backoff=30
        up_next=0
      fi
      if (( now - last_serve_check >= 300 )); then
        ensure_serve
        last_serve_check=$now
      fi
    else
      # ---- degraded: BackendState / Self.Online / 100.x IPv4 / Health ----
      if [[ -z "$degraded_since" || "$degraded_since" == "0" ]]; then
        degraded_since=$now
        printf '%s\n' "$now" >"$STALE_FILE" 2>/dev/null || true
        log "degraded ($ST_REASON) backend=$ST_BACKEND self_online=$ST_SELF_ONLINE ipv4=$ST_IPV4$(health_suffix)"
      elif [[ "$ST_REASON" != "$last_reason" ]]; then
        log "degraded reason changed: $ST_REASON backend=$ST_BACKEND ipv4=$ST_IPV4$(health_suffix)"
      fi
      last_reason=$ST_REASON
      degraded_for=$(( now - degraded_since ))

      # A lost/stale network map does not recover from `tailscale up` alone;
      # restart the daemon (rate limited) and let backoff re-up after it.
      if [[ "$ST_NETMAP" == "1" ]] && (( now >= restart_next )); then
        if restart_daemon; then
          restart_next=$(( now + 300 ))
          log "restart done: network map missing after ${degraded_for}s"
          up_next=0
          up_backoff=30
          sleep 3
        else
          restart_next=$(( now + 300 ))
        fi
      fi

      if (( now >= up_next )); then
        if tailscale_up "degraded $ST_REASON, ${degraded_for}s"; then
          up_backoff=30
          up_next=0
          # Keep degraded_since: only a healthy probe ends the stretch.
          ensure_serve
          last_serve_check=$now
        else
          up_next=$(( now + up_backoff ))
          log "next tailscale up attempt in ${up_backoff}s"
          up_backoff=$(( up_backoff * 2 ))
          if (( up_backoff > 300 )); then up_backoff=300; fi
        fi
      fi
    fi
  else
    # ---- status --json failed ------------------------------------------
    if (( fail_count == 0 )); then fail_since=$now; fi
    fail_count=$(( fail_count + 1 ))
    log "status failed (${fail_count}/5, $(( now - fail_since ))s)"
    if (( fail_count >= 5 && now - fail_since >= 300 && now >= restart_next )); then
      if restart_daemon; then
        log "restart done: status --json failed 5x over $(( now - fail_since ))s"
      fi
      restart_next=$(( now + 300 ))
      fail_count=0
      fail_since=0
      up_next=0
      up_backoff=30
      # Keep degraded_since: a status outage counts as degraded time, so a
      # probe that comes back "online" after > TS_STALE_SEC forces a re-up.
    fi
  fi

  sleep 30
done
