# WHA-1 continuous run helpers

Durable sources live here; deploy atomically with `bash scripts/continuous/sync-runtime.sh`
(copies into `.runtime/`). Runtime state/logs stay in `.runtime/` (gitignored).

## Scripts

- `start-all.sh` — idempotent start: supervisor, mingyue, dsh workers, RPM hammer, git sync, tailscale keepalive (when available).
- `stop-all.sh` — clean stop (also automatic on 2026-12-14 Asia/Tokyo).
- `supervisor.sh` — single-instance (`flock`), PID/cmdline validation, per-worker crash backoff, mingyue HTTP health + backoff, tailscale ensure.
- `dsh-worker-loop.sh` — analyze/edit loop: claim one evidence-bearing job → one-shot `dsh --profile headless --json` (fresh session) → `VERDICT`/`EVIDENCE` → commit/release → cost line in `.runtime/rpm/runs.jsonl`; idles (no request) when nothing is claimable; quick-exit backoff when `dsh` never reaches the model.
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

## Workflow: how a CodeFlow answer gets consumed

```
rpm-hammer.py ──persist──▶ state/rpm/advisories.jsonl  (work queue, 1 row/unique answer)
      │               │    state/rpm/responses.jsonl    (full log, bounded 32MB)
      │               └──▶ state/mingyue/playbook.md    (read by brain playbook_block)
      │                    .runtime/rpm-insights.json   (top hits by tag)
      └─publish (5s)─────▶ .runtime/rpm/optimization.md + .runtime/dsh-focus.md
                                   │
taskboard.py ──▶ .runtime/taskboard.json (pending) ─┐
rpm-consumer.py ──▶ .runtime/workers/sections/<wid>.md ─┤
                                                        ▼
dsh-worker-loop.sh build_task() ─▶ every dsh run (analyze: read-only,
  edit: worktree) gets its claimed work item, focus lines, top insights
```

Every link must exist or the answer is "答完即丢":

* `advisories.jsonl` is written by the hammer (`AdvisoryQueue`, deduped by
  `(prompt_id, content)`, bounded by `RPM_ADVISORIES_MAX_BYTES`) and is the
  **primary** source for `taskboard.py`; `responses.jsonl` is only a fallback.
  Before this the hammer counted `advisories` in stats but never wrote the file,
  so answers that left `responses.jsonl` (rotation) reached no worker.
* `state/mingyue/playbook.md` is rewritten on every publish tick
  (`RPM_PLAYBOOK_PATH`, default under the state dir).  The mingyue brain injects
  its `- [tag] text` lines into every lane prompt, so CodeFlow advice reaches
  game decisions, not just dsh tasks.  An empty insight store never clobbers it.
* `reasoning_effort=none` everywhere: hammer payload, mingyue `llm.rs`, dsh
  `dsh-codeflow.patch.yml` overlay and `RPM_REASONING_EFFORT=none` in env.
  `rpm-stats.json.reasoning_tokens` must stay 0; an empty `finish_reason=length`
  answer is retried once with `RPM_FALLBACK_MAX_TOKENS` instead of being wasted.
  `--selftest` asserts the wire payload carries `reasoning_effort: "none"`.
* The hammer never spends a request that cannot be used: saturated prompts and
  duplicates are skipped/idle, `RPM_PAUSED` makes it wait at 0 requests.
* A dsh run that times out or states no verdict does **not** commit its keys,
  so the work item stays claimable instead of being blocked for
  `RPM_INSIGHT_REUSE_SEC`.  A heartbeat ticker keeps long runs marked alive.
* Every run is a **fresh** dsh session.  `--session-id` resume only works from
  the exact cwd the session was recorded in and is refused while the session is
  live, and it re-sends the whole history each run; continuity comes from the
  bounded previous conclusion (`$LAST_OUT`) in the task instead.
* The `dsh --json` parser reads the real stream (`session.sessionId`, `text`,
  `status.phase=turn_end.reason`, `status.phase=step_end.usage`, `final.text`,
  `error.message`).  Parsing the wrong names left every run without a verdict,
  so every finished run was released and re-run forever.
* Ingest (`rpm-consumer.py --ingest`) runs in the supervisor cycle **before**
  the wait-for-work gate; it compacts *before* appending (appending then
  compacting rewrote the store from a stale snapshot and dropped new jobs).
  Claims are global FIFO under `jobs.lock` (no per-slot hash sharding), so any
  worker can take the next job; a newer answer to the same question supersedes
  the older generations, and only the claim holder may commit/release.
* The hammer skips questions whose answers were already settled
  (`RPM_REASK_AFTER_SEC`, default 0 = never re-ask) and saturated prompts, so
  it stops paying for answers that would be discarded as superseded.
* The playbook (`state/mingyue/playbook.md`) is read by the Rust brain
  (`tools::playbook_block`) and injected as a bounded, low-trust block in every
  lane prompt; the Rust `LlmClient` always sends `reasoning_effort: "none"`
  (regression test in `core_unit_suite.rs`).
* `rpm-ctl.sh pause|resume|status|smoke` — one-key control. Pause is the safe
  default; resume only after `status` shows persisted > 0 and a fresh focus.

## Verification

```bash
bash -n scripts/continuous/*.sh
python3 -m py_compile scripts/continuous/*.py
python3 scripts/continuous/rpm-hammer.py --selftest      # offline, no key
python3 scripts/continuous/test-rpm-wiring.py            # advisories -> ingest -> claim -> commit
scripts/continuous/rpm-ctl.sh smoke                      # all of the above + dry-run
scripts/continuous/rpm-ctl.sh status                     # paused, persisted, focus age
cargo test -p mingyue-core --offline --test core_unit_suite   # reasoning_effort/playbook
```

Deadline: through **2026-12-13 Asia/Tokyo**. Target: `RPM_TARGET` (100000)
via CodeFlow `deepseek-ai/DeepSeek-V4.1-Flash`.
