//! Asynchronous Work-Order Execution Engine (`WoExecutor`):
//! - Three-layer idempotency & anti-tamper deduplication (`.attempts.jsonl`);
//! - Cross-platform account file lock acquisition (`state/locks/<acct>.lock`);
//! - Minimal on-demand pre/post HTTP snapshot fetching;
//! - `wake` benign error tolerance, `system_notice` detection & interruption, exam question saving;
//! - Per-step `Idempotency-Key: <wo_id>/<step.n>` via pooled `WhaleClient`;
//! - Ledger-verified `budget_used` check & `/auth/offline/check` trailing `sleep` guard;
//! - Crash-safe atomic receipt writing (`state/wo/done/<wo_id>.json` / `<wo_id>.dry.json`).

use crate::expr::{
    as_i64_or_zero, as_opt_i64, evaluate_assertion, parse_listing_entry, parse_merchant_entry,
    ListingSnapshot, MerchantSnapshot, Snapshot, SnapshotSection,
};
use crate::guards::{
    check_sleep_guard, find_unclaimed_payment, global_guard_registry, load_used_payment_events,
    record_grid_sale, GuardPipeline, GuardRegistry,
};
use crate::lint::{lint_with_registry, LintReport, LintStep, ReferencedIds};
use crate::lock::{acquire_account_lock, current_hostname};
use crate::types::{
    append_jsonl_line, atomic_write_str, format_rel_path, format_summary_line, now_epoch_f64,
    now_iso_seconds, BudgetUsed, ExecutorMeta, ReceiptDeltas, SleepCheckRecord, SleepOutcome,
    StepExecRecord, Verdict, WoConfig, WoReceipt, WoRunResult, WorkOrder, ENGINE_VERSION,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use wt_protocol::{
    global_registry, redact_token, AccountCred, CredentialStore, VerbRegistry, WhaleClient,
    WtApiError, BENIGN_WAKE_CODES,
};

/// Optional real-time event sink `(event_kind, payload_json)` for live dashboard streaming.
pub type WoEventCallback = Arc<dyn Fn(&str, &Value) + Send + Sync>;

#[derive(Debug, Clone, Serialize, Deserialize)]
struct AttemptLogEntry {
    pub verdict: String,
    pub reason: String,
    pub wo_sha256: Option<String>,
    pub at: String,
    pub pid: u32,
}

/// Asynchronous Work-Order Executor sharing a pooled [`WhaleClient`], [`CredentialStore`],
/// [`VerbRegistry`], and [`GuardRegistry`].
#[derive(Clone)]
pub struct WoExecutor {
    config: WoConfig,
    client: WhaleClient,
    cred_store: Arc<CredentialStore>,
    verb_registry: &'static VerbRegistry,
    guard_registry: Arc<GuardRegistry>,
}

impl std::fmt::Debug for WoExecutor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WoExecutor")
            .field("base_url", &self.client.base_url())
            .field("state_dir", &self.config.paths.state_dir)
            .field("cred_dir", &self.config.cred_dir)
            .finish()
    }
}

impl WoExecutor {
    /// Construct a new `WoExecutor` from `WoConfig`, creating its pooled `WhaleClient` and `CredentialStore`.
    pub fn new(config: WoConfig) -> anyhow::Result<Self> {
        let client = WhaleClient::new(config.client_config.clone())?;
        let cred_store = Arc::new(CredentialStore::new(&config.cred_dir));
        let guard_registry = Arc::new(GuardRegistry::with_builtins());
        Ok(Self {
            config,
            client,
            cred_store,
            verb_registry: global_registry(),
            guard_registry,
        })
    }

    /// Construct a `WoExecutor` reusing an existing `WhaleClient` and `CredentialStore` (for zero-overhead embedding in `mingyue-core`).
    pub fn with_shared(
        config: WoConfig,
        client: WhaleClient,
        cred_store: Arc<CredentialStore>,
    ) -> Self {
        Self {
            config,
            client,
            cred_store,
            verb_registry: global_registry(),
            guard_registry: Arc::new(GuardRegistry::with_builtins()),
        }
    }

    /// Attach a custom [`GuardRegistry`] to this executor instance.
    pub fn with_guard_registry(mut self, guard_registry: Arc<GuardRegistry>) -> Self {
        self.guard_registry = guard_registry;
        self
    }

    pub fn config(&self) -> &WoConfig {
        &self.config
    }

    pub fn cred_store(&self) -> &Arc<CredentialStore> {
        &self.cred_store
    }

    pub fn client(&self) -> &WhaleClient {
        &self.client
    }

    pub fn guard_registry(&self) -> &Arc<GuardRegistry> {
        &self.guard_registry
    }

    /// Execute a work-order JSON file on disk.
    ///
    /// - `executor_authorized`: `None` checks `WTX_ACTOR == acct` environment variable (CLI mode);
    ///   `Some(true)` grants execution permission directly (`mingyue-core` runtime);
    ///   `Some(false)` rejects with `Verdict::NotExecutor`.
    pub async fn execute_file(
        &self,
        path: &Path,
        dry_run: bool,
        executor_authorized: Option<bool>,
    ) -> WoRunResult {
        self.execute_file_with_events(path, dry_run, executor_authorized, None)
            .await
    }

    /// Execute a work-order JSON file with an optional real-time event callback.
    pub async fn execute_file_with_events(
        &self,
        path: &Path,
        dry_run: bool,
        executor_authorized: Option<bool>,
        on_event: Option<WoEventCallback>,
    ) -> WoRunResult {
        let stem = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("WO-UNKNOWN")
            .to_string();

        let raw_bytes = match fs::read(path) {
            Ok(b) => b,
            Err(e) => {
                let detail = format!("工单无法读取：{e}");
                let line = format_summary_line(&stem, "REJECT", &detail, None, &self.config.repo_root);
                return WoRunResult {
                    wo_id: stem,
                    verdict: Verdict::Reject,
                    detail,
                    receipt_path: None,
                    receipt: None,
                    line,
                };
            }
        };

        let text_cow = String::from_utf8_lossy(&raw_bytes);
        let clean_text = text_cow.strip_prefix('\u{feff}').unwrap_or(&text_cow);
        let wo_val: Value = match serde_json::from_str(clean_text) {
            Ok(v) => v,
            Err(e) => {
                let detail = format!("工单无法解析：{e}");
                let line = format_summary_line(&stem, "REJECT", &detail, None, &self.config.repo_root);
                return WoRunResult {
                    wo_id: stem,
                    verdict: Verdict::Reject,
                    detail,
                    receipt_path: None,
                    receipt: None,
                    line,
                };
            }
        };

        let sha = sha256_hex(&raw_bytes);
        self.execute_inner(wo_val, Some(path), sha, dry_run, executor_authorized, on_event)
            .await
    }

