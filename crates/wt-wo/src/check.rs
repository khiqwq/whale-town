//! Offline Work-Order receipt verifier (`check_receipt`) and CLI entry helpers
//! (`run_cli_verbs`, `run_cli_lint`, `run_cli_run`, `run_cli_check`) for `mingyue-server`.
//!
//! Includes fixes for historical false-`SUSPECT` bugs:
//! - `bid` (`POST /merchant/bid`) only submits a sealed quote without deducting coins -> never expects `/me/ledger` entries;
//! - Full-`travel_credit` (`tc`) or zero-toll `move` (`deltas.coins == 0`) -> never expects `/me/ledger` coin entries!

use crate::exec::WoExecutor;
use crate::expr::as_i64_or_zero;
use crate::lint::lint_json;
use crate::types::{format_summary_line, Verdict, WoConfig, WoReceipt};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use wt_protocol::{
    global_registry, lookup_building_cost, CredentialStore, LocatedRule, ParamType, VerbRegistry,
};

/// Verification verdict produced by [`check_receipt`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum CheckVerdict {
    Verified,
    Suspect,
    Failed,
    NoReceipt,
}

impl CheckVerdict {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Verified => "VERIFIED",
            Self::Suspect => "SUSPECT",
            Self::Failed => "FAILED",
            Self::NoReceipt => "NO_RECEIPT",
        }
    }

    pub const fn exit_code(self) -> i32 {
        match self {
            Self::Verified => 0,
            Self::Suspect | Self::Failed | Self::NoReceipt => 1,
        }
    }
}

