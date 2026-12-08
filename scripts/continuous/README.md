# WHA-1 continuous run helpers

Durable sources live here; deploy atomically with `bash scripts/continuous/sync-runtime.sh`
(copies into `.runtime/`). Runtime state/logs stay in `.runtime/` (gitignored).

## Scripts

- `start-all.sh` — idempotent start: supervisor, mingyue, dsh workers, RPM hammer, git sync, tailscale keepalive (when available).
- `stop-all.sh` — clean stop (also automatic on 2026-12-14 Asia/Tokyo).
- `supervisor.sh` — single-instance (`flock`), PID/cmdline validation, per-worker crash backoff, mingyue HTTP health + backoff, tailscale ensure.
- `dsh-worker-loop.sh` — analyze/edit loop: jitter, configurable timeout, quick-exit backoff, 10MB log rotation, CodeFlow insights.
- `git-sync-loop.sh` — safe allowlist staging, `flock`, rebase-and-retry push (never force), 5MB log rotation.
- `tailscale-keepalive.sh` — 30s status probe, offline `up` backoff, conditional `serve`, bounded daemon restart; `--once` is a read-only probe.
- `write-status.py` — atomic `.runtime/status.json` (workers, RPM usable/waste, insights, git-sync, tailscale, supervisor age).

## Env knobs

- `GIT_SYNC_SEC` (180)
- `DSH_WORKER_SLEEP_SEC` (8) plus 0–7s jitter
- `DSH_RUN_TIMEOUT_SEC` (900)
- `DSH_ANALYZE_WORKERS` (6), `DSH_EDIT_WORKERS` (2)
- `RPM_HAMMER_CONCURRENCY` (220), `RPM_TARGET` (5000), `RPM_MAX_TOKENS` (96), `RPM_REASONING_EFFORT` (none)

## CodeFlow inputs

- `scripts/continuous/dsh-codeflow.patch.yml` is passed to `dsh --patch` when present; it forces `reasoning_effort: none` so dsh calls finish with content instead of empty `length` responses.
- If `.runtime/rpm-insights.json` exists, up to two `top[].text` values (160 chars each) are appended to dsh tasks as `近期 CodeFlow 洞察（可评估/落地）：...`.
- RPM hammer guidance is read from `.runtime/rpm/optimization.md` (fallback `.runtime/dsh-focus.md`) and appended as `近期 CodeFlow 优化建议（可评估/落地）：...`; missing/invalid files are ignored.

## Verification

```bash
bash -n scripts/continuous/*.sh
python3 -m py_compile scripts/continuous/write-status.py
scripts/continuous/tailscale-keepalive.sh --once   # read-only: no up/serve/restart
python3 scripts/continuous/write-status.py         # valid JSON + new fields
```

Deadline: through **2026-12-13 Asia/Tokyo**. Target: ~5000 RPM via CodeFlow
`deepseek-ai/DeepSeek-V4.1-Flash`.