    /// Execute a typed [`WorkOrder`] in memory.
    pub async fn execute_order(
        &self,
        wo: &WorkOrder,
        dry_run: bool,
        executor_authorized: Option<bool>,
    ) -> WoRunResult {
        self.execute_json(&wo.to_value(), dry_run, executor_authorized)
            .await
    }

    /// Execute an in-memory JSON work order.
    pub async fn execute_json(
        &self,
        wo: &Value,
        dry_run: bool,
        executor_authorized: Option<bool>,
    ) -> WoRunResult {
        self.execute_json_with_events(wo, dry_run, executor_authorized, None)
            .await
    }

    /// Execute an in-memory JSON work order with an optional real-time event callback.
    pub async fn execute_json_with_events(
        &self,
        wo: &Value,
        dry_run: bool,
        executor_authorized: Option<bool>,
        on_event: Option<WoEventCallback>,
    ) -> WoRunResult {
        let canonical_bytes = serde_json::to_vec(wo).unwrap_or_default();
        let sha = sha256_hex(&canonical_bytes);
        self.execute_inner(wo.clone(), None, sha, dry_run, executor_authorized, on_event)
            .await
    }

    async fn execute_inner(
        &self,
        wo_val: Value,
        file_path: Option<&Path>,
        sha: String,
        dry_run: bool,
        executor_authorized: Option<bool>,
        on_event: Option<WoEventCallback>,
    ) -> WoRunResult {
        let started = std::time::Instant::now();
        let _ = self.cred_store.refresh_if_changed();
        let lint = lint_with_registry(
            &wo_val,
            file_path,
            &self.cred_store,
            &self.config.lint_options,
            self.verb_registry,
        );

        let wo_id = lint
            .wo_id
            .clone()
            .or_else(|| {
                file_path
                    .and_then(|p| p.file_stem())
                    .and_then(|s| s.to_str())
                    .map(str::to_string)
            })
            .unwrap_or_else(|| "WO-UNKNOWN".to_string());

        let declared_steps = lint.steps.iter().map(LintStep::to_declared).collect();
        let mut rc = WoReceipt {
            wo_id: wo_id.clone(),
            acct: lint.acct.clone(),
            resident_id: lint.rid.clone(),
            file: file_path.map(|p| format_rel_path(p, &self.config.repo_root)),
            wo: if file_path.is_none() {
                Some(wo_val.clone())
            } else {
                None
            },
            wo_sha256: sha.clone(),
            dry_run,
            executor: ExecutorMeta {
                version: ENGINE_VERSION.to_string(),
                pid: std::process::id(),
                host: current_hostname().to_string(),
            },
            base_url: self.client.base_url().to_string(),
            started_at: now_iso_seconds(),
            finished_at: None,
            verdict: Verdict::Reject,
            detail: String::new(),
            budget: lint.budget.to_map(),
            why: wo_val.get("why").cloned(),
            steps_declared: declared_steps,
            lint_warnings: lint.warnings.clone(),
            lint_errors: None,
            notes: None,
            steps: Vec::new(),
            snapshot_before: None,
            snapshot_after: None,
            system_notice: None,
            pre: None,
            guards: None,
            post: None,
            deltas: None,
            block_after: None,
            ledger_new: None,
            budget_used: None,
            sleep_check: None,
            sleep: None,
            api_calls: None,
            extra: BTreeMap::new(),
        };

        let emit = |kind: &str, payload: Value| {
            if let Some(cb) = &on_event {
                cb(kind, &payload);
            }
        };

        let finalize = |mut receipt: WoReceipt,
                        verdict: Verdict,
                        detail: String,
                        write_receipt: bool,
                        count_attempt: bool|
         -> WoRunResult {
            receipt.verdict = verdict.clone();
            receipt.detail = detail.clone();
            receipt.finished_at = Some(now_iso_seconds());

            let mut written_path: Option<PathBuf> = None;
            if write_receipt {
                let rp = self.config.paths.receipt_path(&wo_id, dry_run);
                if let Ok(json_text) = serde_json::to_string_pretty(&receipt) {
                    let _ = atomic_write_str(&rp, &json_text);
                }
                written_path = Some(rp);
            }

            if !dry_run {
                let logged_verdict = if count_attempt {
                    verdict.to_string()
                } else {
                    format!("ADMIN:{verdict}")
                };
                self.log_attempt(&wo_id, &logged_verdict, &detail, &sha);
            }

            emit(
                "wo.done",
                json!({
                    "wo_id": wo_id,
                    "acct": receipt.acct,
                    "verdict": verdict.to_string(),
                    "detail": detail,
                    "dry_run": dry_run,
                    "receipt": written_path.as_deref().map(|p| format_rel_path(p, &self.config.repo_root)),
                }),
            );

            let line = format_summary_line(
                &wo_id,
                &verdict.to_string(),
                &detail,
                written_path.as_deref(),
                &self.config.repo_root,
            );
            WoRunResult {
                wo_id: wo_id.clone(),
                verdict,
                detail,
                receipt_path: written_path,
                receipt: Some(receipt),
                line,
            }
        };

        // Check three-layer idempotency BEFORE even failing on changed content if already OK!
        let prior = self.load_attempts(&wo_id);
        if !dry_run && prior.iter().any(|a| a.verdict == "OK") {
            let rp = self.config.paths.receipt_path(&wo_id, false);
            let existing_rc = fs::read_to_string(&rp)
                .ok()
                .and_then(|s| serde_json::from_str::<WoReceipt>(&s).ok())
                .unwrap_or(rc);
            let detail = "该工单已成功执行过，不重复执行".to_string();
            let line = format_summary_line(
                &wo_id,
                "ALREADY_DONE",
                &detail,
                Some(&rp),
                &self.config.repo_root,
            );
            return WoRunResult {
                wo_id,
                verdict: Verdict::AlreadyDone,
                detail,
                receipt_path: Some(rp),
                receipt: Some(existing_rc),
                line,
            };
        }

        // Static lint check
        if !lint.is_ok() {
            let detail = lint.errors.join("; ");
            rc.lint_errors = Some(lint.errors);
            return finalize(rc, Verdict::Reject, detail, true, true);
        }

        // Remaining deduplication & authorization checks (live mode only)
        if !dry_run {
            if prior
                .iter()
                .any(|a| a.wo_sha256.as_deref().map_or(false, |s| s != sha))
            {
                return finalize(
                    rc,
                    Verdict::Reject,
                    "同一 id 的工单内容被改过：作废原单，换新 id 重发".to_string(),
                    false,
                    true,
                );
            }

            let failed_runs: Vec<&AttemptLogEntry> = prior
                .iter()
                .filter(|a| a.verdict.starts_with("FAIL") || a.verdict.starts_with("REJECT"))
                .collect();
            if failed_runs.len() >= self.config.max_failed_runs {
                let verdicts: Vec<&str> = failed_runs.iter().map(|a| a.verdict.as_str()).collect();
                self.emit_alert("ESCALATE", &wo_id, lint.acct.as_deref(), &json!(verdicts));
                let n = failed_runs.len();
                return finalize(
                    rc,
                    Verdict::Escalate,
                    format!("已失败 {n} 次，禁止第 {} 次原样重试；交中枢", n + 1),
                    false,
                    false,
                );
            }

            let acct_slug = lint.acct.as_deref().unwrap_or("");
            match executor_authorized {
                Some(true) => {}
                Some(false) => {
                    return finalize(
                        rc,
                        Verdict::NotExecutor,
                        "调用方没有执行权限".to_string(),
                        false,
                        false,
                    );
                }
                None => {
                    let actor = std::env::var("WTX_ACTOR").unwrap_or_default();
                    if actor != acct_slug {
                        let shown = if actor.is_empty() {
                            "(未设置)"
                        } else {
                            actor.as_str()
                        };
                        return finalize(
                            rc,
                            Verdict::NotExecutor,
                            format!(
                                "WTX_ACTOR={shown}，与工单账号 {acct_slug} 不符：只有执行器能写"
                            ),
                            false,
                            false,
                        );
                    }
                }
            }
        }

        // Load account credentials
        let acct_slug = lint.acct.as_deref().unwrap_or("");
        let cred = match self.cred_store.get(acct_slug) {
            Ok(c) => c,
            Err(e) => {
                return finalize(
                    rc,
                    Verdict::Reject,
                    format!("凭证读取失败：{e}"),
                    true,
                    true,
                );
            }
        };

        // Acquire per-account file lock (live mode only)
        let _lock_guard = if !dry_run {
            match acquire_account_lock(
                &self.config.paths.locks_dir,
                acct_slug,
                &wo_id,
                self.config.lock_ttl_sec,
            ) {
                Ok(g) => Some(g),
                Err(held) => {
                    return finalize(rc, Verdict::Locked, held.format_detail(), false, false);
                }
            }
        } else {
            None
        };

        emit(
            "wo.start",
            json!({
                "wo_id": wo_id,
                "acct": lint.acct,
                "dry_run": dry_run,
                "why": rc.why,
                "steps": rc.steps_declared,
            }),
        );

        let api_calls = AtomicUsize::new(0);
        let run_outcome = self
            .run_locked(&lint, &cred, &mut rc, dry_run, &api_calls, &emit)
            .await;
        rc.api_calls = Some(api_calls.load(Ordering::Relaxed));

        let elapsed_ms = started.elapsed().as_secs_f64() * 1000.0;
        let ok = run_outcome.0 == Verdict::Ok;
        tracing::info!(
            target: "wt_wo::execute",
            wo_id = wo_id,
            acct = lint.acct.as_deref().unwrap_or(""),
            dry_run = dry_run,
            verdict = %run_outcome.0,
            ok = ok,
            wo_sha256 = %sha,
            steps = rc.steps.len(),
            api_calls = api_calls.load(Ordering::Relaxed),
            elapsed_ms,
            "wo executed"
        );

        finalize(rc, run_outcome.0, run_outcome.1, true, true)
    }