impl fmt::Display for CheckVerdict {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Structured result of [`check_receipt`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CheckReport {
    pub wo_id: String,
    pub verdict: CheckVerdict,
    pub detail: String,
    pub problems: Vec<String>,
    pub receipt_path: Option<PathBuf>,
    pub line: String,
    pub exit_code: i32,
}

/// Verify an executed Work-Order receipt on disk (`target` may be either a `wo_id` or a direct file path)
/// without making any network requests.
pub fn check_receipt(target: &str, fleet_path: Option<&Path>, config: &WoConfig) -> CheckReport {
    let direct = Path::new(target);
    let resolved_path = if direct.exists() {
        direct.to_path_buf()
    } else {
        config.paths.receipt_path(target, false)
    };

    if !resolved_path.exists() {
        let detail = "没有回执 = 没做（不接受口头完成）".to_string();
        let line = format_summary_line(target, "NO_RECEIPT", &detail, None, &config.repo_root);
        return CheckReport {
            wo_id: target.to_string(),
            verdict: CheckVerdict::NoReceipt,
            detail,
            problems: vec!["没有回执文件".to_string()],
            receipt_path: None,
            line,
            exit_code: 1,
        };
    }

    let raw = match fs::read_to_string(&resolved_path) {
        Ok(s) => s,
        Err(e) => {
            let detail = format!("回执读取失败：{e}");
            let line = format_summary_line(
                target,
                "FAILED",
                &detail,
                Some(&resolved_path),
                &config.repo_root,
            );
            return CheckReport {
                wo_id: target.to_string(),
                verdict: CheckVerdict::Failed,
                detail: detail.clone(),
                problems: vec![detail],
                receipt_path: Some(resolved_path),
                line,
                exit_code: 1,
            };
        }
    };

    let clean = raw.strip_prefix('\u{feff}').unwrap_or(&raw);
    let rc: WoReceipt = match serde_json::from_str(clean) {
        Ok(r) => r,
        Err(e) => {
            let detail = format!("回执 JSON 解析失败：{e}");
            let line = format_summary_line(
                target,
                "FAILED",
                &detail,
                Some(&resolved_path),
                &config.repo_root,
            );
            return CheckReport {
                wo_id: target.to_string(),
                verdict: CheckVerdict::Failed,
                detail: detail.clone(),
                problems: vec![detail],
                receipt_path: Some(resolved_path),
                line,
                exit_code: 1,
            };
        }
    };

    let wo_id = rc.wo_id.clone();
    let mut problems = Vec::new();

    if rc.dry_run {
        problems.push("这是 dry-run 回执，不算执行".to_string());
    }
    if rc.verdict != Verdict::Ok {
        problems.push(format!("verdict={}：{}", rc.verdict, rc.detail));
    }
    if let Some(post_list) = &rc.post {
        if post_list.iter().any(|p| p.ok != Some(true)) {
            problems.push("post 断言未全部通过".to_string());
        }
    }

    let core_steps: Vec<_> = rc
        .steps
        .iter()
        .filter(|s| !matches!(s.verb.as_str(), "wake" | "sleep"))
        .collect();
    // A receipt is an execution record even when it only contains the `wake`/`sleep`
    // bookends (e.g. a pure sleep order). Only reject receipts with no steps at all.
    if rc.verdict == Verdict::Ok && rc.steps.is_empty() {
        problems.push("没有任何执行记录".to_string());
    }

    // Coin-ledger consistency check:
    // - `bid` only quotes and never deducts/adds coins;
    // - `move` paid wholly by `travel_credit` (`tc`) or on a 0-toll road has `deltas.coins == 0`;
    // Only flag missing `/me/ledger` entries when `deltas.coins != 0` OR an executed `ok` step
    // unconditionally moves non-zero coins!
    let d_coins = rc.deltas.as_ref().and_then(|d| d.coins);
    let step_forces_coin_ledger = core_steps
        .iter()
        .filter(|s| s.ok)
        .any(|s| step_always_moves_coins(&s.verb, &s.body));
    let expect_ledger = d_coins.map_or(false, |dc| dc != 0) || step_forces_coin_ledger;

    if expect_ledger && rc.ledger_new.as_ref().map_or(true, Vec::is_empty) {
        problems.push("涉及鲸币变动的动作在 /me/ledger 里没有对应流水".to_string());
    }

    if let Some(fp) = fleet_path {
        match fs::read_to_string(fp)
            .map_err(|e| e.to_string())
            .and_then(|s| serde_json::from_str::<Value>(&s).map_err(|e| e.to_string()))
        {
            Ok(fs_val) => {
                if let (Some(acct), Some(blk_after), Some(rows)) = (
                    rc.acct.as_deref(),
                    rc.block_after.as_deref(),
                    fs_val.get("rows").and_then(Value::as_array),
                ) {
                    if let Some(row) = rows
                        .iter()
                        .find(|r| r.get("slug").and_then(Value::as_str) == Some(acct))
                    {
                        if let Some(row_blk) = row.get("blk").and_then(Value::as_str) {
                            if row_blk != blk_after {
                                problems.push(format!(
                                    "fleet 快照里 {acct} 在 {row_blk}，回执说在 {blk_after}（若 fleet 更新于回执之后，可能是后续工单移动过）"
                                ));
                            }
                        }
                    }
                }
            }
            Err(err_msg) => {
                problems.push(format!("读 fleet 失败：{err_msg}"));
            }
        }
    }

    if !problems.is_empty() {
        let verdict = if rc.verdict == Verdict::Ok && !rc.dry_run {
            CheckVerdict::Suspect
        } else {
            CheckVerdict::Failed
        };
        let detail = problems.join("; ");
        let line = format_summary_line(
            &wo_id,
            verdict.as_str(),
            &detail,
            Some(&resolved_path),
            &config.repo_root,
        );
        return CheckReport {
            wo_id,
            verdict,
            detail,
            problems,
            receipt_path: Some(resolved_path),
            line,
            exit_code: 1,
        };
    }

    let ledger_cnt = rc.ledger_new.as_ref().map_or(0, Vec::len);
    let detail = format!("回执 OK，post 全过，账本流水 {ledger_cnt} 条");
    let line = format_summary_line(
        &wo_id,
        "VERIFIED",
        &detail,
        Some(&resolved_path),
        &config.repo_root,
    );
    CheckReport {
        wo_id,
        verdict: CheckVerdict::Verified,
        detail,
        problems,
        receipt_path: Some(resolved_path),
        line,
        exit_code: 0,
    }
}

/// Returns `true` ONLY for verbs whose successful HTTP execution unconditionally modifies `coins`
/// (and thus MUST leave an entry in `/me/ledger`).
///
/// Explicitly excludes:
/// - `bid` (reverse-auction quote, 0 coin movement);
/// - `move` (may be 100% covered by `travel_credit` or 0-toll road; coin-paid moves are caught via `deltas.coins != 0`);
/// - 0-coin buildings (`KITCHEN`, `LANDMARK`), material-only `transfer`/`reclaim`, and `SPAR` `arena_challenge`.
fn step_always_moves_coins(verb: &str, body: &Value) -> bool {
    match verb {
        "fill" | "fulfill" | "pay_tax" | "forum_post" | "forum_reply" => true,
        "transfer" | "reclaim" => as_i64_or_zero(body.get("coins")) > 0,
        "build" => body
            .get("building_type")
            .and_then(Value::as_str)
            .and_then(lookup_building_cost)
            .map_or(false, |c| c.coins > 0),
        "arena_challenge" => as_i64_or_zero(body.get("wager_coins")) > 0,
        _ => false,
    }
}

// ============================================================================
// CLI Entry Helpers for `mingyue-server` (`wo verbs | lint | run | check`)
// ============================================================================

/// Render the human-readable verb table for `wo verbs`.
pub fn format_verbs_table(registry: &VerbRegistry) -> String {
    let mut out = String::new();
    for spec in registry.all() {
        let loc_str = match spec.located {
            LocatedRule::Never => "never",
            LocatedRule::Always => "always",
            LocatedRule::IfGrid => "if_grid",
            LocatedRule::Road => "road",
        };
        let mut arg_parts = Vec::new();
        for p in &spec.params {
            let req_mark = if p.required { "*" } else { "" };
            let local_mark =
                if p.api_field.is_none() && !spec.path.contains(&format!("{{{}}}", p.name)) {
                    "(本地)"
                } else {
                    ""
                };
            arg_parts.push(format!(
                "{}{}:{}{}",
                p.name,
                req_mark,
                short_param_type(&p.param_type),
                local_mark
            ));
        }
        out.push_str(&format!(
            "{:<22} {:<4} {:<28} 在场={:<8} {}\n",
            spec.name,
            spec.method.as_str(),
            spec.path,
            loc_str,
            arg_parts.join(" ")
        ));
        out.push_str(&format!("{:<22} {}\n", "", spec.doc));
    }
    out.push_str("\n* = 必填；(本地) = 只做执行前检查，不发给服务器\n");
    out
}

fn short_param_type(pt: &ParamType) -> &'static str {
    match pt {
        ParamType::IntPos => "int+",
        ParamType::IntNonNeg => "int0",
        ParamType::IntRange { .. } => "range",
        ParamType::Bool => "bool",
        ParamType::Text { .. } => "text",
        ParamType::LongText => "longtext",
        ParamType::Dict => "dict",
        ParamType::List => "list",
        ParamType::StringList => "str_list",
        ParamType::GridList => "grids",
        ParamType::Answer => "answer",
        ParamType::Quality => "quality",
        ParamType::Resource => "resource",
        ParamType::Choice(_) => "choice",
        ParamType::Resident => "resident",
        ParamType::Grid => "grid",
        ParamType::Block => "block",
        ParamType::Species => "species",
        ParamType::Plot => "plot",
        ParamType::Listing => "listing",
        ParamType::Order => "order",
        ParamType::Item => "item",
        ParamType::Outfit => "outfit",
        ParamType::Subuser => "subuser",
        ParamType::Code => "code",
        ParamType::Side => "side",
        ParamType::Skill => "skill",
        ParamType::Recipe => "recipe",
        ParamType::Road => "road",
        ParamType::Id => "id",
    }
}

/// CLI helper: `wo verbs` — prints all 74 registered verbs and returns exit code `0`.
pub fn run_cli_verbs() -> i32 {
    print!("{}", format_verbs_table(global_registry()));
    0
}

/// CLI helper: `wo lint <file>` — runs offline static validation, prints warnings/errors and
/// final summary line, and returns exit code (`0` = `LINT_OK`, `2` = `REJECT`).
pub fn run_cli_lint(file: &Path, config: &WoConfig) -> i32 {
    let stem = file
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("WO-UNKNOWN");
    let raw = match fs::read_to_string(file) {
        Ok(s) => s,
        Err(e) => {
            println!(
                "{}",
                format_summary_line(
                    stem,
                    "REJECT",
                    &format!("工单无法解析：{e}"),
                    None,
                    &config.repo_root
                )
            );
            return 2;
        }
    };
    let clean = raw.strip_prefix('\u{feff}').unwrap_or(&raw);
    let wo_val: Value = match serde_json::from_str(clean) {
        Ok(v) => v,
        Err(e) => {
            println!(
                "{}",
                format_summary_line(
                    stem,
                    "REJECT",
                    &format!("工单无法解析：{e}"),
                    None,
                    &config.repo_root
                )
            );
            return 2;
        }
    };

    let cred_store = CredentialStore::new(&config.cred_dir);
    let rep = lint_json(&wo_val, Some(file), &cred_store, &config.lint_options);
    for w in &rep.warnings {
        println!("  warn: {w}");
    }
    let wo_id = rep.wo_id.as_deref().unwrap_or(stem);
    if !rep.errors.is_empty() {
        for err in &rep.errors {
            println!("  error: {err}");
        }
        println!(
            "{}",
            format_summary_line(
                wo_id,
                "REJECT",
                &format!("{} 处错误", rep.errors.len()),
                None,
                &config.repo_root
            )
        );
        return 2;
    }

    let detail = format!(
        "{} 步（核心 {}），pre {}，post {}，{} 条提醒",
        rep.steps.len(),
        rep.core_steps().len(),
        rep.pre.len(),
        rep.post.len(),
        rep.warnings.len()
    );
    println!(
        "{}",
        format_summary_line(wo_id, "LINT_OK", &detail, None, &config.repo_root)
    );
    0
}

/// CLI helper: `wo run <file> [--dry-run]` — executes a work order (checking `WTX_ACTOR` in live CLI mode),
/// prints the single-line summary, and returns exit code (`0` / `1` / `2` / `3` = wall-clock timeout).
pub async fn run_cli_run(file: &Path, dry_run: bool, config: &WoConfig) -> i32 {
    let executor = match WoExecutor::new(config.clone()) {
        Ok(ex) => ex,
        Err(e) => {
            let stem = file
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("WO-UNKNOWN");
            println!(
                "{}",
                format_summary_line(
                    stem,
                    "REJECT",
                    &format!("HTTP 客户端初始化失败：{e}"),
                    None,
                    &config.repo_root
                )
            );
            return 2;
        }
    };
    let run = executor.execute_file(file, dry_run, None);
    let res = match config.run_timeout() {
        Some(limit) => match tokio::time::timeout(limit, run).await {
            Ok(res) => res,
            Err(_) => {
                let stem = file
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or("WO-UNKNOWN");
                println!(
                    "{}",
                    format_summary_line(
                        stem,
                        "FAIL_TIMEOUT",
                        &format!("执行超时（{}s）", limit.as_secs()),
                        None,
                        &config.repo_root
                    )
                );
                return 3;
            }
        },
        None => run.await,
    };
    println!("{}", res.line);
    // Metrics line: per-run counters derived from the receipt (kept on stderr-free stdout, one line).
    let total_ms: u64 = res
        .receipt
        .as_ref()
        .and_then(|r| r.extra.get("steps_duration_ms"))
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    println!(
        "{}",
        serde_json::json!({
            "metric": "wo.run",
            "wo_id": res.wo_id,
            "verdict": res.verdict.to_string(),
            "exit_code": res.exit_code(),
            "api_calls": res.receipt.as_ref().and_then(|r| r.api_calls),
            "steps_total_ms": total_ms,
        })
    );
    res.exit_code()
}

/// CLI helper: `wo check <target> [--fleet <path>]` — verifies an existing receipt offline,
/// prints the single-line summary, and returns exit code (`0` = `VERIFIED`, `1` = `NO_RECEIPT`/`SUSPECT`/`FAILED`).
pub fn run_cli_check(target: &str, fleet: Option<&Path>, config: &WoConfig) -> i32 {
    let rep = check_receipt(target, fleet, config);
    println!("{}", rep.line);
    rep.exit_code
}