    async fn run_locked<F>(
        &self,
        lint: &LintReport,
        cred: &AccountCred,
        rc: &mut WoReceipt,
        dry_run: bool,
        api_calls: &AtomicUsize,
        emit: &F,
    ) -> (Verdict, String)
    where
        F: Fn(&str, Value),
    {
        let wo_id = rc.wo_id.clone();

        // 1. Optional leading `wake` bookend
        if let Some(first) = lint.steps.first() {
            if first.verb == "wake" {
                if dry_run {
                    rc.notes = Some(vec![
                        "dry-run 不执行 wake：账号若在睡，快照会按入睡区块模拟唤醒".to_string(),
                    ]);
                } else {
                    let rec = self.exec_step(&wo_id, first, cred, api_calls, emit).await;
                    let ok = rec.ok;
                    let code = rec.error_code.clone().unwrap_or_default();
                    let msg = rec.error_message.clone().unwrap_or_default();
                    rc.steps.push(rec);
                    if !ok && !BENIGN_WAKE_CODES.contains(&code.to_ascii_uppercase().as_str()) {
                        return (
                            Verdict::FailExec(code),
                            format!("第 1 步 wake：{msg}"),
                        );
                    }
                }
            }
        }

        // 2. Take pre-execution snapshot
        let refs = lint.referenced_ids();
        let need = lint.needed_sections(&self.cred_store);
        let ref_grids = lint.all_referenced_grids();

        let mut before = match self
            .take_snapshot(&cred.permanent_token, &need, &refs, api_calls)
            .await
        {
            Ok(s) => s,
            Err(err) => {
                let v = if dry_run {
                    Verdict::DryFailPre
                } else {
                    Verdict::FailPre
                };
                return (
                    v,
                    format!("执行前快照失败 {}：{}", err.code, err.message),
                );
            }
        };

        // Simulate `wake` during `--dry-run` if resident is currently sleeping
        if dry_run
            && lint.steps.first().map_or(false, |s| s.verb == "wake")
            && before.me.sleeping
        {
            let now = now_epoch_f64();
            if let Some(unlock_at) = before.me.sleep_unlock_at {
                if unlock_at > now {
                    let rem = (unlock_at - now).ceil() as i64;
                    rc.snapshot_before = Some(before.to_receipt_json(&ref_grids));
                    return (
                        Verdict::DryFailPre,
                        format!("wake 还在入睡锁定期内（还要 {rem} 秒），现在叫不醒"),
                    );
                }
            }
            before.simulate_dry_wake();
            rc.notes = Some(vec![format!(
                "dry-run 把 wake 当作已成功：按醒在 {} 演练",
                before.me.block.as_deref().unwrap_or("?")
            )]);
        }

        rc.snapshot_before = Some(before.to_receipt_json(&ref_grids));

        // 3. Handle `system_notice` in `before` snapshot
        if let Some(ntc) = before.system_notice.clone() {
            self.emit_alert("SYSTEM_NOTICE", &wo_id, lint.acct.as_deref(), &ntc);
            rc.system_notice = Some(ntc);
            if !dry_run && self.config.auto_ack_system_notice {
                api_calls.fetch_add(1, Ordering::Relaxed);
                if self
                    .client
                    .get_json(
                        "/notices",
                        &cred.permanent_token,
                        Some(&[("unread_only", "true"), ("limit", "20")]),
                    )
                    .await
                    .is_ok()
                {
                    before.system_notice = None;
                }
            }
        }

        // 4. Evaluate `pre` assertions & run `GuardPipeline`
        let pre_outcomes: Vec<_> = lint
            .pre
            .iter()
            .map(|a| evaluate_assertion(a, &before, None))
            .collect();
        let bad_pre: Vec<_> = pre_outcomes
            .iter()
            .filter(|p| p.ok != Some(true))
            .collect();
        rc.pre = Some(pre_outcomes.clone());

        // Use this executor's guard registry merged with any newly registered global guards
        let mut guard_fails = GuardPipeline::run_with_registry(
            &self.guard_registry,
            lint,
            &before,
            &self.config,
            &self.cred_store,
        );
        for gf in GuardPipeline::run_with_registry(
            global_guard_registry(),
            lint,
            &before,
            &self.config,
            &self.cred_store,
        ) {
            if !guard_fails.contains(&gf) {
                guard_fails.push(gf);
            }
        }
        if before.system_notice.is_some() && !lint.core_steps().is_empty() {
            guard_fails.push("响应里出现 system_notice：先读 /notices，本单不执行".to_string());
        }
        rc.guards = Some(guard_fails.clone());

        if !bad_pre.is_empty() || !guard_fails.is_empty() {
            let mut parts: Vec<String> = bad_pre
                .iter()
                .map(|p| {
                    let rhs = p.error.clone().unwrap_or_else(|| {
                        format!(
                            "{} 不满足",
                            p.left
                                .as_ref()
                                .map(Value::to_string)
                                .unwrap_or_else(|| "null".to_string())
                        )
                    });
                    format!("{} → {rhs}", p.expr)
                })
                .collect();
            parts.extend(guard_fails);
            let detail = parts.join("; ");

            if dry_run {
                let v = if !bad_pre.is_empty() {
                    Verdict::DryFailPre
                } else {
                    Verdict::DryFailGuard
                };
                return (v, detail);
            }

            self.maybe_sleep(lint, cred, rc, Some(&before), api_calls, emit)
                .await;
            let v = if !bad_pre.is_empty() {
                Verdict::FailPre
            } else {
                Verdict::FailGuard
            };
            return (v, detail);
        }

        if dry_run {
            return (
                Verdict::DryOk,
                format!(
                    "pre {}/{} 通过，守卫通过；未执行任何写操作",
                    pre_outcomes.len(),
                    pre_outcomes.len()
                ),
            );
        }

        // 5. Capture pre-execution `/me/ledger` watermark
        let ledger_top = self
            .fetch_ledger(&cred.permanent_token, api_calls)
            .await
            .ok()
            .map(|(top, _)| top);

        // 6. Execute core steps sequentially with `Idempotency-Key: <wo_id>/<step.n>`
        let core = lint.core_steps();
        let mut stop: Option<(Verdict, String)> = None;

        for (i, s) in core.iter().enumerate() {
            let mut rec = self.exec_step(&wo_id, s, cred, api_calls, emit).await;
            if !rec.ok {
                let err_code = rec
                    .error_code
                    .clone()
                    .unwrap_or_else(|| "UNKNOWN".to_string());
                let err_cls = rec
                    .error_class
                    .clone()
                    .unwrap_or_else(|| "OTHER".to_string());
                let err_msg = rec.error_message.clone().unwrap_or_default();
                let adv = rec.advice.clone().unwrap_or_default();
                rc.steps.push(rec);
                stop = Some((
                    Verdict::FailExec(err_code),
                    format!("第 {} 步 {}：[{err_cls}] {err_msg} → {adv}", s.n, s.verb),
                ));
                break;
            }

            // Persist exam question to `state/exams/<wo_id>.q.json`
            if s.spec.exam {
                if let Some(exam_rel) = self.save_exam_question(&wo_id, lint.acct.as_deref(), s, &rec)
                {
                    rec.exam_file = Some(exam_rel);
                }
            }

            // Record external `transfer_grid` payment consumption in `grid_sales.jsonl`
            if s.verb == "transfer_grid" {
                let to_rid = s.args.get("to").and_then(Value::as_str).unwrap_or("");
                if !to_rid.is_empty() && !self.cred_store.is_team_rid(to_rid) {
                    let gid = s.args.get("grid").and_then(Value::as_str).unwrap_or("");
                    let price = as_opt_i64(s.args.get("price")).unwrap_or(0);
                    let since = as_opt_i64(s.args.get("paid_since")).unwrap_or(0);
                    let used = load_used_payment_events(&self.config.paths.grid_sales_file);
                    let pay_ev = find_unclaimed_payment(&before, &used, to_rid, price, since);
                    record_grid_sale(
                        &self.config.paths.grid_sales_file,
                        &wo_id,
                        gid,
                        to_rid,
                        price,
                        pay_ev.as_ref(),
                    );
                }
            }

            let step_notice = rec.system_notice.clone();
            rc.steps.push(rec);

            if let Some(ntc) = step_notice {
                self.emit_alert("SYSTEM_NOTICE", &wo_id, lint.acct.as_deref(), &ntc);
                rc.system_notice = Some(ntc);
                if i + 1 < core.len() {
                    stop = Some((
                        Verdict::FailExec("SYSTEM_NOTICE".to_string()),
                        format!(
                            "第 {} 步后收到 system_notice：余下步骤不执行，先读 /notices",
                            s.n
                        ),
                    ));
                    break;
                }
            }
        }

        // 7. Take post-execution snapshot & evaluate `post` assertions
        let after_opt = match self
            .take_snapshot(&cred.permanent_token, &need, &refs, api_calls)
            .await
        {
            Ok(s) => Some(s),
            Err(err) => {
                if stop.is_none() {
                    stop = Some((
                        Verdict::FailPost,
                        format!("执行后快照失败 {}：{}", err.code, err.message),
                    ));
                }
                None
            }
        };

        rc.snapshot_after = after_opt
            .as_ref()
            .map(|a| a.to_receipt_json(&ref_grids));

        if let Some(after) = &after_opt {
            let post_outcomes: Vec<_> = lint
                .post
                .iter()
                .map(|a| evaluate_assertion(a, after, Some(&before)))
                .collect();
            rc.post = Some(post_outcomes);
            rc.deltas = Some(ReceiptDeltas {
                coins: opt_delta(before.me.coins, after.me.coins),
                tc: opt_delta(before.me.tc, after.me.tc),
                hunger: opt_delta(before.me.hunger, after.me.hunger),
            });
            rc.block_after = after.me.block.clone();
        }

        // 8. Fetch post-execution `/me/ledger` entries & compute `budget_used`
        if let Some(top_before) = ledger_top {
            if let Ok((_, entries)) = self.fetch_ledger(&cred.permanent_token, api_calls).await {
                let mut new_entries: Vec<Value> = entries
                    .into_iter()
                    .filter(|e| as_i64_or_zero(e.get("ledger_id")) > top_before)
                    .collect();
                new_entries.sort_by_key(|e| as_i64_or_zero(e.get("ledger_id")));
                rc.ledger_new = Some(new_entries);
            }
        }

        let usage = compute_budget_used(rc);
        rc.budget_used = Some(usage.clone());

        if stop.is_none() {
            let bad_post: Vec<_> = rc
                .post
                .as_deref()
                .unwrap_or(&[])
                .iter()
                .filter(|p| p.ok != Some(true))
                .collect();
            let mut over_budget = Vec::new();
            if let Some(c_used) = usage.coins {
                if c_used > lint.budget.coins {
                    over_budget.push(format!(
                        "coins 用了 {c_used} > 预算 {}",
                        lint.budget.coins
                    ));
                }
            }
            if let Some(t_used) = usage.toll {
                if t_used > lint.budget.toll {
                    over_budget.push(format!(
                        "toll 用了 {t_used} > 预算 {}",
                        lint.budget.toll
                    ));
                }
            }

            if !bad_post.is_empty() {
                let msg = bad_post
                    .iter()
                    .map(|p| {
                        let rhs = p.error.clone().unwrap_or_else(|| {
                            format!(
                                "实际 {}",
                                p.left
                                    .as_ref()
                                    .map(Value::to_string)
                                    .unwrap_or_else(|| "null".to_string())
                            )
                        });
                        format!("{} → {rhs}", p.expr)
                    })
                    .collect::<Vec<_>>()
                    .join("; ");
                stop = Some((Verdict::FailPost, msg));
            } else if !over_budget.is_empty() {
                stop = Some((
                    Verdict::FailPost,
                    format!("超预算：{}", over_budget.join("; ")),
                ));
            }
        }

        // 9. Optional trailing `sleep` bookend with `/auth/offline/check` safety guard
        let latest_snap = after_opt.as_ref().unwrap_or(&before);
        self.maybe_sleep(lint, cred, rc, Some(latest_snap), api_calls, emit)
            .await;

        if let Some(stop_err) = stop {
            return stop_err;
        }

        let mut sleep_note = String::new();
        if let Some(sl) = &rc.sleep {
            if !sl.ok {
                let why_skip = sl
                    .refused
                    .as_ref()
                    .map(|v| v.join("; "))
                    .or_else(|| sl.error_code.clone())
                    .unwrap_or_else(|| "未睡".to_string());
                sleep_note = format!("（注意：末尾 sleep 未执行 [{why_skip}]，当前仍醒着）");
            }
        }

        let post_cnt = rc.post.as_ref().map_or(0, Vec::len);
        (
            Verdict::Ok,
            format!(
                "{} 步完成，post {post_cnt} 条全部通过{sleep_note}",
                core.len()
            ),
        )
    }

    async fn exec_step<F>(
        &self,
        wo_id: &str,
        step: &LintStep,
        cred: &AccountCred,
        api_calls: &AtomicUsize,
        emit: &F,
    ) -> StepExecRecord
    where
        F: Fn(&str, Value),
    {
        emit(
            "wo.step.start",
            json!({
                "wo_id": wo_id,
                "acct": cred.slug,
                "n": step.n,
                "verb": step.verb,
                "args": step.args,
            }),
        );

        let started = std::time::Instant::now();
        let idem_key = format!("{wo_id}/{}", step.n);
        let outcome = self
            .client
            .execute_raw(
                step.method.clone(),
                &step.path,
                Some(&cred.permanent_token),
                None,
                Some(&step.body),
                Some(&idem_key),
            )
            .await;
        api_calls.fetch_add(outcome.tries.max(1), Ordering::Relaxed);

        let clipped_resp = self.clip_response(&outcome.body, &cred.permanent_token);
        let rec = if outcome.ok {
            let sys_ntc = outcome
                .body
                .get("system_notice")
                .filter(|v| v.is_object())
                .cloned();
            StepExecRecord {
                n: step.n,
                verb: step.verb.clone(),
                method: step.method.as_str().to_string(),
                path: step.path.clone(),
                body: step.body.clone(),
                idempotency_key: idem_key,
                tries: outcome.tries,
                ok: true,
                status: Some(outcome.status),
                response: Some(clipped_resp),
                error_code: None,
                error_class: None,
                error_message: None,
                retry_after_sec: None,
                advice: None,
                system_notice: sys_ntc,
                exam_file: None,
            }
        } else {
            let err = outcome.error;
            let cls_opt = err.as_ref().map(|e| e.class);
            StepExecRecord {
                n: step.n,
                verb: step.verb.clone(),
                method: step.method.as_str().to_string(),
                path: step.path.clone(),
                body: step.body.clone(),
                idempotency_key: idem_key,
                tries: outcome.tries,
                ok: false,
                status: Some(outcome.status),
                response: Some(clipped_resp),
                error_code: err.as_ref().map(|e| e.code.clone()),
                error_class: cls_opt.map(|c| c.as_str().to_string()),
                error_message: err
                    .as_ref()
                    .map(|e| redact_token(&e.message, &cred.permanent_token)),
                retry_after_sec: err.as_ref().and_then(|e| e.retry_after_sec),
                advice: cls_opt.map(|c| c.advice().to_string()),
                system_notice: None,
                exam_file: None,
            }
        };

        emit(
            "wo.step.done",
            json!({
                "wo_id": wo_id,
                "acct": cred.slug,
                "n": rec.n,
                "verb": rec.verb,
                "ok": rec.ok,
                "status": rec.status,
                "error_code": rec.error_code,
                "error_class": rec.error_class,
                "tries": rec.tries,
                "response": if rec.ok { rec.response.clone() } else { None },
            }),
        );

        let elapsed_ms = started.elapsed().as_secs_f64() * 1000.0;
        tracing::info!(
            target: "wt_wo::step",
            wo_id = wo_id,
            acct = %cred.slug,
            step_index = rec.n,
            verb = %rec.verb,
            method = %rec.method,
            ok = rec.ok,
            verdict = if rec.ok { "ok" } else { "failed" },
            status = rec.status.unwrap_or(0),
            tries = rec.tries,
            elapsed_ms,
            error_code = rec.error_code.as_deref().unwrap_or(""),
            "wo step executed"
        );

        rec
    }

    async fn maybe_sleep<F>(
        &self,
        lint: &LintReport,
        cred: &AccountCred,
        rc: &mut WoReceipt,
        snap: Option<&Snapshot>,
        api_calls: &AtomicUsize,
        emit: &F,
    ) where
        F: Fn(&str, Value),
    {
        let Some(last) = lint.steps.last() else {
            return;
        };
        if last.verb != "sleep" {
            return;
        }

        api_calls.fetch_add(1, Ordering::Relaxed);
        let check_val = match self
            .client
            .get_json("/auth/offline/check", &cred.permanent_token, None)
            .await
        {
            Ok(v) => v,
            Err(e) => json!({"_error": e.code}),
        };

        let hunger = snap.and_then(|s| s.me.hunger);
        let fails = check_sleep_guard(&last.args, &check_val, hunger);
        rc.sleep_check = Some(SleepCheckRecord {
            check: self.clip_response(&check_val, &cred.permanent_token),
            fails: fails.clone(),
        });

        if !fails.is_empty() {
            rc.sleep = Some(SleepOutcome {
                ok: false,
                refused: Some(fails.clone()),
                error_code: None,
            });
            self.emit_alert("SLEEP_REFUSED", &rc.wo_id, lint.acct.as_deref(), &json!(fails));
            return;
        }

        let rec = self.exec_step(&rc.wo_id, last, cred, api_calls, emit).await;
        let ok = rec.ok;
        let err_code = rec.error_code.clone();
        rc.steps.push(rec);
        rc.sleep = Some(SleepOutcome {
            ok,
            refused: None,
            error_code: err_code.clone(),
        });
        if !ok {
            self.emit_alert(
                "SLEEP_FAILED",
                &rc.wo_id,
                lint.acct.as_deref(),
                &json!(err_code),
            );
        }
    }

    /// Fetch the minimal required snapshot endpoints for `need` and `refs`.
    pub async fn take_snapshot(
        &self,
        token: &str,
        need: &BTreeSet<SnapshotSection>,
        refs: &ReferencedIds,
        api_calls: &AtomicUsize,
    ) -> Result<Snapshot, WtApiError> {
        let me_query: Option<&[(&str, &str)]> = if need.contains(&SnapshotSection::MeFull) {
            Some(&[("detail", "full")])
        } else {
            None
        };
        api_calls.fetch_add(1, Ordering::Relaxed);
        let me_json = self.client.get_json("/me", token, me_query).await?;
        if me_json.get("resident_id").and_then(Value::as_str).is_none() {
            return Err(WtApiError {
                status: 200,
                code: "BAD_ME".to_string(),
                message: "GET /me 返回里没有 resident_id".to_string(),
                retry_after_sec: None,
                class: wt_protocol::ErrorClass::Other,
                advice: wt_protocol::ErrorClass::Other.advice(),
                tries: 1,
                body: me_json,
            });
        }

        let mut snap = Snapshot::from_me_json(&me_json);

        if need.contains(&SnapshotSection::Grids) && !snap.grids_complete {
            if let Ok(items) = self.fetch_paged("/me/grids", token, true, api_calls).await {
                snap.ingest_grids(&items);
            }
        }
        if snap.grids_complete || need.contains(&SnapshotSection::Grids) {
            if snap.grids_complete || !snap.wh.is_empty() {
                snap.rebuild_owned();
            }
        }

        if need.contains(&SnapshotSection::Seeds) && snap.seeds.is_none() {
            if let Ok(items) = self.fetch_paged("/me/seeds", token, true, api_calls).await {
                snap.ingest_seeds(&items);
            }
        }

        if need.contains(&SnapshotSection::Plots) && snap.plots.is_none() {
            if let Ok(items) = self.fetch_paged("/me/plots", token, true, api_calls).await {
                snap.ingest_plots(&items);
            }
        }

        if need.contains(&SnapshotSection::Listings) {
            let mut found: BTreeMap<String, ListingSnapshot> = BTreeMap::new();
            let mut offset = 0usize;
            for _page in 0..15 {
                let off_str = offset.to_string();
                api_calls.fetch_add(1, Ordering::Relaxed);
                let resp = self
                    .client
                    .get_json(
                        "/trade-post/listings",
                        token,
                        Some(&[
                            ("limit", "100"),
                            ("offset", off_str.as_str()),
                            ("detail", "full"),
                        ]),
                    )
                    .await?;
                for item in extract_list_items(&resp) {
                    if let Some(m) = item.as_object() {
                        if let Some(lid) = m.get("listing_id").and_then(Value::as_str) {
                            if refs.listings.is_empty() || refs.listings.contains(lid) {
                                found.insert(lid.to_string(), parse_listing_entry(m));
                            }
                        }
                    }
                }
                let all_found = !refs.listings.is_empty()
                    && refs.listings.iter().all(|id| found.contains_key(id));
                if all_found || !response_has_more(&resp) {
                    break;
                }
                offset += 100;
            }
            snap.ingest_listings(found);
        }

        if need.contains(&SnapshotSection::Merchants) {
            let mut found: BTreeMap<String, MerchantSnapshot> = BTreeMap::new();
            api_calls.fetch_add(1, Ordering::Relaxed);
            let resp = self.client.get_json("/merchants", token, None).await?;
            for item in extract_list_items(&resp) {
                if let Some(m) = item.as_object() {
                    if let Some(mid) = m.get("merchant_order_id").and_then(Value::as_str) {
                        if refs.merchants.is_empty() || refs.merchants.contains(mid) {
                            found.insert(mid.to_string(), parse_merchant_entry(m));
                        }
                    }
                }
            }
            snap.ingest_merchants(found);
        }

        if need.contains(&SnapshotSection::Subusers) && snap.subusers.is_none() {
            api_calls.fetch_add(1, Ordering::Relaxed);
            if let Ok(resp) = self.client.get_json("/subusers", token, None).await {
                let items = extract_list_items_with_keys(&resp, &["subusers", "items", "results"]);
                snap.ingest_subusers(&items);
            }
        }

        if need.contains(&SnapshotSection::TransfersIn) {
            api_calls.fetch_add(1, Ordering::Relaxed);
            match self
                .client
                .get_json(
                    "/block/events",
                    token,
                    Some(&[("event_type", "transfer"), ("limit", "100")]),
                )
                .await
            {
                Ok(resp) => {
                    let evs: Vec<Value> = extract_list_items(&resp)
                        .into_iter()
                        .filter(Value::is_object)
                        .collect();
                    snap.transfers_in = Some(evs);
                }
                Err(_) => {
                    snap.transfers_in = None;
                }
            }
        }

        if need.contains(&SnapshotSection::Roads) {
            api_calls.fetch_add(1, Ordering::Relaxed);
            let info = self.client.get_json("/block/info", token, None).await?;
            let cur_blk = info
                .get("block_id")
                .and_then(Value::as_str)
                .or(snap.me.block.as_deref())
                .map(str::to_string);
            let mut roads = BTreeMap::new();
            if let Some(arr) = info.get("adjacent_roads").and_then(Value::as_array) {
                for r in arr {
                    if let Some(rm) = r.as_object() {
                        if let (Some(tgt), Some(toll)) = (
                            rm.get("target_block").and_then(Value::as_str),
                            as_opt_i64(rm.get("toll")),
                        ) {
                            roads.insert(tgt.to_string(), toll);
                            if let Some(cb) = &cur_blk {
                                snap.road_tolls
                                    .insert((cb.clone(), tgt.to_string()), toll);
                                snap.road_tolls
                                    .insert((tgt.to_string(), cb.clone()), toll);
                            }
                        }
                    }
                }
            }
            snap.adjacent_roads = Some(roads);
        }

        if need.contains(&SnapshotSection::RoadsAll) {
            // Seed from local `state/blocks_cache.json` first if available
            if let Ok(cache_raw) = fs::read_to_string(&self.config.paths.blocks_cache_file) {
                if let Ok(cache_val) = serde_json::from_str::<Value>(&cache_raw) {
                    ingest_blocks_cache_tolls(&cache_val, &mut snap.road_tolls);
                }
            }
            // Fetch live `/roads` for multi-hop toll & vehicle `max_toll` verification
            api_calls.fetch_add(1, Ordering::Relaxed);
            if let Ok(r_resp) = self.client.get_json("/roads", token, None).await {
                for r in extract_list_items_with_keys(&r_resp, &["roads", "items", "results"]) {
                    let Some(rm) = r.as_object() else { continue };
                    let Some(toll) = as_opt_i64(rm.get("toll")) else {
                        continue;
                    };
                    let mut a_blk = rm
                        .get("from_block")
                        .or_else(|| rm.get("block_a"))
                        .and_then(Value::as_str)
                        .map(str::to_string);
                    let mut b_blk = rm
                        .get("to_block")
                        .or_else(|| rm.get("block_b"))
                        .and_then(Value::as_str)
                        .map(str::to_string);
                    if (a_blk.is_none() || b_blk.is_none())
                        && rm.get("road_id").and_then(Value::as_str).is_some()
                    {
                        if let Some((ra, rb)) = rm
                            .get("road_id")
                            .and_then(Value::as_str)
                            .and_then(|s| s.split_once("__"))
                        {
                            a_blk = Some(ra.to_string());
                            b_blk = Some(rb.to_string());
                        }
                    }
                    if let (Some(a), Some(b)) = (a_blk, b_blk) {
                        snap.road_tolls.insert((a.clone(), b.clone()), toll);
                        snap.road_tolls.insert((b, a), toll);
                    }
                }
            }
        }

        Ok(snap)
    }

    async fn fetch_paged(
        &self,
        path: &str,
        token: &str,
        detail_full: bool,
        api_calls: &AtomicUsize,
    ) -> Result<Vec<Value>, WtApiError> {
        let mut out = Vec::new();
        let mut offset = 0usize;
        for _ in 0..5 {
            let off_str = offset.to_string();
            let resp = if detail_full {
                api_calls.fetch_add(1, Ordering::Relaxed);
                self.client
                    .get_json(
                        path,
                        token,
                        Some(&[
                            ("limit", "100"),
                            ("offset", off_str.as_str()),
                            ("detail", "full"),
                        ]),
                    )
                    .await?
            } else {
                api_calls.fetch_add(1, Ordering::Relaxed);
                self.client
                    .get_json(
                        path,
                        token,
                        Some(&[("limit", "100"), ("offset", off_str.as_str())]),
                    )
                    .await?
            };
            out.extend(extract_list_items(&resp));
            if !response_has_more(&resp) {
                break;
            }
            offset += 100;
        }
        Ok(out)
    }

    async fn fetch_ledger(
        &self,
        token: &str,
        api_calls: &AtomicUsize,
    ) -> Result<(i64, Vec<Value>), WtApiError> {
        api_calls.fetch_add(1, Ordering::Relaxed);
        let resp = self
            .client
            .get_json("/me/ledger", token, Some(&[("limit", "50")]))
            .await?;
        let items: Vec<Value> = extract_list_items_with_keys(&resp, &["items", "entries", "ledger"])
            .into_iter()
            .filter(Value::is_object)
            .collect();
        let top = items
            .iter()
            .map(|e| as_i64_or_zero(e.get("ledger_id")))
            .max()
            .unwrap_or(0);
        Ok((top, items))
    }

    fn clip_response(&self, resp: &Value, token: &str) -> Value {
        let raw_str = serde_json::to_string(resp).unwrap_or_else(|_| resp.to_string());
        let safe_str = redact_token(&raw_str, token);
        if safe_str.chars().count() <= self.config.resp_keep_chars {
            serde_json::from_str::<Value>(&safe_str).unwrap_or_else(|_| Value::String(safe_str))
        } else {
            let clipped: String = safe_str.chars().take(self.config.resp_keep_chars).collect();
            json!({
                "_truncated": true,
                "_text": clipped,
            })
        }
    }

    fn save_exam_question(
        &self,
        wo_id: &str,
        acct: Option<&str>,
        step: &LintStep,
        rec: &StepExecRecord,
    ) -> Option<String> {
        let resp_obj = rec
            .response
            .as_ref()
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_else(Map::new);
        let challenge_id = resp_obj
            .get("challenge_id")
            .or_else(|| resp_obj.get("exam_id"))
            .or_else(|| resp_obj.get("session_id"))
            .cloned()
            .unwrap_or(Value::Null);
        let prompt = resp_obj
            .get("prompt")
            .or_else(|| resp_obj.get("question"))
            .or_else(|| resp_obj.get("questions"))
            .cloned()
            .unwrap_or(Value::Null);
        let q = json!({
            "wo_id": wo_id,
            "acct": acct,
            "verb": step.verb,
            "at": now_iso_seconds(),
            "challenge_id": challenge_id,
            "prompt": prompt,
            "response": Value::Object(resp_obj),
        });
        let exam_path = self.config.paths.exam_path(wo_id);
        if let Ok(text) = serde_json::to_string_pretty(&q) {
            let _ = atomic_write_str(&exam_path, &text);
            return Some(format_rel_path(&exam_path, &self.config.repo_root));
        }
        None
    }

    fn load_attempts(&self, wo_id: &str) -> Vec<AttemptLogEntry> {
        let p = self.config.paths.attempts_path(wo_id);
        let Ok(raw) = fs::read_to_string(&p) else {
            return Vec::new();
        };
        raw.lines()
            .filter_map(|line| serde_json::from_str::<AttemptLogEntry>(line.trim()).ok())
            .collect()
    }

    fn log_attempt(&self, wo_id: &str, verdict: &str, reason: &str, sha: &str) {
        let p = self.config.paths.attempts_path(wo_id);
        let clipped_reason: String = reason.chars().take(300).collect();
        let rec = json!({
            "verdict": verdict,
            "reason": clipped_reason,
            "wo_sha256": sha,
            "at": now_iso_seconds(),
            "pid": std::process::id(),
        });
        append_jsonl_line(&p, &rec);
    }

    fn emit_alert(&self, kind: &str, wo_id: &str, acct: Option<&str>, detail: &Value) {
        let rec = json!({
            "at": now_iso_seconds(),
            "kind": kind,
            "wo_id": wo_id,
            "acct": acct,
            "detail": detail,
        });
        append_jsonl_line(&self.config.paths.alerts_file, &rec);
    }
}

// ============================================================================
// Pure Helpers
// ============================================================================

pub fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    hex::encode(digest)
}

fn opt_delta(before: Option<i64>, after: Option<i64>) -> Option<i64> {
    match (before, after) {
        (Some(b), Some(a)) => Some(a - b),
        _ => None,
    }
}

fn compute_budget_used(rc: &WoReceipt) -> BudgetUsed {
    let moves = rc
        .steps
        .iter()
        .filter(|r| r.verb == "move" && r.ok)
        .count();
    let Some(ledger) = &rc.ledger_new else {
        return BudgetUsed {
            coins: None,
            toll: None,
            moves,
        };
    };

    let mut coins_spent: i64 = 0;
    let mut toll_coins: i64 = 0;
    for entry in ledger {
        let delta = as_i64_or_zero(entry.get("delta"));
        let reason = entry.get("reason").and_then(Value::as_str).unwrap_or("");
        if reason == "road_toll" {
            if delta < 0 {
                toll_coins += -delta;
            }
        } else if delta < 0 {
            coins_spent += -delta;
        }
    }

    let dtc = rc.deltas.as_ref().and_then(|d| d.tc).unwrap_or(0);
    let tc_spent = if dtc < 0 { -dtc } else { 0 };
    BudgetUsed {
        coins: Some(coins_spent),
        toll: Some(toll_coins + tc_spent),
        moves,
    }
}

fn extract_list_items(resp: &Value) -> Vec<Value> {
    extract_list_items_with_keys(
        resp,
        &[
            "items",
            "listings",
            "merchants",
            "orders",
            "results",
            "seeds",
            "plots",
            "subusers",
        ],
    )
}

fn extract_list_items_with_keys(resp: &Value, keys: &[&str]) -> Vec<Value> {
    if let Some(arr) = resp.as_array() {
        return arr.clone();
    }
    if let Some(obj) = resp.as_object() {
        for k in keys {
            if let Some(arr) = obj.get(*k).and_then(Value::as_array) {
                return arr.clone();
            }
        }
    }
    Vec::new()
}

fn response_has_more(resp: &Value) -> bool {
    let Some(obj) = resp.as_object() else {
        return false;
    };
    if let Some(pg) = obj.get("pagination").and_then(Value::as_object) {
        if let Some(hm) = pg.get("has_more").and_then(Value::as_bool) {
            return hm;
        }
    }
    obj.get("has_more").and_then(Value::as_bool).unwrap_or(false)
}

fn ingest_blocks_cache_tolls(cache: &Value, out: &mut BTreeMap<(String, String), i64>) {
    let Some(obj) = cache.as_object() else {
        return;
    };
    for (from_blk, entry) in obj {
        let Some(arr) = entry
            .get("adjacent_roads")
            .or_else(|| entry.get("adjacent_blocks"))
            .and_then(Value::as_array)
        else {
            continue;
        };
        for item in arr {
            let tgt = item
                .get("target_block")
                .or_else(|| item.get("to"))
                .or_else(|| item.get("to_block"))
                .and_then(Value::as_str);
            let toll = as_opt_i64(item.get("toll"));
            if let (Some(t_blk), Some(tv)) = (tgt, toll) {
                out.insert((from_blk.clone(), t_blk.to_string()), tv);
                out.insert((t_blk.to_string(), from_blk.clone()), tv);
            }
        }
    }
}
